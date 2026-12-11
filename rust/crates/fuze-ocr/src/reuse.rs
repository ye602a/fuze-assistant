//! One title atlas in memory, anchored to the pixels actually recognized for each slot.
use fuze_contract::{
    wire::{Request, TitleKind, TitleRead},
    CardSlots, Slot,
};
use std::time::{Duration, Instant};

use crate::FrameResult;

pub type ReusedSlots = CardSlots<Option<(Slot, TitleRead)>>;

#[derive(Default)]
pub struct TitleReuse {
    previous: Option<CachedFrame>,
}

struct CachedFrame {
    request: Request,
    slots: CardSlots<Slot>,
    kind: TitleKind,
    reads: CardSlots<TitleRead>,
    until: CardSlots<Instant>,
}

impl TitleReuse {
    pub fn get(&self, request: &Request) -> Option<FrameResult> {
        self.get_at(request, Instant::now())
    }

    fn get_at(&self, request: &Request, now: Instant) -> Option<FrameResult> {
        let old = self.same_context(request)?;
        (old.until.iter().all(|&until| now < until) && old.request.pixels == request.pixels).then(
            || FrameResult {
                slots: old.slots.clone(),
                title_kind: old.kind,
                title_reads: old.reads,
                elapsed_ms: 0.0,
                selection_confirmed: false,
            },
        )
    }

    pub fn matching_slots(&self, request: &Request) -> Option<ReusedSlots> {
        self.matching_slots_at(request, Instant::now())
    }

    fn matching_slots_at(&self, request: &Request, now: Instant) -> Option<ReusedSlots> {
        let old = self.same_context(request)?;
        let slots = CardSlots::from_fn(request.layout, |i| {
            (now < old.until[i]
                && matches!(old.slots[i], Slot::Known { .. })
                && slot_rows(&old.request, i)
                    .zip(slot_rows(request, i))
                    .all(|(old, new)| similar_row(old, new)))
            .then(|| (old.slots[i].clone(), old.reads[i]))
        });
        slots.iter().any(Option::is_some).then_some(slots)
    }

    fn same_context(&self, request: &Request) -> Option<&CachedFrame> {
        let old = self.previous.as_ref()?;
        (old.request.id.generation == request.id.generation
            && old.request.width == request.width
            && old.request.height == request.height
            && old.request.layout == request.layout
            && old.request.pixels.len() == request.pixels.len())
        .then_some(old)
    }

    pub fn remember(
        &mut self,
        request: Request,
        result: &FrameResult,
        reused: Option<&ReusedSlots>,
    ) {
        self.remember_at(request, result, reused, Instant::now());
    }

    fn remember_at(
        &mut self,
        mut request: Request,
        result: &FrameResult,
        reused: Option<&ReusedSlots>,
        now: Instant,
    ) {
        if request.atlas().is_err()
            || result.slots.layout() != request.layout
            || result.title_reads.layout() != request.layout
        {
            self.previous = None;
            return;
        }
        // Match the legacy bounded reuse policy for a static failed/partial read.
        let seconds = if result.title_kind == TitleKind::StatShard {
            10
        } else if result.slots.iter().all(|s| matches!(s, Slot::Known { .. })) {
            3
        } else {
            1
        };
        let mut until = CardSlots::from_fn(request.layout, |_| now + Duration::from_secs(seconds));
        if let (Some(old), Some(reused)) = (self.same_context(&request), reused) {
            let row_bytes = request.width as usize * 4;
            let stride = row_bytes * request.layout.count();
            for (i, slot) in reused.iter().enumerate() {
                if slot.is_some() {
                    // A cache hit neither moves the pixel reference nor extends its deadline.
                    let left = i * row_bytes;
                    for (row, previous) in request
                        .pixels
                        .chunks_exact_mut(stride)
                        .zip(slot_rows(&old.request, i))
                    {
                        row[left..left + row_bytes].copy_from_slice(previous);
                    }
                    until[i] = old.until[i];
                }
            }
        }
        self.previous = Some(CachedFrame {
            request,
            slots: result.slots.clone(),
            kind: result.title_kind,
            reads: result.title_reads,
            until,
        });
    }
}

fn slot_rows(request: &Request, slot: usize) -> impl Iterator<Item = &[u8]> {
    let row_bytes = request.width as usize * 4;
    let left = slot * row_bytes;
    request
        .pixels
        .chunks_exact(row_bytes * request.layout.count())
        .map(move |row| &row[left..left + row_bytes])
}

fn similar_row(old: &[u8], new: &[u8]) -> bool {
    // Ignore alpha and allow mild RGB shimmer. A per-pixel bound keeps a changed
    // glyph from disappearing into an average dominated by the card background.
    old == new
        || old.chunks_exact(4).zip(new.chunks_exact(4)).all(|(a, b)| {
            a[0].abs_diff(b[0]) <= 2 && a[1].abs_diff(b[1]) <= 2 && a[2].abs_diff(b[2]) <= 2
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fuze_contract::wire::Identity;
    fn request(generation: u64, sequence: u64, width: u32, height: u32, value: u8) -> Request {
        Request {
            id: Identity {
                generation,
                sequence,
            },
            width,
            height,
            layout: fuze_contract::Layout::Three,
            pixels: vec![value; width as usize * height as usize * 12],
            icons: None,
        }
    }
    fn frame(slots: CardSlots<Slot>, title_kind: TitleKind) -> FrameResult {
        let title_reads = slots.each_ref().map(|slot| match slot {
            Slot::Known { .. } => TitleRead::Exact,
            Slot::Unreadable => TitleRead::Unknown,
        });
        FrameResult {
            slots,
            title_kind,
            title_reads,
            elapsed_ms: 1.0,
            selection_confirmed: false,
        }
    }
    #[test]
    fn exact_reuse_preserves_missing_slot_and_rejects_context_geometry_or_pixel_changes() {
        let mut cache = TitleReuse::default();
        let slots = CardSlots::Three([
            Slot::Known {
                id: 1,
                name: "fixture".into(),
                confidence: 1.0,
            },
            Slot::Unreadable,
            Slot::Unreadable,
        ]);
        let result = frame(slots.clone(), TitleKind::Candidate);
        cache.remember(request(1, 1, 2, 1, 9), &result, None);
        let cached = cache.get(&request(1, 2, 2, 1, 9)).unwrap();
        assert_eq!(cached.slots, slots);
        assert_eq!(cached.title_kind, TitleKind::Candidate);
        assert_eq!(cached.title_reads, result.title_reads);
        assert!(cache.get(&request(2, 3, 2, 1, 9)).is_none());
        assert!(cache.get(&request(1, 3, 1, 2, 9)).is_none());
        assert!(cache.get(&request(1, 3, 2, 1, 8)).is_none());
        let empty = CardSlots::default();
        cache.remember(
            request(1, 4, 2, 1, 8),
            &frame(empty, TitleKind::StatShard),
            None,
        );
        assert!(cache.get(&request(1, 5, 2, 1, 9)).is_none());
        assert!(cache
            .get(&request(1, 5, 2, 1, 8))
            .unwrap()
            .slots
            .iter()
            .all(|s| *s == Slot::Unreadable));
        assert_eq!(
            cache.get(&request(1, 5, 2, 1, 8)).unwrap().title_kind,
            TitleKind::StatShard
        );
        let mut bad = request(1, 6, 2, 1, 8);
        bad.pixels.clear();
        cache.remember(bad, &frame(CardSlots::default(), TitleKind::Unknown), None);
        assert!(cache.get(&request(1, 7, 2, 1, 8)).is_none());
    }
    #[test]
    fn identical_failed_partial_full_and_shard_reads_have_bounded_reuse() {
        let now = Instant::now();
        for (count, kind, seconds) in [
            (0, TitleKind::Unknown, 1),
            (1, TitleKind::Candidate, 1),
            (3, TitleKind::Candidate, 3),
            (0, TitleKind::StatShard, 10),
        ] {
            let mut cache = TitleReuse::default();
            let slots = CardSlots::from_fn(fuze_contract::Layout::Three, |i| {
                if i < count {
                    Slot::Known {
                        id: i as u32 + 1,
                        name: "fixture".into(),
                        confidence: 1.0,
                    }
                } else {
                    Slot::Unreadable
                }
            });
            cache.remember_at(request(1, 1, 2, 1, 9), &frame(slots, kind), None, now);
            let end = now + Duration::from_secs(seconds);
            assert!(cache
                .get_at(&request(1, 2, 2, 1, 9), end - Duration::from_millis(1))
                .is_some());
            assert!(cache.get_at(&request(1, 3, 2, 1, 9), end).is_none());
        }
    }

    #[test]
    fn single_slot_reroll_keeps_other_titles_in_both_layouts() {
        use fuze_contract::Layout;
        for layout in [Layout::Three, Layout::Four] {
            let make_request = |sequence| {
                let mut request = request(1, sequence, 8, 4, 40);
                request.layout = layout;
                request.pixels.resize(8 * 4 * layout.count() * 4, 40);
                request
            };
            let result = frame(
                CardSlots::from_fn(layout, |i| Slot::Known {
                    id: i as u32 + 1,
                    name: format!("fixture {i}"),
                    confidence: 1.0,
                }),
                TitleKind::Candidate,
            );
            let mut cache = TitleReuse::default();
            cache.remember(make_request(1), &result, None);
            let mut reroll = make_request(2);
            let changed = layout.count() - 1;
            // One changed glyph pixel even in the last row is sufficient to invalidate a title.
            reroll.pixels[(3 * layout.count() + changed) * 8 * 4 + 4] = 220;
            assert!(cache.get(&reroll).is_none());
            let reused = cache.matching_slots(&reroll).unwrap();
            assert_eq!(reused.layout(), layout);
            for (i, hit) in reused.iter().enumerate() {
                assert_eq!(
                    hit.as_ref(),
                    (i != changed)
                        .then(|| (result.slots[i].clone(), TitleRead::Exact))
                        .as_ref()
                );
            }
        }
    }

    #[test]
    fn one_lsb_shimmer_reuses_known_slots_without_extending_their_reference() {
        let now = Instant::now();
        let result = frame(
            CardSlots::Three([
                Slot::Known {
                    id: 1,
                    name: "fixture".into(),
                    confidence: 1.0,
                },
                Slot::Unreadable,
                Slot::Unreadable,
            ]),
            TitleKind::Candidate,
        );
        let mut cache = TitleReuse::default();
        cache.remember_at(request(1, 1, 8, 4, 40), &result, None, now);
        let shimmer = request(1, 2, 8, 4, 41);
        assert!(cache.get_at(&shimmer, now).is_none());
        let reused = cache.matching_slots_at(&shimmer, now).unwrap();
        assert_eq!(reused[0], Some((result.slots[0].clone(), TitleRead::Exact)));
        assert!(reused[1..].iter().all(Option::is_none));
        cache.remember_at(
            shimmer,
            &result,
            Some(&reused),
            now + Duration::from_millis(500),
        );
        assert!(cache
            .matching_slots_at(&request(1, 3, 8, 4, 43), now)
            .is_none());
        assert!(cache
            .matching_slots_at(&request(1, 4, 8, 4, 41), now + Duration::from_secs(1))
            .is_none());
    }
}
