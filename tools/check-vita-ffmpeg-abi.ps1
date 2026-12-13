param(
    [Parameter(Mandatory = $true)][string]$Binding,
    [Parameter(Mandatory = $true)][string]$IncludeDir,
    [Parameter(Mandatory = $true)][string]$Sdk,
    [Parameter(Mandatory = $true)][string]$OutputDir
)

$ErrorActionPreference = 'Stop'
$bindingText = Get-Content -LiteralPath $Binding -Raw
$types = @('AVCodecContext', 'AVCodecParameters', 'AVFormatContext', 'AVIOContext',
           'AVFrame', 'AVPacket', 'AVChannelLayout')
$checks = [System.Collections.Generic.List[string]]::new()
$checks.Add('#include <stddef.h>')
$checks.Add('#include <libavcodec/avcodec.h>')
$checks.Add('#include <libavformat/avformat.h>')

foreach ($type in $types) {
    $pattern = 'size_of\s*::\s*<\s*' + $type + '\s*>\s*\(\s*\)\s*,\s*(\d+)usize'
    $size = [regex]::Match($bindingText, $pattern)
    if (-not $size.Success) { throw "Missing bindgen layout for $type" }
    $checks.Add(('_Static_assert(sizeof({0}) == {1}, "{0} size mismatch");' -f $type, $size.Groups[1].Value))
}

$offsets = [regex]::Matches($bindingText, ',\s*(\d+)usize\s*,\s*"Offset of field: (\w+)::(\w+)"')
$count = 0
foreach ($offset in $offsets) {
    $type = $offset.Groups[2].Value
    if ($type -notin $types) { continue }
    $field = $offset.Groups[3].Value
    $value = $offset.Groups[1].Value
    $checks.Add(('_Static_assert(offsetof({0}, {1}) == {2}, "{0}.{1} offset mismatch");' -f $type, $field, $value))
    $count++
}
if ($count -lt 100) { throw "Incomplete bindgen layout check: $count fields" }

New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
$source = Join-Path $OutputDir 'ffmpeg-abi-check.c'
$checks | Set-Content -LiteralPath $source -Encoding ascii
# Use the same GCC defaults as the linked FFmpeg, independently of Clang.
& (Join-Path $Sdk 'bin\arm-vita-eabi-gcc.exe') -std=gnu11 "-I$IncludeDir" -c $source -o (Join-Path $OutputDir 'ffmpeg-abi-check.o')
if ($LASTEXITCODE -ne 0) { throw 'FFmpeg Rust bindings do not match Vita C layouts' }
Write-Host "FFmpeg ABI verified: $($types.Count) structures, $count field offsets"
