//! Reusable GDI title atlas; no PNG, full-frame CPU allocation, or disk writes.
use crate::{
    native::Result,
    pick_pixels::{PickPixels, PickProbe},
    selection_frame::{CaptureRegions, SelectionFrame},
};
use fuze_contract::titles::{Atlas, Region};
use std::{
    mem::{size_of, zeroed},
    ptr::null_mut,
};
use windows_sys::Win32::{Foundation::*, Graphics::Gdi::*, UI::HiDpi::*};

pub(super) struct PhysicalPixels(DPI_AWARENESS_CONTEXT);
impl PhysicalPixels {
    pub fn new() -> Self {
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}
impl Drop for PhysicalPixels {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                SetThreadDpiAwarenessContext(self.0);
            }
        }
    }
}
struct DisplayDc(HDC);
impl Drop for DisplayDc {
    fn drop(&mut self) {
        unsafe {
            ReleaseDC(null_mut(), self.0);
        }
    }
}
struct Dib {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    pixels: *mut u8,
}
impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}
impl Dib {
    fn new(source: HDC, width: u32, height: u32) -> Result<Self> {
        unsafe {
            let dc = CreateCompatibleDC(source);
            if dc.is_null() {
                return Err("capture-bitmap-dc".into());
            }
            let mut info: BITMAPINFO = zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..zeroed()
            };
            let mut pixels = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut pixels, null_mut(), 0);
            if bitmap.is_null() || pixels.is_null() {
                if !bitmap.is_null() {
                    DeleteObject(bitmap);
                }
                DeleteDC(dc);
                return Err("capture-bitmap-allocation".into());
            }
            let previous = SelectObject(dc, bitmap);
            if previous.is_null() || previous as isize == -1 {
                DeleteObject(bitmap);
                DeleteDC(dc);
                return Err("capture-bitmap-select".into());
            }
            Ok(Self {
                dc,
                bitmap,
                previous,
                pixels: pixels.cast(),
            })
        }
    }
    fn copy(&self, source: HDC, monitor: RECT, x: u32, y: u32, area: Region) -> bool {
        unsafe {
            BitBlt(
                self.dc,
                x as i32,
                y as i32,
                area.width as i32,
                area.height as i32,
                source,
                monitor.left + area.x as i32,
                monitor.top + area.y as i32,
                SRCCOPY,
            ) != 0
        }
    }
}
#[derive(Default)]
pub(super) struct Reader {
    dib: Option<Dib>,
    size: (u32, u32),
    pub frame: SelectionFrame,
    pick_dib: Option<Dib>,
    pick_size: (u32, u32),
    pick_regions: Option<[Region; 2]>,
    screen: (u32, u32),
}
impl Reader {
    pub fn read(&mut self, active_layout: fuze_contract::Layout, pick: PickProbe) -> Result<()> {
        self.pick_regions = None;
        unsafe {
            let rect = if let Some((l, t, r, b)) =
                crate::game_client_rect().or_else(crate::game_monitor_rect)
            {
                RECT {
                    left: l,
                    top: t,
                    right: r,
                    bottom: b,
                }
            } else {
                let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
                let mut info: MONITORINFO = zeroed();
                info.cbSize = size_of::<MONITORINFO>() as u32;
                if monitor.is_null() || GetMonitorInfoW(monitor, &mut info) == 0 {
                    return Err("capture-monitor".into());
                }
                info.rcMonitor
            };
            self.screen = (
                (rect.right - rect.left) as u32,
                (rect.bottom - rect.top) as u32,
            );
            let regions = CaptureRegions::new(self.screen)?;
            let plan = regions.bitmap_plan();
            let size = plan.size;
            let dc = DisplayDc(GetDC(null_mut()));
            if dc.0.is_null() {
                return Err("capture-bitmap-source".into());
            }
            if self.size != size || self.dib.is_none() {
                self.dib = Some(Dib::new(dc.0, size.0, size.1)?);
                self.size = size;
            }
            let dib = self.dib.as_ref().ok_or("capture-bitmap-missing")?;
            let copied = plan
                .strips
                .into_iter()
                .all(|(area, y)| dib.copy(dc.0, rect, 0, y, area));
            // Flush any queued copies before reading or reusing the DIB, even on failure.
            let flushed = GdiFlush() != 0;
            if !copied {
                return Err("capture-bitmap-copy".into());
            }
            if !flushed {
                return Err("capture-bitmap-flush".into());
            }
            self.frame.read(&regions, active_layout, |area, y| {
                std::slice::from_raw_parts(
                    dib.pixels.add(plan.row_offset(area, y)),
                    regions.areas[area].width as usize * 4,
                )
            })?;
            if let Some([hud, cards]) = pick.regions(self.frame.evidence, self.screen) {
                let size = (hud.width + cards.width, hud.height.max(cards.height));
                if self.pick_size != size || self.pick_dib.is_none() {
                    self.pick_dib = Dib::new(dc.0, size.0, size.1).ok();
                    if let Some(dib) = &self.pick_dib {
                        // The shorter strip leaves a few rows untouched by BitBlt.
                        std::ptr::write_bytes(dib.pixels, 0, (size.0 * size.1 * 4) as usize);
                        self.pick_size = size;
                    }
                }
                if let Some(dib) = &self.pick_dib {
                    // Always flush the two copies, including a partially failed probe.
                    let hud_copied = dib.copy(dc.0, rect, 0, 0, hud);
                    let cards_copied = dib.copy(dc.0, rect, hud.width, 0, cards);
                    if GdiFlush() != 0 && hud_copied && cards_copied {
                        self.pick_regions = Some([hud, cards]);
                    }
                }
            }
            Ok(())
        }
    }
    pub fn titles(&self) -> Result<Atlas<'_>> {
        self.frame.titles()
    }
    pub fn diagnostic_pixels(&self) -> Option<crate::native::DiagnosticPixels<'_>> {
        self.frame.diagnostic_pixels()
    }

    pub fn pick_pixels(&self) -> Option<PickPixels<'_>> {
        let dib = self.pick_dib.as_ref()?;
        let regions = self.pick_regions?;
        let bytes = unsafe {
            std::slice::from_raw_parts(
                dib.pixels,
                (self.pick_size.0 * self.pick_size.1 * 4) as usize,
            )
        };
        PickPixels::packed(bytes, regions, self.screen)
    }
}
