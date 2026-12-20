//! Separate updater process UI (Direct2D + DirectWrite Hextech-Obsidian window);
//! all network and install work stays on its worker thread.
use crate::update_ui::{self, ButtonId, ErrorModel, Renderer, UiModel, HEADER_H, WIN_H, WIN_W};
use std::{
    fs,
    path::PathBuf,
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, AtomicIsize, AtomicU64, AtomicU8, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*, Graphics::Gdi::*, System::LibraryLoader::GetModuleHandleW,
    UI::HiDpi::GetDpiForWindow, UI::Input::KeyboardAndMouse::*, UI::Shell::ShellExecuteW,
    UI::WindowsAndMessaging::*,
};

#[cfg(test)]
pub(crate) static TEST_STATE: Mutex<()> = Mutex::new(());
pub static CANCEL: AtomicBool = AtomicBool::new(false);
pub static STAGE: AtomicU8 = AtomicU8::new(0);
pub static OWNER: AtomicIsize = AtomicIsize::new(0);
// Only the separate updater uses these counters. No timer or IO in the game loop.
static BYTES: AtomicU64 = AtomicU64::new(0);
static PHASE_START: AtomicU64 = AtomicU64::new(0);
pub static ERROR_SHOWN: AtomicBool = AtomicBool::new(false);
static STAGED_READY: AtomicBool = AtomicBool::new(false);
static FILES: Mutex<(usize, usize, String, Vec<String>)> =
    Mutex::new((0, 0, String::new(), Vec::new()));
static ROUTE: Mutex<String> = Mutex::new(String::new());
static VERSIONS: Mutex<(String, String)> = Mutex::new((String::new(), String::new()));
static STAGED_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
static TARGET_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
static LAST_ERROR_MESSAGE: Mutex<String> = Mutex::new(String::new());

const RELEASES_URL: &str = "https://github.com/ye602a/fuze-assistant/releases/latest";

pub fn begin_files(total: usize) {
    if let Ok(mut f) = FILES.lock() {
        *f = (0, total, String::new(), Vec::new());
    }
}
pub fn file_started(path: &std::path::Path) {
    if let Ok(mut f) = FILES.lock() {
        f.2 = path.to_string_lossy().into_owned();
    }
}
pub fn file_finished(path: &std::path::Path) {
    if let Ok(mut f) = FILES.lock() {
        f.0 += 1;
        f.3.push(format!("已完成 {}", path.display()));
    }
}
pub fn set_route(label: &str) {
    if let Ok(mut r) = ROUTE.lock() {
        r.clear();
        r.push_str(label);
    }
}
pub fn current_route() -> String {
    ROUTE
        .lock()
        .ok()
        .map(|r| r.clone())
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| "GitHub 官方直连".into())
}
pub fn set_versions(from: Option<&str>, to: Option<&str>) {
    if let Ok(mut v) = VERSIONS.lock() {
        v.0 = from.unwrap_or_default().to_owned();
        v.1 = to.unwrap_or_default().to_owned();
    }
}
pub fn set_staged_ready(ready: bool) {
    STAGED_READY.store(ready, Ordering::Release);
}
pub fn is_staged_ready() -> bool {
    STAGED_READY.load(Ordering::Acquire)
}
pub fn set_staged_dir(path: Option<PathBuf>) {
    if let Ok(mut dir) = STAGED_DIR.lock() {
        *dir = path;
    }
}
pub fn set_target_dir(path: Option<PathBuf>) {
    if let Ok(mut dir) = TARGET_DIR.lock() {
        *dir = path;
    }
}
fn resolve_target_dir() -> Option<PathBuf> {
    TARGET_DIR
        .lock()
        .ok()
        .and_then(|d| d.clone())
        .filter(|p| p.is_dir())
        .or_else(|| {
            STAGED_DIR
                .lock()
                .ok()
                .and_then(|d| d.clone())
                .and_then(|p| p.parent().map(PathBuf::from))
                .filter(|p| p.is_dir())
        })
        .or_else(|| crate::managed_install::root().ok().filter(|p| p.is_dir()))
}

static SIZE: AtomicU64 = AtomicU64::new(0);
static REUSE: AtomicU64 = AtomicU64::new(0);
static MODE: AtomicU8 = AtomicU8::new(0);
static FULL_MODE: AtomicU8 = AtomicU8::new(2);
pub fn reset_transfer() {
    BYTES.store(0, Ordering::Relaxed);
    PHASE_START.store(0, Ordering::Relaxed);
    SIZE.store(0, Ordering::Relaxed);
    REUSE.store(0, Ordering::Relaxed);
    FULL_MODE.store(2, Ordering::Relaxed);
    MODE.store(0, Ordering::Release);
}
pub fn transfer_event(event: crate::update_channel::TransferEvent) {
    use crate::update_channel::TransferEvent::*;
    match event {
        Files { size, reuse } => {
            if MODE.load(Ordering::Acquire) != 6 {
                PHASE_START.store(BYTES.load(Ordering::Relaxed), Ordering::Relaxed);
            }
            SIZE.store(size, Ordering::Relaxed);
            REUSE.store(reuse, Ordering::Relaxed);
            MODE.store(6, Ordering::Release);
        }
        Delta { size, reuse } => {
            if MODE.load(Ordering::Acquire) != 1 {
                PHASE_START.store(BYTES.load(Ordering::Relaxed), Ordering::Relaxed);
            }
            SIZE.store(size, Ordering::Relaxed);
            REUSE.store(reuse, Ordering::Relaxed);
            MODE.store(1, Ordering::Release);
        }
        Full { size, fallback } => {
            PHASE_START.store(BYTES.load(Ordering::Relaxed), Ordering::Relaxed);
            SIZE.store(size, Ordering::Relaxed);
            REUSE.store(0, Ordering::Relaxed);
            FULL_MODE.store(if fallback { 3 } else { 2 }, Ordering::Relaxed);
            MODE.store(if fallback { 3 } else { 2 }, Ordering::Release);
        }
        Verify => MODE.store(4, Ordering::Release),
    }
}
/// Count accepted package bytes, including a failed delta attempt before fallback.
/// This deliberately excludes response headers, TLS overhead and the small blockmap.
pub struct Counted<'a>(pub &'a mut dyn std::io::Write);
pub fn received(count: u64) {
    BYTES.fetch_add(count, Ordering::Relaxed);
}
pub fn resume_prefix(bytes: u64) {
    REUSE.store(bytes, Ordering::Relaxed);
    // Full fallback is still a full-package path; only its transport resumes.
    MODE.store(
        if bytes > 0 {
            5
        } else {
            FULL_MODE.load(Ordering::Relaxed)
        },
        Ordering::Release,
    );
}
impl std::io::Write for Counted<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let count = self.0.write(bytes)?;
        received(count as u64);
        Ok(count)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct View {
    stage: u8,
    mode: u8,
    received: u64,
    size: u64,
    reuse: u64,
}
fn snapshot() -> View {
    let mode = MODE.load(Ordering::Acquire);
    View {
        stage: STAGE.load(Ordering::Acquire),
        mode,
        received: BYTES
            .load(Ordering::Relaxed)
            .saturating_sub(PHASE_START.load(Ordering::Relaxed)),
        size: SIZE.load(Ordering::Relaxed),
        reuse: REUSE.load(Ordering::Relaxed),
    }
}
fn mib(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / 1048576.0)
}
pub fn transfer_summary(mode: &str, received: u64) -> String {
    translated(
        "{} · 已接收包数据 {} MiB",
        &[
            crate::i18n::text(if mode == "delta" {
                "差分更新"
            } else {
                "全量更新"
            })
            .into(),
            mib(received),
        ],
    )
}
pub fn received_bytes() -> u64 {
    BYTES.load(Ordering::Relaxed)
}
pub fn cancelled() -> bool {
    CANCEL.load(Ordering::Acquire)
}
fn wide(s: &str) -> Vec<u16> {
    crate::i18n::text(s).encode_utf16().chain(Some(0)).collect()
}
fn wide_raw(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

const PRESENT_FOR_HANDOFF: u32 = WM_APP + 41;
const QUERY_PROGRESS: u32 = WM_APP + 42;
const CANCEL_UPDATE: u32 = WM_APP + 43;

/// Bring the native updater window onto screen before closing FUZE.
/// Succeeds whenever the window is visible and not minimized; Windows foreground-lock refusal
/// never aborts an already-verified update.
pub fn present_for_handoff() -> crate::Result<()> {
    let hwnd = OWNER.load(Ordering::Acquire) as HWND;
    if hwnd.is_null() {
        return Err("update-window-not-ready");
    }
    let mut reply = 0usize;
    let sent = unsafe {
        SendMessageTimeoutW(
            hwnd,
            PRESENT_FOR_HANDOFF,
            0,
            0,
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            3000,
            &mut reply,
        )
    };
    if sent == 0 || reply != 1 {
        return Err("update-window-not-ready");
    }
    Ok(())
}

/// Stage 2 modes: 0 planning, 1 delta, 2 full, 3 fallback, 4 verifying,
/// 5 resume, 6 direct files. Byte counters use compressed transport units.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct LiveProgress {
    pub stage: u8,
    pub mode: u8,
    pub permille: u32,
    pub received: u64,
    pub reuse: u64,
    pub size: u64,
    pub speed_bps: u64,
    pub error: Option<String>,
    #[serde(default)]
    pub route: Option<String>,
    #[serde(default)]
    pub staged_ready: bool,
}

fn status_path(pid: u32) -> PathBuf {
    std::env::temp_dir().join(format!("fuze-update-status-{pid}.json"))
}

pub fn process_live_progress(pid: u32) -> Option<LiveProgress> {
    let bytes = crate::update_channel::bounded(&status_path(pid), 4096).ok()?;
    let status: LiveProgress = serde_json::from_slice(&bytes).ok()?;
    (status.permille <= 1000).then_some(status)
}

struct StatusFile(PathBuf);
impl StatusFile {
    fn publish(&self, view: View, speed: u64, error: Option<&str>) {
        use std::io::Write;
        let status = LiveProgress {
            stage: view.stage,
            mode: view.mode,
            permille: PERMILLE.load(Ordering::Relaxed) as u32,
            received: view.received,
            reuse: view.reuse,
            size: view.size,
            speed_bps: speed,
            error: error.map(str::to_owned),
            route: Some(current_route()),
            staged_ready: is_staged_ready(),
        };
        // A reader sees either complete snapshot. IPC failure must never abort installation.
        let Ok(bytes) = serde_json::to_vec(&status) else {
            return;
        };
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let tmp = self.0.with_extension(format!("{stamp}.tmp"));
        let Ok(mut file) = fs::File::create_new(&tmp) else {
            return;
        };
        let written = file.write_all(&bytes).is_ok();
        drop(file);
        if !written || fs::rename(&tmp, &self.0).is_err() {
            let _ = fs::remove_file(tmp);
        }
    }
}
impl Drop for StatusFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Returns true only if the target updater accepted cancellation before handoff.
pub fn request_cancel(pid: u32) -> bool {
    unsafe {
        let mut hwnd = null_mut();
        let class = wide("FuzeRustUpdateProgress");
        loop {
            hwnd = FindWindowExW(null_mut(), hwnd, class.as_ptr(), null());
            if hwnd.is_null() {
                return false;
            }
            let mut owner = 0;
            GetWindowThreadProcessId(hwnd, &mut owner);
            if owner == pid {
                let mut accepted = 0;
                return SendMessageTimeoutW(
                    hwnd,
                    CANCEL_UPDATE,
                    0,
                    0,
                    SMTO_ABORTIFHUNG | SMTO_BLOCK,
                    500,
                    &mut accepted,
                ) != 0
                    && accepted == 1;
            }
        }
    }
}

static PERMILLE: AtomicU64 = AtomicU64::new(0);
/// Returns stage and real per-mille progress from this updater's window only.
pub fn process_progress(pid: u32) -> Option<(u8, u32)> {
    struct Query {
        pid: u32,
        result: Option<(u8, u32)>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> BOOL {
        let q = &mut *(data as *mut Query);
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid != q.pid {
            return 1;
        }
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
        if String::from_utf16_lossy(&class[..n.max(0) as usize]) != "FuzeRustUpdateProgress" {
            return 1;
        }
        let mut reply = 0;
        if SendMessageTimeoutW(hwnd, QUERY_PROGRESS, 0, 0, SMTO_ABORTIFHUNG, 30, &mut reply) != 0
            && reply > 0
        {
            q.result = Some(((reply >> 16) as u8, ((reply & 0xffff) - 1) as u32));
        }
        0
    }
    let mut q = Query { pid, result: None };
    unsafe {
        EnumWindows(Some(visit), &mut q as *mut Query as LPARAM);
    }
    q.result
}

#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmSetWindowAttribute(
        hwnd: HWND,
        attribute: u32,
        value: *const std::ffi::c_void,
        size: u32,
    ) -> i32;
}

struct WindowState {
    renderer: Option<Renderer>,
    model: UiModel,
    scale: f32,
    phys_w: u32,
    phys_h: u32,
    retry_clicked: bool,
    close_fuze_clicked: bool,
    close_worker:
        Option<std::sync::mpsc::Receiver<crate::Result<crate::in_place_update::CloseReport>>>,
    copied_until: Option<Instant>,
    diag_full: String,
    tracking_mouse: bool,
}

fn dip_from_lparam(l: LPARAM, scale: f32) -> (f32, f32) {
    let x = (l as i32 & 0xffff) as i16 as f32 / scale;
    let y = ((l as i32 >> 16) & 0xffff) as i16 as f32 / scale;
    (x, y)
}

unsafe fn copy_to_clipboard(hwnd: HWND, text: &str) -> bool {
    use windows_sys::Win32::System::{
        DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
        Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
    };
    let units: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    let bytes = units.len() * 2;
    if OpenClipboard(hwnd) == 0 {
        return false;
    }
    let _ = EmptyClipboard();
    let mut copied = false;
    let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
    if !hmem.is_null() {
        let ptr = GlobalLock(hmem) as *mut u16;
        if !ptr.is_null() {
            std::ptr::copy_nonoverlapping(units.as_ptr(), ptr, units.len());
            GlobalUnlock(hmem);
            if !SetClipboardData(13 /* CF_UNICODETEXT */, hmem as HANDLE).is_null() {
                copied = true;
            } else {
                GlobalFree(hmem);
            }
        } else {
            GlobalFree(hmem);
        }
    }
    CloseClipboard();
    copied
}

/// Minimal GDI fallback if Direct2D initialization or painting ever fails, rendering both
/// status text and visible action buttons aligned 1:1 with `update_ui::hit_test`.
unsafe fn paint_gdi_fallback(hwnd: HWND, dc: HDC, model: &UiModel, scale: f32) {
    let mut bounds: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut bounds);
    let brush = GetStockObject(DC_BRUSH);
    SetDCBrushColor(dc, 0x171207); // RGB(7, 18, 23) petrol-obsidian
    FillRect(dc, &bounds, brush);
    SetDCBrushColor(dc, 0x143746); // RGB(70, 55, 20) gold-deep
    FrameRect(dc, &bounds, brush);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, 0xc8e8f5); // RGB(245, 232, 200) gold-bright
    let text = if let Some(err) = &model.error {
        format!(
            "{}\r\n\r\n{}\r\n{}\r\n\r\n{}",
            crate::i18n::text("FUZE · 软件更新"),
            crate::i18n::text(&err.title),
            crate::i18n::text(&err.body),
            err.diag_summary
        )
    } else {
        format!(
            "{}\r\n\r\n{}\r\n{}",
            crate::i18n::text("FUZE · 软件更新"),
            crate::i18n::text(&model.headline),
            crate::i18n::text(&model.subtitle)
        )
    };
    let pad = (24.0 * scale).round() as i32;
    let bottom = (296.0 * scale).round() as i32;
    let mut text_rect = RECT {
        left: pad,
        top: pad,
        right: (bounds.right - pad).max(pad),
        bottom: bottom.min(bounds.bottom - pad).max(pad),
    };
    let w = wide(&text);
    DrawTextW(
        dc,
        w.as_ptr(),
        (w.len().saturating_sub(1)) as i32,
        &mut text_rect,
        DT_LEFT | DT_WORDBREAK,
    );
    // Draw visible action buttons at the exact same scaled rects used by `hit_test`.
    for (rect, label, primary) in update_ui::fallback_buttons(model) {
        let mut r = RECT {
            left: (rect.x * scale).round() as i32,
            top: (rect.y * scale).round() as i32,
            right: ((rect.x + rect.w) * scale).round() as i32,
            bottom: ((rect.y + rect.h) * scale).round() as i32,
        };
        SetDCBrushColor(dc, if primary { 0x888e12 } else { 0x211a0b });
        FillRect(dc, &r, brush);
        SetDCBrushColor(dc, if primary { 0xc5d428 } else { 0x285a78 });
        FrameRect(dc, &r, brush);
        SetTextColor(dc, 0xc8e8f5);
        let lw = wide(&label);
        DrawTextW(
            dc,
            lw.as_ptr(),
            (lw.len().saturating_sub(1)) as i32,
            &mut r,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
    }
}

unsafe fn open_shell_target(hwnd: HWND, target: &str) {
    let op = wide_raw("open");
    let file = wide_raw(target);
    ShellExecuteW(
        hwnd,
        op.as_ptr(),
        file.as_ptr(),
        null(),
        null(),
        SW_SHOWNORMAL,
    );
}

unsafe fn present_window_best_effort(hwnd: HWND) {
    ShowWindow(hwnd, SW_RESTORE);
    ShowWindow(hwnd, SW_SHOW);
    BringWindowToTop(hwnd);
    SetForegroundWindow(hwnd);
    // If Windows foreground-lock refused focus (e.g. user clicked another app during download),
    // gently surface the window in Z-order without stealing keyboard focus or failing handoff.
    if GetForegroundWindow() != hwnd {
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        SetWindowPos(
            hwnd,
            HWND_NOTOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
    InvalidateRect(hwnd, null(), 0);
    UpdateWindow(hwnd);
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState;
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            if !state_ptr.is_null() {
                let st = &mut *state_ptr;
                let d2d_ok = st.renderer.as_mut().is_some_and(|renderer| {
                    renderer
                        .paint(
                            windows::Win32::Foundation::HWND(hwnd),
                            st.phys_w,
                            st.phys_h,
                            &st.model,
                        )
                        .is_ok()
                });
                if !d2d_ok {
                    paint_gdi_fallback(hwnd, dc, &st.model, st.scale);
                }
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_NCHITTEST => {
            if !state_ptr.is_null() {
                let st = &*state_ptr;
                let mut pt = POINT {
                    x: (l as i32 & 0xffff) as i16 as i32,
                    y: ((l as i32 >> 16) & 0xffff) as i16 as i32,
                };
                ScreenToClient(hwnd, &mut pt);
                let dx = pt.x as f32 / st.scale;
                let dy = pt.y as f32 / st.scale;
                if dy >= 0.0 && dy <= HEADER_H && update_ui::hit_test(&st.model, dx, dy).is_none() {
                    return HTCAPTION as LRESULT;
                }
            }
            HTCLIENT as LRESULT
        }
        WM_MOUSEMOVE => {
            if !state_ptr.is_null() {
                let st = &mut *state_ptr;
                if !st.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    TrackMouseEvent(&mut tme);
                    st.tracking_mouse = true;
                }
                let (dx, dy) = dip_from_lparam(l, st.scale);
                let hit = update_ui::hit_test(&st.model, dx, dy);
                if hit != st.model.hover {
                    st.model.hover = hit;
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            0
        }
        windows_sys::Win32::UI::Controls::WM_MOUSELEAVE => {
            if !state_ptr.is_null() {
                let st = &mut *state_ptr;
                st.tracking_mouse = false;
                if st.model.hover.is_some() || st.model.pressed.is_some() {
                    st.model.hover = None;
                    st.model.pressed = None;
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            0
        }
        WM_SETCURSOR => {
            if !state_ptr.is_null() && (l & 0xffff) == HTCLIENT as isize {
                let st = &*state_ptr;
                let id = if st.model.hover.is_some() {
                    IDC_HAND
                } else {
                    IDC_ARROW
                };
                SetCursor(LoadCursorW(null_mut(), id));
                return 1;
            }
            DefWindowProcW(hwnd, msg, w, l)
        }
        WM_LBUTTONDOWN => {
            if !state_ptr.is_null() {
                let st = &mut *state_ptr;
                let (dx, dy) = dip_from_lparam(l, st.scale);
                st.model.pressed = update_ui::hit_test(&st.model, dx, dy);
                if st.model.pressed.is_some() {
                    SetCapture(hwnd);
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            0
        }
        WM_LBUTTONUP => {
            if !state_ptr.is_null() {
                let st = &mut *state_ptr;
                let pressed = st.model.pressed.take();
                ReleaseCapture();
                let (dx, dy) = dip_from_lparam(l, st.scale);
                let hit = update_ui::hit_test(&st.model, dx, dy);
                st.model.hover = hit;
                if let Some(btn) = pressed.filter(|b| Some(*b) == hit) {
                    match btn {
                        ButtonId::Minimize => {
                            ShowWindow(hwnd, SW_MINIMIZE);
                        }
                        ButtonId::Close | ButtonId::Cancel => {
                            if STAGE.load(Ordering::Acquire) < 4
                                || ERROR_SHOWN.load(Ordering::Acquire)
                            {
                                CANCEL.store(true, Ordering::Release);
                            }
                        }
                        ButtonId::Retry => {
                            st.retry_clicked = true;
                        }
                        ButtonId::CloseFuze => {
                            st.close_fuze_clicked = true;
                        }
                        ButtonId::CopyDiag => {
                            if copy_to_clipboard(hwnd, &st.diag_full) {
                                st.copied_until = Some(Instant::now() + Duration::from_secs(2));
                                st.model.copied_flash = true;
                            }
                        }
                        ButtonId::OpenFolder => {
                            let target = STAGED_DIR
                                .lock()
                                .ok()
                                .and_then(|d| d.clone())
                                .filter(|p| p.exists())
                                .or_else(|| {
                                    std::env::current_exe()
                                        .ok()
                                        .and_then(|p| p.parent().map(PathBuf::from))
                                });
                            if let Some(dir) = target {
                                open_shell_target(hwnd, &dir.to_string_lossy());
                            }
                        }
                        ButtonId::OpenReleases => {
                            open_shell_target(hwnd, RELEASES_URL);
                        }
                    }
                }
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_DPICHANGED => {
            if !state_ptr.is_null() {
                let st = &mut *state_ptr;
                let dpi = (w & 0xffff) as f32;
                let scale = (dpi / 96.0).max(1.0);
                st.scale = scale;
                st.phys_w = (WIN_W * scale).round() as u32;
                st.phys_h = (WIN_H * scale).round() as u32;
                let suggested = &*(l as *const RECT);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    suggested.left,
                    suggested.top,
                    st.phys_w as i32,
                    st.phys_h as i32,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                if let Some(renderer) = st.renderer.as_mut() {
                    renderer.set_dpi(dpi, st.phys_w, st.phys_h);
                }
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        QUERY_PROGRESS => {
            ((if ERROR_SHOWN.load(Ordering::Acquire) {
                255
            } else {
                STAGE.load(Ordering::Acquire)
            } as usize)
                << 16
                | (PERMILLE.load(Ordering::Relaxed) as usize + 1)) as LRESULT
        }
        CANCEL_UPDATE => {
            if STAGE.load(Ordering::Acquire) >= 4 || ERROR_SHOWN.load(Ordering::Acquire) {
                return 0;
            }
            CANCEL.store(true, Ordering::Release);
            1
        }
        PRESENT_FOR_HANDOFF => {
            if cancelled() {
                return 0;
            }
            if !state_ptr.is_null() {
                let st = &mut *state_ptr;
                st.model.headline = "校验通过 · 正在平滑切换版本".into();
                st.model.subtitle = "正在关闭旧版 FUZE，随后原子替换文件并自动重启".into();
                st.model.indeterminate = true;
            }
            present_window_best_effort(hwnd);
            // Ready whenever the updater window is genuinely visible and not minimized.
            // Never fail a verified update because Windows foreground-lock declined focus.
            (IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0) as LRESULT
        }
        WM_CLOSE => {
            if STAGE.load(Ordering::Acquire) >= 4 && !ERROR_SHOWN.load(Ordering::Acquire) {
                return 0;
            }
            CANCEL.store(true, Ordering::Release);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

pub fn run(work: fn() -> crate::Result<()>) -> crate::Result<()> {
    run_window(work, std::env::var_os("FUZE_UPDATE_READY").is_some())
}

fn parent_exited() -> bool {
    use windows_sys::Win32::System::Threading::*;
    let Some(pid) = std::env::var("FUZE_UPDATE_PARENT")
        .ok()
        .and_then(|p| p.parse::<u32>().ok())
        .filter(|&p| p > 0)
    else {
        return false;
    };
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return GetLastError() == ERROR_INVALID_PARAMETER;
        }
        let exited = WaitForSingleObject(handle, 0) == WAIT_OBJECT_0;
        CloseHandle(handle);
        exited
    }
}

fn format_version_badge() -> String {
    let (from, to) = VERSIONS.lock().map(|v| v.clone()).unwrap_or_default();
    match (from.is_empty(), to.is_empty()) {
        (false, false) => format!("v{from}  →  v{to}"),
        (true, false) => translated("目标版本 v{}", &[to]),
        (false, true) => translated("当前版本 v{}", &[from]),
        (true, true) => crate::i18n::text("正在检测版本").to_owned(),
    }
}

fn build_active_texts(
    view: View,
    speed: f64,
    done: usize,
    total: usize,
) -> (String, String, String, String, String) {
    let headline = match view.stage {
        0 | 1 => "正在检查最新版本".into(),
        2 if view.mode == 4 => "下载完成 · 正在校验完整性".into(),
        2 => match view.mode {
            6 => "正在极速增量下载".into(),
            1 => "正在差分重组下载".into(),
            5 => "正在断点续传下载".into(),
            3 => "正在备用方式全量下载".into(),
            _ => "正在高速并发下载".into(),
        },
        3 => "正在校验并准备更新文件".into(),
        4 => translated(
            "正在替换程序文件（{} / {}）",
            &[done.to_string(), total.max(1).to_string()],
        ),
        5 => "正在关闭旧版 FUZE…".into(),
        6 => "文件替换完成 · 正在启动新版…".into(),
        _ => "正在准备更新".into(),
    };
    let subtitle = match view.stage {
        0 | 1 => "优先直连 GitHub 官方源，网络波动时自动切换加速镜像".into(),
        2 if view.mode == 4 => translated(
            "完整包 {} MiB · 校验通过前不会改动现有程序",
            &[mib(view.size)],
        ),
        2 => {
            let mode_note = match view.mode {
                6 => "文件级并发增量 · 仅下载变动文件",
                1 => "块级差分复用 · 自动跳过未变化数据",
                5 => "已恢复上次下载进度 · 断点续传中",
                3 => "已自动切换至整包并发下载",
                _ => "8 线程分片并发拉取 · 下载期间可随时取消",
            };
            if view.size > 0 {
                translated(
                    "{}（已接收 {} / {} MiB）",
                    &[
                        crate::i18n::text(mode_note).to_owned(),
                        mib(view.received.saturating_add(view.reuse)),
                        mib(view.size),
                    ],
                )
            } else {
                mode_note.into()
            }
        }
        3 => "验证文件完整性与运行库 · 完成后自动无缝切换".into(),
        4 => "原子事务替换中 · 若异常将自动回滚，已下载文件保留".into(),
        5 => "等待主程序释放文件句柄，随后立即完成替换".into(),
        6 => "新版启动健康检查通过后即完成本次升级".into(),
        _ => "下载 → 校验 → 替换文件 → 启动新版".into(),
    };
    let speed_text = if view.stage == 2 && speed > 1024.0 {
        format!("{:.1} MB/s", speed / 1_048_576.0)
    } else if view.stage >= 3 {
        "已完成".into()
    } else {
        "测速中…".into()
    };
    let reuse_text = if view.reuse > 0 {
        translated("跳过 {} MB", &[mib(view.reuse)])
    } else if view.size > 0 {
        translated("总计 {} MB", &[mib(view.size)])
    } else {
        "扫描中…".into()
    };
    let footer_hint = if view.stage >= 4 {
        "正在安全切换程序版本，请勿强制中断…".into()
    } else {
        "更新仅替换程序文件，全部个人设置、战绩与数据完整保留".into()
    };
    (headline, subtitle, speed_text, reuse_text, footer_hint)
}

fn build_error_model(
    error: &str,
    stage: u8,
    done: usize,
    total: usize,
    current: &str,
    recent: &[String],
) -> (ErrorModel, String) {
    let committed_ok = error == "update-commit-cleanup";
    if committed_ok {
        set_staged_ready(false);
    }
    let staged_ready = !committed_ok && is_staged_ready();
    let title = match error {
        "update-network" | "update-cancelled-or-timeout" => "下载连接中断 · 无法连接更新源",
        "update-server-busy" | "update-rate-limited" => "更新服务器暂时繁忙",
        "update-forbidden" | "update-unauthorized" => "更新源访问受限",
        "update-not-found" => "目标版本文件暂不可用",
        "update-proxy-auth" => "系统网络代理需要身份验证",
        "update-final-hash" | "update-file-hash" => "下载文件校验不一致",
        "update-file-in-use" | "install-close-preview-first" => "程序文件仍被占用，未能替换",
        "update-parent-timeout" => "等待旧版 FUZE 退出超时",
        "update-replace-file" => "无法写入目标程序目录",
        "update-release-changed" => "线上已发布更新版本",
        "runtime-required" | "runtime-inspection-failed" => "缺少必需的系统运行库",
        "install-launch" | "install-launch-readiness" | "install-launch-cancelled" => {
            "新版未能通过启动自检，已恢复上一版"
        }
        "update-commit-cleanup" => "新版已安装并启动成功 · 临时备份清理待完成",
        "update-restore-file" => "部分文件回滚受阻，请退出占用程序后重试",
        _ => "本次更新未能完成",
    }
    .to_owned();

    let body = match error {
        "update-network" | "update-cancelled-or-timeout" => {
            "官方源与备用加速线路均未能连通。请检查网络或代理设置后重试，也可点击下方「下载安装包」手动覆盖。"
        }
        "update-server-busy" | "update-rate-limited" => {
            "当前节点限流或繁忙，稍等数秒点击重试即可自动切换可用加速线路继续完成更新。"
        }
        "update-proxy-auth" => "当前系统代理要求账号验证，请检查 Windows 代理设置后重试。",
        "update-final-hash" | "update-file-hash" => {
            "部分下载数据校验不匹配，程序未做任何改动。请点击重试以自动切换线路重新校验下载。"
        }
        "update-file-in-use" | "install-close-preview-first" => {
            "仍有 FUZE 进程或安全软件占用安装目录。请退出托盘中的 FUZE 后点击「立即重试安装」，无需重新下载。"
        }
        "update-parent-timeout" => {
            "旧版 FUZE 未能在限时内退出，尚未改动任何文件。请手动退出 FUZE 后点击「立即重试安装」。"
        }
        "update-replace-file" => {
            "目标安装目录可能缺少写入权限（例如受保护目录）或被杀软拦截。可点击重试，或点击「下载安装包」覆盖修复。"
        }
        "update-release-changed" => {
            "线上已发布更新版本，请返回 FUZE 重新检查更新或点击重试确认新版。"
        }
        "install-launch" | "install-launch-readiness" | "install-launch-cancelled" => {
            "新版未通过启动健康确认，程序文件已自动恢复到上一版。可点击重试，或从原快捷方式启动旧版 FUZE。"
        }
        "update-commit-cleanup" => {
            "新版本已成功启动，仅部分临时备份未能即时清理，下次启动会自动清理，无需重装。"
        }
        "update-restore-file" => {
            "备份已完整保留，请先退出占用目录的程序后重试恢复，或重新下载安装包覆盖。"
        }
        "update-window-not-ready" => {
            "更新窗口未能就绪，旧版 FUZE 保持运行。点击下方按钮即可直接继续安装。"
        }
        _ if stage == 6 => "新版启动异常，程序文件已自动恢复到上一版。可点击重试或从原快捷方式启动。",
        _ if stage < 4 => "现有程序文件未被改动，可点击下方按钮重试或手动下载完整安装包。",
        _ => "可点击重试，或点击「下载安装包」覆盖修复，个人设置与记录不会丢失。",
    }
    .to_owned();

    let phase = crate::i18n::text(phase_label(stage)).to_owned();
    let diag_summary = translated(
        "失败阶段：{} · 代码：{} · 已替换 {} / {}",
        &[phase, error.to_owned(), done.to_string(), total.to_string()],
    );
    let mut full = failure_detail(error, stage, done, total, current, recent);
    if let Some(recovery) = crate::in_place_update::recovery_detail() {
        full.push_str("\r\n");
        full.push_str(&recovery);
    }
    let retry_label = if committed_ok {
        "关闭窗口".into()
    } else if staged_ready {
        "立即重试安装".into()
    } else {
        "换线重试下载".into()
    };
    if let Ok(mut last) = LAST_ERROR_MESSAGE.lock() {
        *last = format!("{title}\n{body}");
    }
    (
        ErrorModel {
            title,
            body,
            staged_ready,
            committed_ok,
            diag_summary,
            retry_label,
            close_notice: None,
            close_busy: false,
        },
        full,
    )
}

fn phase_label(stage: u8) -> &'static str {
    match stage {
        0 | 1 => "检查更新",
        2 => "下载更新",
        3 => "校验更新包",
        4 => "替换文件",
        5 => "等待主程序退出",
        6 => "启动新版",
        _ => "准备更新",
    }
}

fn spawn_worker(
    work: fn() -> crate::Result<()>,
    locale: &'static str,
) -> Arc<Mutex<Option<crate::Result<()>>>> {
    let result = Arc::new(Mutex::new(None));
    let output = result.clone();
    std::thread::spawn(move || {
        crate::i18n::set(locale);
        let r = std::panic::catch_unwind(work).unwrap_or(Err("update-worker-failed"));
        if let Ok(mut slot) = output.lock() {
            *slot = Some(r);
        }
    });
    result
}

fn run_window(work: fn() -> crate::Result<()>, background: bool) -> crate::Result<()> {
    let locale = crate::i18n::locale();
    unsafe {
        // Opt into Per-Monitor V2 DPI awareness before creating the updater HWND so GetDpiForWindow
        // returns true monitor scaling on 125%/150%/200% and mixed-DPI setups.
        let _ = windows_sys::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
        let instance = GetModuleHandleW(null());
        let class = wide("FuzeRustUpdateProgress");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            ..std::mem::zeroed()
        };
        if RegisterClassW(&wc) == 0 {
            return Err("update-window");
        }
        // Center on primary work area
        let mut work_area: RECT = std::mem::zeroed();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut work_area as *mut RECT).cast(), 0);
        let initial_w = WIN_W.round() as i32;
        let initial_h = WIN_H.round() as i32;
        let x = work_area.left + ((work_area.right - work_area.left) - initial_w) / 2;
        let y = work_area.top + ((work_area.bottom - work_area.top) - initial_h) / 2;
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            class.as_ptr(),
            wide("FUZE · 软件更新").as_ptr(),
            WS_POPUP | WS_MINIMIZEBOX | WS_SYSMENU,
            x,
            y,
            initial_w,
            initial_h,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if hwnd.is_null() {
            UnregisterClassW(class.as_ptr(), instance);
            return Err("update-window");
        }
        // Enable native Win11 rounded corners + dark frame where supported
        const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
        const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
        const DWMWCP_ROUND: u32 = 2;
        let dark: BOOL = 1;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const BOOL).cast(),
            std::mem::size_of::<BOOL>() as u32,
        );
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&DWMWCP_ROUND as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );

        let dpi = GetDpiForWindow(hwnd).max(96) as f32;
        let scale = (dpi / 96.0).max(1.0);
        let phys_w = (WIN_W * scale).round() as u32;
        let phys_h = (WIN_H * scale).round() as u32;
        let cx = work_area.left + ((work_area.right - work_area.left) - phys_w as i32) / 2;
        let cy = work_area.top + ((work_area.bottom - work_area.top) - phys_h as i32) / 2;
        SetWindowPos(
            hwnd,
            null_mut(),
            cx,
            cy,
            phys_w as i32,
            phys_h as i32,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );

        let mut renderer = Renderer::new().ok();
        if let Some(r) = renderer.as_mut() {
            r.set_dpi(dpi, phys_w, phys_h);
        }
        let mut state = Box::new(WindowState {
            renderer,
            model: UiModel {
                stage: STAGE.load(Ordering::Acquire),
                mode: 0,
                fraction: 0.0,
                indeterminate: true,
                shimmer_phase: 0.0,
                version_badge: format_version_badge(),
                headline: "正在准备更新".into(),
                subtitle: "下载期间可随时取消，个人数据与设置完整保留".into(),
                speed_text: "测速中…".into(),
                reuse_text: "扫描中…".into(),
                route_text: current_route(),
                footer_hint: "更新仅替换程序文件，全部个人设置、战绩与数据完整保留".into(),
                can_cancel: true,
                can_close: true,
                error: None,
                copied_flash: false,
                hover: None,
                pressed: None,
            },
            scale,
            phys_w,
            phys_h,
            retry_clicked: false,
            close_fuze_clicked: false,
            close_worker: None,
            copied_until: None,
            diag_full: String::new(),
            tracking_mouse: false,
        });
        let state_ptr: *mut WindowState = &mut *state;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);

        if !background {
            ShowWindow(hwnd, SW_SHOWNORMAL);
            ShowWindow(hwnd, SW_SHOW);
            if IsWindowVisible(hwnd) == 0 {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                DestroyWindow(hwnd);
                UnregisterClassW(class.as_ptr(), instance);
                return Err("update-window");
            }
            InvalidateRect(hwnd, null(), 0);
            UpdateWindow(hwnd);
        }
        OWNER.store(hwnd as isize, Ordering::Release);
        PERMILLE.store(0, Ordering::Relaxed);
        let status = StatusFile(status_path(std::process::id()));
        status.publish(snapshot(), 0, None);

        let mut result = spawn_worker(work, locale);
        let mut previous = None;
        let mut failed: Option<(&'static str, Instant)> = None;
        let mut speed_at = Instant::now();
        let mut published_at = speed_at;
        let mut speed_bytes = 0u64;
        let mut speed = 0.0f64;
        let mut anim_at = Instant::now();

        loop {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            // Clear clipboard flash after 2s
            if let Some(until) = state.copied_until {
                if Instant::now() >= until {
                    state.copied_until = None;
                    state.model.copied_flash = false;
                    InvalidateRect(hwnd, null(), 0);
                }
            }

            // Handle active Close-FUZE button click on a non-blocking worker thread.
            if state.close_fuze_clicked {
                state.close_fuze_clicked = false;
                if state.close_worker.is_none() {
                    if let Some(dir) = resolve_target_dir() {
                        if let Some(err) = state.model.error.as_mut() {
                            err.close_busy = true;
                            err.close_notice =
                                Some(("正在安全关闭安装目录内的 FUZE 进程…".into(), false));
                        }
                        let (tx, rx) = std::sync::mpsc::channel();
                        state.close_worker = Some(rx);
                        std::thread::spawn(move || {
                            let _ = tx.send(crate::in_place_update::close_fuze_processes(&dir));
                        });
                        InvalidateRect(hwnd, null(), 0);
                    } else if let Some(err) = state.model.error.as_mut() {
                        err.close_notice =
                            Some(("未定位到 FUZE 安装目录，无法自动关闭进程。".into(), false));
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
            }
            if let Some(rx) = state.close_worker.as_ref() {
                let done = match rx.try_recv() {
                    Ok(res) => Some(res),
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        Some(Err("close-fuze-worker"))
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => None,
                };
                if let Some(res) = done {
                    state.close_worker = None;
                    if let Some(err) = state.model.error.as_mut() {
                        err.close_busy = false;
                        err.close_notice = Some(match res {
                            Ok(r) if r.closed() > 0 && r.failed == 0 => (
                                format!(
                                    "✓ 已关闭 {} 个 FUZE 进程（优雅退出 {} · 强制 {}），点击「{}」即可继续",
                                    r.closed(),
                                    r.closed_graceful,
                                    r.closed_forced,
                                    err.retry_label
                                ),
                                true,
                            ),
                            Ok(r) if r.closed() > 0 => (
                                format!(
                                    "⚠ 已关闭 {} 个 FUZE 进程，仍有 {} 个因权限未能关闭，请手动退出后重试",
                                    r.closed(),
                                    r.failed
                                ),
                                false,
                            ),
                            Ok(r) if r.failed > 0 => (
                                format!(
                                    "⚠ 检测到 {} 个 FUZE 进程权限受限未能关闭，请手动退出托盘图标或以管理员身份运行",
                                    r.failed
                                ),
                                false,
                            ),
                            Ok(_) => (
                                "ℹ 未检测到运行中的 FUZE 进程；如仍报占用，请检查杀毒软件是否锁定目录".into(),
                                true,
                            ),
                            Err(_) => (
                                "⚠ 扫描 FUZE 进程失败，请手动退出托盘中的 FUZE 后再重试".into(),
                                false,
                            ),
                        });
                    }
                    InvalidateRect(hwnd, null(), 0);
                }
            }

            // Handle interactive Retry button click: re-run worker cleanly keeping staged cache!
            if state.retry_clicked && failed.is_some() {
                state.retry_clicked = false;
                failed = None;
                ERROR_SHOWN.store(false, Ordering::Release);
                CANCEL.store(false, Ordering::Release);
                STAGE.store(1, Ordering::Release);
                reset_transfer();
                state.model.error = None;
                state.model.headline = if is_staged_ready() {
                    "正在使用本地已校验文件重试安装…".into()
                } else {
                    "正在切换线路重新尝试更新…".into()
                };
                state.model.indeterminate = true;
                state.model.can_cancel = true;
                state.model.can_close = true;
                speed_at = Instant::now();
                speed_bytes = 0;
                speed = 0.0;
                status.publish(snapshot(), 0, None);
                result = spawn_worker(work, locale);
                InvalidateRect(hwnd, null(), 0);
            }

            if let Some(value) = result.lock().map_err(|_| "update-worker-failed")?.take() {
                if let Err(error) = value {
                    if error == "update-cancelled" {
                        CANCEL.store(true, Ordering::Release);
                    }
                    failed = Some((error, Instant::now()));
                    if !cancelled() {
                        status.publish(snapshot(), 0, Some(error));
                        // Always present the updater window if staged files are ready (never
                        // discard a verified download silently!) or if the parent FUZE exited.
                        if background
                            && IsWindowVisible(hwnd) == 0
                            && (is_staged_ready() || parent_exited())
                        {
                            present_window_best_effort(hwnd);
                        }
                        let stage = STAGE.load(Ordering::Acquire);
                        let (done, total, current, recent) =
                            FILES.lock().map(|f| f.clone()).unwrap_or_default();
                        let (err_model, full_diag) =
                            build_error_model(error, stage, done, total, &current, &recent);
                        state.model.stage = stage;
                        state.model.version_badge = format_version_badge();
                        state.model.can_cancel = false;
                        state.model.can_close = true;
                        state.model.error = Some(err_model);
                        state.diag_full = full_diag;
                        ERROR_SHOWN.store(true, Ordering::Release);
                        InvalidateRect(hwnd, null(), 0);
                    }
                } else {
                    OWNER.store(0, Ordering::Release);
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    DestroyWindow(hwnd);
                    UnregisterClassW(class.as_ptr(), instance);
                    return value;
                }
            }

            if let Some((error, since)) = failed {
                // Hidden updater exits cleanly after letting FUZE read the error (even if
                // present_window_best_effort failed to make it visible), so it can never hang invisibly.
                // Once visible, stay open so the user can click Retry without re-downloading!
                if cancelled()
                    || (IsWindowVisible(hwnd) == 0 && since.elapsed() >= Duration::from_secs(1))
                {
                    OWNER.store(0, Ordering::Release);
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    DestroyWindow(hwnd);
                    UnregisterClassW(class.as_ptr(), instance);
                    return Err(error);
                }
                MsgWaitForMultipleObjects(0, null(), 0, 80, QS_ALLINPUT);
                continue;
            }

            let view = snapshot();
            if speed_at.elapsed() >= Duration::from_millis(250) {
                let bytes = received_bytes();
                speed = bytes.saturating_sub(speed_bytes) as f64 / speed_at.elapsed().as_secs_f64();
                speed_bytes = bytes;
                speed_at = Instant::now();
            }
            let (done, total, _, _) = FILES.lock().map(|f| f.clone()).unwrap_or_default();
            let fraction = if view.stage == 4 || view.stage == 6 {
                if total == 0 {
                    0.0
                } else {
                    done as f64 / total as f64
                }
            } else if view.stage == 2 && view.size > 0 {
                (view.received.saturating_add(view.reuse) as f64 / view.size as f64).min(1.0)
            } else {
                0.0
            };
            PERMILLE.store((fraction * 1000.0) as u64, Ordering::Relaxed);
            if published_at.elapsed() >= Duration::from_millis(250)
                || previous.is_none_or(|p: View| (p.stage, p.mode) != (view.stage, view.mode))
            {
                status.publish(view, speed as u64, None);
                published_at = Instant::now();
            }

            let dt = anim_at.elapsed().as_secs_f32();
            if dt >= 0.033 {
                anim_at = Instant::now();
                state.model.shimmer_phase = (state.model.shimmer_phase + dt * 0.55) % 1.0;
                let (headline, subtitle, speed_text, reuse_text, footer_hint) =
                    build_active_texts(view, speed, done, total);
                state.model.stage = view.stage;
                state.model.mode = view.mode;
                state.model.fraction = fraction as f32;
                state.model.indeterminate = !(view.stage == 2 && view.size > 0 && view.mode != 4)
                    && !(view.stage == 4 && total > 0);
                state.model.version_badge = format_version_badge();
                state.model.headline = if cancelled() {
                    "正在取消更新…".into()
                } else {
                    headline
                };
                state.model.subtitle = if cancelled() {
                    "等待当前请求安全结束，现有版本与数据不受影响".into()
                } else {
                    subtitle
                };
                state.model.speed_text = speed_text;
                state.model.reuse_text = reuse_text;
                state.model.route_text = current_route();
                state.model.footer_hint = footer_hint;
                state.model.can_cancel = view.stage < 4 && !cancelled();
                state.model.can_close = view.stage < 4;
                if IsWindowVisible(hwnd) != 0 {
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            previous = Some(view);
            MsgWaitForMultipleObjects(0, null(), 0, 33, QS_ALLINPUT);
        }
    }
}

fn failure_detail(
    error: &str,
    stage: u8,
    done: usize,
    total: usize,
    current: &str,
    recent: &[String],
) -> String {
    let phase = crate::i18n::text(phase_label(stage)).to_owned();
    translated(
        "失败阶段：{}\r\n错误代码：{}\r\n已替换 {} / {} 个文件\r\n{}\r\n{}",
        &[
            phase,
            error.to_owned(),
            done.to_string(),
            total.to_string(),
            current.to_owned(),
            recent.join("\r\n"),
        ],
    )
}

/// The launching desktop supplies its resolved language. Standalone commands use saved settings.
pub fn init_locale() {
    let locale = std::env::var("FUZE_UPDATE_LOCALE")
        .ok()
        .filter(|l| ["zh-CN", "zh-TW", "en-US"].contains(&l.as_str()))
        .or_else(|| {
            crate::preferences::path()
                .ok()
                .and_then(|p| crate::preferences::read(&p).ok())
                .map(|p| p.locale)
        })
        .unwrap_or_else(|| "zh-CN".into());
    crate::i18n::set(&locale);
}
pub fn translated(template: &str, values: &[String]) -> String {
    let mut parts = crate::i18n::text(template).split("{}");
    let mut output = parts.next().unwrap_or_default().to_owned();
    for (part, value) in parts.zip(values) {
        output.push_str(value);
        output.push_str(part);
    }
    output
}

#[cfg(test)]
mod tests {
    #[test]
    fn failure_details_preserve_stage_code_and_file() {
        let text = super::failure_detail("update-replace-file", 4, 2, 5, "FUZE.exe", &[]);
        assert!(text.contains("替换文件"));
        assert!(text.contains("update-replace-file"));
        assert!(text.contains("2 / 5"));
        assert!(text.contains("FUZE.exe"));
    }

    #[test]
    fn live_snapshot_and_cancel_reach_only_the_hidden_updater_before_handoff() {
        use super::*;
        use std::{os::windows::process::CommandExt, process::Command};
        const FIXTURE: &str = "fuze-hidden-ipc-fixture";
        if std::env::var("FUZE_UPDATE_READY").as_deref() == Ok(FIXTURE) {
            fn work() -> crate::Result<()> {
                let hwnd = OWNER.load(Ordering::Acquire) as HWND;
                assert!(!hwnd.is_null() && unsafe { IsWindowVisible(hwnd) == 0 });
                STAGE.store(4, Ordering::Release);
                assert!(!request_cancel(std::process::id()));
                assert!(!cancelled());
                transfer_event(crate::update_channel::TransferEvent::Files {
                    size: 1000,
                    reuse: 250,
                });
                received(500);
                STAGE.store(2, Ordering::Release);
                let deadline = Instant::now() + Duration::from_secs(8);
                while !cancelled() {
                    assert!(Instant::now() < deadline, "no cancellation received");
                    std::thread::sleep(Duration::from_millis(20));
                }
                assert_eq!(unsafe { IsWindowVisible(hwnd) }, 0);
                Err("update-cancelled")
            }
            assert_eq!(run(work), Err("update-cancelled"));
            return;
        }
        let mut child = Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("update_progress::tests::live_snapshot_and_cancel_reach_only_the_hidden_updater_before_handoff")
            .env("FUZE_UPDATE_READY", FIXTURE)
            .env_remove("FUZE_UPDATE_PARENT")
            .stdout(std::process::Stdio::null())
            .creation_flags(0x08000000)
            .spawn()
            .unwrap();
        let pid = child.id();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut live = None;
        while Instant::now() < deadline && child.try_wait().unwrap().is_none() {
            live = process_live_progress(pid).filter(|p| p.speed_bps > 0 && p.stage == 2);
            if live.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let legacy = process_progress(pid);
        let wrong_pid = request_cancel(u32::MAX);
        let accepted = request_cancel(pid);
        let result = child.wait().unwrap();
        let live = live.expect("no live progress");
        assert_eq!((live.stage, live.mode, live.permille), (2, 6, 750));
        assert_eq!((live.received, live.reuse, live.size), (500, 250, 1000));
        assert_eq!(live.error, None);
        assert_eq!(legacy, Some((2, 750)));
        assert!(!wrong_pid && accepted && result.success());
        assert!(process_live_progress(pid).is_none());
        assert!(!request_cancel(pid));
    }

    #[test]
    fn hidden_error_is_published_and_exits_without_a_manual_close() {
        let _state = super::TEST_STATE.lock().unwrap();
        use super::*;
        CANCEL.store(false, Ordering::Release);
        STAGE.store(2, Ordering::Release);
        ERROR_SHOWN.store(false, Ordering::Release);
        set_staged_ready(false);
        let observer = std::thread::spawn(|| {
            let deadline = Instant::now() + Duration::from_secs(4);
            while Instant::now() < deadline {
                if let Some(p) =
                    process_live_progress(std::process::id()).filter(|p| p.error.is_some())
                {
                    let hwnd = OWNER.load(Ordering::Acquire) as HWND;
                    return (
                        p.error,
                        !hwnd.is_null() && unsafe { IsWindowVisible(hwnd) == 0 },
                    );
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            CANCEL.store(true, Ordering::Release);
            (None, false)
        });
        let result = run_window(|| Err("update-file-hash"), true);
        let observed = observer.join().unwrap();
        CANCEL.store(false, Ordering::Release);
        ERROR_SHOWN.store(false, Ordering::Release);
        STAGE.store(0, Ordering::Release);
        assert_eq!(result, Err("update-file-hash"));
        assert_eq!(observed, (Some("update-file-hash".into()), true));
        assert!(!status_path(std::process::id()).exists());
    }

    #[test]
    fn handoff_succeeds_from_hidden_window_even_without_os_foreground_focus() {
        let _state = super::TEST_STATE.lock().unwrap();
        use super::*;
        CANCEL.store(false, Ordering::Release);
        STAGE.store(3, Ordering::Release);
        ERROR_SHOWN.store(false, Ordering::Release);
        set_staged_ready(true);
        fn handoff_work() -> crate::Result<()> {
            present_for_handoff()?;
            let hwnd = OWNER.load(Ordering::Acquire) as HWND;
            assert!(unsafe { IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 });
            Ok(())
        }
        let res = run_window(handoff_work, true);
        set_staged_ready(false);
        STAGE.store(0, Ordering::Release);
        CANCEL.store(false, Ordering::Release);
        assert_eq!(res, Ok(()));
    }

    #[test]
    fn restart_failure_keeps_progress_visible_until_closed() {
        let _state = super::TEST_STATE.lock().unwrap();
        use super::*;
        CANCEL.store(false, Ordering::Release);
        ERROR_SHOWN.store(false, Ordering::Release);
        STAGE.store(6, Ordering::Release);
        set_staged_ready(true);
        fn blocked_restart() -> crate::Result<()> {
            Err("install-launch-readiness")
        }
        let observer = std::thread::spawn(|| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !ERROR_SHOWN.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let hwnd = OWNER.load(Ordering::Acquire) as HWND;
            let visible = !hwnd.is_null() && unsafe { IsWindowVisible(hwnd) != 0 };
            let message = LAST_ERROR_MESSAGE
                .lock()
                .map(|m| m.clone())
                .unwrap_or_default();
            CANCEL.store(true, Ordering::Release);
            (visible, message)
        });
        assert_eq!(run(blocked_restart), Err("install-launch-readiness"));
        let (visible, message) = observer.join().unwrap();
        assert!(visible);
        assert!(message.contains("自动恢复到上一版"), "{message}");
        OWNER.store(0, Ordering::Release);
        assert_eq!(present_for_handoff(), Err("update-window-not-ready"));
        set_staged_ready(false);
        CANCEL.store(false, Ordering::Release);
        ERROR_SHOWN.store(false, Ordering::Release);
        STAGE.store(0, Ordering::Release);
    }

    #[test]
    fn native_update_window_is_visible_and_finishes_without_system_input() {
        let _state = super::TEST_STATE.lock().unwrap();
        use super::*;
        static VISIBLE: AtomicBool = AtomicBool::new(false);
        static PROGRESS: AtomicBool = AtomicBool::new(false);
        fn fixture() -> crate::Result<()> {
            let hwnd = OWNER.load(Ordering::Acquire) as HWND;
            VISIBLE.store(unsafe { IsWindowVisible(hwnd) != 0 }, Ordering::Release);
            STAGE.store(2, Ordering::Release);
            std::thread::sleep(std::time::Duration::from_millis(150));
            for _ in 0..20 {
                if process_progress(std::process::id()).map(|p| p.0) == Some(2) {
                    PROGRESS.store(true, Ordering::Release);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            begin_files(1);
            STAGE.store(4, Ordering::Release);
            file_started(std::path::Path::new("fixture.txt"));
            file_finished(std::path::Path::new("fixture.txt"));
            std::thread::sleep(std::time::Duration::from_millis(150));
            Ok(())
        }
        CANCEL.store(false, Ordering::Release);
        STAGE.store(0, Ordering::Release);
        run(fixture).unwrap();
        assert!(VISIBLE.load(Ordering::Acquire));
        assert!(PROGRESS.load(Ordering::Acquire));
        STAGE.store(0, Ordering::Release);
    }

    #[test]
    fn hextech_d2d_updater_renders_active_and_preserved_error_states() {
        use super::update_ui::*;
        let renderer = Renderer::new().expect("d2d renderer");
        let active = UiModel {
            stage: 2,
            mode: 6,
            fraction: 0.684,
            indeterminate: false,
            shimmer_phase: 0.42,
            version_badge: "v0.8.1  →  v0.8.2".into(),
            headline: "正在极速增量下载".into(),
            subtitle: "文件级并发增量 · 仅下载变动文件（已接收 71.8 / 75.6 MiB）".into(),
            speed_text: "14.6 MB/s".into(),
            reuse_text: "跳过 68.4 MB".into(),
            route_text: "GitHub 官方直连".into(),
            footer_hint: "更新仅替换程序文件，全部个人设置、战绩与数据完整保留".into(),
            can_cancel: true,
            can_close: true,
            error: None,
            copied_flash: false,
            hover: None,
            pressed: None,
        };
        let err_model = UiModel {
            stage: 4,
            mode: 6,
            fraction: 1.0,
            indeterminate: false,
            shimmer_phase: 0.0,
            version_badge: "v0.8.1  →  v0.8.2".into(),
            headline: String::new(),
            subtitle: String::new(),
            speed_text: String::new(),
            reuse_text: String::new(),
            route_text: "加速镜像 #1".into(),
            footer_hint: String::new(),
            can_cancel: false,
            can_close: true,
            error: Some(ErrorModel {
                title: "程序文件仍被占用，未能替换".into(),
                body: "仍有 FUZE 进程或安全软件占用安装目录。请退出托盘中的 FUZE 后点击「立即重试安装」，无需重新下载。".into(),
                staged_ready: true,
                committed_ok: false,
                diag_summary: "失败阶段：替换文件 · 代码：update-file-in-use · 已替换 0 / 3".into(),
                retry_label: "立即重试安装".into(),
                close_notice: Some((
                    "✓ 已关闭 2 个 FUZE 进程（优雅退出 1 · 强制 1），点击「立即重试安装」即可继续".into(),
                    true,
                )),
                close_busy: false,
            }),
            copied_flash: false,
            hover: Some(ButtonId::Retry),
            pressed: None,
        };
        let (aw, ah, active_rgba) = renderer.render_offscreen_rgba(1.5, &active).unwrap();
        let (ew, eh, err_rgba) = renderer.render_offscreen_rgba(1.5, &err_model).unwrap();
        assert_eq!((aw, ah), (810, 552));
        assert_eq!((ew, eh), (810, 552));
        assert!(active_rgba.iter().any(|&b| b > 120));
        assert!(err_rgba.iter().any(|&b| b > 120));

        if let Ok(dir) = std::env::var("FUZE_AUDIT_UPDATER_UI_DIR") {
            let dir = std::path::PathBuf::from(dir);
            let _ = std::fs::create_dir_all(&dir);
            image::save_buffer(
                dir.join("updater_d2d_active.png"),
                &active_rgba,
                aw,
                ah,
                image::ColorType::Rgba8,
            )
            .unwrap();
            image::save_buffer(
                dir.join("updater_d2d_error_retry.png"),
                &err_rgba,
                ew,
                eh,
                image::ColorType::Rgba8,
            )
            .unwrap();
        }
    }
}
