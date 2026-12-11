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
        let window =
            FindWindowW(w!("RiotWindowClass"), w!("League of Legends (TM) Client")).ok()?;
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
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        unsafe {
            match self.duplication.AcquireNextFrame(
                timeout.as_millis().min(750) as u32,
                &mut info,
                &mut resource,
            ) {
                Ok(()) => (),
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(FrameStatus::Timeout),
                // Access lost / mode changes are recovered by ScreenCapture's bounded fallback.
                Err(e) => return Err(e.into()),
            }
        }
        let _lease = FrameLease(&self.duplication);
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
        if self.on_primary_monitor {
            if let Some(regions) = pick.regions(self.selection(), self.size) {
                // The supplemental data comes from the same DXGI frame lease. A busy
                // supplemental readback must not invalidate the title frame.
                if self.pick_reader.read(&texture, &regions).is_ok() {
                    self.pick_regions = Some(regions);
                }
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
