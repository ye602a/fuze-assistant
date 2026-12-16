//! Selection UI lifetime, independent of reward ownership/rounds and OCR success.
use fuze_contract::{selection_pixels::Evidence, CardSlots, Layout};
#[derive(Default)]
pub struct ScreenGate {
    positive: u8,
    open: bool,
    missing_since: Option<u64>,
    absent_since: Option<u64>,
    partial_since: Option<u64>,
    titles: CardSlots<Option<u32>>,
    skill_only: bool,
}
pub struct Decision {
    pub recognize: bool,
    pub closed: bool,
}
impl ScreenGate {
    pub fn active_layout(&self) -> Layout {
        if self.open {
            self.titles.layout()
        } else {
            Layout::Three
        }
    }
    pub fn set_layout(&mut self, layout: Layout) -> bool {
        if self.titles.layout() == layout {
            return false;
        }
        *self = Self {
            titles: CardSlots::from_fn(layout, |_| None),
            ..Self::default()
        };
        true
    }
    fn has_confirmed_titles(&self) -> bool {
        let mut known = self.titles.iter().flatten();
        known
            .next()
            .is_some_and(|first| known.any(|id| id != first))
    }
    /// A lone shop/tooltip title cannot open a recommendation. Partial OCR may
    /// only retain already admitted cards in the same slots; a reroll needs two.
    pub fn accept_titles(
        &mut self,
        slots: &CardSlots<fuze_contract::Slot>,
        kind: fuze_contract::wire::TitleKind,
    ) -> bool {
        use fuze_contract::{wire::TitleKind, Slot};
        if kind == TitleKind::StatShard {
            self.titles.fill(None);
            return true;
        }
        if (self.skill_only && kind != TitleKind::SkillChoice) || kind == TitleKind::Unknown {
            return false;
        }
        let ids = slots.each_ref().map(|slot| match slot {
            Slot::Known { id, .. } => Some(*id),
            _ => None,
        });
        let mut known = ids.iter().flatten();
        if known
            .next()
            .is_some_and(|first| known.any(|id| id != first))
        {
            self.titles = ids;
            self.partial_since = None;
            return true;
        }
        let matched = ids.layout() == self.titles.layout()
            && ids
                .iter()
                .zip(self.titles.iter().copied())
                .all(|(new, old)| new.is_none() || *new == old);
        if matched && ids.iter().flatten().next().is_some() {
            // At least one confirmed card is still visibly read in its exact slot,
            // proving the panel is open under a hover tooltip (not a background glitch).
            self.partial_since = None;
        }
        matched
    }
    /// Immediately close the gate when a confirmed pick or external dismissal ended the offer.
    pub fn close_now(&mut self) {
        self.positive = 0;
        self.open = false;
        self.missing_since = None;
        self.absent_since = None;
        self.partial_since = None;
        self.titles.fill(None);
        self.skill_only = false;
    }
    pub fn observe(&mut self, evidence: Evidence, now: u64) -> Decision {
        match evidence {
            Evidence::Visible | Evidence::TitlesOnly => {
                // Button changes/rerolls are still the same open selection screen.
                // Keep its lifetime so a following disappearance can close it.
                self.skill_only = evidence == Evidence::TitlesOnly;
                self.positive = self.positive.saturating_add(1);
                self.missing_since = None;
                self.absent_since = None;
                self.partial_since = None;
                self.open |= self.positive >= 2;
                Decision {
                    recognize: self.open,
                    closed: false,
                }
            }
            Evidence::Partial if self.open => {
                self.missing_since = None;
                self.absent_since = None;
                // Cap continuous weak Partial evidence without any Visible or confirmed-card refresh:
                // - Unconfirmed opens cap at 3s so background false-positives never linger.
                // - Confirmed offers tolerate up to 12s of full-title hover tooltip occlusion
                //   while reroll buttons remain visible; real closure produces Absent (180ms)
                //   or Uncertain (650ms) and still dismisses immediately.
                let partial_cap = if self.has_confirmed_titles() {
                    12_000
                } else {
                    3_000
                };
                let partial_since = *self.partial_since.get_or_insert(now);
                if now.saturating_sub(partial_since) >= partial_cap {
                    self.close_now();
                    Decision {
                        recognize: false,
                        closed: true,
                    }
                } else {
                    Decision {
                        recognize: true,
                        closed: false,
                    }
                }
            }
            Evidence::Absent | Evidence::Uncertain | Evidence::Partial => {
                self.positive = 0;
                self.partial_since = None;
                let missing_since = *self.missing_since.get_or_insert(now);
                let closed = if evidence == Evidence::Absent {
                    // Track consecutive Absent frames independently from prior Uncertain
                    // frames so an Uncertain glitch + single Absent frame cannot mis-close.
                    let absent_since = *self.absent_since.get_or_insert(now);
                    self.open
                        && (now.saturating_sub(absent_since) >= 180
                            || now.saturating_sub(missing_since) >= 650)
                } else {
                    self.absent_since = None;
                    self.open && now.saturating_sub(missing_since) >= 650
                };
                if closed {
                    self.close_now();
                }
                Decision {
                    recognize: false,
                    closed,
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn four_layout_only_stays_active_until_the_shared_screen_gate_closes() {
        let mut gate = ScreenGate::default();
        assert!(gate.set_layout(Layout::Four));
        assert!(!gate.observe(Evidence::Visible, 0).recognize);
        assert_eq!(gate.active_layout(), Layout::Three);
        assert!(gate.observe(Evidence::Visible, 500).recognize);
        assert!(gate.observe(Evidence::Partial, 750).recognize);
        assert_eq!(gate.active_layout(), Layout::Four);
        let missing = gate.observe(Evidence::Uncertain, 1_000);
        assert!(!missing.recognize && !missing.closed);
        assert!(!gate.observe(Evidence::Uncertain, 1_500).closed);
        assert!(gate.observe(Evidence::Uncertain, 1_650).closed);
        assert_eq!(gate.active_layout(), Layout::Three);
        assert!(gate.set_layout(Layout::Three));
        assert!(!gate.observe(Evidence::Visible, 4_000).recognize);
        assert!(gate.observe(Evidence::Visible, 4_500).recognize);
    }

    #[test]
    fn no_button_probe_cannot_admit_shop_or_ordinary_titles() {
        use fuze_contract::{skill_choice, wire::TitleKind, Slot};
        let mut g = ScreenGate::default();
        assert!(!g.observe(Evidence::TitlesOnly, 0).recognize);
        assert!(g.observe(Evidence::TitlesOnly, 250).recognize);
        let ordinary = CardSlots::Three([1, 2, 3].map(|id| Slot::Known {
            id,
            name: "ordinary".into(),
            confidence: 1.,
        }));
        assert!(!g.accept_titles(&ordinary, TitleKind::Candidate));
        // Stat Anvils also lack reroll buttons (TitlesOnly); StatShard must still be accepted
        // so stale augment offers clear immediately and session records Selection::StatShard.
        let empty = CardSlots::Three([Slot::Unreadable, Slot::Unreadable, Slot::Unreadable]);
        assert!(g.accept_titles(&empty, TitleKind::StatShard));
        let mut skills =
            CardSlots::Three(["重型", "力量", "鞭挞"].map(|n| skill_choice::read(n, 1.).unwrap()));
        assert!(!g.accept_titles(
            &[skills[0].clone(), Slot::Unreadable, Slot::Unreadable].into(),
            TitleKind::SkillChoice
        ));
        assert!(!g.accept_titles(
            &[skills[0].clone(), skills[0].clone(), Slot::Unreadable].into(),
            TitleKind::SkillChoice
        ));
        assert!(g.accept_titles(&skills, TitleKind::SkillChoice));
        skills[1] = Slot::Unreadable;
        assert!(g.accept_titles(&skills, TitleKind::SkillChoice));
        assert!(g.observe(Evidence::Visible, 500).recognize);
        assert!(g.observe(Evidence::Visible, 750).recognize);
        assert!(g.accept_titles(&ordinary, TitleKind::Candidate));
    }
    #[test]
    fn changing_button_evidence_preserves_closure_and_same_level_reopen() {
        use crate::gate::{LevelGate, Mode, Selection};
        for (first, next) in [
            (Evidence::Visible, Evidence::TitlesOnly),
            (Evidence::TitlesOnly, Evidence::Visible),
        ] {
            let mut screen = ScreenGate::default();
            let mut level = LevelGate::default();
            level.update_level(3, 0);
            assert!(!screen.observe(first, 0).recognize);
            assert!(screen.observe(first, 500).recognize);
            level.observe(
                if first == Evidence::Visible {
                    Selection::Candidate
                } else {
                    Selection::SkillChoice
                },
                500,
            );
            // A reroll/animation changes button pixels just before the panel closes.
            assert!(screen.observe(next, 1000).recognize);
            if next == Evidence::Visible {
                level.observe(Selection::Candidate, 1000);
            }
            assert!(!screen.observe(Evidence::Absent, 1500).closed);
            assert!(screen.observe(Evidence::Absent, 1680).closed);
            level.record_capture(1680);
            level.screen_closed();
            level.update_level(6, 3000);
            assert_eq!(level.decision(3000).mode, Mode::Saving);
            assert_eq!(level.wake_at(3000), 3180);
            assert!(!screen.observe(Evidence::Visible, 3180).recognize);
            level.record_capture(3180);
            level.screen_visible(3180);
            assert_eq!(level.wake_at(3180), 3300);
            assert!(screen.observe(Evidence::Visible, 3300).recognize);
            level.update_level(7, 4000);
            assert!(level.decision(4000).capture);
        }
    }
    #[test]
    fn isolated_shop_title_cannot_open_or_replace_a_confirmed_card() {
        use fuze_contract::{wire::TitleKind, Slot};
        let slot = |id| Slot::Known {
            id,
            name: format!("fixture-{id}"),
            confidence: 1.,
        };
        let mut g = ScreenGate::default();
        assert!(!g.accept_titles(
            &[slot(1), Slot::Unreadable, Slot::Unreadable].into(),
            TitleKind::Candidate
        ));
        assert!(!g.accept_titles(
            &[slot(1), slot(1), Slot::Unreadable].into(),
            TitleKind::Candidate
        ));
        assert!(g.accept_titles(&[slot(1), slot(2), slot(3)].into(), TitleKind::Candidate));
        assert!(g.accept_titles(
            &[slot(1), Slot::Unreadable, Slot::Unreadable].into(),
            TitleKind::Candidate
        ));
        assert!(!g.accept_titles(
            &[slot(9), Slot::Unreadable, Slot::Unreadable].into(),
            TitleKind::Candidate
        ));
        assert!(g.accept_titles(
            &[slot(9), slot(8), Slot::Unreadable].into(),
            TitleKind::Candidate
        ));
    }
    #[test]
    fn first_choice_reroll_occlusion_and_close_are_distinct() {
        let mut g = ScreenGate::default();
        assert!(!g.observe(Evidence::Visible, 0).recognize);
        assert!(!g.observe(Evidence::Absent, 500).closed); // one noisy frame never opens
        assert!(!g.observe(Evidence::Visible, 1000).recognize);
        assert!(g.observe(Evidence::Visible, 1500).recognize);
        assert!(g.observe(Evidence::Partial, 1700).recognize); // occluded slots retain their positions
        assert!(!g.observe(Evidence::Uncertain, 2000).closed);
        assert!(g.observe(Evidence::Visible, 2500).recognize); // do not re-confirm a reroll
        assert!(!g.observe(Evidence::Absent, 3000).closed);
        assert!(!g.observe(Evidence::Absent, 3100).closed); // single brief glitch < 180ms
        assert!(g.observe(Evidence::Absent, 3180).closed);
        assert!(!g.observe(Evidence::Visible, 4000).recognize);
        assert!(g.observe(Evidence::Visible, 4500).recognize);
        g.close_now();
        assert_eq!(g.active_layout(), Layout::Three);
        assert!(!g.observe(Evidence::Visible, 4600).recognize);
    }

    #[test]
    fn hover_tooltip_partial_evidence_holds_confirmed_offer_and_closes_fast_on_absent() {
        use fuze_contract::{wire::TitleKind, Slot};
        let slot = |id| Slot::Known {
            id,
            name: format!("fixture-{id}"),
            confidence: 1.,
        };
        // Unconfirmed open still caps at 3s of continuous Partial.
        let mut unconfirmed = ScreenGate::default();
        assert!(!unconfirmed.observe(Evidence::Visible, 0).recognize);
        assert!(unconfirmed.observe(Evidence::Visible, 200).recognize);
        assert!(unconfirmed.observe(Evidence::Partial, 500).recognize);
        assert!(unconfirmed.observe(Evidence::Partial, 3_499).recognize);
        assert!(unconfirmed.observe(Evidence::Partial, 3_500).closed);

        // Confirmed offer with 1 remaining readable card resets partial timer indefinitely.
        let mut g = ScreenGate::default();
        assert!(!g.observe(Evidence::Visible, 0).recognize);
        assert!(g.observe(Evidence::Visible, 200).recognize);
        assert!(g.accept_titles(&[slot(1), slot(2), slot(3)].into(), TitleKind::Candidate));
        for step in 1..=20 {
            let t = 200 + step * 1_000;
            let d = g.observe(Evidence::Partial, t);
            assert!(d.recognize && !d.closed, "closed early at {t}ms");
            assert!(g.accept_titles(
                &[slot(1), Slot::Unreadable, Slot::Unreadable].into(),
                TitleKind::Candidate
            ));
        }

        // Confirmed offer with all 3 titles occluded holds up to 12s, then caps cleanly.
        assert!(g.observe(Evidence::Partial, 21_000).recognize);
        assert!(g.observe(Evidence::Partial, 32_999).recognize);
        assert!(g.observe(Evidence::Partial, 33_000).closed);

        // Real screen closure after hovering still dismisses in 180ms on Absent.
        let mut closing = ScreenGate::default();
        assert!(!closing.observe(Evidence::Visible, 0).recognize);
        assert!(closing.observe(Evidence::Visible, 200).recognize);
        assert!(closing.accept_titles(&[slot(1), slot(2), slot(3)].into(), TitleKind::Candidate));
        assert!(closing.observe(Evidence::Partial, 500).recognize);
        assert!(closing.observe(Evidence::Partial, 6_000).recognize);
        assert!(!closing.observe(Evidence::Absent, 6_100).closed);
        assert!(closing.observe(Evidence::Absent, 6_280).closed);
    }
}
