use std::{env,fs,path::PathBuf};
fn main() {
    let root=PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("../..");
    for (name,path) in [("text","src/playback/text.rs"),("backlog","src/ui/backlog.rs")] {
        let source=root.join(path);
        println!("cargo:rerun-if-changed={}",source.display());
        let text=fs::read_to_string(source).unwrap();
        let filtered=text.lines().filter(|s| !s.starts_with("//!")).collect::<Vec<_>>().join("\n");
        fs::write(PathBuf::from(env::var("OUT_DIR").unwrap()).join(format!("{name}.rs")),filtered).unwrap();
    }
}
