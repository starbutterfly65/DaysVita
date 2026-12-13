use days_gpk::{Archive, Key};
use std::env;
use std::fs;
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let exe = PathBuf::from(args.next().ok_or("game executable path")?);
    let pack = PathBuf::from(args.next().ok_or("GPK path")?);
    let out = PathBuf::from(args.next().ok_or("output directory")?);
    let filter = args.next().map(|s| s.to_string_lossy().to_ascii_lowercase());
    let key = Key::from_executable(&exe)?;
    eprintln!("key_zero={}", key.is_zero());
    let archive = Archive::open(&pack, &key)?;
    eprintln!("entries={}", archive.entries().len());
    let mut count = 0usize;
    for entry in archive.entries() {
        let lower = entry.name.to_ascii_lowercase();
        if filter.as_ref().is_some_and(|filter| !lower.contains(filter)) {
            continue;
        }
        if !(lower.ends_with(".wmv") || lower.ends_with(".png") || lower.ends_with(".mp4")) {
            continue;
        }
        let bytes = archive.read(entry)?;
        let path = out.join(entry.name.replace('/', "\\"));
        if let Some(parent) = path.parent() { fs::create_dir_all(parent)?; }
        fs::write(&path, bytes)?;
        count += 1;
        if count % 100 == 0 { eprintln!("extracted={count}"); }
    }
    eprintln!("media_extracted={count}");
    Ok(())
}
