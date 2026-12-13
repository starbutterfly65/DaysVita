//! Writable paths and compatibility with pre-DaysVita installations.
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

pub const APP_NAME: &str = "DaysVita";
pub const DATA_ROOT: &str = "ux0:data/DaysVita";
pub const LEGACY_DATA_ROOT: &str = "ux0:data/days engine";
pub const LOG_PATH: &str = "ux0:data/DaysVita/DaysVita.log";
pub const LAUNCHER_SETTINGS_PATH: &str = "ux0:data/DaysVita/launcher-settings.ini";

/// Import only small configuration files. Game directories stay in place.
pub fn import_settings() {
    for (old_name, new_path) in [
        (
            "DaysEngine.ini",
            Path::new(DATA_ROOT).join(crate::install::engine::FILE),
        ),
        ("launcher-settings.ini", LAUNCHER_SETTINGS_PATH.into()),
    ] {
        let old_path = Path::new(LEGACY_DATA_ROOT).join(old_name);
        if let Err(error) = import_file(&old_path, &new_path) {
            log::warn!("could not import {}: {error}", old_path.display());
        }
    }
}

fn import_file(old: &Path, new: &Path) -> io::Result<()> {
    if new.try_exists()? {
        return Ok(());
    }
    let contents = match fs::read(old) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut file = match OpenOptions::new().write(true).create_new(true).open(new) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
        Err(error) => return Err(error),
    };
    if let Err(error) = file.write_all(&contents) {
        drop(file);
        let _ = fs::remove_file(new);
        return Err(error);
    }
    log::info!("imported {} into {}", old.display(), new.display());
    Ok(())
}
