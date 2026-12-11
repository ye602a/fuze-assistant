//! Role-based cues for champion selection, using the loaded champion catalogue.
use crate::Prepared;
use std::collections::HashMap;

const ROLES: [&str; 6] = ["Assassin", "Fighter", "Mage", "Marksman", "Support", "Tank"];
const FRONTLINE: &[&str] = &["Tank", "Fighter"];
const PHYSICAL: &[&str] = &["Marksman", "Fighter", "Assassin"];
const MAGIC: &[&str] = &["Mage"];
const RANGED: &[&str] = &["Marksman", "Mage"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompAdvice {
    pub summary: String,
    pub warning: bool,
    pub needed_roles: Vec<&'static str>,
}

fn canonical_role(role: &str) -> Option<&'static str> {
    let role = role.trim();
    ROLES
        .into_iter()
        .find(|name| name.eq_ignore_ascii_case(role))
}

/// Recognized role names for champions with role metadata, in the catalog's order.
pub fn champion_roles(data: &Prepared) -> HashMap<u32, Vec<String>> {
    let Some(rows) = data
        .document("champions.json")
        .and_then(|v| v["data"].as_array())
    else {
        return HashMap::new();
    };
    rows.iter()
        .filter_map(|row| {
            let id = u32::try_from(row["id"].as_u64()?)
                .ok()
                .filter(|id| *id > 0)?;
            let mut roles = Vec::new();
            for role in row["roles"]
                .as_array()?
                .iter()
                .filter_map(|v| canonical_role(v.as_str()?))
            {
                if !roles.iter().any(|name| name == role) {
                    roles.push(role.to_owned());
                }
            }
            (!roles.is_empty()).then_some((id, roles))
        })
        .collect()
}

/// Count each champion once per role group. Secondary roles can also fill a gap.
pub fn analyze(team_roles: &[Vec<String>]) -> Option<CompAdvice> {
    let mut count = 0;
    let mut frontline = false;
    let mut mages = false;
    let mut ranged = false;
    let mut ap_heavy = 0;
    let mut ad_heavy = 0;
    for roles in team_roles {
        let mut valid = roles
            .iter()
            .filter_map(|role| canonical_role(role))
            .peekable();
        if valid.peek().is_none() {
            continue;
        }
        count += 1;
        let (mut ap, mut ad) = (false, false);
        for role in valid {
            frontline |= FRONTLINE.contains(&role);
            mages |= role == "Mage";
            ranged |= RANGED.contains(&role);
            ap |= matches!(role, "Mage" | "Support");
            ad |= PHYSICAL.contains(&role);
        }
        ap_heavy += usize::from(ap);
        ad_heavy += usize::from(ad);
    }
    if count < 3 {
        return None;
    }

    let (summary, needed_roles) = if !frontline {
        ("缺前排", FRONTLINE)
    } else if ap_heavy >= 4 && ad_heavy == 0 {
        ("偏重法伤 · 建议补物理", PHYSICAL)
    } else if ad_heavy >= 4 && !mages {
        ("偏重物理 · 建议补法伤", MAGIC)
    } else if !ranged && count >= 4 {
        ("缺远程输出", RANGED)
    } else {
        ("阵容均衡", &[][..])
    };
    Some(CompAdvice {
        summary: summary.into(),
        warning: !needed_roles.is_empty(),
        needed_roles: needed_roles.to_vec(),
    })
}

pub fn fills_gap(hero_roles: &[String], advice: &CompAdvice) -> bool {
    hero_roles
        .iter()
        .filter_map(|role| canonical_role(role))
        .any(|role| advice.needed_roles.contains(&role))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Locale, Scope, Source};
    use serde_json::json;

    fn roles(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).into()).collect()
    }

    #[test]
    fn composition_cues_follow_priority() {
        let cases = [
            (
                ["Mage", "Mage", "Mage", "Support", "Support"],
                "缺前排",
                FRONTLINE,
            ),
            (
                ["Tank", "Mage", "Mage", "Support", "Support"],
                "偏重法伤 · 建议补物理",
                PHYSICAL,
            ),
            (
                ["Fighter", "Fighter", "Assassin", "Assassin", "Tank"],
                "偏重物理 · 建议补法伤",
                MAGIC,
            ),
            (
                ["Tank", "Fighter", "Assassin", "Support", "Tank"],
                "缺远程输出",
                RANGED,
            ),
            (
                ["Tank", "Fighter", "Marksman", "Mage", "Support"],
                "阵容均衡",
                &[][..],
            ),
        ];
        for (team, summary, needed_roles) in cases {
            let team = team.map(|role| roles(&[role]));
            assert_eq!(
                analyze(&team),
                Some(CompAdvice {
                    summary: summary.into(),
                    warning: !needed_roles.is_empty(),
                    needed_roles: needed_roles.to_vec(),
                })
            );
        }
    }

    #[test]
    fn missing_roles_do_not_count_and_multiple_roles_are_not_multiple_champions() {
        let valid = [
            roles(&["Tank"]),
            roles(&["Support", "Mage", "Mage"]),
            roles(&["Support", "Mage"]),
        ];
        assert!(analyze(&[valid[0].clone(), valid[1].clone(), roles(&["Unknown", ""])]).is_none());
        assert_eq!(analyze(&valid).unwrap().summary, "阵容均衡");
        assert_eq!(
            analyze(&[roles(&["Tank"]), roles(&["Fighter"]), roles(&["Support"])])
                .unwrap()
                .summary,
            "阵容均衡"
        );
        let hybrid = [
            roles(&["Tank"]),
            roles(&["Support"]),
            roles(&["Mage", "Assassin"]),
            roles(&["Mage"]),
            roles(&["Mage"]),
        ];
        assert_eq!(analyze(&hybrid).unwrap().summary, "阵容均衡");
    }

    #[test]
    fn a_secondary_role_can_fill_a_gap() {
        let advice =
            analyze(&[roles(&["Mage"]), roles(&["Marksman"]), roles(&["Support"])]).unwrap();
        assert!(fills_gap(&roles(&["Assassin", " fighter "]), &advice));
        assert!(!fills_gap(&roles(&["Support"]), &advice));
        assert!(!fills_gap(&[], &advice));
        let balanced =
            analyze(&[roles(&["Tank"]), roles(&["Marksman"]), roles(&["Mage"])]).unwrap();
        assert!(!fills_gap(&roles(&["Tank"]), &balanced));
    }

    #[test]
    fn catalog_preserves_role_priority_and_skips_invalid_metadata() {
        let mut data = Prepared {
            locale: Locale::ZhCn,
            version: "16.23".into(),
            source: Source::Cache,
            scope: Scope::Champions,
            documents: [(
                "champions.json".into(),
                json!({"data":[
                    {"id":1,"roles":["mage", "Support", "Mage", "invalid", 2]},
                    {"id":2,"roles":null},
                    {"id":0,"roles":["Tank"]},
                    {"id":4294967296_u64,"roles":["Tank"]}
                ]}),
            )]
            .into(),
            catalog: HashMap::new(),
            mechanisms: None,
            current_augments: false,
        };
        assert_eq!(
            champion_roles(&data),
            [(1, roles(&["Mage", "Support"]))].into()
        );
        data.documents.clear();
        assert!(champion_roles(&data).is_empty());
    }
}
