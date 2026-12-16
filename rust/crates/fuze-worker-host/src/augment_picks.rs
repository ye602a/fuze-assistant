use fuze_capture::pick_pixels::{PickPixels, PickProbe};
use fuze_capture::target::ClientViewport;
use fuze_contract::{
    selection_pixels::Evidence, titles::pick_regions, wire::TitleKind, CardSlots, Slot,
};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};

pub(crate) mod hud;
mod native;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    #[default]
    None,
    IncompleteCards,
    StaleOffer,
    WindowUnavailable,
    Interrupted,
    HudUnavailable,
    HudTimeout,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Diagnostics {
    pub owned: u16,
    pub clicks: u16,
    pub cancelled: u16,
    pub reason: Reason,
    pub observer_failed: bool,
}

const FRESH_MS: u64 = 900;
const HUD_MS: u64 = 2500;
const PANDORAS_BOX: u32 = 12317;
/// Confirmed augments still known to be owned, not the history of all choices.
pub type Owned = Arc<Vec<(u32, String)>>;

struct Offer {
    cards: CardSlots<Option<(u32, String)>>,
    visual: Option<hud::Offer>,
    origin: (i32, i32),
    screen: (u32, u32),
    at: u64,
}
impl Offer {
    fn slot(&self, x: i32, y: i32) -> Option<usize> {
        let local_x = x.checked_sub(self.origin.0)?;
        let local_y = y.checked_sub(self.origin.1)?;
        pick_regions(self.screen.0, self.screen.1, self.cards.layout())
            .ok()?
            .iter()
            .enumerate()
            .find(|(i, r)| {
                self.cards[*i].is_some()
                    && local_x >= r.x as i32
                    && local_x < (r.x + r.width) as i32
                    && local_y >= r.y as i32
                    && local_y < (r.y + r.height) as i32
            })
            .map(|(i, _)| i)
    }
}
struct Press {
    offer: Arc<Offer>,
    slot: usize,
    at: u64,
}
struct Pending {
    press: Press,
    at: u64,
}
struct Passive {
    offer: Arc<Offer>,
    at: u64,
}
enum Check {
    Click(Arc<Pending>),
    Visual(Arc<Offer>),
}
impl Check {
    fn offer(&self) -> &Offer {
        match self {
            Self::Click(p) => &p.press.offer,
            Self::Visual(offer) => offer,
        }
    }
    fn matched_slot(&self, pixels: PickPixels<'_>) -> Option<usize> {
        let offer = self.offer();
        if offer.screen != pixels.screen {
            return None;
        }
        let visual = offer.visual.as_ref()?;
        match self {
            Self::Click(p) => {
                let slot = p.press.slot;
                let transforms = offer.cards[slot].as_ref()?.0 == PANDORAS_BOX;
                visual
                    .confirms(slot, transforms, pixels.hud)
                    .then_some(slot)
            }
            Self::Visual(_) => visual.confirm_any(&offer.cards, pixels.hud),
        }
    }
}
#[derive(Default)]
pub(crate) struct Tracker {
    diagnostics: Diagnostics,
    offer: Option<Arc<Offer>>,
    down: Option<Press>,
    pending: Option<Arc<Pending>>,
    passive: Option<Passive>,
    owned: Owned,
    hwnd: isize,
    invalidated_at: u64,
}
impl Tracker {
    fn lost_input(&mut self, at: u64) {
        if at > self.invalidated_at {
            self.unverified_input(at);
            self.invalidated_at = at;
        }
    }
    fn clear_offer(&mut self) {
        self.offer = None;
    }
    fn retire_offer(&mut self, at: u64) {
        if let Some(offer) = self.offer.take() {
            if self.pending.is_none()
                && self.down.is_none()
                && offer.visual.is_some()
                && at.saturating_sub(offer.at) <= HUD_MS
            {
                self.passive = Some(Passive { offer, at });
            }
        }
    }
    fn unverified_input(&mut self, at: u64) {
        // WindowFromPoint may see an overlay. Never use its coordinates, but
        // keep an independent HUD comparison if no click was in progress.
        if self.down.is_some() || self.pending.is_some() {
            self.cancel();
        } else {
            self.retire_offer(at);
        }
    }
    fn cancel(&mut self) {
        self.passive = None;
        let had_press = self.down.take().is_some();
        if self.pending.take().is_some() || had_press {
            self.interrupted(Reason::Interrupted);
        }
        self.clear_offer();
    }
    fn interrupted(&mut self, reason: Reason) {
        self.diagnostics.cancelled = self.diagnostics.cancelled.saturating_add(1);
        self.diagnostics.reason = reason;
    }
    #[cfg(test)]
    fn show(
        &mut self,
        slots: &CardSlots<Slot>,
        kind: TitleKind,
        screen: (u32, u32),
        at: u64,
        visual: Option<hud::Offer>,
    ) {
        self.show_at(slots, kind, (0, 0), screen, at, visual);
    }
    fn show_at(
        &mut self,
        slots: &CardSlots<Slot>,
        kind: TitleKind,
        origin: (i32, i32),
        screen: (u32, u32),
        at: u64,
        visual: Option<hud::Offer>,
    ) {
        // A reroll can be clicked while an older capture is still in the OCR worker.
        if self.invalidated_at != 0 && at <= self.invalidated_at {
            return;
        }
        // A reply captured before the panel closed cannot reopen that offer.
        if self.passive.as_ref().is_some_and(|p| at <= p.at) {
            return;
        }
        self.passive = None;
        if kind != TitleKind::Candidate {
            self.clear_offer();
            return;
        }
        let cards = slots.each_ref().map(|s| match s {
            Slot::Known { id, name, .. } if fuze_contract::skill_choice::get(*id).is_none() => {
                Some((*id, name.clone()))
            }
            _ => None,
        });
        // A missing unrelated title must not invalidate a known clicked slot.
        if cards.iter().all(Option::is_none)
            || cards.iter().enumerate().any(|(i, c)| {
                c.as_ref()
                    .is_some_and(|c| cards[..i].iter().flatten().any(|p| p.0 == c.0))
            })
        {
            self.clear_offer();
            self.diagnostics.reason = Reason::IncompleteCards;
            return;
        }
        self.offer = Some(Arc::new(Offer {
            cards,
            visual,
            origin,
            screen,
            at,
        }));
    }
    fn pointer(&mut self, down: bool, point: Option<(i32, i32)>, at: u64) {
        let Some((x, y)) = point else {
            self.unverified_input(at);
            self.invalidated_at = at;
            return;
        };
        if down {
            self.down = None;
            if let Some(offer) = &self.offer {
                if at.saturating_sub(offer.at) > FRESH_MS {
                    self.diagnostics.reason = Reason::StaleOffer;
                } else if let Some(slot) = offer.slot(x, y) {
                    // Freeze both the hit region and the visual baseline. The game
                    // may start hiding the card before the mouse-up reaches us.
                    self.down = Some(Press {
                        offer: offer.clone(),
                        slot,
                        at,
                    });
                    return;
                }
            }
        } else if let Some(press) = self.down.take() {
            if press.offer.slot(x, y) == Some(press.slot) && at.saturating_sub(press.at) <= FRESH_MS
            {
                self.diagnostics.clicks = self.diagnostics.clicks.saturating_add(1);
                if self.pending.take().is_some() {
                    self.interrupted(Reason::Interrupted);
                }
                let transforms = press.offer.cards[press.slot].as_ref().unwrap().0 == PANDORAS_BOX;
                if press
                    .offer
                    .visual
                    .as_ref()
                    .is_some_and(|v| v.can_follow(press.slot, transforms))
                {
                    self.passive = None;
                    self.pending = Some(Arc::new(Pending { press, at }));
                } else {
                    self.interrupted(Reason::HudUnavailable);
                }
            }
        }
        // A completed card click or a hide/reroll click retires the offer and
        // invalidates in-flight OCR. A later game click needs its own fresh offer.
        self.invalidated_at = at;
        self.clear_offer();
    }
    fn expire(&mut self, at: u64) {
        if self
            .passive
            .as_ref()
            .is_some_and(|p| at.saturating_sub(p.at) > HUD_MS)
        {
            self.passive = None;
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|p| at.saturating_sub(p.at) > HUD_MS)
        {
            self.pending = None;
            self.interrupted(Reason::HudTimeout);
        }
    }
    fn awaiting_hud(&self) -> bool {
        self.pending.is_some() || self.passive.is_some()
    }
    fn capture_at(&mut self, scheduled: Option<u64>, next_capture: u64, at: u64) -> Option<u64> {
        // Also expire on duplicate/timeout frames, which never reach frame().
        self.expire(at);
        scheduled.map(|at| {
            if self.awaiting_hud() {
                at.min(next_capture)
            } else {
                at
            }
        })
    }
    fn frame(&mut self, evidence: Option<Evidence>, at: u64) -> Option<Check> {
        self.expire(at);
        if evidence != Some(Evidence::Visible) && at > self.invalidated_at {
            self.retire_offer(at);
        }
        // A capture already in flight when the click arrived cannot confirm its result.
        if let Some(p) = &self.pending {
            return (at > p.at).then(|| Check::Click(p.clone()));
        }
        self.visual_offer(at).cloned().map(Check::Visual)
    }
    fn visual_offer(&self, at: u64) -> Option<&Arc<Offer>> {
        if self.pending.is_some() || self.down.is_some() || at <= self.invalidated_at {
            return None;
        }
        // Compare before OCR replaces the offer, including a chained Visible frame.
        let offer = if let Some(p) = &self.passive {
            &p.offer
        } else {
            self.offer
                .as_ref()
                .filter(|o| at.saturating_sub(o.at) <= HUD_MS)?
        };
        (at > offer.at && offer.visual.is_some()).then_some(offer)
    }
    fn confirm(&mut self, check: &Check, slot: usize, captured: u64) -> bool {
        let live = match check {
            Check::Click(p) => self
                .pending
                .as_ref()
                .is_some_and(|live| Arc::ptr_eq(live, p)),
            Check::Visual(offer) => self
                .visual_offer(captured)
                .is_some_and(|live| Arc::ptr_eq(live, offer)),
        };
        if !live {
            return false;
        }
        self.pending = None;
        self.passive = None;
        self.clear_offer();
        let card = check.offer().cards[slot].as_ref().unwrap();
        if card.0 == PANDORAS_BOX {
            self.owned = Owned::default();
        } else if !self.owned.iter().any(|c| c.0 == card.0) {
            Arc::make_mut(&mut self.owned).push(card.clone());
        }
        self.diagnostics.reason = Reason::None;
        true
    }
}

#[derive(Default)]
pub struct Recorder {
    shared: Arc<Mutex<Tracker>>,
    input_lost: Arc<AtomicU64>,
    root: Option<std::path::PathBuf>,
    target: Option<fuze_capture::target::GameWindow>,
    next_discovery: u64,
    input: Option<native::Observer>,
    pub error: Option<&'static str>,
}
pub(crate) struct VisualSnapshot {
    viewport: ClientViewport,
    visual: Option<hud::Offer>,
}

fn now() -> u64 {
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}
impl Recorder {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, Tracker> {
        self.shared.lock().unwrap_or_else(|poisoned| {
            let mut guard = poisoned.into_inner();
            guard.cancel();
            guard
        })
    }
    pub fn configure(&mut self, root: std::path::PathBuf) {
        self.root = Some(root);
    }
    pub fn diagnostics(&self) -> Diagnostics {
        let s = self.lock_state();
        Diagnostics {
            owned: s.owned.len().min(u16::MAX as usize) as u16,
            observer_failed: self.error.is_some(),
            ..s.diagnostics
        }
    }
    pub fn owned(&self) -> Owned {
        self.lock_state().owned.clone()
    }
    pub fn restore(&mut self, owned: Owned) {
        self.lock_state().owned = owned;
    }
    pub fn cancel(&mut self) {
        self.lock_state().cancel();
    }
    pub fn clear_offer(&mut self) {
        self.lock_state().clear_offer();
    }
    pub fn invalidated_at(&self) -> u64 {
        self.lock_state()
            .invalidated_at
            .max(self.input_lost.load(Ordering::Acquire))
    }
    pub fn click_observer_active(&self) -> bool {
        self.input.is_some() && self.error.is_none()
    }
    pub fn probe(&self) -> PickProbe {
        if self.root.is_none() {
            return PickProbe::Off;
        }
        let state = self.lock_state();
        // Ask for the HUD before the evidence is known, so even the first
        // frame without the panel can carry the new icon.
        if state.awaiting_hud() || state.offer.as_ref().is_some_and(|o| o.visual.is_some()) {
            PickProbe::Click
        } else {
            PickProbe::Offer
        }
    }
    /// Finish HUD confirmation even if closing the popup already slowed recognition.
    /// None still means paused/disconnected/faulted; this never starts recognition.
    pub fn capture_at(&self, scheduled: Option<u64>, next_capture: u64) -> Option<u64> {
        self.lock_state().capture_at(scheduled, next_capture, now())
    }
    pub(crate) fn capture_delay(&self, delay: u64) -> u64 {
        if self.lock_state().awaiting_hud() {
            // Keep the Selection interval even when the screen gate enters Saving.
            delay.min(120)
        } else {
            delay
        }
    }
    pub fn frame(
        &mut self,
        evidence: Option<Evidence>,
        pixels: Option<PickPixels<'_>>,
        captured: u64,
    ) -> bool {
        let check = {
            let mut state = self.lock_state();
            state.lost_input(self.input_lost.load(Ordering::Acquire));
            state.frame(evidence, captured)
        };
        let Some(check) = check else {
            return false;
        };
        let offer = check.offer();
        let client = self.target.as_ref().and_then(|w| w.client_viewport());
        // Desktop capture can now be showing another application at the same
        // coordinates. Wait for the game to return within the original window.
        if matches!(check, Check::Visual(_)) && client.is_some_and(|vp| !vp.foreground) {
            return false;
        }
        if client.map(|vp| (vp.left, vp.top, vp.width, vp.height))
            != Some((
                offer.origin.0,
                offer.origin.1,
                offer.screen.0,
                offer.screen.1,
            ))
        {
            self.cancel();
            return false;
        }
        // Keep pixel work outside the input lock. If another input cancelled
        // this attempt while we compared images, its result is now stale.
        if let Some(slot) = pixels.and_then(|pixels| check.matched_slot(pixels)) {
            let mut state = self.lock_state();
            state.lost_input(self.input_lost.load(Ordering::Acquire));
            return state.confirm(&check, slot, captured);
        }
        false
    }
    pub(crate) fn snapshot_visual(
        &mut self,
        layout: fuze_contract::Layout,
        screen: (u32, u32),
        pixels: Option<PickPixels<'_>>,
    ) -> Option<VisualSnapshot> {
        let root = self.root.as_ref()?;
        let at = now();
        if self.target.as_ref().is_some_and(|w| !w.valid()) {
            self.target = None;
        }
        if self.target.is_none() && at >= self.next_discovery {
            self.next_discovery = at + 5000;
            self.target = fuze_capture::target::discover(root).ok().flatten();
        }
        let viewport = self.target.as_ref()?.client_viewport()?;
        if screen != (viewport.width, viewport.height) {
            return None;
        }
        let previous = {
            let state = self.lock_state();
            state
                .offer
                .as_ref()
                .filter(|offer| {
                    state.hwnd == viewport.hwnd
                        && offer.origin == (viewport.left, viewport.top)
                        && offer.screen == screen
                })
                .cloned()
        };
        let visual = pixels.and_then(|pixels| {
            hud::Offer::read(
                pixels,
                layout,
                previous.as_ref().and_then(|offer| offer.visual.as_ref()),
            )
        });
        Some(VisualSnapshot { viewport, visual })
    }
    pub(crate) fn offer_visual(
        &mut self,
        slots: &CardSlots<Slot>,
        kind: TitleKind,
        captured: u64,
        snapshot: Option<VisualSnapshot>,
    ) {
        let at = now();
        if self.root.is_none() || kind != TitleKind::Candidate {
            self.clear_offer();
            return;
        }
        if at.saturating_sub(captured) > FRESH_MS {
            self.clear_offer();
            self.lock_state().diagnostics.reason = Reason::StaleOffer;
            return;
        }
        let live_viewport = self.target.as_ref().and_then(|w| w.client_viewport());
        let Some((VisualSnapshot { viewport, visual }, live)) = snapshot.zip(live_viewport) else {
            self.cancel();
            self.lock_state().diagnostics.reason = Reason::WindowUnavailable;
            return;
        };
        // Focus can change without moving the client area. A changed window or
        // geometry would pair the captured pixels with the wrong click regions.
        if live
            != (ClientViewport {
                foreground: live.foreground,
                ..viewport
            })
        {
            self.cancel();
            return;
        }
        if self.input.is_none() && self.error.is_none() {
            match native::Observer::start(self.shared.clone(), self.input_lost.clone()) {
                Ok(input) => self.input = Some(input),
                Err(error) => self.error = Some(error),
            }
        }
        let mut state = self.lock_state();
        state.lost_input(self.input_lost.load(Ordering::Acquire));
        state.hwnd = viewport.hwnd;
        state.show_at(
            slots,
            kind,
            (viewport.left, viewport.top),
            (viewport.width, viewport.height),
            captured,
            visual,
        );
    }
    pub(crate) fn timestamp() -> u64 {
        now()
    }
}
