//! Display-only grace period. Observations and scheduling always use the fresh result.
use fuze_contract::{wire::TitleKind, CardSlots, Slot};
const PARTIAL_GRACE_MS: u64 = 1200;
const EMPTY_GRACE_MS: u64 = 500;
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
    pub fn apply(&mut self, slots: &CardSlots<Slot>, kind: TitleKind, now: u64) -> Display {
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
            let span = if known {
                PARTIAL_GRACE_MS
            } else {
                EMPTY_GRACE_MS
            };
            let grace = match self.grace_until {
                Some(existing) => existing.min(now.saturating_add(span)),
                None => now.saturating_add(span),
            };
            self.grace_until = Some(grace);
            if known {
                self.until = Some(now.saturating_add(PARTIAL_GRACE_MS));
            } else {
                self.until = Some(
                    self.until
                        .map_or(now.saturating_add(EMPTY_GRACE_MS), |u| {
                            u.min(now.saturating_add(EMPTY_GRACE_MS))
                        }),
                );
            }
            if now < grace {
                return Display {
                    slots: self.previous.as_ref().unwrap().clone(),
                    retained: true,
                    visible: true,
                };
            }
        }
        self.until = known.then_some(now.saturating_add(PARTIAL_GRACE_MS));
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
}
