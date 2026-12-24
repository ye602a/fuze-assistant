//! Passive Tab scans. No timer, frame subscription or model at startup.
use crate::controller::{Config, Monitor, MonitorControl};
use fuze_data::{
    enemy_threats::{EnemyThreatAlert, EnemyThreatCatalog},
    Locale,
};
use fuze_lcu::transport::{EnemyPlayer, LiveState, Team};
use fuze_ocr::icon_encoder::{EncoderOutcome, IconEncoder};
use image::{Rgb, RgbImage};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        mpsc::{self, Receiver, SyncSender},
        Arc,
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::UI::{
    Input::KeyboardAndMouse::{GetAsyncKeyState, VK_TAB},
    WindowsAndMessaging::GetForegroundWindow,
};

const HOLD: Duration = Duration::from_millis(100);
const COOLDOWN: Duration = Duration::from_secs(8);
const RETRY_COOLDOWN: Duration = Duration::from_millis(1500);
const TAB_MATCH_CFG: fuze_ocr::icon_encoder::EncoderMatchConfig =
    fuze_ocr::icon_encoder::EncoderMatchConfig {
        min_cosine: 0.80,
        min_margin: 0.12,
    };

fn expected_count(level: u8) -> usize {
    match level {
        1..=6 => 1,
        7..=10 => 2,
        11..=14 => 3,
        15..=30 => 4,
        _ => 0,
    }
}

#[derive(Default)]
pub struct TabGate {
    since: Option<Instant>,
    fired_this_hold: bool,
    cooldown: Option<Instant>,
    // The level only schedules a check. Only visually unique IDs count as confirmed.
    last_scan: HashMap<String, (usize, usize)>,
}

impl TabGate {
    pub fn update(
        &mut self,
        now: Instant,
        enabled: bool,
        in_progress: bool,
        game_foreground: bool,
        tab_down: bool,
        enemies: &[EnemyPlayer],
    ) -> bool {
        if !in_progress || !enabled {
            *self = Self::default();
            return false;
        }
        if !tab_down {
            if self.fired_this_hold {
                self.cooldown = Some(now + COOLDOWN);
            }
            self.since = None;
            self.fired_this_hold = false;
            return false;
        }
        if !game_foreground {
            self.since = None;
            return false;
        }
        let since = *self.since.get_or_insert(now);
        if self.fired_this_hold
            || now.duration_since(since) < HOLD
            || self.cooldown.is_some_and(|end| now < end)
        {
            return false;
        }
        let dirty = enemies.iter().any(|p| {
            let (previous, confirmed) =
                self.last_scan.get(&p.champion).copied().unwrap_or_default();
            let expected = expected_count(p.level);
            expected > confirmed || expected > previous
        });
        self.fired_this_hold = dirty;
        dirty
    }
}

/// Physical client coordinates of the centered HUD.
pub fn ui_viewport_16_9(width: u32, height: u32) -> (u32, u32, u32, u32) {
    let w = width.min((height as f64 * 16.0 / 9.0).round() as u32);
    let h = height.min((width as f64 * 9.0 / 16.0).round() as u32);
    ((width - w) / 2, (height - h) / 2, w, h)
}

fn slot_rect(view: (u32, u32, u32, u32), local: Team, row: usize, slot: usize) -> (u32, u32, u32) {
    let (left, top, w, h) = view;
    // Pixel-verified 36x36 boxes on 2560x1440 Tab scoreboard (both left and right wings).
    let xs = match local {
        Team::Order => [0.8055, 0.8211, 0.8367],
        Team::Chaos => [0.1492, 0.1641, 0.1789],
    };
    let ys = [0.29444, 0.36458, 0.43472, 0.50486, 0.57500];
    let x = xs[slot % 3] * w as f64;
    let y = (ys[row] + (slot / 3) as f64 * 0.02986) * h as f64;
    (
        left + x.round() as u32,
        top + y.round() as u32,
        (0.02500 * h as f64).round() as u32,
    )
}

fn scoreboard_visible(frame: &RgbImage) -> bool {
    let (left, top, w, h) = ui_viewport_16_9(frame.width(), frame.height());
    if w < 320 || h < 180 {
        return false;
    }
    // 1. Petrol-slate Tab header strip (clear of center medallion, score text, items & portraits).
    let header_xs = [0.24, 0.28, 0.32, 0.36, 0.40, 0.60, 0.64, 0.68, 0.72, 0.76];
    let mut header_ok = 0usize;
    for y in [0.255, 0.270] {
        let py = top + (y * h as f64) as u32;
        for x in header_xs {
            let px = left + (x * w as f64) as u32;
            let [r, g, b] = frame.get_pixel(px, py).0;
            if (5..=72).contains(&r.max(g).max(b)) && b >= r {
                header_ok += 1;
            }
        }
    }
    if header_ok < 14 {
        return false;
    }
    // 2. Top antique-gold border rail (y ≈ 0.2195 ± 3px, flanking the center medallion & equalizer).
    let rail_xs = [
        0.22, 0.25, 0.28, 0.31, 0.34, 0.37, 0.63, 0.66, 0.69, 0.72, 0.75, 0.78,
    ];
    let rail_y = top as i32 + (0.2195 * h as f64) as i32;
    let mut rail_ok = 0usize;
    for x in rail_xs {
        let px = left + (x * w as f64) as u32;
        for dy in -3..=3 {
            let py = rail_y + dy;
            if py >= 0 && (py as u32) < frame.height() {
                let [r, g, b] = frame.get_pixel(px, py as u32).0;
                if r >= 95 && g >= 75 && u16::from(r) >= u16::from(b) + 15 {
                    rail_ok += 1;
                    break;
                }
            }
        }
    }
    if rail_ok < 7 {
        return false;
    }
    // 3. Center vertical seam between Blue and Red halves (x = 0.500, y = 0.31..0.60).
    let seam_x = left + (0.500 * w as f64) as u32;
    let seam_ok = [0.31, 0.36, 0.41, 0.46, 0.51, 0.56, 0.60]
        .into_iter()
        .filter(|y| {
            let py = top + (*y * h as f64) as u32;
            let [r, g, b] = frame.get_pixel(seam_x, py).0;
            (4..=90).contains(&r.max(g).max(b))
        })
        .count();
    seam_ok >= 5
}

fn occupied(icon: &RgbImage) -> bool {
    let (w, h) = (icon.width(), icon.height());
    let (x0, x1) = (w / 5, w.saturating_sub(w / 5).max(w / 5 + 1).min(w));
    let (y0, y1) = (h / 5, h.saturating_sub(h / 5).max(h / 5 + 1).min(h));
    let mut lit = 0usize;
    for y in y0..y1 {
        for x in x0..x1 {
            if icon.get_pixel(x, y).0.iter().any(|&v| v > 64) {
                lit += 1;
                if lit >= 10 {
                    return true;
                }
            }
        }
    }
    false
}

fn luma_hash(icon: &RgbImage) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for y in 0..8 {
        for x in 0..8 {
            let [r, g, b] = icon
                .get_pixel(
                    (2 * x + 1) * icon.width() / 16,
                    (2 * y + 1) * icon.height() / 16,
                )
                .0
                .map(u64::from);
            let luma = (77 * r + 150 * g + 29 * b) >> 8;
            hash = (hash ^ luma).wrapping_mul(0x100000001b3);
        }
    }
    hash
}

fn rarity(icon: &RgbImage) -> u8 {
    let (mut sin, mut cos) = (0.0f64, 0.0f64);
    for p in icon.pixels() {
        let [r, g, b] = p.0.map(f64::from);
        let max = r.max(g).max(b);
        let diff = max - r.min(g).min(b);
        if max <= 64.0 || diff <= max * 0.15 {
            continue;
        }
        let sector = if max == r {
            (g - b) / diff
        } else if max == g {
            (b - r) / diff + 2.0
        } else {
            (r - g) / diff + 4.0
        };
        let (s, c) = (sector * 60.0).to_radians().sin_cos();
        sin += s;
        cos += c;
    }
    let hue = sin.atan2(cos).to_degrees().rem_euclid(360.0);
    if (5.0..=65.0).contains(&hue) {
        1
    } else if (235.0..=330.0).contains(&hue) {
        2
    } else {
        0
    }
}

#[derive(Default)]
struct ScanResult {
    captured: bool,
    counts: HashMap<String, (usize, usize)>,
    alerts: Vec<EnemyThreatAlert>,
}

#[derive(Default)]
struct SlotCache {
    // Cache recognition, not just alerts. Unchanged, unremarkable cards still form combos.
    slots: HashMap<(u32, usize), (u64, Vec<u32>)>,
}

impl SlotCache {
    fn evaluate(
        &mut self,
        frame: &RgbImage,
        team: Team,
        players: &[EnemyPlayer],
        catalog: &EnemyThreatCatalog,
        mut recognize: impl FnMut(&RgbImage) -> Option<EncoderOutcome>,
    ) -> ScanResult {
        let mut result = ScanResult {
            captured: true,
            ..Default::default()
        };
        let view = ui_viewport_16_9(frame.width(), frame.height());
        for (row, player) in players.iter().take(5).enumerate() {
            let Some(hero) = catalog.champion_id(&player.champion) else {
                continue;
            };
            let mut confirmed = HashSet::new();
            for slot in 0..6 {
                let (x, y, size) = slot_rect(view, team, row, slot);
                let icon = image::imageops::crop_imm(frame, x, y, size, size).to_image();
                let key = (hero, slot);
                if !occupied(&icon) {
                    self.slots.remove(&key);
                    continue;
                }
                let hash = luma_hash(&icon);
                let tier = rarity(&icon);
                if self.slots.get(&key).is_none_or(|(h, _)| *h != hash) {
                    let ids = match recognize(&icon) {
                        Some(EncoderOutcome::Unique { augment_id, .. }) => vec![augment_id],
                        Some(EncoderOutcome::SharedGroup { candidate_ids, .. }) => candidate_ids,
                        Some(EncoderOutcome::Unknown) => vec![],
                        None => continue, // A transient inference failure is not a cached answer.
                    };
                    self.slots.insert(key, (hash, ids));
                }
                let ids = &self.slots[&key].1;
                if let Some(id) = catalog.confirmed_id(hero, ids, Some(tier)) {
                    confirmed.insert(id);
                }
                if let Some(alert) = catalog.evaluate_slot(hero, ids, Some(tier)) {
                    result.alerts.push(alert);
                }
            }
            result.counts.insert(
                player.champion.clone(),
                (expected_count(player.level), confirmed.len()),
            );
            result
                .alerts
                .extend(catalog.evaluate_combos(hero, &confirmed.into_iter().collect::<Vec<_>>()));
        }
        result
    }
}

fn tab_down() -> bool {
    unsafe { GetAsyncKeyState(VK_TAB as i32) < 0 }
}

struct Job {
    monitor: MonitorControl,
    revision: u64,
    hwnd: isize,
    team: Team,
    players: Vec<EnemyPlayer>,
    locale: Locale,
}

impl Job {
    fn current(&self) -> bool {
        self.monitor.diagnostic_context() == (self.revision, true)
            && tab_down()
            && unsafe { GetForegroundWindow() as isize == self.hwnd }
    }

    fn capture(&self) -> Option<RgbImage> {
        if !self.current() {
            return None;
        }
        let (v, bgra) = crate::recognition_log::fullscreen::capture_tab_hwnd(self.hwnd).ok()?;
        // Do not discard an already-captured Tab screenshot if the player released Tab mid-capture;
        // scoreboard_visible(&frame) verifies the captured pixels actually contain the Tab board.
        if v.hwnd != self.hwnd || self.monitor.diagnostic_context() != (self.revision, true) {
            return None;
        }
        let mut frame = RgbImage::new(v.width, v.height);
        for (pixel, b) in frame.pixels_mut().zip(bgra.chunks_exact(4)) {
            *pixel = Rgb([b[2], b[1], b[0]]);
        }
        scoreboard_visible(&frame).then_some(frame)
    }
}

fn load_encoder() -> Option<IconEncoder> {
    let exe = std::env::current_exe().ok()?;
    let base = exe.parent()?;
    let dll = base.join("onnxruntime.dll").canonicalize().ok()?;
    ort::init_from(dll.to_str()?)
        .with_name("fuze-enemy-tab")
        .commit()
        .ok()?;
    IconEncoder::load(&base.join("resources/vision"))
        .or_else(|_| IconEncoder::load_embedded())
        .ok()
}

struct Worker {
    tx: SyncSender<Job>,
    rx: Receiver<ScanResult>,
    busy: bool,
}

impl Worker {
    fn start(roots: Vec<fuze_data::Root>) -> Option<Self> {
        let (tx, jobs) = mpsc::sync_channel::<Job>(1);
        let (results, rx) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("fuze-enemy-tab".into())
            .spawn(move || {
                let mut encoder = None;
                let mut catalog = None;
                let mut cache = SlotCache::default();
                let mut last_revision = 0u64;
                while let Ok(job) = jobs.recv() {
                    if last_revision != job.revision {
                        cache.slots.clear();
                        last_revision = job.revision;
                    }
                    let mut scan = || {
                        let frame = job.capture()?;
                        if catalog.is_none() {
                            let data =
                                fuze_data::prepare(&roots, job.locale, fuze_data::Scope::Full)
                                    .ok()?;
                            catalog = Some(EnemyThreatCatalog::from_prepared(&data));
                        }
                        let catalog = catalog.as_ref()?;
                        if encoder.is_none() {
                            encoder = Some(load_encoder()?);
                        }
                        let encoder = encoder.as_mut()?;
                        Some(
                            cache.evaluate(&frame, job.team, &job.players, catalog, |icon| {
                                encoder.match_rgb(icon, TAB_MATCH_CFG).ok()
                            }),
                        )
                    };
                    if results.try_send(scan().unwrap_or_default()).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self {
            tx,
            rx,
            busy: false,
        })
    }
}

#[derive(Default)]
pub(crate) struct Scanner {
    gate: TabGate,
    hwnd: Option<isize>,
    worker: Option<Worker>,
}

impl Scanner {
    pub(crate) fn holding(&self) -> bool {
        self.gate
            .since
            .is_some_and(|since| since.elapsed() < HOLD + Duration::from_millis(20))
            && !self.gate.fired_this_hold
            && self.gate.cooldown.is_none_or(|end| Instant::now() >= end)
    }

    pub(crate) fn active(&self) -> bool {
        self.holding() || self.worker.as_ref().is_some_and(|w| w.busy)
    }

    fn receive(&mut self) -> Vec<EnemyThreatAlert> {
        let Some(worker) = self.worker.as_mut().filter(|w| w.busy) else {
            return vec![];
        };
        match worker.rx.try_recv() {
            Ok(scan) => {
                worker.busy = false;
                if scan.captured {
                    self.gate.last_scan.extend(scan.counts);
                } else {
                    // Capture or scoreboard check did not succeed; allow a quick retry instead
                    // of locking the player out for the full 8-second post-scan cooldown.
                    self.gate.fired_this_hold = false;
                    self.gate.cooldown = Some(Instant::now() + RETRY_COOLDOWN);
                }
                scan.alerts
            }
            Err(mpsc::TryRecvError::Empty) => vec![],
            Err(mpsc::TryRecvError::Disconnected) => {
                self.worker = None;
                vec![]
            }
        }
    }

    pub(crate) fn tick(
        &mut self,
        config: &Config,
        monitor: &Monitor,
        revision: u64,
        locale: Option<Locale>,
        live: Option<&LiveState>,
    ) -> Vec<EnemyThreatAlert> {
        let alerts = self.receive();
        let now = Instant::now();
        // Piggyback on existing controller wakes. No discovery or extra wake when Tab is up.
        if !tab_down() {
            self.hwnd = None;
            if self.gate.since.is_some() || self.gate.fired_this_hold {
                self.gate.update(now, true, true, false, false, &[]);
            }
            return alerts;
        }
        let Some((state, team, locale)) = live.and_then(|s| Some((s, s.local_team?, locale?)))
        else {
            self.gate.update(now, true, true, false, true, &[]);
            self.hwnd = None;
            return alerts;
        };
        let current = unsafe { GetForegroundWindow() as isize };
        if self.hwnd != Some(current) {
            self.gate.update(now, true, true, false, true, &[]);
            self.hwnd = crate::recognition_log::fullscreen::foreground_game();
        }
        let Some(hwnd) = self.hwnd else { return alerts };
        if !self.gate.update(
            now,
            config.enemy_threat_alerts,
            true,
            true,
            true,
            &state.enemy_players,
        ) {
            return alerts;
        }
        if self.worker.is_none() {
            self.worker = Worker::start(config.roots.clone());
        }
        if let Some(worker) = self.worker.as_mut().filter(|w| !w.busy) {
            worker.busy = worker
                .tx
                .try_send(Job {
                    monitor: monitor.control(),
                    revision,
                    hwnd,
                    team,
                    players: state.enemy_players.clone(),
                    locale,
                })
                .is_ok();
        }
        alerts
    }
}

#[derive(Default)]
pub(crate) struct AlertHistory {
    game: Option<u64>,
    keys: HashSet<String>,
}

impl AlertHistory {
    pub(crate) fn publish(
        &mut self,
        game: Option<u64>,
        alerts: Vec<EnemyThreatAlert>,
        out: &mut Arc<Vec<EnemyThreatAlert>>,
    ) {
        if self.game != game {
            self.game = game;
            self.keys.clear();
            *out = Arc::default();
        }
        for alert in alerts {
            if self.keys.insert(alert.key.clone()) {
                Arc::make_mut(out).push(alert);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fuze_data::enemy_threats::{ThreatConfidence, ThreatKind};
    use serde_json::json;
    use std::path::PathBuf;

    fn player(level: u8) -> EnemyPlayer {
        EnemyPlayer {
            champion: "Hero".into(),
            level,
        }
    }

    #[test]
    fn requires_uninterrupted_foreground_hold_and_cools_from_release() {
        let mut gate = TabGate::default();
        let start = Instant::now();
        let mut tick = |ms, enabled, playing, fg, down| {
            gate.update(
                start + Duration::from_millis(ms),
                enabled,
                playing,
                fg,
                down,
                &[player(1)],
            )
        };
        assert!(!tick(0, false, true, true, true));
        assert!(!tick(200, true, false, true, true));
        assert!(!tick(400, true, true, true, true));
        assert!(!tick(499, true, true, true, true));
        assert!(!tick(500, true, true, false, true));
        assert!(!tick(600, true, true, true, true));
        assert!(tick(700, true, true, true, true));
        assert!(!tick(750, true, true, false, true));
        assert!(!tick(20000, true, true, true, true));
        assert!(!tick(21000, true, true, true, true));
        assert!(!tick(22000, true, true, true, false));
        assert!(!tick(23000, true, true, true, true));
        assert!(!tick(29999, true, true, true, true));
        assert!(tick(30000, true, true, true, true));
        assert!(!tick(30001, true, false, true, false));
        assert!(!tick(30002, true, true, true, true));
        assert!(tick(30102, true, true, true, true));
    }

    #[test]
    fn dirty_only_for_missing_confirmations_or_crossed_threshold() {
        assert_eq!(
            [0, 1, 6, 7, 10, 11, 14, 15, 30].map(expected_count),
            [0, 1, 1, 2, 2, 3, 3, 4, 4]
        );
        let start = Instant::now();
        for (level, previous, confirmed, dirty) in [
            (0, 0, 0, false),
            (6, 1, 1, false),
            (7, 1, 2, true),
            (11, 3, 2, true),
            (15, 4, 4, false),
        ] {
            let mut gate = TabGate::default();
            gate.last_scan.insert("Hero".into(), (previous, confirmed));
            let players = [player(level)];
            assert!(!gate.update(start, true, true, true, true, &players));
            assert_eq!(
                gate.update(start + HOLD, true, true, true, true, &players),
                dirty
            );
        }
    }

    #[test]
    fn centered_hud_grid_has_two_mirrored_wings_and_two_subrows() {
        assert_eq!(ui_viewport_16_9(2560, 1080), (320, 0, 1920, 1080));
        assert_eq!(ui_viewport_16_9(1920, 1200), (0, 60, 1920, 1080));
        let view = ui_viewport_16_9(1920, 1080);
        assert_eq!(view, (0, 0, 1920, 1080));
        assert_eq!(slot_rect(view, Team::Order, 0, 0), (1547, 318, 27));
        assert_eq!(slot_rect(view, Team::Chaos, 0, 0), (286, 318, 27));
        assert_eq!(slot_rect(view, Team::Chaos, 4, 5), (343, 653, 27));
        assert_eq!(slot_rect(view, Team::Order, 4, 5), (1606, 653, 27));
        let view_2k = ui_viewport_16_9(2560, 1440);
        assert_eq!(slot_rect(view_2k, Team::Order, 0, 0), (2062, 424, 36));
        assert_eq!(slot_rect(view_2k, Team::Order, 0, 1), (2102, 424, 36));
        assert_eq!(slot_rect(view_2k, Team::Order, 0, 2), (2142, 424, 36));
        assert_eq!(slot_rect(view_2k, Team::Chaos, 0, 0), (382, 424, 36));
        assert_eq!(slot_rect(view_2k, Team::Chaos, 4, 5), (458, 871, 36));
    }

    #[test]
    fn anchors_reject_blank_bright_and_missing_rail_or_header() {
        let mut frame = RgbImage::new(1280, 800);
        let (left, top, w, h) = ui_viewport_16_9(1280, 800);
        assert!(!scoreboard_visible(&frame));
        frame.fill(255);
        assert!(!scoreboard_visible(&frame));
        // Paint dark center seam only -> still rejected (missing header & top gold rail).
        let seam_x = left + (0.500 * w as f64) as u32;
        for y in (top + (0.29 * h as f64) as u32)..=(top + (0.62 * h as f64) as u32) {
            frame.put_pixel(seam_x, y, Rgb([12, 24, 34]));
        }
        assert!(!scoreboard_visible(&frame));
        // Paint petrol-slate Tab header -> still rejected (missing top gold border rail).
        for y in (top + (0.245 * h as f64) as u32)..=(top + (0.285 * h as f64) as u32) {
            for x in (left + (0.22 * w as f64) as u32)..=(left + (0.78 * w as f64) as u32) {
                frame.put_pixel(x, y, Rgb([12, 34, 46]));
            }
        }
        assert!(!scoreboard_visible(&frame));
        // Paint antique-gold top border rail -> now recognized as Tab scoreboard.
        let rail_y = top + (0.2195 * h as f64) as u32;
        for x in (left + (0.21 * w as f64) as u32)..=(left + (0.79 * w as f64) as u32) {
            frame.put_pixel(x, rail_y, Rgb([185, 166, 120]));
        }
        assert!(scoreboard_visible(&frame));
    }

    #[test]
    #[ignore = "requires FUZE_TEST_TAB_IMG + FUZE_TEST_ORT_DLL + FUZE_TEST_DATA_DIR + embedded vision"]
    fn real_tab_screenshot_end_to_end_detects_enemy_threats() {
        let img_path = std::env::var("FUZE_TEST_TAB_IMG").expect("FUZE_TEST_TAB_IMG");
        let dll = std::env::var("FUZE_TEST_ORT_DLL").expect("FUZE_TEST_ORT_DLL");
        let data_dir = std::env::var("FUZE_TEST_DATA_DIR").expect("FUZE_TEST_DATA_DIR");
        let frame = image::open(&img_path).unwrap().to_rgb8();
        assert!(
            scoreboard_visible(&frame),
            "scoreboard_visible must pass on real Tab screenshot"
        );
        let _ = ort::init_from(dll).with_name("fuze-tab-e2e").commit();
        let mut encoder = IconEncoder::load_embedded().unwrap();
        let roots = vec![fuze_data::Root {
            path: PathBuf::from(&data_dir),
            source: fuze_data::Source::Bundled,
        }];
        let prepared = fuze_data::prepare(&roots, Locale::ZhCn, fuze_data::Scope::Full).unwrap();
        let catalog = EnemyThreatCatalog::from_prepared(&prepared);
        let enemies = vec![
            EnemyPlayer {
                champion: "AurelionSol".into(),
                level: 17,
            },
            EnemyPlayer {
                champion: "Blitzcrank".into(),
                level: 17,
            },
            EnemyPlayer {
                champion: "Hwei".into(),
                level: 16,
            },
            EnemyPlayer {
                champion: "TahmKench".into(),
                level: 16,
            },
            EnemyPlayer {
                champion: "Caitlyn".into(),
                level: 16,
            },
        ];
        let mut cache = SlotCache::default();
        let scan = cache.evaluate(&frame, Team::Chaos, &enemies, &catalog, |icon| {
            encoder.match_rgb(icon, TAB_MATCH_CFG).ok()
        });
        for alert in &scan.alerts {
            eprintln!("E2E Threat Alert: {} | {}", alert.headline, alert.detail);
        }
        assert!(
            scan.alerts
                .iter()
                .any(|a| a.champion_id == 51 && a.augment_ids.contains(&1134)),
            "expected Caitlyn Draw Your Sword (1134) alert, got: {:?}",
            scan.alerts
        );
        assert!(
            scan.alerts
                .iter()
                .any(|a| a.champion_id == 223 && a.augment_ids.contains(&1041)),
            "expected Tahm Kench Goliath (1041) alert, got: {:?}",
            scan.alerts
        );
    }

    #[test]
    fn failed_capture_uses_short_retry_backoff_instead_of_full_cooldown() {
        let mut scanner = Scanner::default();
        let (tx, _jobs) = mpsc::sync_channel(1);
        let (results, rx) = mpsc::sync_channel(1);
        scanner.worker = Some(Worker { tx, rx, busy: true });
        scanner.gate.fired_this_hold = true;
        results.try_send(ScanResult::default()).unwrap();
        assert!(scanner.receive().is_empty());
        assert!(!scanner.gate.fired_this_hold);
        let remaining = scanner
            .gate
            .cooldown
            .unwrap()
            .saturating_duration_since(Instant::now());
        assert!(remaining <= RETRY_COOLDOWN);
    }

    #[test]
    fn luma_and_empty_thresholds_and_circular_hue() {
        let mut icon = RgbImage::from_pixel(10, 10, Rgb([64, 64, 64]));
        let initial = luma_hash(&icon);
        // Bright pixels only on the outer frame border (x=0 or y=0) do not mark an empty slot occupied.
        for x in 0..10 {
            icon.put_pixel(x, 0, Rgb([200, 200, 200]));
            icon.put_pixel(x, 9, Rgb([200, 200, 200]));
        }
        assert!(!occupied(&icon));
        let mut lit = 0;
        for y in 2..8 {
            for x in 2..8 {
                if lit < 9 {
                    icon.put_pixel(x, y, Rgb([65, 65, 65]));
                    lit += 1;
                }
            }
        }
        assert!(!occupied(&icon));
        icon.put_pixel(5, 5, Rgb([65, 65, 65]));
        assert!(occupied(&icon));
        assert_ne!(initial, luma_hash(&icon));
        assert_eq!(rarity(&icon), 0);
        assert_eq!(rarity(&RgbImage::from_pixel(8, 8, Rgb([255, 180, 0]))), 1);
        assert_eq!(rarity(&RgbImage::from_pixel(8, 8, Rgb([150, 0, 255]))), 2);
        assert_eq!(rarity(&RgbImage::from_pixel(8, 8, Rgb([64, 50, 0]))), 0);
        // 350° and 40° average to 15° across the red wraparound.
        let wrap = RgbImage::from_fn(8, 8, |x, _| {
            if x < 4 {
                Rgb([240, 0, 40])
            } else {
                Rgb([240, 160, 0])
            }
        });
        assert_eq!(rarity(&wrap), 1);
    }

    fn fixture_catalog() -> EnemyThreatCatalog {
        let fixture = crate::preferences::locale_tests::Fixture::new();
        fixture.dataset("zh-CN", "1.0", true);
        let root = fixture.0.join("versions/1.0");
        let cards = json!([
            {"id":1,"name":"Alpha","rarity":1,"stats":{"games":800,"winRate":0.63}},
            {"id":2,"name":"Beta","rarity":1,"stats":{"games":800,"winRate":0.55}},
            {"id":3,"name":"Gamma","rarity":1,"stats":{"games":800,"winRate":0.52}}
        ]);
        std::fs::write(
            root.join("augments.json"),
            json!({"dataVersion":"1.0","data":cards}).to_string(),
        )
        .unwrap();
        std::fs::write(root.join("champion-shards/fixture.json"),json!({
            "dataVersion":"1.0","champions":{"1":{
                "champion":{"id":1,"alias":"Hero","stats":{"winRate":0.5}},
                "augments":cards,
                "aramkitReference":{"augmentCombinations":[{"augmentIds":[1,3],"sampleCount":700,"winRate":0.72}]}
            }}
        }).to_string()).unwrap();
        let data = fuze_data::prepare(
            &fixture.config().roots,
            Locale::ZhCn,
            fuze_data::Scope::Full,
        )
        .unwrap();
        EnemyThreatCatalog::from_prepared(&data)
    }

    #[test]
    fn cached_confirmations_survive_rescan_but_shared_art_never_completes_combo() {
        let catalog = fixture_catalog();
        let mut cache = SlotCache::default();
        let mut frame = RgbImage::from_pixel(1280, 720, Rgb([10, 20, 30]));
        let paint = |frame: &mut RgbImage, slot, color| {
            let (x, y, size) = slot_rect(ui_viewport_16_9(1280, 720), Team::Order, 0, slot);
            image::imageops::replace(
                frame,
                &RgbImage::from_pixel(size, size, Rgb(color)),
                x.into(),
                y.into(),
            );
        };
        paint(&mut frame, 0, [250, 160, 0]);
        paint(&mut frame, 3, [200, 110, 0]);
        let mut calls = 0;
        let first = cache.evaluate(&frame, Team::Order, &[player(7)], &catalog, |_| {
            calls += 1;
            Some(if calls == 1 {
                EncoderOutcome::SharedGroup {
                    candidate_ids: vec![1, 2],
                    cosine: 0.9,
                    margin: 0.2,
                }
            } else {
                EncoderOutcome::Unique {
                    augment_id: 3,
                    cosine: 0.9,
                    margin: 0.2,
                }
            })
        });
        assert_eq!(calls, 2);
        assert_eq!(first.counts["Hero"], (2, 1));
        assert_eq!(first.alerts.len(), 1);
        assert_eq!(first.alerts[0].confidence, ThreatConfidence::SuspectedGroup);
        paint(&mut frame, 0, [220, 140, 0]);
        let second = cache.evaluate(&frame, Team::Order, &[player(7)], &catalog, |_| {
            calls += 1;
            Some(EncoderOutcome::Unique {
                augment_id: 1,
                cosine: 0.9,
                margin: 0.2,
            })
        });
        assert_eq!(calls, 3);
        assert_eq!(second.counts["Hero"], (2, 2));
        assert_eq!(second.alerts.len(), 2);
        assert_eq!(second.alerts[1].kind, ThreatKind::Combo);
        let same = cache.evaluate(&frame, Team::Order, &[player(7)], &catalog, |_| {
            panic!("unchanged icon")
        });
        assert_eq!(second.alerts, same.alerts);
        paint(&mut frame, 3, [10, 20, 30]);
        let empty = cache.evaluate(&frame, Team::Order, &[player(7)], &catalog, |_| {
            panic!("empty icon")
        });
        assert_eq!(empty.alerts.len(), 1);
        assert_eq!(empty.counts["Hero"], (2, 1));
    }

    #[test]
    fn idle_and_stale_sessions_cannot_start_capture_or_publish_late_results() {
        let mut scanner = Scanner::default();
        assert!(!scanner.holding() && scanner.worker.is_none());
        let monitor = Monitor::review();
        let job = Job {
            monitor: monitor.control(),
            revision: 9,
            hwnd: 0,
            team: Team::Order,
            players: vec![player(7)],
            locale: Locale::ZhCn,
        };
        assert!(!job.current());
        let mut worker = Worker::start(vec![]).unwrap();
        worker.tx.try_send(job).unwrap();
        worker.busy = true;
        scanner.worker = Some(worker);
        let deadline = Instant::now() + Duration::from_secs(3);
        while scanner.worker.as_ref().unwrap().busy {
            assert!(scanner.receive().is_empty());
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(scanner.gate.last_scan.is_empty());

        // Simulate work finishing after its controller was suspended.
        let (tx, _jobs) = mpsc::sync_channel(1);
        let (results, rx) = mpsc::sync_channel(1);
        scanner.worker = Some(Worker { tx, rx, busy: true });
        drop(scanner);
        assert!(matches!(
            results.try_send(ScanResult::default()),
            Err(mpsc::TrySendError::Disconnected(_))
        ));
    }

    #[test]
    fn leaving_in_progress_clears_controller_alerts_without_live_reads() {
        use fuze_runtime::session::Phase;
        let fixture = crate::preferences::locale_tests::Fixture::new();
        let mut controller = crate::controller::Controller::new(fixture.config());
        let monitor = Monitor::review();
        let alert = fixture_catalog().evaluate_slot(1, &[1], None).unwrap();
        controller.enemy_threats = Arc::new(vec![alert]);
        monitor.review_publish(fuze_lcu::context::Context::idle(Phase::PostGame));
        controller.tick(&monitor).unwrap();
        assert!(controller.enemy_threats.is_empty());
    }

    #[test]
    fn alert_keys_publish_once_and_new_match_replaces_snapshot() {
        let mut history = AlertHistory::default();
        let mut out = Arc::default();
        let alert = fixture_catalog().evaluate_slot(1, &[1], None).unwrap();
        history.publish(Some(7), vec![alert.clone(), alert.clone()], &mut out);
        let snapshot = out.clone();
        history.publish(Some(7), vec![alert.clone()], &mut out);
        assert!(Arc::ptr_eq(&out, &snapshot));
        assert_eq!(out.len(), 1);
        history.publish(Some(8), vec![], &mut out);
        assert!(out.is_empty());
        assert_eq!(snapshot.len(), 1);
        history.publish(Some(8), vec![alert], &mut out);
        assert_eq!(out.len(), 1);
    }
}
