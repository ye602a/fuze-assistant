//! Local-only recognition evidence. Normal sessions enable it; offline sessions never do.
use crate::Result;
use fuze_capture::{
    native::CaptureFeed,
    target::{ClientViewport, GameWindow},
};
use fuze_contract::{
    selection_pixels::Evidence,
    wire::{TitleKind, TitleRead},
    CardSlots, Slot,
};
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    io::{Cursor, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{
        mpsc::{self, SyncSender},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAX_BYTES: u64 = 256 * 1024 * 1024;
const MAX_RECORDS: usize = 1200;
const MAX_AUTOMATIC: usize = 30;
pub(crate) const NO_GAME: &str = "capture-fullscreen-no-game";

// Cooldowns belong to the logging session so restarting a failed OCR worker cannot
// bypass them. Only the uninterrupted run of bad frames belongs to a selection.
#[derive(Default)]
pub(crate) struct AnomalyDetector {
    pending: Option<(&'static str, Instant)>,
    reset_at: Option<Instant>,
    latest: Option<LastTitles>,
    last: std::collections::HashMap<&'static str, Instant>,
}
struct LastTitles {
    evidence: Option<Evidence>,
    kind: TitleKind,
    reads: CardSlots<TitleRead>,
    slots: CardSlots<Slot>,
}
impl AnomalyDetector {
    fn reset(&mut self) {
        self.pending = None;
        self.latest = None;
        self.reset_at = Some(Instant::now());
    }
    fn trigger(&mut self, reason: &'static str, now: Instant) -> Option<&'static str> {
        if self
            .last
            .get(reason)
            .is_some_and(|at| now.duration_since(*at) < Duration::from_secs(15))
        {
            return None;
        }
        self.last.insert(reason, now);
        Some(reason)
    }

    pub(crate) fn failure(
        &mut self,
        error: Option<&str>,
        fallback: Option<&str>,
        now: Instant,
    ) -> Option<&'static str> {
        if error.is_some_and(|e| {
            e.starts_with("worker-")
                || matches!(e, "capture-frame" | "capture-bitmap" | "capture-atlas")
        }) || fallback == Some("screen-black-frame")
        {
            return self.trigger("pipeline-error", now);
        }
        None
    }

    pub(crate) fn observe(
        &mut self,
        at: Instant,
        evidence: Option<Evidence>,
        kind: TitleKind,
        reads: &CardSlots<TitleRead>,
        slots: &CardSlots<Slot>,
    ) -> Option<&'static str> {
        // A newer pixel probe may already have seen the selection disappear.
        if self.reset_at.is_some_and(|reset| at < reset) {
            return None;
        }
        self.latest = Some(LastTitles {
            evidence,
            kind,
            reads: *reads,
            slots: slots.clone(),
        });
        let visible = evidence == Some(Evidence::Visible);
        let mut known = 0;
        let mut duplicate = false;
        for (i, slot) in slots.iter().enumerate() {
            if let Slot::Known { id, .. } = slot {
                known += 1;
                duplicate |= slots[..i]
                    .iter()
                    .any(|s| matches!(s, Slot::Known { id: other, .. } if other == id));
            }
        }
        let shards = reads.iter().all(|r| *r == TitleRead::StatShard);
        let persistent = if !visible || shards {
            None
        } else if matches!(kind, TitleKind::Candidate | TitleKind::SkillChoice)
            && (1..slots.layout().count()).contains(&known)
        {
            Some("partial-persistent")
        } else if kind == TitleKind::Unknown && known == 0 {
            Some("visible-unreadable-persistent")
        } else {
            None
        };
        if self.pending.map(|(reason, _)| reason) != persistent {
            self.pending = persistent.map(|reason| (reason, at));
        }
        if visible && reads.contains(&TitleRead::NoCatalog) {
            return self.trigger("no-catalog-visible", at);
        }
        if duplicate {
            return self.trigger("duplicate-slot-id", at);
        }
        let (reason, since) = self.pending?;
        if at.duration_since(since) < Duration::from_millis(900) {
            return None;
        }
        self.trigger(reason, at)
    }
}
pub fn root() -> Result<PathBuf> {
    Ok(crate::preferences::path()?.with_file_name("recognition-captures"))
}
fn timestamp() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

#[derive(Default, Clone)]
pub struct Control(Arc<Mutex<State>>);
#[derive(Default)]
struct State {
    enabled: bool,
    anomalies: AnomalyDetector,
    sender: Option<SyncSender<Job>>,
    worker: Option<std::thread::JoinHandle<()>>,
    latest: Option<Arc<Sample>>,
    signature: Option<(String, Instant)>,
    saved: usize,
    dropped: usize,
    error: Option<&'static str>,
}
struct Job {
    sample: Arc<Sample>,
    marked: bool,
}
impl Job {
    fn fullscreen(
        (v, bgra): (ClientViewport, Vec<u8>),
        manual: bool,
        reason: &'static str,
        mut metadata: Value,
    ) -> Self {
        metadata["kind"] = json!("fullscreen");
        metadata["manual"] = json!(manual);
        metadata["reason"] = json!(reason);
        metadata["viewport"] = json!([v.left, v.top, v.width, v.height]);
        Self {
            sample: Arc::new(Sample::new(metadata, Some(Pixels::Fullscreen(v, bgra)))),
            marked: manual,
        }
    }
}
pub struct Sample {
    at: Instant,
    pub(crate) metadata: Value,
    pixels: Option<Pixels>,
}
enum Pixels {
    Roi(image::RgbImage),
    Fullscreen(ClientViewport, Vec<u8>),
}
impl Sample {
    /// Copies only the exact atlases already read by this feed. Never captures another frame.
    pub fn frame(capture: &dyn CaptureFeed, mut metadata: Value) -> Self {
        let pixels = (|| {
            let titles = capture.titles().ok()?;
            let controls = capture.diagnostic_pixels()?;
            let buttons = controls.buttons;
            let count = titles.layout.count() as u32;
            let width = titles.title_width.max(buttons.title_width) * count;
            let height = titles.title_height + buttons.title_height;
            let mut image = image::RgbImage::new(width, height);
            for (atlas, top) in [(&titles, 0), (&buttons, titles.title_height)] {
                for (index, bgra) in atlas.bytes().chunks_exact(4).enumerate() {
                    let x = index as u32 % (atlas.title_width * count);
                    let y = index as u32 / (atlas.title_width * count);
                    image.put_pixel(x, top + y, image::Rgb([bgra[2], bgra[1], bgra[0]]));
                }
            }
            metadata["imageLayout"] = json!({
                "screen": [controls.screen.0, controls.screen.1],
                "titles": {"slotWidth": titles.title_width, "height": titles.title_height, "top": 0},
                "buttons": {"slotWidth": buttons.title_width, "height": buttons.title_height, "top": titles.title_height},
                "titleRegions": regions(fuze_contract::titles::regions_for(controls.screen.0, controls.screen.1, titles.layout).ok()?),
                "buttonRegions": regions(fuze_contract::selection_pixels::buttons_for(controls.screen.0, controls.screen.1, buttons.layout).ok()?),
            });
            Some(image)
        })();
        Self::new(metadata, pixels.map(Pixels::Roi))
    }
    pub fn without_image(mut metadata: Value) -> Self {
        metadata["frame"] = Value::Null;
        metadata["evidence"] = Value::Null;
        Self::new(metadata, None)
    }
    fn new(mut metadata: Value, pixels: Option<Pixels>) -> Self {
        metadata["schema"] = json!(1);
        metadata["capturedAtUnixMs"] = json!(timestamp());
        metadata["appVersion"] = json!(crate::build_identity::APP_VERSION.trim());
        if !matches!(pixels, Some(Pixels::Fullscreen(..))) {
            metadata["runtimeRevision"] = json!(crate::build_identity::current());
        }
        metadata["hasImage"] = json!(pixels.is_some());
        Self {
            at: Instant::now(),
            metadata,
            pixels,
        }
    }
}
fn regions(regions: fuze_contract::CardSlots<fuze_contract::titles::Region>) -> Value {
    json!(regions.map(|r| [r.x, r.y, r.width, r.height]))
}
impl Control {
    pub(crate) fn detect(
        &self,
        check: impl FnOnce(&mut AnomalyDetector) -> Option<&'static str>,
    ) -> Option<&'static str> {
        let mut s = self.0.lock().ok()?;
        if !s.enabled {
            return None;
        }
        check(&mut s.anomalies)
    }
    pub(crate) fn reset_pending(&self) {
        if let Ok(mut s) = self.0.lock() {
            s.anomalies.reset();
        }
    }
    pub(crate) fn start_session(&self, offline: bool, directory: impl FnOnce() -> Result<PathBuf>) {
        if !offline {
            if let Err(error) = directory().and_then(|path| self.enable_at(path)) {
                if let Ok(mut s) = self.0.lock() {
                    s.error = Some(error);
                }
            }
        }
    }
    pub fn enabled(&self) -> bool {
        self.0.lock().is_ok_and(|s| s.enabled)
    }
    pub fn enable(&self, enabled: bool) -> Result<()> {
        if enabled {
            self.enable_at(root()?)
        } else {
            let mut s = self.0.lock().map_err(|_| "capture-log-lock")?;
            s.enabled = false;
            s.anomalies.reset();
            s.latest = None;
            s.signature = None;
            Ok(())
        }
    }
    fn enable_at(&self, directory: PathBuf) -> Result<()> {
        let mut s = self.0.lock().map_err(|_| "capture-log-lock")?;
        if s.sender.is_none() {
            let (tx, rx) = mpsc::sync_channel::<Job>(4);
            let status = Arc::downgrade(&self.0);
            let worker = std::thread::Builder::new()
                .name("fuze-local-captures".into())
                .spawn(move || {
                    let mut writer = Writer::open(directory);
                    if let Err(error) = &writer {
                        if let Some(status) = status.upgrade() {
                            if let Ok(mut s) = status.lock() {
                                s.error = Some(error);
                                s.enabled = false;
                            }
                        }
                    }
                    while let Ok(job) = rx.recv() {
                        let result = match writer.as_mut() {
                            Ok(writer) => writer.save(&job),
                            Err(error) => Err(*error),
                        };
                        if let Some(status) = status.upgrade() {
                            if let Ok(mut s) = status.lock() {
                                match result {
                                    Ok(()) => s.saved += 1,
                                    Err(e) => s.error = Some(e),
                                }
                                if result.is_err() {
                                    s.enabled = false;
                                    s.latest = None;
                                }
                            }
                        }
                    }
                })
                .map_err(|_| "capture-log-thread")?;
            s.sender = Some(tx);
            s.worker = Some(worker);
        }
        s.enabled = true;
        s.error = None;
        Ok(())
    }
    pub fn record(&self, sample: Sample) {
        let Ok(mut s) = self.0.lock() else {
            return;
        };
        if !s.enabled {
            return;
        }
        let signature = json!([
            sample.metadata["stage"],
            sample.metadata["level"],
            sample.metadata["evidence"],
            sample.metadata["ocr"]["titleKind"],
            sample.metadata["ocr"]["accepted"],
            sample.metadata["displayVisible"],
            sample.metadata["retained"],
            sample.metadata["error"],
            sample.metadata["source"],
            sample.metadata["fallback"],
            sample.metadata["ocr"]["workerCause"],
            sample.metadata["ocr"]["slots"]
                .as_array()
                .map(|slots| slots.iter().map(|s| s.get("id")).collect::<Vec<_>>()),
        ])
        .to_string();
        let failed =
            sample.metadata["error"].is_string()
                || (sample.metadata["ocr"]["attempted"] == true
                    && (sample.metadata["ocr"]["accepted"] == false
                        || (matches!(
                            sample.metadata["ocr"]["titleKind"].as_str(),
                            Some("candidate" | "skill_choice")
                        ) && sample.metadata["ocr"]["slots"].as_array().is_some_and(
                            |slots| slots.iter().any(|slot| slot["state"] == "unreadable"),
                        ))));
        let sample = Arc::new(sample);
        // A capture failure replaces, rather than inherits, the previous image.
        s.latest = Some(sample.clone());
        let changed = s.signature.as_ref().is_none_or(|(old, at)| {
            (old != &signature && (failed || at.elapsed() >= Duration::from_secs(2)))
                || at.elapsed() >= Duration::from_secs(if failed { 2 } else { 30 })
        });
        if !changed {
            return;
        }
        if s.sender.as_ref().is_some_and(|tx| {
            tx.try_send(Job {
                sample,
                marked: false,
            })
            .is_ok()
        }) {
            s.signature = Some((signature, Instant::now()));
        } else {
            s.dropped += 1;
        }
    }
    fn fullscreen(
        &self,
        root: &Path,
        cached: Option<&GameWindow>,
        manual: bool,
        reason: &'static str,
        metadata: Value,
    ) -> Result<()> {
        // An explicit hotkey may use an existing online writer while automatic
        // sampling is off. It never starts a writer or re-enables automatic logging.
        let allowed =
            |s: &State| s.sender.is_some() && (s.enabled || (manual && s.error.is_none()));
        if !self.0.lock().is_ok_and(|s| allowed(&s)) {
            return Err("capture-log-disabled");
        }
        let pixels = fullscreen::capture(root, cached, manual)?;
        let job = Job::fullscreen(pixels, manual, reason, metadata);
        let mut s = self.0.lock().map_err(|_| "capture-log-lock")?;
        if !allowed(&s) {
            return Err("capture-log-disabled");
        }
        if s.sender
            .as_ref()
            .ok_or("capture-log-disabled")?
            .try_send(job)
            .is_err()
        {
            s.dropped += 1;
            return Err("capture-log-busy");
        }
        Ok(())
    }
    pub(crate) fn manual_snapshot(
        &self,
        root: &Path,
        reason: &'static str,
        mut metadata: Value,
    ) -> Result<()> {
        {
            let state = self.0.lock().map_err(|_| "capture-log-lock")?;
            let latest = state.anomalies.latest.as_ref();
            metadata["evidence"] = json!(latest.and_then(|r| r.evidence).map(|e| format!("{e:?}")));
            metadata["titleKind"] = json!(latest.map(|r| r.kind));
            metadata["slots"] = json!(latest.map(|r| &r.slots));
            if let Some(r) = latest {
                metadata["titleReads"] = json!(r.reads);
            }
        }
        self.fullscreen(root, None, true, reason, metadata)
    }
    pub fn mark_recent(&self) -> Result<()> {
        let s = self.0.lock().map_err(|_| "capture-log-lock")?;
        let sample = s
            .latest
            .as_ref()
            .filter(|r| s.enabled && r.at.elapsed() <= Duration::from_secs(30))
            .ok_or("capture-log-no-recent")?
            .clone();
        s.sender
            .as_ref()
            .ok_or("capture-log-disabled")?
            .try_send(Job {
                sample,
                marked: true,
            })
            .map_err(|_| "capture-log-busy")
    }
    pub fn status(&self) -> (bool, bool, String) {
        let Ok(s) = self.0.lock() else {
            return (false, false, "截图日志暂不可用".into());
        };
        let hint = match s.error {
            Some("capture-log-limit") => {
                "已到 1200 条或 256 MiB 上限，请先移走目录内的旧记录，再重启后开启。"
            }
            Some(_) => "截图日志写入失败，请检查目录是否可写或被另一实例占用。",
            None if s.enabled => "已开启，等待前台主屏游戏画面；关闭或退出后停止采样。",
            None => "本次运行已关闭，已有文件保留；下次启动默认开启。",
        };
        (
            s.enabled,
            s.enabled
                && s.latest
                    .as_ref()
                    .is_some_and(|r| r.at.elapsed() <= Duration::from_secs(30)),
            format!(
                "{hint} 已保存 {} 条，队列繁忙跳过 {} 条。",
                s.saved, s.dropped
            ),
        )
    }
    /// Flush accepted work after the engine stops, without blocking the render loop per frame.
    pub fn finish(&self) {
        let worker = if let Ok(mut s) = self.0.lock() {
            s.enabled = false;
            s.latest = None;
            s.sender.take();
            s.worker.take()
        } else {
            None
        };
        if let Some(worker) = worker {
            let _ = worker.join();
        }
    }
}

/// Foreground checks are metadata-only and occur only while local diagnostics are enabled.
#[derive(Default)]
pub struct Probe {
    pub control: Control,
    bitmap: Option<fuze_capture::screen::ScreenCapture>,
    root: Option<PathBuf>,
    target: Option<GameWindow>,
    next_discovery: Option<Instant>,
    next_sample: Option<Instant>,
}
impl Probe {
    pub fn configure(&mut self, control: Control, root: PathBuf) {
        control.reset_pending();
        self.target = None;
        self.next_discovery = None;
        self.control = control;
        self.root = Some(root);
    }
    pub fn due(&self) -> bool {
        self.control.enabled() && self.next_sample.is_none_or(|at| Instant::now() >= at)
    }
    pub(crate) fn anomaly(&self, reason: &'static str, metadata: Value) {
        if let Some(root) = &self.root {
            let _ = self
                .control
                .fullscreen(root, self.target.as_ref(), false, reason, metadata);
        }
    }
    pub fn begin(&mut self) -> bool {
        if !self.control.enabled() {
            self.bitmap = None;
            self.target = None;
            self.next_discovery = None;
            self.next_sample = None;
            return false;
        }
        if !self.due() {
            return false;
        }
        self.next_sample = Some(Instant::now() + Duration::from_secs(1));
        if self.target.as_ref().is_some_and(|w| !w.valid()) {
            self.target = None;
        }
        if self.target.is_none() && self.next_discovery.is_none_or(|at| Instant::now() >= at) {
            self.next_discovery = Some(Instant::now() + Duration::from_secs(5));
            self.target = self
                .root
                .as_ref()
                .and_then(|r| fuze_capture::target::discover(r).ok().flatten());
        }
        self.visible(fuze_contract::Layout::Three)
    }
    pub fn visible(&self, layout: fuze_contract::Layout) -> bool {
        self.control.enabled()
            && self
                .target
                .as_ref()
                .is_some_and(|w| w.covers_primary_selection(layout))
    }
    /// A gated diagnostic must not consume a DXGI frame that the OCR loop still needs.
    pub fn gated(&mut self, mut metadata: Value) {
        let capture = self.bitmap.get_or_insert_with(Default::default);
        capture.saving(true); // existing primary-screen GDI ROI reader, no continuous stream
        let result = capture.next(Duration::ZERO, fuze_contract::Layout::Three);
        metadata["source"] = json!("diagnostic-bitmap");
        metadata["frame"] = json!([capture.key().0, capture.key().1]);
        metadata["fallback"] = Value::Null;
        metadata["evidence"] = json!(capture.selection().map(|e| format!("{e:?}")));
        let layout = capture
            .titles()
            .map_or(Default::default(), |atlas| atlas.layout);
        let sample = if matches!(result, Ok(fuze_capture::native::FrameStatus::Ready)) {
            Sample::frame(capture, metadata)
        } else {
            metadata["stage"] = json!("diagnostic-no-frame");
            Sample::without_image(metadata)
        };
        if self.visible(layout) {
            self.control.record(sample);
        }
    }
}

pub(crate) mod fullscreen {
    use super::*;
    use std::{
        mem::{size_of, zeroed},
        ptr::null_mut,
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE, HWND, POINT, RECT, WAIT_TIMEOUT},
        Graphics::Gdi::*,
        System::Threading::*,
        UI::{HiDpi::*, WindowsAndMessaging::*},
    };

    struct Dpi(DPI_AWARENESS_CONTEXT);
    impl Drop for Dpi {
        fn drop(&mut self) {
            unsafe {
                SetThreadDpiAwarenessContext(self.0);
            }
        }
    }
    struct Process(HANDLE);
    impl Drop for Process {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
    struct Surface {
        source: HWND,
        screen: HDC,
        dc: HDC,
        bitmap: HBITMAP,
        previous: HGDIOBJ,
    }
    impl Drop for Surface {
        fn drop(&mut self) {
            unsafe {
                if !self.previous.is_null() && self.previous as isize != -1 {
                    SelectObject(self.dc, self.previous);
                }
                if !self.bitmap.is_null() {
                    DeleteObject(self.bitmap);
                }
                if !self.dc.is_null() {
                    DeleteDC(self.dc);
                }
                ReleaseDC(self.source, self.screen);
            }
        }
    }
    pub(super) fn valid(v: &ClientViewport) -> bool {
        v.foreground
            && v.hwnd != 0
            && (1..=3840).contains(&v.width)
            && (1..=2160).contains(&v.height)
            && v.left.checked_add(v.width as i32).is_some()
            && v.top.checked_add(v.height as i32).is_some()
    }

    // A foreground game can still have an unrelated always-on-top window above it.
    // Fail closed on overlap or an unstable Z order. FUZE's own overlay is expected.
    fn unobscured(v: ClientViewport) -> bool {
        unsafe {
            let mut above = v.hwnd as HWND;
            for _ in 0..256 {
                above = GetWindow(above, GW_HWNDPREV);
                if above.is_null() {
                    return true;
                }
                if IsWindowVisible(above) == 0 || IsIconic(above) != 0 {
                    continue;
                }
                let mut rect: RECT = zeroed();
                if GetWindowRect(above, &mut rect) == 0 {
                    return false;
                }
                if rect.left < v.left + v.width as i32
                    && rect.right > v.left
                    && rect.top < v.top + v.height as i32
                    && rect.bottom > v.top
                {
                    let mut pid = 0;
                    GetWindowThreadProcessId(above, &mut pid);
                    if pid != std::process::id() {
                        return false;
                    }
                }
            }
            false
        }
    }

    pub(super) fn guarded_copy(
        verified: impl Fn() -> bool,
        copy: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        if !verified() {
            return Err(NO_GAME);
        }
        copy()?;
        if !verified() {
            return Err(NO_GAME);
        }
        Ok(())
    }

    fn capture_client_viewport(
        hwnd: HWND,
        client_dc: bool,
        viewport: impl Fn() -> Option<ClientViewport>,
    ) -> Result<(ClientViewport, Vec<u8>)> {
        let v = viewport()
            .filter(valid)
            .filter(|v| v.hwnd as HWND == hwnd)
            .ok_or(NO_GAME)?;
        unsafe {
            let source = if client_dc { hwnd } else { null_mut() };
            let screen = GetDC(source);
            if screen.is_null() {
                return Err("capture-fullscreen-dc");
            }
            let mut surface = Surface {
                source,
                screen,
                dc: CreateCompatibleDC(screen),
                bitmap: null_mut(),
                previous: null_mut(),
            };
            if surface.dc.is_null() {
                return Err("capture-fullscreen-dc");
            }
            let mut info: BITMAPINFO = zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: v.width as i32,
                biHeight: -(v.height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..zeroed()
            };
            let mut bits = null_mut();
            surface.bitmap =
                CreateDIBSection(surface.dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if surface.bitmap.is_null() || bits.is_null() {
                return Err("capture-fullscreen-bitmap");
            }
            surface.previous = SelectObject(surface.dc, surface.bitmap);
            if surface.previous.is_null() || surface.previous as isize == -1 {
                return Err("capture-fullscreen-select");
            }
            guarded_copy(
                || {
                    unobscured(v)
                        && (!client_dc || foreground_game() == Some(v.hwnd))
                        && viewport() == Some(v)
                        && GetForegroundWindow() == hwnd
                },
                || {
                    let copied = BitBlt(
                        surface.dc,
                        0,
                        0,
                        v.width as i32,
                        v.height as i32,
                        screen,
                        if client_dc { 0 } else { v.left },
                        if client_dc { 0 } else { v.top },
                        SRCCOPY,
                    );
                    let still_foreground = GetForegroundWindow() == hwnd;
                    let flushed = GdiFlush();
                    if !still_foreground {
                        return Err(NO_GAME);
                    }
                    if copied == 0 || flushed == 0 {
                        return Err("capture-fullscreen-bitmap");
                    }
                    Ok(())
                },
            )?;
            // 32-bit DIB rows are DWORD aligned. Copy before the RAII guard releases the bitmap.
            let bytes =
                std::slice::from_raw_parts(bits.cast::<u8>(), (v.width * v.height * 4) as usize);
            Ok((v, bytes.to_vec()))
        }
    }

    fn ux_viewport(hwnd: HWND, pid: u32, process: &Process) -> Option<ClientViewport> {
        unsafe {
            let mut current = 0;
            GetWindowThreadProcessId(hwnd, &mut current);
            let mut rect: RECT = zeroed();
            let mut origin = POINT { x: 0, y: 0 };
            if current != pid
                || WaitForSingleObject(process.0, 0) != WAIT_TIMEOUT
                || IsWindowVisible(hwnd) == 0
                || IsIconic(hwnd) != 0
                || GetClientRect(hwnd, &mut rect) == 0
                || ClientToScreen(hwnd, &mut origin) == 0
            {
                return None;
            }
            Some(ClientViewport {
                hwnd: hwnd as isize,
                left: origin.x,
                top: origin.y,
                width: rect.right.try_into().ok()?,
                height: rect.bottom.try_into().ok()?,
                foreground: GetForegroundWindow() == hwnd,
            })
        }
    }
    pub(super) fn ux_path(root: &Path, image: &Path) -> bool {
        let ux = |p: &Path| {
            p.file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("LeagueClientUx.exe"))
        };
        ux(image)
            && image.canonicalize().is_ok_and(|path| {
                ux(&path) && root.canonicalize().is_ok_and(|base| path.starts_with(base))
            })
    }
    pub(super) fn capture(
        root: &Path,
        cached: Option<&GameWindow>,
        manual: bool,
    ) -> Result<(ClientViewport, Vec<u8>)> {
        let old =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if old.is_null() {
            return Err("capture-fullscreen-dpi");
        }
        let _dpi = Dpi(old);
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_null() {
            return Err(NO_GAME);
        }
        let discovered;
        let game = if let Some(game) = cached.filter(|w| w.valid()) {
            Some(game)
        } else {
            discovered = fuze_capture::target::discover(root).ok().flatten();
            discovered.as_ref()
        };
        if let Some(game) = game.filter(|w| w.foreground()) {
            return capture_client_viewport(hwnd, false, || game.client_viewport());
        }
        if !manual {
            return Err(NO_GAME);
        }
        unsafe {
            let mut pid = 0;
            if GetForegroundWindow() != hwnd
                || GetWindowThreadProcessId(hwnd, &mut pid) == 0
                || pid == 0
            {
                return Err(NO_GAME);
            }
            let handle = OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            );
            if handle.is_null() {
                return Err(NO_GAME);
            }
            let process = Process(handle);
            let mut buffer = vec![0u16; 32768];
            let mut len = buffer.len() as u32;
            if QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut len) == 0 {
                return Err(NO_GAME);
            }
            let path = String::from_utf16(&buffer[..len as usize]).map_err(|_| NO_GAME)?;
            if !ux_path(root, Path::new(&path)) {
                return Err(NO_GAME);
            }
            capture_client_viewport(hwnd, false, || ux_viewport(hwnd, pid, &process))
        }
    }

    // Tab has no desktop or LeagueClientUx fallback and never enters the log writer.
    pub(crate) fn foreground_game() -> Option<isize> {
        unsafe {
            let hwnd = GetForegroundWindow();
            let mut pid = 0;
            if hwnd.is_null() || GetWindowThreadProcessId(hwnd, &mut pid) == 0 || pid == 0 {
                return None;
            }
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            let process = Process(handle);
            let mut buffer = [0u16; 1024];
            let mut len = buffer.len() as u32;
            if QueryFullProcessImageNameW(process.0, 0, buffer.as_mut_ptr(), &mut len) == 0 {
                return None;
            }
            let path = String::from_utf16(&buffer[..len as usize]).ok()?;
            (Path::new(&path)
                .file_name()?
                .eq_ignore_ascii_case("League of Legends.exe")
                && GetForegroundWindow() == hwnd)
                .then_some(hwnd as isize)
        }
    }

    fn hwnd_client_viewport(hwnd: HWND) -> Option<ClientViewport> {
        unsafe {
            if hwnd.is_null() || IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
                return None;
            }
            let mut rect: RECT = zeroed();
            let mut origin = POINT { x: 0, y: 0 };
            if GetClientRect(hwnd, &mut rect) == 0 || ClientToScreen(hwnd, &mut origin) == 0 {
                return None;
            }
            let width = u32::try_from(rect.right - rect.left).ok()?;
            let height = u32::try_from(rect.bottom - rect.top).ok()?;
            if width < 640 || height < 480 {
                return None;
            }
            Some(ClientViewport {
                hwnd: hwnd as isize,
                left: origin.x,
                top: origin.y,
                width,
                height,
                foreground: GetForegroundWindow() == hwnd,
            })
        }
    }

    #[cfg(test)]
    pub(super) fn bgra_has_lit_pixel(bgra: &[u8], width: u32, height: u32) -> bool {
        if width < 16 || height < 16 {
            return false;
        }
        // Sample a grid across the central 60% where the Tab scoreboard sits.
        let x0 = width / 5;
        let x1 = width - x0;
        let y0 = height / 5;
        let y1 = height - y0;
        let step_x = ((x1 - x0) / 24).max(1);
        let step_y = ((y1 - y0) / 16).max(1);
        let mut lit = 0usize;
        let mut y = y0;
        while y < y1 {
            let mut x = x0;
            while x < x1 {
                let idx = ((y * width + x) as usize) * 4;
                if let Some(px) = bgra.get(idx..idx + 3) {
                    if px[0] > 8 || px[1] > 8 || px[2] > 8 {
                        lit += 1;
                        if lit >= 12 {
                            return true;
                        }
                    }
                }
                x += step_x;
            }
            y += step_y;
        }
        false
    }

    // Tab only. Both sources require the same foreground identity, viewport and session.
    pub(crate) fn capture_tab_hwnd<T>(
        expected_hwnd: isize,
        tab_active: impl Fn() -> bool,
        session_active: impl Fn() -> bool,
        mut validate: impl FnMut(ClientViewport, Vec<u8>) -> Option<T>,
    ) -> Result<(T, bool)> {
        let old =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if old.is_null() {
            return Err("capture-fullscreen-dpi");
        }
        let _dpi = Dpi(old);
        let fg = foreground_game().ok_or(NO_GAME)?;
        if fg != expected_hwnd {
            return Err(NO_GAME);
        }
        let hwnd = expected_hwnd as HWND;
        let v = hwnd_client_viewport(hwnd).filter(valid).ok_or(NO_GAME)?;
        let viewport_ok = || {
            session_active()
                && foreground_game() == Some(expected_hwnd)
                && hwnd_client_viewport(hwnd).is_some_and(|now| {
                    now.foreground
                        && (now.left, now.top, now.width, now.height)
                            == (v.left, v.top, v.width, v.height)
                })
        };
        tab_sources(
            || capture_viewport_compositor(hwnd, v),
            || {
                fuze_capture::snapshot_viewport(v.left, v.top, v.width, v.height)
                    .map_err(|_| "capture-tab-dxgi")
            },
            || tab_active() && viewport_ok(),
            viewport_ok,
            |pixels| validate(v, pixels),
        )
    }

    fn tab_sources<T>(
        gdi: impl FnOnce() -> Result<Vec<u8>>,
        dxgi: impl FnOnce() -> Result<Vec<u8>>,
        before_capture: impl Fn() -> bool,
        after_capture: impl Fn() -> bool,
        mut validate: impl FnMut(Vec<u8>) -> Option<T>,
    ) -> Result<(T, bool)> {
        if !before_capture() {
            return Err(NO_GAME);
        }
        if let Ok(pixels) = gdi() {
            if after_capture() {
                if let Some(frame) = validate(pixels) {
                    return Ok((frame, false));
                }
            }
        }
        if !before_capture() {
            return Err(NO_GAME);
        }
        let pixels = dxgi()?;
        if !after_capture() {
            return Err(NO_GAME);
        }
        validate(pixels)
            .map(|frame| (frame, true))
            .ok_or("capture-tab-board")
    }

    #[test]
    fn semantic_fallback_retries_errors_and_lit_non_boards_only_while_current() {
        for gdi in [Err("gdi"), Ok(vec![255])] {
            assert_eq!(
                tab_sources(
                    || gdi,
                    || Ok(vec![1]),
                    || true,
                    || true,
                    |p| (p == [1]).then_some(1)
                ),
                Ok((1, true))
            );
        }
        assert!(tab_sources(
            || Ok(vec![0]),
            || Ok(vec![0]),
            || true,
            || true,
            |_| None::<()>
        )
        .is_err());
        assert!(tab_sources(|| panic!(), || panic!(), || false, || true, |_| Some(())).is_err());
        assert_eq!(
            tab_sources(|| Ok(vec![1]), || panic!(), || true, || true, |_| Some(())),
            Ok(((), false))
        );
        // Releasing Tab mid-DXGI capture keeps a valid foreground frame as long as session holds.
        let tab_held = std::cell::Cell::new(true);
        assert_eq!(
            tab_sources(
                || Err("gdi"),
                || {
                    tab_held.set(false);
                    Ok(vec![1])
                },
                || tab_held.get(),
                || true,
                |p| (p == [1]).then_some(1)
            ),
            Ok((1, true))
        );
    }

    fn capture_viewport_compositor(hwnd: HWND, v: ClientViewport) -> Result<Vec<u8>> {
        let gdi = unsafe {
            let screen = GetDC(null_mut());
            if screen.is_null() {
                return Err("capture-fullscreen-dc");
            }
            let mut surface = Surface {
                source: null_mut(),
                screen,
                dc: CreateCompatibleDC(screen),
                bitmap: null_mut(),
                previous: null_mut(),
            };
            if surface.dc.is_null() {
                return Err("capture-fullscreen-dc");
            }
            let mut info: BITMAPINFO = zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: v.width as i32,
                biHeight: -(v.height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..zeroed()
            };
            let mut bits = null_mut();
            surface.bitmap =
                CreateDIBSection(surface.dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if surface.bitmap.is_null() || bits.is_null() {
                return Err("capture-fullscreen-bitmap");
            }
            surface.previous = SelectObject(surface.dc, surface.bitmap);
            if surface.previous.is_null() || surface.previous as isize == -1 {
                return Err("capture-fullscreen-select");
            }
            if GetForegroundWindow() != hwnd {
                return Err(NO_GAME);
            }
            let copied = BitBlt(
                surface.dc,
                0,
                0,
                v.width as i32,
                v.height as i32,
                screen,
                v.left,
                v.top,
                SRCCOPY,
            );
            let still_foreground = GetForegroundWindow() == hwnd;
            let flushed = GdiFlush();
            if !still_foreground {
                return Err(NO_GAME);
            }
            if copied == 0 || flushed == 0 {
                return Err("capture-fullscreen-bitmap");
            }
            std::slice::from_raw_parts(bits.cast::<u8>(), (v.width * v.height * 4) as usize)
                .to_vec()
        };
        Ok(gdi)
    }
}
struct Writer {
    directory: PathBuf,
    _lock: File,
    bytes: u64,
    count: usize,
    sequence: u64,
    session: u128,
}
impl Writer {
    fn open(directory: PathBuf) -> Result<Self> {
        crate::runtime_log::directory(&directory)?;
        fs::create_dir_all(&directory).map_err(|_| "capture-log-directory")?;
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(directory.join("captures-v1.lock"))
            .map_err(|_| "capture-log-busy")?;
        let (mut bytes, mut count) = (0, 0);
        for entry in fs::read_dir(&directory).map_err(|_| "capture-log-read")? {
            let entry = entry.map_err(|_| "capture-log-read")?;
            let meta = entry.metadata().map_err(|_| "capture-log-read")?;
            if meta.is_file() {
                bytes += meta.len();
                count += usize::from(entry.path().extension().is_some_and(|x| x == "json"));
            }
        }
        Ok(Self {
            directory,
            _lock: lock,
            bytes,
            count,
            sequence: 0,
            session: timestamp(),
        })
    }
    // Re-read completion markers on the writer thread. Never select files by prefix alone,
    // or trust a path from JSON when deleting a pair.
    fn prune_automatic(&mut self, incoming: u64) -> Result<()> {
        use std::os::windows::fs::MetadataExt;
        let mut pairs = Vec::new();
        for entry in fs::read_dir(&self.directory).map_err(|_| "capture-log-read")? {
            let path = entry.map_err(|_| "capture-log-read")?.path();
            let Some(stem) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_prefix("fullscreen-v1-"))
                .and_then(|n| n.strip_suffix(".json"))
            else {
                continue;
            };
            let mut parts = stem.split('-');
            let (Some(session), Some(pid), Some(sequence), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let (Ok(session), Ok(pid), Ok(sequence)) = (
                session.parse::<u128>(),
                pid.parse::<u32>(),
                sequence.parse::<u64>(),
            ) else {
                continue;
            };
            let image = path.with_extension("png");
            let regular = |path: &Path| {
                fs::symlink_metadata(path)
                    .ok()
                    .filter(|m| m.is_file() && m.file_attributes() & 0x400 == 0)
            };
            let (Some(json_file), Some(png_file)) = (regular(&path), regular(&image)) else {
                continue;
            };
            if json_file.len() > 1024 * 1024 {
                continue;
            }
            let bytes = fs::read(&path).map_err(|_| "capture-log-read")?;
            let Ok(meta) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            if meta["schema"] == 1
                && meta["kind"] == "fullscreen"
                && meta["manual"] == false
                && meta["markedByPlayer"] == false
                && meta["imageFile"].as_str() == image.file_name().and_then(|n| n.to_str())
            {
                pairs.push((
                    (session, pid, sequence),
                    path,
                    image,
                    json_file.len() + png_file.len(),
                ));
            }
        }
        pairs.sort_unstable_by_key(|p| p.0);
        let remove = (pairs.len() + 1).saturating_sub(MAX_AUTOMATIC);
        let freed = pairs.iter().take(remove).map(|p| p.3).sum();
        if self.count.saturating_sub(remove) >= MAX_RECORDS
            || self.bytes.saturating_sub(freed) + incoming > MAX_BYTES
        {
            return Err("capture-log-limit");
        }
        for (_, path, image, size) in pairs.into_iter().take(remove) {
            fs::remove_file(image)
                .and_then(|_| fs::remove_file(path))
                .map_err(|_| "capture-log-prune")?;
            self.count = self.count.saturating_sub(1);
            self.bytes = self.bytes.saturating_sub(size);
        }
        Ok(())
    }
    fn save(&mut self, job: &Job) -> Result<()> {
        let mut png = Cursor::new(Vec::new());
        let fullscreen = matches!(job.sample.pixels, Some(Pixels::Fullscreen(..)));
        if let Some(pixels) = &job.sample.pixels {
            let converted;
            let pixels = match pixels {
                Pixels::Roi(image) => image,
                Pixels::Fullscreen(viewport, bgra) => {
                    converted =
                        image::RgbImage::from_fn(viewport.width, viewport.height, |x, y| {
                            let i = ((y * viewport.width + x) * 4) as usize;
                            image::Rgb([bgra[i + 2], bgra[i + 1], bgra[i]])
                        });
                    &converted
                }
            };
            pixels
                .write_to(&mut png, image::ImageFormat::Png)
                .map_err(|_| "capture-log-png")?;
        }
        let mut metadata = job.sample.metadata.clone();
        if fullscreen {
            metadata["runtimeRevision"] = json!(crate::build_identity::current());
        }
        metadata["markedByPlayer"] = json!(job.marked);
        let prefix = if fullscreen { "fullscreen" } else { "capture" };
        self.sequence += 1;
        let name = format!(
            "{prefix}-v1-{}-{}-{}",
            self.session,
            std::process::id(),
            self.sequence
        );
        metadata["imageFile"] = if png.get_ref().is_empty() {
            Value::Null
        } else {
            json!(format!("{name}.png"))
        };
        let json = serde_json::to_vec_pretty(&metadata).map_err(|_| "capture-log-json")?;
        let size = (json.len() + png.get_ref().len()) as u64;
        if fullscreen && !job.marked {
            self.prune_automatic(size)?;
        }
        if self.count >= MAX_RECORDS || self.bytes + size > MAX_BYTES {
            return Err("capture-log-limit");
        }
        // create_new protects prior sessions and any manually placed files. JSON is the completion marker.
        if !png.get_ref().is_empty() {
            write_new(&self.directory.join(format!("{name}.png")), png.get_ref())?;
        }
        write_new(&self.directory.join(format!("{name}.json")), &json)?;
        self.bytes += size;
        self.count += 1;
        Ok(())
    }
}
fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .and_then(|mut f| f.write_all(bytes))
        .map_err(|_| "capture-log-write")
}

#[cfg(test)]
mod tests {
    use super::*;
    use fuze_capture::native::{DiagnosticPixels, FrameStatus};
    use fuze_contract::titles::Atlas;
    fn known(id: u32) -> Slot {
        Slot::Known {
            id,
            name: id.to_string(),
            confidence: 1.0,
        }
    }

    #[test]
    fn immediate_anomalies_have_independent_fifteen_second_cooldowns() {
        let mut d = AnomalyDetector::default();
        let now = Instant::now();
        let visible = Some(Evidence::Visible);
        let reads = CardSlots::Three([
            TitleRead::StatShard,
            TitleRead::NoCatalog,
            TitleRead::StatShard,
        ]);
        let blank = CardSlots::default();
        let unknown = |d: &mut AnomalyDetector, ms, e| {
            d.observe(
                now + Duration::from_millis(ms),
                e,
                TitleKind::Unknown,
                &reads,
                &blank,
            )
        };
        assert_eq!(unknown(&mut d, 0, Some(Evidence::Partial)), None);
        assert_eq!(unknown(&mut d, 0, visible), Some("no-catalog-visible"));
        let collision = CardSlots::Four([known(7), known(8), Slot::Unreadable, known(7)]);
        let exact = CardSlots::Four([TitleRead::Exact; 4]);
        for (ms, expected) in [(0, Some("duplicate-slot-id")), (1, None)] {
            assert_eq!(
                d.observe(
                    now + Duration::from_millis(ms),
                    visible,
                    TitleKind::Candidate,
                    &exact,
                    &collision
                ),
                expected
            );
        }
        assert_eq!(
            d.failure(Some("worker-timeout"), None, now),
            Some("pipeline-error")
        );
        assert_eq!(d.failure(Some("capture-bitmap"), None, now), None);
        assert_eq!(unknown(&mut d, 14999, visible), None);
        assert_eq!(unknown(&mut d, 15000, visible), Some("no-catalog-visible"));
        assert_eq!(
            d.failure(
                None,
                Some("screen-black-frame"),
                now + Duration::from_secs(15)
            ),
            Some("pipeline-error")
        );
    }

    #[test]
    fn pipeline_errors_include_worker_recovery_and_black_fallback_only() {
        for error in [
            "worker-timeout",
            "worker-result-expired",
            "worker-recovered-use-next-frame",
            "worker-inference-failed",
            "capture-frame",
            "capture-bitmap",
        ] {
            assert_eq!(
                AnomalyDetector::default().failure(Some(error), None, Instant::now()),
                Some("pipeline-error")
            );
        }
        let mut d = AnomalyDetector::default();
        assert_eq!(
            d.failure(Some("overlay-reset"), Some("screen-start"), Instant::now()),
            None
        );
        assert_eq!(
            d.failure(None, Some("screen-black-frame"), Instant::now()),
            Some("pipeline-error")
        );
    }

    #[test]
    fn persistent_requires_uninterrupted_matching_frames_after_hover_or_recovery() {
        let now = Instant::now();
        let visible = Some(Evidence::Visible);
        let healthy = CardSlots::Four([known(1), known(2), known(3), known(4)]);
        let partial = CardSlots::Four([known(1), known(2), known(3), Slot::Unreadable]);
        let blank = fuze_contract::Layout::Four.empty_slots();
        let reads = CardSlots::Four([TitleRead::Empty; 4]);
        for (kind, slots, reason) in [
            (TitleKind::Candidate, &partial, "partial-persistent"),
            (TitleKind::SkillChoice, &partial, "partial-persistent"),
            (TitleKind::Unknown, &blank, "visible-unreadable-persistent"),
        ] {
            let mut d = AnomalyDetector::default();
            let at = |ms| now + Duration::from_millis(ms);
            let bad = |d: &mut AnomalyDetector, ms| d.observe(at(ms), visible, kind, &reads, slots);
            assert_eq!(bad(&mut d, 0), None);
            assert_eq!(bad(&mut d, 899), None);
            assert_eq!(
                d.observe(at(900), visible, TitleKind::Candidate, &reads, &healthy),
                None
            );
            assert_eq!(bad(&mut d, 901), None);
            assert_eq!(
                d.observe(at(1000), Some(Evidence::Absent), kind, &reads, slots),
                None
            );
            assert_eq!(bad(&mut d, 2000), None);
            assert_eq!(
                d.observe(at(2200), visible, TitleKind::StatShard, &reads, &blank),
                None
            );
            assert_eq!(bad(&mut d, 3000), None);
            assert_eq!(bad(&mut d, 3900), Some(reason));
            assert_eq!(bad(&mut d, 18899), None);
            assert_eq!(bad(&mut d, 18900), Some(reason));
        }
    }

    #[test]
    fn shard_frames_never_start_the_unreadable_timer() {
        let mut d = AnomalyDetector::default();
        let now = Instant::now();
        let shards = CardSlots::Three([TitleRead::StatShard; 3]);
        for secs in [0, 1, 20] {
            for kind in [TitleKind::StatShard, TitleKind::Unknown] {
                assert_eq!(
                    d.observe(
                        now + Duration::from_secs(secs),
                        Some(Evidence::Visible),
                        kind,
                        &shards,
                        &CardSlots::default()
                    ),
                    None
                );
            }
        }
        assert!(d.pending.is_none());
    }

    fn viewport() -> ClientViewport {
        ClientViewport {
            hwnd: 1,
            left: -1920,
            top: 20,
            width: 1,
            height: 2,
            foreground: true,
        }
    }

    #[test]
    fn foreground_loss_skips_copy_or_discards_the_copied_frame() {
        use std::cell::Cell;
        let foreground = Cell::new(false);
        let verified = || foreground.get();
        assert_eq!(
            fullscreen::guarded_copy(verified, || panic!("no pixel access")),
            Err(NO_GAME)
        );
        foreground.set(true);
        assert_eq!(
            fullscreen::guarded_copy(verified, || {
                foreground.set(false);
                Ok(())
            }),
            Err(NO_GAME)
        );
        foreground.set(true);
        assert_eq!(fullscreen::guarded_copy(verified, || Ok(())), Ok(()));
    }
    #[test]
    fn foreground_and_physical_viewport_bounds_are_mandatory() {
        let mut v = viewport();
        assert!(fullscreen::valid(&v));
        v.foreground = false;
        assert!(!fullscreen::valid(&v));
        for (width, height) in [(0, 1), (1, 0), (3841, 1080), (1920, 2161)] {
            assert!(!fullscreen::valid(&ClientViewport {
                width,
                height,
                ..viewport()
            }));
        }
        assert!(fullscreen::valid(&ClientViewport {
            width: 3840,
            height: 2160,
            ..viewport()
        }));
        assert!(!fullscreen::valid(&ClientViewport {
            hwnd: 0,
            ..viewport()
        }));
    }

    #[test]
    fn manual_ux_requires_exact_name_under_canonical_connected_root() {
        let dir = Directory::new();
        let root = dir.0.join("client");
        fs::create_dir_all(&root).unwrap();
        let inside = root.join("LeagueClientUx.exe");
        let outside = dir.0.join("LeagueClientUx.exe");
        let lookalike = root.join("LeagueClientUx.exe.bak");
        for path in [&inside, &outside, &lookalike] {
            fs::write(path, b"fixture").unwrap();
        }
        assert!(fullscreen::ux_path(&root, &inside));
        assert!(!fullscreen::ux_path(&root, &outside));
        assert!(!fullscreen::ux_path(
            &root,
            &root.join("../LeagueClientUx.exe")
        ));
        assert!(!fullscreen::ux_path(&root, &lookalike));
    }

    #[test]
    fn fullscreen_rolls_across_restarts_preserving_manual_roi_and_unrelated_files() {
        let dir = Directory::new();
        fs::create_dir_all(&dir.0).unwrap();
        fs::write(dir.0.join("keep.txt"), b"keep").unwrap();
        let other = dir.0.join("fullscreen-v1-1-2-3.json");
        fs::write(&other, br#"{"manual":false}"#).unwrap();
        fs::write(other.with_extension("png"), b"unrelated").unwrap();
        let job = |index, manual| {
            Job::fullscreen(
                (viewport(), vec![1, 2, 3, 255, 4, 5, 6, 0]),
                manual,
                if manual { "hotkey" } else { "pipeline-error" },
                json!({"index": index}),
            )
        };
        let mut writer = Writer::open(dir.0.clone()).unwrap();
        writer.session = 100;
        writer.save(&job(0, true)).unwrap();
        writer
            .save(&Job {
                sample: Arc::new(frame(&Feed::new())),
                marked: false,
            })
            .unwrap();
        for index in 1..=30 {
            writer.save(&job(index, false)).unwrap();
        }
        drop(writer);
        let mut writer = Writer::open(dir.0.clone()).unwrap();
        for index in 31..=41 {
            writer.save(&job(index, false)).unwrap();
        }
        let mut automatic = Vec::new();
        let mut manual = 0;
        let mut roi = 0;
        let mut bytes = 0;
        let mut pngs = 0;
        for entry in fs::read_dir(&dir.0).unwrap() {
            let entry = entry.unwrap();
            bytes += entry.metadata().unwrap().len();
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "png") {
                pngs += 1;
            }
            if !path.extension().is_some_and(|e| e == "json") || path == other {
                continue;
            }
            let meta: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert!(path.with_extension("png").is_file());
            if meta["kind"] != "fullscreen" {
                roi += 1;
                continue;
            }
            assert!(entry
                .file_name()
                .to_str()
                .unwrap()
                .starts_with("fullscreen-v1-"));
            assert_eq!(meta["schema"], 1);
            assert_eq!(meta["viewport"], json!([-1920, 20, 1, 2]));
            assert_eq!(meta["manual"], meta["markedByPlayer"]);
            if meta["manual"] == true {
                manual += 1;
                assert_eq!(meta["reason"], "hotkey");
                let image = image::open(path.with_extension("png")).unwrap().to_rgb8();
                assert_eq!(image.as_raw(), &[3, 2, 1, 6, 5, 4]);
            } else {
                automatic.push(meta["index"].as_u64().unwrap());
            }
        }
        automatic.sort_unstable();
        assert_eq!(automatic, (12..=41).collect::<Vec<_>>());
        assert_eq!((manual, roi, pngs), (1, 1, 33));
        assert_eq!((writer.count, writer.bytes), (33, bytes));
        assert_eq!(fs::read(dir.0.join("keep.txt")).unwrap(), b"keep");
        assert_eq!(fs::read(other.with_extension("png")).unwrap(), b"unrelated");
        assert!(other.is_file());
    }
    struct Feed {
        titles: Vec<u8>,
        buttons: Vec<u8>,
    }
    impl Feed {
        fn new() -> Self {
            Self {
                titles: [11, 22, 33, 255].repeat(12),
                buttons: [44, 55, 66, 0].repeat(3),
            }
        }
    }
    impl CaptureFeed for Feed {
        fn next(
            &mut self,
            _: Duration,
            _: fuze_contract::Layout,
        ) -> fuze_capture::native::Result<FrameStatus> {
            panic!("diagnostics must not recapture")
        }
        fn titles(&self) -> fuze_capture::native::Result<Atlas<'_>> {
            Ok(Atlas::new(&self.titles, 2, 2)?)
        }
        fn diagnostic_pixels(&self) -> Option<DiagnosticPixels<'_>> {
            Some(DiagnosticPixels {
                buttons: Atlas::new(&self.buttons, 1, 1).unwrap(),
                screen: (1920, 1080),
            })
        }
        fn key(&self) -> (u64, u64) {
            (4, 12)
        }
        fn source(&self) -> &'static str {
            "fixture"
        }
    }
    struct Directory(PathBuf);
    impl Directory {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            Self(std::env::temp_dir().join(format!(
                "fuze-capture-test-{}-{}-{}",
                timestamp(),
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            )))
        }
    }
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn frame(feed: &Feed) -> Sample {
        Sample::frame(
            feed,
            json!({"frame":[4,12], "stage":"ocr", "level":7, "ocr":{"accepted":false,"slots":[{"id":1},null,null]}}),
        )
    }
    fn queued() -> (Control, mpsc::Receiver<Job>) {
        let (tx, rx) = mpsc::sync_channel(2);
        let control = Control::default();
        {
            let mut s = control.0.lock().unwrap();
            s.enabled = true;
            s.sender = Some(tx);
        }
        (control, rx)
    }
    #[test]
    fn normal_session_starts_local_writer_but_offline_never_resolves_personal_directory() {
        let offline = Control::default();
        offline.start_session(true, || panic!("offline must not touch personal paths"));
        assert!(!offline.enabled());
        let directory = Directory::new();
        let control = Control::default();
        control.start_session(false, || Ok(directory.0.clone()));
        assert!(control.enabled());
        control.record(frame(&Feed::new()));
        control.finish();
        assert!(fs::read_dir(&directory.0).unwrap().any(|e| e
            .unwrap()
            .path()
            .extension()
            .is_some_and(|x| x == "json")));
    }
    #[test]
    fn new_failure_is_saved_even_immediately_after_success() {
        let (control, rx) = queued();
        control.record(frame(&Feed::new()));
        rx.recv().unwrap();
        control.record(Sample::without_image(
            json!({"stage":"ocr","error":"worker-timeout"}),
        ));
        assert_eq!(
            rx.try_recv().unwrap().sample.metadata["error"],
            "worker-timeout"
        );
        control.record(Sample::without_image(
            json!({"stage":"ocr","error":"worker-timeout"}),
        ));
        assert!(rx.try_recv().is_err());
    }
    #[test]
    fn same_frame_pixels_survive_png_and_manual_marker_keeps_capture_identity() {
        let directory = Directory::new();
        let mut writer = Writer::open(directory.0.clone()).unwrap();
        let mut feed = Feed::new();
        let sample = Arc::new(frame(&feed));
        feed.titles.fill(0); // the original feed has already advanced
        writer
            .save(&Job {
                sample: sample.clone(),
                marked: true,
            })
            .unwrap();
        let entry = fs::read_dir(&directory.0)
            .unwrap()
            .filter_map(|e| e.ok())
            .find(|e| e.path().extension().is_some_and(|x| x == "json"))
            .unwrap();
        let metadata: Value = serde_json::from_slice(&fs::read(entry.path()).unwrap()).unwrap();
        assert_eq!(metadata["frame"], json!([4, 12]));
        assert_eq!(
            metadata["capturedAtUnixMs"],
            sample.metadata["capturedAtUnixMs"]
        );
        assert_eq!(
            metadata["runtimeRevision"],
            sample.metadata["runtimeRevision"]
        );
        assert_eq!(metadata["markedByPlayer"], true);
        let png = image::open(directory.0.join(metadata["imageFile"].as_str().unwrap()))
            .unwrap()
            .to_rgb8();
        assert_eq!(png.dimensions(), (6, 3));
        assert_eq!(png.get_pixel(5, 1).0, [33, 22, 11]);
        assert_eq!(png.get_pixel(2, 2).0, [66, 55, 44]);
        assert_eq!(png.get_pixel(3, 2).0, [0, 0, 0]);
    }
    #[test]
    fn opt_in_deduplication_manual_mark_and_failure_never_reuse_stale_pixels() {
        let disabled = Control::default();
        disabled.record(frame(&Feed::new()));
        assert!(!disabled.enabled());
        assert!(disabled.0.lock().unwrap().latest.is_none());
        let (control, rx) = queued();
        control.record(frame(&Feed::new()));
        assert!(rx.recv().unwrap().sample.pixels.is_some());
        control.record(frame(&Feed::new()));
        assert!(rx.try_recv().is_err());
        control.record(Sample::without_image(
            json!({"stage":"capture-no-frame","error":"capture-frame"}),
        ));
        assert!(!rx.recv().unwrap().marked); // new failure bypasses the normal sample cooldown
        control.mark_recent().unwrap();
        let marked = rx.recv().unwrap();
        assert!(marked.marked);
        assert!(marked.sample.pixels.is_none());
        assert_eq!(marked.sample.metadata["hasImage"], false);
        control.enable(false).unwrap();
        assert!(control.mark_recent().is_err());
        assert!(control.0.lock().unwrap().latest.is_none());
    }
    #[test]
    fn changed_and_periodic_states_are_retained_and_full_queue_does_not_block() {
        let (control, rx) = queued();
        control.record(frame(&Feed::new()));
        {
            control.0.lock().unwrap().signature.as_mut().unwrap().1 -= Duration::from_secs(3);
        }
        control.record(Sample::without_image(
            json!({"stage":"pixel-gate","level":7}),
        ));
        {
            control.0.lock().unwrap().signature.as_mut().unwrap().1 -= Duration::from_secs(31);
        }
        control.record(Sample::without_image(
            json!({"stage":"pixel-gate","level":7}),
        ));
        assert_eq!(control.0.lock().unwrap().dropped, 1);
        assert_eq!(rx.recv().unwrap().sample.metadata["stage"], "ocr");
        assert_eq!(rx.recv().unwrap().sample.metadata["stage"], "pixel-gate");
        control.record(Sample::without_image(
            json!({"stage":"pixel-gate","level":7}),
        ));
        assert!(rx.try_recv().is_ok());
    }
    #[test]
    fn repeated_failures_capture_every_two_seconds_without_speeding_up_healthy_samples() {
        for metadata in [
            json!({"error":"worker-timeout"}),
            json!({"ocr":{"attempted":true,"accepted":false}}),
            json!({"ocr":{"attempted":true,"accepted":true,"titleKind":"candidate","slots":[{"state":"unreadable"}]}}),
        ] {
            let (control, rx) = queued();
            control.record(Sample::without_image(metadata.clone()));
            rx.recv().unwrap();
            control.record(Sample::without_image(metadata.clone()));
            assert!(rx.try_recv().is_err());
            control.0.lock().unwrap().signature.as_mut().unwrap().1 -= Duration::from_secs(3);
            control.record(Sample::without_image(metadata));
            assert!(rx.try_recv().is_ok());
        }
        let (control, rx) = queued();
        let healthy = json!({"ocr":{"attempted":true,"accepted":true,"titleKind":"stat_shard","slots":[{"state":"unreadable"}]}});
        control.record(Sample::without_image(healthy.clone()));
        rx.recv().unwrap();
        control.0.lock().unwrap().signature.as_mut().unwrap().1 -= Duration::from_secs(3);
        control.record(Sample::without_image(healthy));
        assert!(rx.try_recv().is_err());
    }
    #[test]
    fn writer_limits_lock_and_missing_image_preserve_existing_files() {
        let directory = Directory::new();
        let mut writer = Writer::open(directory.0.clone()).unwrap();
        assert!(Writer::open(directory.0.clone()).is_err());
        fs::write(directory.0.join("keep.txt"), "keep").unwrap();
        let job = Job {
            sample: Arc::new(Sample::without_image(json!({"stage":"capture-no-frame"}))),
            marked: false,
        };
        writer.save(&job).unwrap();
        assert!(!fs::read_dir(&directory.0).unwrap().any(|e| e
            .unwrap()
            .path()
            .extension()
            .is_some_and(|x| x == "png")));
        writer.count = MAX_RECORDS;
        assert_eq!(writer.save(&job), Err("capture-log-limit"));
        writer.count = 0;
        writer.bytes = MAX_BYTES;
        assert_eq!(writer.save(&job), Err("capture-log-limit"));
        assert_eq!(
            fs::read_to_string(directory.0.join("keep.txt")).unwrap(),
            "keep"
        );
    }
    #[test]
    fn disabled_probe_never_discovers_or_captures_game() {
        let mut probe = Probe::default();
        probe.root = Some(PathBuf::from("does-not-exist"));
        assert!(!probe.begin());
        assert!(probe.next_discovery.is_none());
        assert!(probe.next_sample.is_none());
        assert!(!probe.visible(Default::default()));
    }
    #[test]
    fn background_writer_flushes_accepted_samples_on_shutdown() {
        let directory = Directory::new();
        let control = Control::default();
        control.enable_at(directory.0.clone()).unwrap();
        control.record(frame(&Feed::new()));
        control.finish();
        assert!(!control.enabled());
        assert_eq!(control.0.lock().unwrap().saved, 1);
        assert!(control.0.lock().unwrap().error.is_none());
        assert!(!Control::default().enabled());
        assert!(Writer::open(directory.0.clone()).is_ok());
    }
    #[test]
    fn tab_black_frame_detector_triggers_dxgi_fallback_only_on_dark_buffers() {
        let mut dark = vec![0u8; 640 * 480 * 4];
        assert!(!fullscreen::bgra_has_lit_pixel(&dark, 640, 480));
        // Paint bright pixels in the central scoreboard band.
        for y in 150..300 {
            for x in 200..440 {
                let idx = (y * 640 + x) * 4;
                dark[idx] = 80;
                dark[idx + 1] = 120;
                dark[idx + 2] = 160;
            }
        }
        assert!(fullscreen::bgra_has_lit_pixel(&dark, 640, 480));
    }
}
