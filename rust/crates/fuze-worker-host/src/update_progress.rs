//! Separate updater process UI; all network and install work stays on its worker thread.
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
static FILES: Mutex<(usize, usize, String, Vec<String>)> =
    Mutex::new((0, 0, String::new(), Vec::new()));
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
            SIZE.store(size, Ordering::Relaxed);
            REUSE.store(reuse, Ordering::Relaxed);
            MODE.store(6, Ordering::Release);
        }
        Delta { size, reuse } => {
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
fn status_text(view: View) -> String {
    if view.stage != 2 {
        return crate::i18n::text(match view.stage {
            1 => "正在检查更新",
            3 => "正在校验并准备安装文件 · FUZE 继续运行",
            4 => "正在替换当前程序文件 · 请稍候",
            5 => "正在停止识别并关闭 FUZE…",
            6 => "文件替换完成 · 正在启动新版…",
            _ => "正在准备更新 · 下载期间可以取消",
        })
        .into();
    }
    let title = crate::i18n::text(match view.mode {
        1 => "差分下载 · 复用旧包内容",
        2 => "全量下载 · 没有可用差分基线",
        3 => "已回退全量下载 · 差分未成功",
        4 => "正在校验完整包 · 校验通过前不会安装",
        5 => "继续上次下载 · 保留片段仍须整包校验",
        6 => "按文件更新 · 复用本机已校验的文件",
        _ => "正在准备下载方案",
    });
    format!(
        "{}\n{}",
        title,
        translated(
            "完整包 {} MiB · 已复用 {} MiB\n本次已下载 {} MiB",
            &[mib(view.size), mib(view.reuse), mib(view.received)]
        )
    )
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
const PRESENT_FOR_HANDOFF: u32 = WM_APP + 41;
/// Run on the UI thread and acknowledge an actual foreground window before closing FUZE.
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
const QUERY_PROGRESS: u32 = WM_APP + 42;
const CANCEL_UPDATE: u32 = WM_APP + 43;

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
// Win32 COLORREF stores red in the low byte.
const BACKGROUND: COLORREF = 0x191407;
const PANEL: COLORREF = 0x231c0b;
const IVORY: COLORREF = 0xd2e6f0;
const GOLD: COLORREF = 0x3c9bc8;
const TEXT_WIDTH: i32 = 520;
const TEXT_HEIGHT: i32 = 94;

#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmSetWindowAttribute(
        hwnd: HWND,
        attribute: u32,
        value: *const std::ffi::c_void,
        size: u32,
    ) -> i32;
}

struct Font(HFONT);
impl Font {
    unsafe fn new(height: i32, weight: i32) -> Self {
        Self(CreateFontW(
            -height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            0,
            0,
            CLEARTYPE_QUALITY as u32,
            0,
            wide("Microsoft YaHei UI").as_ptr(),
        ))
    }
}
impl Drop for Font {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.0);
        }
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => {
            let dc = w as HDC;
            let mut bounds = std::mem::zeroed();
            GetClientRect(hwnd, &mut bounds);
            SetDCBrushColor(dc, BACKGROUND);
            FillRect(dc, &bounds, GetStockObject(DC_BRUSH));
            1
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
            let dc = w as HDC;
            let detail = GetDlgCtrlID(l as HWND) == 4;
            let background = if detail { PANEL } else { BACKGROUND };
            SetTextColor(dc, if detail { IVORY } else { GOLD });
            SetBkColor(dc, background);
            SetDCBrushColor(dc, background);
            GetStockObject(DC_BRUSH) as LRESULT
        }
        WM_DRAWITEM if w == 2 => {
            use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_SELECTED};
            let button = &*(l as *const DRAWITEMSTRUCT);
            let dc = button.hDC;
            let mut bounds = button.rcItem;
            let brush = GetStockObject(DC_BRUSH);
            let pressed = button.itemState & ODS_SELECTED != 0;
            let edge = if button.itemState & ODS_DISABLED != 0 {
                0x625646
            } else {
                GOLD
            };
            SetDCBrushColor(dc, if pressed { edge } else { PANEL });
            FillRect(dc, &bounds, brush);
            SetDCBrushColor(dc, edge);
            FrameRect(dc, &bounds, brush);
            let mut label = [0u16; 64];
            let length = GetWindowTextW(button.hwndItem, label.as_mut_ptr(), label.len() as i32);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, if pressed { BACKGROUND } else { edge });
            DrawTextW(
                dc,
                label.as_mut_ptr(),
                length,
                &mut bounds,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            1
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
            ShowWindow(hwnd, SW_RESTORE);
            ShowWindow(hwnd, SW_SHOW);
            SetForegroundWindow(hwnd);
            SetWindowTextW(
                GetDlgItem(hwnd, 1),
                wide("下载已完成 · 正在关闭 FUZE，随后替换文件").as_ptr(),
            );
            RedrawWindow(hwnd, null(), null_mut(), 0x0100 | 0x0001 | 0x0080);
            (IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 && GetForegroundWindow() == hwnd)
                as LRESULT
        }
        WM_CLOSE | WM_COMMAND if msg == WM_CLOSE || w & 0xffff == 2 => {
            // Once copying starts, finish this short operation instead of leaving mixed files.
            if STAGE.load(Ordering::Acquire) >= 4 && !ERROR_SHOWN.load(Ordering::Acquire) {
                return 0;
            }
            CANCEL.store(true, Ordering::Release);
            SetWindowTextW(
                GetDlgItem(hwnd, 1),
                wide("正在取消 · 等待当前请求结束，旧版本保留").as_ptr(),
            );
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

fn run_window(work: fn() -> crate::Result<()>, background: bool) -> crate::Result<()> {
    let locale = crate::i18n::locale();
    unsafe {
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
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            wide("FUZE · 软件更新").as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            576,
            352,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if hwnd.is_null() {
            UnregisterClassW(class.as_ptr(), instance);
            return Err("update-window");
        }
        const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
        let dark: BOOL = 1;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const BOOL).cast(),
            std::mem::size_of::<BOOL>() as u32,
        );
        CreateWindowExW(
            0,
            wide("STATIC").as_ptr(),
            wide("正在准备更新 · 下载完成后自动更新并重启").as_ptr(),
            WS_CHILD | WS_VISIBLE,
            20,
            18,
            TEXT_WIDTH,
            TEXT_HEIGHT,
            hwnd,
            1usize as HMENU,
            instance,
            null(),
        );
        CreateWindowExW(
            0,
            wide("BUTTON").as_ptr(),
            wide("取消").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW as u32,
            432,
            262,
            108,
            32,
            hwnd,
            2usize as HMENU,
            instance,
            null(),
        );
        use windows_sys::Win32::UI::Controls::*;
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_PROGRESS_CLASS,
        });
        let bar = CreateWindowExW(
            0,
            wide("msctls_progress32").as_ptr(),
            null(),
            WS_CHILD | WS_VISIBLE,
            20,
            118,
            TEXT_WIDTH,
            8,
            hwnd,
            3usize as HMENU,
            instance,
            null(),
        );
        let empty = [0u16];
        SetWindowTheme(bar, empty.as_ptr(), empty.as_ptr());
        SendMessageW(bar, PBM_SETBKCOLOR, 0, PANEL as isize);
        SendMessageW(bar, PBM_SETBARCOLOR, 0, GOLD as isize);
        SendMessageW(bar, PBM_SETRANGE32, 0, 1000);
        CreateWindowExW(
            0,
            wide("EDIT").as_ptr(),
            null(),
            WS_CHILD
                | WS_VISIBLE
                | WS_VSCROLL
                | ES_MULTILINE as u32
                | ES_READONLY as u32
                | ES_AUTOVSCROLL as u32,
            20,
            144,
            TEXT_WIDTH,
            100,
            hwnd,
            4usize as HMENU,
            instance,
            null(),
        );
        let title = Font::new(17, 500);
        let body = Font::new(15, 400);
        for (id, font) in [(1, &title), (2, &body), (4, &body)] {
            SendMessageW(GetDlgItem(hwnd, id), WM_SETFONT, font.0 as usize, 1);
        }
        let padding = RECT {
            left: 12,
            top: 8,
            right: TEXT_WIDTH - 30,
            bottom: 94,
        };
        SendMessageW(
            GetDlgItem(hwnd, 4),
            EM_SETRECT,
            0,
            &padding as *const RECT as LPARAM,
        );
        if !background {
            // A legacy launcher may have supplied SW_HIDE at process creation.
            ShowWindow(hwnd, SW_SHOWNORMAL);
            ShowWindow(hwnd, SW_SHOW);
            if IsWindowVisible(hwnd) == 0 {
                DestroyWindow(hwnd);
                UnregisterClassW(class.as_ptr(), instance);
                return Err("update-window");
            }
        }
        OWNER.store(hwnd as isize, Ordering::Release);
        PERMILLE.store(0, Ordering::Relaxed);
        let status = StatusFile(status_path(std::process::id()));
        status.publish(snapshot(), 0, None);
        let result = Arc::new(Mutex::new(None));
        let output = result.clone();
        std::thread::spawn(move || {
            crate::i18n::set(locale);
            let r = std::panic::catch_unwind(work).unwrap_or(Err("update-worker-failed"));
            if let Ok(mut slot) = output.lock() {
                *slot = Some(r);
            }
        });
        let mut previous = None;
        let mut failed = None;
        let mut speed_at = Instant::now();
        let mut published_at = speed_at;
        let mut speed_bytes = 0;
        let mut speed = 0.;
        let mut last_detail = String::new();
        loop {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if let Some(value) = result.lock().map_err(|_| "update-worker-failed")?.take() {
                if let Err(error) = value {
                    failed = Some((error, Instant::now()));
                    if !cancelled() {
                        status.publish(snapshot(), 0, Some(error));
                        if background && IsWindowVisible(hwnd) == 0 && parent_exited() {
                            ShowWindow(hwnd, SW_SHOWNORMAL);
                            ShowWindow(hwnd, SW_SHOW);
                        }
                        SetWindowTextW(
                            GetDlgItem(hwnd, 1),
                            wide(&format!(
                                "更新未完成。{}\n{}",
                                match error {
                                    "update-network" => "无法连接更新服务器，请检查网络。",
                                    "update-cancelled-or-timeout" => "请求超时，请稍后重试。",
                                    "update-forbidden" | "update-unauthorized" => "更新服务器拒绝访问，请稍后重试。",
                                    "update-not-found" => "更新文件暂时不可用，请重新检查更新。",
                                    "update-proxy-auth" => "网络代理要求身份验证，请检查代理设置。",
                                    "update-rate-limited" => "请求暂时受限，请稍后重试。",
                                    "update-final-hash" | "update-file-hash" => "下载文件校验失败。",
                                    "update-compare-file" => "无法读取待更新文件。",
                                    "update-replace-file" => "无法写入程序文件。",
                                    "runtime-required" | "runtime-inspection-failed" => "无法读取所需运行库。",
                                    "runtime-contract-invalid" | "runtime-artifact-changed" => "程序文件或构建记录不完整。",
                                    _ => "具体原因见下方错误代码。",
                                },
                                match error {
                                    "update-file-in-use" | "install-close-preview-first" => "程序文件仍被占用，无法完成更新。请关闭占用该安装目录的程序后重试。",
                                    "update-parent-timeout" => "等待 FUZE 退出超时，尚未替换文件。请稍后重试。",
                                    "update-window-not-ready" => "更新窗口未能显示到前台，FUZE 保持运行。请重新点击更新。",
                                    "install-launch" | "install-launch-readiness" | "install-launch-cancelled" => "新版未通过启动确认，程序文件已恢复到上一版。请从原快捷方式启动 FUZE。",
                                    "update-restore-file" => "部分文件恢复失败。备份已保留，请退出占用文件的进程后，从原快捷方式重试恢复。",
                                    "update-commit-cleanup" => "新版已通过启动确认。部分清理未完成，下次启动会重试。",
                                    "update-recovery-journal" => "无法读取或写入更新恢复记录。请保留安装目录并重试。",
                                    "update-release-changed" => "线上版本已变化，请在 FUZE 中重新检查更新。",
                                    _ if STAGE.load(Ordering::Acquire) == 6 => "新版启动失败，程序文件已恢复到上一版。请从原快捷方式启动 FUZE。",
                                    _ if STAGE.load(Ordering::Acquire) < 4 => "程序文件未替换，可以关闭窗口后重试。",
                                    _ => "请重新下载安装包覆盖修复，不要启动未完成的程序。",
                                }
                            ))
                            .as_ptr(),
                        );
                        // Keep the failure stage and code in the selectable details area.
                        let stage = STAGE.load(Ordering::Acquire);
                        let (done, total, current, recent) =
                            FILES.lock().map(|f| f.clone()).unwrap_or_default();
                        let mut detail =
                            failure_detail(error, stage, done, total, &current, &recent);
                        if let Some(recovery) = crate::in_place_update::recovery_detail() {
                            detail.push_str("\r\n");
                            detail.push_str(&recovery);
                        }
                        SetWindowTextW(GetDlgItem(hwnd, 4), wide(&detail).as_ptr());
                        SetWindowTextW(GetDlgItem(hwnd, 2), wide("关闭").as_ptr());
                        windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow(
                            GetDlgItem(hwnd, 2),
                            1,
                        );
                        ERROR_SHOWN.store(true, Ordering::Release);
                    }
                } else {
                    OWNER.store(0, Ordering::Release);
                    DestroyWindow(hwnd);
                    UnregisterClassW(class.as_ptr(), instance);
                    return value;
                }
            }
            if let Some((error, since)) = failed {
                // Allow the desktop several poll intervals to consume a terminal
                // error. A hidden updater must never wait for a manual close.
                if cancelled()
                    || (IsWindowVisible(hwnd) == 0 && since.elapsed() >= Duration::from_secs(1))
                {
                    OWNER.store(0, Ordering::Release);
                    DestroyWindow(hwnd);
                    UnregisterClassW(class.as_ptr(), instance);
                    return Err(error);
                }
                MsgWaitForMultipleObjects(0, null(), 0, 100, QS_ALLINPUT);
                continue;
            }
            let view = snapshot();
            if speed_at.elapsed() >= Duration::from_millis(250) {
                let bytes = received_bytes();
                speed = bytes.saturating_sub(speed_bytes) as f64 / speed_at.elapsed().as_secs_f64();
                speed_bytes = bytes;
                speed_at = Instant::now();
            }
            let (done, total, current, recent) =
                FILES.lock().map(|f| f.clone()).unwrap_or_default();
            let fraction = if view.stage == 4 || view.stage == 6 {
                if total == 0 {
                    0.
                } else {
                    done as f64 / total as f64
                }
            } else if view.stage == 2 && view.size > 0 {
                (view.received.saturating_add(view.reuse) as f64 / view.size as f64).min(1.)
            } else {
                0.
            };
            PERMILLE.store((fraction * 1000.) as u64, Ordering::Relaxed);
            if published_at.elapsed() >= Duration::from_millis(250)
                || previous.is_none_or(|p: View| (p.stage, p.mode) != (view.stage, view.mode))
            {
                status.publish(view, speed as u64, None);
                published_at = Instant::now();
            }
            SendMessageW(bar, PBM_SETPOS, (fraction * 1000.) as usize, 0);
            let detail = if view.stage == 4 || view.stage == 6 {
                format!(
                    "已替换 {done} / {total} 个文件\n{current}\n{}",
                    recent.join("\n")
                )
            } else if view.stage == 2 {
                format!(
                    "{:.1}% · {:.1} MB/s\n下载完成后将自动停止识别、覆盖并重启 FUZE。",
                    fraction * 100.,
                    speed / 1048576.
                )
            } else {
                "下载 → 校验 → 替换文件 → 启动新版".into()
            };
            if detail != last_detail {
                SetWindowTextW(
                    GetDlgItem(hwnd, 4),
                    wide(&detail.replace("\n", "\r\n")).as_ptr(),
                );
                last_detail = detail;
            }
            windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow(
                GetDlgItem(hwnd, 2),
                if view.stage >= 4 { 0 } else { 1 },
            );
            if previous != Some(view) && !cancelled() {
                SetWindowTextW(GetDlgItem(hwnd, 1), wide(&status_text(view)).as_ptr());
                previous = Some(view);
            }
            MsgWaitForMultipleObjects(0, null(), 0, 50, QS_ALLINPUT);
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
    let phase = match stage {
        0 | 1 => "检查更新",
        2 => "下载更新",
        3 => "校验更新包",
        4 => "替换文件",
        5 => "等待主程序退出",
        6 => "启动新版",
        _ => "准备更新",
    };
    format!("失败阶段：{phase}\r\n错误代码：{error}\r\n已替换 {done} / {total} 个文件\r\n{current}\r\n{}", recent.join("\r\n"))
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
        // Run just this inert worker in a separate process, using the same
        // hidden-window path the installed desktop selects.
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
    fn restart_failure_keeps_progress_visible_until_closed() {
        let _state = super::TEST_STATE.lock().unwrap();
        use super::*;
        CANCEL.store(false, Ordering::Release);
        ERROR_SHOWN.store(false, Ordering::Release);
        STAGE.store(6, Ordering::Release);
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
            let mut text = [0u16; 512];
            let count = if visible {
                unsafe { GetWindowTextW(GetDlgItem(hwnd, 1), text.as_mut_ptr(), text.len() as i32) }
            } else {
                0
            };
            let message = String::from_utf16_lossy(&text[..count as usize]);
            CANCEL.store(true, Ordering::Release);
            (visible, message)
        });
        assert_eq!(run(blocked_restart), Err("install-launch-readiness"));
        let (visible, message) = observer.join().unwrap();
        assert!(visible);
        assert!(message.contains("程序文件已恢复到上一版"), "{message}");
        assert!(!message.contains("尚未替换"));
        OWNER.store(0, Ordering::Release);
        assert_eq!(present_for_handoff(), Err("update-window-not-ready"));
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
    fn hidden_native_progress_text_fits_without_input() {
        use super::*;
        unsafe {
            // Own hidden STATIC window only; no screen capture, show, focus or input calls.
            let hwnd = CreateWindowExW(
                0,
                wide("STATIC").as_ptr(),
                wide("").as_ptr(),
                WS_POPUP,
                0,
                0,
                TEXT_WIDTH,
                TEXT_HEIGHT,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            assert!(!hwnd.is_null());
            let dc = GetDC(hwnd);
            assert!(!dc.is_null());
            let font = Font::new(17, 500);
            let prior = SelectObject(dc, font.0);
            let mut fits = true;
            for locale in ["zh-CN", "zh-TW", "en-US"] {
                crate::i18n::set(locale);
                for mode in 1..=6 {
                    let text = status_text(View {
                        stage: 2,
                        mode,
                        received: 1024 * 1048576,
                        size: 512 * 1048576,
                        reuse: 511 * 1048576,
                    });
                    let mut value = wide(&text);
                    SetWindowTextW(hwnd, value.as_ptr());
                    let mut actual = vec![0u16; value.len()];
                    let length = GetWindowTextW(hwnd, actual.as_mut_ptr(), actual.len() as i32);
                    fits &= length as usize == value.len() - 1
                        && actual[..length as usize] == value[..value.len() - 1];
                    let mut rect = RECT {
                        left: 0,
                        top: 0,
                        right: TEXT_WIDTH,
                        bottom: TEXT_HEIGHT,
                    };
                    let height = DrawTextW(
                        dc,
                        value.as_mut_ptr(),
                        (value.len() - 1) as i32,
                        &mut rect,
                        DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX,
                    );
                    fits &= height > 0 && rect.bottom <= TEXT_HEIGHT && rect.right <= TEXT_WIDTH;
                }
            }
            let hidden = IsWindowVisible(hwnd) == 0;
            SelectObject(dc, prior);
            ReleaseDC(hwnd, dc);
            DestroyWindow(hwnd);
            crate::i18n::set("zh-CN");
            assert!(
                hidden && fits,
                "native text layout must fit the hidden progress control"
            );
        }
    }
    #[test]
    fn transfer_status_counts_partial_writes_and_keeps_failed_attempts() {
        let _state = super::TEST_STATE.lock().unwrap();
        use super::*;
        use std::io::Write;
        reset_transfer();
        STAGE.store(2, Ordering::Release);
        transfer_event(crate::update_channel::TransferEvent::Delta { size: 8, reuse: 4 });
        let mut output = Vec::new();
        Counted(&mut output).write_all(b"CCCC").unwrap();
        transfer_event(crate::update_channel::TransferEvent::Full {
            size: 8,
            fallback: true,
        });
        assert_eq!(received_bytes(), 4);
        assert_eq!(snapshot().reuse, 0);
        assert_eq!(
            snapshot().received,
            0,
            "failed delta traffic must not inflate full-download progress"
        );
        resume_prefix(1048576);
        assert_eq!(snapshot().mode, 5);
        assert_eq!(snapshot().reuse, 1048576);
        assert_eq!(received_bytes(), 4);
        resume_prefix(0);
        assert_eq!(snapshot().mode, 3);
        Counted(&mut output).write_all(b"AAAACCCC").unwrap();
        assert_eq!(received_bytes(), 12);
        assert_eq!(snapshot().received, 8);
        struct Partial;
        impl Write for Partial {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Ok(1)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        Counted(&mut Partial).write(b"four").unwrap();
        assert_eq!(received_bytes(), 13);
        for locale in ["zh-CN", "zh-TW", "en-US"] {
            crate::i18n::set(locale);
            let text = status_text(View {
                stage: 2,
                mode: 3,
                received: 3 * 1048576,
                size: 2 * 1048576,
                reuse: 0,
            });
            assert!(text.contains("3.0"));
            assert!(!text.contains("{}"));
            assert!(!transfer_summary("delta", 1048576).contains("{}"));
        }
        crate::i18n::set("zh-CN");
        reset_transfer();
    }
    #[test]
    fn templates_preserve_values_without_recursive_substitution() {
        crate::i18n::set("en-US");
        assert_eq!(
            super::translated("A {} B {}", &["{}".into(), "value".into()]),
            "A {} B value"
        );
        crate::i18n::set("zh-CN");
    }
}
