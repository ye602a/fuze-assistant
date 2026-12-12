//! Display-only grace period. Observations and scheduling always use the fresh result.
use fuze_contract::{wire::TitleKind, CardSlots, Slot};
const PARTIAL_GRACE_MS: u64 = 1200;
const EMPTY_GRACE_MS: u64 = 500;
const OCCLUDED_PARTIAL_GRACE_MS: u64 = 4500;
const OCCLUDED_EMPTY_GRACE_MS: u64 = 2500;
const HOLD_WATCHDOG_MS: u64 = 2500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OcclusionPolicy {
    /// Offline fixtures, post-click reroll windows, or frames without pixel-gate evidence.
    Strict,
    /// Selection screen confirmed open by pixel gate without an active click observer.
    ScreenOpen,
    /// Selection screen confirmed open AND zero mouse clicks since the offer was confirmed:
    /// cards cannot have been picked or rerolled, so hover-tooltip occlusion holds the offer.
    UnclickedOpenScreen,
}
#[derive(Default)]
pub struct Retention {
    previous: Option<CardSlots<Slot>>,
    grace_until: Option<u64>,
    // Separate loss-of-capture deadline from the missing-slot grace period. Fresh
    // matching cards keep the window alive while missing slots downgrade in place.
    until: Option<u64>,
}
pub struct Display {
    pub slots: CardSlots<Slot>,
    pub retained: bool,
    pub visible: bool,
}
impl Retention {
    pub fn deadline(&self) -> Option<u64> {
        self.until
    }
    pub fn expire(&mut self, now: u64) -> bool {
        if self.until.is_some_and(|at| now >= at) {
            *self = Self::default();
            true
        } else {
            false
        }
    }
    #[cfg(test)]
    pub fn apply(&mut self, slots: &CardSlots<Slot>, kind: TitleKind, now: u64) -> Display {
        self.apply_with_policy(slots, kind, now, OcclusionPolicy::Strict)
    }
    pub fn apply_with_policy(
        &mut self,
        slots: &CardSlots<Slot>,
        kind: TitleKind,
        now: u64,
        policy: OcclusionPolicy,
    ) -> Display {
        self.expire(now);
        let known = slots.iter().any(|s| matches!(s, Slot::Known { .. }));
        if kind == TitleKind::StatShard {
            *self = Self::default();
            return Display {
                slots: CardSlots::from_fn(slots.layout(), |_| Slot::Unreadable),
                retained: false,
                visible: false,
            };
        }
        // Never combine cards from different frames or carry results over a changed known title.
        let subset = self.previous.as_ref().is_some_and(|old| {
            slots.layout() == old.layout()
                && slots
                    .iter()
                    .zip(old.iter())
                    .all(|(new, old)| match (new, old) {
                        (Slot::Unreadable, _) => true,
                        (Slot::Known { id: a, .. }, Slot::Known { id: b, .. }) => a == b,
                        _ => false,
                    })
        }) && slots
            .iter()
            .filter(|s| matches!(s, Slot::Known { .. }))
            .count()
            < self
                .previous
                .as_ref()
                .unwrap()
                .iter()
                .filter(|s| matches!(s, Slot::Known { .. }))
                .count();
        if subset {
            if policy == OcclusionPolicy::UnclickedOpenScreen {
                // While the selection screen stays open and no mouse click occurred,
                // keep the full confirmed offer across in-game hover tooltips while
                // still refreshing a bounded loss-of-capture watchdog.
                self.grace_until = None;
                self.until = Some(now.saturating_add(HOLD_WATCHDOG_MS));
                return Display {
                    slots: self.previous.as_ref().unwrap().clone(),
                    retained: true,
                    visible: true,
                };
            }
            let (partial_span, empty_span) = match policy {
                OcclusionPolicy::Strict => (PARTIAL_GRACE_MS, EMPTY_GRACE_MS),
                OcclusionPolicy::ScreenOpen => (OCCLUDED_PARTIAL_GRACE_MS, OCCLUDED_EMPTY_GRACE_MS),
                OcclusionPolicy::UnclickedOpenScreen => unreachable!(),
            };
            let span = if known { partial_span } else { empty_span };
            let grace = match self.grace_until {
                Some(existing) => existing.min(now.saturating_add(span)),
                None => now.saturating_add(span),
            };
            self.grace_until = Some(grace);
            if known {
                self.until = Some(now.saturating_add(partial_span.min(HOLD_WATCHDOG_MS)));
            } else {
                self.until = Some(self.until.map_or(now.saturating_add(empty_span), |u| {
                    u.min(now.saturating_add(empty_span))
                }));
            }
            if now < grace {
                return Display {
                    slots: self.previous.as_ref().unwrap().clone(),
                    retained: true,
                    visible: true,
                };
            }
        }
        let watchdog = if policy == OcclusionPolicy::Strict {
            PARTIAL_GRACE_MS
        } else {
            HOLD_WATCHDOG_MS
        };
        self.until = known.then_some(now.saturating_add(watchdog));
        self.grace_until = None;
        self.previous = known.then(|| slots.clone());
        Display {
            slots: slots.clone(),
            retained: false,
            visible: known,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn cards(ids: [u32; 3]) -> CardSlots<Slot> {
        ids.map(|id| {
            if id == 0 {
                Slot::Unreadable
            } else {
                Slot::Known {
                    id,
                    name: format!("fixture-{id}"),
                    confidence: 1.0,
                }
            }
        })
        .into()
    }
    #[test]
    fn animation_retention_expires_without_mixing_or_counting_as_claims() {
        let mut r = Retention::default();
        r.apply(&cards([1, 2, 3]), TitleKind::Candidate, 0);
        assert!(
            r.apply(&cards([1, 0, 3]), TitleKind::Candidate, 100)
                .retained
        );
        assert_eq!(
            r.apply(&cards([0, 0, 0]), TitleKind::Unknown, 200).slots,
            cards([1, 2, 3])
        );
        assert_eq!(r.deadline(), Some(700));
        assert!(!r.apply(&cards([0, 0, 0]), TitleKind::Unknown, 700).visible);
        r.apply(&cards([1, 2, 3]), TitleKind::Candidate, 3000);
        let new = r.apply(&cards([1, 9, 0]), TitleKind::Candidate, 3100);
        assert!(!new.retained);
        assert_eq!(new.slots, cards([1, 9, 0]));
        assert!(
            !r.apply(&cards([0, 0, 0]), TitleKind::StatShard, 3200)
                .visible
        );
        assert!(!r.apply(&cards([0, 0, 0]), TitleKind::Unknown, 3300).visible);
        r.apply(&cards([1, 2, 3]), TitleKind::Candidate, 4000);
        r.apply(&cards([0, 0, 0]), TitleKind::Unknown, 4100);
        assert!(r.expire(4600)); // No new capture is required to expire the display.
        assert!(r.previous.is_none());
    }
    #[test]
    fn continuing_partial_reads_downgrade_missing_slots_without_hiding_the_window() {
        let mut r = Retention::default();
        r.apply(&cards([1, 2, 3]), TitleKind::Candidate, 0);
        for at in [100, 400, 700, 1000] {
            assert!(!r.expire(at));
            let d = r.apply(&cards([1, 0, 3]), TitleKind::Candidate, at);
            assert!(d.visible && d.retained);
        }
        assert!(!r.expire(1300));
        let partial = r.apply(&cards([1, 0, 3]), TitleKind::Candidate, 1300);
        assert!(partial.visible && !partial.retained);
        assert_eq!(partial.slots, cards([1, 0, 3]));
        assert_eq!(r.deadline(), Some(2500));
        assert!(
            r.apply(&cards([1, 0, 3]), TitleKind::Candidate, 1800)
                .visible
        );
        r.apply(&cards([0, 0, 0]), TitleKind::Unknown, 1900);
        assert!(!r.apply(&cards([0, 0, 0]), TitleKind::Unknown, 2400).visible);
    }

    #[test]
    fn unclicked_open_screen_holds_cards_across_long_hover_tooltip_occlusion() {
        let mut r = Retention::default();
        let initial = r.apply_with_policy(
            &cards([1, 2, 3]),
            TitleKind::Candidate,
            0,
            OcclusionPolicy::UnclickedOpenScreen,
        );
        assert!(initial.visible && !initial.retained);
        // Hovering card 3 obscures cards 2 & 3, or all 3 titles, for 10 seconds with no click.
        for step in 1..=20 {
            let at = step * 500;
            let input = if step % 2 == 0 {
                cards([0, 0, 0])
            } else {
                cards([1, 0, 0])
            };
            let kind = if step % 2 == 0 {
                TitleKind::Unknown
            } else {
                TitleKind::Candidate
            };
            let d = r.apply_with_policy(&input, kind, at, OcclusionPolicy::UnclickedOpenScreen);
            assert!(d.visible && d.retained, "dropped at {at}ms");
            assert_eq!(d.slots, cards([1, 2, 3]));
            assert_eq!(r.deadline(), Some(at + HOLD_WATCHDOG_MS));
        }
        // A different card (e.g. reroll result) immediately replaces the held offer.
        let swapped = r.apply_with_policy(
            &cards([1, 2, 9]),
            TitleKind::Candidate,
            10_500,
            OcclusionPolicy::UnclickedOpenScreen,
        );
        assert!(swapped.visible && !swapped.retained);
        assert_eq!(swapped.slots, cards([1, 2, 9]));
        // Once the user clicks (Strict policy), short grace resumes immediately.
        let post_click = r.apply_with_policy(
            &cards([0, 0, 0]),
            TitleKind::Unknown,
            11_000,
            OcclusionPolicy::Strict,
        );
        assert!(post_click.visible && post_click.retained);
        assert!(
            !r.apply_with_policy(
                &cards([0, 0, 0]),
                TitleKind::Unknown,
                11_500,
                OcclusionPolicy::Strict,
            )
            .visible
        );
        // Capture stall without new frames still expires cleanly on watchdog.
        r.apply_with_policy(
            &cards([1, 2, 3]),
            TitleKind::Candidate,
            20_000,
            OcclusionPolicy::UnclickedOpenScreen,
        );
        r.apply_with_policy(
            &cards([0, 0, 0]),
            TitleKind::Unknown,
            20_500,
            OcclusionPolicy::UnclickedOpenScreen,
        );
        assert!(!r.expire(22_999));
        assert!(r.expire(23_000));
    }
}
