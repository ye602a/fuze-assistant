//! Session-scoped control-thread host shared by offline GPU input and real owned-window WGC.
//! Game attachment is explicit; no automatic startup. UI has its own message thread.
use crate::{recovery::Supervisor, Result};
use fuze_capture::native::{CaptureFeed, FrameStatus, OwnedWindowStream};
use fuze_contract::{
    titles::Atlas,
    wire::{Identity, Reply, Request, TitleKind},
    Snapshot,
};
use fuze_data::Prepared;
use fuze_native_overlay::native::HiddenOverlay;
use fuze_runtime::{
    gate::{Mode, Selection},
    session::{FrameKey, Phase, Session, Ticket},
};
use std::time::{Duration, Instant};
#[derive(Clone, Copy, Default)]
struct DiagnosticFrame {
    key: Option<(u64, u64)>,
    source: &'static str,
    fallback: Option<&'static str>,
    evidence: Option<fuze_contract::selection_pixels::Evidence>,
}
impl DiagnosticFrame {
    fn from_feed(feed: &dyn CaptureFeed) -> Self {
        Self {
            key: Some(feed.key()),
            source: feed.source(),
            fallback: feed.fallback(),
            evidence: feed.selection(),
        }
    }
}
struct InFlightOcr {
    ticket: Ticket,
    identity: Identity,
    layout: fuze_contract::Layout,
    roi_bytes: usize,
    started: Instant,
    captured: u64,
    evidence: Option<fuze_contract::selection_pixels::Evidence>,
    pick_visual: Option<crate::augment_picks::VisualSnapshot>,
    discarded: bool,
}
pub struct Pipeline {
    pub(crate) picks: crate::augment_picks::Recorder,
    pub(crate) tencent: Option<crate::tencent_data::Pending>,
    pub(crate) diagnostics: crate::recognition_log::Probe,
    diagnostic_level: Option<u8>,
    champion: u32,
    phase: Phase,
    ocr_frame: DiagnosticFrame,
    diagnostic_ocr: Option<serde_json::Value>,
    diagnostic_active: bool,
    pub title_reads: fuze_contract::CardSlots<fuze_contract::wire::TitleRead>,
    pub frames: crate::overlay_frame::Publisher,
    tiers: std::collections::HashMap<u32, u64>,
    pub(crate) art: Option<crate::overlay_art::Art>,
    retention: crate::retention::Retention,
    offer_confirmed_at: u64,
    screen_gate: fuze_runtime::screen_gate::ScreenGate,
    pub capture_state: &'static str,
    pub last_capture: Option<Instant>,
    session: Session,
    pub worker: Supervisor,
    in_flight: Option<InFlightOcr>,
    pub overlay: HiddenOverlay,
    capture: Option<Box<dyn CaptureFeed>>,
    dataset: String,
    epoch: Instant,
    closed: bool,
    capture_failure: Option<serde_json::Value>,
    next_capture_at: u64,
    pub skipped_frames: u64,
    pub busy_frames: u64,
    busy_streak: u8,
}
pub struct Delivery {
    pub title_kind: TitleKind,
    pub display_visible: bool,
    pub retained: bool,
    pub snapshot: Snapshot,
    pub roi_bytes: usize,
    pub ocr_ms: f64,
    pub total_ms: f64,
}
fn finish_session(
    session: &mut Session,
    ticket: Ticket,
    slots: fuze_contract::CardSlots<fuze_contract::Slot>,
    selection: Selection,
    now: u64,
) -> Result<Option<Snapshot>> {
    let snapshot = session.finish(ticket, slots, selection, now);
    // A completed but expired reply has no transport error. Signal exhaustion to Controller
    // so its bounded backoff replaces the worker instead of leaving a timerless session.
    if snapshot.is_none() && session.faulted() {
        Err("worker-result-expired")
    } else {
        Ok(snapshot)
    }
}

fn select_occlusion_policy(
    evidence: Option<fuze_contract::selection_pixels::Evidence>,
    click_observer_active: bool,
    offer_confirmed_at: u64,
    invalidated_at: u64,
) -> crate::retention::OcclusionPolicy {
    use crate::retention::OcclusionPolicy;
    use fuze_contract::selection_pixels::Evidence;
    let open_screen = matches!(
        evidence,
        Some(Evidence::Visible | Evidence::TitlesOnly | Evidence::Partial)
    );
    if !open_screen {
        return OcclusionPolicy::Strict;
    }
    if click_observer_active {
        if offer_confirmed_at != 0 && invalidated_at <= offer_confirmed_at {
            OcclusionPolicy::UnclickedOpenScreen
        } else {
            // A click occurred since this offer was confirmed (e.g. reroll or pick):
            // use strict short grace so rerolled or closed slots never linger.
            OcclusionPolicy::Strict
        }
    } else {
        OcclusionPolicy::ScreenOpen
    }
}

fn effective_retention_inputs(
    slots: &fuze_contract::CardSlots<fuze_contract::Slot>,
    title_kind: TitleKind,
    title_reads: &fuze_contract::CardSlots<fuze_contract::wire::TitleRead>,
    base_policy: crate::retention::OcclusionPolicy,
) -> (TitleKind, crate::retention::OcclusionPolicy) {
    use crate::retention::OcclusionPolicy;
    use fuze_contract::{wire::TitleRead, Slot};
    // When every slot is unreadable as an augment AND OCR clearly read non-catalog / shard
    // titles across the panel (e.g. a new Stat Anvil shard name or non-augment 3-card modal),
    // never let hover-occlusion retention hold a stale previous augment offer on screen.
    if title_kind == TitleKind::Unknown && slots.iter().all(|s| *s == Slot::Unreadable) {
        let non_catalog = title_reads
            .iter()
            .filter(|r| matches!(r, TitleRead::NoCatalog | TitleRead::StatShard))
            .count();
        if non_catalog == title_reads.layout().count() {
            return (TitleKind::StatShard, OcclusionPolicy::Strict);
        }
        if non_catalog >= 2 && base_policy == OcclusionPolicy::UnclickedOpenScreen {
            return (title_kind, OcclusionPolicy::Strict);
        }
    }
    (title_kind, base_policy)
}

fn capture_delay(source: &str, fast_active: bool, mode: Mode, interval: u64) -> Option<u64> {
    if !fast_active {
        Some(500)
    } else if source.starts_with("screen-") {
        Some(if matches!(mode, Mode::Pending | Mode::Selection) {
            interval
        } else {
            500
        })
    } else {
        None
    }
}

impl Pipeline {
    pub fn scheduling(&self) -> (fuze_runtime::gate::Mode, u64, Option<u8>) {
        let (d, next) = self.session.level_schedule(self.now());
        (d.mode, d.interval_ms, next)
    }
    pub fn new(worker: Supervisor, data: &Prepared, champion: u32) -> Result<Self> {
        Self::new_inner(worker, data, champion, false, false)
    }
    pub fn managed(worker: Supervisor, data: &Prepared, champion: u32) -> Result<Self> {
        Self::new_inner(worker, data, champion, true, false)
    }
    pub fn windowless(worker: Supervisor, data: &Prepared, champion: u32) -> Result<Self> {
        Self::new_inner(worker, data, champion, false, true)
    }
    fn new_inner(
        worker: Supervisor,
        data: &Prepared,
        champion: u32,
        persist: bool,
        headless: bool,
    ) -> Result<Self> {
        let dataset = data.identity();
        let recognition_only = data.scope() == fuze_data::Scope::Ocr;
        let detail = if recognition_only {
            fuze_data::champion_detail::Detail {
                augments: data.recognition_cards(),
                ..Default::default()
            }
        } else {
            data.champion_detail(champion)?
        };
        let tiers = detail
            .augments
            .iter()
            .filter_map(|a| a.tier.filter(|t| *t > 0).map(|t| (a.id, t)))
            .collect();
        let mut session = Session::new(dataset.clone())?;
        session.update_phase(Phase::Loading)?;
        let mut stats = if recognition_only {
            Default::default()
        } else {
            data.recommendations(champion)?
        };
        stats.retain(|id, _| fuze_contract::skill_choice::get(*id).is_none());
        let history = if recognition_only {
            None
        } else {
            Some(std::sync::Arc::new(
                fuze_data::decision_evidence::HistoryContext::new(
                    dataset.clone(),
                    champion,
                    data.hero_reference(champion)?,
                    &stats,
                ),
            ))
        };
        let frames = crate::overlay_frame::Publisher::with_catalog(
            detail.augments,
            data.recognition_cards(),
            stats
                .iter()
                .filter_map(|(id, r)| r.score.map(|s| (*id, s)))
                .collect(),
        )
        .with_history(history);
        let overlay = if headless {
            HiddenOverlay::headless(session.generation(), dataset.clone())
        } else if persist {
            HiddenOverlay::with_placement(
                session.generation(),
                dataset.clone(),
                stats,
                Box::new(crate::window_memory::Memory::new("augments", false)),
            )?
        } else {
            HiddenOverlay::with_statistics(session.generation(), dataset.clone(), stats)?
        };
        Ok(Self {
            picks: Default::default(),
            tencent: None,
            diagnostics: Default::default(),
            diagnostic_level: None,
            champion,
            phase: Phase::Loading,
            ocr_frame: Default::default(),
            diagnostic_ocr: None,
            diagnostic_active: false,
            title_reads: Default::default(),
            frames,
            tiers,
            art: None,
            retention: Default::default(),
            offer_confirmed_at: 0,
            screen_gate: Default::default(),
            capture_state: "waiting",
            last_capture: None,
            session,
            worker,
            in_flight: None,
            overlay,
            capture: None,
            dataset,
            epoch: Instant::now(),
            closed: false,
            capture_failure: None,
            next_capture_at: 0,
            skipped_frames: 0,
            busy_frames: 0,
            busy_streak: 0,
        })
    }
    pub fn cancellation(&self) -> fuze_native_overlay::native::Cancellation {
        self.overlay.cancellation()
    }
    fn cancel_if_requested(&mut self) -> Result<bool> {
        if !self.overlay.cancellation().cancelled() {
            return Ok(false);
        }
        self.capture = None;
        self.in_flight = None;
        self.worker.stop()?;
        self.closed = true;
        self.frames.clear();
        Ok(true)
    }
    fn discard_in_flight(&mut self) {
        if let Some(job) = &mut self.in_flight {
            job.discarded = true;
        }
    }
    fn reset_retention(&mut self) {
        self.diagnostics.control.reset_pending();
        self.retention = Default::default();
        self.offer_confirmed_at = 0;
    }
    fn occlusion_policy(
        &self,
        evidence: Option<fuze_contract::selection_pixels::Evidence>,
    ) -> crate::retention::OcclusionPolicy {
        select_occlusion_policy(
            evidence,
            self.picks.click_observer_active(),
            self.offer_confirmed_at,
            self.picks.invalidated_at(),
        )
    }
    fn apply_retention(
        &mut self,
        slots: &fuze_contract::CardSlots<fuze_contract::Slot>,
        title_kind: TitleKind,
        evidence: Option<fuze_contract::selection_pixels::Evidence>,
        captured: u64,
        now: u64,
    ) -> crate::retention::Display {
        let base_policy = self.occlusion_policy(evidence);
        let (retention_kind, policy) =
            effective_retention_inputs(slots, title_kind, &self.title_reads, base_policy);
        let display = self
            .retention
            .apply_with_policy(slots, retention_kind, now, policy);
        if !display.visible {
            self.offer_confirmed_at = 0;
        } else if !display.retained {
            self.offer_confirmed_at = captured;
        }
        display
    }
    pub fn dataset(&self) -> &str {
        &self.dataset
    }
    pub fn tier(&self, id: u32) -> Option<u64> {
        self.tiers.get(&id).copied()
    }
    pub fn now(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }
    pub fn wake_at(&self) -> Option<u64> {
        if self.closed {
            None
        } else {
            let now = self.now();
            self.picks
                .capture_at(self.session.wake_at(now), self.next_capture_at)
                .map(|at| {
                    let at = if self.in_flight.is_some() {
                        // Poll in-flight OCR every 25ms and never block fast pixel-gate dismissal.
                        at.min(self.next_capture_at.max(now))
                            .min(now.saturating_add(25))
                    } else {
                        at.max(self.next_capture_at)
                    };
                    self.retention
                        .deadline()
                        .map_or(at, |deadline| at.min(deadline))
                })
        }
    }
    pub fn clear_level(&mut self) {
        self.diagnostic_level = None;
        self.session.clear_level();
    }
    pub(crate) fn closed_window(&self) -> Option<fuze_runtime::gate::ClosedWindow> {
        self.session.closed_window()
    }
    pub(crate) fn restore_closed_window(&mut self, state: fuze_runtime::gate::ClosedWindow) {
        self.session.restore_closed_window(state);
    }
    pub fn level_gate(&mut self, enabled: bool) {
        self.session.level_gate(enabled);
    }
    pub fn level_sample(&mut self, level: u8, age: u64) {
        self.diagnostic_level = (age <= 10_000).then_some(level);
        self.session
            .update_level(level, self.now().saturating_sub(age));
    }
    pub fn level(&mut self, level: u8) {
        self.diagnostic_level = Some(level);
        self.session.update_level(level, self.now());
    }
    pub fn life_sample(&mut self, dead: Option<bool>) {
        self.session.update_dead(dead, self.now());
    }
    pub fn phase(&mut self, phase: Phase) -> Result<()> {
        if let Some(cleanup) = self.session.update_phase(phase)? {
            self.phase = phase;
            self.discard_in_flight();
            self.reset_retention();
            self.screen_gate = Default::default();
            self.frames.clear();
            if cleanup.stop_capture {
                self.capture = None;
            }
            if !self
                .overlay
                .reset(cleanup.generation, self.dataset.clone())?
            {
                return Err("overlay-reset");
            }
            if matches!(phase, Phase::Disconnected | Phase::PostGame) {
                self.in_flight = None;
                self.worker.stop()?;
                self.closed = true;
                self.frames.clear();
            }
        }
        Ok(())
    }
    pub fn capture_failure(&self) -> Option<&serde_json::Value> {
        self.capture_failure.as_ref()
    }
    pub fn has_capture(&self) -> bool {
        self.capture.is_some()
    }
    pub fn capture_source(&self) -> &'static str {
        self.capture.as_ref().map_or("waiting", |c| c.source())
    }
    pub fn capture_fallback(&self) -> Option<&'static str> {
        self.capture.as_ref().and_then(|c| c.fallback())
    }
    pub fn capture_screen(&mut self) -> Result<()> {
        self.capture_feed(Box::new(fuze_capture::screen::ScreenCapture::default()))
    }
    /// Shared installation path for production screen capture and isolated transport fixtures.
    pub fn capture_feed(&mut self, feed: Box<dyn CaptureFeed>) -> Result<()> {
        self.picks.cancel();
        if self.closed || self.overlay.cancellation().cancelled() || self.wake_at().is_none() {
            return Err("capture-phase");
        }
        self.capture = None;
        self.discard_in_flight();
        self.reset_retention();
        self.screen_gate = Default::default();
        self.frames.clear();
        let cleanup = self.session.capture_replaced()?;
        if !self
            .overlay
            .reset(cleanup.generation, self.dataset.clone())?
        {
            return Err("overlay-reset");
        }
        self.capture_failure = None;
        self.capture = Some(feed);
        self.capture_state = "waiting-frame";
        self.next_capture_at = 0;
        Ok(())
    }
    pub fn capture_owned(&mut self, hwnd: isize, visible_ci: bool) -> Result<()> {
        self.picks.cancel();
        if self.closed || self.wake_at().is_none() {
            return Err("capture-phase");
        }
        self.capture = None;
        self.discard_in_flight();
        self.reset_retention();
        self.screen_gate = Default::default();
        self.frames.clear();
        let cleanup = self.session.capture_replaced()?;
        if !self
            .overlay
            .reset(cleanup.generation, self.dataset.clone())?
        {
            return Err("overlay-reset");
        }
        self.capture_failure = None;
        match OwnedWindowStream::start(hwnd, visible_ci) {
            Ok(stream) => {
                self.capture = Some(Box::new(stream));
                self.capture_state = "waiting-frame";
            }
            Err(error) => {
                self.capture_failure = Some(fuze_capture::native::failure_details(&*error));
                return Err("capture-start");
            }
        }
        Ok(())
    }
    pub fn recognize(&mut self, key: FrameKey, atlas: &Atlas<'_>) -> Result<Option<Delivery>> {
        self.ocr_frame = DiagnosticFrame {
            key: Some((key.epoch, key.sequence)),
            source: "atlas",
            ..Default::default()
        };
        let result = self.recognize_with_icons(key, atlas, None, None, 0);
        if let Err(error) = result {
            self.check_failure(Some(error), self.ocr_frame);
        }
        result
    }
    fn recognize_with_icons(
        &mut self,
        key: FrameKey,
        atlas: &Atlas<'_>,
        icons: Option<Vec<u8>>,
        evidence: Option<fuze_contract::selection_pixels::Evidence>,
        captured: u64,
    ) -> Result<Option<Delivery>> {
        if self.closed || self.cancel_if_requested()? {
            return Ok(None);
        }
        let Some(ticket) = self.session.begin(key, self.now()) else {
            return Ok(None);
        };
        let started = Instant::now();
        let request = Request::from_atlas_with_icons(
            Identity {
                generation: ticket.generation,
                sequence: ticket.sequence,
            },
            atlas,
            icons,
        );
        let roi_bytes = request.pixels.len();
        if self.diagnostic_active {
            self.diagnostic_ocr = Some(serde_json::json!({"attempted":true}));
        }
        let identity = request.id;
        let reply = match self.worker.run(request, Duration::from_secs(3)) {
            Ok(reply) => reply,
            Err(error) => {
                if self.diagnostic_active {
                    self.diagnostic_ocr = Some(serde_json::json!({
                        "attempted": true, "error": error,
                        "workerCause": self.worker.last_failure(),
                        "recovered": self.worker.recovered(), "backend": self.worker.backend(),
                        "elapsedMs": started.elapsed().as_millis(), "timeoutMs": 3000,
                    }));
                }
                self.session.fail(ticket, self.now());
                return Err(error);
            }
        };
        if self.cancel_if_requested()? {
            self.session.fail(ticket, self.now());
            return Ok(None);
        }
        let job = InFlightOcr {
            ticket,
            identity,
            layout: atlas.layout,
            roi_bytes,
            started,
            captured,
            evidence,
            pick_visual: None,
            discarded: false,
        };
        self.deliver(&job, reply)
    }

    // Both reply paths must inspect the original slots, including titles rejected by
    // ScreenGate. Only a completed, current ticket can advance the persistence timer.
    fn deliver(&mut self, job: &InFlightOcr, reply: Reply) -> Result<Option<Delivery>> {
        let InFlightOcr {
            ticket,
            started,
            captured,
            evidence,
            roi_bytes,
            ..
        } = *job;
        let Reply::Result {
            slots,
            title_kind: raw_kind,
            title_reads,
            ocr_ms,
            ..
        } = reply
        else {
            self.session.fail(ticket, self.now());
            return Err("worker-result");
        };
        if slots.layout() != job.layout || title_reads.layout() != job.layout {
            self.session.fail(ticket, self.now());
            return Err("worker-layout");
        }
        let accepted = self.screen_gate.accept_titles(&slots, raw_kind);
        if self.diagnostic_active {
            self.diagnostic_ocr = Some(serde_json::json!({
                "attempted": true, "slots": slots, "titleKind": raw_kind, "titleReads": title_reads,
                "accepted": accepted, "ocrMs": ocr_ms,
            }));
        }
        let (slots, rejected, title_kind) = if accepted {
            (slots, None, raw_kind)
        } else {
            (job.layout.empty_slots(), Some(slots), TitleKind::Unknown)
        };
        let selection = match title_kind {
            TitleKind::StatShard => Selection::StatShard,
            TitleKind::SkillChoice => Selection::SkillChoice,
            TitleKind::Candidate => Selection::Candidate,
            TitleKind::Unknown => Selection::Unknown,
        };
        let now = self.now();
        let Some(snapshot) = finish_session(&mut self.session, ticket, slots, selection, now)?
        else {
            return Ok(None);
        };
        self.title_reads = title_reads;
        let now = self.now();
        let display = self.apply_retention(&snapshot.slots, title_kind, evidence, captured, now);
        let mut shown = snapshot.clone();
        self.capture_state = if title_kind == TitleKind::StatShard {
            "stat-shards"
        } else if display.retained {
            "retaining"
        } else {
            "receiving"
        };
        shown.slots = display.slots;
        self.frames.publish(
            shown.clone(),
            display.visible,
            display.retained,
            self.retention
                .deadline()
                .map(|ms| self.epoch + Duration::from_millis(ms)),
        );
        if let Some(art) = self.art.as_mut() {
            art.request(&shown.slots);
            art.poll(&self.overlay);
        }
        if !self.overlay.update_retained(
            shown,
            self.retention
                .deadline()
                .map(|ms| self.epoch + Duration::from_millis(ms)),
        )? {
            return Err("overlay-delivery");
        }
        let delivery = Delivery {
            title_kind,
            display_visible: display.visible,
            retained: display.retained,
            snapshot,
            roi_bytes,
            ocr_ms,
            total_ms: started.elapsed().as_secs_f64() * 1000.,
        };
        let original = rejected.as_ref().unwrap_or(&delivery.snapshot.slots);
        if let Some(reason) = self.diagnostics.control.detect(|detector| {
            detector.observe(started, evidence, raw_kind, &title_reads, original)
        }) {
            let mut metadata = self.fullscreen_metadata(self.ocr_frame, None);
            metadata["titleKind"] = serde_json::json!(raw_kind);
            metadata["titleReads"] = serde_json::json!(title_reads);
            metadata["slots"] = serde_json::json!(original);
            metadata["ocr"] = serde_json::json!({"accepted": accepted, "ocrMs": ocr_ms, "totalMs": delivery.total_ms, "backend": self.worker.backend()});
            self.diagnostics.anomaly(reason, metadata);
        }
        Ok(Some(delivery))
    }
    fn begin_async_recognize(
        &mut self,
        key: FrameKey,
        atlas: &Atlas<'_>,
        icons: Option<Vec<u8>>,
        captured: u64,
        evidence: Option<fuze_contract::selection_pixels::Evidence>,
        pick_visual: Option<crate::augment_picks::VisualSnapshot>,
    ) -> Result<()> {
        if self.closed || self.in_flight.is_some() || self.cancel_if_requested()? {
            return Ok(());
        }
        let Some(ticket) = self.session.begin(key, self.now()) else {
            return Ok(());
        };
        let started = Instant::now();
        let request = Request::from_atlas_with_icons(
            Identity {
                generation: ticket.generation,
                sequence: ticket.sequence,
            },
            atlas,
            icons,
        );
        let roi_bytes = request.pixels.len();
        let identity = match self.worker.submit(request) {
            Ok(id) => id,
            Err(error) => {
                self.session.fail(ticket, self.now());
                return Err(error);
            }
        };
        self.in_flight = Some(InFlightOcr {
            ticket,
            identity,
            layout: atlas.layout,
            roi_bytes,
            started,
            captured,
            evidence,
            pick_visual,
            discarded: false,
        });
        Ok(())
    }
    fn poll_in_flight(&mut self) -> Result<Option<Delivery>> {
        let Some(job) = self.in_flight.take() else {
            return Ok(None);
        };
        let reply = match self.worker.try_poll(job.identity) {
            Some(Ok(reply)) => reply,
            Some(Err(error)) => {
                self.session.fail(job.ticket, self.now());
                self.picks.cancel();
                return Err(error);
            }
            None => {
                if job.started.elapsed() >= Duration::from_secs(3) {
                    let error = self.worker.fail_pending("worker-timeout");
                    self.session.fail(job.ticket, self.now());
                    self.picks.cancel();
                    return Err(error);
                }
                self.in_flight = Some(job);
                return Ok(None);
            }
        };
        if job.discarded
            || self.closed
            || self.cancel_if_requested()?
            || job.ticket.generation != self.session.generation()
            || {
                let invalidated_at = self.picks.invalidated_at();
                invalidated_at != 0 && job.captured <= invalidated_at
            }
        {
            self.session.discard(job.ticket);
            return Ok(None);
        }
        let Some(delivery) = self.deliver(&job, reply)? else {
            return Ok(None);
        };
        if job.evidence == Some(fuze_contract::selection_pixels::Evidence::Visible) {
            self.picks.offer_visual(
                &delivery.snapshot.slots,
                delivery.title_kind,
                job.captured,
                job.pick_visual,
            );
        }
        if matches!(
            job.evidence,
            Some(
                fuze_contract::selection_pixels::Evidence::Visible
                    | fuze_contract::selection_pixels::Evidence::Partial
            )
        ) || delivery.title_kind == TitleKind::SkillChoice
        {
            self.session.screen_visible(self.now());
        }
        Ok(Some(delivery))
    }
    /// At most one capture/readback/inference. Caller sleeps until wake_at or control event.
    pub fn tick_wgc(&mut self) -> Result<Option<Delivery>> {
        if self.cancel_if_requested()? {
            return Ok(None);
        }
        let polled = self
            .poll_in_flight()
            .inspect_err(|error| self.check_failure(Some(error), self.ocr_frame))?;
        if let Some(delivery) = polled {
            self.expire_retained()?;
            return Ok(Some(delivery));
        }
        if let Some(result) = self.tencent.as_ref().and_then(|p| p.poll()) {
            self.tencent = None;
            if let Ok(extra) = result {
                self.tiers = extra
                    .detail
                    .augments
                    .iter()
                    .filter_map(|a| a.tier.map(|t| (a.id, t)))
                    .collect();
                self.frames.supplement(
                    extra.detail.augments,
                    extra
                        .statistics
                        .iter()
                        .filter_map(|(id, r)| r.score.map(|s| (*id, s)))
                        .collect(),
                    extra.history,
                );
                let _ = self.overlay.statistics(extra.statistics);
            }
        }
        let saving = self.scheduling().0 == Mode::Saving;
        if let Some(capture) = self.capture.as_mut() {
            capture.saving(saving);
        }
        let recognition_due = self.in_flight.is_none()
            && self.now() >= self.next_capture_at
            && self
                .session
                .wake_at(self.now())
                .is_some_and(|at| self.now() >= at);
        let fast_active = recognition_due || self.in_flight.is_some();
        let capture_due = self.now() >= self.next_capture_at
            && (self.in_flight.is_some() || self.wake_at().is_some_and(|at| self.now() >= at));
        let diagnostic_due = self.diagnostics.begin();
        if !capture_due && !diagnostic_due {
            self.expire_retained()?;
            self.skipped_frames = self.skipped_frames.saturating_add(1);
            return Ok(None);
        }
        // Separate GDI probes cannot drain the production DXGI stream, enter a gate or publish.
        if !capture_due {
            if let Some(capture) = self.capture.as_ref() {
                let metadata = self.diagnostic_metadata("level-or-schedule-gate", &**capture);
                self.diagnostics.gated(metadata);
            }
            self.expire_retained()?;
            return Ok(None);
        }
        let Some(mut capture) = self.capture.take() else {
            return Err("capture-missing");
        };
        self.diagnostic_active = diagnostic_due;
        self.diagnostic_ocr = None;
        let mut diagnostic_sample = None;
        let mut ready_at = None;
        capture.pick_probe(self.picks.probe());
        let captured = crate::augment_picks::Recorder::timestamp();
        let result = (|| match capture
            .next(Duration::from_millis(100), self.screen_gate.active_layout())
            .map_err(|e| {
                if e.to_string() == "capture-bitmap" {
                    "capture-bitmap"
                } else {
                    "capture-frame"
                }
            })? {
            FrameStatus::Ready => {
                let atlas = capture.titles().map_err(|_| "capture-atlas")?;
                if diagnostic_due && self.diagnostics.visible(atlas.layout) {
                    diagnostic_sample = Some(crate::recognition_log::Sample::frame(
                        &*capture,
                        self.diagnostic_metadata("frame-ready", &*capture),
                    ));
                }
                self.last_capture = Some(Instant::now());
                ready_at = Some(self.now());
                self.capture_state = "receiving";
                self.busy_streak = 0;
                let key = FrameKey {
                    epoch: capture.key().0,
                    sequence: capture.key().1,
                };
                let evidence = capture.selection();
                if evidence == Some(fuze_contract::selection_pixels::Evidence::Absent) {
                    self.diagnostics.control.reset_pending();
                }
                let black_absence = evidence
                    == Some(fuze_contract::selection_pixels::Evidence::Absent)
                    && !atlas.has_lit_pixel();
                let pick_pixels = capture.pick_pixels();
                // An immediate next offer, including a different layout or a
                // champion skill choice, can share the frame that shows the new icon.
                let picked_now = self.picks.frame(
                    if black_absence { None } else { evidence },
                    pick_pixels,
                    captured,
                );
                if self.screen_gate.set_layout(atlas.layout) {
                    self.picks.clear_offer();
                    self.clear_selection()?;
                }
                // A black readback is also insufficient to end the level's selection window.
                let evidence = if black_absence {
                    Some(fuze_contract::selection_pixels::Evidence::Uncertain)
                } else {
                    evidence
                };
                let now = self.now();
                if picked_now {
                    match evidence {
                        Some(
                            fuze_contract::selection_pixels::Evidence::Visible
                            | fuze_contract::selection_pixels::Evidence::TitlesOnly,
                        ) => {
                            // A chained next offer is already visible on the same frame:
                            // advance selection_cycle (unlocking any prior manual dismissal)
                            // and discard any older round's in-flight OCR without closing the new screen.
                            self.discard_in_flight();
                            self.reset_retention();
                            self.frames.clear();
                            self.frames.advance_cycle();
                            self.overlay.visible(false)?;
                        }
                        Some(fuze_contract::selection_pixels::Evidence::Partial) => {
                            // Clear the finished round's cards immediately while keeping fast
                            // Selection cadence in case a chained offer is animating in.
                            self.clear_selection()?;
                        }
                        _ => {
                            self.screen_gate.close_now();
                            self.clear_selection()?;
                            self.session.screen_probe(false, true, now);
                            self.capture_state = "waiting-selection";
                            return Ok(None);
                        }
                    }
                }
                let screen = evidence.map(|e| (e, self.screen_gate.observe(e, now)));
                let screen_closed = screen.as_ref().is_some_and(|(_, decision)| decision.closed);
                if screen_closed {
                    // Only retire the display. The HUD may update on a later frame.
                    self.clear_selection()?;
                }
                if !recognition_due {
                    // HUD confirmation or fast pixel dismissal while OCR is in flight:
                    // never start an overlapping OCR job.
                    if screen_closed {
                        self.session.screen_probe(false, true, now);
                    }
                    if self.in_flight.is_none() {
                        self.capture_state = "waiting-selection";
                    }
                    return Ok(None);
                }
                if let Some((evidence, decision)) = screen {
                    if !decision.recognize {
                        if let Some(sample) = &mut diagnostic_sample {
                            sample.metadata["stage"] = serde_json::json!("pixel-gate");
                        }
                        self.session.screen_probe(
                            evidence == fuze_contract::selection_pixels::Evidence::Visible,
                            decision.closed,
                            now,
                        );
                        self.capture_state = "waiting-selection";
                        return Ok(None);
                    }
                }
                if let Some(sample) = &mut diagnostic_sample {
                    sample.metadata["stage"] = serde_json::json!("ocr");
                }
                let visible = evidence == Some(fuze_contract::selection_pixels::Evidence::Visible);
                let icons = (visible
                    && std::env::var("FUZE_ENABLE_ICON_FASTPATH").as_deref() == Ok("1"))
                .then(|| pick_pixels.and_then(|p| p.card_icons_rgb64(atlas.layout)))
                .flatten();
                let pick_visual = if visible {
                    let screen_size = pick_pixels
                        .map(|p| p.screen)
                        .or_else(|| capture.diagnostic_pixels().map(|p| p.screen));
                    screen_size.and_then(|screen| {
                        self.picks
                            .snapshot_visual(atlas.layout, screen, pick_pixels)
                    })
                } else {
                    None
                };
                // Later pixel probes can advance the feed while this OCR request is in flight.
                self.ocr_frame = DiagnosticFrame {
                    evidence,
                    ..DiagnosticFrame::from_feed(&*capture)
                };
                if diagnostic_due {
                    let delivery =
                        self.recognize_with_icons(key, &atlas, icons, evidence, captured)?;
                    if visible {
                        if let Some(d) = &delivery {
                            // The raw snapshot identifies only freshly read slots. Never
                            // pass the display retainer's substituted cards to the picker.
                            self.picks.offer_visual(
                                &d.snapshot.slots,
                                d.title_kind,
                                captured,
                                pick_visual,
                            );
                        } else {
                            self.picks.clear_offer();
                        }
                    }
                    if matches!(
                        evidence,
                        Some(
                            fuze_contract::selection_pixels::Evidence::Visible
                                | fuze_contract::selection_pixels::Evidence::Partial
                        )
                    ) || delivery
                        .as_ref()
                        .is_some_and(|d| d.title_kind == TitleKind::SkillChoice)
                    {
                        self.session.screen_visible(self.now());
                    }
                    Ok(delivery)
                } else {
                    self.begin_async_recognize(
                        key,
                        &atlas,
                        icons,
                        captured,
                        evidence,
                        pick_visual,
                    )?;
                    self.poll_in_flight()
                }
            }
            FrameStatus::Resized => {
                self.picks.cancel();
                self.discard_in_flight();
                self.capture_state = "resizing";
                self.reset_retention();
                self.screen_gate = Default::default();
                self.frames.clear();
                let cleanup = self.session.capture_replaced()?;
                if !self
                    .overlay
                    .reset(cleanup.generation, self.dataset.clone())?
                {
                    return Err("overlay-reset");
                }
                Ok(None)
            }
            FrameStatus::Busy => {
                self.capture_state = "gpu-busy";
                self.busy_frames = self.busy_frames.saturating_add(1);
                self.busy_streak = self.busy_streak.saturating_add(1);
                self.next_capture_at = self.now().saturating_add(100);
                if self.busy_streak >= 5 {
                    self.busy_streak = 0;
                    return Err("capture-frame");
                }
                Ok(None)
            }
            FrameStatus::Suspended => {
                self.picks.cancel();
                self.discard_in_flight();
                self.capture_state = "suspended";
                self.reset_retention();
                self.screen_gate = Default::default();
                self.frames.clear();
                self.overlay.visible(false)?;
                self.next_capture_at = self.now().saturating_add(500);
                Ok(None)
            }
            FrameStatus::Timeout | FrameStatus::Duplicate => {
                self.capture_state = "waiting-frame";
                let (mode, interval, _) = self.scheduling();
                let delay =
                    capture_delay(capture.source(), fast_active, mode, interval).unwrap_or(500);
                self.next_capture_at = self.now().saturating_add(self.picks.capture_delay(delay));
                Ok(None)
            }
        })();
        if result.is_err() || capture.fallback() == Some("screen-black-frame") {
            self.check_failure(
                result.as_ref().err().copied(),
                DiagnosticFrame::from_feed(&*capture),
            );
        }
        if let Some(at) = ready_at {
            // The first visible frame can move the gate into Selection while being processed.
            let (mode, interval, _) = self.scheduling();
            if let Some(delay) = capture_delay(capture.source(), fast_active, mode, interval) {
                self.next_capture_at = at.saturating_add(self.picks.capture_delay(delay));
            }
        }
        if diagnostic_due
            && self
                .diagnostics
                .visible(capture.titles().map_or(Default::default(), |a| a.layout))
        {
            let mut sample = diagnostic_sample.unwrap_or_else(|| {
                crate::recognition_log::Sample::without_image(
                    self.diagnostic_metadata("capture-no-frame", &*capture),
                )
            });
            sample.metadata["ocr"] = serde_json::json!(self.diagnostic_ocr.take());
            sample.metadata["error"] = serde_json::json!(result.as_ref().err());
            if let Ok(Some(delivery)) = &result {
                sample.metadata["displayVisible"] = serde_json::json!(delivery.display_visible);
                sample.metadata["retained"] = serde_json::json!(delivery.retained);
                sample.metadata["totalMs"] = serde_json::json!(delivery.total_ms);
            }
            self.diagnostics.control.record(sample);
        }
        self.diagnostic_active = false;
        if result.is_err() {
            self.picks.cancel();
        }
        // Returned inference failures retain the capture stream; a capture failure stops it.
        if self.closed {
            return result;
        }
        let discard = matches!(result, Err("capture-frame" | "capture-atlas"));
        if discard || matches!(result, Err("capture-bitmap")) {
            self.capture_state = "recovering";
            self.reset_retention();
            self.screen_gate = Default::default();
            self.frames.clear();
            let cleanup = self.session.capture_replaced()?;
            self.overlay
                .reset(cleanup.generation, self.dataset.clone())?;
        }
        if !discard {
            self.capture = Some(capture);
        }
        // Let a fresh frame replace the previous display before expiring stale retention.
        // A timeout still expires normally, without waiting for another captured frame.
        self.expire_retained()?;
        result
    }
    fn clear_selection(&mut self) -> Result<()> {
        self.discard_in_flight();
        self.reset_retention();
        self.frames.end_selection();
        self.overlay.visible(false).map(|_| ())
    }
    fn expire_retained(&mut self) -> Result<()> {
        if self.retention.expire(self.now()) {
            self.offer_confirmed_at = 0;
            self.frames.clear();
            self.overlay.visible(false)?;
            self.capture_state = "waiting-frame";
        }
        Ok(())
    }
    fn check_failure(&self, error: Option<&'static str>, frame: DiagnosticFrame) {
        if let Some(reason) = self
            .diagnostics
            .control
            .detect(|d| d.failure(error, frame.fallback, Instant::now()))
        {
            self.diagnostics
                .anomaly(reason, self.fullscreen_metadata(frame, error));
        }
    }
    fn fullscreen_metadata(
        &self,
        frame: DiagnosticFrame,
        error: Option<&str>,
    ) -> serde_json::Value {
        let overlay = self.frames.current();
        serde_json::json!({
            "stage": "pipeline", "frame": frame.key, "level": self.diagnostic_level,
            "champion": self.champion, "phase": format!("{:?}", self.phase),
            "dataset": self.dataset, "schedule": format!("{:?}", self.scheduling().0),
            "capture": self.capture_state, "source": frame.source, "fallback": frame.fallback,
            "evidence": frame.evidence.map(|e| format!("{e:?}")),
            "titleKind": null, "titleReads": null, "slots": null,
            "displayVisible": overlay.is_some(), "retained": overlay.is_some_and(|f| f.retained),
            "error": error, "workerCause": self.worker.last_failure(), "backend": self.worker.backend(),
            "pickedAugments": self.picks.owned().as_ref(), "pickTrackingError": self.picks.error,
        })
    }
    fn diagnostic_metadata(&self, stage: &str, capture: &dyn CaptureFeed) -> serde_json::Value {
        serde_json::json!({
            "stage": stage, "frame": [capture.key().0, capture.key().1],
            "source": capture.source(), "fallback": capture.fallback(),
            "fallbackDetails": capture.fallback_details(),
            "dataset": self.dataset, "level": self.diagnostic_level,
            "schedule": format!("{:?}", self.scheduling().0), "nextLevel": self.scheduling().2,
            "evidence": capture.selection().map(|e| format!("{e:?}")),
            "pickedAugments": self.picks.owned().as_ref(), "pickTrackingError": self.picks.error,
        })
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.diagnostics.control.reset_pending();
        self.capture.take();
        let _ = self.worker.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_screen_sources_preserve_the_level_gate_burst_cadence() {
        for source in ["screen-stream", "screen-bitmap"] {
            let mut session = Session::new("zh-CN@fixture".into()).unwrap();
            session.update_phase(Phase::InProgress).unwrap();

            let (fallback, _) = session.level_schedule(0);
            assert_eq!(fallback.mode, Mode::Fallback);
            assert_eq!(
                capture_delay(source, true, fallback.mode, fallback.interval_ms),
                Some(500)
            );

            session.update_level(3, 0);
            for (at, mode) in [(0, Mode::Pending), (250, Mode::Selection)] {
                session.screen_probe(mode == Mode::Selection, false, at);
                let (decision, _) = session.level_schedule(at);
                assert_eq!(decision.mode, mode);
                let next = at + capture_delay(source, true, mode, decision.interval_ms).unwrap();
                let expected_step = if mode == Mode::Selection { 120 } else { 250 };
                assert_eq!(next.max(session.wake_at(at).unwrap()), at + expected_step);
                assert_eq!(
                    capture_delay(source, false, mode, decision.interval_ms),
                    Some(500)
                );
            }
        }
        assert_eq!(
            capture_delay("window-stream", true, Mode::Fallback, 1500),
            None
        );
    }

    #[test]
    fn expired_completed_jobs_report_exhaustion_instead_of_silently_stopping() {
        let mut session = Session::new("zh-CN@fixture".into()).unwrap();
        session.update_phase(Phase::InProgress).unwrap();
        for i in 0..3 {
            let at = i * 10_000;
            let ticket = session
                .begin(
                    FrameKey {
                        epoch: 1,
                        sequence: i + 1,
                    },
                    at,
                )
                .unwrap();
            let result = finish_session(
                &mut session,
                ticket,
                Default::default(),
                Selection::Unknown,
                at + 3000,
            );
            if i < 2 {
                assert!(result.unwrap().is_none());
            } else {
                assert_eq!(result.unwrap_err(), "worker-result-expired");
            }
        }
        assert!(session.faulted());
        assert!(session.wake_at(100_000).is_none());
    }

    #[test]
    fn occlusion_policy_holds_unclicked_hover_and_returns_to_strict_after_click() {
        use crate::retention::OcclusionPolicy;
        use fuze_contract::selection_pixels::Evidence;
        assert_eq!(
            select_occlusion_policy(None, true, 1000, 0),
            OcclusionPolicy::Strict
        );
        assert_eq!(
            select_occlusion_policy(Some(Evidence::Absent), true, 1000, 0),
            OcclusionPolicy::Strict
        );
        assert_eq!(
            select_occlusion_policy(Some(Evidence::Uncertain), true, 1000, 0),
            OcclusionPolicy::Strict
        );
        // Hovering card 3 without clicking keeps the full confirmed offer locked.
        assert_eq!(
            select_occlusion_policy(Some(Evidence::Visible), true, 1000, 950),
            OcclusionPolicy::UnclickedOpenScreen
        );
        assert_eq!(
            select_occlusion_policy(Some(Evidence::Partial), true, 1000, 1000),
            OcclusionPolicy::UnclickedOpenScreen
        );
        // Clicking reroll or pick advances invalidated_at past offer_confirmed_at -> Strict.
        assert_eq!(
            select_occlusion_policy(Some(Evidence::Visible), true, 1000, 1001),
            OcclusionPolicy::Strict
        );
        // Without a click observer on an open screen, fall back to bounded ScreenOpen grace.
        assert_eq!(
            select_occlusion_policy(Some(Evidence::Partial), false, 1000, 0),
            OcclusionPolicy::ScreenOpen
        );
    }

    #[test]
    fn non_catalog_stat_anvil_screen_clears_stale_augment_overlay_even_when_unclicked() {
        use crate::retention::{OcclusionPolicy, Retention};
        use fuze_contract::{wire::TitleRead, CardSlots, Slot};

        let known_offer = CardSlots::Three([
            Slot::Known {
                id: 2132,
                name: "术士果汁盒".into(),
                confidence: 0.99,
            },
            Slot::Known {
                id: 3085,
                name: "单曲红人".into(),
                confidence: 0.99,
            },
            Slot::Known {
                id: 2100,
                name: "急速之追求".into(),
                confidence: 0.99,
            },
        ]);
        let unreadable = CardSlots::Three([Slot::Unreadable, Slot::Unreadable, Slot::Unreadable]);

        // 1. All 3 slots read clean non-catalog titles (e.g. an unrecognized future Stat Anvil):
        //    must immediately clear the stale previous augment offer instead of holding forever.
        let mut r = Retention::default();
        let open = r.apply_with_policy(
            &known_offer,
            TitleKind::Candidate,
            1000,
            OcclusionPolicy::UnclickedOpenScreen,
        );
        assert!(open.visible && !open.retained);
        let all_non_catalog = CardSlots::Three([
            TitleRead::NoCatalog,
            TitleRead::NoCatalog,
            TitleRead::NoCatalog,
        ]);
        let (kind, pol) = effective_retention_inputs(
            &unreadable,
            TitleKind::Unknown,
            &all_non_catalog,
            OcclusionPolicy::UnclickedOpenScreen,
        );
        let cleared = r.apply_with_policy(&unreadable, kind, 1200, pol);
        assert!(!cleared.visible && !cleared.retained);

        // 2. Two non-catalog titles + one empty (0 known slots) downgrades UnclickedOpenScreen
        //    to Strict so stale overlays expire after short empty grace instead of hanging.
        let mut r2 = Retention::default();
        r2.apply_with_policy(
            &known_offer,
            TitleKind::Candidate,
            1000,
            OcclusionPolicy::UnclickedOpenScreen,
        );
        let two_non_catalog =
            CardSlots::Three([TitleRead::NoCatalog, TitleRead::NoCatalog, TitleRead::Empty]);
        let (kind2, pol2) = effective_retention_inputs(
            &unreadable,
            TitleKind::Unknown,
            &two_non_catalog,
            OcclusionPolicy::UnclickedOpenScreen,
        );
        assert_eq!(pol2, OcclusionPolicy::Strict);
        let grace = r2.apply_with_policy(&unreadable, kind2, 1200, pol2);
        assert!(grace.visible && grace.retained);
        let expired = r2.apply_with_policy(&unreadable, kind2, 1700, pol2);
        assert!(!expired.visible);

        // 3. Real hover-tooltip occlusion (all Empty/LowConfidence OR 1+ Known slot still read)
        //    keeps UnclickedOpenScreen protection intact.
        let hover_empty =
            CardSlots::Three([TitleRead::Empty, TitleRead::LowConfidence, TitleRead::Empty]);
        let (kind3, pol3) = effective_retention_inputs(
            &unreadable,
            TitleKind::Unknown,
            &hover_empty,
            OcclusionPolicy::UnclickedOpenScreen,
        );
        assert_eq!(
            (kind3, pol3),
            (TitleKind::Unknown, OcclusionPolicy::UnclickedOpenScreen)
        );
        let partial_known = CardSlots::Three([
            Slot::Known {
                id: 2132,
                name: "术士果汁盒".into(),
                confidence: 0.99,
            },
            Slot::Unreadable,
            Slot::Unreadable,
        ]);
        let (kind4, pol4) = effective_retention_inputs(
            &partial_known,
            TitleKind::Candidate,
            &CardSlots::Three([TitleRead::Exact, TitleRead::NoCatalog, TitleRead::NoCatalog]),
            OcclusionPolicy::UnclickedOpenScreen,
        );
        assert_eq!(
            (kind4, pol4),
            (TitleKind::Candidate, OcclusionPolicy::UnclickedOpenScreen)
        );
    }
}
