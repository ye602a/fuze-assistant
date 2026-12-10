//! Factual build-direction hints derived from confirmed owned augments and loaded build routes.
//! Never invents win rates or modifies augment recommendation scores.

use crate::champion_detail::Detail;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildArchetype {
    Crit,
    TankHp,
    OnHit,
    HasteAp,
    HealShield,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SynergyHint {
    pub summary: String,
    pub matched_route: Option<usize>,
    pub archetype: BuildArchetype,
}

struct Rule {
    archetype: BuildArchetype,
    direction: &'static str,
    name_keywords: &'static [&'static str],
    description_keywords: &'static [&'static str],
    route_item_keywords: &'static [&'static str],
}

const RULES: &[Rule] = &[
    Rule {
        archetype: BuildArchetype::Crit,
        direction: "暴击 / 法爆出装",
        name_keywords: &[
            "珠光护手",
            "珠光護手",
            "脆弱",
            "暴击防御",
            "暴擊防禦",
            "jeweled gauntlet",
            "vulnerability",
        ],
        description_keywords: &[
            "技能可以暴击",
            "技能可以暴擊",
            "装备效果可以暴击",
            "abilities can critically strike",
        ],
        route_item_keywords: &[
            "无尽之刃",
            "無盡之刃",
            "收集者",
            "纳沃利",
            "納沃利",
            "影焰",
            "夺萃之镰",
            "多米尼克",
            "凡性的提醒",
            "infinity edge",
            "collector",
            "shadowflame",
        ],
    },
    Rule {
        archetype: BuildArchetype::TankHp,
        direction: "生命值 / 心之钢坦克出装",
        name_keywords: &[
            "钢化你心",
            "鋼化你心",
            "坦克引擎",
            "歌利亚巨人",
            "歌利亞巨人",
            "巨人杀手",
            "steel your heart",
            "tank engine",
            "goliath",
        ],
        description_keywords: &["心之钢", "心之鋼", "heartsteel"],
        route_item_keywords: &[
            "心之钢",
            "心之鋼",
            "狂徒",
            "璀璨虚空",
            "日炎",
            "无终恨意",
            "霸王血铠",
            "芬布尔之冬",
            "heartsteel",
            "warmog",
            "sunfire",
            "unending despair",
        ],
    },
    Rule {
        archetype: BuildArchetype::OnHit,
        direction: "攻速 / 特效出装",
        name_keywords: &[
            "接二连三",
            "接二連三",
            "双重打击",
            "雙重打擊",
            "闪电打击",
            "閃電打擊",
            "灵巧",
            "靈巧",
            "扇巴掌",
            "拔刀相助",
            "tap dancer",
            "twice thrice",
            "lightning strikes",
            "deft",
        ],
        description_keywords: &["攻击特效", "攻擊特效", "on-hit effects"],
        route_item_keywords: &[
            "破败",
            "破敗",
            "鬼索",
            "智慧末刃",
            "卢安娜",
            "纳什之牙",
            "海妖",
            "界弓",
            "blade of the ruined king",
            "guinsoo",
            "wit's end",
            "nashor",
            "kraken",
        ],
    },
    Rule {
        archetype: BuildArchetype::HasteAp,
        direction: "技能急速 / 高频施法出装",
        name_keywords: &[
            "尤里卡",
            "秘术冲拳",
            "秘術衝拳",
            "加速巫术",
            "加速巫術",
            "魔法飞弹",
            "魔法飛彈",
            "炼狱导管",
            "煉獄導管",
            "eureka",
            "mystic punch",
            "recursion",
            "magic missile",
            "infernal conduit",
        ],
        description_keywords: &[],
        route_item_keywords: &[
            "宇宙驱驰",
            "兰德里",
            "蘭德里",
            "炽天使",
            "熾天使",
            "卢登",
            "盧登",
            "黯炎火炬",
            "瑞莱",
            "恶火",
            "cosmic drive",
            "liandry",
            "seraph",
            "luden",
            "blackfire",
        ],
    },
    Rule {
        archetype: BuildArchetype::HealShield,
        direction: "治疗 / 护盾增益出装",
        name_keywords: &[
            "急救用具",
            "圣火",
            "聖火",
            "暴击治疗",
            "暴擊治療",
            "风语者的祝福",
            "first-aid kit",
            "holy fire",
            "critical healing",
            "windspeaker",
        ],
        description_keywords: &[],
        route_item_keywords: &[
            "月石",
            "救赎",
            "救贖",
            "流水法杖",
            "炙热香炉",
            "米凯尔",
            "黎明核心",
            "回响",
            "moonstone",
            "redemption",
            "ardent",
            "mikael",
            "dawncore",
        ],
    },
];

fn contains_any(haystack_lower: &str, needles: &[&str]) -> bool {
    needles.iter().any(|k| haystack_lower.contains(k))
}

fn match_rule(name: &str, description: &str) -> Option<&'static Rule> {
    let name_lower = name.to_lowercase();
    let desc_lower = description.to_lowercase();
    RULES.iter().find(|rule| {
        contains_any(&name_lower, rule.name_keywords)
            || (!rule.description_keywords.is_empty()
                && contains_any(&desc_lower, rule.description_keywords))
    })
}

fn best_matching_route(detail: &Detail, keywords: &[&str]) -> Option<usize> {
    let mut route_index: Option<usize> = None;
    let mut scores: Vec<usize> = Vec::new();
    for line in &detail.lines {
        if line.text.starts_with("海克斯强化")
            || line.text.starts_with("海克斯增幅")
            || line.text.starts_with("Augments")
        {
            break;
        }
        if line.text.starts_with("路线 ")
            || line.text.starts_with("路線 ")
            || line.text.starts_with("Build ")
        {
            let next = route_index.map_or(0, |n| n + 1);
            route_index = Some(next);
            scores.push(0);
            continue;
        }
        if let Some(idx) = route_index {
            let lower = line.text.to_lowercase();
            let hits = keywords.iter().filter(|k| lower.contains(**k)).count();
            scores[idx] += hits;
        }
    }
    if scores.len() < 2 {
        return scores.first().copied().filter(|&s| s > 0).map(|_| 0);
    }
    let mut best: Option<(usize, usize)> = None;
    let mut tied = false;
    for (idx, &score) in scores.iter().enumerate() {
        if score == 0 {
            continue;
        }
        match best {
            None => best = Some((idx, score)),
            Some((_, top)) if score > top => {
                best = Some((idx, score));
                tied = false;
            }
            Some((_, top)) if score == top => {
                tied = true;
            }
            _ => {}
        }
    }
    best.filter(|_| !tied).map(|(idx, _)| idx)
}

/// Short factual build-direction cue for a single offered build-defining augment card.
pub fn card_direction(name: &str, description: &str) -> Option<&'static str> {
    match_rule(name, description).map(|rule| rule.direction)
}

/// Produce a concise, factual build-direction hint when confirmed owned augments
/// include build-defining archetypes. Returns `None` when no pivot applies.
pub fn analyze(owned: &[(u32, String)], detail: &Detail) -> Option<SynergyHint> {
    if owned.is_empty() {
        return None;
    }
    let mut matched: Vec<(String, &'static Rule)> = Vec::new();
    for (id, raw_name) in owned {
        let aug = detail.augments.iter().find(|a| a.id == *id);
        let display_name = if !raw_name.is_empty() {
            raw_name.as_str()
        } else {
            aug.map(|a| a.name.as_str()).unwrap_or("")
        };
        let description = aug.map(|a| a.description.as_str()).unwrap_or("");
        if let Some(rule) = match_rule(display_name, description) {
            if !matched.iter().any(|(_, r)| r.archetype == rule.archetype) {
                matched.push((display_name.to_string(), rule));
            }
        }
    }
    let (primary_name, primary_rule) = matched.first()?;
    let matched_route = best_matching_route(detail, primary_rule.route_item_keywords);
    let route_suffix = matched_route
        .map(|idx| format!("（对应路线 {}）", idx + 1))
        .unwrap_or_default();
    let summary = if matched.len() == 1 {
        format!(
            "已选「{}」→ 可优先关注{}{}",
            primary_name, primary_rule.direction, route_suffix
        )
    } else {
        let (second_name, second_rule) = &matched[1];
        format!(
            "已选「{}」「{}」→ 可优先关注{} / {}{}",
            primary_name, second_name, primary_rule.direction, second_rule.direction, route_suffix
        )
    };
    Some(SynergyHint {
        summary,
        matched_route,
        archetype: primary_rule.archetype,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::champion_detail::{Augment, Line};

    fn detail_with_routes() -> Detail {
        Detail {
            title: "测试英雄".into(),
            lines: vec![
                Line {
                    text: "路线 1 · 海克斯大乱斗 · 补丁 16.22".into(),
                    icons: vec![],
                },
                Line {
                    text: "核心 · 卢登的伙伴 · 兰德里的折磨 · 宇宙驱驰".into(),
                    icons: vec![],
                },
                Line {
                    text: "路线 2 · 海克斯大乱斗 · 补丁 16.22".into(),
                    icons: vec![],
                },
                Line {
                    text: "核心 · 收集者 · 无尽之刃 · 影焰".into(),
                    icons: vec![],
                },
                Line {
                    text: "路线 3 · 海克斯大乱斗 · 补丁 16.22".into(),
                    icons: vec![],
                },
                Line {
                    text: "核心 · 心之钢 · 狂徒铠甲 · 无终恨意".into(),
                    icons: vec![],
                },
            ],
            augments: vec![Augment {
                evidence: Default::default(),
                id: 9999,
                name: "自定义技能暴击".into(),
                icon: String::new(),
                rarity: Some(2),
                tier: Some(1),
                win: Some(0.58),
                pick: Some(0.1),
                description: "你的技能可以暴击并造成额外伤害。".into(),
                provenance: String::new(),
            }],
            guides: vec![],
            item_sets: vec![],
            item_routes: vec![],
        }
    }

    #[test]
    fn empty_or_ordinary_owned_augments_produce_no_hint() {
        let detail = detail_with_routes();
        assert!(analyze(&[], &detail).is_none());
        assert!(analyze(&[(123, "小蜜蜂！！！".into())], &detail).is_none());
    }

    #[test]
    fn jeweled_gauntlet_matches_crit_route_and_steel_your_heart_matches_tank_route() {
        let detail = detail_with_routes();
        let crit = analyze(&[(1001, "珠光护手".into())], &detail).unwrap();
        assert_eq!(crit.archetype, BuildArchetype::Crit);
        assert_eq!(crit.matched_route, Some(1));
        assert!(crit.summary.contains("珠光护手"));
        assert!(crit.summary.contains("对应路线 2"));

        let tank = analyze(&[(1002, "钢化你心".into())], &detail).unwrap();
        assert_eq!(tank.archetype, BuildArchetype::TankHp);
        assert_eq!(tank.matched_route, Some(2));
        assert!(tank.summary.contains("对应路线 3"));
    }

    #[test]
    fn description_fallback_and_deduplication_work() {
        let detail = detail_with_routes();
        let via_desc = analyze(&[(9999, String::new())], &detail).unwrap();
        assert_eq!(via_desc.archetype, BuildArchetype::Crit);
        assert_eq!(via_desc.matched_route, Some(1));

        let multi = analyze(
            &[
                (1001, "珠光护手".into()),
                (9999, "自定义技能暴击".into()),
                (1003, "尤里卡".into()),
            ],
            &detail,
        )
        .unwrap();
        assert_eq!(multi.archetype, BuildArchetype::Crit);
        assert!(multi.summary.contains("珠光护手"));
        assert!(multi.summary.contains("尤里卡"));
    }
}
