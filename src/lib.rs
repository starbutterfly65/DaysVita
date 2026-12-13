//! The DaysEngine runtime.
//!
//! FILMEngine plays a script as a **timeline**, not a program: every statement
//! owns a `[start, end)` window in frames and the engine walks one clock across
//! the whole file. So the runtime is a scheduler, not an interpreter — see
//! [`playback::stage::Stage`].
//!
//! The modules sit in four groups: [`install`] finds everything in the player's
//! own game directory, [`media`] decodes it, [`playback`] schedules a script
//! over it, and [`ui`] is the game's menus. [`game`] is the loop that drives
//! all four, and [`inspect`] the subcommands that look at an install without
//! playing it; both live in the library so the Vita C frontend and desktop
//! entry point can share the runtime.

// The rule is that `unsafe` here only ever means "FFI Rust requires the keyword
// on, with no safe binding to call instead", and that every such call is narrow
// and greppable. The `media` module calls system libav; `install::clock::local_offset`
// reads the UTC offset from SDL; and the Vita-only `vita_media` shims call the
// runtime's core-affinity helper. The latter two carry narrow local allowances.
#![deny(unsafe_code)]

pub mod install;

// Vita uses the same runtime modules as desktop, with SDL3 and FFmpeg linked
// against the native VitaSDK builds. The C front-end only owns startup/runtime
// setup and calls the exported function below.
pub mod game;
pub mod inspect;
#[cfg(not(target_os = "vita"))]
#[allow(unsafe_code)]
pub mod media;
#[cfg(target_os = "vita")]
#[allow(unsafe_code)]
pub mod media;
pub mod playback;
pub mod ui;

/// Re-exports of the portable format readers used by Vita integrations.
#[cfg(target_os = "vita")]
pub mod vita_core {
    pub use days_font;
    pub use days_gpk;
    pub use days_route;
    pub use days_save;
    pub use days_script;
    pub use days_ui;
}

#[cfg(target_os = "vita")]
#[path = "vita_launcher_refactored.rs"]
mod vita_launcher;
#[cfg(target_os = "vita")]
mod sd2005;
#[cfg(target_os = "vita")]
mod vita_loading_screen_enhanced;
#[cfg(target_os = "vita")]
mod vita_loading_integration;
#[cfg(target_os = "vita")]
pub mod vita_media;

#[cfg(target_os = "vita")]
mod vita_paths;

#[cfg(target_os = "vita")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn daysengine_vita_core_version() -> u32 {
    // Also force the FFmpeg object into the static archive when the Vita
    // probe links it, so its target-library ABI is exercised by the linker.
    let _ = vita_media::linked_version();
    0x0002_0002
}

/// Native Vita entry point. Assets remain outside the VPK and are mounted from
/// the user's writable data directory.
#[cfg(target_os = "vita")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn daysengine_vita_run() -> i32 {
    let _ = install::engine::set_directory(std::path::PathBuf::from(vita_paths::DATA_ROOT));
    init_vita_logging();
    vita_paths::import_settings();
    media::init_ffmpeg_logging();
    match vita_launcher::run() {
        Ok(()) => 0,
        Err(error) => {
            log::error!("DaysVita startup failed: {error:#}");
            1
        }
    }
}

#[cfg(target_os = "vita")]
fn init_vita_logging() {
    use std::fs::OpenOptions;
    use std::io::Write;
    use vita_paths::LOG_PATH;

    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(LOG_PATH);

    match log_file {
        Ok(mut file) => {
            let _ = writeln!(file, "\n--- DaysVita start ---");
            let _ =
                env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
                    .target(env_logger::Target::Pipe(Box::new(file)))
                    .try_init();
        }
        Err(error) => {
            let _ =
                env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
                    .try_init();
            log::error!("cannot open {LOG_PATH} for logging: {error}");
        }
    }

    std::panic::set_hook(Box::new(|info| {
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(LOG_PATH) {
            let _ = writeln!(file, "PANIC: {info}");
            if let Some(location) = info.location() {
                let _ = writeln!(
                    file,
                    "PANIC LOCATION: {}:{}:{}",
                    location.file(),
                    location.line(),
                    location.column()
                );
            }
        }
    }));
}

pub use days_save::FlagStore;
#[cfg(not(target_os = "vita"))]
pub use install::config::Config;
pub use install::ini::Ini;
#[cfg(not(target_os = "vita"))]
pub use install::vfs::Vfs;
pub use playback::mixer::Mixer;
pub use playback::stage::{Stage, Visual};
#[cfg(not(target_os = "vita"))]
pub use ui::ending::{title_backdrop, Backdrop, EndingList};
pub use ui::menu::{Action, Menu, Mode, SaveState, SystemSe};
#[cfg(not(target_os = "vita"))]
pub use ui::options::Tab;
#[cfg(not(target_os = "vita"))]
pub use ui::replay::{Scene, Scenes};
#[cfg(not(target_os = "vita"))]
pub use ui::screen::{Resolution, Screen, WidgetState};
