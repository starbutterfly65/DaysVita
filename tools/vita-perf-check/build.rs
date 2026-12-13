use std::{env, fs, path::PathBuf};
fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let audio = fs::read_to_string("../../src/media/audio.rs").unwrap();
    let start = audio.find("/// Decoded audio, interleaved").unwrap();
    let end = audio.find("/// Decodes a complete audio file").unwrap();
    // Compile the production PCM container without linking an unrelated
    // desktop FFmpeg/SDL. Decoder code is validated by the native Vita build.
    let imports = "use crate::media::{CHANNELS, SAMPLE_RATE};\nuse std::sync::{atomic::{AtomicBool, Ordering}, Arc, RwLock, RwLockReadGuard};\n";
    let pool_start = audio
        .find("// A bounded number of decoder threads")
        .unwrap();
    let pool_end = audio
        .find("/// Decodes the first [`HEAD_SECONDS`]")
        .unwrap();
    let pool = audio[pool_start..pool_end].replace("#[cfg(target_os = \"vita\")]", "");
    let scheduler = fs::read_to_string("src/scheduler-test.inc").unwrap();
    fs::write(
        out.join("pcm.rs"),
        format!("{imports}{}\n#[cfg(test)] mod scheduler_harness {{ use super::*;\n{scheduler}\n{pool}\n}}", &audio[start..end]),
    )
    .unwrap();
    let gpk = fs::read_to_string("baseline/gpk.rs")
        .expect("run prepare.py with the Stable 03 source zip first");
    let gpk = gpk
        .lines()
        .filter(|l| !l.starts_with("#!["))
        .map(|l| l.replace("//!", "//"))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(out.join("gpk.rs"), gpk).unwrap();
    fs::copy("baseline/pe.rs", out.join("pe.rs")).unwrap();
    let mixer = fs::read_to_string("baseline/mixer.rs").unwrap();
    let mixer = mixer
        .split("#[cfg(test)]")
        .next()
        .unwrap()
        .replace("//!", "//");
    fs::write(out.join("baseline_mixer.rs"), mixer).unwrap();
    let lipsync = fs::read_to_string("../../src/playback/lipsync.rs").unwrap();
    let start = lipsync.find("pub struct Envelope").unwrap();
    let end = lipsync.find("/// Which mouth image").unwrap();
    fs::write(out.join("envelope.rs"), format!("use crate::media::AudioBuffer;\n{}", &lipsync[start..end])).unwrap();
    println!("cargo:rerun-if-changed=../../src/playback/lipsync.rs");
    let stage = fs::read_to_string("../../src/playback/stage.rs").unwrap();
    let start = stage.find("fn expand_rgb_in_place").unwrap();
    let end = stage.find("/// Decodes a background PNG").unwrap();
    fs::write(out.join("rgb.rs"), &stage[start..end]).unwrap();
    println!("cargo:rerun-if-changed=../../src/playback/stage.rs");
    println!("cargo:rerun-if-changed=baseline/mixer.rs");
    println!("cargo:rerun-if-changed=../../src/media/audio.rs");
    println!("cargo:rerun-if-changed=src/scheduler-test.inc");
    println!("cargo:rerun-if-changed=baseline/gpk.rs");
    println!("cargo:rerun-if-changed=baseline/pe.rs");
}
