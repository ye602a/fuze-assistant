//! Own-window lifecycle driven by verified host state. No discovery, capture or LCU requests here.
use crate::{champion_bridge, direct::HostOverlay, lifecycle::hwnd, ChampionWindow};
use fuze_lcu::reconnect::State;
use fuze_runtime::session::Phase;
use fuze_worker_host::{champ_select::View, desktop::Status, window_memory::Memory};
use slint::{
    winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor},
    ComponentHandle,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
pub struct Panel {
    pub ui: ChampionWindow,
    details: champion_bridge::Binding,
    dismissed: Rc<Cell<bool>>,
    user_dragged: Rc<Cell<bool>>,
    initial: bool,
    topmost: Option<bool>,
    last_dock: Option<crate::champ_crown::DockPlacement>,
    previous: Option<View>,
    memory: Rc<RefCell<Memory>>,
    _debounce: Rc<slint::Timer>,
}
impl Panel {
    fn new(
        roots: &[fuze_data::Root],
        side: bool,
        offline: bool,
        store: std::sync::Arc<fuze_worker_host::stage_reference::Store>,
    ) -> Result<Self, &'static str> {
        let ui = ChampionWindow::new().map_err(|_| "champion-window")?;
        ui.set_side_mode(side);
        ui.set_offline(offline);
        ui.set_inspected_id(0);
        let details = champion_bridge::attach_shared(&ui, roots.to_vec(), store)?;
        let dismissed = Rc::new(Cell::new(false));
        let weak = ui.as_weak();
        let closed = dismissed.clone();
        ui.on_close_requested(move || {
            closed.set(true);
            if let Some(ui) = weak.upgrade() {
                ui.invoke_stage_reset();
                ui.invoke_player_action("cancel".into(), 0);
                crate::motion::refresh(ui.global::<crate::UiMotion>(), false);
                if let Some(h) = hwnd(ui.window()) {
                    unsafe {
                        ShowWindow(h, SW_HIDE);
                    }
                }
            }
        });
        let weak = ui.as_weak();
        ui.window().on_close_requested(move || {
            if let Some(ui) = weak.upgrade() {
                ui.invoke_close_requested();
            }
            slint::CloseRequestResponse::KeepWindowShown
        });
        let weak = ui.as_weak();
        let user_dragged = Rc::new(Cell::new(false));
        let dragged_flag = user_dragged.clone();
        ui.on_drag_window(move || {
            dragged_flag.set(true);
            if let Some(ui) = weak.upgrade() {
                ui.window().with_winit_window(|w| {
                    let _ = w.drag_window();
                });
            }
        });
        let memory = Rc::new(RefCell::new(Memory::new(
            if side { "slint-side" } else { "slint-champion" },
            offline,
        )));
        let debounce = Rc::new(slint::Timer::default());
        let timer = debounce.clone();
        let saved = memory.clone();
        let weak = ui.as_weak();
        let corners = RefCell::new(crate::window_style::Corners::for_window(ui.window(), true));
        ui.window().on_winit_window_event(move |_, event| {
            if matches!(
                event,
                WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }
            ) {
                if let Some(ui) = weak.upgrade() {
                    if let Some(handle) = hwnd(ui.window()) {
                        let mut style = corners.borrow_mut();
                        if let Some(style) = style.as_mut() {
                            style.resize(handle);
                        } else {
                            *style = Some(crate::window_style::Corners::new(handle, true));
                        }
                    }
                }
            }
            if let WindowEvent::Focused(focused) = event {
                if let Some(ui) = weak.upgrade() {
                    crate::motion::refresh(ui.global::<crate::UiMotion>(), *focused);
                }
            }
            if matches!(event, WindowEvent::Occluded(true)) {
                if let Some(ui) = weak.upgrade() {
                    crate::motion::refresh(ui.global::<crate::UiMotion>(), false);
                }
            }
            if matches!(
                event,
                WindowEvent::Moved(_)
                    | WindowEvent::Resized(_)
                    | WindowEvent::ScaleFactorChanged { .. }
            ) {
                let saved = saved.clone();
                let weak = weak.clone();
                timer.start(
                    slint::TimerMode::SingleShot,
                    Duration::from_millis(500),
                    move || {
                        if let Some(ui) = weak.upgrade() {
                            if let Some(h) = hwnd(ui.window()) {
                                unsafe {
                                    saved.borrow_mut().remember(h);
                                }
                            }
                        }
                    },
                );
            }
            EventResult::Propagate
        });
        Ok(Self {
            ui,
            details,
            dismissed,
            user_dragged,
            initial: true,
            topmost: None,
            last_dock: None,
            previous: None,
            memory,
            _debounce: debounce,
        })
    }
    fn hide_now(&mut self) {
        self.last_dock = None;
        if let Some(h) = hwnd(self.ui.window()) {
            unsafe {
                if IsWindowVisible(h) != 0 {
                    ShowWindow(h, SW_HIDE);
                }
            }
        }
    }
    /// Returns `true` if the wing is currently visible (or allowed to stay visible), `false` if
    /// auto-collapsed due to insufficient side space on constrained/high-DPI monitors.
    fn sync_dock(&mut self, topmost: bool, visible: bool, allow_overlap: bool) -> bool {
        if !visible || self.dismissed.get() {
            return false;
        }
        unsafe {
            // Always verify League Client foreground status first (even when manually dragged!)
            // so Alt+Tab never leaves a topmost wing floating over other applications.
            let Some(vp) = crate::champ_crown::active_client_viewport() else {
                self.hide_now();
                return false;
            };
            if !vp.foreground_ok {
                self.hide_now();
                return false;
            }
            let work = crate::champ_crown::monitor_work_area_for(vp.rect);
            let scale = self.ui.window().scale_factor().max(1.);
            let (want_w, min_w) = crate::champ_crown::unified_dock_widths(scale);
            let dock = crate::champ_crown::dock_rect_for_client(vp.rect, work, want_w, min_w);
            if !dock.fits_outside && !allow_overlap && !self.user_dragged.get() {
                // Constrained/high-DPI display: keep wing collapsed into slim ear tab rather than
                // covering in-place ally badges or `[抢]` buttons; user can click ear tab anytime.
                self.hide_now();
                return false;
            }
            if self.initial {
                self.ui.set_scroll_y(0.);
                if self.ui.show().is_err() {
                    return false;
                }
                self.initial = false;
            }
            let Some(h) = hwnd(self.ui.window()) else {
                return false;
            };
            if self.user_dragged.get() {
                if self.topmost != Some(topmost) {
                    SetWindowPos(
                        h,
                        if topmost {
                            HWND_TOPMOST
                        } else {
                            HWND_NOTOPMOST
                        },
                        0,
                        0,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                    );
                    self.topmost = Some(topmost);
                }
                if IsWindowVisible(h) == 0 {
                    ShowWindow(h, SW_SHOWNOACTIVATE);
                }
                return true;
            }
            if self.last_dock != Some(dock)
                || self.topmost != Some(topmost)
                || IsWindowVisible(h) == 0
            {
                SetWindowPos(
                    h,
                    if topmost {
                        HWND_TOPMOST
                    } else {
                        HWND_NOTOPMOST
                    },
                    dock.x,
                    dock.y,
                    dock.width,
                    dock.height,
                    SWP_NOACTIVATE,
                );
                self.topmost = Some(topmost);
                self.last_dock = Some(dock);
                if IsWindowVisible(h) == 0 {
                    ShowWindow(h, SW_SHOWNOACTIVATE);
                }
            }
            true
        }
    }
    fn update(
        &mut self,
        view: Option<&View>,
        topmost: bool,
        visible: bool,
    ) -> Result<(), &'static str> {
        if view.is_none() {
            crate::motion::refresh(self.ui.global::<crate::UiMotion>(), false);
            if self.previous.take().is_some() {
                self.details.selection(&self.ui, None);
            }
            self.dismissed.set(false);
            if let Some(h) = hwnd(self.ui.window()) {
                unsafe {
                    ShowWindow(h, SW_HIDE);
                }
            }
            return Ok(());
        }
        if self.previous.as_ref() != view {
            self.details.selection(&self.ui, view);
            self.previous = view.cloned();
        }
        if self.dismissed.get() || !visible {
            return Ok(());
        }
        // In docked-wing mode, sync_dock() exclusively owns foreground gating, positioning,
        // and showing so the wing never flashes over other apps (e.g. Chrome) or at old coords.
        if self.ui.get_docked_wing() {
            return Ok(());
        }
        if self.initial {
            // Host entry sets with_active(false) for initial creation. Later shows use Win32
            // SW_SHOWNOACTIVATE directly: Winit repeat set_visible(true) can steal focus.
            self.ui.set_scroll_y(0.);
            self.ui.show().map_err(|_| "champion-window")?;
            if let Some(h) = hwnd(self.ui.window()) {
                unsafe {
                    if !self.ui.get_docked_wing() {
                        self.memory.borrow().restore(h);
                    }
                    if !self.ui.get_side_mode() && !self.ui.get_docked_wing() {
                        // Fit cleanly inside the monitor's logical work area (never overflow 720p/150% DPI laptops).
                        let scale = self.ui.window().scale_factor().max(1.);
                        let mut monitor: windows_sys::Win32::Graphics::Gdi::MONITORINFO =
                            std::mem::zeroed();
                        monitor.cbSize = std::mem::size_of::<
                            windows_sys::Win32::Graphics::Gdi::MONITORINFO,
                        >() as u32;
                        let max_h = if windows_sys::Win32::Graphics::Gdi::GetMonitorInfoW(
                            windows_sys::Win32::Graphics::Gdi::MonitorFromWindow(
                                h,
                                windows_sys::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST,
                            ),
                            &mut monitor,
                        ) != 0
                        {
                            let work_h =
                                (monitor.rcWork.bottom - monitor.rcWork.top).max(420) as f32;
                            (work_h / scale - 24.).clamp(420., 800.)
                        } else {
                            760.
                        };
                        let size = self.ui.window().size().to_logical(scale);
                        self.ui
                            .window()
                            .set_size(slint::LogicalSize::new(size.width, max_h));
                        self.memory.borrow().recover(h);
                    }
                }
            }
            self.initial = false;
        }
        if let Some(h) = hwnd(self.ui.window()) {
            unsafe {
                if self.topmost != Some(topmost) {
                    SetWindowPos(
                        h,
                        if topmost {
                            HWND_TOPMOST
                        } else {
                            HWND_NOTOPMOST
                        },
                        0,
                        0,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                    );
                    self.topmost = Some(topmost);
                }
                if IsWindowVisible(h) == 0 {
                    self.ui.set_scroll_y(0.);
                    ShowWindow(h, SW_SHOWNOACTIVATE);
                }
            }
        }
        Ok(())
    }
}
impl Drop for Panel {
    fn drop(&mut self) {
        self._debounce.stop();
        if let Some(h) = hwnd(self.ui.window()) {
            unsafe {
                self.memory.borrow_mut().remember(h);
            }
        }
        let _ = self.ui.hide();
    }
}
const LOCK_CONFIRM_MS: u64 = 700;

/// Prevents the docked left wing from flashing during 2-pick / 3-pick hover swipes:
/// - While no hero is locked (`local_id == 0`), auto-open stays suppressed.
/// - After observing an unselected / subset-pick phase, a non-zero `local_id` must remain
///   unchanged for `LOCK_CONFIRM_MS` before auto-opening the wing, while keeping the
///   in-place Choice Crowns steady across brief hover previews.
/// - Once confirmed locked, subsequent bench swaps update immediately with 0ms delay.
#[derive(Default)]
struct LockGate {
    confirmed: bool,
    saw_choosing: bool,
    candidate: Option<(u32, Instant)>,
    cached_choices: Option<Vec<fuze_worker_host::champ_select::Hero>>,
}

impl LockGate {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn observe(&mut self, view: &View, now: Instant) {
        let local_id = view
            .local_slot
            .and_then(|slot| view.team.get(slot))
            .map(|h| h.id)
            .unwrap_or(0);
        if let Some(choices) = view
            .choices
            .as_ref()
            .filter(|c| c.len() == 2 || c.len() == 3)
        {
            if !self.confirmed {
                self.cached_choices = Some(choices.clone());
            }
        }
        if local_id == 0 {
            self.saw_choosing = true;
            self.confirmed = false;
            self.candidate = None;
            return;
        }
        if self.confirmed {
            self.candidate = None;
            self.cached_choices = None;
            return;
        }
        if !self.saw_choosing && view.choices.is_none() {
            // Reconnected mid-ChampSelect or non-subset mode with an already-locked champion.
            self.confirmed = true;
            self.candidate = None;
            self.cached_choices = None;
            return;
        }
        match self.candidate {
            Some((prev_id, since)) if prev_id == local_id => {
                if now.saturating_duration_since(since) >= Duration::from_millis(LOCK_CONFIRM_MS) {
                    self.confirmed = true;
                    self.candidate = None;
                    self.cached_choices = None;
                }
            }
            _ => {
                self.candidate = Some((local_id, now));
            }
        }
    }

    /// Tick-driven confirmation so the wing opens smoothly once `LOCK_CONFIRM_MS` elapses
    /// even if the League Client emits no further session events after lock-in.
    fn tick(&mut self, now: Instant) -> bool {
        if !self.confirmed {
            if let Some((_, since)) = self.candidate {
                if now.saturating_duration_since(since) >= Duration::from_millis(LOCK_CONFIRM_MS) {
                    self.confirmed = true;
                    self.candidate = None;
                    self.cached_choices = None;
                    return true;
                }
            }
        }
        false
    }

    fn should_auto_show_wing(&self) -> bool {
        self.confirmed
    }

    fn pinned_choices(&self) -> Option<&[fuze_worker_host::champ_select::Hero]> {
        if !self.confirmed {
            self.cached_choices.as_deref()
        } else {
            None
        }
    }
}

pub struct Manager {
    pub combo_diagnostics: Option<fuze_worker_host::augment_combos::Diagnostics>,
    stages: crate::stage_cards::Reference,
    roots: Vec<fuze_data::Root>,
    offline: bool,
    visible: bool,
    manual_side: bool,
    docked_active: bool,
    docked_topmost: bool,
    wing_visible: bool,
    wing_manual_open: Option<bool>,
    lock_gate: LockGate,
    last_pushed_comp: Option<(String, bool)>,
    last_champ_view: Option<View>,
    last_locked: Option<View>,
    champ_crown: Option<crate::champ_crown::ChampCrownOverlay>,
    pub sample_champion: Option<Panel>,
    pub sample_cards: Option<HostOverlay>,
    pub champion: Option<Panel>,
    pub side: Option<Panel>,
    pub cards: Option<HostOverlay>,
    threat_banner: Option<crate::direct::ThreatBannerOverlay>,
}
impl Manager {
    fn current_comp_advice(&self) -> Option<(String, bool)> {
        let panel = self.champion.as_ref()?;
        let text = panel.ui.get_comp_advice().to_string();
        (!text.trim().is_empty()).then(|| (text, panel.ui.get_comp_warning()))
    }

    pub fn threat_diagnostics(&self, status: &mut Status) {
        if let Some(banner) = &self.threat_banner {
            banner.diagnostics(
                status.pipeline.threat_game,
                &mut status.pipeline.threat_diagnostics,
            );
        }
    }

    pub fn threat_banner_active(&self) -> bool {
        self.threat_banner
            .as_ref()
            .is_some_and(|banner| banner.is_active())
    }

    pub fn tick_threat_banner(&mut self) -> bool {
        if let Some(banner) = self.threat_banner.as_mut() {
            banner.tick();
            banner.is_active()
        } else {
            false
        }
    }

    pub fn placement(&mut self) -> Result<(), &'static str> {
        if self.cards.as_mut().is_some_and(|cards| !cards.placement()) {
            return Err("overlay-position-memory");
        }
        if let Some(banner) = self.threat_banner.as_mut() {
            banner.tick();
        }
        let now = Instant::now();
        if self.docked_active && self.lock_gate.tick(now) && self.wing_manual_open.is_none() {
            self.wing_visible = true;
            if let Some(view) = self.last_champ_view.clone() {
                if let Some(hero) = view
                    .local_slot
                    .and_then(|slot| view.team.get(slot))
                    .filter(|h| h.id > 0)
                {
                    self.last_locked = Some(View {
                        team: vec![hero.clone()],
                        local_slot: Some(0),
                        bench: Vec::new(),
                        bench_slots: Vec::new(),
                        choices: None,
                        version: view.version.clone(),
                    });
                }
                let visible = self.visible;
                let topmost = self.docked_topmost;
                let shown = if let Ok(panel) = self.panel(false) {
                    panel.ui.set_docked_wing(true);
                    panel.ui.set_loading_mode(false);
                    let _ = panel.update(Some(&view), topmost, visible);
                    panel.sync_dock(topmost, visible, false)
                } else {
                    false
                };
                let comp = self.current_comp_advice();
                self.last_pushed_comp = comp.clone();
                if let Some(crown) = self.champ_crown.as_mut() {
                    crown.update(Some(&view), !shown, None, comp);
                }
            }
        }
        if let Some(crown) = self.champ_crown.as_mut() {
            crown.tick();
            if crown.take_expand_request() {
                self.wing_manual_open = Some(true);
                self.wing_visible = true;
                if let Some(view) = self.last_champ_view.clone() {
                    let visible = self.visible;
                    let topmost = self.docked_topmost;
                    if let Ok(panel) = self.panel(false) {
                        panel.dismissed.set(false);
                        panel.user_dragged.set(false);
                        panel.ui.set_docked_wing(true);
                        panel.ui.set_loading_mode(false);
                        let _ = panel.update(Some(&view), topmost, visible);
                        panel.sync_dock(topmost, visible, true);
                    }
                    let comp = self.current_comp_advice();
                    self.last_pushed_comp = comp.clone();
                    let pinned = self.lock_gate.pinned_choices();
                    if let Some(c) = self.champ_crown.as_mut() {
                        c.update(Some(&view), false, pinned, comp);
                    }
                }
            }
        }
        if self.docked_active {
            let dismissed = self.champion.as_ref().is_some_and(|p| p.dismissed.get());
            let comp = self.current_comp_advice();
            let comp_changed = comp != self.last_pushed_comp;
            if dismissed && self.wing_manual_open != Some(false) {
                self.wing_manual_open = Some(false);
                self.wing_visible = false;
                self.last_pushed_comp = comp.clone();
                let pinned = self.lock_gate.pinned_choices();
                if let Some(crown) = self.champ_crown.as_mut() {
                    crown.update(self.last_champ_view.as_ref(), true, pinned, comp);
                }
            } else if !dismissed && self.wing_visible {
                let topmost = self.docked_topmost;
                let visible = self.visible;
                let allow_overlap = self.wing_manual_open == Some(true);
                let shown = if let Some(panel) = self.champion.as_mut() {
                    if panel.ui.get_docked_wing() {
                        panel.sync_dock(topmost, visible, allow_overlap)
                    } else {
                        true
                    }
                } else {
                    false
                };
                if comp_changed || !shown {
                    self.last_pushed_comp = comp.clone();
                    let pinned = self.lock_gate.pinned_choices();
                    if let Some(crown) = self.champ_crown.as_mut() {
                        crown.update(self.last_champ_view.as_ref(), !shown, pinned, comp);
                    }
                }
            } else if comp_changed {
                self.last_pushed_comp = comp.clone();
                let pinned = self.lock_gate.pinned_choices();
                if let Some(crown) = self.champ_crown.as_mut() {
                    crown.update(self.last_champ_view.as_ref(), true, pinned, comp);
                }
            }
        }
        Ok(())
    }
    pub fn new(roots: Vec<fuze_data::Root>, offline: bool, visible: bool) -> Self {
        let stages = crate::stage_cards::Reference::with_roots(offline, roots.clone());
        // Construct the hidden component now so local detail preparation starts in the
        // background before champ select. It is shown only by the existing phase gate.
        let champion = Panel::new(&roots, false, offline, stages.store.clone()).ok();
        Self {
            combo_diagnostics: None,
            stages,
            roots,
            offline,
            visible,
            manual_side: false,
            docked_active: false,
            docked_topmost: true,
            wing_visible: false,
            wing_manual_open: None,
            lock_gate: LockGate::default(),
            last_pushed_comp: None,
            last_champ_view: None,
            last_locked: None,
            champ_crown: None,
            sample_champion: None,
            sample_cards: None,
            champion,
            side: None,
            cards: None,
            threat_banner: None,
        }
    }
    fn panel(&mut self, side: bool) -> Result<&mut Panel, &'static str> {
        let target = if side {
            &mut self.side
        } else {
            &mut self.champion
        };
        if target.is_none() {
            *target = Some(Panel::new(
                &self.roots,
                side,
                self.offline,
                self.stages.store.clone(),
            )?);
        }
        Ok(target.as_mut().unwrap())
    }
    pub fn preview(&mut self, view: Option<&View>) -> Result<(), &'static str> {
        let fallback;
        let view = if let Some(view) = view {
            view
        } else {
            fallback = fuze_worker_host::champ_select::Catalog::load(
                &self.roots,
                fuze_data::Locale::ZhCn,
            )?
            .playing(4);
            &fallback
        };
        // Separate read-only public-data window; never reuse or replace the actual
        // selection context, save its placement, or enable client writes in a preview.
        if self.sample_champion.is_none() {
            self.sample_champion = Some(Panel::new(
                &self.roots,
                false,
                true,
                std::sync::Arc::new(Default::default()),
            )?);
        }
        let p = self.sample_champion.as_mut().unwrap();
        p.dismissed.set(false);
        p.update(Some(view), true, self.visible)
    }
    pub fn preview_cards(&mut self) -> Result<(), &'static str> {
        use fuze_contract::{ActualStage, Slot, Snapshot};
        let prepared = fuze_data::prepare(
            &self.roots,
            fuze_data::Locale::ZhCn,
            fuze_data::Scope::Detail(4),
        )?;
        let cards = prepared.champion_detail(4)?.augments;
        if cards.len() < 3 {
            return Err("preview-data-unavailable");
        }
        let slots =
            fuze_contract::CardSlots::from_fn(fuze_contract::Layout::Three, |i| Slot::Known {
                id: cards[i].id,
                name: cards[i].name.clone(),
                confidence: 1.,
            });
        let recommendations = prepared.recommendations(4)?;
        let history = std::sync::Arc::new(fuze_data::decision_evidence::HistoryContext::new(
            prepared.identity(),
            4,
            prepared.hero_reference(4)?,
            &recommendations,
        ));
        let mut publisher = fuze_worker_host::overlay_frame::Publisher::new(
            cards,
            recommendations
                .into_iter()
                .filter_map(|(id, r)| r.score.map(|s| (id, s)))
                .collect(),
        )
        .with_history(Some(history));
        publisher.publish(
            Snapshot {
                schema_version: 1,
                generation: 1,
                sequence: 1,
                dataset_version: prepared.identity(),
                selection_confirmed: false,
                actual_stage: ActualStage::Unknown,
                slots,
            },
            true,
            false,
            None,
        );
        let mut overlay = if self.visible {
            HostOverlay::new_crown(true)
        } else {
            HostOverlay::new(true)
        }
        .map_err(|_| "overlay-window")?;
        let frame = publisher.current().ok_or("preview-data-unavailable")?;
        overlay
            .preview(frame.clone(), self.visible)
            .map_err(|_| "overlay-window")?;
        overlay
            .reference(crate::stage_cards::Reference::preview(&frame, 4))
            .map_err(|_| "overlay-window")?;
        self.sample_cards = Some(overlay);
        Ok(())
    }
    pub fn reference(&mut self, status: &Status) -> Result<(), &'static str> {
        if status.mode != 1
            || !matches!(status.connection, Some(State::Connected(Phase::InProgress)))
        {
            return Err("reference-unavailable");
        }
        let view = status.playing.as_ref().ok_or("reference-unavailable")?;
        self.manual_side = true;
        let visible = self.visible;
        let panel = self.panel(true)?;
        panel.dismissed.set(false);
        panel.update(Some(view), true, visible)
    }
    pub fn update(&mut self, status: &Status) -> Result<(), &'static str> {
        self.stages.update(status);
        self.combo_diagnostics = Some(self.stages.diagnostics());
        let active = status.mode == 1;
        let phase = match status.connection {
            Some(State::Connected(p)) => p,
            _ => Phase::Disconnected,
        };
        let choose = (active && phase == Phase::ChampSelect && status.preferences.champ_select)
            .then_some(status.selection.as_ref())
            .flatten();
        if let Some(view) = choose {
            if self.offline {
                if let Some(hero) = view
                    .local_slot
                    .and_then(|slot| view.team.get(slot))
                    .filter(|h| h.id > 0)
                {
                    self.last_locked = Some(View {
                        team: vec![hero.clone()],
                        local_slot: Some(0),
                        bench: Vec::new(),
                        bench_slots: Vec::new(),
                        choices: None,
                        version: view.version.clone(),
                    });
                }
            }
        } else if !active || !matches!(phase, Phase::ChampSelect | Phase::Loading) {
            self.last_locked = None;
        }
        let loading_fallback = (active
            && phase == Phase::Loading
            && status.preferences.champ_select
            && choose.is_none()
            && status.playing.is_none())
        .then(|| self.last_locked.clone())
        .flatten();
        let loading_prep = (active && phase == Phase::Loading && status.preferences.champ_select)
            .then(|| status.playing.as_ref().or(loading_fallback.as_ref()))
            .flatten();
        let champion_view = choose.or(loading_prep);
        let is_loading_view = choose.is_none() && loading_prep.is_some();
        if !active || phase != Phase::InProgress {
            self.manual_side = false;
        }
        let side = (active
            && phase == Phase::InProgress
            && (status.preferences.augment_side_panel || self.manual_side))
            .then_some(status.playing.as_ref())
            .flatten();
        // Live game surfaces always supersede previews, including after reconnect.
        if active
            && matches!(
                phase,
                Phase::ChampSelect | Phase::Loading | Phase::InProgress
            )
        {
            self.sample_champion = None;
            self.sample_cards = None;
        }
        let live_champ_select = !self.offline && choose.is_some();
        self.docked_active = live_champ_select;
        self.docked_topmost = status.preferences.champ_topmost;
        if live_champ_select {
            let view = choose.unwrap();
            self.last_champ_view = Some(view.clone());
            self.lock_gate.observe(view, Instant::now());
            // Only cache a confirmed locked champion as Loading fallback (never an unconfirmed hover).
            if self.lock_gate.should_auto_show_wing() {
                if let Some(hero) = view
                    .local_slot
                    .and_then(|slot| view.team.get(slot))
                    .filter(|h| h.id > 0)
                {
                    self.last_locked = Some(View {
                        team: vec![hero.clone()],
                        local_slot: Some(0),
                        bench: Vec::new(),
                        bench_slots: Vec::new(),
                        choices: None,
                        version: view.version.clone(),
                    });
                }
            } else {
                self.last_locked = None;
            }
            if self.champ_crown.is_none() {
                self.champ_crown = crate::champ_crown::ChampCrownOverlay::new().ok();
            }
            if let Some(crown) = self.champ_crown.as_mut() {
                if crown.take_expand_request() {
                    self.wing_manual_open = Some(true);
                    if let Some(p) = self.champion.as_mut() {
                        p.dismissed.set(false);
                    }
                }
            }
            let wing_should_show = match self.wing_manual_open {
                Some(v) => v,
                None => self.lock_gate.should_auto_show_wing(),
            };
            self.wing_visible = wing_should_show;
            let allow_overlap = self.wing_manual_open == Some(true);
            let visible = self.visible;
            let panel = self.panel(false)?;
            panel.ui.set_loading_mode(false);
            panel.ui.set_docked_wing(true);
            panel
                .details
                .options(&panel.ui, status.preferences.icon_downloads);
            let shown = if wing_should_show {
                panel.update(Some(view), status.preferences.champ_topmost, visible)?;
                panel.sync_dock(status.preferences.champ_topmost, visible, allow_overlap)
            } else {
                // Keep details preloaded in background while hiding the wing during 2/3-pick.
                if panel.previous.as_ref() != Some(view) {
                    panel.details.selection(&panel.ui, Some(view));
                    panel.previous = Some(view.clone());
                }
                panel.hide_now();
                false
            };
            panel
                .details
                .automatic(&panel.ui, active && status.preferences.auto_item_sets);
            // Update client-anchored overlay AFTER panel.details.selection so comp diagnosis is fresh.
            let comp = self.current_comp_advice();
            self.last_pushed_comp = comp.clone();
            let pinned_choices = self.lock_gate.pinned_choices();
            if let Some(crown) = self.champ_crown.as_mut() {
                crown.update(Some(view), !shown, pinned_choices, comp);
            }
        } else {
            self.wing_visible = false;
            self.wing_manual_open = None;
            self.lock_gate.reset();
            self.last_pushed_comp = None;
            self.last_champ_view = None;
            if let Some(crown) = self.champ_crown.as_mut() {
                crown.hide();
            }
            if champion_view.is_some() || self.champion.is_some() {
                let visible = self.visible;
                let panel = self.panel(false)?;
                panel.user_dragged.set(false);
                panel.last_dock = None;
                panel.ui.set_docked_wing(false);
                panel.ui.set_loading_mode(is_loading_view);
                panel
                    .details
                    .options(&panel.ui, status.preferences.icon_downloads);
                panel.update(champion_view, status.preferences.champ_topmost, visible)?;
                panel.details.automatic(
                    &panel.ui,
                    choose.is_some() && active && status.preferences.auto_item_sets,
                );
            }
        }
        if side.is_some() || self.side.is_some() {
            let visible = self.visible;
            let panel = self.panel(true)?;
            panel
                .details
                .options(&panel.ui, status.preferences.icon_downloads);
            panel.update(side, true, visible)?;
            panel.details.set_owned(&panel.ui, &status.pipeline.picked);
            panel.details.set_enemies(&panel.ui, &status.enemies);
        }
        let allow_threat_banner = active
            && phase == Phase::InProgress
            && status.preferences.enemy_threat_alerts
            && self.visible;
        if allow_threat_banner && !status.enemy_threats.is_empty() && self.threat_banner.is_none() {
            // Isolate ThreatBanner creation so a transient overlay error never blocks the primary augment crown.
            self.threat_banner = crate::direct::ThreatBannerOverlay::new(self.offline).ok();
        }
        if let Some(banner) = self.threat_banner.as_mut() {
            if !active || phase != Phase::InProgress {
                banner.clear();
            } else {
                banner.sync(
                    &status.enemy_threats,
                    status.local_team,
                    allow_threat_banner,
                    status.pipeline.threat_hwnd,
                    status.pipeline.threat_game,
                );
            }
        }
        // Prewarm the Direct2D overlay during Loading so the first in-game augment
        // frame paints immediately without cold COM/D2D/DWrite/HWND creation latency.
        if active
            && matches!(phase, Phase::Loading | Phase::InProgress)
            && status.preferences.augment_overlay
            && self.cards.is_none()
        {
            self.cards = Some(
                if self.offline {
                    HostOverlay::new(true)
                } else {
                    HostOverlay::new_crown(false)
                }
                .map_err(|_| "overlay-window")?,
            );
        }
        let frame = (active && phase == Phase::InProgress && status.preferences.augment_overlay)
            .then_some(status.pipeline.overlay.clone())
            .flatten();
        if frame.is_some() && self.cards.is_none() {
            self.cards = Some(
                if self.offline {
                    HostOverlay::new(true)
                } else {
                    HostOverlay::new_crown(false)
                }
                .map_err(|_| "overlay-window")?,
            );
        }
        if let Some(cards) = self.cards.as_mut() {
            cards.options(status.preferences.icon_downloads);
            cards
                .update(frame, self.visible)
                .map_err(|_| "overlay-window")?;
            let Some(accepted) = cards.accepted_frame() else {
                return Ok(());
            };
            let reference = self.stages.cards(&accepted);
            let matched = reference
                .current_combos
                .iter()
                .filter(|current| **current)
                .count() as u8;
            cards.reference(reference).map_err(|_| "overlay-window")?;
            if let Some(d) = &mut self.combo_diagnostics {
                d.matched = matched;
                d.delivered = matched > 0 && cards.is_visible();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fuze_worker_host::champ_select::Hero;

    fn hero(id: u32) -> Hero {
        Hero {
            id,
            name: format!("Hero{id}"),
            title: format!("Title{id}"),
            icon: String::new(),
            win: Some(0.52),
            pick: Some(0.05),
            games: Some(1000),
            tier: Some(2),
        }
    }

    fn view(local_id: u32, choices: Option<Vec<Hero>>) -> View {
        View {
            team: vec![hero(local_id)],
            local_slot: Some(0),
            bench: Vec::new(),
            bench_slots: Vec::new(),
            choices,
            version: "16.24".into(),
        }
    }

    #[test]
    fn lock_gate_suppresses_wing_on_unselected_and_rapid_hover_swipes() {
        let mut gate = LockGate::default();
        let t0 = Instant::now();
        let pair = vec![hero(245), hero(33)];

        // Unselected 2-pick entry: wing stays hidden, choices are cached
        gate.observe(&view(0, Some(pair.clone())), t0);
        assert!(!gate.should_auto_show_wing());
        assert_eq!(gate.pinned_choices().map(|c| c.len()), Some(2));

        // Rapid left-right hover swipes (0 -> 245 -> 0 -> 33 -> 245) under 700ms
        gate.observe(&view(245, None), t0 + Duration::from_millis(120));
        assert!(!gate.should_auto_show_wing());
        assert_eq!(gate.pinned_choices().map(|c| c.len()), Some(2));

        gate.observe(
            &view(0, Some(pair.clone())),
            t0 + Duration::from_millis(260),
        );
        assert!(!gate.should_auto_show_wing());

        gate.observe(&view(33, None), t0 + Duration::from_millis(420));
        assert!(!gate.should_auto_show_wing());
        assert_eq!(gate.pinned_choices().map(|c| c.len()), Some(2));

        // Switch hover to 245 resets confirmation timer
        gate.observe(&view(245, None), t0 + Duration::from_millis(620));
        assert!(!gate.should_auto_show_wing());
        assert!(!gate.tick(t0 + Duration::from_millis(1200)));
        assert!(!gate.should_auto_show_wing());

        // Stable lock on 245 for >= 700ms confirms via tick -> opens wing once & clears crowns
        assert!(gate.tick(t0 + Duration::from_millis(1350)));
        assert!(gate.should_auto_show_wing());
        assert!(gate.pinned_choices().is_none());

        // Post-lock bench swap updates immediately (0ms, stays open)
        gate.observe(&view(266, None), t0 + Duration::from_millis(1500));
        assert!(gate.should_auto_show_wing());
        assert!(gate.pinned_choices().is_none());

        // Leaving ChampSelect cleanly resets
        gate.reset();
        assert!(!gate.should_auto_show_wing());
    }

    #[test]
    fn lock_gate_opens_immediately_when_rejoining_already_locked_lobby() {
        let mut gate = LockGate::default();
        let t0 = Instant::now();
        gate.observe(&view(245, None), t0);
        assert!(gate.should_auto_show_wing());
        assert!(gate.pinned_choices().is_none());
    }
}
