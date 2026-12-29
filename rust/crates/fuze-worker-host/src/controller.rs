//! Opt-in host controller. LCU IO is isolated from capture/OCR and the window thread.
use crate::{pipeline::Pipeline, recovery::Supervisor, Result};
use fuze_lcu::{context::Context, discovery::AutoClient};
use fuze_runtime::session::Phase;
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

fn loading_handoff(old: Context, new: Context) -> bool {
    old.phase == Phase::Loading
        && new.phase == Phase::InProgress
        && old.supported
        && new.supported
        && old.champion == new.champion
        && old.finishes_loading(&new)
}

fn pending_game_window(error: &str) -> bool {
    matches!(error, "game-window-waiting" | "game-window-filtered")
}

fn keep_capture_worker(error: &str) -> bool {
    error.starts_with("game-window-")
        || matches!(
            error,
            "capture-frame"
                | "capture-atlas"
                | "capture-start"
                | "capture-bitmap"
                | "worker-recovered-use-next-frame"
        )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum GrabOutcome {
    Running,
    Requested,
    Unavailable,
    Stopped = 4,
    Acquired = 5,
}
const BENCH_GRAB_DEADLINE: Duration = Duration::from_secs(15);
const BENCH_CONFIRM_POLLS: u8 = 4;

/// One lobby request: cancellation, bounded deadline, error backoff, and read-only
/// post-acceptance confirmation stay self-contained without spamming LCU.
pub struct BenchGrab {
    active: AtomicBool,
    outcome: AtomicU8,
    started: Instant,
    error_streak: AtomicU8,
    confirm_remaining: AtomicU8,
}
impl BenchGrab {
    fn new() -> Self {
        Self {
            active: AtomicBool::new(true),
            outcome: AtomicU8::new(0),
            started: Instant::now(),
            error_streak: AtomicU8::new(0),
            confirm_remaining: AtomicU8::new(0),
        }
    }
    pub fn outcome(&self) -> GrabOutcome {
        match self.outcome.load(Ordering::Acquire) {
            0 => GrabOutcome::Running,
            1 => GrabOutcome::Requested,
            2 => GrabOutcome::Unavailable,
            5 => GrabOutcome::Acquired,
            _ => GrabOutcome::Stopped,
        }
    }
    fn read_only_confirm(&self) -> bool {
        self.confirm_remaining
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
            .is_ok()
    }
    fn expired(&self) -> bool {
        self.started.elapsed() >= BENCH_GRAB_DEADLINE
    }
    /// A retry always re-enters grab_bench (or read-only confirmation right after Accepted).
    fn apply_result(&self, result: fuze_lcu::Result<fuze_lcu::bench::Attempt>) -> Option<Duration> {
        if !self.active.load(Ordering::Acquire) {
            return None;
        }
        use fuze_lcu::bench::Attempt;
        match result {
            Ok(Attempt::Acquired) => {
                self.finish(GrabOutcome::Acquired);
                return None;
            }
            Ok(Attempt::Stop) => {
                self.finish(GrabOutcome::Unavailable);
                return None;
            }
            _ if self.expired() => {
                self.finish(GrabOutcome::Unavailable);
                return None;
            }
            Ok(Attempt::Accepted) => {
                // Acceptance is not ownership. Switch to read-only polling first so we do not
                // spam duplicate swap POSTs while LCU commits the champion change.
                self.error_streak.store(0, Ordering::Release);
                self.confirm_remaining
                    .store(BENCH_CONFIRM_POLLS, Ordering::Release);
                let _ = self
                    .outcome
                    .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire);
                return Some(Duration::from_millis(150));
            }
            Ok(Attempt::Retry) => {
                self.error_streak.store(0, Ordering::Release);
                return Some(Duration::from_millis(125));
            }
            Err(_) => {
                // Exponential backoff on transport / rate-limit errors (125 -> 250 -> 500 -> 1000 ms).
                let streak = self.error_streak.fetch_add(1, Ordering::AcqRel).min(3);
                let ms = 125u64 << streak;
                return Some(Duration::from_millis(ms));
            }
        }
    }
    fn finish(&self, outcome: GrabOutcome) {
        let _ = self
            .outcome
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |old| {
                matches!(old, 0 | 1).then_some(outcome as u8)
            });
        self.active.store(false, Ordering::Release);
    }
    pub fn cancel(&self) {
        self.finish(GrabOutcome::Stopped);
    }
}

#[derive(Clone)]
struct Grab {
    game: u64,
    hero: u32,
    task: Arc<BenchGrab>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BenchDisplay {
    Hidden,
    Waiting,
    Ready(fuze_lcu::bench::Lobby),
}

struct Observation {
    grab: Option<Grab>,
    journal: Option<crate::local_records::Binding>,
    locale: Option<fuze_lcu::locale::Locale>,
    state: fuze_lcu::reconnect::State,
    context: Option<Context>,
    root: Option<PathBuf>,
    revision: u64,
    updated: Instant,
    cancellation: Option<fuze_native_overlay::native::Cancellation>,
}
impl Observation {
    fn bench_display(&self) -> BenchDisplay {
        use fuze_lcu::reconnect::State;
        match self.state {
            State::Connected(Phase::ChampSelect)
                if self.updated.elapsed() < Duration::from_secs(8) =>
            {
                self.context
                    .and_then(|c| c.bench_lobby)
                    .filter(|l| l.ux_pid != 0)
                    .map_or(BenchDisplay::Waiting, BenchDisplay::Ready)
            }
            State::Paused
            | State::Connected(
                Phase::ClientReady | Phase::Loading | Phase::InProgress | Phase::PostGame,
            ) => BenchDisplay::Hidden,
            _ => BenchDisplay::Waiting,
        }
    }

    fn set_locale(&mut self, locale: Option<fuze_lcu::locale::Locale>) {
        if self.locale != locale {
            self.locale = locale;
            if let Some(c) = self.cancellation.take() {
                c.cancel();
            }
            self.revision = self.revision.saturating_add(1);
        }
    }
    fn publish(&mut self, context: Option<Context>, root: Option<PathBuf>) {
        if let Some(g) = self.grab.as_ref() {
            let result = context.and_then(|c| {
                if !matches!(c.phase, Phase::ChampSelect | Phase::Disconnected) {
                    Some(GrabOutcome::Unavailable)
                } else {
                    c.bench_lobby.and_then(|l| {
                        if l.game != g.game {
                            Some(GrabOutcome::Unavailable)
                        } else if c.champion == Some(g.hero) {
                            Some(GrabOutcome::Acquired)
                        } else if !l.offers(g.game, g.hero) {
                            Some(GrabOutcome::Unavailable)
                        } else {
                            None
                        }
                    })
                }
            });
            if let Some(result) = result {
                g.task.finish(result);
                self.grab = None;
            }
        }
        if self.context != context || self.root != root {
            // Only the forward loading -> playing handoff may retain the warmed worker.
            let handoff = self.root == root
                && self
                    .context
                    .zip(context)
                    .is_some_and(|(old, new)| loading_handoff(old, new));
            if !handoff {
                if let Some(c) = self.cancellation.take() {
                    c.cancel();
                }
                self.revision = self.revision.saturating_add(1);
            }
            self.context = context;
            self.root = root;
        }
        self.updated = Instant::now();
    }
}
/// No live discovery happens until start is explicitly called by a host entry point.
#[derive(Clone)]
pub struct MonitorControl {
    wake: Option<thread::Thread>,
    enabled: Arc<AtomicBool>,
    latest: Arc<Mutex<Observation>>,
}
impl MonitorControl {
    fn update_observation(
        &self,
        notify: Option<&(dyn Fn() + Send + Sync)>,
        update: impl FnOnce(&mut Observation),
    ) {
        let Ok(mut latest) = self.latest.lock() else {
            return;
        };
        if !self.enabled.load(Ordering::Acquire) {
            return;
        }
        let before = latest.bench_display();
        update(&mut latest);
        if before != latest.bench_display() {
            // The UI reads the latest observation when it handles the notification.
            drop(latest);
            if let Some(notify) = notify {
                notify();
            }
        }
    }

    pub(crate) fn bench_display(&self) -> BenchDisplay {
        self.latest
            .lock()
            .map(|s| s.bench_display())
            .unwrap_or(BenchDisplay::Waiting)
    }

    pub(crate) fn capture_root(&self) -> Option<PathBuf> {
        let latest = self.latest.lock().ok()?;
        if !self.enabled.load(Ordering::Acquire)
            || latest.updated.elapsed() >= Duration::from_secs(8)
            || !matches!(latest.state, fuze_lcu::reconnect::State::Connected(phase) if phase != Phase::Disconnected)
        {
            return None;
        }
        latest.root.clone()
    }

    pub(crate) fn diagnostic_context(&self) -> (u64, bool) {
        self.latest
            .lock()
            .map(|s| {
                (
                    s.revision,
                    s.updated.elapsed() < Duration::from_secs(8)
                        && s.context
                            .is_some_and(|c| c.supported && c.phase == Phase::InProgress),
                )
            })
            .unwrap_or((0, false))
    }

    pub(crate) fn grab(&self, game: u64, hero: u32) -> Option<Arc<BenchGrab>> {
        let mut s = self.latest.lock().ok()?;
        if !self.enabled.load(Ordering::Acquire) || !s.context?.bench_lobby?.offers(game, hero) {
            return None;
        }
        if let Some(previous) = s.grab.take() {
            previous.task.cancel();
        }
        let task = Arc::new(BenchGrab::new());
        s.grab = Some(Grab {
            game,
            hero,
            task: task.clone(),
        });
        if let Some(worker) = &self.wake {
            worker.unpark();
        }
        Some(task)
    }
    pub fn enable(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
        if let Some(wake) = self.wake.as_ref() {
            wake.unpark();
        }
        if !enabled {
            if let Ok(mut latest) = self.latest.lock() {
                if let Some(c) = latest.cancellation.take() {
                    c.cancel();
                }
                if let Some(g) = latest.grab.take() {
                    g.task.cancel();
                }
                latest.journal = None;
                latest.publish(None, None);
                latest.state = fuze_lcu::reconnect::State::Paused;
            }
        }
    }
}
pub struct Monitor {
    control: MonitorControl,
    latest: Arc<Mutex<Observation>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}
impl Monitor {
    /// Isolated replay only: no auth discovery, network thread, or player records.
    pub(crate) fn review() -> Self {
        let latest = Arc::new(Mutex::new(Observation {
            grab: None,
            journal: None,
            locale: Some(fuze_lcu::locale::Locale::ZhCn),
            state: fuze_lcu::reconnect::State::Waiting,
            context: None,
            root: None,
            revision: 0,
            updated: Instant::now(),
            cancellation: None,
        }));
        Self {
            control: MonitorControl {
                wake: None,
                enabled: Arc::new(AtomicBool::new(true)),
                latest: latest.clone(),
            },
            latest,
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
        }
    }
    pub(crate) fn review_publish(&self, context: Context) {
        assert!(self.thread.is_none());
        let mut s = self.latest.lock().unwrap();
        s.state = fuze_lcu::reconnect::State::Connected(context.phase);
        s.publish(Some(context), Some(PathBuf::from("isolated-review-root")));
    }
    pub fn playing_champion(&self) -> Option<u32> {
        let latest = self.latest.lock().ok()?;
        if latest.updated.elapsed() >= Duration::from_secs(8)
            || !matches!(
                latest.state,
                fuze_lcu::reconnect::State::Connected(Phase::Loading | Phase::InProgress)
            )
        {
            return None;
        }
        let context = latest.context?;
        context.supported.then_some(context.champion).flatten()
    }
    pub fn data_locale(&self) -> Option<fuze_data::Locale> {
        let latest = self.latest.lock().ok()?;
        if latest.updated.elapsed() >= Duration::from_secs(8)
            || !matches!(latest.state, fuze_lcu::reconnect::State::Connected(_))
        {
            return None;
        }
        Some(match latest.locale? {
            fuze_lcu::locale::Locale::ZhCn => fuze_data::Locale::ZhCn,
            fuze_lcu::locale::Locale::ZhTw => fuze_data::Locale::ZhTw,
            fuze_lcu::locale::Locale::EnUs => fuze_data::Locale::EnUs,
        })
    }
    pub fn selection(&self) -> Option<fuze_lcu::context::Selection> {
        let latest = self.latest.lock().ok()?;
        if latest.updated.elapsed() >= Duration::from_secs(8)
            || !matches!(
                latest.state,
                fuze_lcu::reconnect::State::Connected(Phase::ChampSelect)
            )
        {
            return None;
        }
        latest.context?.selection
    }
    pub fn control(&self) -> MonitorControl {
        self.control.clone()
    }
    pub fn verified_age(&self) -> Option<u64> {
        let s = self.latest.lock().ok()?;
        matches!(s.state, fuze_lcu::reconnect::State::Connected(_))
            .then(|| s.updated.elapsed().as_secs())
    }
    pub fn state(&self) -> Option<fuze_lcu::reconnect::State> {
        self.latest.lock().ok().map(|s| {
            if matches!(s.state, fuze_lcu::reconnect::State::Connected(_))
                && s.updated.elapsed() >= Duration::from_secs(8)
            {
                fuze_lcu::reconnect::State::Retry(fuze_lcu::Error::Transport)
            } else {
                s.state
            }
        })
    }
    pub fn start() -> Result<Self> {
        Self::start_enabled(true)
    }
    pub fn start_enabled(initial: bool) -> Result<Self> {
        Self::start_with_fallback(initial, None)
    }
    pub fn start_with_fallback(initial: bool, manual: Option<PathBuf>) -> Result<Self> {
        Self::start_with_records(initial, manual, false, None)
    }
    pub(crate) fn start_with_records(
        initial: bool,
        manual: Option<PathBuf>,
        records: bool,
        bench_changed: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Self> {
        let latest = Arc::new(Mutex::new(Observation {
            grab: None,
            journal: None,
            locale: None,
            state: fuze_lcu::reconnect::State::Waiting,
            context: None,
            root: None,
            revision: 0,
            updated: Instant::now(),
            cancellation: None,
        }));
        let enabled = Arc::new(AtomicBool::new(initial));
        let mut control = MonitorControl {
            wake: None,
            enabled: enabled.clone(),
            latest: latest.clone(),
        };
        let stop = Arc::new(AtomicBool::new(false));
        let observer = control.clone();
        let stopped = stop.clone();
        let thread = thread::Builder::new()
            .name("fuze-lcu-control".into())
            .spawn(move || {
                let mut client = AutoClient::with_fallback(manual);
                let mut was_enabled = true;
                let mut journal: Option<crate::local_records::Binding> = None;
                let mut journal_retry = Instant::now();
                while !stopped.load(Ordering::Acquire) {
                    if !enabled.load(Ordering::Acquire) {
                        journal = None;
                        if was_enabled {
                            client.pause();
                        }
                        was_enabled = false;
                        thread::park_timeout(Duration::from_secs(1));
                        continue;
                    }
                    if !was_enabled {
                        client.resume();
                        was_enabled = true;
                    }
                    {
                        let state = client.poll();
                        let context = client.context();
                        let root = client.game_root().map(PathBuf::from);
                        let locale = client.locale();
                        let game = context.and_then(|c| c.observed_game_id());
                        if journal.as_ref().map(|j| j.game) != game {
                            journal = None;
                        }
                        if records
                            && game.is_some()
                            && journal.is_none()
                            && Instant::now() >= journal_retry
                        {
                            journal_retry = Instant::now() + Duration::from_secs(30);
                            journal = client.journal_owner().ok().and_then(|(owner, id)| {
                                crate::local_records::Binding::from_owner(&owner, id).ok()
                            });
                        }
                        observer.update_observation(bench_changed.as_deref(), |latest| {
                            latest.journal = journal.clone();
                            latest.set_locale(locale);
                            latest.publish(context, root);
                            if let Some(verified) = client.verified_at() {
                                latest.updated = verified;
                            }
                            latest.state = state;
                        });
                    }
                    let grab = observer.latest.lock().ok().and_then(|mut s| {
                        if s.grab
                            .as_ref()
                            .is_some_and(|g| !g.task.active.load(Ordering::Acquire))
                        {
                            s.grab = None;
                        }
                        s.grab.clone()
                    });
                    if let Some(g) = grab {
                        let attempt = if g.task.read_only_confirm() {
                            client.check_bench_grab(g.game, g.hero)
                        } else {
                            client.grab_bench(g.game, g.hero, &g.task.active)
                        };
                        if let Some(delay) = g.task.apply_result(attempt) {
                            thread::park_timeout(delay);
                            continue;
                        }
                    }
                    let wait = client
                        .wake_at()
                        .unwrap_or(client.now_ms().saturating_add(1000))
                        .saturating_sub(client.now_ms())
                        .clamp(20, 1000);
                    thread::park_timeout(Duration::from_millis(wait));
                }
                client.pause();
            })
            .map_err(|_| "lcu-thread-start")?;
        control.wake = Some(thread.thread().clone());
        Ok(Self {
            control,
            latest,
            stop,
            thread: Some(thread),
        })
    }
}
impl Drop for Monitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(mut latest) = self.latest.lock() {
            if let Some(g) = latest.grab.take() {
                g.task.cancel();
            }
            if let Some(c) = latest.cancellation.take() {
                c.cancel();
            }
        }
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

#[derive(Clone)]
pub struct Config {
    pub icon_downloads: bool,
    pub level_gate: bool,
    pub augment_overlay: bool,
    pub enemy_threat_alerts: bool,
    pub roots: Vec<fuze_data::Root>,
    pub locale: Option<fuze_data::Locale>,
    pub worker: PathBuf,
    pub ort: PathBuf,
    pub model: PathBuf,
    pub dictionary: PathBuf,
    pub backend: String,
}
impl Config {
    /// Packaged-path check only. No discovery, LCU, windows, capture, or user cache reads.
    pub fn check_bundle(&self) -> Result<()> {
        for file in [&self.worker, &self.ort, &self.model, &self.dictionary] {
            let size = std::fs::metadata(file)
                .map_err(|_| "bundle-file-missing")?
                .len();
            if size == 0 || size > 128 * 1024 * 1024 {
                return Err("bundle-file-limit");
            }
        }
        let roots: Vec<_> = self
            .roots
            .iter()
            .filter(|r| r.source == fuze_data::Source::Bundled)
            .map(|r| fuze_data::Root {
                path: r.path.clone(),
                source: r.source,
            })
            .collect();
        // Current packages ship simplified Chinese only; old configured locales remain readable.
        let locale = self.locale.unwrap_or(fuze_data::Locale::ZhCn);
        let data = fuze_data::prepare(&roots, locale, fuze_data::Scope::Full)?;
        let catalog =
            fuze_contract::wire::encode_catalog(data.catalog()).map_err(|_| "catalog-encode")?;
        let args = vec![
            self.ort.to_string_lossy().into(),
            self.model.to_string_lossy().into(),
            self.dictionary.to_string_lossy().into(),
            "-".into(),
            "cpu".into(),
        ];
        let mut worker = Supervisor::start_with_catalog(
            &self.worker,
            &args,
            Duration::from_secs(30),
            Some(Arc::new(catalog)),
        )?;
        worker.stop()?;
        if !worker.reaped() {
            return Err("bundle-worker-not-reaped");
        }
        Ok(())
    }
    pub(crate) fn prepare_data(
        &self,
        champion: u32,
        locale: fuze_data::Locale,
    ) -> Result<fuze_data::Prepared> {
        // Stats enrich recognition; they must never prevent the first card names appearing.
        // Zero means the authenticated context has no champion yet, never a guessed hero.
        let details = (champion != 0)
            .then(|| fuze_data::prepare(&self.roots, locale, fuze_data::Scope::Detail(champion)))
            .and_then(std::result::Result::ok);
        let mut data = match details {
            Some(data) => data,
            None => fuze_data::prepare(&self.roots, locale, fuze_data::Scope::Ocr)?,
        };
        let (supplement, _) = crate::recognition_sources::load(&self.roots)?;
        data.supplement_recognition(&supplement);
        Ok(data)
    }
    pub(crate) fn prepare(&self, champion: u32, locale: fuze_data::Locale) -> Result<Pipeline> {
        let data = self.prepare_data(champion, locale)?;
        let catalog =
            fuze_contract::wire::encode_catalog(data.catalog()).map_err(|_| "catalog-encode")?;
        let args = vec![
            self.ort.to_string_lossy().into(),
            self.model.to_string_lossy().into(),
            self.dictionary.to_string_lossy().into(),
            "-".into(),
            self.backend.clone(),
        ];
        let worker = Supervisor::start_with_catalog(
            &self.worker,
            &args,
            Duration::from_secs(30),
            Some(Arc::new(catalog)),
        )?;
        let mut pipeline = if self.augment_overlay {
            Pipeline::managed(worker, &data, champion)?
        } else {
            Pipeline::windowless(worker, &data, champion)?
        };
        if self.augment_overlay {
            pipeline.art = crate::overlay_art::Art::new(&data, false).ok();
        }
        pipeline.overlay.locale(locale.code())?;
        Ok(pipeline)
    }
}
#[derive(Default)]
struct Retry {
    failures: u8,
    next: u64,
}
impl Retry {
    fn window_wait(&mut self, now: u64) {
        // A verified match may precede its visible game window. This is readiness, not
        // a failed OCR attempt: never turn it into a 30-second blind spot at game start.
        self.failures = 0;
        self.next = now.saturating_add(500);
    }
    fn fail(&mut self, now: u64) {
        self.failures = self.failures.saturating_add(1);
        self.next = now.saturating_add(
            [1000, 2000, 5000, 10000, 30000][usize::from(self.failures - 1).min(4)],
        );
    }
}
#[derive(Clone, Debug, PartialEq, Default)]
pub struct PipelineStatus {
    // Local routing only. Never serialize the handle or match identity.
    pub threat_hwnd: Option<isize>,
    pub threat_game: Option<u64>,
    pub threat_diagnostics: crate::enemy_tab_scanner::Diagnostics,
    pub pick_diagnostics: Option<crate::augment_picks::Diagnostics>,
    pub picked: crate::augment_picks::Owned,
    pub title_reads: fuze_contract::CardSlots<fuze_contract::wire::TitleRead>,
    pub overlay: Option<std::sync::Arc<crate::overlay_frame::Frame>>,
    pub schedule: Option<(fuze_runtime::gate::Mode, u64, Option<u8>)>,
    pub recent_tiers: fuze_contract::CardSlots<Option<u64>>,
    pub recent: Option<std::sync::Arc<fuze_contract::CardSlots<fuze_contract::Slot>>>,
    pub skipped_frames: u64,
    pub analyses: u64,
    pub analysis_ms: Option<f64>,
    pub capture: &'static str,
    pub capture_source: &'static str,
    pub capture_fallback: Option<&'static str>,
    pub backend: Option<fuze_contract::wire::ActiveBackend>,
    pub dataset: Option<String>,
    pub error: Option<&'static str>,
    pub worker_cause: Option<&'static str>,
    pub frame_age: Option<u64>,
    pub level: Option<u8>,
}
pub struct Controller {
    pub enemy_threats: Arc<Vec<fuze_data::enemy_threats::EnemyThreatAlert>>,
    pub local_team: Option<fuze_lcu::transport::Team>,
    tab_scanner: crate::enemy_tab_scanner::Scanner,
    threat_history: crate::enemy_tab_scanner::AlertHistory,
    pick_resume: Option<(Context, crate::augment_picks::Owned)>,
    pub(crate) screenshots: crate::recognition_log::Control,
    gate_context: Option<Context>,
    gate_resume: Option<(Context, fuze_runtime::gate::ClosedWindow)>,
    recent_tiers: fuze_contract::CardSlots<Option<u64>>,
    analyses: u64,
    analysis_ms: Option<f64>,
    recent: Option<std::sync::Arc<fuze_contract::CardSlots<fuze_contract::Slot>>>,
    level_reader: Option<crate::live_level::Reader>,
    enemies: Arc<Vec<String>>,
    records: crate::local_records::Journal,
    last_frame: Option<Instant>,
    last_error: Option<&'static str>,
    last_worker_cause: Option<&'static str>,
    config: Config,
    pipeline: Option<Pipeline>,
    revision: u64,
    retry: Retry,
    epoch: Instant,
}
/// Only explicit offline review entry points supply these; production always uses live inputs.
pub(crate) struct ReviewInputs {
    pub capture: Option<Box<dyn fuze_capture::native::CaptureFeed>>,
    pub level: Option<(u8, Instant)>,
}
impl Controller {
    pub(crate) fn review_pipeline(&self) -> Option<&Pipeline> {
        self.pipeline.as_ref()
    }
    pub(crate) fn usage(&self) -> Option<(u32, u64, u64)> {
        self.pipeline.as_ref().and_then(|p| p.worker.usage())
    }
    pub fn enable_local_records(&mut self) {
        if let Some(root) = std::env::var_os("LOCALAPPDATA") {
            self.records = crate::local_records::Journal::open(
                std::path::PathBuf::from(root)
                    .join("FuzeRustPreview")
                    .join(crate::local_records::FILE_NAME),
            );
        }
    }
    pub fn records(&self) -> (Vec<crate::local_records::Row>, Option<&'static str>) {
        (self.records.recent(), self.records.error)
    }
    pub fn unbound_records(&self) -> crate::local_records::UnboundSnapshot {
        self.records.unbound_recent()
    }
    pub(crate) fn enemies(&self) -> Arc<Vec<String>> {
        self.enemies.clone()
    }
    fn update_enemies(&mut self, enemies: &[String]) {
        // A partial poll cannot shrink the known roster within this match.
        if enemies.len() >= self.enemies.len() && enemies != *self.enemies {
            self.enemies = Arc::new(enemies.to_vec());
        }
    }
    pub fn status(&self) -> PipelineStatus {
        PipelineStatus {
            threat_hwnd: self.tab_scanner.verified_hwnd,
            threat_game: self.gate_context.and_then(|c| c.observed_game_id()),
            threat_diagnostics: self.tab_scanner.diagnostics,
            pick_diagnostics: self.pipeline.as_ref().map(|p| p.picks.diagnostics()),
            picked: self
                .pipeline
                .as_ref()
                .map(|p| p.picks.owned())
                .unwrap_or_default(),
            title_reads: self
                .pipeline
                .as_ref()
                .map_or(Default::default(), |p| p.title_reads),
            overlay: self.pipeline.as_ref().and_then(|p| p.frames.current()),
            skipped_frames: self
                .pipeline
                .as_ref()
                .map(|p| p.skipped_frames)
                .unwrap_or(0),
            schedule: self.pipeline.as_ref().map(|p| p.scheduling()),
            recent_tiers: self.recent_tiers,
            analyses: self.analyses,
            analysis_ms: self.analysis_ms,
            recent: self.recent.clone(),
            capture: self
                .pipeline
                .as_ref()
                .map(|p| p.capture_state)
                .unwrap_or("waiting"),
            backend: self.pipeline.as_ref().and_then(|p| p.worker.backend()),
            capture_source: self
                .pipeline
                .as_ref()
                .map_or("waiting", |p| p.capture_source()),
            capture_fallback: self.pipeline.as_ref().and_then(|p| p.capture_fallback()),
            dataset: self.pipeline.as_ref().map(|p| p.dataset().to_owned()),
            error: self.last_error,
            worker_cause: self.last_worker_cause,
            frame_age: self.last_frame.map(|t| t.elapsed().as_secs()),
            level: if self.config.level_gate {
                self.level_reader
                    .as_ref()
                    .and_then(|r| r.sample())
                    .map(|s| s.0)
            } else {
                None
            },
        }
    }
    fn finish_capture_tick(&mut self, fresh_frame: bool) {
        // A completed capture/gate tick need not produce OCR. Recovery already
        // confirmed the replacement worker is ready; keep real failures latched.
        let capture_recovered = fresh_frame
            && self.last_error.is_some_and(|error| {
                matches!(error, "capture-frame" | "capture-bitmap" | "capture-start")
                    || error.starts_with("game-window-")
            });
        if self.last_error == Some("worker-recovered-use-next-frame") || capture_recovered {
            self.last_error = None;
            self.last_worker_cause = None;
            self.retry = Retry::default();
        }
    }
    pub fn suspend(&mut self) {
        self.clear();
        self.last_error = None;
        self.last_worker_cause = None;
        self.retry = Retry::default();
    }
    pub(crate) fn reconfigure(&mut self, config: Config) {
        self.suspend();
        let resume = self.gate_resume.take();
        let picks = self.pick_resume.take();
        let screenshots = self.screenshots.clone();
        *self = Self::new(config);
        self.screenshots = screenshots;
        self.gate_resume = resume;
        self.pick_resume = picks;
    }
    fn resume_window(&mut self, context: Context) -> Option<fuze_runtime::gate::ClosedWindow> {
        self.gate_resume.take().and_then(|(old, state)| {
            (context.observed_game_id().is_some()
                && old.same_game(&context)
                && old.champion == context.champion)
                .then_some(state)
        })
    }
    fn resume_picks(&mut self, context: Context) -> crate::augment_picks::Owned {
        self.pick_resume
            .take()
            .filter(|(old, _)| {
                context.observed_game_id().is_some()
                    && old.same_game(&context)
                    && old.champion == context.champion
            })
            .map(|(_, owned)| owned)
            .unwrap_or_default()
    }
    pub fn idle_wait(&self) -> Duration {
        if self.tab_scanner.active() {
            return Duration::from_millis(20);
        }
        let max_wait = if self.config.enemy_threat_alerts
            && self
                .gate_context
                .is_some_and(|c| c.phase == Phase::InProgress)
        {
            80
        } else {
            1000
        };
        let now = self.epoch.elapsed().as_millis() as u64;
        if now < self.retry.next {
            Duration::from_millis((self.retry.next - now).clamp(20, max_wait))
        } else if self.pipeline.is_none() {
            Duration::from_millis(max_wait)
        } else {
            // Respect the OCR gate, while checking LCU phase/level/Tab changes promptly.
            let delay = self
                .pipeline
                .as_ref()
                .and_then(|p| p.wake_at().map(|at| at.saturating_sub(p.now())))
                .unwrap_or(max_wait);
            Duration::from_millis(delay.clamp(20, max_wait))
        }
    }
    pub fn new(config: Config) -> Self {
        Self {
            enemy_threats: Arc::default(),
            local_team: None,
            tab_scanner: Default::default(),
            threat_history: Default::default(),
            pick_resume: None,
            screenshots: Default::default(),
            gate_context: None,
            gate_resume: None,
            recent_tiers: Default::default(),
            analyses: 0,
            analysis_ms: None,
            recent: None,
            level_reader: None,
            enemies: Arc::default(),
            records: Default::default(),
            config,
            last_frame: None,
            last_error: None,
            last_worker_cause: None,
            pipeline: None,
            revision: u64::MAX,
            retry: Retry::default(),
            epoch: Instant::now(),
        }
    }
    pub(crate) fn set_enemy_threat_alerts(&mut self, enabled: bool) {
        self.config.enemy_threat_alerts = enabled;
        if !enabled {
            self.clear_threats();
        }
    }
    fn clear_threats(&mut self) {
        // Dropping both endpoints discards any in-flight result without joining the worker.
        self.tab_scanner = Default::default();
        self.threat_history = Default::default();
        if !self.enemy_threats.is_empty() {
            self.enemy_threats = Arc::default();
        }
    }
    fn clear(&mut self) {
        self.clear_threats();
        self.local_team = None;
        if let Some(reader) = &self.level_reader {
            reader.enable(false);
        }
        if !self.enemies.is_empty() {
            self.enemies = Arc::default();
        }
        self.clear_pipeline();
    }
    fn clear_pipeline(&mut self) {
        self.recent_tiers = Default::default();
        self.recent = None;
        self.records.finish();
        self.last_frame = None;
        if let Some(p) = self.pipeline.take() {
            if let Some(context) = self.gate_context.filter(|c| c.observed_game_id().is_some()) {
                self.pick_resume = Some((context, p.picks.owned()));
            }
            if let Some((context, state)) = self.gate_context.zip(p.closed_window()) {
                self.gate_resume = Some((context, state));
            }
            p.cancellation().cancel();
            drop(p);
        }
    }
    /// One bounded unit of work; caller yields between ticks and never runs this on UI.
    pub fn tick(&mut self, monitor: &Monitor) -> Result<()> {
        self.tick_inputs(monitor, None)
    }
    pub(crate) fn tick_inputs(
        &mut self,
        monitor: &Monitor,
        mut review: Option<&mut ReviewInputs>,
    ) -> Result<()> {
        let (context, root, revision, fresh, detected_locale, journal) = {
            let latest = monitor.latest.lock().map_err(|_| "lcu-observation")?;
            (
                latest.context,
                latest.root.clone(),
                latest.revision,
                latest.updated.elapsed() < Duration::from_secs(8),
                latest.locale,
                latest.journal.clone(),
            )
        };
        if revision != self.revision {
            if fresh && context.is_some_and(|c| c.phase == Phase::PostGame) {
                self.records.verified_end();
            }
            self.clear();
            self.revision = revision;
            self.last_error = None;
            self.last_worker_cause = None;
            self.retry = Retry::default();
        }
        if fresh && context.is_some_and(|c| c.phase != Phase::InProgress || !c.supported) {
            self.clear_threats();
            self.gate_resume = None;
            self.pick_resume = None;
        }
        self.records.bind(if fresh { journal } else { None });
        let active = context.filter(|c| {
            fresh && matches!(c.phase, Phase::Loading | Phase::InProgress) && c.supported
        });
        let (Some(context), Some(root)) = (active, root) else {
            self.suspend();
            return Ok(());
        };
        self.gate_context = Some(context);
        let live = if review.is_none() && context.phase == Phase::InProgress {
            if self.level_reader.is_none() {
                self.level_reader = crate::live_level::Reader::start().ok();
            }
            self.level_reader.as_ref().and_then(|reader| {
                reader.enable(true);
                reader.snapshot()
            })
        } else {
            None
        };
        let now = self.epoch.elapsed().as_millis() as u64;
        let locale = self.config.locale.or_else(|| {
            detected_locale.map(|l| match l {
                fuze_lcu::locale::Locale::ZhCn => fuze_data::Locale::ZhCn,
                fuze_lcu::locale::Locale::ZhTw => fuze_data::Locale::ZhTw,
                fuze_lcu::locale::Locale::EnUs => fuze_data::Locale::EnUs,
            })
        });
        if review.is_none() && context.phase == Phase::InProgress && self.config.enemy_threat_alerts
        {
            let alerts = self.tab_scanner.tick(
                &self.config,
                monitor,
                revision,
                locale,
                live.as_ref().map(|(state, _)| state.as_ref()),
            );
            self.threat_history.publish(
                context.observed_game_id(),
                alerts,
                &mut self.enemy_threats,
            );
        }
        let (level, dead) = if let Some((state, at)) = live {
            self.local_team = state.local_team;
            self.update_enemies(&state.enemies);
            (Some((state.level, at)), state.dead)
        } else {
            (None, None)
        };
        if now < self.retry.next {
            return Ok(());
        }
        let result: Result<()> = (|| {
            if self.pipeline.is_none() {
                let mut pipeline = self.config.prepare(
                    context.champion.unwrap_or(0),
                    locale.ok_or("locale-unavailable")?,
                )?;
                if review.is_none() {
                    pipeline.picks.configure(root.clone());
                    pipeline.tencent = crate::tencent_data::Pending::start(
                        self.config.roots.clone(),
                        context.champion.unwrap_or(0),
                        pipeline.dataset().into(),
                    );
                    pipeline
                        .diagnostics
                        .configure(self.screenshots.clone(), root.clone());
                }
                let mut latest = monitor.latest.lock().map_err(|_| "lcu-observation")?;
                // Loading model/data may overlap a phase or hero change; never attach that stale host.
                if latest.revision != revision || latest.updated.elapsed() >= Duration::from_secs(8)
                {
                    pipeline.cancellation().cancel();
                    return Ok(());
                }
                latest.cancellation = Some(pipeline.cancellation());
                pipeline.picks.restore(self.resume_picks(context));
                self.pipeline = Some(pipeline);
            }
            // Re-read after model warm-up: the phase may have advanced without replacing the worker.
            let phase = {
                let latest = monitor.latest.lock().map_err(|_| "lcu-observation")?;
                if latest.revision != revision || latest.updated.elapsed() >= Duration::from_secs(8)
                {
                    self.clear();
                    return Ok(());
                }
                latest
                    .context
                    .map(|c| c.phase)
                    .ok_or("lcu-context-missing")?
            };
            let resume = self.resume_window(context);
            let pipeline = self.pipeline.as_mut().ok_or("pipeline-missing")?;
            if let Some(art) = pipeline.art.as_mut() {
                art.download = self.config.icon_downloads;
                art.poll(&pipeline.overlay);
            }
            pipeline.phase(phase)?;
            if let Some(state) = resume {
                pipeline.restore_closed_window(state);
            }
            pipeline.level_gate(self.config.level_gate);
            if phase == Phase::Loading {
                pipeline.capture_state = "prewarmed";
                return Ok(()); // No window discovery, capture or level requests during loading.
            }
            if phase != Phase::InProgress {
                return Ok(());
            }
            let sample = if self.config.level_gate {
                review.as_ref().map_or(level, |inputs| inputs.level)
            } else {
                None
            };
            let pipeline = self.pipeline.as_mut().ok_or("pipeline-missing")?;
            if !pipeline.has_capture() {
                // Stable v0.6.3 default: screen first, independent of game process handles/layout.
                // Only this authenticated, supported InProgress branch starts capture.
                if let Some(inputs) = review.as_mut() {
                    pipeline
                        .capture_feed(inputs.capture.take().ok_or("review-capture-missing")?)?;
                } else {
                    pipeline.capture_screen()?;
                }
            }
            if review.is_none() && self.config.level_gate {
                pipeline.life_sample(dead);
            }
            if let Some((level, at)) = sample {
                pipeline.level_sample(level, at.elapsed().as_millis() as u64);
            } else {
                pipeline.clear_level();
            }
            let previous_capture = pipeline.last_capture;
            let delivery = pipeline.tick_wgc()?;
            let fresh_frame = pipeline.last_capture != previous_capture;
            self.last_frame = pipeline.last_capture.or(self.last_frame);
            if let Some(delivery) = delivery {
                self.analyses = self.analyses.saturating_add(1);
                self.records.metrics(
                    delivery.total_ms,
                    delivery.ocr_ms,
                    delivery
                        .snapshot
                        .slots
                        .iter()
                        .any(|s| matches!(s, fuze_contract::Slot::Unreadable)),
                );
                self.analysis_ms = Some(delivery.total_ms);
                if delivery.title_kind == fuze_contract::wire::TitleKind::Candidate
                    && delivery
                        .snapshot
                        .slots
                        .iter()
                        .any(|s| matches!(s, fuze_contract::Slot::Known { .. }))
                {
                    self.recent = Some(std::sync::Arc::new(delivery.snapshot.slots.clone()));
                    self.recent_tiers = delivery.snapshot.slots.each_ref().map(|slot| match slot {
                        fuze_contract::Slot::Known { id, .. } => pipeline.tier(*id),
                        _ => None,
                    });
                }
                self.records
                    .visibility(delivery.display_visible, sample.map(|v| v.0));
                if delivery.title_kind == fuze_contract::wire::TitleKind::Candidate
                    && !delivery.retained
                {
                    self.records
                        .observe(context.champion.unwrap_or(0), &delivery.snapshot.slots);
                }
                pipeline
                    .overlay
                    .visible(delivery.display_visible && self.config.augment_overlay)?;
                self.last_frame = Some(Instant::now());
                self.last_error = None;
                self.last_worker_cause = None;
                self.retry.failures = 0;
            }
            self.finish_capture_tick(fresh_frame);
            Ok(())
        })();
        match result {
            Ok(()) => Ok(()),
            Err(error) => {
                self.last_error = Some(error);
                self.last_worker_cause = (error == "worker-recovered-use-next-frame")
                    .then(|| self.pipeline.as_ref().and_then(|p| p.worker.last_failure()))
                    .flatten();
                let now = self.epoch.elapsed().as_millis() as u64;
                if pending_game_window(error) {
                    self.retry.window_wait(now);
                } else {
                    self.retry.fail(now);
                }
                if !keep_capture_worker(error) {
                    self.clear_pipeline();
                }
                Err(error)
            }
        }
    }
}
impl Drop for Controller {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_enemies_update_with_level_gate_off_and_clear_on_leaving_the_match() {
        let fixture = crate::preferences::locale_tests::Fixture::new();
        let mut config = fixture.config();
        config.level_gate = false;
        let monitor = Monitor::review();
        let context = fuze_lcu::context::parse(
            Phase::InProgress,
            br#"{"phase":"InProgress","gameData":{"queue":{"id":2400},"gameId":1,"teamOne":[{"summonerId":7,"championId":81}],"teamTwo":[]}}"#,
            br#"{"summonerId":7}"#,
        ).unwrap();
        monitor.review_publish(context);
        let mut controller = Controller::new(config);
        controller.level_reader = Some(
            crate::live_level::Reader::with_source(Box::new(|| {
                Some(fuze_lcu::transport::LiveState {
                    level: 7,
                    enemies: vec!["Soraka".into()],
                    ..Default::default()
                })
            }))
            .unwrap(),
        );
        // Exercise live polling during capture backoff without opening a game or window.
        controller.revision = monitor.latest.lock().unwrap().revision;
        controller.retry.next = u64::MAX;
        let deadline = Instant::now() + Duration::from_secs(2);
        while controller.enemies().is_empty() {
            controller.tick(&monitor).unwrap();
            assert!(
                Instant::now() < deadline,
                "live enemy sample did not arrive"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(controller.enemies().as_slice(), ["Soraka"]);
        assert_eq!(controller.status().level, None);

        monitor.review_publish(Context::idle(Phase::PostGame));
        controller.tick(&monitor).unwrap();
        assert!(controller.enemies().is_empty());
        assert!(controller.level_reader.as_ref().unwrap().state().is_none());
    }

    #[test]
    fn fresh_loading_session_exposes_only_the_confirmed_local_champion() {
        let monitor = Monitor::review();
        let context = |queue, champion| {
            let flow = format!(
                r#"{{"phase":"GameStart","gameData":{{"queue":{{"id":{queue}}},"teamOne":[{{"summonerId":8,"championId":82}},{{"summonerId":7,"championId":{champion}}}],"teamTwo":[]}}}}"#
            );
            fuze_lcu::context::parse(Phase::Loading, flow.as_bytes(), br#"{"summonerId":7}"#)
                .unwrap()
        };
        monitor.review_publish(context(2400, 43));
        assert_eq!(monitor.playing_champion(), Some(43));
        assert_eq!(context(2400, 43).observed_game_id(), None);
        monitor.latest.lock().unwrap().updated = Instant::now() - Duration::from_secs(9);
        assert_eq!(monitor.playing_champion(), None);
        monitor.review_publish(context(2400, 0));
        assert_eq!(monitor.playing_champion(), None);
        monitor.review_publish(context(0, 43));
        assert_eq!(monitor.playing_champion(), None);
    }

    #[test]
    fn suspended_closed_window_survives_reconfiguration_only_for_the_same_game_and_hero() {
        let config = Config {
            roots: vec![],
            locale: None,
            worker: PathBuf::new(),
            ort: PathBuf::new(),
            model: PathBuf::new(),
            dictionary: PathBuf::new(),
            backend: "cpu".into(),
            icon_downloads: false,
            level_gate: true,
            augment_overlay: false,
            enemy_threat_alerts: false,
        };
        let context = |hero, game| {
            let flow = format!(
                r#"{{"phase":"InProgress","gameData":{{"queue":{{"id":2400}},"gameId":{game},"teamOne":[{{"summonerId":7,"championId":{hero}}}],"teamTwo":[]}}}}"#
            );
            fuze_lcu::context::parse(Phase::InProgress, flow.as_bytes(), br#"{"summonerId":7}"#)
                .unwrap()
        };
        let mut gate = fuze_runtime::gate::LevelGate::default();
        gate.update_level(3, 0);
        gate.observe(fuze_runtime::gate::Selection::Candidate, 1);
        gate.screen_closed();
        let closed = gate.closed_window().unwrap();
        let mut controller = Controller::new(config.clone());
        controller.update_enemies(&["Sona".into(), "Soraka".into()]);
        let enemies = controller.enemies();
        controller.update_enemies(&[]);
        controller.update_enemies(&["Soraka".into()]);
        controller.clear_pipeline();
        assert!(Arc::ptr_eq(&enemies, &controller.enemies()));
        controller.last_error = Some("worker-recovered-use-next-frame");
        controller.last_worker_cause = Some("worker-inference-failed");
        controller.retry.fail(0);
        controller.finish_capture_tick(false);
        assert_eq!(controller.status().error, None);
        assert_eq!(controller.status().worker_cause, None);
        assert_eq!(controller.retry.failures, 0);
        controller.last_error = Some("worker-not-ready");
        controller.finish_capture_tick(false);
        assert_eq!(controller.status().error, Some("worker-not-ready"));
        controller.last_error = Some("capture-frame");
        controller.finish_capture_tick(false);
        assert_eq!(controller.status().error, Some("capture-frame"));
        controller.finish_capture_tick(true);
        assert_eq!(controller.status().error, None);
        controller.last_error = Some("capture-atlas");
        controller.finish_capture_tick(true);
        assert_eq!(controller.status().error, Some("capture-atlas"));
        controller.last_worker_cause = Some("worker-inference-failed");
        controller.gate_resume = Some((context(8, 1), closed));
        let picked = Arc::new(vec![(1004, "已选符文".into())]);
        controller.pick_resume = Some((context(8, 1), picked.clone()));
        controller.suspend();
        assert!(controller.enemies().is_empty());
        assert_eq!(controller.status().error, None);
        assert_eq!(controller.status().worker_cause, None);
        controller.reconfigure(config);
        assert!(Arc::ptr_eq(
            &picked,
            &controller.resume_picks(context(8, 1))
        ));
        let saved = controller.resume_window(context(8, 1)).unwrap();
        let mut resumed = fuze_runtime::gate::LevelGate::default();
        resumed.restore_closed_window(saved);
        resumed.update_level(6, 0);
        let schedule = resumed.decision(50000);
        assert_eq!(schedule.mode, fuze_runtime::gate::Mode::Saving);
        assert!(schedule.capture);
        resumed.update_level(7, 50001);
        assert!(resumed.decision(50001).capture);
        for next in [context(9, 1), context(8, 2), Context::idle(Phase::PostGame)] {
            controller.gate_resume = Some((context(8, 1), closed));
            assert!(controller.resume_window(next).is_none());
            controller.pick_resume = Some((context(8, 1), picked.clone()));
            assert!(controller.resume_picks(next).is_empty());
        }
    }
    #[test]
    fn window_diagnostics_preserve_worker_without_masking_real_ocr_failures() {
        for error in [
            "game-window-waiting",
            "game-window-filtered",
            "game-window-layout",
            "game-window-root",
            "game-window-path-escape",
            "game-window-access",
            "game-window-image-unavailable",
            "game-window-path-mismatch",
            "game-window-ambiguous",
            "game-window-discovery",
        ] {
            assert!(keep_capture_worker(error));
        }
        assert!(pending_game_window("game-window-filtered"));
        assert!(pending_game_window("game-window-waiting"));
        for error in [
            "game-window-access",
            "game-window-layout",
            "capture-start",
            "worker-result",
        ] {
            assert!(!pending_game_window(error));
        }
        assert!(!keep_capture_worker("worker-result"));
        assert!(!keep_capture_worker("locale-unavailable"));
    }
    #[test]
    fn bench_grab_retries_errors_and_acceptance_until_observed_success_or_cancel() {
        use fuze_lcu::{bench::Attempt, Error};
        let task = BenchGrab::new();
        // Normal retry stays fast at 125ms.
        assert_eq!(
            task.apply_result(Ok(Attempt::Retry)),
            Some(Duration::from_millis(125))
        );
        // Consecutive transport errors back off exponentially and cap at 1000ms.
        for (err, expected_ms) in [
            (Error::Transport, 125),
            (Error::Discovery, 250),
            (Error::Unauthorized, 500),
            (Error::NotFound, 1000),
            (Error::HttpStatus, 1000),
            (Error::InvalidPhase, 1000),
        ] {
            assert_eq!(
                task.apply_result(Err(err)),
                Some(Duration::from_millis(expected_ms))
            );
            assert_eq!(task.outcome(), GrabOutcome::Running);
            assert!(task.active.load(Ordering::Acquire));
        }
        // A clean retry resets the backoff streak.
        assert_eq!(
            task.apply_result(Ok(Attempt::Retry)),
            Some(Duration::from_millis(125))
        );
        // Accepted transitions to Requested and arms read-only confirmation polls.
        assert_eq!(
            task.apply_result(Ok(Attempt::Accepted)),
            Some(Duration::from_millis(150))
        );
        assert_eq!(task.outcome(), GrabOutcome::Requested);
        assert!(task.active.load(Ordering::Acquire));
        for _ in 0..BENCH_CONFIRM_POLLS {
            assert!(task.read_only_confirm());
        }
        assert!(!task.read_only_confirm());
        assert_eq!(task.apply_result(Ok(Attempt::Acquired)), None);
        assert_eq!(task.outcome(), GrabOutcome::Acquired);
        assert_eq!(task.apply_result(Ok(Attempt::Retry)), None);
        let task = BenchGrab::new();
        task.apply_result(Ok(Attempt::Accepted));
        task.cancel();
        assert_eq!(task.apply_result(Ok(Attempt::Accepted)), None);
        assert_eq!(task.outcome(), GrabOutcome::Stopped);
    }
    #[test]
    fn late_pick_notifies_with_the_current_pool_before_the_desktop_tick() {
        use fuze_lcu::reconnect::State;
        let monitor = Monitor::review();
        let observer = monitor.control();
        let (tx, rx) = std::sync::mpsc::channel();
        let notify = || tx.send(observer.bench_display()).unwrap();
        let flow = br#"{"phase":"ChampSelect","gameData":{"gameId":9,"queue":{"id":2400}}}"#;
        let mut session = serde_json::json!({
            "localPlayerCellId": 0, "myTeam": [{"cellId":0,"championId":0},{"cellId":1,"championId":0}],
            "timer": {"phase":"BAN_PICK"}, "benchEnabled":true, "benchChampions":[{"championId":11}]
        });
        let publish = |session: &serde_json::Value| {
            let mut ctx = fuze_lcu::context::parse(
                Phase::ChampSelect,
                flow,
                &serde_json::to_vec(session).unwrap(),
            )
            .unwrap();
            if let Some(lobby) = &mut ctx.bench_lobby {
                lobby.ux_pid = 42;
            }
            observer.update_observation(Some(&notify), |s| {
                s.publish(Some(ctx), None);
                s.state = State::Connected(Phase::ChampSelect);
            });
        };
        publish(&session);
        assert!(rx.try_recv().is_err());
        session["myTeam"][0]["championId"] = 2.into();
        publish(&session);
        let BenchDisplay::Ready(lobby) = rx.try_recv().unwrap() else {
            panic!("missing bench")
        };
        assert!(lobby.offers(9, 11));
        publish(&session);
        assert!(rx.try_recv().is_err());
        session["benchChampions"][0]["championId"] = 22.into();
        publish(&session);
        assert!(
            matches!(rx.try_recv(), Ok(BenchDisplay::Ready(l)) if l.offers(9, 22) && !l.offers(9, 11))
        );
        observer.update_observation(Some(&notify), |s| s.updated -= Duration::from_secs(9));
        assert_eq!(rx.try_recv().unwrap(), BenchDisplay::Waiting);
        publish(&session);
        assert!(matches!(rx.try_recv(), Ok(BenchDisplay::Ready(_))));
        observer.update_observation(Some(&notify), |s| {
            s.state = State::Connected(Phase::Loading)
        });
        assert_eq!(rx.try_recv().unwrap(), BenchDisplay::Hidden);
        observer.enable(false);
        publish(&session);
        assert_eq!(observer.bench_display(), BenchDisplay::Hidden);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn bench_grab_survives_missing_context_and_still_stops_on_confirmed_exit() {
        let monitor = Monitor::review();
        let flow = br#"{"phase":"ChampSelect","gameData":{"gameId":9,"queue":{"id":2400}}}"#;
        let session = br#"{"localPlayerCellId":0,"myTeam":[{"cellId":0,"championId":2}],"benchEnabled":true,"benchChampions":[{"championId":11}]}"#;
        let context = fuze_lcu::context::parse(Phase::ChampSelect, flow, session).unwrap();
        monitor.review_publish(context);
        let task = monitor.control().grab(9, 11).unwrap();
        monitor.latest.lock().unwrap().publish(None, None);
        assert_eq!(task.outcome(), GrabOutcome::Running);
        let mut temporary = context;
        temporary.bench_lobby = None;
        monitor.review_publish(temporary);
        assert_eq!(task.outcome(), GrabOutcome::Running);
        monitor.review_publish(context);
        assert!(Arc::ptr_eq(
            &task,
            &monitor.latest.lock().unwrap().grab.as_ref().unwrap().task
        ));
        monitor.review_publish(Context::idle(Phase::Loading));
        assert_eq!(task.outcome(), GrabOutcome::Unavailable);
    }
    #[test]
    fn bench_grab_terminal_feedback_survives_cleanup_and_late_responses() {
        for result in [GrabOutcome::Acquired, GrabOutcome::Unavailable] {
            let task = BenchGrab::new();
            task.finish(result);
            assert!(!task.active.load(Ordering::Acquire));
            task.cancel();
            assert_eq!(task.outcome(), result);
        }
        let task = BenchGrab::new();
        task.cancel();
        task.apply_result(Ok(fuze_lcu::bench::Attempt::Accepted));
        assert_eq!(task.outcome(), GrabOutcome::Stopped);
    }
    #[test]
    fn bench_grab_is_cancelled_on_monitor_exit_or_target_replacement() {
        let monitor = Monitor::review();
        let flow = br#"{"phase":"ChampSelect","gameData":{"gameId":9,"queue":{"id":2400}}}"#;
        let session = br#"{"localPlayerCellId":0,"myTeam":[{"cellId":0,"championId":2}],"benchEnabled":true,"benchChampions":[{"championId":11},{"championId":22}]}"#;
        monitor
            .review_publish(fuze_lcu::context::parse(Phase::ChampSelect, flow, session).unwrap());
        let control = monitor.control();
        let first = control.grab(9, 11).unwrap();
        let second = control.grab(9, 22).unwrap();
        assert_eq!(first.outcome(), GrabOutcome::Stopped);
        assert_eq!(second.outcome(), GrabOutcome::Running);
        assert!(!first.active.load(Ordering::Acquire));
        assert!(second.active.load(Ordering::Acquire));
        assert_eq!(
            control.latest.lock().unwrap().grab.as_ref().unwrap().hero,
            22
        );
        first.finish(GrabOutcome::Acquired);
        assert_eq!(second.outcome(), GrabOutcome::Running);
        monitor.review_publish(Context::idle(Phase::InProgress));
        assert_eq!(second.outcome(), GrabOutcome::Unavailable);
        assert!(control.grab(9, 22).is_none());
    }
    #[test]
    fn bench_grab_distinguishes_local_acquisition_from_target_loss() {
        let flow = br#"{"phase":"ChampSelect","gameData":{"gameId":9,"queue":{"id":2400}}}"#;
        let before = br#"{"localPlayerCellId":0,"myTeam":[{"cellId":0,"championId":2}],"benchEnabled":true,"benchChampions":[{"championId":11}]}"#;
        for (own, result) in [(11, GrabOutcome::Acquired), (2, GrabOutcome::Unavailable)] {
            let monitor = Monitor::review();
            monitor.review_publish(
                fuze_lcu::context::parse(Phase::ChampSelect, flow, before).unwrap(),
            );
            let task = monitor.control().grab(9, 11).unwrap();
            let after = serde_json::json!({"localPlayerCellId":0,"myTeam":[{"cellId":0,"championId":own}],"benchEnabled":true,"benchChampions":[{"championId":99}]}).to_string();
            monitor.review_publish(
                fuze_lcu::context::parse(Phase::ChampSelect, flow, after.as_bytes()).unwrap(),
            );
            assert_eq!(task.outcome(), result);
            assert!(!task.active.load(Ordering::Acquire));
        }
    }
    #[test]
    fn capture_root_requires_a_fresh_live_connection() {
        use fuze_lcu::reconnect::State;
        let monitor = Monitor::review();
        let control = monitor.control();
        let root = PathBuf::from("fixture-only");
        monitor.latest.lock().unwrap().root = Some(root.clone());
        assert_eq!(control.capture_root(), None);
        monitor.latest.lock().unwrap().state = State::Connected(Phase::ChampSelect);
        assert_eq!(control.capture_root(), Some(root));
        monitor.latest.lock().unwrap().updated -= Duration::from_secs(8);
        assert_eq!(control.capture_root(), None);
        monitor.latest.lock().unwrap().updated = Instant::now();
        control.enable(false);
        assert_eq!(control.capture_root(), None);
    }
    #[test]
    fn locale_context_requires_fresh_connected_detection() {
        let latest = Arc::new(Mutex::new(Observation {
            grab: None,
            journal: None,
            locale: Some(fuze_lcu::locale::Locale::EnUs),
            state: fuze_lcu::reconnect::State::Connected(Phase::ChampSelect),
            context: None,
            root: None,
            revision: 0,
            updated: Instant::now(),
            cancellation: None,
        }));
        let monitor = Monitor {
            control: MonitorControl {
                wake: None,
                enabled: Arc::new(AtomicBool::new(false)),
                latest: latest.clone(),
            },
            latest: latest.clone(),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
        };
        assert_eq!(monitor.data_locale(), Some(fuze_data::Locale::EnUs));
        latest.lock().unwrap().updated = Instant::now() - Duration::from_secs(9);
        assert_eq!(monitor.data_locale(), None);
        {
            let mut s = latest.lock().unwrap();
            s.updated = Instant::now();
            s.state = fuze_lcu::reconnect::State::Waiting;
        }
        assert_eq!(monitor.data_locale(), None);
        {
            let mut s = latest.lock().unwrap();
            s.state = fuze_lcu::reconnect::State::Connected(Phase::ChampSelect);
            s.set_locale(Some(fuze_lcu::locale::Locale::ZhTw));
        }
        assert_eq!(monitor.data_locale(), Some(fuze_data::Locale::ZhTw));
        latest.lock().unwrap().set_locale(None);
        assert_eq!(monitor.data_locale(), None);
    }
    #[test]
    fn loading_handoff_reuses_only_same_game_hero_root_and_locale() {
        let context = |phase, hero, game| {
            let name = if phase == Phase::Loading {
                "GameStart"
            } else {
                "InProgress"
            };
            let flow = format!(
                r#"{{"phase":"{name}","gameData":{{"queue":{{"id":2400}},"gameId":{game},"teamOne":[{{"summonerId":7,"championId":{hero}}}],"teamTwo":[]}}}}"#
            );
            fuze_lcu::context::parse(phase, flow.as_bytes(), br#"{"summonerId":7}"#).unwrap()
        };
        let loading = context(Phase::Loading, 8, 1);
        let playing = context(Phase::InProgress, 8, 1);
        assert!(loading_handoff(loading, playing));
        assert!(loading_handoff(context(Phase::Loading, 8, 0), playing));
        assert!(!loading_handoff(playing, loading));
        assert!(!loading_handoff(loading, context(Phase::InProgress, 9, 1)));
        assert!(!loading_handoff(loading, context(Phase::InProgress, 8, 2)));
        let window =
            fuze_native_overlay::native::HiddenOverlay::start(1, "zh-CN@fixture-v1".into())
                .unwrap();
        let cancellation = window.cancellation();
        let mut observation = Observation {
            grab: None,
            journal: None,
            locale: None,
            state: fuze_lcu::reconnect::State::Waiting,
            context: Some(loading),
            root: Some(PathBuf::from("fixture-root")),
            revision: 1,
            updated: Instant::now(),
            cancellation: Some(cancellation.clone()),
        };
        observation.publish(Some(playing), Some(PathBuf::from("fixture-root")));
        assert_eq!(observation.revision, 1);
        assert!(!cancellation.cancelled());
        observation.publish(Some(playing), Some(PathBuf::from("changed-root")));
        assert_eq!(observation.revision, 2);
        assert!(cancellation.cancelled());
    }
    #[test]
    fn a_slow_game_window_does_not_exhaust_startup_retries() {
        let mut retry = Retry::default();
        retry.fail(0);
        for now in (1000..=60_000).step_by(500) {
            retry.window_wait(now);
            assert_eq!(retry.next, now + 500);
            assert_eq!(retry.failures, 0);
        }
        retry.fail(60_500); // Real failures retain bounded backoff.
        assert_eq!(retry.next, 61_500);
        assert_eq!(retry.failures, 1);
    }
    #[test]
    fn hero_game_and_disconnect_cancel_old_window_without_live_discovery() {
        use fuze_contract::{ActualStage, Snapshot};
        use fuze_native_overlay::native::HiddenOverlay;
        let context = |hero, game| {
            let flow = format!(
                r#"{{"phase":"InProgress","gameData":{{"queue":{{"id":2400}},"gameId":{game},"teamOne":[{{"summonerId":7,"championId":{hero}}}],"teamTwo":[]}}}}"#
            );
            fuze_lcu::context::parse(Phase::InProgress, flow.as_bytes(), br#"{"summonerId":7}"#)
                .unwrap()
        };
        let first = context(8, 1);
        let mut observation = Observation {
            grab: None,
            journal: None,
            locale: None,
            state: fuze_lcu::reconnect::State::Waiting,
            context: Some(first),
            root: None,
            revision: 1,
            updated: Instant::now(),
            cancellation: None,
        };
        for next in [Some(context(9, 1)), Some(context(9, 2)), None] {
            let window = HiddenOverlay::start(1, "zh-CN@fixture-v1".into()).unwrap();
            let snapshot = |sequence| Snapshot {
                schema_version: 1,
                generation: 1,
                sequence,
                dataset_version: "zh-CN@fixture-v1".into(),
                selection_confirmed: false,
                actual_stage: ActualStage::Unknown,
                slots: Default::default(),
            };
            assert!(window.update(snapshot(1)).unwrap());
            let cancellation = window.cancellation();
            observation.cancellation = Some(cancellation.clone());
            observation.publish(observation.context, None);
            assert!(!cancellation.cancelled());
            observation.publish(next, None);
            assert!(cancellation.cancelled());
            assert!(!window.update(snapshot(2)).unwrap());
        }
        assert_eq!(observation.revision, 4);
        let window = HiddenOverlay::start(1, "zh-CN@fixture-v1".into()).unwrap();
        let cancellation = window.cancellation();
        observation.cancellation = Some(cancellation.clone());
        observation.set_locale(None);
        assert!(!cancellation.cancelled());
        observation.set_locale(Some(fuze_lcu::locale::Locale::EnUs));
        assert!(cancellation.cancelled());
        assert_eq!(observation.revision, 5);
        observation.set_locale(Some(fuze_lcu::locale::Locale::EnUs));
        assert_eq!(observation.revision, 5);
        observation.set_locale(None);
        assert_eq!(observation.revision, 6);
    }
    #[test]
    fn latest_observation_drops_old_context_and_backoff_is_bounded() {
        let mut observation = Observation {
            grab: None,
            journal: None,
            locale: None,
            state: fuze_lcu::reconnect::State::Waiting,
            context: None,
            root: None,
            revision: 0,
            updated: Instant::now(),
            cancellation: None,
        };
        observation.publish(Some(Context::idle(Phase::ClientReady)), None);
        assert_eq!(observation.revision, 1);
        observation.publish(Some(Context::idle(Phase::ClientReady)), None);
        assert_eq!(observation.revision, 1);
        observation.publish(None, None);
        assert_eq!(observation.revision, 2);
        assert!(observation.context.is_none());
        let mut retry = Retry::default();
        retry.fail(10);
        assert_eq!(retry.next, 1010);
        for _ in 0..50 {
            retry.fail(10);
        }
        assert_eq!(retry.next, 30010);
    }
}
