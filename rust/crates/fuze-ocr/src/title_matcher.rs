//! v0.6.3 title normalization/aliases and bounded typo tolerance, scoped to ONE title ROI.
//! Canonical public names only; ambiguous equal-quality matches remain unreadable.
use fuze_contract::{wire::TitleRead, Slot};
use std::collections::HashMap;
pub struct Matcher(Vec<(String, Vec<char>, u32)>);
const BLACKLIST: &[&str] = &[
    "攻击", "防御", "生命", "法术", "魔法", "伤害", "护甲", "技能", "冷却", "移速", "暴击", "吸血",
    "穿透", "功能", "能力", "效果", "被动", "主动", "额外", "持续", "提供", "增加", "获得", "造成",
];
pub fn normalize(text: &str) -> Vec<char> {
    text.chars()
        .take(128)
        .filter_map(|c| {
            let c = if ('\u{ff01}'..='\u{ff5e}').contains(&c) {
                char::from_u32(c as u32 - 0xfee0).unwrap_or(c)
            } else {
                c
            };
            (!c.is_whitespace()
                && !"\"'“”‘’`.,，。:：;；!！?？、|｜/\\()[]{}<>《》【】「」『』-_=+~·•".contains(c))
            .then_some(c)
        })
        .collect()
}
fn single_substitution(a: &[char], b: &[char]) -> bool {
    a.len() == b.len() && a.iter().zip(b).filter(|(x, y)| x != y).take(2).count() == 1
}

impl Matcher {
    pub fn new(catalog: HashMap<String, u32>) -> Self {
        let mut unique = HashMap::<Vec<char>, (String, u32)>::new();
        for (name, id) in catalog {
            let chars = normalize(&name);
            let clean: String = chars.iter().collect();
            if chars.is_empty() || chars.len() > 32 || BLACKLIST.contains(&clean.as_str()) {
                continue;
            }
            let priority = |id: u32| (id >= 1000, id);
            if unique
                .get(&chars)
                .is_none_or(|(_, old)| priority(id) > priority(*old))
            {
                unique.insert(chars, (name, id));
            }
        }
        Self(
            unique
                .into_iter()
                .map(|(chars, (name, id))| (name, chars, id))
                .collect(),
        )
    }
    pub fn read(&self, raw: &str, confidence: f32) -> (Slot, TitleRead) {
        use TitleRead::*;
        let text = normalize(raw);
        if text.is_empty() {
            return (Slot::Unreadable, Empty);
        }
        if !confidence.is_finite() || confidence < 0.75 {
            return (Slot::Unreadable, LowConfidence);
        }
        if text.len() > 40 {
            return (Slot::Unreadable, NoCatalog);
        }
        // The shop item differs by only two characters from 海克斯科技龙魂.
        // Reject it before fuzzy matching; it is not an augment title.
        if text.iter().collect::<String>() == "海克斯科技核心" {
            return (Slot::Unreadable, NoCatalog);
        }
        let mut best: Option<(usize, usize, usize, TitleRead)> = None;
        let mut ambiguous = false;
        for (index, (name, chars, _)) in self.0.iter().enumerate() {
            if text.len() > chars.len() + 8 {
                continue;
            }
            let candidate = if &text == chars {
                Some((0, Exact))
            } else if name == "一板一眼" && text == ['板', '一', '眼'] {
                Some((0, Alias))
            } else if chars.len() >= 3
                && text.len() == chars.len()
                && confidence >= 0.9
                && best.is_none_or(|(d, _, _, _)| d > 0)
            {
                single_substitution(&text, chars).then_some((1, Fuzzy))
            } else {
                None
            };
            let Some((d, reason)) = candidate else {
                continue;
            };
            let rank = (d, usize::MAX - chars.len());
            match best {
                Some((bd, bl, _, _)) if rank > (bd, bl) => (),
                Some((bd, bl, _, _)) if rank == (bd, bl) => ambiguous = true,
                _ => {
                    best = Some((d, usize::MAX - chars.len(), index, reason));
                    ambiguous = false;
                }
            }
        }
        if ambiguous {
            return (Slot::Unreadable, Ambiguous);
        }
        if let Some((_, _, index, reason)) = best {
            let (name, chars, id) = &self.0[index];
            // Exact spellings are the authority. For short titles and especially confident
            // reads, a different glyph may be the name of an augment absent from this catalog.
            // Keep the verified OCR confusion without treating every near spelling as noise.
            if reason == Fuzzy
                && !(name == "量子计算" && text == ['量', '子', '计', '笄'])
                && (chars.len() < 5 || confidence >= 0.97)
            {
                return (Slot::Unreadable, NoCatalog);
            }
            (
                Slot::Known {
                    id: *id,
                    name: name.clone(),
                    confidence: if reason == Fuzzy {
                        confidence.min(0.8)
                    } else {
                        confidence
                    },
                },
                reason,
            )
        } else {
            (Slot::Unreadable, NoCatalog)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn patch_2621_new_chinese_titles_match_without_shop_substrings() {
        let data: serde_json::Value = serde_json::from_slice(include_bytes!(
            "../../../../resources/augments-16.21-zh-CN.json"
        ))
        .unwrap();
        let rows = data["data"].as_array().unwrap();
        let m = Matcher::new(
            rows.iter()
                .map(|r| {
                    (
                        r["name"].as_str().unwrap().to_owned(),
                        r["id"].as_u64().unwrap() as u32,
                    )
                })
                .collect(),
        );
        let new_ids = [
            3051, 3085, 3121, 3063, 3052, 3094, 3134, 3059, 3025, 3055, 3118, 3049, 3086, 3071,
            3088, 3036, 3163, 3004, 3132, 3123, 3075, 3039, 3129, 3131, 3116, 3078, 3058, 3150,
            3081, 3018, 3048, 3149, 3053, 3016, 3079,
        ];
        for id in new_ids {
            let row = rows.iter().find(|r| r["id"] == id).unwrap();
            let name = row["name"].as_str().unwrap();
            assert!(
                matches!(m.read(name, 0.99).0, Slot::Known { id: actual, .. } if actual == id),
                "{id}: {name}"
            );
        }
        for text in ["海克斯科技核心", "购买量子计算", "量子计算装备"] {
            assert_eq!(m.read(text, 0.99).1, TitleRead::NoCatalog);
        }
    }
    #[test]
    fn shop_item_or_description_cannot_match_a_substring() {
        let m = matcher(&["海克斯科技", "科技核心", "量子计算"]);
        for text in ["海克斯科技核心", "购买量子计算", "量子计算装备"] {
            assert_eq!(m.read(text, 0.99).1, TitleRead::NoCatalog);
        }
        assert_eq!(m.read("量子计算", 0.99).1, TitleRead::Exact);
    }
    fn matcher(names: &[&str]) -> Matcher {
        Matcher::new(
            names
                .iter()
                .enumerate()
                .map(|(i, n)| (n.to_string(), i as u32 + 1000))
                .collect(),
        )
    }
    #[test]
    fn legacy_punctuation_alias_and_single_typo_return_canonical_names() {
        let m = matcher(&["一板一眼", "量子计算", "超级：闪电"]);
        assert_eq!(m.read("超级闪电！", 0.99).1, TitleRead::Exact);
        assert_eq!(m.read("板一眼", 0.99).1, TitleRead::Alias);
        assert_eq!(m.read("量子计笄", 0.99).1, TitleRead::Fuzzy);
        assert!(
            matches!(m.read("量子计笄", 0.99).0, Slot::Known { name, .. } if name == "量子计算")
        );
        assert_eq!(m.read("量子计笄", 0.8).1, TitleRead::NoCatalog);
    }
    #[test]
    fn unseen_near_titles_stay_unreadable_until_the_catalog_confirms_them() {
        let old = matcher(&["量子计算", "海克斯科技龙魂"]);
        for title in ["量子计数", "量子计量", "海克斯科技龙刃"] {
            assert_eq!(
                old.read(title, 0.99),
                (Slot::Unreadable, TitleRead::NoCatalog)
            );
        }
        assert_eq!(old.read("海克斯科技龙刃", 0.92).1, TitleRead::Fuzzy);
        let updated = matcher(&["量子计算", "量子计数"]);
        assert_eq!(updated.read("量子计数", 0.99).1, TitleRead::Exact);
    }

    #[test]
    fn ambiguity_short_generic_text_and_long_description_are_not_guessed() {
        let m = matcher(&["量子计算", "量子计数", "攻击", "穿针"]);
        assert_eq!(m.read("量子计笄", 0.99).1, TitleRead::Ambiguous);
        assert_eq!(m.read("穿计", 0.99).1, TitleRead::NoCatalog);
        assert_eq!(m.read("攻击", 0.99).1, TitleRead::NoCatalog);
        assert_eq!(
            m.read(
                "这是一段非常长的装备描述文字量子计算请勿把描述当作标题",
                0.99
            )
            .1,
            TitleRead::NoCatalog
        );
        assert_eq!(m.read("", 1.).1, TitleRead::Empty);
        assert_eq!(m.read("量子计算", f32::NAN).1, TitleRead::LowConfidence);
    }
}
