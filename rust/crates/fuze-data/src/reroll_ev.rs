//! Reroll advice from the observed, same-rarity champion pool.
use crate::contextual_advice::{shrunk_rate, MIN_STATISTICAL_SAMPLES};
use crate::decision_evidence::Rate;
use crate::signature_augments::SignatureTag;
use crate::{Prepared, Scope};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq)]
pub struct PoolCard {
    pub id: u32,
    pub rarity: u8,
    pub rate: Rate,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChampionPool {
    pub baseline: f64,
    pub cards: Vec<PoolCard>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RerollAdvice {
    pub should_reroll: bool,
    pub expected_best: f64,
    pub current_best: f64,
    pub ev_gain_points: f64,
    pub remaining_pool: usize,
    pub remaining_signatures: usize,
    pub sig_hit_prob: f64,
    pub label: String,
}

fn id(row: &Value) -> Option<u32> {
    u32::try_from(row["id"].as_u64()?).ok().filter(|n| *n > 0)
}

fn win_rate(stats: &Value) -> Option<f64> {
    stats["winRate"]
        .as_f64()
        .filter(|r| (0.0..=1.0).contains(r))
}

pub fn champion_pool(data: &Prepared, champion_id: u32) -> ChampionPool {
    if champion_id == 0 || data.scope() == Scope::Ocr {
        return ChampionPool::default();
    }
    let Some((baseline, hero_augments, globals)) = (|| {
        let hero = data.champion_shard(champion_id).ok()?;
        Some((
            win_rate(&hero["champion"]["stats"])?,
            hero["augments"].as_array()?,
            data.document("augments.json")?["data"].as_array()?,
        ))
    })() else {
        return ChampionPool::default();
    };

    let rarities: HashMap<_, _> = globals
        .iter()
        .filter(|row| row["enabled"] != false)
        .filter_map(|row| Some((id(row)?, row["rarity"].as_u64().filter(|r| *r <= 2)? as u8)))
        .collect();
    let mut seen = HashSet::new();
    let cards = hero_augments
        .iter()
        .filter(|row| row["enabled"] != false)
        .filter_map(|row| {
            let id = id(row)?;
            let rarity = *rarities.get(&id)?;
            let stats = &row["stats"];
            let value = win_rate(stats)?;
            let games = stats["games"]
                .as_u64()
                .filter(|n| *n >= MIN_STATISTICAL_SAMPLES)?;
            seen.insert(id).then(|| PoolCard {
                id,
                rarity,
                rate: Rate {
                    value,
                    games: Some(games),
                    wins: stats["wins"].as_u64().filter(|w| *w <= games),
                },
            })
        })
        .collect();
    ChampionPool { baseline, cards }
}

pub fn evaluate(
    pool: &ChampionPool,
    offered_ids: &[u32],
    owned_ids: &[u32],
    signatures: &HashMap<u32, SignatureTag>,
    has_strong_active_combo: bool,
) -> Option<RerollAdvice> {
    let k = offered_ids.len();
    if !(3..=4).contains(&k) {
        return None;
    }
    let rarity = pool.cards.iter().find(|c| c.id == offered_ids[0])?.rarity;
    let mut current_best: f64 = 0.0;
    for (i, id) in offered_ids.iter().enumerate() {
        if *id == 0 || offered_ids[..i].contains(id) {
            return None;
        }
        let card = pool
            .cards
            .iter()
            .find(|c| c.id == *id && c.rarity == rarity)?;
        current_best = current_best.max(shrunk_rate(card.rate, pool.baseline)?);
    }

    let mut remaining = Vec::new();
    let mut remaining_signatures = 0;
    for card in &pool.cards {
        if card.rarity != rarity || offered_ids.contains(&card.id) || owned_ids.contains(&card.id) {
            continue;
        }
        remaining.push(shrunk_rate(card.rate, pool.baseline)?);
        remaining_signatures += usize::from(
            signatures
                .get(&card.id)
                .is_some_and(|tag| tag.rarity == rarity),
        );
    }
    let m = remaining.len();
    if m < 6 || m < k {
        return None;
    }
    remaining.sort_unstable_by(f64::total_cmp);

    // Start with C(m-1, k-1) / C(m, k) = k/m, then walk down using
    // C(i-1, k-1) / C(i, k-1) = (i-k+1)/i. All weights stay in [0, 1].
    let mut weight = k as f64 / m as f64;
    let mut expected_best = 0.0;
    for i in (k - 1..m).rev() {
        expected_best += weight * remaining[i];
        weight *= (i - (k - 1)) as f64 / i as f64;
    }
    let non_signatures = m - remaining_signatures;
    let sig_hit_prob = if non_signatures < k {
        1.0
    } else {
        1.0 - (0..k)
            .map(|i| (non_signatures - i) as f64 / (m - i) as f64)
            .product::<f64>()
    };

    let ev_gain_points = (expected_best - current_best) * 100.0;
    // Keep inclusive thresholds stable when subtracting fractional rates.
    let points_tolerance = f64::EPSILON * 100.0;
    let should_reroll = !has_strong_active_combo
        && !offered_ids.iter().any(|id| signatures.contains_key(id))
        && (ev_gain_points + points_tolerance >= 2.5
            || (current_best <= pool.baseline - 0.025 + f64::EPSILON
                && ev_gain_points + points_tolerance >= 1.0));
    let label = if !should_reroll {
        String::new()
    } else if remaining_signatures > 0 {
        format!("· 建议重随 · 期望+{ev_gain_points:.1}% · 余{remaining_signatures}爽局")
    } else {
        format!("· 建议重随 · 期望+{ev_gain_points:.1}%")
    };
    Some(RerollAdvice {
        should_reroll,
        expected_best,
        current_best,
        ev_gain_points,
        remaining_pool: m,
        remaining_signatures,
        sig_hit_prob,
        label,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Locale, Source};
    use serde_json::json;

    fn card(id: u32, value: f64) -> PoolCard {
        PoolCard {
            id,
            rarity: 1,
            rate: Rate {
                value,
                games: Some(200),
                wins: None,
            },
        }
    }

    fn pool(k: u32) -> ChampionPool {
        let mut cards: Vec<_> = (1..=k).map(|id| card(id, 0.4)).collect();
        // Unsorted to exercise the order statistic rather than input order.
        cards.extend(
            (11..=16)
                .zip([0.6, 0.45, 0.55, 0.7, 0.65, 0.5])
                .map(|(id, win)| card(id, win)),
        );
        cards.push(card(17, 1.0)); // Already owned.
        cards.push(PoolCard {
            rarity: 2,
            ..card(18, 1.0)
        });
        ChampionPool {
            baseline: 0.5,
            cards,
        }
    }

    fn signature(id: u32, rarity: u8) -> SignatureTag {
        SignatureTag {
            augment_id: id,
            rarity,
            hidden_gem: false,
            score: 0.0,
            delta_points: 0.0,
            specificity_points: 0.0,
            pick_affinity: 0.0,
            combo_peak: None,
            combo_count: 0,
            badge: String::new(),
            callout: String::new(),
        }
    }

    fn assert_close(actual: f64, expected: f64) {
        assert!((actual - expected).abs() < 1e-12, "{actual} != {expected}");
    }

    fn assert_exact_distribution(k: u32, expected_raw: f64, signature_probability: f64) {
        let offered: Vec<_> = (1..=k).collect();
        let signatures = [(11, 1), (12, 1), (13, 0), (17, 1), (18, 2), (19, 1)]
            .map(|(id, rarity)| (id, signature(id, rarity)))
            .into();
        let advice = evaluate(&pool(k), &offered, &[17], &signatures, false).unwrap();
        assert_eq!(advice.remaining_pool, 6);
        assert_eq!(advice.remaining_signatures, 2);
        assert_close(advice.current_best, (0.4 * 2.0 + 0.5) / 3.0);
        assert_close(advice.expected_best, (expected_raw * 2.0 + 0.5) / 3.0);
        assert_close(advice.sig_hit_prob, signature_probability);
        assert_close(advice.ev_gain_points, (expected_raw - 0.4) * 200.0 / 3.0);
        assert!(advice.should_reroll);
        assert!(advice.label.ends_with(" · 余2爽局"));
    }

    #[test]
    fn exact_three_card_distribution() {
        assert_exact_distribution(3, (0.55 + 3.0 * 0.6 + 6.0 * 0.65 + 10.0 * 0.7) / 20.0, 0.8);
    }

    #[test]
    fn exact_four_card_distribution() {
        assert_exact_distribution(4, (0.6 + 4.0 * 0.65 + 10.0 * 0.7) / 15.0, 14.0 / 15.0);
    }

    #[test]
    fn offered_signature_vetoes_reroll_but_keeps_the_estimate() {
        let signatures = [(1, signature(1, 1))].into();
        let advice = evaluate(&pool(3), &[1, 2, 3], &[17], &signatures, false).unwrap();
        assert!(advice.ev_gain_points > 2.5);
        assert!(!advice.should_reroll && advice.label.is_empty());
        assert_eq!(advice.remaining_signatures, 0);
        assert_eq!(advice.sig_hit_prob, 0.0);
    }

    #[test]
    fn active_combo_vetoes_reroll_even_when_a_signature_hit_is_certain() {
        let signatures = (11..=14).map(|id| (id, signature(id, 1))).collect();
        let advice = evaluate(&pool(3), &[1, 2, 3], &[17], &signatures, true).unwrap();
        assert!(advice.ev_gain_points > 2.5);
        assert!(!advice.should_reroll && advice.label.is_empty());
        assert_eq!(advice.sig_hit_prob, 1.0);
    }

    #[test]
    fn invalid_or_mixed_offer_is_rejected() {
        for offer in [
            &[1, 2, 18][..],
            &[1, 2, 99],
            &[1, 2, 0],
            &[1, 2, 2],
            &[1, 2],
            &[1, 2, 3, 11, 12],
        ] {
            assert!(evaluate(&pool(3), offer, &[], &HashMap::new(), false).is_none());
        }
    }

    #[test]
    fn pool_below_six_after_exclusions_is_rejected() {
        assert!(evaluate(&pool(3), &[1, 2, 3], &[11, 17], &HashMap::new(), false).is_none());
    }

    #[test]
    fn weak_offers_use_the_lower_threshold_and_plain_label() {
        let mut weak = pool(3);
        for card in &mut weak.cards[3..9] {
            card.rate.value = 0.42;
        }
        let advice = evaluate(&weak, &[1, 2, 3], &[17], &HashMap::new(), false).unwrap();
        assert!(advice.should_reroll);
        assert_eq!(advice.label, "· 建议重随 · 期望+1.3%");
        weak.baseline = 0.42;
        let ordinary = evaluate(&weak, &[1, 2, 3], &[17], &HashMap::new(), false).unwrap();
        assert!(!ordinary.should_reroll && ordinary.label.is_empty());
    }

    #[test]
    fn threshold_includes_gains_that_round_just_below_two_and_a_half() {
        let mut pool = pool(3);
        for card in &mut pool.cards[..3] {
            card.rate.value = 0.48;
        }
        for card in &mut pool.cards[3..9] {
            card.rate.value = 0.5175;
        }
        let advice = evaluate(&pool, &[1, 2, 3], &[17], &HashMap::new(), false).unwrap();
        assert_close(advice.ev_gain_points, 2.5);
        assert!(advice.should_reroll);
    }

    #[test]
    fn loaded_pool_uses_hero_rates_and_eligible_global_rarities() {
        const SHARD: &str = "champion-shards/group.json";
        let mut data = Prepared {
            locale: Locale::ZhCn,
            version: "16.23".into(),
            source: Source::Cache,
            scope: Scope::Champion(145),
            documents: [
                (
                    SHARD.into(),
                    json!({"champions":{"145":{
                        "champion":{"stats":{"winRate":0.5}},
                        "augments":[
                            {"id":1,"stats":{"winRate":0.6,"games":200,"wins":120}},
                            {"id":1,"stats":{"winRate":0.9,"games":400}},
                            {"id":2,"stats":{"winRate":0.6,"games":199}},
                            {"id":3,"stats":{"winRate":0.6,"games":200}},
                            {"id":4,"stats":{"winRate":0.6,"games":200}},
                            {"id":5,"enabled":false,"stats":{"winRate":0.6,"games":200}},
                            {"id":6,"stats":{"winRate":0.6,"games":200}},
                            {"id":7,"stats":{"winRate":1.1,"games":200}},
                            {"id":8,"stats":{"winRate":0.7,"games":500}}
                        ]
                    }}}),
                ),
                (
                    "augments.json".into(),
                    json!({"data":[
                        {"id":1,"rarity":0,"stats":{"winRate":0.8}}, {"id":2,"rarity":0},
                        {"id":3,"rarity":0,"enabled":false}, {"id":4,"rarity":3},
                        {"id":5,"rarity":1}, {"id":7,"rarity":1}, {"id":8,"rarity":2,"enabled":true}
                    ]}),
                ),
            ]
            .into(),
            catalog: HashMap::new(),
            current_augments: false,
        };
        let actual = champion_pool(&data, 145);
        assert_eq!(actual.baseline, 0.5);
        assert_eq!(
            actual
                .cards
                .iter()
                .map(|c| (c.id, c.rarity))
                .collect::<Vec<_>>(),
            [(1, 0), (8, 2)]
        );
        assert_eq!(
            actual.cards[0].rate,
            Rate {
                value: 0.6,
                games: Some(200),
                wins: Some(120)
            }
        );
        assert_eq!(champion_pool(&data, 0), ChampionPool::default());
        assert_eq!(champion_pool(&data, 99), ChampionPool::default());
        data.scope = Scope::Ocr;
        assert_eq!(champion_pool(&data, 145), ChampionPool::default());
        data.scope = Scope::Champion(145);
        data.documents.get_mut(SHARD).unwrap()["champions"]["145"]["champion"]["stats"]
            ["winRate"] = json!(-0.1);
        assert_eq!(champion_pool(&data, 145), ChampionPool::default());
        data.documents.remove("augments.json");
        assert_eq!(champion_pool(&data, 145), ChampionPool::default());
    }
}
