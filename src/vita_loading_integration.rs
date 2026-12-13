//! Vita launch UI. Actual initialization is driven by game.rs; no timed delay.
use anyhow::Result;
use sdl3::{render::{Canvas, TextureCreator}, video::{Window, WindowContext}, EventPump};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::{AtomicU32, Ordering}};
use std::thread::JoinHandle;
use crate::install::vfs::Vfs;
use crate::install::{ini::Ini, save};
use crate::ui::ending::{self, EndingList};
use days_save::FlagStore;

/// Only one preparation worker/result is retained, even when changing games.
/// SDL textures are always created later on the main thread.
pub(crate) struct PreparedLaunch {
    pub vfs: Arc<Vfs>,
    pub background: Option<days_ui::Image>,
}

enum Preparation {
    Running(JoinHandle<Result<PreparedLaunch>>, Arc<AtomicU32>),
    Ready(Result<PreparedLaunch>),
}

#[derive(Default)]
pub(crate) struct LaunchPreparation {
    root: Option<PathBuf>,
    preparation: Option<Preparation>,
}

impl LaunchPreparation {
    /// Called on entering/while viewing a detail page, never by the idle homepage.
    pub fn prepare(&mut self, root: &Path) {
        let finished = matches!(&self.preparation,
            Some(Preparation::Running(worker, _)) if worker.is_finished());
        if finished {
            if let Some(Preparation::Running(worker, _)) = self.preparation.take() {
                self.preparation = Some(Preparation::Ready(join_preparation(worker)));
            }
        }
        if self.root.as_deref() == Some(root) && self.preparation.is_some() { return; }
        // A different game was selected while an older job was running. Wait
        // for that one to finish across UI ticks rather than spawning more workers.
        if matches!(&self.preparation, Some(Preparation::Running(..))) { return; }
        self.preparation = None;
        self.root = Some(root.to_path_buf());
        let owned_root = root.to_path_buf();
        let progress = Arc::new(AtomicU32::new(0));
        let worker_progress = progress.clone();
        match std::thread::Builder::new().name("launch-prepare".into())
            .stack_size(1024 * 1024).spawn(move || -> Result<PreparedLaunch> {
                let started = std::time::Instant::now();
                let vfs = Arc::new(Vfs::mount_with_progress(&owned_root, |done, total| {
                    worker_progress.store((done * 200 / total.max(1)) as u32, Ordering::Relaxed);
                })?);
                vfs.require_playback()?;
                let background = background(&vfs);
                worker_progress.store(300, Ordering::Relaxed);
                log::info!("launch preparation ready for {} in {:.2}s",
                    owned_root.display(), started.elapsed().as_secs_f32());
                Ok(PreparedLaunch { vfs, background })
            }) {
            Ok(worker) => self.preparation = Some(Preparation::Running(worker, progress)),
            Err(error) => log::warn!("could not start launch preparation: {error}"),
        }
    }

    /// Keeps an in-flight job bounded, but discards completed work on returning home.
    pub fn discard_ready(&mut self) {
        let finished = matches!(&self.preparation,
            Some(Preparation::Running(worker, _)) if worker.is_finished());
        if finished || matches!(&self.preparation, Some(Preparation::Ready(_))) {
            self.preparation = None;
            self.root = None;
        }
    }

    fn take(&mut self, root: &Path) -> Option<Preparation> {
        if self.root.as_deref() != Some(root) { return None; }
        self.root = None;
        self.preparation.take()
    }
}

impl Drop for LaunchPreparation {
    fn drop(&mut self) {
        // Do not detach an archive worker into gameplay/shutdown.
        if let Some(Preparation::Running(worker, _)) = self.preparation.take() {
            let _ = worker.join();
        }
    }
}

fn join_preparation(worker: JoinHandle<Result<PreparedLaunch>>) -> Result<PreparedLaunch> {
    worker.join().map_err(|_| anyhow::anyhow!("launch preparation worker panicked"))?
}

use crate::vita_loading_screen_enhanced::{LoadingConfig, LoadingScreen};

pub(crate) fn run_game_with_loading_screen(
    game_index: usize,
    game_root: &Path,
    canvas: &mut Canvas<Window>,
    creator: &TextureCreator<WindowContext>,
    events: &mut EventPump,
    preparation: &mut LaunchPreparation,
) -> Result<()> {
    let mut loading = LoadingScreen::new(creator, LoadingConfig::for_game(game_index, game_root))?;
    // A rapid switch may leave the previous game's single job finishing.
    // Drain it under the loading animation before starting another game's I/O.
    if preparation.root.as_deref().is_some_and(|root| root != game_root) {
        if let Some(Preparation::Running(worker, _)) = preparation.preparation.take() {
            loading.wait(canvas, events, 0.0, 0.0, move || -> Result<()> {
                let _ = join_preparation(worker);
                Ok(())
            })?;
        }
        preparation.root = None;
    }
    let prepared = match preparation.take(game_root) {
        Some(Preparation::Ready(result)) => Some(result?),
        Some(Preparation::Running(worker, progress)) => {
            loading.use_progress(progress);
            let current = loading.progress().load(Ordering::Relaxed) as f32 / 1000.0;
            Some(loading.wait(canvas, events, current.min(0.3), 0.3,
                move || join_preparation(worker))?)
        }
        None => None,
    };
    let vfs = if let Some(prepared) = prepared {
        if let Some(image) = prepared.background {
            if let Err(error) = loading.set_background(&image) {
                log::warn!("uploading preloaded background: {error:#}");
            }
        }
        log::info!("reusing detail-page preparation at game launch");
        Some(prepared.vfs)
    } else { None };
    loading.render(canvas, if vfs.is_some() { 0.3 } else { 0.0 })?;
    crate::game::run_with_canvas_loading(
        vec!["--game".to_owned(), game_root.to_string_lossy().into_owned()],
        canvas, events, &mut loading, vfs,
    )
}

/// Select from the mounted archive index, not hypothetical loose-file folders.
/// Images stay in the user's game installation and are never bundled in the VPK.
pub(crate) fn background(vfs: &crate::install::vfs::Vfs) -> Option<days_ui::Image> {
    let start = vfs
        .read_path("Ini/StartScript.ini")
        .map(|bytes| Ini::parse_bytes(&bytes))
        .unwrap_or_default();
    let film = vfs
        .read_path("Ini/FilmEngine.ini")
        .map(|bytes| Ini::parse_bytes(&bytes))
        .unwrap_or_default();
    let flags = save::load_flags(vfs.root(), &film);
    let list = ending::load_list(vfs, &start);
    let chosen = choose_background(&list, &flags, &start);
    log::info!("loading background selected from save: {chosen}");

    match ending::load_image(vfs, &chosen) {
        Ok(image) if image.width >= 640 && image.height >= 360 => return Some(image),
        Ok(_) => log::warn!("loading background {chosen} is smaller than the Vita display"),
        Err(error) => log::warn!("loading selected background {chosen}: {error}"),
    }

    // A damaged or incomplete save may name an unavailable ending card. Keep
    // launcher startup usable by falling back to any full-size title artwork.
    let mut candidates: Vec<_> = vfs.paths().filter(|path| {
        let path = path.to_ascii_lowercase();
        path.ends_with(".png") &&
            (path.starts_with("system/endtitle/") ||
             path == "system/title/titlebase.png")
    }).collect();
    candidates.sort_unstable();
    let count = candidates.len();
    if count == 0 {
        log::warn!("loading background: no System/Title or System/EndTitle PNG in mounted packs");
        return None;
    }
    for path in candidates {
        match crate::ui::ending::load_image(vfs, path) {
            Ok(image) if image.width < 640 || image.height < 360 => continue,
            Ok(image) => {
                log::info!("loading background from archive: {path}");
                return Some(image);
            }
            Err(error) => log::warn!("loading background {path}: {error}"),
        }
    }
    None
}

fn choose_background(list: &EndingList, flags: &FlagStore, start: &Ini) -> String {
    let base = start
        .get("BaseFile")
        .unwrap_or("System/Title/TitleBase.png");
    ending::title_backdrop(list, flags, base).path
}

#[cfg(test)]
mod tests {
    use super::*;
    use days_save::Value;

    #[test]
    fn loading_background_uses_latest_ending_in_global_flags() {
        let list = EndingList::parse(&Ini::parse(
            "[EndingMax]=\"2\"\n[Ending01]=\"System/EndTitle/END-01.png\"\n[Ending02]=\"System/EndTitle/END-02.png\"",
        ));
        let flags = FlagStore::from_entries([
            ("EndClear".to_owned(), Value::Bool(true)),
            ("EndNo".to_owned(), Value::Int(1)),
        ]);
        let start = Ini::parse(
            "[EndBGView]=\"1\"\n[BaseFile]=\"System/Title/TitleBase.png\"",
        );

        assert_eq!(
            choose_background(&list, &flags, &start),
            "System/EndTitle/END-02.png"
        );
    }

    #[test]
    fn loading_background_uses_title_base_for_a_fresh_install() {
        let start = Ini::parse("[BaseFile]=\"System/Title/TitleBase.png\"");
        assert_eq!(
            choose_background(&EndingList::default(), &FlagStore::default(), &start),
            "System/Title/TitleBase.png"
        );
    }
}
