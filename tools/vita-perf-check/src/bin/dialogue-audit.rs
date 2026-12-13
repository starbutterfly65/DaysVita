//! Read-only audit of dialogue seeks against a player's installed scripts.
#![allow(dead_code)]
#[path = "../../../../src/playback/dialogue.rs"]
mod dialogue;
use days_script::{Command, Frame, Script};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let exe = args.next().ok_or("game EXE path required")?;
    let pack = args.next().ok_or("Script.GPK path required")?;
    let key = days_gpk::Key::from_executable(std::path::Path::new(&exe))?;
    let archive = days_gpk::Archive::open(std::path::Path::new(&pack), &key)?;
    let (mut scripts, mut texts, mut same_start, mut earlier, mut absent) = (0, 0, 0, 0, 0);
    let mut leads = std::collections::BTreeMap::<u32, usize>::new();
    for entry in archive.entries() {
        if !entry.name.to_ascii_lowercase().ends_with(".ors") {
            continue;
        }
        let script = Script::parse(&entry.name, &archive.read(entry)?)?;
        scripts += 1;
        for event in &script.events {
            if !matches!(event.command, Command::PrintText { .. }) {
                continue;
            }
            texts += 1;
            if let Some(voice) = dialogue::voice_at(&script, event.start) {
                let lead = event.start.0 - script.events[voice].start.0;
                if lead == 0 {
                    same_start += 1;
                } else {
                    earlier += 1;
                    *leads.entry(lead).or_default() += 1;
                }
            } else {
                absent += 1;
            }
            for after in [
                None,
                Some(Frame(event.start.0.saturating_sub(1))),
                Some(event.start),
            ] {
                let due: Vec<_> = dialogue::due_events(&script, after, event.start, true)
                    .filter(|event| matches!(event.command, Command::PlayVoice { .. }))
                    .collect();
                assert!(due.len() <= 1);
                assert!(due.iter().all(|voice| voice.is_active_at(event.start)));
            }
        }
    }
    println!("scripts={scripts} subtitles={texts} same_start_voice={same_start} earlier_active_voice={earlier} no_active_voice={absent}");
    println!("earlier_voice_lead_frames={leads:?}");
    Ok(())
}
