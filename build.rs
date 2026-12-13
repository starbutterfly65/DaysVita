use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=DAYSENGINE_SDL3_LIB_DIR");

    if env::var_os("CARGO_CFG_TARGET_OS").as_deref() != Some("vita".as_ref()) {
        return;
    }

    let lib_dir = env::var_os("DAYSENGINE_SDL3_LIB_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory"))
                .join("third_party")
                .join("sdl")
                .join("build-vita")
        });

    if !lib_dir.join("libSDL3.a").is_file() {
        panic!(
            "Vita SDL3 static library not found at {} (build third_party/sdl for Vita first)",
            lib_dir.display()
        );
    }

    println!("cargo:rustc-link-search=native={}", lib_dir.display());
}
