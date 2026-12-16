//! v0.6.3 screen-first policy: persistent stream, bitmap fallback, 60s recovery cooldown.
//! Lazy start: constructing this object never captures. The host gates it to an active match.
use crate::native::{CaptureFeed, DesktopStream, FrameStatus, Result};
use crate::pick_pixels::{PickPixels, PickProbe};
use fuze_contract::{titles::Atlas, Layout};
use std::time::{Duration, Instant};
#[path = "screen_bitmap.rs"]
mod bitmap;

pub trait ScreenDriver {
    fn start(&mut self) -> Result<()>;
    fn stop(&mut self);
    fn pick_probe(&mut self, _probe: PickProbe) {}
    fn pick_pixels(&self, _bitmap: bool) -> Option<PickPixels<'_>> {
        None
    }
    fn stream(&mut self, timeout: Duration, active_layout: Layout) -> Result<FrameStatus>;
    fn bitmap(&mut self, active_layout: Layout) -> Result<()>;
    fn titles(&self, bitmap: bool) -> Result<Atlas<'_>>;
    fn diagnostic_pixels(&self, _bitmap: bool) -> Option<crate::native::DiagnosticPixels<'_>> {
        None
    }
    fn selection(&self, _bitmap: bool) -> Option<fuze_contract::selection_pixels::Evidence> {
        None
    }
}

#[derive(Default)]
pub struct NativeScreen {
    stream: Option<DesktopStream>,
    bitmap: bitmap::Reader,
    pick: PickProbe,
}
impl ScreenDriver for NativeScreen {
    fn pick_probe(&mut self, probe: PickProbe) {
        self.pick = probe;
    }
    fn pick_pixels(&self, bitmap: bool) -> Option<PickPixels<'_>> {
        if bitmap {
            self.bitmap.pick_pixels()
        } else {
            self.stream.as_ref()?.pick_pixels()
        }
    }
    fn diagnostic_pixels(&self, bitmap: bool) -> Option<crate::native::DiagnosticPixels<'_>> {
        if bitmap {
            self.bitmap.diagnostic_pixels()
        } else {
            self.stream
                .as_ref()
                .and_then(DesktopStream::diagnostic_pixels)
        }
    }
    fn selection(&self, bitmap: bool) -> Option<fuze_contract::selection_pixels::Evidence> {
        if bitmap {
            self.bitmap.frame.evidence
        } else {
            self.stream.as_ref().and_then(DesktopStream::selection)
        }
    }
    fn start(&mut self) -> Result<()> {
        self.stream = Some(DesktopStream::start_primary_screen()?);
        Ok(())
    }
    fn stop(&mut self) {
        self.stream = None;
    }
    fn stream(&mut self, timeout: Duration, active_layout: Layout) -> Result<FrameStatus> {
        self.stream
            .as_mut()
            .ok_or("capture-missing")?
            .next(timeout, active_layout, self.pick)
    }
    fn bitmap(&mut self, active_layout: Layout) -> Result<()> {
        self.bitmap.read(active_layout, self.pick)
    }
    fn titles(&self, bitmap: bool) -> Result<Atlas<'_>> {
        if bitmap {
            self.bitmap.titles()
        } else {
            self.stream.as_ref().ok_or("capture-missing")?.titles()
        }
    }
}

pub struct ScreenCapture<D: ScreenDriver = NativeScreen> {
    driver: D,
    epoch: Instant,
    retry_at: u64,
    waiting_since: u64,
    running: bool,
    saving: bool,
    bitmap: bool,
    ready: bool,
    seen: bool,
    busy: u8,
    generation: u64,
    sequence: u64,
    reason: Option<&'static str>,
    failure_details: Option<serde_json::Value>,
}
impl Default for ScreenCapture {
    fn default() -> Self {
        Self::with_driver(NativeScreen::default())
    }
}
impl<D: ScreenDriver> ScreenCapture<D> {
    /// Also used by the isolated end-to-end fixture driver; production always uses NativeScreen.
    pub fn with_driver(driver: D) -> Self {
        Self {
            driver,
            epoch: Instant::now(),
            retry_at: 0,
            waiting_since: 0,
            running: false,
            saving: false,
            bitmap: false,
            ready: false,
            seen: false,
            busy: 0,
            generation: 1,
            sequence: 0,
            reason: None,
            failure_details: None,
        }
    }
    fn failed(&mut self, now: u64, reason: &'static str) {
        self.driver.stop();
        self.running = false;
        self.bitmap = true;
        self.retry_at = now.saturating_add(60_000);
        self.reason = Some(reason);
        self.failure_details = None;
        self.busy = 0;
    }
    fn failed_error(
        &mut self,
        now: u64,
        reason: &'static str,
        error: &(dyn std::error::Error + 'static),
    ) {
        self.failed(now, reason);
        self.failure_details = Some(crate::native::failure_details(error));
    }
    fn start_stream(&mut self, now: u64) -> Result<()> {
        match self.driver.start() {
            Ok(()) => {
                self.running = true;
                self.waiting_since = now;
                self.seen = false;
                self.busy = 0;
                self.generation = self
                    .generation
                    .checked_add(1)
                    .ok_or("capture-generation-overflow")?;
            }
            Err(error) => self.failed_error(now, "screen-start", &*error),
        }
        Ok(())
    }
    fn accept(&mut self) -> Result<FrameStatus> {
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or("capture-sequence-overflow")?;
        self.ready = true;
        Ok(FrameStatus::Ready)
    }
    fn next_at(
        &mut self,
        now: u64,
        timeout: Duration,
        active_layout: Layout,
    ) -> Result<FrameStatus> {
        self.ready = false;
        if self.saving {
            self.driver
                .bitmap(active_layout)
                .map_err(|_| "capture-bitmap")?;
            self.bitmap = true;
            return self.accept();
        }
        if !self.running && now >= self.retry_at {
            self.start_stream(now)?;
        }
        if self.running {
            match self.driver.stream(timeout, active_layout) {
                Ok(FrameStatus::Ready) => {
                    let usable = self.driver.titles(false).map(|a| a.has_lit_pixel());
                    if matches!(usable, Ok(true)) {
                        self.bitmap = false;
                        self.reason = None;
                        self.failure_details = None;
                        self.waiting_since = now;
                        self.seen = true;
                        self.busy = 0;
                        return self.accept();
                    }
                    match usable {
                        Err(error) => self.failed_error(now, "screen-title-read", &*error),
                        Ok(false) => {
                            // This tests title ROIs, not the full screen. A dark game
                            // scene is not evidence of a broken DXGI stream: compare GDI first.
                            let bitmap_lit = self
                                .driver
                                .bitmap(active_layout)
                                .and_then(|_| self.driver.titles(true))
                                .map(|a| a.has_lit_pixel());
                            if matches!(bitmap_lit, Ok(false)) {
                                self.bitmap = false;
                                self.reason = None;
                                self.failure_details = None;
                                self.waiting_since = now;
                                self.seen = true;
                                self.busy = 0;
                                return self.accept();
                            }
                            self.failed(now, "screen-black-frame");
                            self.failure_details = Some(serde_json::json!({
                                "scope": "title-regions", "dxgiHasLitPixel": false,
                                "bitmapHasLitPixel": bitmap_lit.as_ref().ok(),
                                "bitmapError": bitmap_lit.as_ref().err().map(|e| crate::native::failure_details(&**e)),
                            }));
                        }
                        Ok(true) => unreachable!(),
                    }
                }
                Ok(FrameStatus::Resized) => {
                    self.waiting_since = now;
                    self.seen = false;
                    self.generation = self
                        .generation
                        .checked_add(1)
                        .ok_or("capture-generation-overflow")?;
                    return Ok(FrameStatus::Resized);
                }
                Ok(FrameStatus::Busy) => {
                    self.busy = self.busy.saturating_add(1);
                    if self.busy < 5 {
                        return Ok(FrameStatus::Busy);
                    }
                    self.failed(now, "screen-readback");
                }
                Ok(FrameStatus::Timeout | FrameStatus::Duplicate) => {
                    // A static display can stop delivering dirty frames. Periodically verify
                    // through bitmap too, so a silently dead stream cannot block the whole match.
                    let deadline = if self.seen { 8_000 } else { 2_000 };
                    if now.saturating_sub(self.waiting_since) >= deadline {
                        self.failed(now, "screen-timeout");
                    } else if self.seen {
                        return Ok(FrameStatus::Timeout);
                    }
                    // Until the first presentation, serve GDI without stopping DXGI
                    // or extending the startup deadline (including after a rebind).
                }
                Ok(FrameStatus::Suspended) => self.failed(now, "screen-frame"),
                Err(error) if error.to_string() == "desktop-output-moved" => {
                    // Release the old duplication before opening the new monitor.
                    self.driver.stop();
                    self.start_stream(now)?;
                    if self.running {
                        self.bitmap = false;
                        self.reason = None;
                        self.failure_details = None;
                        return Ok(FrameStatus::Resized);
                    }
                }
                Err(error) => self.failed_error(now, "screen-frame", &*error),
            }
        }
        self.driver
            .bitmap(active_layout)
            .map_err(|_| "capture-bitmap")?;
        self.bitmap = true;
        self.accept()
    }
}
impl<D: ScreenDriver> CaptureFeed for ScreenCapture<D> {
    fn pick_probe(&mut self, probe: PickProbe) {
        self.driver.pick_probe(probe);
    }
    fn pick_pixels(&self) -> Option<PickPixels<'_>> {
        self.ready
            .then(|| self.driver.pick_pixels(self.bitmap))
            .flatten()
    }
    fn diagnostic_pixels(&self) -> Option<crate::native::DiagnosticPixels<'_>> {
        self.ready
            .then(|| self.driver.diagnostic_pixels(self.bitmap))
            .flatten()
    }
    fn selection(&self) -> Option<fuze_contract::selection_pixels::Evidence> {
        self.driver.selection(self.bitmap)
    }
    fn saving(&mut self, saving: bool) {
        if self.saving == saving {
            return;
        }
        self.saving = saving;
        if saving {
            self.driver.stop();
            self.running = false;
            self.ready = false;
            self.bitmap = true;
        }
        // Resume immediately unless an actual capture failure already imposed a cooldown.
        // Saving itself is not a failure and must not delay the first selection.
    }
    fn next(&mut self, timeout: Duration, active_layout: Layout) -> Result<FrameStatus> {
        // Physical monitor coordinates, including a DPI-unaware embedding caller.
        let _dpi = bitmap::PhysicalPixels::new();
        self.next_at(
            self.epoch.elapsed().as_millis() as u64,
            timeout,
            active_layout,
        )
    }
    fn titles(&self) -> Result<Atlas<'_>> {
        if !self.ready {
            return Err("no-current-frame".into());
        }
        self.driver.titles(self.bitmap)
    }
    fn key(&self) -> (u64, u64) {
        (self.generation, self.sequence)
    }
    fn source(&self) -> &'static str {
        if self.bitmap {
            "screen-bitmap"
        } else if self.running {
            "screen-stream"
        } else {
            "waiting"
        }
    }
    fn fallback(&self) -> Option<&'static str> {
        if self.saving {
            None
        } else {
            self.reason
        }
    }
    fn fallback_details(&self) -> Option<&serde_json::Value> {
        if self.saving {
            None
        } else {
            self.failure_details.as_ref()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Driver {
        start_fail: bool,
        frame: FrameStatus,
        starts: u32,
        stops: u32,
        output_moved: bool,
        bitmaps: u32,
        black: bool,
        bitmap_black: bool,
        title_error: bool,
    }
    impl ScreenDriver for Driver {
        fn start(&mut self) -> Result<()> {
            self.starts += 1;
            if self.start_fail {
                Err("fixture-start".into())
            } else {
                Ok(())
            }
        }
        fn stop(&mut self) {
            self.stops += 1;
        }
        fn stream(&mut self, _: Duration, _: Layout) -> Result<FrameStatus> {
            if std::mem::take(&mut self.output_moved) {
                Err("desktop-output-moved".into())
            } else {
                Ok(self.frame)
            }
        }
        fn bitmap(&mut self, _: Layout) -> Result<()> {
            self.bitmaps += 1;
            Ok(())
        }
        fn titles(&self, bitmap: bool) -> Result<Atlas<'_>> {
            if self.title_error && !bitmap {
                return Err("fixture-title-error".into());
            }
            Ok(Atlas::new(
                if if bitmap {
                    self.bitmap_black
                } else {
                    self.black
                } {
                    &[0; 12]
                } else {
                    &[255; 12]
                },
                1,
                1,
            )?)
        }
    }
    fn capture() -> ScreenCapture<Driver> {
        ScreenCapture::with_driver(Driver {
            start_fail: false,
            frame: FrameStatus::Ready,
            starts: 0,
            stops: 0,
            output_moved: false,
            bitmaps: 0,
            black: false,
            bitmap_black: false,
            title_error: false,
        })
    }
    #[test]
    fn monitor_move_rebinds_immediately_and_resets_the_capture_generation() {
        let mut c = capture();
        c.next_at(0, Duration::ZERO, Layout::Three).unwrap();
        let generation = c.key().0;
        c.driver.output_moved = true;
        assert_eq!(
            c.next_at(2_000, Duration::ZERO, Layout::Three).unwrap(),
            FrameStatus::Resized
        );
        assert_eq!(c.driver.stops, 1);
        assert_eq!(c.driver.starts, 2);
        assert_eq!(c.key().0, generation + 1);
        assert_eq!(c.fallback(), None);
        assert_eq!(c.source(), "screen-stream");
        assert_eq!(
            c.next_at(2_120, Duration::ZERO, Layout::Three).unwrap(),
            FrameStatus::Ready
        );
        assert_eq!(c.driver.bitmaps, 0);
    }

    #[test]
    fn monitor_move_uses_bitmap_cooldown_when_rebind_fails() {
        let mut c = capture();
        c.next_at(0, Duration::ZERO, Layout::Three).unwrap();
        c.driver.output_moved = true;
        c.driver.start_fail = true;
        assert_eq!(
            c.next_at(2_000, Duration::ZERO, Layout::Three).unwrap(),
            FrameStatus::Ready
        );
        assert_eq!(c.driver.starts, 2);
        assert_eq!(c.source(), "screen-bitmap");
        assert_eq!(c.fallback(), Some("screen-start"));
        c.driver.start_fail = false;
        c.next_at(61_999, Duration::ZERO, Layout::Three).unwrap();
        assert_eq!(c.driver.starts, 2);
        c.next_at(62_000, Duration::ZERO, Layout::Three).unwrap();
        assert_eq!(c.driver.starts, 3);
        assert_eq!(c.source(), "screen-stream");
    }

    #[test]
    fn level_one_saving_releases_stream_and_resume_has_no_artificial_cooldown() {
        let mut c = capture();
        c.saving(true);
        c.next_at(0, Duration::ZERO, Layout::Three).unwrap();
        c.next_at(8000, Duration::ZERO, Layout::Three).unwrap();
        assert_eq!(c.driver.starts, 0);
        assert_eq!(c.driver.bitmaps, 2);
        c.saving(false);
        c.next_at(8250, Duration::ZERO, Layout::Three).unwrap();
        assert_eq!(c.source(), "screen-stream");
        c.saving(true);
        assert!(!c.running);
        c.next_at(9000, Duration::ZERO, Layout::Three).unwrap();
        assert_eq!(c.driver.starts, 1);
        c.saving(false);
        c.next_at(9250, Duration::ZERO, Layout::Three).unwrap();
        assert_eq!(c.source(), "screen-stream");
        assert_eq!(c.driver.starts, 2);
        assert_eq!(c.fallback(), None);
    }
    #[test]
    fn startup_failure_falls_back_immediately_and_recovers_after_cooldown() {
        let mut c = capture();
        c.driver.start_fail = true;
        assert_eq!(
            c.next_at(0, Duration::ZERO, Layout::Three).unwrap(),
            FrameStatus::Ready
        );
        assert_eq!(c.source(), "screen-bitmap");
        c.next_at(59_999, Duration::ZERO, Layout::Three).unwrap();
        assert_eq!(c.driver.starts, 1);
        c.driver.start_fail = false;
        c.next_at(60_000, Duration::ZERO, Layout::Three).unwrap();
        assert_eq!(c.source(), "screen-stream");
        assert_eq!(c.fallback(), None);
        assert_eq!(c.driver.starts, 2);
        assert_eq!(c.driver.bitmaps, 2);
    }
    #[test]
    fn startup_serves_bitmap_until_a_real_presentation_without_black_frame_cooldown() {
        let mut c = capture();
        c.driver.black = true;
        for (now, status) in [(0, FrameStatus::Duplicate), (100, FrameStatus::Timeout)] {
            c.driver.frame = status;
            assert_eq!(
                c.next_at(now, Duration::ZERO, Layout::Three).unwrap(),
                FrameStatus::Ready
            );
            assert_eq!(c.source(), "screen-bitmap");
            assert!(c.titles().unwrap().has_lit_pixel());
            assert_eq!(c.fallback(), None);
            assert!(c.fallback_details().is_none());
            assert!(!c.seen);
        }
        c.driver.black = false;
        c.driver.frame = FrameStatus::Ready;
        c.next_at(200, Duration::ZERO, Layout::Three).unwrap();
        assert_eq!(c.source(), "screen-stream");
        assert_eq!(c.key(), (2, 3));
        assert_eq!(
            (c.driver.starts, c.driver.stops, c.driver.bitmaps),
            (1, 0, 2)
        );
        c.driver.frame = FrameStatus::Duplicate;
        assert_eq!(
            c.next_at(300, Duration::ZERO, Layout::Three).unwrap(),
            FrameStatus::Timeout
        );
        assert!(c.titles().is_err());
        assert_eq!(c.key(), (2, 3));
        assert_eq!(c.driver.bitmaps, 2);
    }

    #[test]
    fn startup_stall_black_frames_and_stalled_active_stream_do_not_wait_forever() {
        let mut c = capture();
        c.driver.frame = FrameStatus::Timeout;
        assert_eq!(
            c.next_at(0, Duration::ZERO, Layout::Three).unwrap(),
            FrameStatus::Ready
        );
        assert_eq!(c.fallback(), None);
        c.driver.frame = FrameStatus::Duplicate;
        c.next_at(1_999, Duration::ZERO, Layout::Three).unwrap();
        assert_eq!(c.driver.stops, 0);
        assert_eq!(
            c.next_at(2_000, Duration::ZERO, Layout::Three).unwrap(),
            FrameStatus::Ready
        );
        assert_eq!(c.fallback(), Some("screen-timeout"));
        let mut c = capture();
        c.driver.black = true;
        c.next_at(0, Duration::ZERO, Layout::Three).unwrap();
        assert_eq!(c.fallback(), Some("screen-black-frame"));
        let mut c = capture();
        c.next_at(0, Duration::ZERO, Layout::Three).unwrap();
        c.driver.frame = FrameStatus::Timeout;
        c.next_at(8_000, Duration::ZERO, Layout::Three).unwrap();
        assert_eq!(c.source(), "screen-bitmap");
    }
    #[test]
    fn dark_scene_keeps_stream_but_title_read_errors_have_their_own_reason() {
        let mut c = capture();
        c.driver.black = true;
        c.driver.bitmap_black = true;
        c.next_at(0, Duration::ZERO, Layout::Three).unwrap();
        assert_eq!(c.source(), "screen-stream");
        assert_eq!(c.fallback(), None);
        c.driver.title_error = true;
        c.next_at(1, Duration::ZERO, Layout::Three).unwrap();
        assert_eq!(c.fallback(), Some("screen-title-read"));
        assert_eq!(
            c.fallback_details().unwrap()["operation"],
            "contract_validation"
        );
        c.saving(true);
        c.next_at(2, Duration::ZERO, Layout::Three).unwrap();
        assert_eq!(c.fallback(), None);
        assert_eq!(c.fallback_details(), None);
        c.saving(false);
        c.next_at(3, Duration::ZERO, Layout::Three).unwrap();
        assert_eq!(c.fallback(), Some("screen-title-read"));
        assert_eq!(c.driver.starts, 1); // real failure cooldown is retained
    }
    #[test]
    fn recovering_stream_keeps_bitmap_available_until_first_frame() {
        let mut c = capture();
        c.driver.start_fail = true;
        c.next_at(0, Duration::ZERO, Layout::Three).unwrap();
        c.driver.start_fail = false;
        c.driver.frame = FrameStatus::Timeout;
        assert_eq!(
            c.next_at(60_000, Duration::ZERO, Layout::Three).unwrap(),
            FrameStatus::Ready
        );
        assert_eq!(c.source(), "screen-bitmap");
        c.driver.frame = FrameStatus::Ready;
        c.next_at(60_500, Duration::ZERO, Layout::Three).unwrap();
        assert_eq!(c.source(), "screen-stream");
    }
}
