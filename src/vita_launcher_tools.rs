//! Launcher archive tools. Rendering stays on the main thread while archive
//! validation and key generation run on one bounded worker.
use super::*;
use days_gpk::maintenance::{self as gpk, PackkeyPlan};
use days_gpk::Key;
use std::io;
use std::sync::{mpsc, Arc, Mutex};

type Progress = Arc<Mutex<String>>;
struct Device {
    total: u64,
    free: u64,
}
#[allow(unsafe_code)]
fn device() -> io::Result<Device> {
    unsafe extern "C" {
        fn sceAppMgrGetDevInfo(
            dev: *const std::ffi::c_char,
            total: *mut u64,
            free: *mut u64,
        ) -> i32;
    }
    let mut info = Device { total: 0, free: 0 };
    // VitaSDK declares both output fields as uint64_t. The buffers and the
    // NUL-terminated ux0: device name live through this synchronous call.
    let result = unsafe { sceAppMgrGetDevInfo(c"ux0:".as_ptr(), &mut info.total, &mut info.free) };
    if result < 0 || info.free > info.total || info.total == 0 {
        return Err(io::Error::other(format!(
            "无法读取记忆卡容量，停止操作 ({result:#x})"
        )));
    }
    Ok(info)
}
#[allow(unsafe_code)]
fn native_file_length(path: &Path) -> io::Result<u64> {
    unsafe extern "C" {
        fn daysengine_file_size64(path: *const std::ffi::c_char, size: *mut u64) -> i32;
    }
    let path = std::ffi::CString::new(path.to_string_lossy().as_bytes())
        .map_err(|_| io::Error::other("文件路径无效"))?;
    let mut size = 0u64;
    // C compiles SceIoStat against VitaSDK headers; Rust never interprets the
    // newlib stat layout or its 32-bit off_t. Both pointers outlive the call.
    let result = unsafe { daysengine_file_size64(path.as_ptr(), &mut size) };
    if result < 0 {
        return Err(io::Error::other(format!("无法读取文件大小 ({result:#x})")));
    }
    Ok(size)
}
pub(super) fn install_file_io() {
    let _ = days_gpk::install_length_query(native_file_length);
    let _ = days_gpk::install_read_at_factory(NativeReadAt::open);
}

// Own native descriptors explicitly: a newlib File fd is not a SceUID.
struct NativeReadAt(i32);
#[allow(unsafe_code)]
unsafe extern "C" {
    fn sceIoOpen(path: *const std::ffi::c_char, flags: i32, mode: u32) -> i32;
    fn sceIoPread(fd: i32, data: *mut std::ffi::c_void, size: u32, offset: i64) -> i32;
    fn sceIoClose(fd: i32) -> i32;
}
impl NativeReadAt {
    #[allow(unsafe_code)]
    fn open(path: &Path) -> io::Result<Box<dyn days_gpk::ReadAt>> {
        let path = std::ffi::CString::new(path.to_string_lossy().as_bytes())
            .map_err(|_| io::Error::other("invalid archive path"))?;
        // SCE_O_RDONLY = 1. The string outlives this synchronous call.
        let fd = unsafe { sceIoOpen(path.as_ptr(), 1, 0) };
        if fd < 0 {
            return Err(io::Error::other(format!("sceIoOpen: {fd:#x}")));
        }
        Ok(Box::new(Self(fd)))
    }
}
impl days_gpk::ReadAt for NativeReadAt {
    #[allow(unsafe_code)]
    fn read_at(&self, offset: u64, out: &mut [u8]) -> io::Result<usize> {
        let offset =
            i64::try_from(offset).map_err(|_| io::Error::other("archive offset overflow"))?;
        let count = out.len().min(256 * 1024) as u32;
        // Pread never changes the descriptor cursor. Handles remain alive
        // through Arc<Archive>; the mutable destination is exclusive here.
        let n = unsafe { sceIoPread(self.0, out.as_mut_ptr().cast(), count, offset) };
        if n < 0 {
            return Err(io::Error::other(format!("sceIoPread: {n:#x}")));
        }
        if n as u32 > count {
            return Err(io::Error::other("invalid sceIoPread result"));
        }
        Ok(n as usize)
    }
}
impl Drop for NativeReadAt {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        unsafe {
            sceIoClose(self.0);
        }
    }
}

fn archive_key(root: &Path) -> Result<Key> {
    let exe = crate::install::binaries::find_executable(root)?;
    let key = Key::from_executable(&exe)?;
    if !key.is_zero() {
        return Ok(key);
    }
    let raw = fs::read(root.join("CrossDays.key"))
        .context("需要游戏目录中的 CrossDays.key（16 字节）")?;
    let raw: [u8; 16] = raw
        .try_into()
        .map_err(|_| anyhow::anyhow!("CrossDays.key 必须是 16 字节"))?;
    let key = Key::from_bytes(raw);
    anyhow::ensure!(!key.is_zero(), "CrossDays.key 无效");
    Ok(key)
}
enum Plan {
    Packkey(PackkeyPlan, Key),
}
enum Outcome {
    Plan(Plan),
    Info(String),
}
struct Job {
    receiver: mpsc::Receiver<std::result::Result<Outcome, String>>,
    progress: Progress,
}
fn start(work: impl FnOnce(Progress) -> Result<Outcome> + Send + 'static) -> Result<Job> {
    let (tx, receiver) = mpsc::channel();
    let progress = Arc::new(Mutex::new("正在校验文件，请稍候".to_owned()));
    let display = progress.clone();
    std::thread::Builder::new()
        .name("archive-tools".into())
        .stack_size(1024 * 1024)
        .spawn(move || {
            let result = work(display).map_err(|err| {
                log::error!("archive tools: {err:#}");
                format!("{err:#}")
            });
            let _ = tx.send(result);
        })?;
    Ok(Job { receiver, progress })
}
fn report(progress: &Progress, message: String) {
    if let Ok(mut text) = progress.lock() {
        *text = message;
    }
}
fn scan() -> Result<Job> {
    start(move |progress| {
        let root = game_root(GAMES[2].dir);
        let key = archive_key(&root)?;
        report(
            &progress,
            "正在从 PackDecryptor.dll 还原密钥并校验脚本".into(),
        );
        match gpk::plan_packkey(&root, &key)? {
            Some(plan) => {
                gpk::require_space(device()?.free, 48)?;
                Ok(Outcome::Plan(Plan::Packkey(plan, key)))
            }
            None => Ok(Outcome::Info(
                "文件校验通过：已有有效密钥或普通 GPK，无需生成。".into(),
            )),
        }
    })
}
fn execute(plan: Plan) -> Result<Job> {
    start(move |progress| match plan {
        Plan::Packkey(plan, key) => {
            gpk::generate_packkey(&plan, &key, device()?.free, |text| report(&progress, text))?;
            Ok(Outcome::Info(
                "CrossDays.packkey 已生成并校验。原始 Script.GPK 未修改。".into(),
            ))
        }
    })
}
fn up(event: &Event) -> bool {
    matches!(
        event,
        Event::GamepadButtonDown {
            button: Button::DPadUp,
            ..
        } | Event::KeyDown {
            keycode: Some(Keycode::Up),
            repeat: false,
            ..
        }
    )
}
fn down(event: &Event) -> bool {
    matches!(
        event,
        Event::GamepadButtonDown {
            button: Button::DPadDown,
            ..
        } | Event::KeyDown {
            keycode: Some(Keycode::Down),
            repeat: false,
            ..
        }
    )
}
/// Returns true only when the app's quit event was received while idle.
pub(super) fn run(
    canvas: &mut Canvas<Window>,
    font: &Texture<'_>,
    hint_icons: &Texture<'_>,
    events: &mut sdl3::EventPump,
    audio: Option<&super::audio::AudioManager>,
    settings: &mut super::audio::LauncherSettings,
) -> Result<bool> {
    let mut selected = 0;
    let mut job: Option<Job> = None;
    let mut plan: Option<Plan> = None;
    let mut show_key_help = false;
    let mut message = String::new();
    loop {
        if let Some(active) = &job {
            if let Ok(text) = active.progress.lock() {
                message = text.clone();
            }
            let result = match active.receiver.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("处理线程已退出，请检查文件和日志".into()))
                }
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                job = None;
                match result {
                    Err(error) => {
                        message = format!("操作未完成：{error}");
                    }
                    Ok(Outcome::Info(info)) => {
                        message = info;
                    }
                    Ok(Outcome::Plan(next)) => {
                        message = "已从 DLL 还原密钥，全部脚本校验通过。\n将生成 48 字节 CrossDays.packkey。\n原始 Script.GPK 保持原样。是否开始？".into();
                        plan = Some(next);
                    }
                }
            }
        }
        for event in events.poll_iter() {
            // Do not detach a writer or close SDL while an operation is active.
            if job.is_some() {
                continue;
            }
            if matches!(event, Event::Quit { .. }) {
                return Ok(true);
            }
            if button_back(&event) && show_key_help {
                show_key_help = false;
                message.clear();
                continue;
            }
            if button_back(&event) {
                if plan.take().is_some() {
                    message = "已取消，原文件已保留。".into();
                } else {
                    return Ok(false);
                }
            }
            if plan.is_some() {
                if button_confirm(&event) {
                    job = Some(execute(plan.take().unwrap())?);
                }
            } else {
                if !show_key_help && (up(&event) || down(&event)) {
                    selected = if up(&event) {
                        (selected + 3) % 4
                    } else {
                        (selected + 1) % 4
                    };
                    message.clear();
                }
                if !show_key_help
                    && selected == 1
                    && (move_left(&event) || move_right(&event) || button_confirm(&event))
                {
                    settings.bgm_volume_percent = if move_left(&event) {
                        settings.bgm_volume_percent.saturating_sub(5)
                    } else {
                        settings.bgm_volume_percent.saturating_add(5).min(100)
                    };
                    if let Some(audio) = audio {
                        audio.set_volume_percent(settings.bgm_volume_percent);
                    }
                    if let Err(error) = settings.save(LAUNCHER_SETTINGS_PATH) {
                        log::warn!("saving launcher audio settings: {error:#}");
                        message = format!("音量已调整，但设置未能保存：{error}");
                    }
                } else if !show_key_help
                    && selected == 2
                    && (button_confirm(&event) || move_left(&event) || move_right(&event))
                {
                    settings.bgm_enabled = !settings.bgm_enabled;
                    if let Some(audio) = audio {
                        audio.set_bgm_enabled(settings.bgm_enabled);
                    }
                    message = format!(
                        "启动器背景音乐已{}。",
                        if settings.bgm_enabled {
                            "开启"
                        } else {
                            "关闭"
                        }
                    );
                    if let Err(error) = settings.save(LAUNCHER_SETTINGS_PATH) {
                        log::warn!("saving launcher audio settings: {error:#}");
                        message.push_str("设置未能保存。");
                    }
                } else if !show_key_help && selected == 3 && button_confirm(&event) {
                    show_key_help = true;
                    message.clear();
                } else if !show_key_help && selected == 0 && button_confirm(&event) {
                    job = Some(scan()?);
                }
            }
        }
        canvas.set_draw_color(sdl3::pixels::Color::RGB(15, 20, 26));
        canvas.clear();
        use ui_enhanced::SettingValue;
        let title = if show_key_help {
            "按键说明"
        } else {
            "设置"
        };
        ui_enhanced::draw_settings_header(canvas, font, title)?;
        if show_key_help {
            ui_enhanced::draw_control_help(canvas, font, hint_icons)?;
        } else {
            ui_enhanced::draw_settings_group(canvas, font, 84, "文件工具")?;
            ui_enhanced::draw_settings_row(
                canvas,
                font,
                108,
                "Cross Days 生成密钥",
                SettingValue::None,
                selected == 0,
            )?;
            ui_enhanced::draw_settings_group(canvas, font, 174, "背景音乐")?;
            ui_enhanced::draw_settings_row(
                canvas,
                font,
                198,
                "音量",
                SettingValue::Volume(settings.bgm_volume_percent),
                selected == 1,
            )?;
            ui_enhanced::draw_settings_row(
                canvas,
                font,
                252,
                "背景音乐",
                SettingValue::Toggle(settings.bgm_enabled),
                selected == 2,
            )?;
            ui_enhanced::draw_settings_group(canvas, font, 318, "帮助")?;
            ui_enhanced::draw_settings_row(
                canvas,
                font,
                342,
                "按键说明",
                SettingValue::None,
                selected == 3,
            )?;
        }
        if !show_key_help && !message.is_empty() {
            ui_enhanced::draw_info_panel(
                canvas,
                font,
                64,
                413,
                832,
                90,
                "操作信息",
                &ui_enhanced::format_info_lines(&message),
            )?;
        }
        let hints = if show_key_help {
            &[("○", "返回设置")][..]
        } else if job.is_some() {
            &[][..]
        } else if plan.is_some() {
            &[("×", "开始"), ("○", "取消")][..]
        } else {
            match selected {
                1 => &[
                    ("↑↓", "选择"),
                    ("←→", "调节音量"),
                    ("×", "增加"),
                    ("○", "返回"),
                ][..],
                2 => &[("↑↓", "选择"), ("←→", "切换"), ("×", "切换"), ("○", "返回")][..],
                3 => &[("↑↓", "选择"), ("×", "查看"), ("○", "返回")][..],
                _ => &[("↑↓", "选择"), ("×", "校验"), ("○", "返回")][..],
            }
        };
        ui_enhanced::draw_button_hints(canvas, font, hint_icons, hints)?;
        if job.is_some() {
            draw_text(canvas, font, "处理中，请勿退出或关闭电源", 325, 507, 18)?;
        }
        canvas.present();
        std::thread::sleep(Duration::from_millis(16));
    }
}
