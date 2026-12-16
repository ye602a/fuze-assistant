//! GPU desktop duplication, without WGC's capture indicator or a permission dialog.
//! Only selection and pick ROIs are copied to CPU memory.
use super::*;
use crate::{
    pick_pixels::{PickPixels, PickProbe},
    selection_frame::CaptureRegions,
};
use fuze_contract::titles::Atlas;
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

pub struct DesktopStream {
    duplication: IDXGIOutputDuplication,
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
        let device = Device::on_adapter(adapter)?;
        let duplication = unsafe {
            output
                .cast::<IDXGIOutput1>()?
                .DuplicateOutput(&device.device)?
        };
        Ok(Self {
            duplication,
            reader: SelectionReader::new(&device),
            pick_reader: RoiReader::new(&device),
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
        let duplication = &self.duplication;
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

#[cfg(test)]
mod tests {
    use super::*;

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
