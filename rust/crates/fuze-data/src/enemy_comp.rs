//! Matchup cues from the enemy champions and the loaded champion catalogue.
use crate::{team_comp, Prepared};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChampionMeta {
    pub id: u32,
    pub alias: String,
    pub name: String,
    pub roles: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChampionIndex {
    by_key: HashMap<String, ChampionMeta>,
}
impl ChampionIndex {
    pub fn is_empty(&self) -> bool {
        self.by_key.is_empty()
    }

    pub fn from_entries(entries: impl IntoIterator<Item = ChampionMeta>) -> Self {
        let mut by_key = HashMap::new();
        for meta in entries {
            if meta.id == 0 {
                continue;
            }
            if !meta.alias.trim().is_empty() {
                by_key.insert(meta.alias.trim().to_ascii_lowercase(), meta.clone());
            }
            if !meta.name.trim().is_empty() {
                by_key.insert(meta.name.trim().to_lowercase(), meta);
            }
        }
        Self { by_key }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnemyProfile {
    pub matched_count: usize,
    pub heavy_tank: bool,
    pub heavy_heal: bool,
    pub ap_heavy: bool,
    pub ad_heavy: bool,
    pub squishy_poke: bool,
    pub summary: String,
    pub tags: Vec<&'static str>,
}

const DISPLAY_NAME_PREFIX: &str = "game_character_displayname_";
const HIGH_SUSTAIN: &[&str] = &[
    "Soraka",
    "Sona",
    "Yuumi",
    "Milio",
    "Nami",
    "DrMundo",
    "Aatrox",
    "Vladimir",
    "Swain",
    "Warwick",
    "Briar",
    "Sylas",
    "Zac",
    "Kayn",
    "Fiddlesticks",
    "Illaoi",
    "Darius",
    "Maokai",
    "Taric",
    "Seraphine",
    "Senna",
];

pub fn champion_index(data: &Prepared) -> ChampionIndex {
    let Some(rows) = data
        .document("champions.json")
        .and_then(|v| v["data"].as_array())
    else {
        return ChampionIndex::default();
    };
    let roles = team_comp::champion_roles(data);
    let mut by_key = HashMap::new();
    for row in rows {
        let Some(id) = row["id"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0)
        else {
            continue;
        };
        let alias = row["alias"].as_str().unwrap_or_default().trim();
        let name = row["name"].as_str().unwrap_or_default().trim();
        let meta = ChampionMeta {
            id,
            alias: alias.into(),
            name: name.into(),
            roles: roles.get(&id).cloned().unwrap_or_default(),
        };
        for key in [alias, name].into_iter().filter(|s| !s.is_empty()) {
            by_key.insert(key.to_lowercase(), meta.clone());
        }
    }
    ChampionIndex { by_key }
}

pub fn analyze(enemy_names: &[String], index: &ChampionIndex) -> Option<EnemyProfile> {
    let mut ids = HashSet::new();
    let enemies = enemy_names
        .iter()
        .filter_map(|name| {
            let normalized = name.trim().to_lowercase();
            let key = normalized
                .strip_prefix(DISPLAY_NAME_PREFIX)
                .unwrap_or(&normalized)
                .trim();
            index.by_key.get(key)
        })
        .filter(|meta| ids.insert(meta.id))
        .take(5);
    let (mut matched_count, mut tanks, mut frontline, mut sustain) = (0, 0, 0, 0);
    let (mut ap_count, mut ad_count, mut mages, mut ranged) = (0, 0, 0, 0);
    for enemy in enemies {
        let has_role = |role| enemy.roles.iter().any(|r| r == role);
        let tank = has_role("Tank");
        let fighter = has_role("Fighter");
        let mage = has_role("Mage");
        let marksman = has_role("Marksman");
        matched_count += 1;
        tanks += usize::from(tank);
        frontline += usize::from(tank || fighter);
        sustain += usize::from(
            HIGH_SUSTAIN
                .iter()
                .any(|alias| enemy.alias.eq_ignore_ascii_case(alias)),
        );
        ap_count += usize::from(mage);
        ad_count += usize::from(marksman || has_role("Assassin") || (fighter && !mage));
        mages += usize::from(mage);
        ranged += usize::from(mage || marksman);
    }
    if matched_count < 3 {
        return None;
    }

    let heavy_tank = tanks >= 2 || (tanks >= 1 && frontline >= 3);
    let heavy_heal = sustain >= 2;
    let ap_heavy = ap_count >= 4 && ad_count <= 1;
    let ad_heavy = ad_count >= 4 && mages == 0;
    let squishy_poke = tanks == 0 && ranged >= 4;
    let cues: Vec<_> = [
        (heavy_tank, "对面多坦", "优先打坦", "多坦(优先打坦)"),
        (heavy_heal, "对面多回血", "建议出重伤", "多回血(出重伤)"),
        (ap_heavy, "对面多法伤", "魔抗很赚", "多法伤(魔抗很赚)"),
        (ad_heavy, "对面多物理", "护甲很赚", "多物理(护甲很赚)"),
        (squishy_poke, "对面多脆皮", "突进/吸血好打", "多脆皮(好切)"),
    ]
    .into_iter()
    .filter(|(active, ..)| *active)
    .collect();
    let summary = match cues.as_slice() {
        [] if matched_count >= 4 => "对面阵容均衡".into(),
        [] => format!("已识别{matched_count}名敌方"),
        [(_, tag, action, _)] => format!("{tag} · {action}"),
        [(_, tag, _, _), (_, _, _, second), ..] => format!("{tag} · {second}"),
    };
    Some(EnemyProfile {
        matched_count,
        heavy_tank,
        heavy_heal,
        ap_heavy,
        ad_heavy,
        squishy_poke,
        summary,
        tags: cues.into_iter().map(|(_, tag, ..)| tag).collect(),
    })
}

pub fn card_matchup_cue(name: &str, description: &str, profile: &EnemyProfile) -> Option<String> {
    let name = name.to_lowercase();
    let description = description.to_lowercase();
    let rules: [(bool, &[&str], &str); 5] = [
        (
            profile.heavy_tank,
            &[
                "巨人杀手",
                "炼狱导管",
                "侵蚀",
                "最大生命值",
                "护甲穿透",
                "法术穿透",
                "giant slayer",
                "infernal conduit",
                "erosion",
            ],
            "针对多坦 · 打肉收益高",
        ),
        (
            profile.heavy_heal,
            &["重伤", "grievous"],
            "针对多回血 · 克制回复",
        ),
        (
            profile.ap_heavy,
            &[
                "魔法护盾",
                "魔法抗性",
                "法术护盾",
                "蓝色屏障",
                "magic resist",
                "spell shield",
            ],
            "针对多法伤 · 魔抗很赚",
        ),
        (
            profile.ad_heavy,
            &["荆棘", "反伤", "护甲", "格挡", "闪避", "armor", "thorn"],
            "针对多物理 · 护甲很赚",
        ),
        (
            profile.squishy_poke,
            &["全能吸血", "突进", "冲刺", "雪球", "omnivamp", "dash"],
            "针对多脆皮 · 突进续航好打",
        ),
    ];
    rules.into_iter().find_map(|(active, keywords, cue)| {
        (active
            && keywords
                .iter()
                .any(|word| name.contains(word) || description.contains(word)))
        .then(|| cue.to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Locale, Scope, Source};
    use serde_json::json;

    fn index() -> ChampionIndex {
        let rows = [
            (
                57,
                "mAoKaI",
                "茂凯",
                &["tank", " Mage ", "Tank", "Unknown"][..],
            ),
            (89, "Leona", "蕾欧娜", &["Tank", "Support"]),
            (266, "Aatrox", "亚托克斯", &["Fighter"]),
            (16, "Soraka", "索拉卡", &["Support"]),
            (37, "Sona", "娑娜", &["Support"]),
            (92, "Riven", "锐雯", &["Fighter", "Assassin"]),
            (64, "LeeSin", "李青", &["Fighter", "Assassin"]),
            (238, "Zed", "劫", &["Assassin"]),
            (81, "Ezreal", "伊泽瑞尔", &["Marksman"]),
            (63, "Brand", "布兰德", &["Mage", "Support"]),
            (61, "Orianna", "奥莉安娜", &["Mage", "Support"]),
            (99, "Lux", "拉克丝", &["Mage", "Support"]),
            (145, "Kaisa", "卡莎", &["Marksman"]),
            (10, "Kayle", "凯尔", &["Mage", "Marksman"]),
            (0, "invalid", "无效", &["Tank"]),
        ]
        .map(|(id, alias, name, roles)| json!({"id":id,"alias":alias,"name":name,"roles":roles}));
        champion_index(&Prepared {
            locale: Locale::ZhCn,
            version: "16.23".into(),
            source: Source::Cache,
            scope: Scope::Full,
            documents: [("champions.json".into(), json!({"data":rows}))].into(),
            catalog: HashMap::new(),
            mechanisms: None,
            current_augments: false,
        })
    }

    fn lineup(names: &[&str], index: &ChampionIndex) -> Option<EnemyProfile> {
        analyze(
            &names.iter().map(|s| (*s).into()).collect::<Vec<_>>(),
            index,
        )
    }

    #[test]
    fn normalizes_alias_and_local_name_counts_unique_ids_and_caps_at_five() {
        let index = index();
        assert_eq!(index.by_key["maokai"].roles, ["Tank", "Mage"]);
        assert_eq!(index.by_key["maokai"], index.by_key["茂凯"]);
        assert!(lineup(
            &[
                "   GAME_CHARACTER_DISPLAYNAME_ Maokai  ",
                "茂凯",
                "invalid",
                "蕾欧娜",
                "unknown"
            ],
            &index
        )
        .is_none());
        let profile = lineup(
            &[
                "GAME_CHARACTER_DISPLAYNAME_MAOKAI",
                "茂凯",
                "蕾欧娜",
                "Riven",
                "Ezreal",
                "Zed",
                "Sona",
            ],
            &index,
        )
        .unwrap();
        assert_eq!(profile.matched_count, 5);
        assert!(!profile.heavy_heal); // Sona was the sixth distinct champion.
        assert!(profile.heavy_tank);
        assert!(lineup(&["茂凯", "蕾欧娜", "Riven"], &ChampionIndex::default()).is_none());
    }

    #[test]
    fn tanks_and_sustain_take_priority_over_damage_in_summary() {
        let profile = lineup(&["茂凯", "LEONA", "Aatrox", "索拉卡", "Sona"], &index()).unwrap();
        assert!(profile.heavy_tank && profile.heavy_heal);
        assert!(!profile.ad_heavy && !profile.squishy_poke);
        assert_eq!(profile.tags, ["对面多坦", "对面多回血"]);
        assert_eq!(profile.summary, "对面多坦 · 多回血(出重伤)");
    }

    #[test]
    fn one_tank_and_two_fighters_make_a_heavy_frontline() {
        let index = index();
        let profile = lineup(&["Leona", "Riven", "LeeSin"], &index).unwrap();
        assert_eq!(profile.summary, "对面多坦 · 优先打坦");
        for team in [["Leona", "Riven", "Zed"], ["Aatrox", "Riven", "LeeSin"]] {
            let profile = lineup(&team, &index).unwrap();
            assert!(!profile.heavy_tank);
            assert_eq!(profile.summary, "已识别3名敌方");
        }
        let balanced = lineup(&["Leona", "Riven", "Zed", "Ezreal"], &index).unwrap();
        assert_eq!(balanced.summary, "对面阵容均衡");
        let healing = lineup(&["SORAKA", "Sona", "Riven"], &index).unwrap();
        assert_eq!(healing.summary, "对面多回血 · 建议出重伤");
    }

    #[test]
    fn ap_and_ad_thresholds_count_each_champion_once_per_bucket() {
        let index = index();
        assert!(
            !lineup(&["Brand", "Orianna", "Zed"], &index)
                .unwrap()
                .ap_heavy
        );
        let ap = lineup(&["Brand", "Orianna", "Lux", "茂凯", "Ezreal"], &index).unwrap();
        assert_eq!(ap.summary, "对面多法伤 · 魔抗很赚");
        let ap_poke = lineup(&["Brand", "Orianna", "Lux", "Soraka", "Ezreal"], &index).unwrap();
        assert!(ap_poke.squishy_poke && !ap_poke.ap_heavy);
        let mixed = lineup(&["Brand", "Orianna", "Soraka", "Kayle", "Ezreal"], &index).unwrap();
        assert!(!mixed.ap_heavy); // Pure Support does not count as AP carry.
        assert!(
            !lineup(&["Riven", "LeeSin", "Zed"], &index)
                .unwrap()
                .ad_heavy
        );
        let ad = lineup(&["Riven", "LeeSin", "Zed", "Ezreal", "Sona"], &index).unwrap();
        assert_eq!(ad.summary, "对面多物理 · 护甲很赚");
        assert!(
            !lineup(&["Riven", "LeeSin", "Zed", "Ezreal", "Brand"], &index)
                .unwrap()
                .ad_heavy
        );
    }

    #[test]
    fn poke_requires_four_ranged_champions_and_no_tank() {
        let index = index();
        let poke = lineup(&["Brand", "Orianna", "Ezreal", "Kaisa"], &index).unwrap();
        assert_eq!(poke.summary, "对面多脆皮 · 突进/吸血好打");
        assert!(
            !lineup(&["Brand", "Orianna", "Ezreal", "Kaisa", "Leona"], &index)
                .unwrap()
                .squishy_poke
        );
        assert!(
            !lineup(&["Kayle", "Ezreal", "Kaisa"], &index)
                .unwrap()
                .squishy_poke
        );
    }

    #[test]
    fn card_cues_use_the_name_or_description_only_when_the_trait_applies() {
        let mut profile = EnemyProfile {
            heavy_tank: true,
            heavy_heal: true,
            ap_heavy: true,
            ad_heavy: true,
            squishy_poke: true,
            ..Default::default()
        };
        for (name, desc, expected) in [
            ("GIANT SLAYER", "", "针对多坦 · 打肉收益高"),
            ("", "使目标受到重伤", "针对多回血 · 克制回复"),
            ("", "Gain a SPELL Shield", "针对多法伤 · 魔抗很赚"),
            ("THORN Shield", "", "针对多物理 · 护甲很赚"),
            ("", "A DASH grants OmniVamp", "针对多脆皮 · 突进续航好打"),
        ] {
            assert_eq!(
                card_matchup_cue(name, desc, &profile).as_deref(),
                Some(expected)
            );
            assert_eq!(card_matchup_cue(name, desc, &EnemyProfile::default()), None);
        }
        assert_eq!(card_matchup_cue("普通强化", "获得金币", &profile), None);
        assert_eq!(
            card_matchup_cue("巨人杀手", "重伤", &profile).as_deref(),
            Some("针对多坦 · 打肉收益高")
        );
        profile.heavy_tank = false;
        assert_eq!(
            card_matchup_cue("巨人杀手", "重伤", &profile).as_deref(),
            Some("针对多回血 · 克制回复")
        );
    }
}
