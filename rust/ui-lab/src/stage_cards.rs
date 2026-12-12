//! Comparable historical evidence for the displayed offer. Never infers a claim stage.
use fuze_contract::{CardSlots, Layout};
use fuze_data::{
    contextual_advice::{self, Candidate, Choice, Decision, Reason, StagePattern},
    decision_evidence::{self, AugmentHistory, HeroReference, HistoryContext, Rate},
};
use fuze_lcu::reconnect::State;
use fuze_runtime::session::Phase;
use fuze_worker_host::{
    desktop::Status,
    overlay_frame::Frame,
    stage_reference::{self, Access, Request, Service, Snapshot, Store},
};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HistoryDisplay {
    /// Native graph inputs. Proportions remain 0..=1; differences are percentage points.
    pub rate: Option<Rate>,
    pub hero_rate: Option<f64>,
    pub delta_points: Option<f64>,
    pub relation: String,
    pub delta: String,
    pub samples: String,
    pub interval: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StageDisplay {
    pub other_slot: usize,
    /// Existing per-stage comparisons. None is no direction, never the current stage.
    pub orders: [Option<std::cmp::Ordering>; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteKind {
    Current,
    Future,
    CrossHero,
}

/// Only observed routes enter this display model. Missing data has no card row.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteDisplay {
    pub kind: RouteKind,
    /// Current partners, or just the missing partners of a future route.
    pub ids: Vec<u32>,
    pub partners: String,
    /// Other heroes' routes never supply a rate for the current hero.
    pub rate: Option<Rate>,
}

/// A missing partner to watch for, not a scored or completed combination.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteTarget {
    pub id: u32,
    pub name: String,
    pub icon: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Comparison {
    pub decisions: CardSlots<Decision>,
    pub tiers: CardSlots<Option<contextual_advice::Tier>>,
    pub suggest_reroll: bool,
    pub reroll_advice: Option<fuze_data::reroll_ev::RerollAdvice>,
    pub reasons: CardSlots<String>,
    pub stage_summary: CardSlots<String>,
    pub history: CardSlots<HistoryDisplay>,
    /// Only rows satisfying the existing batch/patch gates are drawn as stage charts.
    pub stage_rates: CardSlots<[Option<Rate>; 4]>,
    pub stage_contrast: CardSlots<Option<StageDisplay>>,
    pub routes: CardSlots<Vec<RouteDisplay>>,
    /// Existing future-route order: first target, then at most three other targets.
    pub future_targets: CardSlots<Vec<RouteTarget>>,
    /// One source line only when every visible numeric/route module shares this scope.
    pub footer: String,
    pub mechanisms: CardSlots<Option<fuze_data::mechanism_reference::Notice>>,
    pub signatures: CardSlots<Option<fuze_data::signature_augments::SignatureTag>>,
    pub matchup_cues: CardSlots<Option<String>>,
    pub enemy_summary: String,
    pub build_pivots: CardSlots<Option<String>>,
    pub combos: CardSlots<fuze_worker_host::augment_combos::Reference>,
    /// Other champions' observed routes are display-only and never become hero evidence.
    pub cross_hero: CardSlots<Option<fuze_worker_host::cross_hero_routes::Reference>>,
    pub combo_secondary: CardSlots<String>,
    pub current_combos: CardSlots<bool>,
    pub combo_alternatives: CardSlots<usize>,
    pub values: CardSlots<[String; 4]>,
    pub samples: CardSlots<[String; 4]>,
    pub details: CardSlots<String>,
    pub source: String,
}
impl Default for Comparison {
    fn default() -> Self {
        Self::for_layout(Layout::Three)
    }
}
impl Comparison {
    pub(crate) fn for_layout(layout: Layout) -> Self {
        Self {
            decisions: layout.empty_slots(),
            tiers: layout.empty_slots(),
            suggest_reroll: false,
            reroll_advice: None,
            reasons: layout.empty_slots(),
            stage_summary: layout.empty_slots(),
            history: layout.empty_slots(),
            stage_rates: layout.empty_slots(),
            stage_contrast: layout.empty_slots(),
            routes: layout.empty_slots(),
            future_targets: layout.empty_slots(),
            footer: String::new(),
            mechanisms: layout.empty_slots(),
            signatures: layout.empty_slots(),
            matchup_cues: layout.empty_slots(),
            enemy_summary: String::new(),
            build_pivots: layout.empty_slots(),
            combos: layout.empty_slots(),
            cross_hero: layout.empty_slots(),
            combo_secondary: layout.empty_slots(),
            current_combos: layout.empty_slots(),
            combo_alternatives: layout.empty_slots(),
            values: CardSlots::from_fn(layout, |_| std::array::from_fn(|_| "—".into())),
            samples: CardSlots::from_fn(layout, |_| std::array::from_fn(|_| "—".into())),
            details: layout.empty_slots(),
            source: "阶段参考暂无缓存 · 选人及加载时准备，局内不联网".into(),
        }
    }

    pub fn decision(&self, index: usize, id: Option<u32>) -> Option<&Decision> {
        self.decisions
            .get(index)
            .filter(|d| id.is_some() && d.candidate_id == id)
    }
    pub fn preferred(&self, index: usize, id: Option<u32>) -> bool {
        self.decision(index, id)
            .is_some_and(|d| d.choice == Choice::Preferred)
    }
}
pub fn compare(
    snapshot: Option<&Snapshot>,
    champion: u32,
    ids: impl Into<CardSlots<Option<u32>>>,
    dataset: &str,
    at: u64,
) -> Comparison {
    let ids = ids.into();
    let mut view = Comparison::for_layout(ids.layout());
    let Some(s) = snapshot.filter(|s| s.usable(champion, at)) else {
        if snapshot.is_some_and(|s| s.champion == champion && s.fetched <= at) {
            view.source = "阶段缓存已过期 · 暂不参与情境判断".into();
        }
        return view;
    };
    view.source = format!(
        "阶段参考 · ARAMKit {} · {} · 地区未确认{}{}",
        s.patch,
        s.date,
        if s.patch_matches(dataset) {
            ""
        } else {
            " · 与本地补丁不同"
        },
        if s.stale(at) {
            " · 缓存待刷新"
        } else {
            ""
        }
    );
    for (i, id) in ids.iter().copied().enumerate() {
        let Some(id) = id else { continue };
        let mut details = Vec::new();
        for j in 0..4 {
            let row = s.rows[j + 1].iter().find(|r| r.id == id);
            let value = match row {
                Some(r) => format!("{:.1}%", r.win * 100.),
                None => "—".into(),
            };
            view.samples[i][j] = row.map_or_else(
                || "—".into(),
                |r| format!("{}{}", r.samples, if r.samples < 200 { "*" } else { "" }),
            );
            details.push(match row {
                Some(r) if r.samples >= 200 => {
                    format!("第 {} 次：{} · {} 场", j + 1, value, r.samples)
                }
                Some(r) => format!("第 {} 次：{} · {} 场 · 少样本", j + 1, value, r.samples),
                None => format!("第 {} 次：暂无统计", j + 1),
            });
            view.values[i][j] = value;
            view.stage_rates[i][j] = row.filter(|_| s.patch_matches(dataset)).and_then(|r| {
                display_rate(Some(Rate {
                    value: r.win,
                    games: Some(r.samples),
                    wins: None,
                }))
            });
        }
        view.details[i] = format!(
            "\n\n{}\n{}\n四次正式选择的历史参考，当前轮次未确认；缺失阶段不算优势证据。",
            view.source,
            details.join("\n")
        );
    }
    if view.stage_rates.iter().flatten().any(Option::is_some) {
        view.footer = display_scope(fuze_data::aramkit::SOURCE, &s.patch, &s.date)
            .map_or_else(String::new, |(source, patch, date)| {
                format!("{source} · {patch} · {date}")
            });
    }
    view
}

fn display_rate(rate: Option<Rate>) -> Option<Rate> {
    rate.filter(|r| r.value.is_finite() && (0.0..=1.0).contains(&r.value))
}

fn historical(
    row: Option<&AugmentHistory>,
    baseline: Option<&HeroReference>,
    fallback: Option<Rate>,
) -> HistoryDisplay {
    let rate = display_rate(row.and_then(|r| r.rate).or(fallback));
    let comparison = row
        .and_then(|r| r.comparison.as_ref())
        .filter(|h| h.delta.is_finite() && (-1.0..=1.0).contains(&h.delta));
    let delta_points = comparison.map(|h| h.delta * 100.);
    let delta = delta_points.map_or_else(String::new, |value| format!("{value:+.1} 个百分点"));
    let relation = comparison
        .map_or("", |h| match h.relation {
            decision_evidence::Relation::Higher => "高于英雄均值",
            decision_evidence::Relation::Near => "接近英雄均值",
            decision_evidence::Relation::Lower => "低于英雄均值",
        })
        .into();
    let samples = rate.and_then(|r| r.games).map_or_else(String::new, |n| {
        format!("{n} 场{}", if n < 200 { " · 少样本" } else { "" })
    });
    let hero_rate = baseline
        .filter(|_| comparison.is_some())
        .and_then(|b| display_rate(Some(b.rate)))
        .map(|r| r.value);
    let interval = rate
        .and_then(|r| decision_evidence::interval95(r.value, r.games?))
        .map_or_else(String::new, |r| {
            format!("约95%区间 {:.1}–{:.1}%", r.lower * 100., r.upper * 100.)
        });
    HistoryDisplay {
        rate,
        hero_rate,
        delta_points,
        relation,
        delta,
        samples,
        interval,
    }
}

fn short_name(id: u32, names: &HashMap<u32, String>) -> String {
    let name = names.get(&id).filter(|n| !n.trim().is_empty());
    match name {
        Some(name) if name.chars().count() > 12 => {
            format!("{}…", name.chars().take(11).collect::<String>())
        }
        Some(name) => name.clone(),
        None => format!("强化 #{id}"),
    }
}

pub(crate) fn reason_text(decision: &Decision, names: &HashMap<u32, String>) -> String {
    let other_name = |id| {
        let name = short_name(id, names);
        if name.chars().count() > 8 {
            format!("{}…", name.chars().take(7).collect::<String>())
        } else {
            name
        }
    };
    match &decision.reason {
        Reason::OverallRank if decision.choice == Choice::Preferred => "整体参考靠前".into(),
        Reason::OverallRank => String::new(),
        Reason::StageAdvantage { other } => format!("四次均优于{}", other_name(*other)),
        Reason::StageAlternative { other } => format!("四次均弱于{}", other_name(*other)),
        Reason::ComboAdvantage { other, .. } => format!("同搭配优于{}", other_name(*other)),
        Reason::ComboAlternative { other, .. } => format!("同搭配弱于{}", other_name(*other)),
        Reason::FutureOnly => "可规划后续搭配".into(),
        Reason::ComparableTie => "本组表现接近".into(),
        Reason::ConflictingEvidence => "参考存在分歧 · 沿用整体排序".into(),
        Reason::PartialOffer | Reason::MissingEvidence => String::new(),
    }
}

pub(crate) fn stage_text(decision: &Decision) -> String {
    match decision.stage.pattern {
        StagePattern::Consistent => "四次选择表现一致".into(),
        StagePattern::Reversal => "不同选择次数表现有差异".into(),
        _ => String::new(),
    }
}

pub(crate) fn slot_label(count: usize, slot: usize) -> &'static str {
    if count <= 3 {
        match slot {
            0 => "左",
            1 => "中",
            2 => "右",
            _ => "其他",
        }
    } else {
        match slot {
            0 => "1号",
            1 => "2号",
            2 => "3号",
            3 => "4号",
            _ => "其他",
        }
    }
}

/// Explain a comparison within each stage, never the same augment across populations.
/// The candidates already passed the source/batch checks used by the decision engine.
fn stage_comparison(
    candidates: &[Candidate],
    index: usize,
    decision: &Decision,
    names: &HashMap<u32, String>,
) -> Option<(String, String, StageDisplay)> {
    use std::cmp::Ordering;
    let requested = match decision.reason {
        Reason::StageAdvantage { other } | Reason::StageAlternative { other } => Some(other),
        _ => None,
    };
    let mut choices: Vec<_> = candidates
        .iter()
        .enumerate()
        .filter(|(other, _)| *other != index)
        .filter_map(|(other, candidate)| {
            contextual_advice::stage_contrast(&candidates[index], candidate)
                .map(|contrast| (other, contrast))
        })
        .collect();
    choices.sort_by(|(_, a), (_, b)| {
        let key = |c: &contextual_advice::StageContrast| {
            (
                requested == Some(c.other),
                c.is_reversal(),
                c.consistent_order().is_some(),
                c.orders.iter().filter(|o| o.is_some()).count(),
            )
        };
        key(b).cmp(&key(a)).then(a.other.cmp(&b.other))
    });
    let (other_slot, contrast) = choices.first()?;
    let stages = |order| {
        contrast
            .orders
            .iter()
            .enumerate()
            .filter(|(_, o)| **o == Some(order))
            .map(|(i, _)| (i + 1).to_string())
            .collect::<Vec<_>>()
            .join("/")
    };
    let better = stages(Ordering::Greater);
    let worse = stages(Ordering::Less);
    let directions = if let Some(order) = contrast.consistent_order() {
        if order == Ordering::Greater {
            "四次均优".into()
        } else {
            "四次均弱".into()
        }
    } else {
        let mut parts = Vec::new();
        if !better.is_empty() {
            parts.push(format!("{better}优"));
        }
        if !worse.is_empty() {
            parts.push(format!("{worse}弱"));
        }
        parts.join(" · ")
    };
    let target_label = slot_label(candidates.len(), *other_slot);
    let summary = format!("对{target_label}卡：{directions}");
    let detail = format!(
        "\n\n阶段对照对象：{}（{}卡）\n{}\n未标记的阶段缺少明确比较证据。优/弱仅比较同阶段的两项历史记录，不代表该强化跨阶段变强或变弱；当前正式轮次仍未确认。",
        names.get(&contrast.other).cloned().unwrap_or_else(|| format!("强化 #{}", contrast.other)),
        target_label,
        contrast.orders.iter().enumerate().map(|(i, order)| format!(
            "第{}次：{}", i + 1, match order {
                Some(Ordering::Greater) => "本卡历史胜率较高",
                Some(Ordering::Less) => "对方历史胜率较高",
                _ => "未分出明确方向",
            }
        )).collect::<Vec<_>>().join("\n")
    );
    Some((
        summary,
        detail,
        StageDisplay {
            other_slot: *other_slot,
            orders: contrast.orders,
        },
    ))
}

fn compact_partners(ids: &[u32], names: &HashMap<u32, String>) -> String {
    let parts: Vec<_> = ids
        .iter()
        .map(|id| {
            names
                .get(id)
                .filter(|name| !name.trim().is_empty())
                .cloned()
                .unwrap_or_else(|| format!("强化 #{id}"))
        })
        .collect();
    let full = parts.join(" + ");
    if full.chars().count() <= 12 {
        full
    } else if parts.len() == 1 {
        format!("{}…", full.chars().take(11).collect::<String>())
    } else {
        format!(
            "{}等{}项",
            parts[0].chars().take(7).collect::<String>(),
            parts.len()
        )
    }
}

fn route_rows<'a>(
    evidence: &'a fuze_worker_host::augment_combos::CandidateEvidence,
    chosen: Option<&[u32]>,
) -> [Option<&'a fuze_worker_host::augment_combos::ComboEvidence>; 2] {
    let chosen = chosen.map(|ids| {
        let mut ids = ids.to_vec();
        ids.sort_unstable();
        ids.dedup();
        ids
    });
    let primary = chosen
        .as_ref()
        .and_then(|ids| evidence.current.iter().find(|row| row.required == *ids))
        .or_else(|| evidence.current.first())
        .or_else(|| evidence.future.first());
    let Some(primary) = primary else {
        return [None, None];
    };
    let secondary = evidence
        .current
        .iter()
        .chain(&evidence.future)
        .find(|row| row.members != primary.members);
    [Some(primary), secondary]
}

fn display_routes(
    evidence: &fuze_worker_host::augment_combos::CandidateEvidence,
    chosen: Option<&[u32]>,
    names: &HashMap<u32, String>,
) -> Vec<RouteDisplay> {
    if !matches!(
        evidence.source,
        fuze_worker_host::augment_combos::SourceState::Ready { .. }
    ) {
        return Vec::new();
    }
    route_rows(evidence, chosen)
        .into_iter()
        .flatten()
        .map(|row| {
            let (kind, ids) = if row.missing.is_empty() {
                (RouteKind::Current, &row.required)
            } else {
                (RouteKind::Future, &row.missing)
            };
            RouteDisplay {
                kind,
                ids: ids.clone(),
                partners: compact_partners(ids, names),
                rate: display_rate(Some(Rate {
                    value: row.win,
                    games: Some(row.samples),
                    wins: None,
                })),
            }
        })
        .collect()
}

fn display_future_targets(
    evidence: &fuze_worker_host::augment_combos::CandidateEvidence,
    names: &HashMap<u32, String>,
    icons: &HashMap<u32, String>,
) -> Vec<RouteTarget> {
    if !matches!(
        evidence.source,
        fuze_worker_host::augment_combos::SourceState::Ready { .. }
    ) {
        return Vec::new();
    }
    let mut targets: Vec<RouteTarget> = Vec::with_capacity(4);
    // evaluate already orders by fewer missing partners, greater support and
    // stable member IDs. Keep that order without promoting observed win rates.
    for id in evidence.future.iter().flat_map(|row| &row.missing) {
        if targets.iter().any(|target| target.id == *id) {
            continue;
        }
        targets.push(RouteTarget {
            id: *id,
            name: names
                .get(id)
                .filter(|name| !name.trim().is_empty())
                .cloned()
                .unwrap_or_else(|| format!("强化 #{id}")),
            icon: icons.get(id).cloned().unwrap_or_default(),
        });
        if targets.len() == 4 {
            break;
        }
    }
    targets
}

/// Production cards cannot open details, so a second real route must have a name.
fn secondary_route(
    evidence: &fuze_worker_host::augment_combos::CandidateEvidence,
    chosen: Option<&[u32]>,
    names: &HashMap<u32, String>,
) -> String {
    route_rows(evidence, chosen)[1].map_or_else(String::new, |row| {
        let (prefix, ids) = if row.missing.is_empty() {
            ("另搭配", &row.required)
        } else {
            ("另后续", &row.missing)
        };
        format!("{prefix} · {}", compact_partners(ids, names))
    })
}

fn display_scope(source: &str, patch: &str, date: &str) -> Option<(String, String, String)> {
    let known = |value: &str| {
        let value = value.trim();
        !value.is_empty()
            && !value.eq_ignore_ascii_case("unknown")
            && !matches!(value, "未知" | "未提供" | "未确认" | "—")
    };
    let date_bytes = date.as_bytes();
    let dated = date_bytes.len() == 10
        && date_bytes.iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        });
    if !known(source) || fuze_data::recognition::patch(patch).is_none() || !dated {
        return None;
    }
    Some((source.into(), patch.into(), date.into()))
}

fn shared_footer(
    view: &Comparison,
    ids: CardSlots<Option<u32>>,
    history: Option<&HistoryContext>,
    snapshot: Option<&Snapshot>,
    routes: Option<&fuze_data::combination_routes::Index>,
) -> String {
    let mut common = None;
    let mut accept = |source: &str, patch: &str, date: &str| {
        let Some(scope) = display_scope(source, patch, date) else {
            return false;
        };
        if let Some(existing) = &common {
            *existing == scope
        } else {
            common = Some(scope);
            true
        }
    };
    for (i, id) in ids.iter().copied().enumerate() {
        if view.history[i].rate.is_some() {
            let Some(row) = history.and_then(|h| id.and_then(|id| h.by_augment.get(&id))) else {
                return String::new();
            };
            if !accept(&row.scope.source, &row.scope.patch, &row.scope.date) {
                return String::new();
            }
        }
        let hero_reference = view.stage_rates[i].iter().any(Option::is_some)
            || !view.future_targets[i].is_empty()
            || view.routes[i]
                .iter()
                .any(|r| r.kind != RouteKind::CrossHero);
        if hero_reference {
            let Some(snapshot) = snapshot else {
                return String::new();
            };
            if !accept(fuze_data::aramkit::SOURCE, &snapshot.patch, &snapshot.date) {
                return String::new();
            }
        }
        if view.routes[i]
            .iter()
            .any(|r| r.kind == RouteKind::CrossHero)
        {
            let Some(routes) = routes else {
                return String::new();
            };
            if !accept(fuze_data::aramkit::SOURCE, &routes.patch, &routes.date) {
                return String::new();
            }
        }
    }
    common.map_or_else(String::new, |(source, patch, date)| {
        format!("{source} · {patch} · {date}")
    })
}

fn same_arc<T: PartialEq>(a: Option<&Arc<T>>, b: Option<&Arc<T>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b) || **a == **b,
        (None, None) => true,
        _ => false,
    }
}

struct Rendered {
    champion: u32,
    dataset: String,
    ids: CardSlots<Option<u32>>,
    cards: CardSlots<Option<Arc<fuze_data::champion_detail::Augment>>>,
    scores: CardSlots<Option<f64>>,
    history: Option<Arc<HistoryContext>>,
    snapshot: Option<Arc<Snapshot>>,
    routes: Option<Arc<fuze_data::combination_routes::Index>>,
    signatures: Arc<HashMap<u32, fuze_data::signature_augments::SignatureTag>>,
    pool: Arc<fuze_data::reroll_ev::ChampionPool>,
    enemy_index: Arc<fuze_data::enemy_comp::ChampionIndex>,
    enemies: Arc<Vec<String>>,
    stale: bool,
    usable: bool,
    view: Arc<Comparison>,
}

#[derive(Clone, PartialEq)]
struct Context {
    champion: u32,
    dataset: String,
    prepare: bool,
}
pub struct Reference {
    roots: Vec<fuze_data::Root>,
    owned: fuze_worker_host::augment_picks::Owned,
    patch: String,
    pub store: Arc<Store>,
    offline: bool,
    service: Option<Service>,
    context: Option<Context>,
    since: Instant,
    requested: bool,
    retry: Option<u64>,
    serial: u64,
    snapshot: Option<Arc<Snapshot>>,
    routes: Option<Arc<fuze_data::combination_routes::Index>>,
    names: Arc<HashMap<u32, String>>,
    icons: Arc<HashMap<u32, String>>,
    signatures: Arc<HashMap<u32, fuze_data::signature_augments::SignatureTag>>,
    mechanisms: Option<Arc<fuze_data::mechanism_reference::Rules>>,
    pool: Arc<fuze_data::reroll_ev::ChampionPool>,
    enemy_index: Arc<fuze_data::enemy_comp::ChampionIndex>,
    enemies: Arc<Vec<String>>,
    rendered: Option<Rendered>,
}
impl Reference {
    /// Isolated renderer reviews inject their synthetic source through the same
    /// adapter as live cards, without creating a service or accessing local data.
    pub(crate) fn review(
        frame: &Frame,
        champion: u32,
        snapshot: Option<Snapshot>,
    ) -> Arc<Comparison> {
        let mut reference = Self::new(true);
        reference.context = Some(Context {
            champion,
            dataset: frame.snapshot.dataset_version.clone(),
            prepare: false,
        });
        reference.patch = snapshot
            .as_ref()
            .map(|s| s.patch.clone())
            .unwrap_or_default();
        reference.snapshot = snapshot.map(Arc::new);
        reference.cards(frame)
    }
    /// The public preview has no active game or confirmed ownership. Reuse the
    /// same relative-choice adapter without starting a service or inventing stages.
    pub fn preview(frame: &Frame, champion: u32) -> Arc<Comparison> {
        let mut reference = Self::new(true);
        reference.context = Some(Context {
            champion,
            dataset: frame.snapshot.dataset_version.clone(),
            prepare: false,
        });
        reference.cards(frame)
    }
    pub fn new(offline: bool) -> Self {
        Self::with_roots(offline, Vec::new())
    }
    pub fn with_roots(offline: bool, roots: Vec<fuze_data::Root>) -> Self {
        let store = Arc::new(Store::default());
        store.allow_network(false);
        Self {
            roots,
            owned: Default::default(),
            patch: String::new(),
            store,
            offline,
            service: None,
            context: None,
            since: Instant::now(),
            requested: false,
            retry: None,
            serial: 0,
            snapshot: None,
            routes: None,
            names: Default::default(),
            icons: Default::default(),
            signatures: Default::default(),
            mechanisms: None,
            pool: Default::default(),
            enemy_index: Default::default(),
            enemies: Default::default(),
            rendered: None,
        }
    }
    pub fn update(&mut self, status: &Status) {
        if *self.owned != *status.pipeline.picked
            || self.patch != status.recognition.reference
            || *self.enemies != *status.enemies
        {
            self.owned = status.pipeline.picked.clone();
            self.patch = status.recognition.reference.clone();
            self.enemies = status.enemies.clone();
            self.rendered = None;
        }
        let prepare = status.mode == 1
            && matches!(
                status.connection,
                Some(State::Connected(Phase::ChampSelect | Phase::Loading))
            );
        self.store.allow_network(prepare);
        let view = if status.mode != 1 || !status.preferences.augment_overlay {
            None
        } else if prepare {
            status.selection.as_ref()
        } else if matches!(status.connection, Some(State::Connected(Phase::InProgress))) {
            status.playing.as_ref()
        } else {
            None
        };
        let mut next = view
            .and_then(|v| {
                Some(Context {
                    champion: v.team.get(v.local_slot?)?.id,
                    dataset: v.version.clone(),
                    prepare,
                })
            })
            .filter(|c| c.champion > 0);
        // Carry only the last verified selection into Loading; gameplay checks the actual
        // champion again. No extra LCU query and never use this to infer a reward stage.
        if next.is_none()
            && prepare
            && status.preferences.augment_overlay
            && matches!(status.connection, Some(State::Connected(Phase::Loading)))
        {
            next = self.context.clone().filter(|c| c.prepare);
        }
        if next != self.context {
            if let Some(service) = &self.service {
                service.request(None);
            }
            self.context = next;
            self.since = Instant::now();
            self.requested = false;
            self.retry = None;
            self.snapshot = None;
            self.routes = None;
            self.names = Default::default();
            self.icons = Default::default();
            self.signatures = Default::default();
            self.mechanisms = None;
            self.pool = Default::default();
            self.rendered = None;
        }
        let Some(context) = &self.context else { return };
        let at = stage_reference::now();
        if let Some(s) = self.store.peek(context.champion, at) {
            self.snapshot = Some(s);
        }
        // Keep an observed expired snapshot so the UI can distinguish expiry from
        // data never loaded. Neither compare() nor the adapter uses expired rows.
        if let Some(reply) = self.service.as_ref().and_then(|s| s.changed(self.serial)) {
            self.serial = reply.serial;
            if !same_arc(self.routes.as_ref(), reply.routes.as_ref()) {
                self.routes = reply.routes.clone();
                self.rendered = None;
            }
            if !same_arc(Some(&self.names), Some(&reply.names)) {
                self.names = reply.names.clone();
                self.rendered = None;
            }
            if !same_arc(Some(&self.icons), Some(&reply.icons)) {
                self.icons = reply.icons.clone();
                self.rendered = None;
            }
            if !same_arc(Some(&self.signatures), Some(&reply.signatures)) {
                self.signatures = reply.signatures.clone();
                self.rendered = None;
            }
            if !same_arc(self.mechanisms.as_ref(), reply.mechanisms.as_ref()) {
                self.mechanisms = reply.mechanisms.clone();
                self.rendered = None;
            }
            if !same_arc(Some(&self.pool), Some(&reply.pool)) {
                self.pool = reply.pool.clone();
                self.rendered = None;
            }
            if !reply.enemy_index.is_empty()
                && !same_arc(Some(&self.enemy_index), Some(&reply.enemy_index))
            {
                self.enemy_index = reply.enemy_index.clone();
                self.rendered = None;
            }
            if let Some(s) = reply.snapshot.filter(|s| s.usable(context.champion, at)) {
                self.snapshot = Some(s);
            }
            self.retry = if context.prepare && reply.issue == Some("stage-busy") {
                reply.retry_after
            } else {
                None
            };
        }
        if self.requested && !self.retry.is_some_and(|t| at >= t) {
            return;
        }
        if context.prepare && self.since.elapsed() < Duration::from_millis(750) {
            return;
        }
        if self.service.is_none() {
            // Reuse the same local data roots as the hero details and recognition service.
            self.service =
                Service::with_store(self.roots.clone(), self.offline, self.store.clone()).ok();
        }
        self.requested = true;
        self.retry = None;
        if let Some(service) = &self.service {
            service.request(Some(Request {
                id: context.champion,
                locale: fuze_data::Locale::ZhCn,
                access: if context.prepare {
                    Access::Prepare
                } else {
                    Access::CacheOnly
                },
            }));
        }
    }
    pub fn diagnostics(&self) -> fuze_worker_host::augment_combos::Diagnostics {
        use fuze_worker_host::augment_combos::{DataState, Diagnostics};
        let champion = self.context.as_ref().map_or(0, |c| c.champion);
        let source = self
            .snapshot
            .as_ref()
            .filter(|s| s.usable(champion, stage_reference::now()));
        let data = match source {
            None => DataState::Unavailable,
            Some(s)
                if fuze_data::recognition::patch(&self.patch).is_none()
                    || fuze_data::recognition::patch(&self.patch)
                        != fuze_data::recognition::patch(&s.patch) =>
            {
                DataState::PatchMismatch
            }
            Some(_) => DataState::Ready,
        };
        Diagnostics {
            data,
            rows: source
                .and_then(|s| s.combinations.as_ref())
                .map_or(0, |r| r.len().min(u16::MAX as usize) as u16),
            matched: 0,
            delivered: false,
        }
    }
    pub fn cards(&mut self, frame: &Frame) -> Arc<Comparison> {
        self.cards_at(frame, stage_reference::now())
    }
    fn cards_at(&mut self, frame: &Frame, at: u64) -> Arc<Comparison> {
        let ids = frame.snapshot.slots.each_ref().map(|slot| match slot {
            fuze_contract::Slot::Known { id, .. } => Some(*id),
            _ => None,
        });
        let dataset = frame.snapshot.dataset_version.as_str();
        let champion = self.context.as_ref().map_or(0, |c| c.champion);
        let stale = self.snapshot.as_ref().is_some_and(|s| s.stale(at));
        let usable = self
            .snapshot
            .as_ref()
            .is_some_and(|s| s.usable(champion, at));
        let same = self.rendered.as_ref().is_some_and(|r| {
            r.champion == champion
                && stale == r.stale
                && usable == r.usable
                && r.dataset == dataset
                && r.ids == ids
                && r.scores == frame.scores
                && same_arc(r.history.as_ref(), frame.history.as_ref())
                && same_arc(r.routes.as_ref(), self.routes.as_ref())
                && same_arc(Some(&r.signatures), Some(&self.signatures))
                && same_arc(Some(&r.pool), Some(&self.pool))
                && same_arc(Some(&r.enemy_index), Some(&self.enemy_index))
                && same_arc(Some(&r.enemies), Some(&self.enemies))
                && r.cards
                    .iter()
                    .zip(&frame.cards)
                    .all(|(a, b)| same_arc(a.as_ref(), b.as_ref()))
                && match (&r.snapshot, &self.snapshot) {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                }
        });
        if same {
            return self.rendered.as_ref().unwrap().view.clone();
        }
        let mut view = compare(self.snapshot.as_deref(), champion, ids, dataset, at);
        let history = frame
            .history
            .as_deref()
            .filter(|h| h.champion == champion && h.dataset == dataset);
        let mut names = (*self.names).clone();
        let mut icons = (*self.icons).clone();
        icons.extend(
            frame
                .cards
                .iter()
                .flatten()
                .filter(|card| !card.icon.is_empty())
                .map(|card| (card.id, card.icon.clone())),
        );
        names.extend(self.owned.iter().cloned());
        for slot in &frame.snapshot.slots {
            if let fuze_contract::Slot::Known { id, name, .. } = slot {
                names.insert(*id, name.clone());
            }
        }
        let layout = ids.layout();
        let mut evidence = layout.empty_slots();
        let mut eligible = layout.empty_slots::<bool>();
        let candidates = CardSlots::from_fn(layout, |i| {
            let Some(id) = ids[i].filter(|id| fuze_contract::skill_choice::get(*id).is_none())
            else {
                return Candidate::default();
            };
            let row = history.and_then(|h| h.by_augment.get(&id));
            let overall = row.and_then(|r| r.rate).or_else(|| {
                let card = frame.cards[i].as_ref().filter(|a| a.id == id)?;
                Some(Rate {
                    value: card.win?,
                    games: card.evidence.games,
                    wins: card.evidence.wins,
                })
            });
            view.history[i] = historical(row, history.and_then(|h| h.baseline.as_ref()), overall);
            let source = self.snapshot.as_deref().filter(|s| s.usable(champion, at));
            eligible[i] = source.is_some_and(|s| {
                s.patch_matches(dataset)
                    && fuze_data::recognition::patch(&self.patch).is_some()
                    && fuze_data::recognition::patch(&self.patch)
                        == fuze_data::recognition::patch(&s.patch)
                    && row.is_some_and(|r| r.scope.matches_aramkit(&s.patch, &s.date))
            });
            let e = fuze_worker_host::augment_combos::evaluate(
                self.snapshot.as_deref(),
                champion,
                &self.patch,
                &self.owned,
                id,
                at,
            );
            let to_combo = |r: &fuze_worker_host::augment_combos::ComboEvidence| {
                contextual_advice::Combination {
                    required: r.required.clone(),
                    rate: Rate {
                        value: r.win,
                        games: Some(r.samples),
                        wins: None,
                    },
                }
            };
            let candidate = Candidate {
                id: Some(id),
                score: frame.scores[i],
                overall,
                stages: std::array::from_fn(|stage| {
                    let row = source.filter(|_| eligible[i])?.rows[stage + 1]
                        .iter()
                        .find(|r| r.id == id)?;
                    Some(Rate {
                        value: row.win,
                        games: Some(row.samples),
                        wins: None,
                    })
                }),
                current: if eligible[i] {
                    e.current.iter().map(to_combo).collect()
                } else {
                    Vec::new()
                },
                future: if eligible[i] {
                    e.future.iter().map(to_combo).collect()
                } else {
                    Vec::new()
                },
            };
            evidence[i] = Some(e);
            candidate
        });
        view.decisions = match &candidates {
            CardSlots::Three(cards) => contextual_advice::decide(cards).into(),
            CardSlots::Four(cards) => contextual_advice::decide(cards).into(),
        };
        view.tiers = match &candidates {
            CardSlots::Three(cards) => contextual_advice::evaluate_tiers(
                cards,
                std::array::from_fn(|i| view.history[i].delta_points),
            )
            .into(),
            CardSlots::Four(cards) => contextual_advice::evaluate_tiers(
                cards,
                std::array::from_fn(|i| view.history[i].delta_points),
            )
            .into(),
        };
        let hero_baseline = history
            .and_then(|h| h.baseline.as_ref())
            .map(|b| b.rate.value);
        // Only suggest reroll on a live (non-retained), fully-known, deduplicated offer where
        // every card has comparable same-batch history evidence with sufficient samples.
        let reroll_eligible = !frame.retained
            && ids.iter().all(|id| id.is_some())
            && {
                let mut seen = std::collections::HashSet::new();
                ids.iter().flatten().all(|id| seen.insert(*id))
            }
            && ids.iter().enumerate().all(|(i, id)| {
                let Some(id) = id else { return false };
                if fuze_contract::skill_choice::get(*id).is_some() {
                    return false;
                }
                let has_same_batch_rate = history
                    .and_then(|h| h.by_augment.get(id))
                    .and_then(|r| r.rate)
                    .is_some_and(|rate| rate.games.is_some_and(|g| g >= 200));
                has_same_batch_rate && view.history[i].delta_points.is_some()
            });
        view.suggest_reroll = if reroll_eligible {
            let offered: Vec<u32> = ids.iter().copied().flatten().collect();
            let owned_ids: Vec<u32> = self.owned.iter().map(|(id, _)| *id).collect();
            let has_strong_combo = candidates.iter().any(|c| {
                c.current.iter().any(|row| {
                    row.rate
                        .games
                        .is_some_and(|n| n >= contextual_advice::MIN_STATISTICAL_SAMPLES)
                        && hero_baseline.is_some_and(|b| {
                            contextual_advice::shrunk_rate(row.rate, b)
                                .is_some_and(|s| s >= b + 0.01)
                        })
                })
            });
            view.reroll_advice = fuze_data::reroll_ev::evaluate(
                &self.pool,
                &offered,
                &owned_ids,
                &self.signatures,
                has_strong_combo,
            );
            match &view.reroll_advice {
                Some(advice) => advice.should_reroll,
                None => match &candidates {
                    CardSlots::Three(cards) => {
                        contextual_advice::suggest_reroll(cards, hero_baseline)
                    }
                    CardSlots::Four(cards) => {
                        contextual_advice::suggest_reroll(cards, hero_baseline)
                    }
                },
            }
        } else {
            false
        };
        view.stage_rates = candidates
            .each_ref()
            .map(|candidate| candidate.stages.map(display_rate));
        let dataset_patch =
            |value: &str| fuze_data::recognition::patch(value.rsplit('@').next().unwrap_or(value));
        // Apply version-independent catalog-gated mechanism & quest rules whenever client,
        // dataset, and hero context patches agree.
        let patches_consistent = fuze_data::recognition::patch(&self.patch).is_some_and(|patch| {
            Some(patch) == dataset_patch(dataset)
                && self
                    .context
                    .as_ref()
                    .is_some_and(|c| Some(patch) == dataset_patch(&c.dataset))
        });
        let catalog_ids = (!self.names.is_empty()).then(|| {
            self.names
                .keys()
                .copied()
                .collect::<std::collections::HashSet<u32>>()
        });
        let enemy_profile = fuze_data::enemy_comp::analyze(&self.enemies, &self.enemy_index);
        if let Some(profile) = &enemy_profile {
            view.enemy_summary = profile.summary.clone();
        }
        let mut withheld = false;
        for i in 0..ids.len() {
            let Some(e) = evidence[i].as_ref() else {
                continue;
            };
            let decision = &view.decisions[i];
            view.reasons[i] = reason_text(decision, &names);
            view.mechanisms[i] = ids[i].and_then(|id| {
                if !patches_consistent {
                    return None;
                }
                match &self.mechanisms {
                    Some(rules) => rules.active_notice(id, &self.owned, catalog_ids.as_ref()),
                    None => fuze_data::mechanism_reference::active_notice(
                        id,
                        &self.owned,
                        catalog_ids.as_ref(),
                    ),
                }
            });
            view.signatures[i] = ids[i]
                .filter(|id| fuze_contract::skill_choice::get(*id).is_none())
                .and_then(|id| self.signatures.get(&id).cloned());
            if let (Some(profile), Some(card)) = (&enemy_profile, frame.cards[i].as_ref()) {
                view.matchup_cues[i] =
                    fuze_data::enemy_comp::card_matchup_cue(&card.name, &card.description, profile);
            }
            view.build_pivots[i] = frame.cards[i].as_ref().and_then(|card| {
                fuze_data::build_synergy::card_direction(&card.name, &card.description)
                    .map(|dir| format!("出装方向 · {dir}"))
            });
            view.stage_summary[i] = if usable && !eligible[i] {
                withheld = true;
                view.details[i].push_str(
                    if history
                        .and_then(|h| ids[i].and_then(|id| h.by_augment.get(&id)))
                        .is_none()
                    {
                        "\n历史口径未确认，阶段参考不参与当前比较。"
                    } else {
                        "\n异批次/版本，阶段参考不参与当前比较。"
                    },
                );
                String::new()
            } else {
                stage_comparison(&candidates, i, decision, &names).map_or_else(
                    || stage_text(decision),
                    |(summary, detail, contrast)| {
                        view.details[i].push_str(&detail);
                        view.stage_contrast[i] = Some(contrast);
                        summary
                    },
                )
            };
            view.current_combos[i] = !e.current.is_empty();
            view.combo_alternatives[i] = (e.current.len() + e.future.len()).saturating_sub(1);
            view.combos[i] =
                fuze_worker_host::augment_combos::present(e, &names, decision.reason.required());
            view.combo_secondary[i] = secondary_route(e, decision.reason.required(), &names);
            view.routes[i] = display_routes(e, decision.reason.required(), &names);
            view.future_targets[i] = display_future_targets(e, &names, &icons);
            // This reference cannot enter Candidate, HistoryContext, or Decision. Keep
            // the hero record/state intact, including the absence of usable statistics.
            if e.current.is_empty()
                && e.future.is_empty()
                && !matches!(
                    e.source,
                    fuze_worker_host::augment_combos::SourceState::Expired
                        | fuze_worker_host::augment_combos::SourceState::PatchMismatch
                )
                && self.context.as_ref().is_some_and(|c| c.dataset == dataset)
            {
                view.cross_hero[i] = fuze_worker_host::cross_hero_routes::evaluate(
                    self.routes.as_deref(),
                    champion,
                    dataset,
                    &self.patch,
                    &self.owned,
                    e.candidate,
                )
                .map(|reference| {
                    view.routes[i] = reference
                        .routes
                        .iter()
                        .take(2)
                        .map(|row| {
                            let ids = if row.missing.is_empty() {
                                &row.required
                            } else {
                                &row.missing
                            };
                            RouteDisplay {
                                kind: RouteKind::CrossHero,
                                ids: ids.clone(),
                                partners: compact_partners(ids, &names),
                                rate: None,
                            }
                        })
                        .collect();
                    fuze_worker_host::cross_hero_routes::present(&reference, &names)
                });
                if let Some(reference) = &view.cross_hero[i] {
                    view.details[i].push_str(&format!("\n\n{}", reference.detail));
                }
            }
            let other = match decision.reason {
                Reason::StageAdvantage { other }
                | Reason::StageAlternative { other }
                | Reason::ComboAdvantage { other, .. }
                | Reason::ComboAlternative { other, .. } => format!(
                    "\n比较对象：{}",
                    names
                        .get(&other)
                        .cloned()
                        .unwrap_or_else(|| format!("强化 #{other}"))
                ),
                _ => String::new(),
            };
            view.details[i].push_str(&format!("\n\n{}\n{}{}\n英雄均值差只描述历史，不是选择该符文的因果收益。约95%区间为该符文单项胜率的近似抽样区间。",
                decision.choice.label(), view.reasons[i], other));
            let h = &view.history[i];
            for line in [&h.relation, &h.delta, &h.samples, &h.interval] {
                if !line.is_empty() {
                    view.details[i].push_str(&format!("\n{line}"));
                }
            }
            if let Some(hero) = h.hero_rate {
                view.details[i].push_str(&format!("\n英雄整体胜率 {:.1}%", hero * 100.));
            }
            if let Some(sig) = &view.signatures[i] {
                view.details[i].push_str(&format!("\n\n✦ {}\n{}", sig.badge, sig.callout));
            }
            if let Some(cue) = &view.matchup_cues[i] {
                view.details[i].push_str(&format!("\n\n对局克制\n{cue}"));
            }
            if let Some(notice) = &view.mechanisms[i] {
                view.details[i].push_str(&format!("\n\n{}\n{}", notice.heading, notice.detail));
            }
        }
        if withheld {
            view.source
                .push_str(" · 未匹配统计口径的阶段与搭配不参与本组判断");
        }
        if view.cross_hero.iter().any(Option::is_some) {
            if let Some(routes) = &self.routes {
                // The hero reference remains a separate population. Name both batches
                // if a local-only route is available before the hero reference is ready.
                let hero_source = self
                    .snapshot
                    .as_ref()
                    .filter(|s| s.usable(champion, at))
                    .map_or_else(
                        || "本英雄阶段/组合资料未就绪".into(),
                        |s| {
                            format!(
                                "本英雄参考 · ARAMKit {} · {}{}",
                                s.patch,
                                s.date,
                                if withheld {
                                    " · 统计口径未匹配"
                                } else {
                                    " · 当前轮次未确认"
                                }
                            )
                        },
                    );
                view.source = format!(
                    "{hero_source}\n跨英雄路线 · ARAMKit {} · {} · 有限榜单记录，不参与本组排序",
                    routes.patch, routes.date,
                );
            }
        }
        view.footer = shared_footer(
            &view,
            ids,
            history,
            self.snapshot.as_deref(),
            self.routes.as_deref(),
        );
        let view = Arc::new(view);
        self.rendered = Some(Rendered {
            champion,
            dataset: dataset.into(),
            ids,
            cards: frame.cards.clone(),
            scores: frame.scores,
            history: frame.history.clone(),
            snapshot: self.snapshot.clone(),
            routes: self.routes.clone(),
            signatures: self.signatures.clone(),
            pool: self.pool.clone(),
            enemy_index: self.enemy_index.clone(),
            enemies: self.enemies.clone(),
            stale,
            usable,
            view: view.clone(),
        });
        view
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stage_reference::Row;
    fn frame(ids: [Option<u32>; 3], dataset: &str) -> Frame {
        Frame {
            context: 1,
            selection_cycle: 1,
            snapshot: fuze_contract::Snapshot {
                schema_version: 1,
                generation: 1,
                sequence: 1,
                dataset_version: dataset.into(),
                selection_confirmed: false,
                actual_stage: fuze_contract::ActualStage::Unknown,
                slots: CardSlots::Three(ids).map(|id| {
                    id.map_or(fuze_contract::Slot::Unreadable, |id| {
                        fuze_contract::Slot::Known {
                            id,
                            name: format!("符文{id}"),
                            confidence: 1.,
                        }
                    })
                }),
            },
            retained: false,
            deadline: None,
            cards: Default::default(),
            scores: Default::default(),
            history: None,
        }
    }
    #[test]
    fn absent_evidence_produces_no_visible_history_stage_or_route_modules() {
        let mut reference = Reference::new(true);
        let frame = frame([Some(1), Some(2), Some(3)], "16.22");
        let view = reference.cards(&frame);
        assert!(view.history.iter().all(|history| {
            history.rate.is_none()
                && history.hero_rate.is_none()
                && history.delta_points.is_none()
                && history.relation.is_empty()
                && history.delta.is_empty()
                && history.samples.is_empty()
                && history.interval.is_empty()
        }));
        assert!(view.reasons.iter().all(String::is_empty));
        assert!(view.stage_summary.iter().all(String::is_empty));
        assert!(view.stage_rates.iter().flatten().all(Option::is_none));
        assert!(view.stage_contrast.iter().all(Option::is_none));
        assert!(view.routes.iter().all(Vec::is_empty));
        assert!(view.footer.is_empty());
        // Original diagnostic state is retained, but it is not a visible route.
        assert!(view.combos[0].summary.contains("尚未就绪"));
    }

    #[test]
    fn one_reported_rate_does_not_invent_baseline_samples_or_intervals() {
        let shown = historical(
            None,
            None,
            Some(Rate {
                value: 0.55,
                games: None,
                wins: None,
            }),
        );
        assert_eq!(shown.rate.unwrap().value, 0.55);
        assert!(shown.hero_rate.is_none() && shown.delta_points.is_none());
        assert!(shown.delta.is_empty() && shown.relation.is_empty());
        assert!(shown.samples.is_empty() && shown.interval.is_empty());
        assert_eq!(
            historical(
                None,
                None,
                Some(Rate {
                    value: f64::NAN,
                    games: Some(500),
                    wins: None
                })
            ),
            HistoryDisplay::default()
        );
    }

    #[test]
    fn automatic_status_updates_combo_cards_without_actions_or_changing_single_rates() {
        use fuze_worker_host::{
            champ_select::{Hero, View},
            stage_reference::Combination,
        };
        let mut state = Status::default();
        state.mode = 1;
        state.preferences.augment_overlay = true;
        state.connection = Some(State::Connected(Phase::InProgress));
        state.recognition.reference = "16.22.1".into();
        state.playing = Some(View {
            team: vec![Hero {
                id: 145,
                name: "合成英雄".into(),
                title: String::new(),
                icon: String::new(),
                win: None,
                pick: None,
                games: None,
                tier: None,
            }],
            local_slot: Some(0),
            bench: vec![],
            bench_slots: vec![],
            choices: None,
            version: "16.22".into(),
        });
        let mut r = Reference::new(true);
        r.update(&state);
        r.snapshot = Some(Arc::new(Snapshot {
            schema: 1,
            champion: 145,
            patch: "16.22".into(),
            date: "2026-11-06".into(),
            data_path: String::new(),
            fetched: stage_reference::now(),
            rows: Default::default(),
            combinations: Some(vec![Combination {
                ids: vec![1004, 3086],
                win: 0.6495,
                samples: 6819,
            }]),
        }));
        let ids = [Some(3086), Some(9999), None];
        let frame = frame(ids, "16.22");
        assert_eq!(
            r.diagnostics().data,
            fuze_worker_host::augment_combos::DataState::Ready
        );
        assert_eq!(r.diagnostics().rows, 1);
        let single = r.cards(&frame);
        assert!(single.combos[0].heading.starts_with("后续留意"));
        assert!(!single.current_combos[0]);
        assert!(single.combos[1].heading.contains("组合前置"));
        state.pipeline.picked = Arc::new(vec![(1004, "秘术冲拳".into())]);
        r.update(&state);
        let combo = r.cards(&frame);
        assert_eq!(combo.combos[0].partners, "秘术冲拳");
        assert_eq!(combo.combos[0].statistic, "两符文搭配胜率\n65.0% · 6819 场");
        assert!(combo.current_combos[0]);
        assert!(
            combo.combos[1].heading.contains("暂无对应组合记录")
                && combo.combos[2].detail.is_empty()
        );
        assert_eq!(combo.values, single.values);
        assert!(Arc::ptr_eq(&combo, &r.cards(&frame)));
        state.pipeline.picked = Arc::new(Vec::new());
        r.update(&state);
        let cleared = r.cards(&frame);
        assert!(cleared.current_combos.iter().all(|current| !current));
        assert!(cleared.combos[0].heading.starts_with("后续留意"));
        assert!(!Arc::ptr_eq(&combo, &cleared));
        assert_eq!(cleared.values, single.values);
        assert!(Arc::ptr_eq(&cleared, &r.cards(&frame)));
        state.pipeline.picked = Arc::new(vec![(1004, "秘术冲拳".into())]);
        r.update(&state);
        assert!(r.cards(&frame).current_combos[0]);
        state.recognition.reference = "16.23".into();
        r.update(&state);
        assert!(r.cards(&frame).combos[0].summary.contains("补丁不一致"));
        assert_eq!(
            r.diagnostics().data,
            fuze_worker_host::augment_combos::DataState::PatchMismatch
        );
        state.mode = 2;
        r.update(&state);
        assert_eq!(
            r.diagnostics().data,
            fuze_worker_host::augment_combos::DataState::Unavailable
        );
        assert!(r.cards(&frame).combos[0].summary.contains("尚未就绪"));
    }
    #[test]
    fn loading_carries_verified_champion_but_gameplay_rechecks_and_pause_clears_it() {
        use fuze_worker_host::champ_select::{Hero, View};
        let hero = |id| View {
            team: vec![Hero {
                id,
                name: "合成英雄".into(),
                title: String::new(),
                icon: String::new(),
                win: None,
                pick: None,
                games: None,
                tier: None,
            }],
            local_slot: Some(0),
            bench: Vec::new(),
            bench_slots: Vec::new(),
            choices: None,
            version: "zh-CN@16.20.1".into(),
        };
        let mut state = Status::default();
        state.mode = 1;
        state.preferences.augment_overlay = true;
        state.connection = Some(State::Connected(Phase::ChampSelect));
        state.selection = Some(hero(21));
        let mut r = Reference::new(true);
        r.update(&state);
        assert_eq!(r.context.as_ref().unwrap().champion, 21);
        assert!(!r.requested); // short selection debounce, no worker/network
        state.selection = None;
        state.connection = Some(State::Connected(Phase::Loading));
        r.update(&state);
        assert_eq!(r.context.as_ref().unwrap().champion, 21);
        state.connection = Some(State::Connected(Phase::InProgress));
        state.playing = Some(hero(22));
        r.update(&state);
        assert_eq!(r.context.as_ref().unwrap().champion, 22);
        assert!(!r.context.as_ref().unwrap().prepare);
        let frame = frame([Some(1), None, Some(3)], "16.20");
        let a = r.cards(&frame);
        let b = r.cards(&frame);
        assert!(Arc::ptr_eq(&a, &b));
        state.mode = 2;
        r.update(&state);
        assert!(r.context.is_none() && r.snapshot.is_none());
    }
    #[test]
    fn fixed_slots_missing_samples_expiry_and_context_never_borrow_overall_rates() {
        let mut s = Snapshot {
            combinations: Some(Vec::new()),
            schema: 1,
            champion: 21,
            patch: "16.20".into(),
            date: "2026-10-16".into(),
            data_path: String::new(),
            fetched: 100,
            rows: Default::default(),
        };
        s.rows[0] = vec![Row {
            id: 1,
            win: 0.99,
            pick: 0.2,
            samples: 1000,
        }];
        s.rows[1] = vec![Row {
            id: 1,
            win: 0.55,
            pick: 0.2,
            samples: 200,
        }];
        s.rows[2] = vec![Row {
            id: 1,
            win: 0.98,
            pick: 0.2,
            samples: 199,
        }];
        let ids = [Some(1), None, Some(9)];
        let v = compare(Some(&s), 21, ids, "zh-CN@16.19.3", 101);
        assert_eq!(v.values[0], ["55.0%", "98.0%", "—", "—"]);
        assert_eq!(v.samples[0], ["200", "199*", "—", "—"]);
        assert_eq!(v.values[1], ["—"; 4]);
        assert_eq!(v.samples[1], ["—"; 4]);
        assert_eq!(v.values[2], ["—"; 4]);
        assert_eq!(v.samples[2], ["—"; 4]);
        assert!(v.source.contains("地区未确认") && v.source.contains("与本地补丁不同"));
        assert!(v.details[0].contains("200 场") && !v.details[0].contains("99.0%"));
        assert_eq!(
            compare(Some(&s), 22, ids, "16.20", 101),
            Comparison::default()
        );
        let expired = compare(Some(&s), 21, ids, "16.20", 100 + 7 * 86400 + 1);
        assert!(expired.source.contains("已过期"));
        assert_eq!(expired.values, Comparison::default().values);
    }

    fn contextual_fixture() -> (Reference, Frame, u64) {
        use decision_evidence::{History, Relation, Scope};
        let at = 1_000_000;
        let mut reference = Reference::new(true);
        reference.context = Some(Context {
            champion: 145,
            dataset: "16.22".into(),
            prepare: false,
        });
        reference.patch = "16.22.1".into();
        let scope = Scope {
            source: fuze_data::aramkit::SOURCE.into(),
            patch: "16.22".into(),
            date: "2026-11-06".into(),
            region: "地区未标明".into(),
        };
        let rate = |value| Rate {
            value,
            games: Some(10_000),
            wins: None,
        };
        let mut frame = frame([Some(1), Some(2), Some(3)], "16.22");
        frame.scores = [Some(0.9), Some(0.8), Some(0.7)].into();
        frame.history = Some(Arc::new(HistoryContext {
            dataset: "16.22".into(),
            champion: 145,
            baseline: Some(HeroReference {
                champion: 145,
                rate: rate(0.7),
                scope: scope.clone(),
            }),
            by_augment: [1, 2, 3]
                .into_iter()
                .map(|id| {
                    (
                        id,
                        AugmentHistory {
                            rate: Some(rate(0.55)),
                            scope: scope.clone(),
                            comparison: Some(History {
                                delta: -0.15,
                                interval: decision_evidence::interval95(0.55, 10_000),
                                relation: Relation::Lower,
                                low_sample: false,
                            }),
                        },
                    )
                })
                .collect(),
        }));
        reference.snapshot = Some(Arc::new(Snapshot {
            schema: 1,
            champion: 145,
            patch: "16.22".into(),
            date: "2026-11-06".into(),
            data_path: String::new(),
            fetched: at,
            rows: std::array::from_fn(|_| {
                [0.6, 0.8, 0.4]
                    .into_iter()
                    .enumerate()
                    .map(|(i, win)| Row {
                        id: i as u32 + 1,
                        win,
                        pick: 0.1,
                        samples: 10_000,
                    })
                    .collect()
            }),
            combinations: Some(Vec::new()),
        }));
        (reference, frame, at)
    }

    #[test]
    fn comparable_stages_drive_one_decision_while_negative_baselines_remain_descriptive() {
        let (mut reference, frame, at) = contextual_fixture();
        let view = reference.cards_at(&frame, at);
        assert!(view.preferred(1, Some(2)));
        assert!(!view.preferred(0, Some(1)) && !view.preferred(1, Some(1)));
        assert_eq!(view.decisions[0].choice, Choice::NotAdvised);
        assert!(matches!(
            view.decisions[1].reason,
            Reason::StageAdvantage { .. }
        ));
        assert!(view.history.iter().all(|h| h.delta == "-15.0 个百分点"));
        assert!(view.history.iter().all(|h| h.relation == "低于英雄均值"));
        assert!(
            view.history[1].samples == "10000 场"
                && view.history[1].hero_rate == Some(0.7)
                && view.details[1].contains("英雄整体胜率 70.0%")
        );
        assert!(view.history[1].interval.contains("约95%"));
        assert!(view.reasons[1].contains("符文"));
        assert_eq!(view.stage_summary[1], "对左卡：四次均优");
        assert_eq!(view.stage_rates[1][0].unwrap().value, 0.8);
        assert_eq!(view.history[1].rate.unwrap().value, 0.55);
        assert_eq!(view.history[1].delta_points, Some(-15.));
        assert_eq!(view.stage_contrast[1].as_ref().unwrap().other_slot, 0);
        assert_eq!(
            view.stage_contrast[1].as_ref().unwrap().orders,
            [Some(std::cmp::Ordering::Greater); 4]
        );
        assert_eq!(view.footer, "ARAMKit · 16.22 · 2026-11-06");
        assert_eq!(
            frame.snapshot.actual_stage,
            fuze_contract::ActualStage::Unknown
        );
        assert_eq!(frame.scores, [Some(0.9), Some(0.8), Some(0.7)].into());

        // Without contextual rows the original relative ordering remains available,
        // even though all three augment cohorts are below the hero's broad mean.
        reference.snapshot = None;
        let overall = reference.cards_at(&frame, at);
        assert!(overall.preferred(0, Some(1)));
        assert_eq!(overall.decisions[0].reason, Reason::OverallRank);
        assert_eq!(overall.history[0].delta, "-15.0 个百分点");
        let preview = Reference::preview(&frame, 145);
        assert!(preview.preferred(0, Some(1)) && preview.current_combos == [false; 3].into());
        assert_eq!(preview.history[0].relation, "低于英雄均值");

        let mut near = frame.clone();
        let row = Arc::make_mut(near.history.as_mut().unwrap())
            .by_augment
            .get_mut(&1)
            .unwrap();
        row.rate.as_mut().unwrap().value = 0.695;
        let comparison = row.comparison.as_mut().unwrap();
        comparison.delta = -0.005;
        comparison.relation = decision_evidence::Relation::Near;
        comparison.interval = decision_evidence::interval95(0.695, 10_000);
        let near = reference.cards_at(&near, at);
        assert_eq!(near.history[0].relation, "接近英雄均值");
        assert_eq!(near.history[0].delta, "-0.5 个百分点");
        assert!(near.preferred(0, Some(1)));
    }

    #[test]
    fn footer_only_names_metadata_shared_by_all_visible_modules() {
        let (mut reference, mut frame, at) = contextual_fixture();
        assert!(!reference.cards_at(&frame, at).footer.is_empty());
        Arc::make_mut(frame.history.as_mut().unwrap())
            .by_augment
            .get_mut(&1)
            .unwrap()
            .scope
            .date = "2026-11-05".into();
        let mixed = reference.cards_at(&frame, at);
        assert!(mixed.footer.is_empty());
        assert!(mixed.stage_rates[0].iter().all(Option::is_none));
        assert!(mixed.stage_contrast[0].is_none());
        assert!(mixed.stage_rates[1].iter().any(Option::is_some));
        assert!(display_scope("ARAMKit", "16.22", "日期未知").is_none());
        assert!(display_scope("", "16.22", "2026-11-06").is_none());
        assert!(display_scope(" unknown ", "16.22", "2026-11-06").is_none());
        assert!(display_scope("UNKNOWN", "16.22", "2026-11-06").is_none());
    }

    #[test]
    fn cache_tracks_evidence_but_not_ocr_sequence_and_withholds_mixed_batches() {
        let (mut reference, mut frame, at) = contextual_fixture();
        let first = reference.cards_at(&frame, at);
        frame.snapshot.sequence += 1;
        assert!(Arc::ptr_eq(&first, &reference.cards_at(&frame, at)));
        frame.history = frame.history.as_ref().map(|h| Arc::new((**h).clone()));
        assert!(Arc::ptr_eq(&first, &reference.cards_at(&frame, at)));
        let history = Arc::make_mut(frame.history.as_mut().unwrap());
        for row in history.by_augment.values_mut() {
            row.scope.date = "2026-11-05".into();
            row.comparison = None;
        }
        let mixed = reference.cards_at(&frame, at);
        assert!(!Arc::ptr_eq(&first, &mixed));
        assert!(mixed.preferred(0, Some(1)) && !mixed.preferred(1, Some(2)));
        assert_eq!(mixed.values, first.values); // Original reference remains inspectable.
        assert!(mixed.history[0].delta.is_empty());
        assert!(mixed.history[0].delta_points.is_none());
        assert!(mixed.stage_rates.iter().flatten().all(Option::is_none));
        assert!(mixed.stage_contrast.iter().all(Option::is_none));
        assert!(mixed.source.contains("不参与本组判断"));
        assert!(mixed.stage_summary[0].is_empty());
        assert!(mixed.details[0].contains("异批次/版本"));
        assert!(Arc::ptr_eq(&mixed, &reference.cards_at(&frame, at)));
        frame.scores[2] = Some(1.);
        let reordered = reference.cards_at(&frame, at);
        assert!(!Arc::ptr_eq(&mixed, &reordered) && reordered.preferred(2, Some(3)));

        let expired = reference.cards_at(&frame, at + 7 * 86400 + 1);
        assert!(!Arc::ptr_eq(&reordered, &expired));
        assert!(expired.source.contains("已过期"));
        assert!(expired.combos[0].summary.contains("已过期"));
        assert_eq!(expired.values, Comparison::default().values);
        assert!(expired.stage_rates.iter().flatten().all(Option::is_none));
        assert!(expired.stage_contrast.iter().all(Option::is_none));
        assert!(expired.routes.iter().all(Vec::is_empty));
    }

    #[test]
    fn partial_evidence_and_future_routes_do_not_create_contextual_priority() {
        let (mut reference, mut frame, at) = contextual_fixture();
        frame.scores = Default::default();
        let source = Arc::make_mut(reference.snapshot.as_mut().unwrap());
        source.rows[4].clear();
        source.combinations = Some(vec![stage_reference::Combination {
            ids: vec![1, 1004],
            win: 0.99,
            samples: 100_000,
        }]);
        reference.names = Arc::new(HashMap::from([(1004, "秘术冲拳".into())]));
        let view = reference.cards_at(&frame, at);
        assert!(view.decisions.iter().all(|d| d.choice != Choice::Preferred));
        assert_eq!(view.stage_summary[0], "对中卡：1/2/3弱");
        assert!(!view.stage_summary[0].contains("四次均"));
        assert_eq!(view.values[0][3], "—");
        assert_eq!(view.combos[0].heading, "后续留意 · 秘术冲拳");
        assert!(view.combos[0].summary.contains("99.0%") && !view.current_combos[0]);
        assert!(view.combos[1].summary.contains("暂无此符文"));
        frame.snapshot.slots[2] = fuze_contract::Slot::Unreadable;
        frame.scores = [Some(0.9), Some(0.8), None].into();
        let partial = reference.cards_at(&frame, at);
        assert!(partial
            .decisions
            .iter()
            .all(|d| d.choice != Choice::Preferred));
        assert_eq!(partial.decisions[0].reason, Reason::PartialOffer);
    }

    #[test]
    fn mechanism_notices_require_matching_reviewed_patch_without_changing_choices() {
        let (mut reference, _, at) = contextual_fixture();
        let mut frame = frame([Some(1011), Some(12317), Some(3)], "zh-CN@16.22.1");
        frame.scores = [Some(0.9), Some(0.8), Some(0.7)].into();
        reference.owned = Arc::new(vec![(1004, "回归基本功".into())]);
        reference.patch = "16.22.1".into();
        let shown = reference.cards_at(&frame, at);
        assert_eq!(shown.mechanisms[0].as_ref().unwrap().related, [1004]);
        assert!(shown.mechanisms[0]
            .as_ref()
            .unwrap()
            .summary
            .contains("冲突"));
        assert!(shown.mechanisms[1]
            .as_ref()
            .unwrap()
            .summary
            .contains("随机"));
        assert!(shown.preferred(0, Some(1011))); // A notice never creates a statistical penalty.
        reference.patch = "26.22.1".into();
        reference.rendered = None;
        assert!(reference.cards_at(&frame, at).mechanisms[0].is_some());
        reference.patch = "16.23.1".into();
        reference.rendered = None;
        let disabled = reference.cards_at(&frame, at);
        assert!(disabled.mechanisms.iter().all(Option::is_none));
        assert_eq!(shown.decisions, disabled.decisions);
        reference.patch = "16.22.1".into();
        reference.context.as_mut().unwrap().dataset = "zh-CN@16.23.1".into();
        reference.rendered = None;
        assert!(reference
            .cards_at(&frame, at)
            .mechanisms
            .iter()
            .all(Option::is_none));
    }

    #[test]
    fn v08_mechanisms_and_signatures_work_on_patch_16_23() {
        let (mut reference, _, at) = contextual_fixture();
        reference.context.as_mut().unwrap().dataset = "zh-CN@16.23.1".into();
        reference.patch = "16.23.1".into();
        reference.owned = Arc::new(vec![(1004, "回归基本功".into())]);
        reference.signatures = Arc::new(HashMap::from([(
            1152,
            fuze_data::signature_augments::SignatureTag {
                augment_id: 1152,
                rarity: 1,
                hidden_gem: true,
                score: 21.5,
                delta_points: 7.4,
                specificity_points: 5.2,
                pick_affinity: 12.0,
                combo_peak: Some(0.684),
                combo_count: 2,
                badge: "隐藏神卡".into(),
                callout: "本英雄专属强卡 · 搭组合68.4%".into(),
            },
        )]));
        let frame = frame([Some(1349), Some(1152), Some(3)], "zh-CN@16.23.1");
        let view = reference.cards_at(&frame, at);
        assert_eq!(view.mechanisms[0].as_ref().unwrap().related, [1004]);
        assert!(view.mechanisms[1]
            .as_ref()
            .unwrap()
            .summary
            .contains("心之钢"));
        assert_eq!(view.signatures[1].as_ref().unwrap().badge, "隐藏神卡");
        assert!(view.signatures[0].is_none());
    }

    #[test]
    fn v09_reroll_ev_and_enemy_matchup_cues_flow_to_comparison() {
        let (mut reference, _, at) = contextual_fixture();
        reference.context.as_mut().unwrap().dataset = "zh-CN@16.23.1".into();
        reference.patch = "16.23.1".into();
        let make_card = |id: u32, wr: f64| fuze_data::reroll_ev::PoolCard {
            id,
            rarity: 2,
            rate: Rate {
                value: wr,
                games: Some(1500),
                wins: None,
            },
        };
        let mut pool_cards = vec![
            make_card(101, 0.44),
            make_card(102, 0.45),
            make_card(103, 0.46),
        ];
        for id in 200..215 {
            pool_cards.push(make_card(id, 0.56));
        }
        reference.pool = Arc::new(fuze_data::reroll_ev::ChampionPool {
            baseline: 0.52,
            cards: pool_cards,
        });
        reference.enemy_index = Arc::new(fuze_data::enemy_comp::ChampionIndex::from_entries([
            fuze_data::enemy_comp::ChampionMeta {
                id: 14,
                alias: "Sion".into(),
                name: "赛恩".into(),
                roles: vec!["Tank".into(), "Fighter".into()],
            },
            fuze_data::enemy_comp::ChampionMeta {
                id: 36,
                alias: "DrMundo".into(),
                name: "蒙多医生".into(),
                roles: vec!["Fighter".into(), "Tank".into()],
            },
            fuze_data::enemy_comp::ChampionMeta {
                id: 16,
                alias: "Soraka".into(),
                name: "索拉卡".into(),
                roles: vec!["Support".into(), "Mage".into()],
            },
        ]));
        reference.enemies = Arc::new(vec!["Sion".into(), "DrMundo".into(), "Soraka".into()]);
        let mut frame = frame([Some(101), Some(102), Some(103)], "zh-CN@16.23.1");
        frame.history = Some(Arc::new(HistoryContext {
            champion: 145,
            dataset: "zh-CN@16.23.1".into(),
            baseline: Some(HeroReference {
                champion: 145,
                rate: Rate {
                    value: 0.52,
                    games: Some(10000),
                    wins: None,
                },
                scope: Default::default(),
            }),
            by_augment: [101, 102, 103]
                .into_iter()
                .enumerate()
                .map(|(i, id)| {
                    (
                        id,
                        AugmentHistory {
                            rate: Some(Rate {
                                value: 0.44 + i as f64 * 0.01,
                                games: Some(1500),
                                wins: None,
                            }),
                            comparison: Some(decision_evidence::History {
                                delta: -0.08 + i as f64 * 0.01,
                                relation: decision_evidence::Relation::Lower,
                                interval: None,
                                low_sample: false,
                            }),
                            scope: Default::default(),
                        },
                    )
                })
                .collect(),
        }));
        frame.cards[0] = Some(Arc::new(fuze_data::champion_detail::Augment {
            id: 101,
            name: "巨人杀手".into(),
            description: "对高生命值目标造成额外伤害".into(),
            icon: String::new(),
            rarity: Some(2),
            win: Some(0.44),
            pick: Some(0.05),
            tier: Some(3),
            provenance: String::new(),
            evidence: Default::default(),
        }));
        let view = reference.cards_at(&frame, at);
        assert!(view.suggest_reroll);
        let advice = view.reroll_advice.as_ref().expect("exact reroll EV");
        assert!(advice.ev_gain_points > 5.0);
        assert!(advice.label.contains("可考虑重随"));
        assert!(view.enemy_summary.contains("对面多坦"));
        assert!(view.matchup_cues[0]
            .as_deref()
            .is_some_and(|c| c.contains("针对多坦")));
    }

    #[test]
    fn stage_reversal_names_the_opponent_and_follows_its_current_slot() {
        let (mut reference, mut frame, at) = contextual_fixture();
        let source = Arc::make_mut(reference.snapshot.as_mut().unwrap());
        for stage in 1..=4 {
            for row in &mut source.rows[stage] {
                row.win = match row.id {
                    1 if stage <= 2 => 0.8,
                    1 => 0.4,
                    _ => 0.6,
                };
            }
        }
        let view = reference.cards_at(&frame, at);
        assert_eq!(view.stage_summary[0], "对中卡：1/2优 · 3/4弱");
        assert!(view.details[0].contains("阶段对照对象：符文2（中卡）"));
        assert_eq!(view.stage_contrast[0].as_ref().unwrap().other_slot, 1);
        assert_eq!(
            view.stage_contrast[0].as_ref().unwrap().orders,
            [
                Some(std::cmp::Ordering::Greater),
                Some(std::cmp::Ordering::Greater),
                Some(std::cmp::Ordering::Less),
                Some(std::cmp::Ordering::Less)
            ]
        );
        assert_eq!(view.decisions[0].reason, Reason::OverallRank);
        assert_eq!(
            frame.snapshot.actual_stage,
            fuze_contract::ActualStage::Unknown
        );
        frame.snapshot.slots.swap(1, 2);
        frame.scores.swap(1, 2);
        let moved = reference.cards_at(&frame, at);
        assert_eq!(moved.stage_summary[0], "对右卡：1/2优 · 3/4弱");
        assert!(moved.details[0].contains("阶段对照对象：符文2（右卡）"));
        assert_eq!(moved.stage_contrast[0].as_ref().unwrap().other_slot, 2);
        // A missing batch identity must not turn the same visible rates into a comparison.
        frame.history = None;
        let unknown = reference.cards_at(&frame, at);
        assert!(unknown.stage_summary[0].is_empty());
        assert!(unknown.details[0].contains("口径未确认"));
        assert!(!unknown.details[0].contains("异批次"));
        assert!(unknown.stage_rates.iter().flatten().all(Option::is_none));
        assert!(!unknown.details[0].contains("阶段对照对象"));
    }

    #[test]
    fn secondary_route_is_named_and_keeps_the_primary_comparison_group() {
        use fuze_worker_host::augment_combos::{self, ComboEvidence};
        let mut evidence = augment_combos::CandidateEvidence {
            candidate: 1,
            source: augment_combos::SourceState::Ready { stale: false },
            match_state: augment_combos::MatchState::CurrentMatch,
            current: vec![
                ComboEvidence {
                    members: vec![1, 10],
                    required: vec![10],
                    missing: vec![],
                    win: 0.7,
                    samples: 1000,
                },
                ComboEvidence {
                    members: vec![1, 11],
                    required: vec![11],
                    missing: vec![],
                    win: 0.8,
                    samples: 800,
                },
            ],
            future: vec![ComboEvidence {
                members: vec![1, 12],
                required: vec![12],
                missing: vec![12],
                win: 0.9,
                samples: 900,
            }],
        };
        let names = HashMap::from([
            (10, "小蜜蜂！！！".into()),
            (11, "回归基本功".into()),
            (12, "无限循环往复".into()),
        ]);
        assert_eq!(
            augment_combos::present(&evidence, &names, Some(&[11])).partners,
            "回归基本功"
        );
        assert_eq!(
            secondary_route(&evidence, Some(&[11]), &names),
            "另搭配 · 小蜜蜂！！！"
        );
        let typed = display_routes(&evidence, Some(&[11]), &names);
        assert_eq!(typed.len(), 2);
        assert_eq!(typed[0].kind, RouteKind::Current);
        assert_eq!(typed[0].ids, [11]);
        assert_eq!(typed[0].rate.unwrap().value, 0.8);
        assert_eq!(typed[1].ids, [10]);
        evidence.current.truncate(1);
        assert_eq!(
            secondary_route(&evidence, None, &names),
            "另后续 · 无限循环往复"
        );
        let typed = display_routes(&evidence, None, &names);
        assert_eq!(typed[1].kind, RouteKind::Future);
        assert_eq!(typed[1].ids, [12]);
        assert_eq!(typed[1].partners, "无限循环往复");
        evidence.future.clear();
        assert!(secondary_route(&evidence, None, &names).is_empty());
        evidence.source = augment_combos::SourceState::Expired;
        assert!(display_routes(&evidence, None, &names).is_empty());
    }

    #[test]
    fn cross_hero_routes_are_separate_fallback_and_cannot_change_decisions() {
        use fuze_data::combination_routes::{Index, Route};
        let (mut reference, frame, at) = contextual_fixture();
        let before = reference.cards_at(&frame, at);
        reference.names = Arc::new(HashMap::from([
            (1004, "回归基本功".into()),
            (1388, "无限循环往复".into()),
        ]));
        reference.routes = Some(Arc::new(Index {
            dataset: "16.22".into(),
            patch: "16.22".into(),
            date: "2026-11-06".into(),
            data_path: "data/16.22-20261106-000000000000".into(),
            champions: 3,
            rows: vec![
                Route {
                    members: vec![1, 1004],
                    champions: vec![17, 145, 157],
                },
                Route {
                    members: vec![1, 1388],
                    champions: vec![17],
                },
                Route {
                    members: vec![2, 1004],
                    champions: vec![145],
                },
            ],
        }));
        let after = reference.cards_at(&frame, at);
        let route = after.cross_hero[0].as_ref().unwrap();
        assert!(route.heading.contains("跨英雄参考"));
        assert!(route.summary.contains("待本英雄验证"));
        assert!(route.secondary.contains("无限循环往复"));
        assert!(!route.summary.contains('%'));
        assert_eq!(after.routes[0].len(), 2);
        assert!(after.routes[0]
            .iter()
            .all(|r| r.kind == RouteKind::CrossHero && r.rate.is_none()));
        assert_eq!(after.routes[0][0].partners, "回归基本功");
        assert!(after.cross_hero[1].is_none()); // Current hero is never its own fallback.
        assert_eq!(before.decisions, after.decisions);
        assert_eq!(before.history, after.history);
        assert_eq!(before.combos, after.combos);
        assert_eq!(before.current_combos, after.current_combos);
        assert_eq!(before.values, after.values);
        assert!(Arc::ptr_eq(&after, &reference.cards_at(&frame, at)));

        Arc::make_mut(reference.snapshot.as_mut().unwrap()).combinations =
            Some(vec![stage_reference::Combination {
                ids: vec![1, 1004],
                win: 0.6,
                samples: 800,
            }]);
        let hero = reference.cards_at(&frame, at);
        assert!(hero.cross_hero[0].is_none());
        assert!(hero.combos[0].heading.starts_with("后续留意"));
        Arc::make_mut(reference.snapshot.as_mut().unwrap()).combinations = Some(vec![]);
        reference.owned = Arc::new(vec![(1, "已持有候选".into())]);
        reference.rendered = None;
        assert!(reference.cards_at(&frame, at).cross_hero[0].is_none());
        reference.owned = Default::default();
        reference.rendered = None;
        Arc::make_mut(reference.routes.as_mut().unwrap()).dataset = "other-batch".into();
        assert!(reference
            .cards_at(&frame, at)
            .cross_hero
            .iter()
            .all(Option::is_none));
        Arc::make_mut(reference.routes.as_mut().unwrap()).dataset = "16.22".into();
        assert!(reference
            .cards_at(&frame, at + 7 * 86400 + 1)
            .cross_hero
            .iter()
            .all(Option::is_none));
    }

    #[test]
    fn four_card_stage_comparison_formats_fourth_slot_without_panicking() {
        let rate = |value: f64| Rate {
            value,
            games: Some(10_000),
            wins: None,
        };
        let mut candidates = [
            Candidate {
                id: Some(101),
                score: Some(0.5),
                stages: [Some(rate(0.50)); 4],
                ..Default::default()
            },
            Candidate {
                id: Some(102),
                score: Some(0.5),
                stages: [Some(rate(0.50)); 4],
                ..Default::default()
            },
            Candidate {
                id: Some(103),
                score: Some(0.5),
                stages: [Some(rate(0.50)); 4],
                ..Default::default()
            },
            Candidate {
                id: Some(104),
                score: Some(0.9),
                stages: [Some(rate(0.75)); 4],
                ..Default::default()
            },
        ];
        candidates[0].stages = [Some(rate(0.48)); 4];
        let decisions = contextual_advice::decide(&candidates);
        let names = HashMap::from([
            (101, "甲".into()),
            (102, "乙".into()),
            (103, "丙".into()),
            (104, "丁".into()),
        ]);
        let (summary, detail, display) =
            stage_comparison(&candidates, 0, &decisions[0], &names).unwrap();
        assert_eq!(display.other_slot, 3);
        assert!(summary.contains("对4号卡"));
        assert!(detail.contains("（4号卡）"));
        assert_eq!(slot_label(3, 0), "左");
        assert_eq!(slot_label(3, 2), "右");
        assert_eq!(slot_label(4, 3), "4号");
    }
}
