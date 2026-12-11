//! Hero-specific augment badges computed solely from the loaded snapshot.
use crate::{combination_routes, Prepared, Scope};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};

#[derive(Clone, Debug, PartialEq)]
pub struct SignatureTag {
    pub augment_id: u32,
    pub rarity: u8,
    pub hidden_gem: bool,
    pub score: f64,
    pub delta_points: f64,
    pub specificity_points: f64,
    pub pick_affinity: f64,
    pub combo_peak: Option<f64>,
    pub combo_count: u8,
    pub badge: String,
    pub callout: String,
}

fn augment_id(row: &Value) -> Option<u32> {
    u32::try_from(row["id"].as_u64()?).ok().filter(|id| *id > 0)
}

fn rate(value: &Value) -> Option<f64> {
    value.as_f64().filter(|r| (0.0..=1.0).contains(r))
}

#[derive(Default)]
struct Combos {
    peak: Option<f64>,
    count: u8,
}

fn combos(rows: &[Value], ordinary: &BTreeSet<u32>) -> HashMap<u32, Combos> {
    let mut distinct = HashMap::<Vec<u32>, f64>::new();
    for row in rows {
        // Match the single-card 500-game sample floor so low-sample combo peaks cannot inflate scores.
        if row["sampleCount"].as_u64().is_none_or(|n| n < 500) {
            continue;
        }
        if let Some((ids, win)) =
            combination_routes::members(row, ordinary).zip(rate(&row["winRate"]))
        {
            let peak = distinct.entry(ids).or_insert(win);
            *peak = peak.max(win);
        }
    }
    let mut by_augment = HashMap::<u32, Combos>::new();
    for (ids, win) in distinct {
        for id in ids {
            let combo = by_augment.entry(id).or_default();
            combo.peak = Some(combo.peak.map_or(win, |peak| peak.max(win)));
            combo.count = combo.count.saturating_add(1);
        }
    }
    by_augment
}

fn tag(
    augment_id: u32,
    hero_win: f64,
    row: &Value,
    global: &Value,
    combos: Option<&Combos>,
) -> Option<SignatureTag> {
    let rarity = global["rarity"].as_u64().filter(|r| *r <= 2)? as u8;
    let stats = &row["stats"];
    if row["enabled"] == false || stats["games"].as_u64()? < 500 {
        return None;
    }
    let augment_win = rate(&stats["winRate"])?;
    let global_win = rate(&global["stats"]["winRate"])?;
    let delta = augment_win - hero_win;
    let delta_points = delta * 100.0;
    let specificity_points = (delta - (global_win - 0.5)) * 100.0;
    let pick_affinity = rate(&stats["pickRate"])? / rate(&global["stats"]["pickRate"])?.max(0.001);
    // Inclusive thresholds account for rounding when subtracting fractional rates.
    let tolerance = f64::EPSILON * 100.0;
    let specific = specificity_points + tolerance >= 2.5;
    if delta_points + tolerance < 3.0
        || !(specific || pick_affinity >= 8.0 && delta_points + tolerance >= 4.0)
    {
        return None;
    }

    let combo_peak = combos.and_then(|c| c.peak);
    let combo_count = combos.map_or(0, |c| c.count);
    // Reward only the observed lift over this hero's standalone augment rate.
    let combo_peak_lift_bonus =
        combo_peak.map_or(0.0, |peak| (peak - augment_win).max(0.0) * 100.0);
    let score = delta_points * 1.1
        + specificity_points.max(0.0)
        + pick_affinity.min(5.0) * 1.2
        + combo_peak_lift_bonus
        + f64::from(combo_count.min(4)) * 0.8;
    let hidden_gem = rarity < 2;
    let badge = if hidden_gem {
        "隐藏神卡"
    } else {
        "本命爽局"
    }
    .into();
    let callout = if specific {
        match combo_peak {
            Some(peak) => format!("本英雄专属强卡 · 搭组合{:.1}%", peak * 100.0),
            None => format!("本英雄专属强卡 · 胜率{delta_points:+.1}%"),
        }
    } else if hidden_gem {
        let tier = if rarity == 0 { "银" } else { "金" };
        format!("{tier}阶隐藏神卡 · 本英雄热门核心")
    } else {
        format!("本英雄热门核心 · 胜率{delta_points:+.1}%")
    };
    Some(SignatureTag {
        augment_id,
        rarity,
        hidden_gem,
        score,
        delta_points,
        specificity_points,
        pick_affinity,
        combo_peak,
        combo_count,
        badge,
        callout,
    })
}

/// Returns at most four badges, with at most two from each rarity. Incomplete
/// snapshots produce no badges. In a loaded table, incomplete rows are skipped.
pub fn for_champion(data: &Prepared, champion_id: u32) -> HashMap<u32, SignatureTag> {
    if champion_id == 0 || data.scope() == Scope::Ocr {
        return HashMap::new();
    }
    let Some((hero_win, hero_rows, globals, combo_rows)) = (|| {
        let hero = data.champion_shard(champion_id).ok()?;
        let empty: &[Value] = &[];
        Some((
            rate(&hero["champion"]["stats"]["winRate"])?,
            hero["augments"].as_array()?,
            data.document("augments.json")?["data"].as_array()?,
            hero["aramkitReference"]["augmentCombinations"]
                .as_array()
                .map_or(empty, Vec::as_slice),
        ))
    })() else {
        return HashMap::new();
    };
    let globals: HashMap<_, _> = globals
        .iter()
        .filter(|row| row["enabled"] != false && row["rarity"].as_u64().is_some_and(|r| r <= 2))
        .filter_map(|row| Some((augment_id(row)?, row)))
        .collect();
    let ordinary = globals.keys().copied().collect();
    let combos = combos(combo_rows, &ordinary);
    let mut tags: Vec<_> = hero_rows
        .iter()
        .filter_map(|row| {
            let id = augment_id(row)?;
            tag(id, hero_win, row, globals.get(&id)?, combos.get(&id))
        })
        .collect();
    tags.sort_unstable_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(a.augment_id.cmp(&b.augment_id))
    });

    let mut by_rarity = [0; 3];
    let mut selected = HashMap::new();
    for tag in tags {
        let count = &mut by_rarity[usize::from(tag.rarity)];
        if *count < 2 && !selected.contains_key(&tag.augment_id) {
            *count += 1;
            selected.insert(tag.augment_id, tag);
            if selected.len() == 4 {
                break;
            }
        }
    }
    selected
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Locale, Source};
    use serde_json::json;

    const HERO: u32 = 145;
    const SHARD: &str = "champion-shards/group-a.json";

    fn global(id: u32, rarity: u8, win: f64, pick: f64) -> Value {
        json!({"id":id,"rarity":rarity,"enabled":true,"stats":{"winRate":win,"pickRate":pick}})
    }

    fn local(id: u32, games: u64, win: f64, pick: f64) -> Value {
        json!({"id":id,"stats":{"games":games,"winRate":win,"pickRate":pick}})
    }

    fn snapshot(globals: Vec<Value>, augments: Vec<Value>, combinations: Value) -> Prepared {
        Prepared {
            locale: Locale::ZhCn,
            version: "16.23".into(),
            source: Source::Cache,
            scope: Scope::Champion(HERO),
            documents: [
                ("augments.json".into(), json!({"data":globals})),
                (
                    SHARD.into(),
                    json!({"champions":{HERO.to_string():{
                        "champion":{"id":HERO,"stats":{"winRate":0.5}},
                        "augments":augments,
                        "aramkitReference":{"augmentCombinations":combinations}
                    }}}),
                ),
            ]
            .into(),
            catalog: HashMap::new(),
            mechanisms: None,
            current_augments: false,
        }
    }

    #[test]
    fn selects_specific_cards_and_affinity_gems_over_a_generic_stat_stick() {
        let data = snapshot(
            vec![
                global(1, 2, 0.57, 0.1),
                global(2, 2, 0.52, 0.1),
                global(3, 0, 0.535, 0.0),
                global(4, 1, 0.5, 0.1),
            ],
            vec![
                local(1, 1000, 0.58, 0.1),
                local(2, 500, 0.59, 0.2),
                local(3, 500, 0.54, 0.02),
                local(4, 500, 0.53, 0.1),
            ],
            json!([]),
        );
        let tags = for_champion(&data, HERO);
        assert_eq!(tags.len(), 3);
        assert!(!tags.contains_key(&1));
        assert_eq!(tags[&2].badge, "本命爽局");
        assert!(!tags[&2].hidden_gem);
        assert!((tags[&2].delta_points - 9.0).abs() < 1e-10);
        assert!((tags[&2].specificity_points - 7.0).abs() < 1e-10);
        for id in [3, 4] {
            assert!(tags[&id].hidden_gem);
            assert_eq!(tags[&id].badge, "隐藏神卡");
        }
        assert_eq!(tags[&3].pick_affinity, 20.0);
        assert_eq!(tags[&3].callout, "银阶隐藏神卡 · 本英雄热门核心");
        assert!(tags.values().all(|tag| tag.callout.chars().count() <= 18));
    }

    #[test]
    fn combination_peak_and_count_use_distinct_valid_rows_and_the_score_caps_count() {
        let mut rows: Vec<_> = (2..=6)
            .map(|id| json!({"augmentIds":[1,id],"sampleCount":500,"winRate":0.60}))
            .collect();
        rows.extend([
            json!({"augmentIds":[2,1],"sampleCount":500,"winRate":0.691}),
            json!({"augmentIds":[1,3],"sampleCount":499,"winRate":0.99}),
            json!({"augmentIds":[1,4],"sampleCount":500,"winRate":1.1}),
            json!({"augmentIds":[1,1],"sampleCount":500,"winRate":0.99}),
            json!({"augmentIds":[1,99],"sampleCount":500,"winRate":0.99}),
        ]);
        let data = snapshot(
            (1..=6).map(|id| global(id, 2, 0.5, 0.02)).collect(),
            vec![local(1, 500, 0.6, 0.4)],
            json!(rows),
        );
        let tags = for_champion(&data, HERO);
        let tag = &tags[&1];
        assert_eq!(tag.combo_count, 5);
        assert_eq!(tag.combo_peak, Some(0.691));
        assert!((tag.score - (11.0 + 10.0 + 6.0 + 9.1 + 3.2)).abs() < 1e-10);
        assert_eq!(tag.callout, "本英雄专属强卡 · 搭组合69.1%");
    }

    #[test]
    fn gates_are_inclusive_and_a_lower_combo_win_does_not_reduce_the_score() {
        let data = snapshot(
            vec![
                global(1, 1, 0.505, 0.1),
                global(2, 1, 0.506, 0.1),
                global(3, 0, 0.56, 0.05),
                global(4, 0, 0.56, 0.05),
                global(5, 2, 0.46, 0.001),
            ],
            vec![
                local(1, 500, 0.53, 0.2),
                local(2, 500, 0.53, 0.2),
                local(3, 500, 0.54, 0.4),
                local(4, 500, 0.539, 0.4),
                local(5, 500, 0.529, 0.9),
            ],
            json!([{"augmentIds":[1,3],"sampleCount":500,"winRate":0.51}]),
        );
        let tags = for_champion(&data, HERO);
        assert_eq!(tags.keys().copied().collect::<BTreeSet<_>>(), [1, 3].into());
        assert!((tags[&1].score - (3.0 * 1.1 + 2.5 + 2.0 * 1.2 + 0.8)).abs() < 1e-10);
        assert!((tags[&3].score - (4.0 * 1.1 + 5.0 * 1.2 + 0.8)).abs() < 1e-10);
    }

    #[test]
    fn scarcity_keeps_two_per_rarity_and_four_overall_with_stable_ties() {
        let data = snapshot(
            (1..=9)
                .map(|id| global(id, ((id - 1) / 3) as u8, 0.5, 0.1))
                .collect(),
            (1..=9)
                .rev()
                .map(|id| local(id, 500, if id < 7 { 0.6 } else { 0.55 }, 0.1))
                .collect(),
            json!([]),
        );
        let tags = for_champion(&data, HERO);
        assert_eq!(
            tags.keys().copied().collect::<BTreeSet<_>>(),
            [1, 2, 4, 5].into()
        );
    }

    #[test]
    fn missing_or_partial_snapshots_and_incomplete_rows_are_safe() {
        let mut data = snapshot(
            vec![
                global(1, 0, 0.5, 0.1),
                global(2, 0, 0.5, 0.1),
                global(3, 4, 0.5, 0.1),
            ],
            vec![
                local(1, 499, 0.6, 0.1),
                local(2, 500, 0.6, -0.1),
                local(3, 500, 0.6, 0.1),
                local(4, 500, 0.6, 0.1),
            ],
            json!([]),
        );
        assert!(for_champion(&data, HERO).is_empty());
        assert!(for_champion(&data, 21).is_empty());
        data.documents.get_mut(SHARD).unwrap()["champions"][HERO.to_string()]["augments"][0]
            ["stats"]["games"] = json!(500);
        assert_eq!(for_champion(&data, HERO)[&1].combo_peak, None);
        data.scope = Scope::Ocr;
        assert!(for_champion(&data, HERO).is_empty());
        // Missing combo table gracefully keeps standalone single-card signature badges.
        data.scope = Scope::Full;
        data.documents.get_mut(SHARD).unwrap()["champions"][HERO.to_string()]["aramkitReference"] =
            Value::Null;
        assert!(for_champion(&data, HERO).contains_key(&1));
        data.documents.clear();
        assert!(for_champion(&data, HERO).is_empty());
    }
}
