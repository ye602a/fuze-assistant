//! Relative choices from comparable historical evidence, never a causal win-rate prediction.
use crate::decision_evidence::{interval95, Rate};
use std::{cmp::Ordering, collections::BTreeMap};

/// Product conservatism, separate from the 200-game display annotation.
pub const MIN_COMPARISON_SAMPLES: u64 = 500;
pub const MIN_DIFFERENCE: f64 = 0.02;
/// Empirical Bayes pseudo-count for smoothing small-sample win rates toward prior.
pub const PRIOR_GAMES: f64 = 100.0;
/// Minimum sample for tier, reroll and advisory-only evidence.
pub const MIN_STATISTICAL_SAMPLES: u64 = 200;
/// Minimum shrunk win-rate advantage for an unmatched confirmed combo.
pub const MIN_SINGLE_COMBO_MARGIN: f64 = 0.03;

/// Empirical Bayes (Beta-Binomial) shrunk win rate toward `prior`.
/// Smoothly pulls small-sample rates toward the baseline without inventing wins.
pub fn shrunk_rate(rate: Rate, prior: f64) -> Option<f64> {
    if !valid_rate(rate) || !prior.is_finite() || !(0.0..=1.0).contains(&prior) {
        return None;
    }
    let n = rate.games? as f64;
    Some((rate.value * n + prior * PRIOR_GAMES) / (n + PRIOR_GAMES))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    S,
    A,
    B,
    C,
}
impl Tier {
    pub fn label(self) -> &'static str {
        match self {
            Self::S => "S",
            Self::A => "A",
            Self::B => "B",
            Self::C => "C",
        }
    }
    /// Map a validated score or baseline delta to a tier. Use [evaluate_tiers] for offers.
    pub fn classify(score: Option<f64>, delta_points: Option<f64>) -> Option<Self> {
        if let Some(s) = score.filter(|v| v.is_finite() && (0.0..=1.0).contains(v)) {
            return Some(
                if s >= 0.80 || delta_points.is_some_and(|d| d >= 3.5 && s >= 0.65) {
                    Self::S
                } else if s >= 0.55 || delta_points.is_some_and(|d| d >= 1.0 && s >= 0.40) {
                    Self::A
                } else if s >= 0.25 {
                    Self::B
                } else {
                    Self::C
                },
            );
        }
        let d = delta_points?;
        Some(if d >= 3.0 {
            Self::S
        } else if d >= 0.5 {
            Self::A
        } else if d >= -2.5 {
            Self::B
        } else {
            Self::C
        })
    }
}

/// Evaluate tiers only for identified, distinct offers with enough games per rated card.
pub fn evaluate_tiers<const N: usize>(
    cards: &[Candidate; N],
    delta_points: [Option<f64>; N],
) -> [Option<Tier>; N] {
    if !distinct_offer(cards) {
        return [None; N];
    }
    std::array::from_fn(|i| {
        cards[i].overall.filter(|rate| sample_eligible(*rate))?;
        Tier::classify(
            source_score(&cards[i]),
            delta_points[i].filter(|d| d.is_finite()),
        )
    })
}

/// Suggest burning a reroll when every offered card is clearly weak relative to
/// the champion's baseline and none unlocks a strong confirmed synergy.
pub fn suggest_reroll<const N: usize>(cards: &[Candidate; N], hero_baseline: Option<f64>) -> bool {
    if !distinct_offer(cards) {
        return false;
    }
    let Some(baseline) = hero_baseline.filter(|b| b.is_finite() && (0.0..=1.0).contains(b)) else {
        return false;
    };
    for c in cards {
        // Never recommend rerolling if any card has a strong confirmed combo above baseline.
        let has_strong_combo = c.current.iter().any(|row| {
            prerequisite_key(row, c.id).is_some()
                && row.rate.games.is_some_and(|n| n >= MIN_STATISTICAL_SAMPLES)
                && shrunk_rate(row.rate, baseline).is_some_and(|s| s >= baseline + 0.01)
        });
        if has_strong_combo {
            return false;
        }
        // Any high-ranking score vetoes a blanket reroll prompt.
        if source_score(c).is_some_and(|s| s >= 0.45) {
            return false;
        }
        let Some(overall) = c.overall.filter(|r| sample_eligible(*r)) else {
            return false;
        };
        let Some(adj) = shrunk_rate(overall, baseline) else {
            return false;
        };
        if adj > baseline - 0.025 {
            return false;
        }
    }
    true
}

#[derive(Clone, Debug, PartialEq)]
pub struct Combination {
    pub required: Vec<u32>,
    pub rate: Rate,
}

/// The adapter only supplies stage/combination rows with compatible provenance.
/// `current` contains confirmed prerequisites; future rows never enter comparisons.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Candidate {
    pub id: Option<u32>,
    pub score: Option<f64>,
    pub overall: Option<Rate>,
    pub stages: [Option<Rate>; 4],
    pub current: Vec<Combination>,
    pub future: Vec<Combination>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Choice {
    Preferred,
    Optional,
    Conditional,
    NotAdvised,
    #[default]
    Insufficient,
}
impl Choice {
    pub fn label(self) -> &'static str {
        match self {
            Self::Preferred => "本组优先",
            Self::Optional => "可选",
            Self::Conditional => "依赖搭配",
            Self::NotAdvised => "当前不建议",
            Self::Insufficient => "证据不足",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StagePattern {
    #[default]
    Unavailable,
    Partial,
    LowSample,
    NoClearOrder,
    Consistent,
    Reversal,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StageSummary {
    pub reported: u8,
    pub supported: u8,
    pub pattern: StagePattern,
}

/// Historical stage-by-stage evidence for one candidate against `other`.
/// Positions are stages 1–4; missing or inconclusive evidence stays `None`.
/// This comparison does not identify the player's actual claim stage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageContrast {
    pub other: u32,
    pub orders: [Option<Ordering>; 4],
}
impl StageContrast {
    pub fn is_reversal(&self) -> bool {
        self.orders.contains(&Some(Ordering::Greater))
            && self.orders.contains(&Some(Ordering::Less))
    }

    /// All four stages must independently support the same direction.
    pub fn consistent_order(&self) -> Option<Ordering> {
        self.orders[0].filter(|order| {
            *order != Ordering::Equal && self.orders.iter().all(|value| *value == Some(*order))
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Reason {
    OverallRank,
    StageAdvantage {
        other: u32,
    },
    ComboAdvantage {
        other: u32,
        required: Vec<u32>,
    },
    StageAlternative {
        other: u32,
    },
    ComboAlternative {
        other: u32,
        required: Vec<u32>,
    },
    FutureOnly,
    PartialOffer,
    ComparableTie,
    ConflictingEvidence,
    #[default]
    MissingEvidence,
}
impl Reason {
    pub fn required(&self) -> Option<&[u32]> {
        match self {
            Self::ComboAdvantage { required, .. } | Self::ComboAlternative { required, .. } => {
                Some(required)
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Decision {
    pub candidate_id: Option<u32>,
    pub choice: Choice,
    pub reason: Reason,
    pub stage: StageSummary,
}

/// Positive means a is supported over b. This is a conservative comparison rule,
/// not a hypothesis test of treatment effect or a 95% confidence claim for advice.
pub fn clear_order(a: Rate, b: Rate) -> Option<std::cmp::Ordering> {
    if !valid_rate(a) || !valid_rate(b) {
        return None;
    }
    let (na, nb) = (a.games?, b.games?);
    if na < MIN_COMPARISON_SAMPLES || nb < MIN_COMPARISON_SAMPLES {
        return None;
    }
    let (ia, ib) = (interval95(a.value, na)?, interval95(b.value, nb)?);
    if a.value - b.value + 1e-12 >= MIN_DIFFERENCE && ia.lower > ib.upper {
        Some(Ordering::Greater)
    } else if b.value - a.value + 1e-12 >= MIN_DIFFERENCE && ib.lower > ia.upper {
        Some(Ordering::Less)
    } else {
        None
    }
}

/// Compare distinct, identified candidates using the existing evidence threshold.
/// The adapter must supply stages with comparable provenance, as for `decide`.
pub fn stage_contrast(a: &Candidate, b: &Candidate) -> Option<StageContrast> {
    let (id, other) = (candidate_id(a)?, candidate_id(b)?);
    if id == other {
        return None;
    }
    let orders = std::array::from_fn(|i| clear_order(a.stages[i]?, b.stages[i]?));
    orders
        .iter()
        .any(Option::is_some)
        .then_some(StageContrast { other, orders })
}

#[derive(Clone, Debug)]
enum Basis {
    Overall,
    Stages,
    Combo(Vec<u32>),
}
#[derive(Clone, Debug)]
struct Edge {
    winner: usize,
    loser: usize,
    basis: Basis,
}

fn valid_rate(rate: Rate) -> bool {
    rate.value.is_finite()
        && (0.0..=1.0).contains(&rate.value)
        && rate
            .games
            .is_some_and(|n| n > 0 && rate.wins.is_none_or(|w| w <= n))
}
fn sample_eligible(rate: Rate) -> bool {
    valid_rate(rate) && rate.games.is_some_and(|n| n >= MIN_STATISTICAL_SAMPLES)
}
fn distinct_offer(cards: &[Candidate]) -> bool {
    !cards.is_empty()
        && cards.iter().enumerate().all(|(i, c)| {
            candidate_id(c).is_some() && cards[..i].iter().all(|prior| prior.id != c.id)
        })
}
fn supported(rate: Rate) -> bool {
    valid_rate(rate) && rate.games.is_some_and(|n| n >= MIN_COMPARISON_SAMPLES)
}
fn source_score(c: &Candidate) -> Option<f64> {
    c.score.filter(|s| s.is_finite() && (0.0..=1.0).contains(s))
}
fn candidate_id(c: &Candidate) -> Option<u32> {
    c.id.filter(|id| *id > 0)
}
fn prerequisite_key(row: &Combination, candidate: Option<u32>) -> Option<Vec<u32>> {
    let mut ids = row.required.clone();
    ids.sort_unstable();
    if ids.is_empty()
        || ids.len() > 3
        || ids.iter().any(|id| *id == 0 || Some(*id) == candidate)
        || ids.windows(2).any(|w| w[0] == w[1])
    {
        None
    } else {
        Some(ids)
    }
}

type CombinationGroups = BTreeMap<Vec<u32>, Vec<Rate>>;

fn combination_groups(c: &Candidate) -> CombinationGroups {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for row in &c.current {
        if let Some(key) = prerequisite_key(row, c.id) {
            if valid_rate(row.rate) {
                groups.entry(key).or_default().push(row.rate);
            }
        }
    }
    groups
}

/// Compare only identical confirmed prerequisites. Opposite supported directions
/// conflict; overlapping cohorts are never averaged or counted as extra support.
fn combination_order(
    a: &CombinationGroups,
    b: &CombinationGroups,
) -> (Option<(Ordering, Vec<u32>)>, bool) {
    let mut direction = None;
    let mut chosen: Option<(Vec<u32>, u64)> = None;
    for (key, xs) in a {
        let Some(ys) = b.get(key) else { continue };
        for x in xs {
            for y in ys {
                let Some(order) = clear_order(*x, *y) else {
                    continue;
                };
                if direction.is_some_and(|old| old != order) {
                    return (None, true);
                }
                direction = Some(order);
                let n = x.games.unwrap().min(y.games.unwrap());
                if chosen.as_ref().is_none_or(|(old, samples)| {
                    (key.len(), n) > (old.len(), *samples)
                        || ((key.len(), n) == (old.len(), *samples) && key < old)
                }) {
                    chosen = Some((key.clone(), n));
                }
            }
        }
    }
    (direction.zip(chosen.map(|c| c.0)), false)
}

/// An unmatched combo can flag an option, but the opponent's overall rate is
/// drawn from a different population and cannot decide the pair.
fn single_sided_combo_advice(
    a_card: &Candidate,
    b_card: &Candidate,
    a_groups: &CombinationGroups,
    b_groups: &CombinationGroups,
) -> Option<Ordering> {
    let best_single = |groups: &CombinationGroups, other: &CombinationGroups| {
        groups
            .iter()
            .filter(|(key, _)| !other.contains_key(*key))
            .flat_map(|(_, rates)| rates)
            .copied()
            .filter(|rate| sample_eligible(*rate))
            .filter_map(|rate| shrunk_rate(rate, 0.50))
            .max_by(f64::total_cmp)
    };
    let clears_margin = |combo: f64, own: &Candidate, other: &Candidate| {
        let overall = |card: &Candidate| {
            shrunk_rate(card.overall.filter(|rate| sample_eligible(*rate))?, 0.50)
        };
        overall(other).is_some_and(|rate| combo - rate >= MIN_SINGLE_COMBO_MARGIN)
            && overall(own).is_none_or(|rate| combo - rate >= 0.01)
    };
    match (
        best_single(a_groups, b_groups),
        best_single(b_groups, a_groups),
    ) {
        (Some(combo), None) if clears_margin(combo, a_card, b_card) => Some(Ordering::Greater),
        (None, Some(combo)) if clears_margin(combo, b_card, a_card) => Some(Ordering::Less),
        _ => None,
    }
}

fn stage_order(a: &Candidate, b: &Candidate) -> (Option<std::cmp::Ordering>, bool) {
    stage_contrast(a, b).map_or((None, false), |contrast| {
        (contrast.consistent_order(), contrast.is_reversal())
    })
}

fn source_order(a: &Candidate, b: &Candidate) -> Option<Ordering> {
    if let (Some(sa), Some(sb)) = (source_score(a), source_score(b)) {
        let order = sa.total_cmp(&sb);
        return (order != Ordering::Equal).then_some(order);
    }
    None
}

fn edge(i: usize, j: usize, order: Ordering, basis: Basis) -> Edge {
    let (winner, loser) = if order == Ordering::Greater {
        (i, j)
    } else {
        (j, i)
    };
    Edge {
        winner,
        loser,
        basis,
    }
}

fn cycle(edges: &[Edge], count: usize) -> bool {
    let mut remaining: Vec<_> = (0..count).collect();
    while !remaining.is_empty() {
        let next = remaining.iter().copied().find(|i| {
            !edges
                .iter()
                .any(|e| e.loser == *i && remaining.contains(&e.winner))
        });
        let Some(next) = next else { return true };
        remaining.retain(|i| *i != next);
    }
    false
}

fn specificity(basis: &Basis) -> (u8, usize) {
    match basis {
        Basis::Overall => (0, 0),
        Basis::Stages => (1, 0),
        Basis::Combo(ids) => (3, ids.len()),
    }
}

/// Each pair has an explicit order: confirmed comparable combinations, then all
/// four stages, then source rank. Context replaces only that pair's source edge.
/// A preferred choice must directly beat BOTH alternatives; different prerequisite
/// groups cannot create that evidence transitively. Conflicts/cycles fall back to
/// the unchanged source order, with no negative contextual recommendation.
pub fn decide<const N: usize>(cards: &[Candidate; N]) -> [Decision; N] {
    let groups: [CombinationGroups; N] = std::array::from_fn(|i| combination_groups(&cards[i]));
    let mut out: [Decision; N] = std::array::from_fn(|i| {
        let c = &cards[i];
        let reported = c
            .stages
            .iter()
            .flatten()
            .filter(|r| valid_rate(**r))
            .count() as u8;
        let n = c.stages.iter().flatten().filter(|r| supported(**r)).count() as u8;
        let known = source_score(c).is_some()
            || c.overall.is_some_and(valid_rate)
            || reported > 0
            || !groups[i].is_empty();
        let future = c
            .future
            .iter()
            .any(|r| valid_rate(r.rate) && prerequisite_key(r, c.id).is_some());
        Decision {
            candidate_id: candidate_id(c),
            choice: if candidate_id(c).is_none() {
                Choice::Insufficient
            } else if known {
                Choice::Optional
            } else if future {
                Choice::Conditional
            } else {
                Choice::Insufficient
            },
            reason: if source_score(c).is_some() {
                Reason::OverallRank
            } else if !known && future {
                Reason::FutureOnly
            } else {
                Reason::MissingEvidence
            },
            stage: StageSummary {
                reported,
                supported: n,
                pattern: match (reported, n) {
                    (0, _) => StagePattern::Unavailable,
                    (0..=3, _) => StagePattern::Partial,
                    (_, 0..=3) => StagePattern::LowSample,
                    _ => StagePattern::NoClearOrder,
                },
            },
        }
    });
    let complete = distinct_offer(cards);
    let mut conditional = [false; N];
    let mut edges = Vec::new();
    let mut source_edges = Vec::new();
    let mut conflict = false;
    for i in 0..N {
        for j in i + 1..N {
            if candidate_id(&cards[i]).is_none()
                || candidate_id(&cards[j]).is_none()
                || cards[i].id == cards[j].id
            {
                continue;
            }
            let (stage, reversal) = stage_order(&cards[i], &cards[j]);
            for k in [i, j] {
                if reversal {
                    out[k].stage.pattern = StagePattern::Reversal;
                } else if stage.is_some() && out[k].stage.pattern != StagePattern::Reversal {
                    out[k].stage.pattern = StagePattern::Consistent;
                }
            }
            let (combo, contradicted) = combination_order(&groups[i], &groups[j]);
            conflict |= contradicted;
            if complete && !contradicted && combo.is_none() {
                match single_sided_combo_advice(&cards[i], &cards[j], &groups[i], &groups[j]) {
                    Some(Ordering::Greater) => conditional[i] = true,
                    Some(Ordering::Less) => conditional[j] = true,
                    _ => (),
                }
            }
            let source = source_order(&cards[i], &cards[j]);
            if let Some(order) = source {
                source_edges.push(edge(i, j, order, Basis::Overall));
            }
            // Confirmed matching prerequisites are more specific than standalone stages.
            let supported = combo
                .map(|(o, key)| (o, Basis::Combo(key)))
                .or_else(|| stage.map(|o| (o, Basis::Stages)))
                .or_else(|| source.map(|o| (o, Basis::Overall)));
            if let Some((order, basis)) = supported {
                edges.push(edge(i, j, order, basis));
            }
        }
    }
    conflict |= cycle(&edges, N);
    if conflict {
        edges = source_edges;
    }
    let winner = (0..N).find(|i| {
        complete
            && N > 1
            && (0..N).all(|j| j == *i || edges.iter().any(|e| e.winner == *i && e.loser == j))
    });
    if let Some(winner) = winner {
        let explaining = edges
            .iter()
            .filter(|e| e.winner == winner)
            .max_by(|a, b| {
                specificity(&a.basis)
                    .cmp(&specificity(&b.basis))
                    .then_with(|| cards[b.loser].id.cmp(&cards[a.loser].id))
            })
            .unwrap();
        out[winner].choice = Choice::Preferred;
        out[winner].reason = if conflict {
            Reason::ConflictingEvidence
        } else {
            match &explaining.basis {
                Basis::Overall => Reason::OverallRank,
                Basis::Stages => Reason::StageAdvantage {
                    other: cards[explaining.loser].id.unwrap(),
                },
                Basis::Combo(required) => Reason::ComboAdvantage {
                    other: cards[explaining.loser].id.unwrap(),
                    required: required.clone(),
                },
            }
        };
        for e in edges.iter().filter(|e| e.winner == winner) {
            let reason = match &e.basis {
                Basis::Overall => continue,
                Basis::Stages => Reason::StageAlternative {
                    other: cards[winner].id.unwrap(),
                },
                Basis::Combo(required) => Reason::ComboAlternative {
                    other: cards[winner].id.unwrap(),
                    required: required.clone(),
                },
            };
            out[e.loser].choice = Choice::NotAdvised;
            out[e.loser].reason = reason;
        }
        if conflict {
            for i in 0..N {
                out[i].reason = Reason::ConflictingEvidence;
            }
        }
    } else {
        // Without valid source scores for the whole offer, absence of an edge is missing evidence,
        // not an assertion that two reported rates or source ranks are equivalent.
        let source_tie = complete && cards.iter().all(|c| source_score(c).is_some());
        for i in 0..N {
            if candidate_id(&cards[i]).is_some() && out[i].choice == Choice::Optional {
                out[i].reason = if !complete {
                    Reason::PartialOffer
                } else if conflict {
                    Reason::ConflictingEvidence
                } else if source_tie {
                    Reason::ComparableTie
                } else {
                    Reason::MissingEvidence
                };
            }
        }
    }
    if !conflict {
        for (decision, advisory) in out.iter_mut().zip(conditional) {
            if advisory && decision.choice == Choice::Optional {
                decision.choice = Choice::Conditional;
                decision.reason = Reason::MissingEvidence;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compares_all_four_cards_and_withholds_the_group_winner_when_a_slot_is_missing() {
        let [first, second, third] = cards();
        let fourth = Candidate {
            id: Some(4),
            score: Some(0.99),
            ..Candidate::default()
        };
        let mut offer = [first, second, third, fourth];
        let result = decide(&offer);
        assert_eq!(result[3].choice, Choice::Preferred);
        assert_eq!(result[3].candidate_id, Some(4));
        offer[1] = Candidate::default();
        let result = decide(&offer);
        assert_eq!(result[1].candidate_id, None);
        assert_eq!(result[3].candidate_id, Some(4));
        assert!(result
            .iter()
            .all(|decision| decision.choice != Choice::Preferred));
    }

    fn rate(value: f64, games: u64) -> Rate {
        Rate {
            value,
            games: Some(games),
            wins: None,
        }
    }
    fn row(required: &[u32], value: f64) -> Combination {
        Combination {
            required: required.to_vec(),
            rate: rate(value, 10_000),
        }
    }
    fn cards() -> [Candidate; 3] {
        std::array::from_fn(|i| Candidate {
            id: Some(i as u32 + 1),
            score: Some(0.9 - i as f64 * 0.1),
            overall: Some(rate(0.45 - i as f64 * 0.01, 10_000)),
            ..Default::default()
        })
    }
    fn preferred(decisions: &[Decision; 3]) -> Option<u32> {
        let winners: Vec<_> = decisions
            .iter()
            .filter(|d| d.choice == Choice::Preferred)
            .collect();
        assert!(winners.len() <= 1);
        winners.first().and_then(|d| d.candidate_id)
    }
    fn no_negative(decisions: &[Decision; 3]) {
        assert!(decisions.iter().all(|d| d.choice != Choice::NotAdvised));
    }

    #[test]
    fn rates_below_a_hero_reference_are_not_a_veto_or_a_negative_recommendation() {
        let cards = cards();
        // Hero reference is deliberately not an input to the choice engine.
        assert!(cards.iter().all(|c| c.overall.unwrap().value < 0.55));
        let result = decide(&cards);
        assert_eq!(preferred(&result), Some(1));
        assert_eq!(result[0].reason, Reason::OverallRank);
        no_negative(&result);
    }

    #[test]
    fn complete_supported_stages_can_override_source_order() {
        let mut cards = cards();
        for (c, value) in cards.iter_mut().zip([0.6, 0.8, 0.5]) {
            c.stages = [Some(rate(value, 10_000)); 4];
        }
        let result = decide(&cards);
        assert_eq!(preferred(&result), Some(2));
        assert_eq!(result[1].reason, Reason::StageAdvantage { other: 1 });
        assert_eq!(result[0].choice, Choice::NotAdvised);
        assert_eq!(result[2].choice, Choice::NotAdvised);
        assert!(result
            .iter()
            .all(|d| d.stage.pattern == StagePattern::Consistent));
    }

    #[test]
    fn stage_contrast_keeps_complete_consistency_and_card_position_symmetry() {
        let mut original = cards();
        for (card, value) in original.iter_mut().zip([0.6, 0.8, 0.5]) {
            card.stages = [Some(rate(value, 10_000)); 4];
        }
        let expected = stage_contrast(&original[1], &original[0]).unwrap();
        assert_eq!(expected.other, 1);
        assert_eq!(expected.orders, [Some(Ordering::Greater); 4]);
        assert_eq!(expected.consistent_order(), Some(Ordering::Greater));
        assert!(!expected.is_reversal());
        let reverse = stage_contrast(&original[0], &original[1]).unwrap();
        assert_eq!(reverse.other, 2);
        assert_eq!(
            reverse.orders,
            expected.orders.map(|o| o.map(Ordering::reverse))
        );
        assert_eq!(reverse.consistent_order(), Some(Ordering::Less));
        assert!(!reverse.is_reversal());

        let by_id = |result: [Decision; 3]| {
            result
                .into_iter()
                .map(|d| (d.candidate_id.unwrap(), d))
                .collect::<BTreeMap<_, _>>()
        };
        let decisions = by_id(decide(&original));
        for positions in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            let reordered = positions.map(|i| original[i].clone());
            let a = reordered.iter().find(|c| c.id == Some(2)).unwrap();
            let b = reordered.iter().find(|c| c.id == Some(1)).unwrap();
            assert_eq!(stage_contrast(a, b), Some(expected.clone()));
            assert_eq!(by_id(decide(&reordered)), decisions);
        }
    }

    #[test]
    fn stage_contrast_preserves_missing_small_and_inconclusive_periods() {
        let mut cards = cards();
        cards[0].stages = [Some(rate(0.8, 10_000)); 4];
        cards[1].stages = [Some(rate(0.6, 10_000)); 4];
        cards[0].stages[0] = Some(rate(0.8, MIN_COMPARISON_SAMPLES));
        cards[1].stages[1] = None;
        cards[0].stages[2] = Some(rate(0.8, MIN_COMPARISON_SAMPLES - 1));
        cards[1].stages[3] = Some(rate(0.79, 10_000));
        let contrast = stage_contrast(&cards[0], &cards[1]).unwrap();
        assert_eq!(contrast.orders, [Some(Ordering::Greater), None, None, None]);
        assert_eq!(contrast.consistent_order(), None);
        assert!(!contrast.is_reversal());
        cards[0].stages[0] = None;
        assert_eq!(stage_contrast(&cards[0], &cards[1]), None);
    }

    #[test]
    fn stage_contrast_reports_partial_reversal_without_inventing_full_support() {
        let mut cards = cards();
        cards[0].stages = [Some(rate(0.8, 10_000)), None, Some(rate(0.6, 10_000)), None];
        cards[1].stages = [Some(rate(0.6, 10_000)), None, Some(rate(0.8, 10_000)), None];
        let contrast = stage_contrast(&cards[0], &cards[1]).unwrap();
        assert_eq!(
            contrast.orders,
            [Some(Ordering::Greater), None, Some(Ordering::Less), None]
        );
        assert!(contrast.is_reversal());
        assert_eq!(contrast.consistent_order(), None);
        let reverse = stage_contrast(&cards[1], &cards[0]).unwrap();
        assert_eq!(
            reverse.orders,
            contrast.orders.map(|o| o.map(Ordering::reverse))
        );
        assert!(reverse.is_reversal());
        let result = decide(&cards);
        assert_eq!(preferred(&result), Some(1));
        assert_eq!(result[0].stage.pattern, StagePattern::Reversal);
        no_negative(&result);
    }

    #[test]
    fn stage_contrast_requires_distinct_identified_candidates() {
        let mut cards = cards();
        cards[0].stages = [Some(rate(0.8, 10_000)); 4];
        cards[1].stages = [Some(rate(0.6, 10_000)); 4];
        for id in [None, Some(0), cards[0].id] {
            cards[1].id = id;
            assert_eq!(stage_contrast(&cards[0], &cards[1]), None);
            assert_eq!(stage_contrast(&cards[1], &cards[0]), None);
        }
    }

    #[test]
    fn missing_small_or_overlapping_stage_evidence_cannot_override() {
        let mut full = cards();
        full[0].stages = [Some(rate(0.6, 10_000)); 4];
        full[1].stages = [Some(rate(0.8, 10_000)); 4];
        let mut missing = full.clone();
        missing[1].stages[3] = None;
        let result = decide(&missing);
        assert_eq!(preferred(&result), Some(1));
        assert_eq!(result[1].stage.pattern, StagePattern::Partial);
        no_negative(&result);
        let mut low = full;
        low[1].stages[3] = Some(rate(0.8, 499));
        let result = decide(&low);
        assert_eq!(preferred(&result), Some(1));
        assert_eq!(result[1].stage.pattern, StagePattern::LowSample);
        no_negative(&result);
        let mut overlap = cards();
        overlap[0].stages = [Some(rate(0.50, 500)); 4];
        overlap[1].stages = [Some(rate(0.52, 500)); 4];
        let result = decide(&overlap);
        assert_eq!(preferred(&result), Some(1));
        assert_eq!(result[1].stage.pattern, StagePattern::NoClearOrder);
        no_negative(&result);
    }

    #[test]
    fn stage_reversal_is_visible_without_guessing_a_current_stage() {
        let mut cards = cards();
        cards[0].stages = [0.6, 0.6, 0.8, 0.8].map(|p| Some(rate(p, 10_000)));
        cards[1].stages = [0.8, 0.8, 0.6, 0.6].map(|p| Some(rate(p, 10_000)));
        let contrast = stage_contrast(&cards[0], &cards[1]).unwrap();
        assert_eq!(
            contrast.orders,
            [
                Ordering::Less,
                Ordering::Less,
                Ordering::Greater,
                Ordering::Greater
            ]
            .map(Some)
        );
        assert!(contrast.is_reversal());
        assert_eq!(contrast.consistent_order(), None);
        let result = decide(&cards);
        assert_eq!(preferred(&result), Some(1));
        assert_eq!(result[0].stage.pattern, StagePattern::Reversal);
        assert_eq!(result[1].stage.pattern, StagePattern::Reversal);
        no_negative(&result);
    }

    #[test]
    fn only_current_combinations_with_identical_prerequisites_change_the_choice() {
        let mut cards = cards();
        cards[0].future = vec![row(&[90, 91], 0.5)];
        cards[1].future = vec![row(&[91, 90], 0.8)];
        assert_eq!(preferred(&decide(&cards)), Some(1));
        for c in &mut cards {
            c.current = std::mem::take(&mut c.future);
        }
        let result = decide(&cards);
        assert_eq!(preferred(&result), Some(2));
        assert_eq!(
            result[1].reason,
            Reason::ComboAdvantage {
                other: 1,
                required: vec![90, 91]
            }
        );
        assert_eq!(result[0].choice, Choice::NotAdvised);
        assert_eq!(result[2].choice, Choice::Optional);
        for c in &mut cards {
            c.future = std::mem::take(&mut c.current);
        }
        assert_eq!(preferred(&decide(&cards)), Some(1));
    }

    #[test]
    fn missing_or_different_combo_prerequisites_and_single_sided_strong_combos() {
        // Different prerequisites on both sides remain neutral (no cherry-picking).
        let mut cards = cards();
        cards[0].current = vec![row(&[90], 0.4)];
        cards[1].current = vec![row(&[91], 0.9)];
        let result = decide(&cards);
        assert_eq!(preferred(&result), Some(1));
        no_negative(&result);

        // Low-sample single-sided combo (< MIN_STATISTICAL_SAMPLES) does not override.
        cards[0].current.clear();
        cards[1].current = vec![Combination {
            required: vec![90],
            rate: rate(0.9, MIN_STATISTICAL_SAMPLES - 1),
        }];
        let result = decide(&cards);
        assert_eq!(preferred(&result), Some(1));
        no_negative(&result);

        // A strong one-sided combo can be advertised without changing the preferred card.
        let mut readme_case = [
            Candidate {
                id: Some(1),
                score: Some(0.62),
                overall: Some(rate(0.52, 1088)),
                current: vec![Combination {
                    required: vec![90],
                    rate: rate(0.62, 532),
                }],
                ..Default::default()
            },
            Candidate {
                id: Some(2),
                score: Some(0.72),
                overall: Some(rate(0.53, 199)),
                ..Default::default()
            },
            Candidate {
                id: Some(3),
                score: Some(0.82),
                overall: Some(rate(0.54, 1088)),
                ..Default::default()
            },
        ];
        // Make both opponents eligible for the advisory comparison.
        readme_case[1].overall = Some(rate(0.53, 300));
        let result = decide(&readme_case);
        assert_eq!(preferred(&result), Some(3));
        assert_eq!(result[0].choice, Choice::Conditional);
        no_negative(&result);

        // Only both sides' supported evidence under the same prerequisite can override.
        readme_case[1].current = vec![row(&[90], 0.44)];
        readme_case[2].current = vec![row(&[90], 0.45)];
        assert_eq!(preferred(&decide(&readme_case)), Some(1));
    }

    #[test]
    fn empirical_bayes_shrinkage_tier_and_reroll_suggestion() {
        // Small sample shrinks strongly toward baseline; large sample stays close to observed rate.
        let small = shrunk_rate(rate(0.70, 50), 0.50).unwrap();
        let large = shrunk_rate(rate(0.70, 5000), 0.50).unwrap();
        assert!(small > 0.55 && small < 0.58);
        assert!(large > 0.69 && large < 0.70);

        assert_eq!(Tier::classify(Some(0.85), Some(2.0)), Some(Tier::S));
        assert_eq!(Tier::classify(Some(0.60), Some(0.0)), Some(Tier::A));
        assert_eq!(Tier::classify(Some(0.30), Some(-1.0)), Some(Tier::B));
        assert_eq!(Tier::classify(Some(0.10), Some(-4.0)), Some(Tier::C));

        let weak = std::array::from_fn::<_, 3, _>(|i| Candidate {
            id: Some(i as u32 + 1),
            score: Some(0.20),
            overall: Some(rate(0.49, 1000)),
            ..Default::default()
        });
        assert!(suggest_reroll(&weak, Some(0.55)));
        let mut with_strong_card = weak.clone();
        with_strong_card[2].overall = Some(rate(0.56, 1000));
        assert!(!suggest_reroll(&with_strong_card, Some(0.55)));
        let mut with_strong_combo = weak;
        with_strong_combo[0].current = vec![Combination {
            required: vec![99],
            rate: rate(0.61, 400),
        }];
        assert!(!suggest_reroll(&with_strong_combo, Some(0.55)));
    }

    #[test]
    fn reroll_and_tier_require_known_samples_and_distinct_candidates() {
        let mut cards = std::array::from_fn::<_, 3, _>(|i| Candidate {
            id: Some(i as u32 + 1),
            score: Some(0.20),
            overall: Some(rate(0.40, 200)),
            ..Default::default()
        });
        assert!(suggest_reroll(&cards, Some(0.55)));
        assert_eq!(evaluate_tiers(&cards, [None; 3]), [Some(Tier::C); 3]);
        for games in [None, Some(199)] {
            cards[0].overall.as_mut().unwrap().games = games;
            assert!(!suggest_reroll(&cards, Some(0.55)));
            assert_eq!(evaluate_tiers(&cards, [Some(4.0); 3])[0], None);
        }
        cards[0].overall = Some(rate(0.40, 200));
        cards[0].id = cards[1].id;
        assert!(!suggest_reroll(&cards, Some(0.55)));
        assert_eq!(evaluate_tiers(&cards, [None; 3]), [None; 3]);
    }

    #[test]
    fn contradictory_prerequisite_groups_are_not_averaged_or_cherry_picked() {
        let mut cards = cards();
        cards[0].current = vec![row(&[90], 0.9), row(&[91], 0.4)];
        cards[1].current = vec![row(&[90], 0.5), row(&[91], 0.8)];
        let result = decide(&cards);
        assert_eq!(preferred(&result), Some(1));
        assert!(result
            .iter()
            .all(|d| d.reason == Reason::ConflictingEvidence));
        no_negative(&result);
    }

    #[test]
    fn confirmed_combo_is_more_specific_than_standalone_stage_history() {
        let mut cards = cards();
        cards[0].stages = [Some(rate(0.9, 10_000)); 4];
        cards[1].stages = [Some(rate(0.6, 10_000)); 4];
        cards[0].current = vec![row(&[90], 0.5)];
        cards[1].current = vec![row(&[90], 0.8)];
        let result = decide(&cards);
        assert_eq!(preferred(&result), Some(2));
        assert_eq!(
            result[1].reason,
            Reason::ComboAdvantage {
                other: 1,
                required: vec![90]
            }
        );
    }

    fn indirect_chain() -> [Candidate; 3] {
        let mut cards = cards();
        cards[0].score = None;
        cards[0].overall = None;
        cards[0].current = vec![row(&[90], 0.8)];
        cards[1].current = vec![row(&[90], 0.5), row(&[91], 0.8)];
        cards[2].current = vec![row(&[91], 0.5)];
        cards
    }

    #[test]
    fn different_prerequisite_paths_cannot_replace_a_missing_direct_comparison() {
        let result = decide(&indirect_chain());
        assert_eq!(preferred(&result), None);
        assert!(result.iter().all(|d| d.reason == Reason::MissingEvidence));
        no_negative(&result);
    }

    #[test]
    fn cycles_containing_both_source_and_context_edges_fall_back_to_source() {
        let mut cards = indirect_chain();
        cards[0].score = Some(0.5); // A > B via X, B > C via Y, C > A via source.
        let result = decide(&cards);
        assert_eq!(preferred(&result), Some(2));
        assert!(result
            .iter()
            .all(|d| d.reason == Reason::ConflictingEvidence));
        no_negative(&result);
    }

    #[test]
    fn missing_scores_are_not_ties_and_rates_do_not_invent_an_overall_rank() {
        let mut cards = cards();
        for (c, p) in cards.iter_mut().zip([0.7, 0.6, 0.5]) {
            c.score = None;
            c.overall = Some(rate(p, 10_000));
        }
        let result = decide(&cards);
        assert_eq!(preferred(&result), None);
        assert!(result
            .iter()
            .all(|d| d.choice == Choice::Optional && d.reason == Reason::MissingEvidence));
        for c in &mut cards {
            c.score = Some(0.5);
        }
        let result = decide(&cards);
        assert_eq!(preferred(&result), None);
        assert!(result.iter().all(|d| d.reason == Reason::ComparableTie));
    }

    #[test]
    fn incomplete_unknown_or_duplicate_offers_never_receive_a_gold_or_negative_choice() {
        for id in [None, Some(0), Some(2)] {
            let mut cards = cards();
            cards[2].id = id;
            cards[0].current = vec![row(&[90], 0.8)];
            cards[1].current = vec![row(&[90], 0.5)];
            let result = decide(&cards);
            assert_eq!(preferred(&result), None);
            no_negative(&result);
        }
        let mut cards = cards();
        cards[2] = Candidate {
            id: Some(3),
            ..Default::default()
        };
        let result = decide(&cards);
        assert_eq!(preferred(&result), None);
        assert_eq!(result[2].choice, Choice::Insufficient);
        no_negative(&result);
    }

    #[test]
    fn future_only_is_conditional_without_a_comparative_or_negative_claim() {
        let cards = std::array::from_fn(|i| Candidate {
            id: Some(i as u32 + 1),
            future: vec![row(&[90], 0.9 - i as f64 * 0.2)],
            ..Default::default()
        });
        let result = decide(&cards);
        assert_eq!(preferred(&result), None);
        assert!(result
            .iter()
            .all(|d| d.choice == Choice::Conditional && d.reason == Reason::FutureOnly));
    }

    #[test]
    fn comparison_thresholds_and_invalid_values_are_explicit() {
        assert_eq!(
            clear_order(rate(0.52, 100_000), rate(0.50, 100_000)),
            Some(Ordering::Greater)
        );
        assert_eq!(
            clear_order(rate(0.50, 100_000), rate(0.52, 100_000)),
            Some(Ordering::Less)
        );
        assert_eq!(
            clear_order(rate(0.519, 1_000_000), rate(0.5, 1_000_000)),
            None
        );
        assert_eq!(clear_order(rate(0.9, 499), rate(0.1, 10_000)), None);
        assert_eq!(
            clear_order(rate(0.9, 500), rate(0.1, 500)),
            Some(Ordering::Greater)
        );
        for invalid in [
            rate(f64::NAN, 10_000),
            rate(f64::INFINITY, 10_000),
            rate(1.1, 10_000),
            rate(-0.1, 10_000),
            rate(0.9, 0),
            Rate {
                value: 0.9,
                games: None,
                wins: None,
            },
            Rate {
                value: 0.9,
                games: Some(10_000),
                wins: Some(10_001),
            },
        ] {
            assert_eq!(clear_order(invalid, rate(0.1, 10_000)), None);
        }
        let mut cards = cards();
        cards[0].score = Some(f64::NAN);
        assert_eq!(preferred(&decide(&cards)), None);
    }

    #[test]
    fn explanation_and_selection_are_stable_under_card_and_combo_row_permutations() {
        let mut original = cards();
        for (c, p) in original.iter_mut().zip([0.5, 0.8, 0.4]) {
            c.current = vec![row(&[91, 90], p), row(&[92], p), row(&[93], p)];
        }
        let by_id = |result: [Decision; 3]| {
            result
                .into_iter()
                .map(|d| (d.candidate_id.unwrap(), d))
                .collect::<BTreeMap<_, _>>()
        };
        let expected = by_id(decide(&original));
        assert_eq!(
            expected[&2].reason,
            Reason::ComboAdvantage {
                other: 1,
                required: vec![90, 91]
            }
        );
        for order in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            let shuffled = order.map(|i| {
                let mut c = original[i].clone();
                c.current.reverse();
                for row in &mut c.current {
                    row.required.reverse();
                }
                c
            });
            assert_eq!(by_id(decide(&shuffled)), expected);
        }
    }

    #[test]
    fn malformed_prerequisites_never_supply_contextual_edges() {
        for required in [vec![], vec![0], vec![2], vec![90, 90], vec![90, 91, 92, 93]] {
            let mut cards = cards();
            cards[0].current = vec![row(&required, 0.4)];
            cards[1].current = vec![row(&required, 0.9)];
            let result = decide(&cards);
            assert_eq!(preferred(&result), Some(1));
            no_negative(&result);
        }
    }

    #[test]
    fn frozen_aramkit_rows_replay_confirmed_prerequisites_without_predicting_an_offer() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../tests/fixtures/aramkit-16.22-kaisa-combos.json"
        ))
        .unwrap();
        assert_eq!(fixture["source"]["dataDate"], "2026-11-12");
        assert_eq!(fixture["source"]["subset"], true);
        // Mixed rarities: an evidence replay, not a claim this was a real same-screen offer.
        assert_eq!(fixture["resources"][0]["rarity"], "prismatic");
        assert_eq!(fixture["resources"][1]["rarity"], "gold");
        let total = fixture["source"]["sourceAugmentRows"].as_f64().unwrap();
        let build = |confirmed: bool| {
            std::array::from_fn(|i| {
                let raw = &fixture["overallRows"][i];
                let pair = &fixture["combinationRows"][i];
                let id = raw["id"].as_u64().unwrap() as u32;
                let combination = Combination {
                    required: pair["augmentIds"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_u64().unwrap() as u32)
                        .filter(|other| *other != id)
                        .collect(),
                    rate: rate(
                        pair["winRate"].as_f64().unwrap(),
                        pair["sampleCount"].as_u64().unwrap(),
                    ),
                };
                Candidate {
                    id: Some(id),
                    score: Some((total - raw["rank"].as_f64().unwrap()) / (total - 1.)),
                    overall: Some(rate(
                        raw["winRate"].as_f64().unwrap(),
                        raw["sampleCount"].as_u64().unwrap(),
                    )),
                    current: if confirmed {
                        vec![combination.clone()]
                    } else {
                        vec![]
                    },
                    future: if confirmed { vec![] } else { vec![combination] },
                    ..Default::default()
                }
            })
        };
        let before = decide(&build(false));
        assert_eq!(preferred(&before), Some(1029));
        no_negative(&before);
        let confirmed = build(true);
        assert_eq!(confirmed[0].current[0].rate, rate(0.6505, 26_552));
        assert_eq!(confirmed[2].current[0].rate, rate(0.6276, 42_545));
        assert_eq!(
            clear_order(confirmed[0].current[0].rate, confirmed[1].current[0].rate),
            None
        );
        let after = decide(&confirmed);
        assert_eq!(preferred(&after), Some(1004));
        assert_eq!(
            after[0].reason,
            Reason::ComboAdvantage {
                other: 1029,
                required: vec![3086]
            }
        );
        assert_eq!(after[1].choice, Choice::Optional);
        assert_eq!(after[2].choice, Choice::NotAdvised);
        assert_eq!(decide(&build(false)), before);
    }
}
