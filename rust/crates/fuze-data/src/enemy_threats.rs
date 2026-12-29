//! Same-champion historical evidence only. Independent of offer ranking.
use crate::{
    combination_routes, contextual_advice::shrunk_rate, decision_evidence::Rate, Prepared,
};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreatKind {
    Single,
    Combo,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreatConfidence {
    Confirmed,
    SuspectedGroup,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EnemyThreatAlert {
    pub key: String,
    pub champion_id: u32,
    pub champion_name: String,
    pub kind: ThreatKind,
    pub confidence: ThreatConfidence,
    pub rarity: u8,
    pub augment_ids: Vec<u32>,
    pub augment_label: String,
    pub win_rate: f64,
    pub delta_points: f64,
    pub samples: u64,
    pub headline: String,
    pub detail: String,
}

struct Augment {
    name: String,
    rarity: u8,
}

#[derive(Clone, Copy)]
struct Evidence {
    rate: f64,
    delta: f64,
    samples: u64,
}

// Decimal percentage-point cutoffs are inclusive. Subtracting two f64 rates
// can put an exact boundary (e.g. 60% - 52%) a few ulps below its threshold.
fn meets_points(delta: f64, cutoff: f64) -> bool {
    delta + 100.0 * f64::EPSILON >= cutoff
}

impl Evidence {
    fn read(row: &Value, count: &str, baseline: f64) -> Option<Self> {
        let samples = row[count].as_u64()?;
        let rate = shrunk_rate(
            Rate {
                value: row["winRate"].as_f64()?,
                games: Some(samples),
                wins: None,
            },
            baseline,
        )?;
        Some(Self {
            rate,
            delta: (rate - baseline) * 100.0,
            samples,
        })
    }

    fn qualifies(self) -> bool {
        self.samples >= 300
            && ((self.rate >= 0.54 && meets_points(self.delta, 3.0))
                || (self.rate >= 0.58 && meets_points(self.delta, 2.0))
                || (self.rate >= 0.515 && meets_points(self.delta, 3.8))
                || (self.rate >= 0.50 && meets_points(self.delta, 5.0)))
    }

    fn strong(self) -> bool {
        self.samples >= 200 && self.rate >= 0.52 && meets_points(self.delta, 1.8)
    }
}

#[derive(Default)]
struct Hero {
    name: String,
    disabled: HashSet<u32>,
    cards: HashMap<u32, Evidence>,
    top: Vec<u32>,
    combos: Vec<(Vec<u32>, Evidence)>,
}

#[derive(Default)]
pub struct EnemyThreatCatalog {
    augments: HashMap<u32, Augment>,
    disabled: HashSet<u32>,
    champions: HashMap<String, u32>,
    heroes: HashMap<u32, Hero>,
}

fn id(row: &Value) -> Option<u32> {
    u32::try_from(row["id"].as_u64()?).ok().filter(|n| *n > 0)
}

fn rows(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

impl EnemyThreatCatalog {
    pub fn from_prepared(data: &Prepared) -> Self {
        let mut result = Self::default();
        let Some(resources) = data.document("augments.json") else {
            return result;
        };
        for row in rows(&resources["data"]) {
            let Some(id) = id(row) else { continue };
            if row["enabled"] == false {
                result.disabled.insert(id);
                continue;
            }
            let Some(rarity) = row["rarity"].as_u64().and_then(|n| u8::try_from(n).ok()) else {
                continue;
            };
            result.augments.insert(
                id,
                Augment {
                    name: row["name"].as_str().unwrap_or_default().to_owned(),
                    rarity,
                },
            );
        }
        let ordinary: BTreeSet<_> = result
            .augments
            .iter()
            .filter_map(|(&id, a)| (a.rarity <= 2 && !(3170..=3173).contains(&id)).then_some(id))
            .collect();
        for (path, doc) in &data.documents {
            if !path.starts_with("champion-shards/") {
                continue;
            }
            for (key, row) in doc["champions"].as_object().into_iter().flatten() {
                let champion = &row["champion"];
                let Some(cid) = id(champion) else { continue };
                if key.parse::<u32>() != Ok(cid) {
                    continue;
                }
                let Some(baseline) = champion["stats"]["winRate"].as_f64() else {
                    continue;
                };
                for name in [&champion["alias"], &champion["name"], &champion["title"]]
                    .into_iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    result.champions.insert(name.to_lowercase(), cid);
                }
                let mut hero = Hero {
                    name: champion["name"]
                        .as_str()
                        .or_else(|| champion["alias"].as_str())
                        .unwrap_or(key)
                        .to_owned(),
                    ..Default::default()
                };
                for card in rows(&row["augments"]) {
                    let Some(aid) = id(card).filter(|n| ordinary.contains(n)) else {
                        continue;
                    };
                    if card["enabled"] == false {
                        hero.disabled.insert(aid);
                    } else if let Some(stats) = Evidence::read(&card["stats"], "games", baseline) {
                        hero.cards.insert(aid, stats);
                    }
                }
                hero.top = hero
                    .cards
                    .iter()
                    .filter_map(|(&id, s)| s.qualifies().then_some(id))
                    .collect();
                let score = |id: &u32| {
                    let rate = hero.cards[id].rate;
                    (rate - 0.5) + (rate - baseline)
                };
                hero.top
                    .sort_unstable_by(|a, b| score(b).total_cmp(&score(a)).then(a.cmp(b)));
                hero.top.truncate(5);
                for combo in rows(&row["aramkitReference"]["augmentCombinations"]) {
                    let Some(ids) = combination_routes::members(combo, &ordinary) else {
                        continue;
                    };
                    let Some(stats) = Evidence::read(combo, "sampleCount", baseline) else {
                        continue;
                    };
                    if stats.samples < 200 || stats.rate < 0.575 || !meets_points(stats.delta, 6.0)
                    {
                        continue;
                    }
                    // Require measured evidence for every member, including non-top singles.
                    if ids.iter().all(|id| {
                        !hero.disabled.contains(id)
                            && hero.cards.get(id).is_some_and(|single| {
                                meets_points((stats.rate - single.rate) * 100.0, 1.8)
                            })
                    }) {
                        hero.combos.push((ids, stats));
                    }
                }
                hero.combos
                    .sort_by(|a, b| a.0.cmp(&b.0).then(b.1.samples.cmp(&a.1.samples)));
                hero.combos.dedup_by(|a, b| a.0 == b.0);
                result.heroes.insert(cid, hero);
            }
        }
        result
    }

    /// Heroes with a baseline, eligible singles, eligible combinations.
    pub fn coverage(&self) -> (usize, usize, usize) {
        (
            self.heroes.len(),
            self.heroes.values().map(|h| h.top.len()).sum(),
            self.heroes.values().map(|h| h.combos.len()).sum(),
        )
    }

    pub fn champion_id(&self, name: &str) -> Option<u32> {
        self.champions.get(&name.trim().to_lowercase()).copied()
    }

    fn candidates(&self, champion_id: u32, ids: &[u32], rarity: Option<u8>) -> Vec<u32> {
        let Some(hero) = self.heroes.get(&champion_id) else {
            return vec![];
        };
        // An absent gallery member is not evidence against that member.
        if ids
            .iter()
            .any(|id| !self.augments.contains_key(id) && !self.disabled.contains(id))
        {
            return vec![];
        }
        let mut filtered: Vec<_> = ids
            .iter()
            .copied()
            .filter(|id| {
                !hero.disabled.contains(id)
                    && self
                        .augments
                        .get(id)
                        .is_some_and(|a| rarity.is_none_or(|r| r == a.rarity))
            })
            .collect();
        filtered.sort_unstable();
        filtered.dedup();
        filtered
    }

    pub fn has_candidate(&self, champion_id: u32, ids: &[u32], rarity: Option<u8>) -> bool {
        !self.candidates(champion_id, ids, rarity).is_empty()
    }

    /// Unique artwork/rarity matches count for combos even without a single-card alert.
    pub fn confirmed_id(&self, champion_id: u32, ids: &[u32], rarity: Option<u8>) -> Option<u32> {
        match self.candidates(champion_id, ids, rarity).as_slice() {
            [id] => Some(*id),
            _ => None,
        }
    }

    pub fn evaluate_slot(
        &self,
        champion_id: u32,
        candidate_ids: &[u32],
        detected_rarity: Option<u8>,
    ) -> Option<EnemyThreatAlert> {
        let hero = self.heroes.get(&champion_id)?;
        let ids = self.candidates(champion_id, candidate_ids, detected_rarity);
        if !(1..=3).contains(&ids.len()) || !ids.iter().any(|id| hero.top.contains(id)) {
            return None;
        }
        let mut stats = *hero.cards.get(&ids[0])?;
        if ids.len() > 1 {
            for id in &ids {
                let s = hero.cards.get(id)?;
                if !s.strong() {
                    return None;
                }
                stats.rate = stats.rate.min(s.rate);
                stats.delta = stats.delta.min(s.delta);
                stats.samples = stats.samples.min(s.samples);
            }
        }
        Some(self.alert(champion_id, ThreatKind::Single, ids, stats))
    }

    pub fn evaluate_combos(
        &self,
        champion_id: u32,
        confirmed_ids: &[u32],
    ) -> Vec<EnemyThreatAlert> {
        let Some(hero) = self.heroes.get(&champion_id) else {
            return vec![];
        };
        hero.combos
            .iter()
            .filter(|(ids, _)| ids.iter().all(|id| confirmed_ids.contains(id)))
            .map(|(ids, s)| self.alert(champion_id, ThreatKind::Combo, ids.clone(), *s))
            .collect()
    }

    fn alert(
        &self,
        champion_id: u32,
        kind: ThreatKind,
        ids: Vec<u32>,
        stats: Evidence,
    ) -> EnemyThreatAlert {
        let champion_name = self.heroes[&champion_id].name.clone();
        let names: Vec<_> = ids
            .iter()
            .map(|id| {
                let name = &self.augments[id].name;
                if name.is_empty() {
                    id.to_string()
                } else {
                    name.clone()
                }
            })
            .collect();
        let (confidence, augment_label) = match kind {
            ThreatKind::Single if ids.len() > 1 => (
                ThreatConfidence::SuspectedGroup,
                format!("疑似「{}」", names.join(" / ")),
            ),
            _ => (ThreatConfidence::Confirmed, names.join(" + ")),
        };
        let headline = format!("{champion_name} · {augment_label}");
        let detail = format!(
            "校正胜率 {:.1}% · 高于英雄基准 {:.1} 个百分点 · {} 局",
            stats.rate * 100.0,
            stats.delta,
            stats.samples
        );
        EnemyThreatAlert {
            key: format!("{champion_id}:{kind:?}:{ids:?}"),
            champion_id,
            champion_name,
            kind,
            confidence,
            rarity: ids
                .iter()
                .map(|id| self.augments[id].rarity)
                .max()
                .unwrap_or_default(),
            augment_ids: ids,
            augment_label,
            win_rate: stats.rate,
            delta_points: stats.delta,
            samples: stats.samples,
            headline,
            detail,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn catalog(baseline: f64, cards: &[(u32, u64, f64)], combos: Value) -> EnemyThreatCatalog {
        let resources: Vec<_> = (1..=10)
            .chain([3170])
            .map(|n| {
                json!({
                    "id":n, "name":format!("卡{n}"), "enabled":n!=8,
                    "rarity":match n {7=>2, 9=>3, _=>1}
                })
            })
            .collect();
        let cards: Vec<_> = cards
            .iter()
            .map(|&(id, games, wr)| {
                json!({
                    "id":id, "stats":{"games":games,"winRate":wr}
                })
            })
            .collect();
        EnemyThreatCatalog::from_prepared(&Prepared {
            locale: crate::Locale::ZhCn, version: "test".into(), source: crate::Source::Bundled,
            scope: crate::Scope::Full, catalog: Default::default(), mechanisms:None, current_augments:false,
            documents: [
                ("augments.json".into(),json!({"data":resources})),
                ("champion-shards/a.json".into(),json!({"champions":{"1":{
                    "champion":{"id":1,"name":"凯特琳","title":"皮城女警","alias":"Hero","stats":{"winRate":baseline}},
                    "augments":cards, "aramkitReference":{"augmentCombinations":combos}
                }}}))
            ].into()
        })
    }

    #[test]
    fn rejects_low_absolute_rate_small_samples_and_raw_only_thresholds() {
        for (hero, games, wr) in [
            (0.38, 5000, 0.49),
            (0.5, 299, 0.95),
            (0.5, 500, 0.53),
            (0.55, 500, 0.575),
            (0.58, 500, 0.598),
        ] {
            assert!(catalog(hero, &[(1, games, wr)], json!([]))
                .evaluate_slot(1, &[1], None)
                .is_none());
        }
        // Low-baseline hero hitting a massive +5.0% spike (>=50% shrunk) qualifies.
        let low = catalog(0.45, &[(1, 500, 0.52)], json!([]));
        assert!(low.evaluate_slot(1, &[1], None).is_some());
        // Lower-baseline hero (e.g. Jayce 48.2% -> 52.2% +4.0pp) qualifies via >=51.5% & +3.8pp.
        let jayce = catalog(0.482, &[(1, 10000, 0.522)], json!([]));
        assert!(jayce.evaluate_slot(1, &[1], None).is_some());
        // High-baseline S-tier hero (e.g. Yasuo 59.3% -> 61.3% +2.0pp) qualifies via >=58% & +2.0pp.
        let yasuo = catalog(0.593, &[(1, 10000, 0.614)], json!([]));
        assert!(yasuo.evaluate_slot(1, &[1], None).is_some());

        let c = catalog(0.56, &[(1, 500, 0.61)], json!([]));
        let a = c.evaluate_slot(1, &[1], None).unwrap();
        assert!((a.win_rate - (305.0 + 56.0) / 600.0).abs() < 1e-10);
        assert!((a.delta_points - 100.0 * (a.win_rate - 0.56)).abs() < 1e-10);
        assert_eq!(a.confidence, ThreatConfidence::Confirmed);
        assert_eq!(c.champion_id("HERO"), Some(1));
        assert_eq!(c.champion_id("凯特琳"), Some(1));
        assert_eq!(c.champion_id("皮城女警"), Some(1));
    }

    #[test]
    fn top_five_are_sorted_by_adjusted_score_then_id() {
        let c = catalog(
            0.5,
            &[
                (5, 500, 0.65),
                (4, 500, 0.65),
                (3, 500, 0.65),
                (2, 500, 0.65),
                (1, 500, 0.64),
                (6, 5000, 0.64),
            ],
            json!([]),
        );
        assert_eq!(c.heroes[&1].top, [6, 2, 3, 4, 5]);
        assert!(c.evaluate_slot(1, &[1], None).is_none());
    }

    #[test]
    fn shared_artwork_requires_every_member_to_have_strong_evidence() {
        let c = catalog(
            0.50,
            &[
                (1, 500, 0.62),
                (2, 200, 0.55),
                (3, 199, 0.65),
                (4, 600, 0.51),
                (5, 500, 0.54),
                (7, 500, 0.50),
            ],
            json!([]),
        );
        let a = c.evaluate_slot(1, &[2, 1, 1, 7, 8], Some(1)).unwrap();
        assert_eq!(a.confidence, ThreatConfidence::SuspectedGroup);
        assert_eq!(a.augment_label, "疑似「卡1 / 卡2」");
        assert_eq!(a.samples, 200);
        assert!((a.win_rate - (110.0 + 50.0) / 300.0).abs() < 1e-10);
        assert!(c.evaluate_slot(1, &[1, 2, 5], None).is_some());
        for ids in [
            vec![],
            vec![1, 3],
            vec![1, 4],
            vec![2, 5],
            vec![1, 6],
            vec![1, 2, 5, 6],
            vec![1, 7],
        ] {
            assert!(c.evaluate_slot(1, &ids, None).is_none());
        }
        assert_eq!(c.confirmed_id(1, &[1, 2], Some(1)), None);
        assert_eq!(c.confirmed_id(1, &[1, 999], Some(1)), None);
        assert_eq!(c.coverage(), (1, 1, 0));
        assert_eq!(c.confirmed_id(1, &[1, 7, 8], Some(1)), Some(1));
        assert!(c.evaluate_slot(1, &[1], Some(2)).is_none());
        assert_eq!(
            c.evaluate_slot(1, &[1, 7], Some(1)).unwrap().confidence,
            ThreatConfidence::Confirmed
        );
        let c = catalog(0.54, &[(1, 600, 0.65), (2, 500, 0.55)], json!([]));
        assert!(c.evaluate_slot(1, &[1, 2], None).is_none());
    }

    #[test]
    fn inclusive_combo_boundaries_after_shrinkage() {
        let combo = json!([{"augmentIds":[1,2],"sampleCount":200,"winRate":0.605}]);
        // Posterior combo rate: (121 + 51.5) / 300 = 0.575 exactly (+6.0% over 0.515 baseline).
        // Need single shrunk <= 0.557 -> for n=500, (500*best + 51.5)/600 = 0.557 => best = 0.5654.
        for (best, expected) in [(0.5654, 1), (0.5655, 0)] {
            let c = catalog(0.515, &[(1, 500, best), (2, 500, 0.53)], combo.clone());
            assert_eq!(c.evaluate_combos(1, &[1, 2]).len(), expected);
        }
    }

    #[test]
    fn combo_needs_every_confirmation_and_lift_over_best_component() {
        let cards = [
            (1, 500, 0.53),
            (2, 500, 0.54),
            (3, 500, 0.65),
            (4, 500, 0.58),
            (8, 500, 0.52),
            (9, 500, 0.52),
            (3170, 500, 0.51),
        ];
        let mut combos: Vec<_> = [
            vec![2, 1],
            vec![1, 2],
            vec![1, 3],
            vec![1, 1],
            vec![1, 6],
            vec![1, 8],
            vec![1, 9],
            vec![1, 3170],
            vec![1, 2, 3, 4, 5],
        ]
        .into_iter()
        .map(|ids| json!({"augmentIds":ids,"sampleCount":300,"winRate":0.66}))
        .collect();
        combos.push(json!({"augmentIds":[1,4],"sampleCount":199,"winRate":0.9}));
        combos.push(json!({"augmentIds":[2,4],"sampleCount":300,"winRate":0.59}));
        let c = catalog(0.5, &cards, json!(combos));
        assert!(c.evaluate_combos(1, &[1, 1]).is_empty());
        assert!(c.evaluate_slot(1, &[1], None).is_none());
        let alerts = c.evaluate_combos(1, &[1, 2, 3, 4, 5, 6, 8, 9, 3170]);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].augment_ids, [1, 2]);
        assert_eq!(alerts[0].kind, ThreatKind::Combo);
        assert_eq!(alerts[0].confidence, ThreatConfidence::Confirmed);
        assert!((alerts[0].win_rate - (198.0 + 50.0) / 400.0).abs() < 1e-10);
        let c = catalog(
            0.57,
            &cards,
            json!([{"augmentIds":[1,2],"sampleCount":300,"winRate":0.62}]),
        );
        assert!(c.evaluate_combos(1, &[1, 2]).is_empty());
    }
}
