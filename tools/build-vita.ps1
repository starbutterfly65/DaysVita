param(
    [string]$Sdk = $env:VITASDK,
    [string]$BuildDir = 'target\vita',
    [string]$FfmpegDir = '',
    [ValidateSet('Debug', 'Release')]
    [string]$Configuration = 'Release',
    [switch]$SelfOnly,
    [switch]$Vc1Probe
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($Sdk)) { throw 'Set VITASDK or pass -Sdk' }
$env:VITASDK = (Resolve-Path $Sdk).Path
$env:PATH = "$env:VITASDK\bin;$env:PATH"
$vendoredFfmpeg = Join-Path $repo 'target\ffmpeg-vita-neon'
if ([string]::IsNullOrWhiteSpace($FfmpegDir)) {
    $FfmpegDir = if (Test-Path (Join-Path $vendoredFfmpeg 'lib\libavcodec.a')) {
        $vendoredFfmpeg
    } else {
        Join-Path $env:VITASDK 'arm-vita-eabi'
    }
}
$FfmpegDir = (Resolve-Path $FfmpegDir).Path
# Check the linked archive, not its directory name: the old WMV3 prefix
# contained a --disable-asm build with ARCH_ARM=0 and HAVE_NEON=0.
$codecSymbols = & (Join-Path $env:VITASDK 'bin\arm-vita-eabi-nm.exe') --defined-only (Join-Path $FfmpegDir 'lib\libavcodec.a')
if ($LASTEXITCODE -ne 0 -or -not ($codecSymbols -match '\bT ff_vc1_inv_trans_8x8_neon$')) {
    throw "FFmpeg archive lacks the WMV3 NEON transform: $FfmpegDir"
}
Write-Host "FFmpeg WMV3 NEON archive verified: $FfmpegDir"
$missingWma = @('ff_wmav1_decoder', 'ff_wmav2_decoder', 'ff_wmapro_decoder') |
    Where-Object { -not ($codecSymbols -match "\b$($_)$") }
if ($missingWma) {
    throw "FFmpeg archive is missing School Days 2005 voice decoders ($($missingWma -join ', ')): $FfmpegDir"
}
$cargoFeatures = @()
if ($Vc1Probe) {
    if (-not ($codecSymbols -match '\bT daysengine_vc1_probe_take_v2$')) {
        throw "FFmpeg archive lacks the VC-1 block probe v2: $FfmpegDir"
    }
    $cargoFeatures = @('--features', 'vita-vc1-probe')
}
$env:FFMPEG_LIBS_DIR = Join-Path $FfmpegDir 'lib'
# Generate layouts from the exact library being linked. Development builds
# can change structure layouts even while reporting the same major version.
# The SDK include path below supplies only supplemental system headers.
$env:FFMPEG_INCLUDE_DIR = (Join-Path $FfmpegDir 'include').Replace('\', '/')
if (-not (Test-Path (Join-Path $env:FFMPEG_INCLUDE_DIR 'libavcodec\avcodec.h'))) {
    throw "FFmpeg headers missing beside linked libraries: $FfmpegDir"
}
$env:FFMPEG_LINK_MODE = 'static'
if (-not $env:LIBCLANG_PATH) { throw 'Set LIBCLANG_PATH to your libclang directory' }
# Generate bindings for the actual 32-bit Vita ABI. The crate's published
# binding is host-sized, and even a binding generated from Vita headers is
# wrong if bindgen defaults to the 64-bit Windows target.
$sdkClangPath = $env:VITASDK.Replace('\', '/')
# VitaSDK GCC defaults to short enums. Clang's ARM default uses 32-bit enums;
# that mismatch shifts later AVCodecContext/AVCodecParameters fields.
$env:BINDGEN_EXTRA_CLANG_ARGS = "--target=arm-vita-eabi -fshort-enums --sysroot=$sdkClangPath/arm-vita-eabi -I$sdkClangPath/arm-vita-eabi/include -I$sdkClangPath/lib/gcc/arm-vita-eabi/15.2.0/include"
Remove-Item Env:FFMPEG_BINDING_PATH -ErrorAction SilentlyContinue
$sdlBuild = if ($env:DAYSENGINE_SDL3_LIB_DIR) { $env:DAYSENGINE_SDL3_LIB_DIR } else { Join-Path $repo 'third_party\sdl\build-vita' }
if (-not (Test-Path (Join-Path $sdlBuild 'libSDL3.a'))) {
    throw "Vita SDL3 static library is missing: $sdlBuild\libSDL3.a"
}
$env:DAYSENGINE_SDL3_LIB_DIR = $sdlBuild
# Cargo splits RUSTFLAGS on whitespace; encoded flags preserve library paths
# such as D:\Vita Projects\... as one compiler argument.
$env:CARGO_ENCODED_RUSTFLAGS = "-Lnative=$sdlBuild"

cargo +nightly build -p daysengine --lib --target armv7-sony-vita-newlibeabihf `
    --locked -Z build-std=std,panic_abort --no-default-features --profile release @cargoFeatures
if ($LASTEXITCODE -ne 0) { throw 'Vita Rust build failed' }

$binding = Get-ChildItem (Join-Path $repo 'target\armv7-sony-vita-newlibeabihf\release\build') -Recurse -Filter binding.rs |
    Where-Object { $_.FullName -match 'rusty_ffmpeg' } |
    Sort-Object LastWriteTime -Descending | Select-Object -First 1 -ExpandProperty FullName
if (-not $binding) { throw 'Generated Vita FFmpeg binding not found' }
& (Join-Path $PSScriptRoot 'check-vita-ffmpeg-abi.ps1') -Binding $binding `
    -IncludeDir $env:FFMPEG_INCLUDE_DIR -Sdk $env:VITASDK -OutputDir (Join-Path $repo 'target\vita-abi')

$rustLib = Join-Path $repo 'target\armv7-sony-vita-newlibeabihf\release\libdaysengine.a'
Write-Host "Rust static library: $rustLib"

$skeleton = Join-Path $repo 'vita'
$cmake = (Get-Command cmake -ErrorAction Stop).Source
Get-Command ninja -ErrorAction Stop | Out-Null
$build = Join-Path $skeleton 'build-daysengine'
& $cmake -S $skeleton -B $build -G Ninja `
    -DCMAKE_TOOLCHAIN_FILE="$env:VITASDK/share/vita.toolchain.cmake" `
    "-DCMAKE_BUILD_TYPE=$Configuration" `
    "-DDAYSENGINE_RUST_LIB=$rustLib" `
    "-DDAYSENGINE_SDL3_LIB_DIR=$sdlBuild" `
    "-DDAYSENGINE_FFMPEG_LIB_DIR=$env:FFMPEG_LIBS_DIR" `
    -DDAYSENGINE_LINK_FFMPEG=ON
if ($LASTEXITCODE -ne 0) { throw 'Vita CMake configure failed' }
if ($SelfOnly) {
    $selfTarget = 'daysengine_vita_probe.self'
    if ([version]((& $cmake --version | Select-Object -First 1) -replace '^cmake version ', '') -ge [version]'3.20') {
        $selfTarget += '-self'
    }
    & $cmake --build $build --parallel 2 --target $selfTarget
    if ($LASTEXITCODE -ne 0) { throw 'Vita SELF build failed' }
    Write-Host "Vita SELF: $(Join-Path $build 'daysengine_vita_probe.self')"
    return
}
& $cmake --build $build --parallel 2
if ($LASTEXITCODE -ne 0) { throw 'Vita VPK build failed' }
# SDK packaging can leave a stale .vpk.out behind, particularly when a source
# path contains spaces. A successful Ninja exit alone is not evidence that the
# new executable reached the package.
$vpkPath = Join-Path $build 'daysengine_vita_probe.vpk'
$selfPath = Join-Path $build 'daysengine_vita_probe.self'
Add-Type -AssemblyName System.IO.Compression.FileSystem
$vpk = [System.IO.Compression.ZipFile]::OpenRead($vpkPath)
try {
    $entries = @($vpk.Entries | Where-Object FullName -EQ 'eboot.bin')
    if ($entries.Count -ne 1) { throw 'VPK does not contain exactly one eboot.bin' }
    $stream = $entries[0].Open()
    $hasher = [System.Security.Cryptography.SHA256]::Create()
    try {
        $packedHash = [BitConverter]::ToString($hasher.ComputeHash($stream)).Replace('-', '')
    } finally {
        $stream.Dispose()
        $hasher.Dispose()
    }
    $selfHash = (Get-FileHash -LiteralPath $selfPath -Algorithm SHA256).Hash
    if ($packedHash -ne $selfHash) {
        throw 'VPK contains a stale executable. Repackage with tools/package-vita.py and a verified artwork template.'
    }
} finally {
    $vpk.Dispose()
}
Write-Host "VPK: $vpkPath (eboot.bin matches current SELF: $selfHash)"
