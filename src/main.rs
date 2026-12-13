//! `daysengine` — the desktop entry point.
//!
//! The desktop entry point calls the shared runtime in the library.
//! Vita starts through its C frontend and exported library entry point.

#![forbid(unsafe_code)]

#[cfg(not(target_os = "vita"))]
fn main() -> anyhow::Result<()> {
    daysengine::game::run()
}

#[cfg(target_os = "vita")]
fn main() {}
