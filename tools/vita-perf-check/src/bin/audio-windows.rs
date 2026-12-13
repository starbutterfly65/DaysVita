use days_script::{Command, Script};
#[path = "../../../../src/playback/audio_windows.rs"]
mod audio_windows;
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::path::PathBuf::from(std::env::args().nth(1).unwrap());
    let key = days_gpk::Key::from_executable(&root.join("SCHOOLDAYS HQ.exe"))?;
    let archive = days_gpk::Archive::open(root.join("Packs/Script.GPK"), &key)?;
    for entry in archive.entries().iter().filter(|e| ["00-00-l00", "01-00-a00", "01-00-op1", "00-00-k00"].iter().any(|n| e.name.to_lowercase().contains(n))) {
        let data = archive.read(entry)?;
        let script = Script::parse(&entry.name, &data)?;
        if entry.name.to_lowercase().contains("00-00-l00") {
            assert!(audio_windows::bgm_at(&script, days_script::Frame(3290)).is_some());
            assert!(audio_windows::bgm_at(&script, days_script::Frame(3291)).is_none());
            assert!(audio_windows::bgm_at(&script, days_script::Frame(4748)).is_none());
            assert!(!audio_windows::bgm_reaches_end(&script));
        }
        if entry.name.to_lowercase().contains("01-00-op1") {
            assert!(audio_windows::bgm_at(&script, days_script::Frame::ZERO).is_none());
            assert!(audio_windows::se_active(&script, 1, days_script::Frame::ZERO));
        }
        println!("{} length {}", entry.name, script.length.0);
        for event in script.events.iter().filter(|e| matches!(e.command, Command::PlayBgm {..}|Command::EndBgm {..}|Command::EndRoll {..}|Command::PlaySe {..}) || entry.name.to_lowercase().contains("op1")) {
            println!("{}..{} {:?}", event.start.0, event.end.0, event.command);
        }
    }
    Ok(())
}
