//! GPU desktop duplication, without WGC's capture indicator or a permission dialog.
//! Only selection and pick ROIs are copied to CPU memory.
use super::*;
use crate::{
    pick_pixels::{PickPixels, PickProbe},
    selection_frame::CaptureRegions,
};
use fuze_contract::titles::Atlas;
use std::sync::{Arc, Mutex, Weak};
use windows::Win32::Foundation::RECT;

fn bounds(rect: RECT) -> (i32, i32, i32, i32) {
    (rect.left, rect.top, rect.right, rect.bottom)
}

/// Exact physical client-area bounds `(left, top, right, bottom)` of the visible League
/// game window when non-minimized (supports borderless, windowed, and secondary monitors).
pub fn game_client_rect() -> Option<(i32, i32, i32, i32)> {
    use windows::{
        core::w,
        Win32::{
            Foundation::POINT,
            Graphics::Gdi::ClientToScreen,
            UI::WindowsAndMessaging::{FindWindowW, GetClientRect, IsIconic},
        },
    };
    unsafe {
        let window = FindWindowW(w!("RiotWindowClass"), None).ok()?;
        if !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() {
            return None;
        }
        let mut rect = RECT::default();
        if GetClientRect(window, &mut rect).is_err() {
            return None;
        }
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        if w < 640 || h < 480 {
            return None;
        }
        let mut tl = POINT {
            x: rect.left,
            y: rect.top,
        };
        let mut br = POINT {
            x: rect.right,
            y: rect.bottom,
        };
        if !ClientToScreen(window, &mut tl).as_bool() || !ClientToScreen(window, &mut br).as_bool()
        {
            return None;
        }
        Some((tl.x, tl.y, br.x, br.y))
    }
}

/// Full desktop bounds `(left, top, right, bottom)` for the visible game window's monitor.
/// Coordinates are signed and may be negative on monitors left of or above the primary.
pub fn game_monitor_rect() -> Option<(i32, i32, i32, i32)> {
    use windows::{
        core::w,
        Win32::{
            Graphics::Gdi::{
                GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONULL,
            },
            UI::WindowsAndMessaging::FindWindowW,
        },
    };
    unsafe {
        let window = FindWindowW(w!("RiotWindowClass"), None).ok()?;
        if !IsWindowVisible(window).as_bool() {
            return None;
        }
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONULL);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if monitor.is_invalid() || !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        Some(bounds(info.rcMonitor))
    }
}

#[derive(Debug, PartialEq, Eq)]
enum OutputMatch {
    Game,
    OutputZero,
    Other,
}

fn match_output(
    desc: &DXGI_OUTPUT_DESC,
    game_rect: Option<(i32, i32, i32, i32)>,
    index: u32,
) -> OutputMatch {
    if !desc.AttachedToDesktop.as_bool() {
        OutputMatch::Other
    } else if game_rect == Some(bounds(desc.DesktopCoordinates)) {
        OutputMatch::Game
    } else if index == 0 {
        OutputMatch::OutputZero
    } else {
        OutputMatch::Other
    }
}

// DXGI permits one duplication per process/output. Serialize acquisition, ReleaseFrame
// and all immediate-context operations, including the Tab readback, on that output.
struct Output {
    duplication: IDXGIOutputDuplication,
    device: Device,
}
type SharedOutput = Mutex<Output>;
static OUTPUTS: Mutex<Vec<(isize, Weak<SharedOutput>)>> = Mutex::new(Vec::new());

fn share_output<T>(
    outputs: &mut Vec<(isize, Weak<T>)>,
    id: isize,
    create: impl FnOnce() -> Result<T>,
) -> Result<Arc<T>> {
    if let Some(shared) = outputs
        .iter()
        .filter(|(key, _)| *key == id)
        .find_map(|(_, weak)| weak.upgrade())
    {
        return Ok(shared);
    }
    let shared = Arc::new(create()?);
    outputs.push((id, Arc::downgrade(&shared)));
    Ok(shared)
}

struct OutputHandle(Option<Arc<SharedOutput>>);
impl OutputHandle {
    fn open(adapter: &IDXGIAdapter, output: &IDXGIOutput, desc: &DXGI_OUTPUT_DESC) -> Result<Self> {
        let id = desc.Monitor.0 as isize;
        let mut outputs = OUTPUTS.lock().map_err(|_| "output-registry")?;
        let shared = share_output(&mut outputs, id, || {
            let device = Device::on_adapter(adapter)?;
            let duplication = unsafe {
                output
                    .cast::<IDXGIOutput1>()?
                    .DuplicateOutput(&device.device)?
            };
            Ok(Mutex::new(Output {
                duplication,
                device,
            }))
        })?;
        Ok(Self(Some(shared)))
    }
    fn shared(&self) -> &SharedOutput {
        self.0.as_deref().expect("live output handle")
    }
}
impl Drop for OutputHandle {
    fn drop(&mut self) {
        // Do not race the last COM Release with another DuplicateOutput.
        let mut outputs = OUTPUTS.lock().unwrap_or_else(|e| e.into_inner());
        drop(self.0.take());
        outputs.retain(|(_, weak)| weak.strong_count() != 0);
    }
}

pub struct DesktopStream {
    output: OutputHandle,
    reader: SelectionReader,
    pick_reader: RoiReader,
    pick_regions: Option<[Region; 2]>,
    regions: CaptureRegions,
    size: (u32, u32),
    monitor_rect: (i32, i32, i32, i32),
    last_monitor_check: std::time::Instant,
    on_primary_monitor: bool,
    ready: bool,
}
struct FrameLease<'a>(&'a IDXGIOutputDuplication);
impl Drop for FrameLease<'_> {
    fn drop(&mut self) {
        // Release even on a failed cast/readback, otherwise the next acquire is invalid.
        let _ = unsafe { self.0.ReleaseFrame() };
    }
}

// A successful acquire may describe only the pointer. Keep the lease with the
// resource so every skipped frame is released before the next acquire.
fn acquire_presented<T>(
    timeout: Duration,
    mut acquire: impl FnMut(u32, &mut DXGI_OUTDUPL_FRAME_INFO) -> windows::core::Result<T>,
) -> windows::core::Result<Option<T>> {
    let budget = timeout.min(Duration::from_millis(750));
    let started = Instant::now();
    let mut wait_ms = budget.as_millis() as u32;
    for attempt in 0..3 {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let frame = match acquire(wait_ms, &mut info) {
            Ok(frame) => frame,
            Err(e) if attempt > 0 && e.code() == DXGI_ERROR_WAIT_TIMEOUT => break,
            Err(e) => return Err(e),
        };
        if info.LastPresentTime != 0 {
            return Ok(Some(frame));
        }
        drop(frame);
        wait_ms = budget.saturating_sub(started.elapsed()).as_millis() as u32;
        if wait_ms == 0 {
            break;
        }
    }
    Ok(None)
}

impl DesktopStream {
    /// Starts duplication on the game monitor when available, otherwise on output zero.
    pub fn start_primary_screen() -> Result<Self> {
        let game_rect = game_monitor_rect();
        let mut fallback = None;
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            // Match across adapters, then create the device on the selected output's adapter.
            for a in 0..16 {
                let adapter = match factory.EnumAdapters(a) {
                    Ok(adapter) => adapter,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(e) => return Err(e.into()),
                };
                for o in 0..32 {
                    let output = match adapter.EnumOutputs(o) {
                        Ok(output) => output,
                        Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                        Err(e) => return Err(e.into()),
                    };
                    let desc = output.GetDesc()?;
                    match match_output(&desc, game_rect, o) {
                        OutputMatch::Game => return Self::from_output(&adapter, &output, &desc),
                        OutputMatch::OutputZero if game_rect.is_none() => {
                            return Self::from_output(&adapter, &output, &desc);
                        }
                        OutputMatch::OutputZero if fallback.is_none() => {
                            fallback = Some((adapter.clone(), output, desc));
                        }
                        _ => (),
                    }
                }
            }
        }
        let (adapter, output, desc) = fallback.ok_or("desktop-output-missing")?;
        Self::from_output(&adapter, &output, &desc)
    }
    fn from_output(
        adapter: &IDXGIAdapter,
        output: &IDXGIOutput,
        desc: &DXGI_OUTPUT_DESC,
    ) -> Result<Self> {
        // Rotated desktops need a transform; let ScreenCapture use its bitmap path.
        if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY {
            return Err("desktop-rotation".into());
        }
        let (left, top, right, bottom) = bounds(desc.DesktopCoordinates);
        let size = ((right - left) as u32, (bottom - top) as u32);
        let regions = CaptureRegions::new(size)?;
        let output = OutputHandle::open(adapter, output, desc)?;
        let (reader, pick_reader) = {
            let guard = output.shared().lock().map_err(|_| "output-lock")?;
            (
                SelectionReader::new(&guard.device),
                RoiReader::new(&guard.device),
            )
        };
        Ok(Self {
            output,
            reader,
            pick_reader,
            pick_regions: None,
            regions,
            size,
            monitor_rect: (left, top, right, bottom),
            last_monitor_check: std::time::Instant::now(),
            on_primary_monitor: (left, top) == (0, 0),
            ready: false,
        })
    }
    pub fn next(
        &mut self,
        timeout: Duration,
        active_layout: fuze_contract::Layout,
        pick: PickProbe,
    ) -> Result<FrameStatus> {
        self.ready = false;
        self.pick_regions = None;
        // Periodically verify the game hasn't moved to another monitor; if it moved,
        // return an error so ScreenCapture rebinds DXGI onto the new output cleanly.
        if self.last_monitor_check.elapsed() >= Duration::from_secs(2) {
            self.last_monitor_check = std::time::Instant::now();
            if let Some(current) = game_monitor_rect() {
                if current != self.monitor_rect {
                    return Err("desktop-output-moved".into());
                }
            }
        }
        let guard = match self.output.shared().try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(FrameStatus::Busy),
            Err(_) => return Err("output-lock".into()),
        };
        let duplication = &guard.duplication;
        let (resource, _lease) = match acquire_presented(timeout, |wait_ms, info| {
            let mut resource = None;
            unsafe { duplication.AcquireNextFrame(wait_ms, info, &mut resource)? };
            Ok((resource, FrameLease(duplication)))
        }) {
            Ok(Some(frame)) => frame,
            Ok(None) => return Ok(FrameStatus::Duplicate),
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(FrameStatus::Timeout),
            // Access lost / mode changes are recovered by ScreenCapture's bounded fallback.
            Err(e) => return Err(e.into()),
        };
        // Consume only the pixels supplied by Windows (protected content stays masked).
        // A protected/excluded window elsewhere on the desktop must not disable all three ROIs.
        let texture: ID3D11Texture2D = resource.ok_or("desktop-frame-missing")?.cast()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        if (desc.Width, desc.Height) != self.size {
            return Err("desktop-size-changed".into());
        }
        match self
            .reader
            .read_regions(&texture, &self.regions, active_layout)
        {
            Ok(()) => (),
            Err(e) if e.is::<ReadbackBusy>() => return Ok(FrameStatus::Busy),
            Err(e) => return Err(e),
        }
        if let Some(regions) = pick.regions(self.selection(), self.size) {
            // The supplemental data comes from the same DXGI frame lease. A busy
            // supplemental readback must not invalidate the title frame.
            if self.pick_reader.read(&texture, &regions).is_ok() {
                self.pick_regions = Some(regions);
            }
        }
        self.ready = true;
        Ok(FrameStatus::Ready)
    }
    pub fn selection(&self) -> Option<fuze_contract::selection_pixels::Evidence> {
        self.reader.frame.evidence
    }
    pub fn pick_pixels(&self) -> Option<PickPixels<'_>> {
        PickPixels::packed(&self.pick_reader.bytes, self.pick_regions?, self.size)
    }
    pub fn diagnostic_pixels(&self) -> Option<DiagnosticPixels<'_>> {
        // The host verifies game coverage and click coordinates against the primary monitor.
        if !self.ready || !self.on_primary_monitor {
            return None;
        }
        self.reader.frame.diagnostic_pixels()
    }
    pub fn titles(&self) -> Result<Atlas<'_>> {
        if !self.ready {
            return Err("no-current-frame".into());
        }
        self.reader.frame.titles()
    }
}

/// One-shot DXGI Desktop Duplication capture of a physical screen rectangle (BGRA, top-down).
/// Used as an Exclusive-Fullscreen fallback when GDI Desktop DC returns a black frame.
pub fn snapshot_viewport(left: i32, top: i32, width: u32, height: u32) -> Result<Vec<u8>> {
    if width == 0 || height == 0 || width > MAX_FRAME_WIDTH || height > MAX_FRAME_HEIGHT {
        return Err("snapshot-bounds".into());
    }
    let cx = left.saturating_add((width / 2) as i32);
    let cy = top.saturating_add((height / 2) as i32);
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut chosen = None;
        'outer: for a in 0..16 {
            let adapter = match factory.EnumAdapters(a) {
                Ok(adapter) => adapter,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(e.into()),
            };
            for o in 0..32 {
                let output = match adapter.EnumOutputs(o) {
                    Ok(output) => output,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(e) => return Err(e.into()),
                };
                let desc = output.GetDesc()?;
                if !desc.AttachedToDesktop.as_bool() || desc.Rotation != DXGI_MODE_ROTATION_IDENTITY
                {
                    continue;
                }
                let r = desc.DesktopCoordinates;
                if cx >= r.left && cx < r.right && cy >= r.top && cy < r.bottom {
                    chosen = Some((adapter, output, desc));
                    break 'outer;
                }
            }
        }
        let (adapter, output, desc) = chosen.ok_or("snapshot-output-missing")?;
        let mon = desc.DesktopCoordinates;
        let src_x = u32::try_from(left - mon.left).map_err(|_| "snapshot-crop")?;
        let src_y = u32::try_from(top - mon.top).map_err(|_| "snapshot-crop")?;
        let handle = OutputHandle::open(&adapter, &output, &desc)?;
        let guard = handle.shared().lock().map_err(|_| "output-lock")?;
        let Output {
            device,
            duplication,
        } = &*guard;
        let (resource, _lease) = acquire_presented(Duration::from_millis(350), |wait_ms, info| {
            let mut resource = None;
            duplication.AcquireNextFrame(wait_ms, info, &mut resource)?;
            Ok((resource, FrameLease(duplication)))
        })?
        .ok_or("snapshot-no-frame")?;
        let texture: ID3D11Texture2D = resource.ok_or("snapshot-missing")?.cast()?;
        let mut tdesc = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut tdesc);
        if tdesc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
            || src_x.checked_add(width).is_none_or(|e| e > tdesc.Width)
            || src_y.checked_add(height).is_none_or(|e| e > tdesc.Height)
        {
            return Err("snapshot-format-or-size".into());
        }
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: tdesc.Format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        };
        let mut staging = None;
        device
            .device
            .CreateTexture2D(&staging_desc, None, Some(&mut staging))?;
        let staging = staging.ok_or("snapshot-staging")?;
        let region = D3D11_BOX {
            left: src_x,
            top: src_y,
            front: 0,
            right: src_x + width,
            bottom: src_y + height,
            back: 1,
        };
        device
            .context
            .CopySubresourceRegion(&staging, 0, 0, 0, 0, &texture, 0, Some(&region));
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        device
            .context
            .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let row_bytes = (width as usize) * 4;
        let mut out = vec![0u8; row_bytes * height as usize];
        let pitch = mapped.RowPitch as usize;
        if pitch < row_bytes {
            device.context.Unmap(&staging, 0);
            return Err("snapshot-pitch".into());
        }
        let src_ptr = mapped.pData.cast::<u8>();
        for y in 0..height as usize {
            std::ptr::copy_nonoverlapping(
                src_ptr.add(y * pitch),
                out.as_mut_ptr().add(y * row_bytes),
                row_bytes,
            );
        }
        device.context.Unmap(&staging, 0);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_and_stream_share_one_output_until_last_release() {
        let mut outputs = Vec::new();
        let stream = share_output(&mut outputs, 1, || Ok(1)).unwrap();
        let tab = share_output(&mut outputs, 1, || panic!("duplicate output")).unwrap();
        assert!(Arc::ptr_eq(&stream, &tab));
        let other = share_output(&mut outputs, 2, || Ok(2)).unwrap();
        assert!(!Arc::ptr_eq(&stream, &other));
        drop(stream);
        assert!(Arc::ptr_eq(
            &tab,
            &share_output(&mut outputs, 1, || panic!()).unwrap()
        ));
        drop(tab);
        assert_eq!(*share_output(&mut outputs, 1, || Ok(3)).unwrap(), 3);
    }

    #[test]
    fn pointer_only_lease_is_released_before_retry_and_presented_lease_is_kept() {
        use std::cell::Cell;
        struct Lease<'a>(&'a Cell<bool>);
        impl Drop for Lease<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        let held = Cell::new(false);
        let mut attempts = 0;
        let frame = acquire_presented(Duration::from_secs(1), |wait, info| {
            assert!(!held.replace(true));
            attempts += 1;
            if attempts == 1 {
                assert_eq!(wait, 750);
                info.LastMouseUpdateTime = 1;
            } else {
                assert!(wait <= 750);
                info.LastPresentTime = 2;
            }
            Ok(Lease(&held))
        })
        .unwrap();
        assert_eq!(attempts, 2);
        assert!(frame.is_some() && held.get());
        drop(frame);
        assert!(!held.get());
    }

    #[test]
    fn metadata_only_acquires_are_bounded_even_when_polling() {
        for (timeout, expected) in [(Duration::ZERO, 1), (Duration::from_millis(750), 3)] {
            let mut attempts = 0;
            let frame = acquire_presented(timeout, |wait, _| {
                assert!(wait as u128 <= timeout.as_millis());
                attempts += 1;
                Ok(())
            })
            .unwrap();
            assert!(frame.is_none());
            assert_eq!(attempts, expected);
        }
    }

    #[test]
    fn retry_timeout_keeps_duplicate_but_access_loss_propagates() {
        for code in [DXGI_ERROR_WAIT_TIMEOUT, DXGI_ERROR_ACCESS_LOST] {
            let mut first = true;
            let result = acquire_presented(Duration::from_millis(750), |_, _| {
                if std::mem::take(&mut first) {
                    Ok(())
                } else {
                    Err(code.into())
                }
            });
            if code == DXGI_ERROR_WAIT_TIMEOUT {
                assert!(result.unwrap().is_none());
            } else {
                assert_eq!(result.unwrap_err().code(), code);
            }
        }
    }

    #[test]
    fn matches_secondary_output_by_full_signed_bounds_and_falls_back_to_output_zero() {
        let mut secondary = DXGI_OUTPUT_DESC {
            DesktopCoordinates: RECT {
                left: -1920,
                top: -120,
                right: 0,
                bottom: 960,
            },
            AttachedToDesktop: true.into(),
            ..Default::default()
        };
        let game = Some((-1920, -120, 0, 960));
        assert_eq!(match_output(&secondary, game, 1), OutputMatch::Game);
        let other_monitor = Some((0, 0, 1920, 1080));
        assert_eq!(
            match_output(&secondary, other_monitor, 1),
            OutputMatch::Other
        );
        assert_eq!(
            match_output(&secondary, other_monitor, 0),
            OutputMatch::OutputZero
        );
        assert_eq!(match_output(&secondary, None, 0), OutputMatch::OutputZero);
        secondary.AttachedToDesktop = false.into();
        assert_eq!(match_output(&secondary, game, 0), OutputMatch::Other);
    }
}
