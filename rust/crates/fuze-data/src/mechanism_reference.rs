//! Catalog-gated mechanism notices, with a version-bound entry point for legacy callers.
//!
//! Reviewed source: ARAMKit 16.22, manifest dataDate 2026-11-12.
//! https://data.aramkit.cn/resources/16.22-8a495cc12b20/zh-CN/resources/augments.json
//! SHA-256: 6b09a7bb91184e119e10be349bd54907b2eda0211492598872506b7f97a1a118
//! These notices infer relationships from explicit resource descriptions. They do
//! not establish offer-pool rules, special champion behavior, or outcome changes.

use serde::Deserialize;
use std::{collections::HashSet, sync::OnceLock};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub heading: String,
    pub summary: String,
    pub detail: String,
    pub related: Vec<u32>,
}

const PANDORAS_BOX: u32 = 12317;
const BACK_TO_BASICS: u32 = 1004;
const ULTIMATE_TRIGGERS: [(u32, &str, &str); 3] = [
    (
        1011,
        "你摸不到",
        "施放你的终极技能会使你进入持续2秒的免疫伤害状态。",
    ),
    (1088, "终极刷新", "在施放终极技能后刷新你的终极技能。"),
    (
        1112,
        "终极不可阻挡",
        "使用终极技能后，获得持续3秒的控制免疫。",
    ),
];

/// `owned` must contain only confirmed, still-valid selections, not offered cards.
/// The caller supplies the reviewed resource patch, exactly `16.22`; unknown or
/// different versions cannot inherit these hand-reviewed rules.
pub fn notice(candidate: u32, owned: &[(u32, String)], patch: &str) -> Option<Notice> {
    if patch != "16.22" || candidate == 0 || owned.iter().any(|(id, _)| *id == candidate) {
        return None;
    }
    let mut held: Vec<_> = owned
        .iter()
        .map(|(id, _)| *id)
        .filter(|id| *id > 0)
        .collect();
    held.sort_unstable();
    held.dedup();
    if candidate == PANDORAS_BOX {
        return Some(Notice {
            heading: "转换提示".into(),
            summary: "现有强化将随机变为棱彩阶".into(),
            detail: "ARAMKit 16.22 说明：将你的所有强化符文变为随机的棱彩阶强化符文。确认选择后，原有组合前置不再确定；随机新结果未知。此提示不预测转换结果，也不调整推荐分。".into(),
            related: held,
        });
    }
    let triggers: Vec<_> = ULTIMATE_TRIGGERS
        .iter()
        .filter(|(id, _, _)| {
            if candidate == BACK_TO_BASICS {
                held.contains(id)
            } else {
                candidate == *id && held.contains(&BACK_TO_BASICS)
            }
        })
        .collect();
    if triggers.is_empty() {
        return None;
    }
    let descriptions = triggers
        .iter()
        .map(|(_, name, description)| format!("{name}：{description}"))
        .collect::<Vec<_>>()
        .join("\n");
    Some(Notice {
        heading: "机制冲突提示".into(),
        summary: "终极技能触发条件冲突（说明推论）".into(),
        detail: format!(
            "依据 ARAMKit 16.22 资源说明推论：回归基本功会封印终极技能，而以下效果依赖施放或使用终极技能。\n{descriptions}\n这是触发条件冲突提示，不作负分或胜率比较；未据此判断游戏是否允许同时获得，也未确认自动施放等特殊机制的交互。"
        ),
        related: if candidate == BACK_TO_BASICS {
            triggers.iter().map(|(id, _, _)| *id).collect()
        } else {
            vec![BACK_TO_BASICS]
        },
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConflictRule {
    ids: [u32; 2],
    heading: String,
    summary: String,
    detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct CueRule {
    augment_id: u32,
    heading: String,
    summary: String,
    #[serde(default)]
    detail: String,
    #[serde(default)]
    include_owned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    #[serde(default)]
    conflicts: Vec<ConflictRule>,
    #[serde(default)]
    cues: Vec<CueRule>,
}

impl Rules {
    pub fn built_in() -> Self {
        let extra = [
            (1194, "精怪魔法", "效果依赖终极技能。"),
            (1211, "杀戮时间到了", "效果依赖终极技能。"),
            (1344, "最终形态", "效果依赖终极技能。"),
            (1349, "终极唤醒", "效果依赖终极技能。"),
            (1413, "和我一起困在这里", "效果依赖终极技能。"),
            (3055, "终极循环往复", "效果依赖终极技能。"),
            (3118, "奥术公理", "效果依赖终极技能。"),
        ];
        let conflicts = ULTIMATE_TRIGGERS
            .into_iter()
            .chain(extra)
            .map(|(id, name, description)| ConflictRule {
                ids: [BACK_TO_BASICS, id],
                heading: "冲突提醒".into(),
                summary: "大招被封印 · 该卡效果会冲突".into(),
                detail: format!("回归基本功会封印终极技能。{name}：{description}"),
            })
            .collect();
        let cues = [
            (
                PANDORAS_BOX,
                "转换提示",
                "现有强化将随机变为棱彩阶",
                "选择后原有组合前置不再确定，随机新结果未知。",
                true,
            ),
            (1152, "任务出装", "需出【心之钢】叠满 300 层×3", "", false),
            (1156, "任务出装", "需出【大帽+中娅】合成巫师帽", "", false),
            (1361, "任务出装", "需出【日炎+璀璨回响】解锁", "", false),
            (2141, "任务出装", "需集齐三把九头蛇解锁终极形态", "", false),
            (1134, "形态转换", "远程转为近战 · 巨额全属性加成", "", false),
        ]
        .into_iter()
        .map(
            |(augment_id, heading, summary, detail, include_owned)| CueRule {
                augment_id,
                heading: heading.into(),
                summary: summary.into(),
                detail: detail.into(),
                include_owned,
            },
        )
        .collect();
        Self { conflicts, cues }
    }

    /// `owned` contains confirmed selections. Catalog gating applies to the candidate
    /// and to any owned cards used by the notice.
    pub fn active_notice(
        &self,
        candidate: u32,
        owned: &[(u32, String)],
        catalog_ids: Option<&HashSet<u32>>,
    ) -> Option<Notice> {
        let active = |id| id > 0 && catalog_ids.is_none_or(|ids| ids.contains(&id));
        if !active(candidate) || owned.iter().any(|(id, _)| *id == candidate) {
            return None;
        }
        let mut held: Vec<_> = owned
            .iter()
            .map(|(id, _)| *id)
            .filter(|id| active(*id))
            .collect();
        held.sort_unstable();
        held.dedup();

        let mut conflicts = self
            .conflicts
            .iter()
            .filter_map(|rule| {
                let [left, right] = rule.ids;
                let counterpart = match candidate {
                    id if id == left => right,
                    id if id == right => left,
                    _ => return None,
                };
                held.contains(&counterpart).then_some((counterpart, rule))
            })
            .peekable();
        if let Some(&(_, first)) = conflicts.peek() {
            let mut related = Vec::new();
            let mut details = Vec::new();
            for (id, rule) in conflicts {
                related.push(id);
                if !details.contains(&rule.detail.as_str()) {
                    details.push(rule.detail.as_str());
                }
            }
            related.sort_unstable();
            return Some(Notice {
                heading: first.heading.clone(),
                summary: first.summary.clone(),
                detail: details.join("\n"),
                related,
            });
        }

        let cue = self.cues.iter().find(|rule| rule.augment_id == candidate)?;
        Some(Notice {
            heading: cue.heading.clone(),
            summary: cue.summary.clone(),
            detail: if cue.detail.is_empty() {
                cue.summary.clone()
            } else {
                cue.detail.clone()
            },
            related: if cue.include_owned { held } else { Vec::new() },
        })
    }
}

/// Applies the built-in rules independently of the game patch.
pub fn active_notice(
    candidate: u32,
    owned: &[(u32, String)],
    catalog_ids: Option<&HashSet<u32>>,
) -> Option<Notice> {
    static RULES: OnceLock<Rules> = OnceLock::new();
    RULES
        .get_or_init(Rules::built_in)
        .active_notice(candidate, owned, catalog_ids)
}

/// Load optional `mechanisms.json` bytes over the built-in rules. Each `conflicts`
/// row has `ids` (an unordered pair), `heading`, `summary`, and `detail`. Each
/// `cues` row has `augment_id`, `heading`, `summary`, and optional `detail` and
/// `include_owned`. Later rows replace the same pair or candidate ID.
pub fn from_json(bytes: &[u8]) -> Result<Rules, serde_json::Error> {
    let custom: Rules = serde_json::from_slice(bytes)?;
    let mut rules = Rules::built_in();
    let invalid = |message| <serde_json::Error as serde::de::Error>::custom(message);
    for mut rule in custom.conflicts {
        rule.ids.sort_unstable();
        if rule.ids[0] == 0
            || rule.ids[0] == rule.ids[1]
            || rule.heading.trim().is_empty()
            || rule.summary.trim().is_empty()
            || rule.detail.trim().is_empty()
        {
            return Err(invalid("invalid mechanism conflict"));
        }
        rules.conflicts.retain(|existing| existing.ids != rule.ids);
        rules.conflicts.push(rule);
    }
    for rule in custom.cues {
        if rule.augment_id == 0 || rule.heading.trim().is_empty() || rule.summary.trim().is_empty()
        {
            return Err(invalid("invalid mechanism cue"));
        }
        rules
            .cues
            .retain(|existing| existing.augment_id != rule.augment_id);
        rules.cues.push(rule);
    }
    Ok(rules)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transformation_notice_does_not_require_or_invent_known_results() {
        let empty = notice(PANDORAS_BOX, &[], "16.22").unwrap();
        assert_eq!(empty.heading, "转换提示");
        assert!(empty.related.is_empty());
        assert!(empty.detail.contains("随机新结果未知"));
        let owned = vec![
            (3086, "小蜜蜂！！！".into()),
            (0, "未知".into()),
            (1004, "回归基本功".into()),
            (3086, "重复记录".into()),
        ];
        let before = owned.clone();
        let notice = notice(PANDORAS_BOX, &owned, "16.22").unwrap();
        assert_eq!(notice.related, [1004, 3086]);
        assert_eq!(owned, before);
        assert!(!notice.related.contains(&PANDORAS_BOX));
    }

    #[test]
    fn ultimate_trigger_conflicts_require_confirmed_counterpart_in_both_directions() {
        for (id, name, _) in ULTIMATE_TRIGGERS {
            assert!(notice(id, &[], "16.22").is_none());
            assert!(notice(BACK_TO_BASICS, &[], "16.22").is_none());
            let forward = notice(id, &[(BACK_TO_BASICS, String::new())], "16.22").unwrap();
            assert_eq!(forward.related, [BACK_TO_BASICS]);
            assert!(forward.detail.contains(name));
            let reverse = notice(BACK_TO_BASICS, &[(id, name.into())], "16.22").unwrap();
            assert_eq!(reverse.related, [id]);
            assert!(reverse.detail.contains("说明推论"));
            assert!(reverse.detail.contains("不作负分或胜率比较"));
        }
        let owned = [
            (1112, "终极不可阻挡".into()),
            (1011, "你摸不到".into()),
            (0, "终极刷新".into()),
            (1011, "重复".into()),
        ];
        let combined = notice(BACK_TO_BASICS, &owned, "16.22").unwrap();
        assert_eq!(combined.related, [1011, 1112]);
        assert_eq!(combined.detail.matches("你摸不到：").count(), 1);
        assert!(!combined.detail.contains("终极刷新："));
    }

    #[test]
    fn unknowns_names_versions_and_already_owned_candidates_do_not_create_rules() {
        let basic = [(BACK_TO_BASICS, "回归基本功".into())];
        for candidate in [0, 99999, 1421, 1214, 2078, 2129, 2141, 1029, 3086] {
            assert!(notice(candidate, &basic, "16.22").is_none());
        }
        // A name or an unrelated ID cannot substitute for a confirmed numeric identity.
        assert!(notice(1011, &[(0, "回归基本功".into())], "16.22").is_none());
        assert!(notice(1011, &[(99999, "回归基本功".into())], "16.22").is_none());
        assert!(notice(BACK_TO_BASICS, &basic, "16.22").is_none());
        assert!(notice(PANDORAS_BOX, &[(PANDORAS_BOX, String::new())], "16.22").is_none());
        for patch in ["", "16.21", "16.23", "26.22.1", "16.22.1", "unknown"] {
            assert!(notice(1011, &basic, patch).is_none());
            assert!(notice(PANDORAS_BOX, &[], patch).is_none());
        }
    }

    #[test]
    fn active_rules_cover_all_ultimate_seal_pairs_in_both_directions() {
        let triggers = [1011, 1088, 1112, 1194, 1211, 1344, 1349, 1413, 3055, 3118];
        let catalog: HashSet<_> = triggers.into_iter().chain([BACK_TO_BASICS]).collect();
        for id in triggers {
            assert!(active_notice(id, &[], Some(&catalog)).is_none());
            let forward =
                active_notice(id, &[(BACK_TO_BASICS, String::new())], Some(&catalog)).unwrap();
            assert_eq!(forward.heading, "冲突提醒");
            assert_eq!(forward.related, [BACK_TO_BASICS]);
            let reverse =
                active_notice(BACK_TO_BASICS, &[(id, String::new())], Some(&catalog)).unwrap();
            assert_eq!(reverse.related, [id]);
            assert_eq!(reverse.detail, forward.detail);
        }
        let owned = [
            (3118, String::new()),
            (1011, String::new()),
            (1011, "重复".into()),
        ];
        let combined = active_notice(BACK_TO_BASICS, &owned, None).unwrap();
        assert_eq!(combined.related, [1011, 3118]);
        assert_eq!(combined.detail.matches("你摸不到：").count(), 1);
        assert!(combined.detail.contains("奥术公理"));
    }

    #[test]
    fn active_cues_need_no_owned_cards_and_are_gated_by_catalog() {
        let cues = [
            (PANDORAS_BOX, "转换提示", "现有强化将随机变为棱彩阶"),
            (1152, "任务出装", "需出【心之钢】叠满 300 层×3"),
            (1156, "任务出装", "需出【大帽+中娅】合成巫师帽"),
            (1361, "任务出装", "需出【日炎+璀璨回响】解锁"),
            (2141, "任务出装", "需集齐三把九头蛇解锁终极形态"),
            (1134, "形态转换", "远程转为近战 · 巨额全属性加成"),
        ];
        for (id, heading, summary) in cues {
            let cue = active_notice(id, &[], Some(&HashSet::from([id]))).unwrap();
            assert_eq!(cue.heading, heading);
            assert_eq!(cue.summary, summary);
            assert!(cue.related.is_empty());
            assert!(active_notice(id, &[], Some(&HashSet::new())).is_none());
        }
        let basic = [(BACK_TO_BASICS, String::new())];
        assert!(active_notice(1011, &basic, Some(&HashSet::from([BACK_TO_BASICS]))).is_none());
        assert!(active_notice(1011, &basic, Some(&HashSet::from([1011]))).is_none());
        assert!(active_notice(1011, &basic, None).is_some());
        assert!(active_notice(0, &basic, None).is_none());
        assert!(active_notice(BACK_TO_BASICS, &basic, None).is_none());
        let catalog = HashSet::from([PANDORAS_BOX, 1011]);
        let owned = [(1011, String::new()), (BACK_TO_BASICS, String::new())];
        assert_eq!(
            active_notice(PANDORAS_BOX, &owned, Some(&catalog))
                .unwrap()
                .related,
            [1011]
        );
    }

    #[test]
    fn json_rules_override_and_extend_built_ins_with_conflicts_ahead_of_cues() {
        let json = serde_json::json!({
            "conflicts": [
                {"ids":[7777,1152],"heading":"冲突","summary":"与已选冲突","detail":"两张卡的触发条件互斥"},
                {"ids":[1011,1004],"heading":"覆盖","summary":"更新触发条件","detail":"新的说明"}
            ],
            "cues":[{"augment_id":1152,"heading":"任务出装","summary":"新版任务"}]
        });
        let rules = from_json(json.to_string().as_bytes()).unwrap();
        let owned = [(7777, String::new())];
        let conflict = rules.active_notice(1152, &owned, None).unwrap();
        assert_eq!(conflict.heading, "冲突");
        assert_eq!(conflict.related, [7777]);
        let catalog = HashSet::from([1152]);
        assert_eq!(
            rules
                .active_notice(1152, &owned, Some(&catalog))
                .unwrap()
                .summary,
            "新版任务"
        );
        assert_eq!(
            rules
                .active_notice(1011, &[(1004, String::new())], None)
                .unwrap()
                .heading,
            "覆盖"
        );
        assert_eq!(
            rules.active_notice(1134, &[], None).unwrap().heading,
            "形态转换"
        );
        assert!(from_json(b"{").is_err());
        assert!(from_json(
            br#"{"conflicts":[{"ids":[0,1234],"heading":"H","summary":"S","detail":"D"}]}"#
        )
        .is_err());
        assert!(
            from_json(br#"{"cues":[{"augment_id":1234,"heading":" ","summary":"S"}]}"#).is_err()
        );
    }
}
