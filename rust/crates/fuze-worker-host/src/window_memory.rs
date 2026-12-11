//! Own-window geometry only. Startup read, coalesced background writes, no per-frame IO.
use crate::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    mem::{size_of, take, zeroed},
    path::PathBuf,
    ptr::null_mut,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex, OnceLock,
    },
    thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Geometry {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    dpi: u32,
}
impl Geometry {
    fn valid(self) -> bool {
        self.x.abs_diff(0) <= 100_000
            && self.y.abs_diff(0) <= 100_000
            && (100..=32_768).contains(&self.width)
            && (100..=32_768).contains(&self.height)
            && (48..=768).contains(&self.dpi)
    }
    fn fit(self, work: RECT, dpi: u32) -> Self {
        let dpi = dpi.clamp(48, 768);
        let width = (self.width as i64 * dpi as i64 / self.dpi.max(1) as i64)
            .clamp(1, (work.right - work.left).max(1) as i64) as i32;
        let height = (self.height as i64 * dpi as i64 / self.dpi.max(1) as i64)
            .clamp(1, (work.bottom - work.top).max(1) as i64) as i32;
        Self {
            x: self.x.clamp(work.left, work.right - width),
            y: self.y.clamp(work.top, work.bottom - height),
            width,
            height,
            dpi,
        }
    }
}
type Pending = HashMap<PathBuf, (Geometry, Arc<AtomicBool>)>;
#[derive(Default)]
struct WriteQueue {
    pending: Pending,
    queued: u64,
    completed: u64,
    failed_batch: u64,
}

type Writer = (Mutex<WriteQueue>, Condvar);
static WRITER: OnceLock<Option<Arc<Writer>>> = OnceLock::new();

/// Wait for geometry queued before this call, including the batch already on disk IO.
/// Returns false if the wait times out or a batch in that interval fails to save.
pub fn flush_pending(timeout: Duration) -> bool {
    let Some(writer) = WRITER.get() else {
        return true;
    };
    let Some(writer) = writer else { return false };
    let (lock, wake) = &**writer;
    let Ok(state) = lock.lock() else { return false };
    let (before, target) = (state.completed, state.queued);
    wake.wait_timeout_while(state, timeout, |state| state.completed < target)
        .is_ok_and(|(state, _)| {
            state.completed >= target && (before == target || state.failed_batch <= before)
        })
}

fn writer() -> Option<Arc<Writer>> {
    WRITER
        .get_or_init(|| {
            let shared = Arc::new((Mutex::new(WriteQueue::default()), Condvar::new()));
            let worker = shared.clone();
            thread::Builder::new()
                .name("fuze-window-save".into())
                .spawn(move || {
                    let (lock, wake) = &*worker;
                    loop {
                        let Ok(state) = lock.lock() else { break };
                        let Ok(mut state) = wake.wait_while(state, |s| s.pending.is_empty()) else {
                            break;
                        };
                        let generation = state.queued;
                        let writes = take(&mut state.pending);
                        drop(state);

                        let mut any_failed = false;
                        for (path, (geometry, failed)) in writes {
                            let write_failed = save(&path, geometry).is_err();
                            failed.store(write_failed, Ordering::Release);
                            any_failed |= write_failed;
                        }
                        let Ok(mut state) = lock.lock() else { break };
                        state.completed = generation;
                        if any_failed {
                            state.failed_batch = generation;
                        }
                        wake.notify_all();
                    }
                })
                .ok()?;
            Some(shared)
        })
        .clone()
}

pub struct Memory {
    failed: Arc<AtomicBool>,
    initial: Option<Geometry>,
    last: Option<Geometry>,
    destination: Option<(PathBuf, Arc<Writer>)>,
}
impl Memory {
    pub fn new(name: &str, offline: bool) -> Self {
        let path = if offline {
            None
        } else {
            std::env::var_os("LOCALAPPDATA").map(|p| {
                PathBuf::from(p)
                    .join("FuzeRustPreview")
                    .join(format!("window-{name}.json"))
            })
        };
        Self::from_path(path)
    }
    fn from_path(path: Option<PathBuf>) -> Self {
        let initial = path
            .as_ref()
            .and_then(|p| crate::update_channel::bounded(p, 1024).ok())
            .and_then(|b| serde_json::from_slice::<Geometry>(&b).ok())
            .filter(|v| v.valid());
        let persistence_requested = path.is_some();
        let destination = path.and_then(|path| writer().map(|writer| (path, writer)));
        Self {
            failed: Arc::new(AtomicBool::new(
                persistence_requested && destination.is_none(),
            )),
            initial,
            last: initial,
            destination,
        }
    }
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }
    pub unsafe fn restore(&self, hwnd: HWND) {
        if let Some(g) = self.initial {
            let r = RECT {
                left: g.x,
                top: g.y,
                right: g.x + g.width,
                bottom: g.y + g.height,
            };
            let mut info: MONITORINFO = zeroed();
            info.cbSize = size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST), &mut info) != 0 {
                // Move to the intended monitor first; then use its effective window DPI.
                let first = g.fit(info.rcWork, g.dpi);
                position(hwnd, first);
                position(hwnd, g.fit(info.rcWork, GetDpiForWindow(hwnd).max(96)));
            }
        } else {
            self.recover(hwnd);
        }
    }
    pub unsafe fn recover(&self, hwnd: HWND) {
        if IsIconic(hwnd) != 0 || IsZoomed(hwnd) != 0 {
            return;
        }
        if let Some(g) = read_window(hwnd) {
            let mut info: MONITORINFO = zeroed();
            info.cbSize = size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info) != 0 {
                position(hwnd, g.fit(info.rcWork, g.dpi));
            }
        }
    }
    pub unsafe fn remember(&mut self, hwnd: HWND) {
        if self.destination.is_none() || IsIconic(hwnd) != 0 || IsZoomed(hwnd) != 0 {
            return;
        }
        let next = read_window(hwnd);
        self.queue(next);
    }
    /// A disclosure changes height temporarily; persist the collapsed card dimensions instead.
    pub unsafe fn remember_fixed(&mut self, hwnd: HWND, width: u32, height: u32) {
        if self.destination.is_none() || IsIconic(hwnd) != 0 || IsZoomed(hwnd) != 0 {
            return;
        }
        let next = read_window(hwnd)
            .map(|mut g| {
                g.width = (width as u64 * g.dpi as u64 / 96) as i32;
                g.height = (height as u64 * g.dpi as u64 / 96) as i32;
                g
            })
            .filter(|g| g.valid());
        self.queue(next);
    }
    fn queue(&mut self, next: Option<Geometry>) {
        let (Some(next), Some((path, writer))) = (next, &self.destination) else {
            return;
        };
        if self.last == Some(next) && !self.failed() {
            return;
        }
        let (lock, wake) = &**writer;
        let Ok(mut state) = lock.lock() else {
            self.failed.store(true, Ordering::Release);
            return;
        };
        // The process-wide queue owns the write even after the window is dropped.
        state
            .pending
            .insert(path.clone(), (next, self.failed.clone()));
        state.queued += 1;
        self.last = Some(next);
        wake.notify_all();
    }
}
unsafe fn read_window(hwnd: HWND) -> Option<Geometry> {
    let mut r: RECT = zeroed();
    if GetWindowRect(hwnd, &mut r) == 0 {
        return None;
    }
    let g = Geometry {
        x: r.left,
        y: r.top,
        width: r.right - r.left,
        height: r.bottom - r.top,
        dpi: GetDpiForWindow(hwnd).max(96),
    };
    g.valid().then_some(g)
}
unsafe fn position(hwnd: HWND, g: Geometry) {
    SetWindowPos(
        hwnd,
        null_mut(),
        g.x,
        g.y,
        g.width,
        g.height,
        SWP_NOACTIVATE | SWP_NOZORDER,
    );
}
fn save(path: &std::path::Path, g: Geometry) -> Result<()> {
    crate::preferences::save_json(path, &g)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        path::Path,
        time::{SystemTime, UNIX_EPOCH},
    };

    #[test]
    fn windows_share_a_writer_and_keep_independent_save_results() {
        fn read(path: &Path) -> Option<Geometry> {
            serde_json::from_slice(&fs::read(path).ok()?).ok()
        }

        let root = std::env::temp_dir().join(format!(
            "fuze-window-save-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let blocked = root.join("blocked");
        fs::write(&blocked, b"not a directory").unwrap();
        let first_path = root.join("first.json");
        let second_path = blocked.join("second.json");
        let mut first = Memory::from_path(Some(first_path.clone()));
        let mut second = Memory::from_path(Some(second_path.clone()));
        assert!(Arc::ptr_eq(
            &first.destination.as_ref().unwrap().1,
            &second.destination.as_ref().unwrap().1,
        ));

        let initial = Geometry {
            x: 10,
            y: 20,
            width: 800,
            height: 600,
            dpi: 96,
        };
        first.queue(Some(initial));
        second.queue(Some(initial));
        let _ = flush_pending(Duration::from_secs(5));
        assert!(second.failed());
        assert_eq!(read(&first_path), Some(initial));
        assert!(!first.failed());

        fs::remove_file(&blocked).unwrap();
        second.queue(Some(initial));
        let moved = Geometry { x: 100, ..initial };
        first.queue(Some(moved));
        drop(first);
        assert!(flush_pending(Duration::from_secs(5)));
        assert_eq!(read(&first_path), Some(moved));
        assert!(!second.failed());
        assert_eq!(Memory::from_path(Some(second_path)).initial, Some(initial));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn removed_monitor_negative_origin_and_dpi_changes() {
        let work = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1040,
        };
        let g = Geometry {
            x: 4000,
            y: 2000,
            width: 1200,
            height: 800,
            dpi: 96,
        }
        .fit(work, 144);
        assert_eq!((g.x, g.y, g.width, g.height), (-1800, 0, 1800, 1040));
        let g = Geometry {
            x: -1800,
            y: 40,
            width: 900,
            height: 600,
            dpi: 144,
        }
        .fit(work, 96);
        assert_eq!((g.x, g.y, g.width, g.height), (-1800, 40, 600, 400));
        assert!(!Geometry {
            x: i32::MIN,
            y: 0,
            width: 900,
            height: 600,
            dpi: 96
        }
        .valid());
    }
}

impl fuze_native_overlay::native::Placement for Memory {
    fn restore(&mut self, hwnd: isize) {
        unsafe { Memory::restore(self, hwnd as HWND) }
    }
    fn remember(&mut self, hwnd: isize) {
        unsafe { Memory::remember(self, hwnd as HWND) }
    }
    fn recover(&mut self, hwnd: isize) {
        unsafe { Memory::recover(self, hwnd as HWND) }
    }
}
