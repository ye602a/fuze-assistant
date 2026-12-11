//! Isolated Direct2D/DirectWrite probe; never attaches to another application's window.
use fuze_contract::{CardSlots, Layout, Slot};
use fuze_worker_host::champion_assets::{
    Reply as ArtReply, Request as ArtRequest, Service as ArtService,
};
use fuze_worker_host::overlay_frame::Frame;
use std::{path::Path, time::Instant};
#[derive(Clone, PartialEq, Default)]
struct Card {
    id: Option<u32>,
    title: String,
    win: String,
    pick: String,
    score: Option<f64>,
    icon: String,
    description: String,
    samples: String,
    ranking: String,
}
fn frame_cards(frame: &Frame) -> CardSlots<Card> {
    let rate = |v: Option<f64>| {
        v.map(|n| format!("{:.1}%", n * 100.))
            .unwrap_or_else(|| "—".into())
    };
    CardSlots::from_fn(frame.snapshot.slots.layout(), |i| {
        match &frame.snapshot.slots[i] {
            Slot::Known { id, name, .. } => Card {
                id: Some(*id),
                title: name.clone(),
                win: rate(frame.cards[i].as_ref().and_then(|a| a.win)),
                pick: rate(frame.cards[i].as_ref().and_then(|a| a.pick)),
                score: frame.scores[i],
                samples: frame.cards[i]
                    .as_ref()
                    .map(|a| a.evidence.sample_label(a.win.is_some()))
                    .unwrap_or_default(),
                ranking: frame.cards[i]
                    .as_ref()
                    .map(|a| a.evidence.rank_label())
                    .unwrap_or_default(),
                icon: frame.cards[i]
                    .as_ref()
                    .map(|a| a.icon.clone())
                    .unwrap_or_default(),
                description: frame.cards[i]
                    .as_ref()
                    .map(|a| {
                        if fuze_contract::skill_choice::get(a.id).is_some() {
                            a.description.clone()
                        } else {
                            format!(
                                "{}\n\n选取率：{}",
                                a.description_with_evidence(),
                                rate(a.pick)
                            )
                        }
                    })
                    .unwrap_or_default(),
            },
            _ => Card::default(),
        }
    })
}
use windows::{
    core::{w, Result},
    Win32::{
        Foundation::*,
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dxgi::Common::*,
            Gdi::*,
            Imaging::*,
        },
        System::{Com::*, LibraryLoader::GetModuleHandleW},
        UI::{HiDpi::*, WindowsAndMessaging::*},
    },
};
const WIDTH: u32 = 760;
// The expanded offline inspector retains its established geometry. Production
// cards derive their smaller height from the modules that actually exist.
const HEIGHT: u32 = 440;
const TITLE_WIDTH: f32 = 154.;
const TITLE_HEIGHT: f32 = 64.;
const DETAIL_HEIGHT: u32 = 210;
const BG: u32 = 0x0b0e14;
const PANEL: u32 = 0x131822;
const GOLD: u32 = 0xe2be74;
const TEXT: u32 = 0xf1f5f9;
const MUTED: u32 = 0x8b97ad;
const QUIET: u32 = 0x64748b;
const LINE: u32 = 0x232b3b;
const CYAN: u32 = 0x38bdf8;
const LAVENDER: u32 = 0xc084fc;

#[derive(Clone, Copy, Debug)]
struct CardLayout {
    history: Option<f32>,
    stage: Option<f32>,
    routes: f32,
    future: f32,
    notice: Option<f32>,
    pivot: Option<f32>,
    bottom: f32,
}

struct FutureItemLayout {
    index: usize,
    x: f32,
    y: f32,
    width: f32,
    separator: bool,
}

fn choice_badge(choice: fuze_data::contextual_advice::Choice) -> Option<(&'static str, u32, u32)> {
    use fuze_data::contextual_advice::Choice;
    match choice {
        Choice::Preferred => Some(("本组优选", GOLD, 0x2a2315)),
        Choice::Conditional => Some(("留意搭配", CYAN, 0x112438)),
        Choice::NotAdvised => Some(("优先考虑其他卡", 0xf87171, 0x2b181d)),
        // A normal alternative or absent evidence does not need a repeated label.
        Choice::Optional | Choice::Insufficient => None,
    }
}

fn tier_style(tier: fuze_data::contextual_advice::Tier) -> (&'static str, u32, u32) {
    use fuze_data::contextual_advice::Tier;
    match tier {
        Tier::S => ("S", 0xf3cf7a, 0x332813),
        Tier::A => ("A", 0x34d399, 0x102a24),
        Tier::B => ("B", MUTED, 0x1c2333),
        Tier::C => ("C", 0xf87171, 0x2d181e),
    }
}

/// Compress 35%..70% win rates across the full bar so practical differences stand out immediately.
fn win_bar_ratio(rate: f64) -> f32 {
    (((rate - 0.35) / 0.35) as f32).clamp(0.04, 1.0)
}

fn win_rate_colors(delta_points: Option<f64>, best: bool) -> (u32, u32, u32) {
    match delta_points {
        Some(d) if d >= 1.5 => (
            if best { 0xf3cf7a } else { 0x34d399 },
            0x34d399,
            if best { GOLD } else { 0x34d399 },
        ),
        Some(d) if d <= -2.5 => (
            if best { TEXT } else { 0xfca5a5 },
            0xf87171,
            if best { GOLD } else { 0xb95858 },
        ),
        _ => (TEXT, MUTED, if best { GOLD } else { 0x475569 }),
    }
}

fn concise_reason(
    reference: &crate::stage_cards::Comparison,
    index: usize,
    id: Option<u32>,
) -> &'static str {
    use fuze_data::contextual_advice::{Choice, Reason};
    let Some(decision) = reference.decision(index, id) else {
        return "";
    };
    if decision.choice != Choice::Preferred {
        return "";
    }
    match decision.reason {
        Reason::StageAdvantage { .. } => "四次选择均占优",
        Reason::ComboAdvantage { .. } => "已选搭配占优",
        _ => "",
    }
}

fn sample_count(n: u64) -> String {
    if n >= 100_000_000 {
        format!("{:.1}亿场", n as f64 / 100_000_000.)
    } else if n >= 10_000 {
        format!("{:.1}万场", n as f64 / 10_000.)
    } else {
        format!("{n}场")
    }
}
fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}
fn color(rgb: u32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((rgb >> 16) & 255) as f32 / 255.,
        g: ((rgb >> 8) & 255) as f32 / 255.,
        b: (rgb & 255) as f32 / 255.,
        a: 1.,
    }
}
fn properties(kind: D2D1_RENDER_TARGET_TYPE, dpi: f32) -> D2D1_RENDER_TARGET_PROPERTIES {
    D2D1_RENDER_TARGET_PROPERTIES {
        r#type: kind,
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_IGNORE,
        },
        dpiX: dpi,
        dpiY: dpi,
        ..Default::default()
    }
}
struct Com;
impl Com {
    fn new() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        }
        Ok(Self)
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}
struct Scene {
    interactive: bool,
    reference: std::sync::Arc<crate::stage_cards::Comparison>,
    factory: ID2D1Factory,
    formats: Vec<IDWriteTextFormat>,
    title_metrics: std::cell::RefCell<[Option<(String, f32)>; 4]>,
    icons: Vec<image::RgbaImage>,
    cards: CardSlots<Card>,
    caption: String,
    image_cache: std::collections::HashMap<String, image::RgbaImage>,
    icon_urls: std::collections::HashMap<u32, String>,
    dw: IDWriteFactory,
    selected: Option<usize>,
    detail: Option<IDWriteTextLayout>,
    scroll: f32,
    max_scroll: f32,
}
impl Scene {
    fn new() -> std::result::Result<Self, Box<dyn std::error::Error>> {
        unsafe {
            let factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut formats = Vec::new();
            for size in [
                12., 15., 20., 30., 20., 20., 11., 10., 12., 12., 11., 10., 13., 10.,
            ] {
                let format = dw.CreateTextFormat(
                    w!("Microsoft YaHei UI"),
                    None,
                    if matches!(formats.len(), 3 | 5 | 8 | 9 | 10 | 12 | 13) {
                        DWRITE_FONT_WEIGHT_SEMI_BOLD
                    } else {
                        DWRITE_FONT_WEIGHT_NORMAL
                    },
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("zh-cn"),
                )?;
                format.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
                formats.push(format);
            }
            formats[4].SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING)?;
            formats[11].SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING)?;
            formats[12].SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING)?;
            formats[9].SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            let route_ellipsis = dw.CreateEllipsisTrimmingSign(&formats[9])?;
            formats[9].SetTrimming(
                &DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    ..Default::default()
                },
                &route_ellipsis,
            )?;
            formats[13].SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            let small_ellipsis = dw.CreateEllipsisTrimmingSign(&formats[13])?;
            formats[13].SetTrimming(
                &DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    ..Default::default()
                },
                &small_ellipsis,
            )?;
            let ellipsis = dw.CreateEllipsisTrimmingSign(&formats[5])?;
            formats[5].SetTrimming(
                &DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    ..Default::default()
                },
                &ellipsis,
            )?;
            let icons = [
                include_bytes!("../ui/assets/courageofthecolossus_large.png").as_slice(),
                include_bytes!("../ui/assets/apexinventor_large.png").as_slice(),
                include_bytes!("../ui/assets/backtobasics_large.png").as_slice(),
            ]
            .into_iter()
            .map(|bytes| image::load_from_memory(bytes).map(|i| i.into_rgba8()))
            .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(Self {
                interactive: true,
                reference: std::sync::Arc::new(Default::default()),
                factory,
                formats,
                title_metrics: Default::default(),
                icons,
                cards: CardSlots::from_fn(Layout::Three, |i| Card {
                    id: Some(i as u32 + 1),
                    title: ["巨像的勇气", "尖端发明家", "回归基本功"][i].into(),
                    win: ["52.0%", "53.0%", "54.0%"][i].into(),
                    pick: "12.0%".into(),
                    score: Some([0.62, 0.72, 0.82][i]),
                    samples: "胜率样本 · 1088 场".into(),
                    ranking: "腾讯101推荐 · 第 12".into(),
                    icon: String::new(),
                    description: "离线说明示例。此处仅说明候选强化的效果，不表示玩家已领取。"
                        .into(),
                }),
                caption: "离线样例".into(),
                image_cache: Default::default(),
                icon_urls: Default::default(),
                dw,
                selected: None,
                detail: None,
                scroll: 0.,
                max_scroll: 0.,
            })
        }
    }
    fn width(&self) -> u32 {
        WIDTH + (self.cards.len() as u32 - 3) * 250
    }
    fn close_start(&self) -> f32 {
        self.width() as f32 - 40.
    }
    fn title_height(&self, index: usize) -> f32 {
        let title = &self.cards[index].title;
        let mut cached = self.title_metrics.borrow_mut();
        if let Some((name, height)) = &cached[index] {
            if name == title {
                return *height;
            }
        }
        let height = (|| -> Result<f32> {
            unsafe {
                let text: Vec<_> = title.encode_utf16().collect();
                let layout =
                    self.dw
                        .CreateTextLayout(&text, &self.formats[5], TITLE_WIDTH, TITLE_HEIGHT)?;
                let mut metrics = DWRITE_TEXT_METRICS::default();
                layout.GetMetrics(&mut metrics)?;
                Ok(metrics.height.ceil().clamp(24., TITLE_HEIGHT))
            }
        })()
        .unwrap_or(TITLE_HEIGHT);
        cached[index] = Some((title.clone(), height));
        height
    }
    fn badge_y(&self, index: usize) -> f32 {
        50. + self.title_height(index) + 4.
    }
    fn header_bottom(&self) -> f32 {
        (0..self.cards.len())
            .map(|i| {
                let title_bottom = 50. + self.title_height(i);
                if self
                    .reference
                    .decision(i, self.cards[i].id)
                    .and_then(|d| choice_badge(d.choice))
                    .is_some()
                {
                    (self.badge_y(i) + 22.).max(98.)
                } else {
                    title_bottom.max(98.)
                }
            })
            .fold(98., f32::max)
    }
    fn future_secondary_layout(&self, index: usize) -> (Vec<FutureItemLayout>, f32) {
        let mut items = Vec::new();
        let (mut x, mut y) = (0., 0.);
        for (index, target) in self.reference.future_targets[index]
            .iter()
            .enumerate()
            .skip(1)
            .take(3)
        {
            let width = (|| -> Result<f32> {
                unsafe {
                    let text: Vec<_> = target.name.encode_utf16().collect();
                    let layout = self
                        .dw
                        .CreateTextLayout(&text, &self.formats[13], 10000., 32.)?;
                    let mut metrics = DWRITE_TEXT_METRICS::default();
                    layout.GetMetrics(&mut metrics)?;
                    Ok(metrics.width.ceil())
                }
            })()
            .unwrap_or(176.)
            .min(176.)
                + 18.;
            if x > 0. && x + 10. + width > 194. {
                x = 0.;
                y += 22.;
            }
            let separator = x > 0.;
            if separator {
                x += 10.;
            }
            items.push(FutureItemLayout {
                index,
                x,
                y,
                width,
                separator,
            });
            x += width;
        }
        let height = if items.is_empty() { 0. } else { 28. + y };
        (items, height)
    }
    fn card_layout(&self, index: usize) -> CardLayout {
        let card = &self.cards[index];
        if card.id.is_none() {
            return CardLayout {
                history: None,
                stage: None,
                routes: 136.,
                future: 136.,
                notice: None,
                pivot: None,
                bottom: 160.,
            };
        }
        if card.id.and_then(fuze_contract::skill_choice::get).is_some() {
            return CardLayout {
                history: None,
                stage: None,
                routes: 136.,
                future: 136.,
                notice: None,
                pivot: None,
                bottom: 212.,
            };
        }
        let mut cursor = self.header_bottom() + 12.;
        let history = self.reference.history[index]
            .rate
            .is_some()
            .then_some(cursor);
        if history.is_some() {
            cursor += 80.;
        }
        let stage = self.reference.stage_contrast[index].as_ref().map(|_| {
            let top = cursor + 8.;
            cursor = top + 34.;
            top
        });
        let routes = cursor + 8.;
        cursor += self.reference.routes[index]
            .iter()
            .filter(|r| r.kind != crate::stage_cards::RouteKind::Future)
            .take(2)
            .count() as f32
            * 52.;
        let future = cursor + 8.;
        if !self.reference.future_targets[index].is_empty() {
            cursor += 52.;
            let (_, height) = self.future_secondary_layout(index);
            if height > 0. {
                cursor += height + 8.;
            }
        }
        let notice = self.reference.mechanisms[index].as_ref().map(|_| {
            let top = cursor + 8.;
            cursor = top + 36.;
            top
        });
        let pivot = self.reference.build_pivots[index].as_ref().map(|_| {
            let top = cursor + 6.;
            cursor = top + 24.;
            top
        });
        CardLayout {
            history,
            stage,
            routes,
            future,
            notice,
            pivot,
            bottom: cursor + 14.,
        }
    }
    fn card_bottom(&self) -> f32 {
        (0..self.cards.len())
            .map(|i| self.card_layout(i).bottom)
            .fold(160., f32::max)
    }
    fn base_height(&self) -> u32 {
        let natural = (self.card_bottom()
            + if self.reference.footer.is_empty() {
                10.
            } else {
                30.
            })
        .ceil() as u32;
        if self.selected.is_some() {
            natural.max(HEIGHT)
        } else {
            natural
        }
    }
    fn detail_offset(&self) -> f32 {
        self.base_height() as f32 - 170.
    }
    fn select(&mut self, index: Option<usize>) -> Result<()> {
        self.selected = None;
        self.detail = None;
        self.scroll = 0.;
        self.max_scroll = 0.;
        let Some(index) = index.filter(|i| *i < self.cards.len() && self.cards[*i].id.is_some())
        else {
            return Ok(());
        };
        let text = if self.cards[index].description.trim().is_empty() {
            "当前数据未提供这张强化的说明。请参考卡面历史证据与本组选择理由。"
        } else {
            &self.cards[index].description
        };
        let reference = if self.cards[index]
            .id
            .and_then(fuze_contract::skill_choice::get)
            .is_some()
        {
            String::new()
        } else if self.reference.details[index].is_empty() {
            format!("\n\n{}", self.reference.source)
        } else {
            self.reference.details[index].clone()
        };
        // The fixed header fits every observed real name; only an exceptional
        // external title needs a complete copy in the scrollable text.
        let combo = &self.reference.combos[index].detail;
        let prefix = if combo.is_empty() {
            String::new()
        } else {
            format!("{}\n\n", combo)
        };
        let text = if self.cards[index].title.chars().count() > 20 {
            format!(
                "{}{}\n\n{}{}",
                prefix, self.cards[index].title, text, reference
            )
        } else {
            format!("{}{}{}", prefix, text, reference)
        };
        let utf16 = text.encode_utf16().collect::<Vec<_>>();
        unsafe {
            let layout =
                self.dw
                    .CreateTextLayout(&utf16, &self.formats[1], (WIDTH - 40) as f32, 32768.)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            self.max_scroll = (metrics.height - 136.).max(0.);
            self.detail = Some(layout);
        }
        self.selected = Some(index);
        Ok(())
    }
}
// Formats and decoded image are cached; only target-dependent resources are recreated.
struct Surface {
    brush: ID2D1SolidColorBrush,
    icons: Vec<ID2D1Bitmap>,
    route_icons: std::collections::HashMap<String, ID2D1Bitmap>,
}
impl Surface {
    unsafe fn upload_bitmap(
        target: &ID2D1RenderTarget,
        icon: &image::RgbaImage,
    ) -> Result<ID2D1Bitmap> {
        let mut bgra = icon.as_raw().clone();
        for p in bgra.chunks_exact_mut(4) {
            p.swap(0, 2);
            for c in 0..3 {
                p[c] = ((p[c] as u16 * p[3] as u16 + 127) / 255) as u8;
            }
        }
        target.CreateBitmap(
            D2D_SIZE_U {
                width: icon.width(),
                height: icon.height(),
            },
            Some(bgra.as_ptr().cast()),
            icon.width() * 4,
            &D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.,
                dpiY: 96.,
            },
        )
    }
    unsafe fn new(scene: &Scene, target: &ID2D1RenderTarget) -> Result<Self> {
        let brush = target.CreateSolidColorBrush(&color(TEXT), None)?;
        let mut surface = Self {
            brush,
            icons: Vec::new(),
            route_icons: std::collections::HashMap::new(),
        };
        surface.sync(scene, target)?;
        Ok(surface)
    }
    /// Incrementally refresh card/route bitmaps while retaining cached route textures and brush.
    unsafe fn sync(&mut self, scene: &Scene, target: &ID2D1RenderTarget) -> Result<()> {
        self.icons = scene
            .icons
            .iter()
            .map(|icon| Self::upload_bitmap(target, icon))
            .collect::<Result<Vec<_>>>()?;
        if self.route_icons.len() >= 128 {
            self.route_icons.clear();
        }
        for route in scene.reference.future_targets.iter().flatten() {
            if route.icon.is_empty() || self.route_icons.contains_key(&route.icon) {
                continue;
            }
            if let Some(image) = scene.image_cache.get(&route.icon) {
                self.route_icons
                    .insert(route.icon.clone(), Self::upload_bitmap(target, image)?);
            } else if let Some(image) = crate::public_art::bytes(&route.icon)
                .and_then(|bytes| image::load_from_memory(bytes).ok())
            {
                self.route_icons.insert(
                    route.icon.clone(),
                    Self::upload_bitmap(target, &image.into_rgba8())?,
                );
            }
        }
        Ok(())
    }
    unsafe fn fill(&self, target: &ID2D1RenderTarget, area: D2D_RECT_F, rgb: u32) {
        self.brush.SetColor(&color(rgb));
        target.FillRectangle(&area, &self.brush);
    }
    unsafe fn rounded(
        &self,
        target: &ID2D1RenderTarget,
        area: D2D_RECT_F,
        radius: f32,
        fill: u32,
        border: Option<u32>,
    ) {
        let shape = D2D1_ROUNDED_RECT {
            rect: area,
            radiusX: radius,
            radiusY: radius,
        };
        self.brush.SetColor(&color(fill));
        target.FillRoundedRectangle(&shape, &self.brush);
        if let Some(border) = border {
            self.brush.SetColor(&color(border));
            target.DrawRoundedRectangle(&shape, &self.brush, 1., None);
        }
    }
    unsafe fn text(
        &self,
        scene: &Scene,
        target: &ID2D1RenderTarget,
        text: &str,
        size: usize,
        area: D2D_RECT_F,
        rgb: u32,
    ) {
        self.brush.SetColor(&color(rgb));
        let utf16: Vec<u16> = text.encode_utf16().collect();
        target.DrawText(
            &utf16,
            &scene.formats[size],
            &area,
            &self.brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
    unsafe fn route_icon(&self, target: &ID2D1RenderTarget, url: &str, x: f32, y: f32, size: f32) {
        if let Some(icon) = self.route_icons.get(url) {
            target.DrawBitmap(
                icon,
                Some(&rect(x, y, size, size)),
                1.,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        } else {
            self.rounded(target, rect(x, y, size, size), 3., 0x203442, Some(LINE));
        }
    }
    unsafe fn draw(&self, scene: &Scene, target: &ID2D1RenderTarget, partial: bool) -> Result<()> {
        target.BeginDraw();
        let right = scene.width() as f32;
        let scale = target.GetSize().width / right;
        target.SetTransform(&windows_numerics::Matrix3x2 {
            M11: scale,
            M12: 0.,
            M21: 0.,
            M22: scale,
            M31: 0.,
            M32: 0.,
        });
        target.Clear(Some(&color(BG)));
        self.text(
            scene,
            target,
            "FUZE  ·  本次强化",
            0,
            rect(12., 5., 175., 22.),
            GOLD,
        );
        self.text(
            scene,
            target,
            &scene.caption,
            0,
            rect(190., 5., right - 340., 22.),
            MUTED,
        );
        if scene.reference.suggest_reroll {
            let pill_x = right - 128.;
            self.rounded(
                target,
                rect(pill_x, 5., 86., 20.),
                4.,
                0x35241b,
                Some(0xb87654),
            );
            self.text(
                scene,
                target,
                "↻ 建议刷新",
                10,
                rect(pill_x + 8., 6., 74., 18.),
                0xf2b58a,
            );
        }
        // Close affordance is geometry, independent of font coverage.
        self.brush.SetColor(&color(MUTED));
        target.DrawLine(
            windows_numerics::Vector2 {
                X: right - 25.,
                Y: 11.,
            },
            windows_numerics::Vector2 {
                X: right - 17.,
                Y: 19.,
            },
            &self.brush,
            1.,
            None,
        );
        target.DrawLine(
            windows_numerics::Vector2 {
                X: right - 17.,
                Y: 11.,
            },
            windows_numerics::Vector2 {
                X: right - 25.,
                Y: 19.,
            },
            &self.brush,
            1.,
            None,
        );
        let card_bottom = scene.card_bottom();
        for (i, card) in scene.cards.iter().enumerate() {
            let x = 9. + i as f32 * 250.;
            let best = scene.reference.preferred(i, card.id);
            let layout = scene.card_layout(i);
            self.rounded(
                target,
                rect(x, 34., 242., card_bottom - 34.),
                8.,
                if best { 0x1a1711 } else { PANEL },
                Some(if best { GOLD } else { LINE }),
            );
            if best {
                self.fill(target, rect(x + 16., 34., 52., 2.), GOLD);
            }
            if (partial && i == 1) || card.id.is_none() {
                // Preserve the game card's position without a paragraph of absence states.
                self.rounded(target, rect(x + 14., 50., 44., 44.), 8., 0x181f2e, None);
                self.rounded(target, rect(x + 74., 57., 112., 7.), 3., LINE, None);
                self.rounded(target, rect(x + 74., 75., 76., 6.), 3., 0x1c2536, None);
                continue;
            }
            self.rounded(target, rect(x + 14., 50., 48., 48.), 8., BG, Some(LINE));
            if scene.icons[i].width() > 1 {
                target.DrawBitmap(
                    &self.icons[i],
                    Some(&rect(x + 16., 52., 44., 44.)),
                    1.,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            } else {
                // Quiet geometric fallback; a missing picture is not useful copy.
                self.brush.SetColor(&color(QUIET));
                let points = [
                    (x + 38., 59.),
                    (x + 51., 73.),
                    (x + 38., 87.),
                    (x + 25., 73.),
                    (x + 38., 59.),
                ];
                for pair in points.windows(2) {
                    target.DrawLine(
                        windows_numerics::Vector2 {
                            X: pair[0].0,
                            Y: pair[0].1,
                        },
                        windows_numerics::Vector2 {
                            X: pair[1].0,
                            Y: pair[1].1,
                        },
                        &self.brush,
                        1.,
                        None,
                    );
                }
            }
            self.text(
                scene,
                target,
                &card.title,
                5,
                rect(x + 74., 50., TITLE_WIDTH - 20., TITLE_HEIGHT),
                if best { GOLD } else { TEXT },
            );
            if let Some(tier) = scene.reference.tiers.get(i).copied().flatten() {
                let (label, fg, bg) = tier_style(tier);
                self.rounded(target, rect(x + 210., 42., 22., 18.), 4., bg, None);
                self.text(scene, target, label, 8, rect(x + 216., 43., 14., 16.), fg);
            }
            if let Some(choice) = card.id.and_then(fuze_contract::skill_choice::get) {
                self.text(
                    scene,
                    target,
                    &format!("强化 {} 技能", choice.key),
                    8,
                    rect(x + 14., 115., 214., 22.),
                    CYAN,
                );
                self.text(
                    scene,
                    target,
                    "+20 技能急速\n+10% 伤害、治疗及护盾",
                    0,
                    rect(x + 14., 151., 214., 42.),
                    TEXT,
                );
                continue;
            }
            if let Some((label, foreground, background)) = scene
                .reference
                .decision(i, card.id)
                .and_then(|decision| choice_badge(decision.choice))
            {
                let width = label.chars().count() as f32 * 12. + 18.;
                let badge_y = scene.badge_y(i);
                self.rounded(
                    target,
                    rect(x + 74., badge_y, width, 22.),
                    4.,
                    background,
                    None,
                );
                self.text(
                    scene,
                    target,
                    label,
                    8,
                    rect(x + 83., badge_y + 2., width - 16., 20.),
                    foreground,
                );
                let reason = concise_reason(&scene.reference, i, card.id);
                self.text(
                    scene,
                    target,
                    reason,
                    6,
                    rect(x + 80. + width, badge_y + 3., TITLE_WIDTH - width - 6., 18.),
                    MUTED,
                );
            }
            let history = &scene.reference.history[i];
            if let Some(y) = layout.history {
                let (win_fg, delta_fg, bar_fg) = win_rate_colors(history.delta_points, best);
                self.text(
                    scene,
                    target,
                    "历史胜率",
                    6,
                    rect(x + 14., y, 64., 17.),
                    MUTED,
                );
                let has_pick = !card.pick.is_empty() && card.pick != "—";
                let meta = match (history.rate.and_then(|rate| rate.games), has_pick) {
                    (Some(n), true) if n < 200 => format!("{}* · 选{}", sample_count(n), card.pick),
                    (Some(n), true) => format!("{} · 选{}", sample_count(n), card.pick),
                    (Some(n), false) if n < 200 => format!("{} · 少样本", sample_count(n)),
                    (Some(n), false) => sample_count(n),
                    (None, true) => format!("选{}", card.pick),
                    (None, false) => String::new(),
                };
                let low_sample = history
                    .rate
                    .and_then(|rate| rate.games)
                    .is_some_and(|n| n < 200);
                if !meta.is_empty() {
                    self.text(
                        scene,
                        target,
                        &meta,
                        11,
                        rect(x + 80., y + 1., 148., 17.),
                        if low_sample { 0xbba68c } else { QUIET },
                    );
                }
                let win = history
                    .rate
                    .map(|rate| format!("{:.1}%", rate.value * 100.))
                    .unwrap_or_default();
                self.text(
                    scene,
                    target,
                    &win,
                    3,
                    rect(x + 14., y + 16., 112., 40.),
                    win_fg,
                );
                if let (Some(hero), Some(delta)) = (history.hero_rate, history.delta_points) {
                    self.text(
                        scene,
                        target,
                        &format!("英雄均值 {:.1}%", hero * 100.),
                        7,
                        rect(x + 128., y + 19., 100., 16.),
                        MUTED,
                    );
                    self.text(
                        scene,
                        target,
                        &format!("{delta:+.1} 个百分点"),
                        6,
                        rect(x + 128., y + 37., 100., 18.),
                        delta_fg,
                    );
                }
                if let Some(rate) = history.rate {
                    self.rounded(target, rect(x + 14., y + 65., 214., 4.), 2., 0x273946, None);
                    if rate.value > 0. {
                        self.rounded(
                            target,
                            rect(x + 14., y + 65., 214. * win_bar_ratio(rate.value), 4.),
                            2.,
                            bar_fg,
                            None,
                        );
                    }
                    if let Some(hero) = history.hero_rate {
                        self.fill(
                            target,
                            rect(x + 14. + 214. * win_bar_ratio(hero) - 1., y + 62., 2., 10.),
                            0xc4ced0,
                        );
                    }
                }
            }
            if let (Some(y), Some(stage)) = (layout.stage, &scene.reference.stage_contrast[i]) {
                use std::cmp::Ordering;
                self.rounded(target, rect(x + 14., y, 214., 34.), 5., 0x0c1a25, None);
                self.text(
                    scene,
                    target,
                    "分次对比",
                    7,
                    rect(x + 22., y + 1., 62., 15.),
                    QUIET,
                );
                self.text(
                    scene,
                    target,
                    &format!(
                        "对{}卡",
                        crate::stage_cards::slot_label(scene.cards.len(), stage.other_slot)
                    ),
                    6,
                    rect(x + 22., y + 16., 62., 16.),
                    MUTED,
                );
                for (index, direction) in stage.orders.iter().enumerate() {
                    let Some(direction) =
                        direction.filter(|direction| *direction != Ordering::Equal)
                    else {
                        continue;
                    };
                    let cx = x + 91. + index as f32 * 32.;
                    let up = direction == Ordering::Greater;
                    let tint = if up { CYAN } else { 0xb29b87 };
                    self.rounded(
                        target,
                        rect(cx, y + 6., 28., 22.),
                        4.,
                        if up { 0x173236 } else { 0x2b2928 },
                        None,
                    );
                    self.text(
                        scene,
                        target,
                        &(index + 1).to_string(),
                        7,
                        rect(cx + 5., y + 9., 10., 16.),
                        tint,
                    );
                    self.brush.SetColor(&color(tint));
                    let center = cx + 20.;
                    let arrow_y = y + if up { 12. } else { 20. };
                    let wing_y = arrow_y + if up { 4. } else { -4. };
                    for wing in [center - 3., center + 3.] {
                        target.DrawLine(
                            windows_numerics::Vector2 { X: wing, Y: wing_y },
                            windows_numerics::Vector2 {
                                X: center,
                                Y: arrow_y,
                            },
                            &self.brush,
                            1.5,
                            None,
                        );
                    }
                    target.DrawLine(
                        windows_numerics::Vector2 {
                            X: center,
                            Y: y + 12.,
                        },
                        windows_numerics::Vector2 {
                            X: center,
                            Y: y + 21.,
                        },
                        &self.brush,
                        1.5,
                        None,
                    );
                }
            }
            for (row, route) in scene.reference.routes[i]
                .iter()
                .filter(|r| r.kind != crate::stage_cards::RouteKind::Future)
                .take(2)
                .enumerate()
            {
                use crate::stage_cards::RouteKind;
                let y = layout.routes + row as f32 * 52.;
                let (label, tint, background, border) = match route.kind {
                    RouteKind::Current => ("当前搭配", CYAN, 0x11282f, 0x2a454d),
                    RouteKind::Future => ("后续留意", 0x95b9d6, 0x112331, 0x2a4054),
                    RouteKind::CrossHero => ("跨英雄参考", LAVENDER, 0x211f31, 0x3a3450),
                };
                self.rounded(
                    target,
                    rect(x + 14., y, 214., 44.),
                    5.,
                    background,
                    Some(border),
                );
                self.fill(target, rect(x + 14., y + 9., 2., 26.), tint);
                let has_rate = route.rate.is_some() && route.kind != RouteKind::CrossHero;
                let label = if route
                    .rate
                    .filter(|_| has_rate)
                    .and_then(|rate| rate.games)
                    .is_some_and(|n| n < 200)
                {
                    format!("{label} · 少样本")
                } else {
                    label.to_string()
                };
                self.text(
                    scene,
                    target,
                    &label,
                    7,
                    rect(x + 24., y + 4., 134., 16.),
                    tint,
                );
                self.text(
                    scene,
                    target,
                    &route.partners,
                    9,
                    rect(x + 24., y + 21., if has_rate { 136. } else { 192. }, 19.),
                    TEXT,
                );
                if let Some(rate) = route.rate.filter(|_| has_rate) {
                    self.text(
                        scene,
                        target,
                        &format!("{:.1}%", rate.value * 100.),
                        12,
                        rect(x + 164., y + 3., 54., 20.),
                        tint,
                    );
                    if let Some(n) = rate.games {
                        let sample = sample_count(n);
                        self.text(
                            scene,
                            target,
                            &sample,
                            11,
                            rect(x + 158., y + 23., 60., 17.),
                            MUTED,
                        );
                    }
                }
            }
            let targets = &scene.reference.future_targets[i];
            if let Some(primary) = targets.first() {
                let y = layout.future;
                self.rounded(
                    target,
                    rect(x + 14., y, 214., 44.),
                    5.,
                    0x112331,
                    Some(0x2a4054),
                );
                self.fill(target, rect(x + 14., y + 9., 2., 26.), 0x95b9d6);
                self.text(
                    scene,
                    target,
                    "后续留意",
                    7,
                    rect(x + 24., y + 4., 194., 16.),
                    0x95b9d6,
                );
                self.route_icon(target, &primary.icon, x + 24., y + 22., 18.);
                self.text(
                    scene,
                    target,
                    &primary.name,
                    9,
                    rect(x + 48., y + 21., 170., 19.),
                    TEXT,
                );
                let (items, height) = scene.future_secondary_layout(i);
                if height > 0. {
                    let y = y + 52.;
                    self.rounded(
                        target,
                        rect(x + 14., y, 214., height),
                        5.,
                        0x0e1e2b,
                        Some(0x2a4054),
                    );
                    for item in items {
                        let route = &targets[item.index];
                        let left = x + 24. + item.x;
                        let top = y + item.y;
                        if item.separator {
                            self.text(
                                scene,
                                target,
                                "|",
                                7,
                                rect(left - 8., top + 5., 6., 18.),
                                QUIET,
                            );
                        }
                        self.route_icon(target, &route.icon, left, top + 7., 14.);
                        self.text(
                            scene,
                            target,
                            &route.name,
                            13,
                            rect(left + 18., top + 5., item.width - 18., 18.),
                            MUTED,
                        );
                    }
                }
            }
            if let (Some(y), Some(notice)) = (layout.notice, &scene.reference.mechanisms[i]) {
                self.rounded(target, rect(x + 14., y, 214., 36.), 4., 0x30291f, None);
                self.text(
                    scene,
                    target,
                    &notice.summary,
                    6,
                    rect(x + 23., y + 3., 196., 31.),
                    0xd2b683,
                );
            }
            if let (Some(y), Some(pivot)) = (layout.pivot, &scene.reference.build_pivots[i]) {
                self.rounded(target, rect(x + 14., y, 214., 24.), 4., 0x1d1a10, Some(0x524528));
                self.text(
                    scene,
                    target,
                    pivot,
                    13,
                    rect(x + 22., y + 4., 198., 17.),
                    GOLD,
                );
            }
        }
        if !scene.reference.footer.is_empty() {
            self.text(
                scene,
                target,
                &scene.reference.footer,
                7,
                rect(14., card_bottom + 8., right - 28., 17.),
                QUIET,
            );
        }
        if let Some(index) = scene.selected {
            let detail_offset = scene.detail_offset();
            self.fill(target, rect(9., 173. + detail_offset, 742., 198.), PANEL);
            self.text(
                scene,
                target,
                &scene.cards[index].title,
                1,
                rect(20., 183. + detail_offset, 500., 24.),
                GOLD,
            );
            self.text(
                scene,
                target,
                if scene.max_scroll > 0. {
                    "滚轮阅读 · 再点卡片收起"
                } else {
                    "再点卡片收起"
                },
                0,
                rect(530., 185. + detail_offset, 210., 20.),
                MUTED,
            );
            target.PushAxisAlignedClip(
                &rect(20., 214. + detail_offset, 720., 136.),
                D2D1_ANTIALIAS_MODE_ALIASED,
            );
            if let Some(layout) = &scene.detail {
                self.brush.SetColor(&color(TEXT));
                target.DrawTextLayout(
                    windows_numerics::Vector2 {
                        X: 20.,
                        Y: 214. + detail_offset - scene.scroll,
                    },
                    layout,
                    &self.brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
            }
            target.PopAxisAlignedClip();
            if scene.max_scroll > 0. {
                self.text(
                    scene,
                    target,
                    "上移",
                    0,
                    rect(619., 352. + detail_offset, 50., 20.),
                    if scene.scroll > 0. { GOLD } else { MUTED },
                );
                self.text(
                    scene,
                    target,
                    "下移",
                    0,
                    rect(689., 352. + detail_offset, 50., 20.),
                    if scene.scroll < scene.max_scroll {
                        GOLD
                    } else {
                        MUTED
                    },
                );
                self.fill(target, rect(741., 214. + detail_offset, 3., 136.), 0x24343e);
                self.fill(
                    target,
                    rect(
                        741.,
                        214. + detail_offset + scene.scroll / scene.max_scroll * 108.,
                        3.,
                        28.,
                    ),
                    GOLD,
                );
            }
        }
        target.EndDraw(None, None)
    }
}
struct Native {
    corners: Option<crate::window_style::Corners>,
    scene: Scene,
    target: Option<ID2D1HwndRenderTarget>,
    surface: Option<Surface>,
    backend: &'static str,
    paints: u32,
    error: bool,
    managed: bool,
    dismissed: bool,
    deadline: Option<Instant>,
    position_dirty: bool,
    recover: bool,
}
impl Native {
    fn new() -> std::result::Result<Self, Box<dyn std::error::Error>> {
        Ok(Self {
            scene: Scene::new()?,
            corners: None,
            target: None,
            surface: None,
            backend: "uninitialized",
            paints: 0,
            error: false,
            managed: false,
            dismissed: false,
            deadline: None,
            position_dirty: false,
            recover: false,
        })
    }
    unsafe fn draw(&mut self, hwnd: HWND) -> Result<()> {
        match self.draw_once(hwnd) {
            Err(error) if error.code() == D2DERR_RECREATE_TARGET => self.draw_once(hwnd),
            result => result,
        }
    }
    unsafe fn draw_once(&mut self, hwnd: HWND) -> Result<()> {
        if self.target.is_none() {
            let mut bounds = RECT::default();
            GetClientRect(hwnd, &mut bounds)?;
            let dpi = GetDpiForWindow(hwnd) as f32;
            let hp = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: D2D_SIZE_U {
                    width: (bounds.right - bounds.left).max(1) as u32,
                    height: (bounds.bottom - bounds.top).max(1) as u32,
                },
                presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
            };
            let (target, backend) = match self
                .scene
                .factory
                .CreateHwndRenderTarget(&properties(D2D1_RENDER_TARGET_TYPE_HARDWARE, dpi), &hp)
            {
                Ok(target) => (target, "hardware_requested_and_created"),
                Err(_) => (
                    self.scene.factory.CreateHwndRenderTarget(
                        &properties(D2D1_RENDER_TARGET_TYPE_SOFTWARE, dpi),
                        &hp,
                    )?,
                    "software_fallback",
                ),
            };
            self.surface = Some(Surface::new(&self.scene, &target)?);
            self.target = Some(target);
            self.backend = backend;
        }
        // Artwork/reference refresh may have discarded only the device resources.
        if self.surface.is_none() {
            self.surface = Some(Surface::new(&self.scene, self.target.as_ref().unwrap())?);
        }
        let result =
            self.surface
                .as_ref()
                .unwrap()
                .draw(&self.scene, self.target.as_ref().unwrap(), false);
        if let Err(ref error) = result {
            if error.code() == D2DERR_RECREATE_TARGET {
                self.surface = None;
                self.target = None;
            }
        }
        result
    }
}
unsafe fn logical_point(hwnd: HWND, lp: LPARAM, width: u32) -> (f32, f32) {
    let mut bounds = RECT::default();
    let _ = GetClientRect(hwnd, &mut bounds);
    let scale = (bounds.right - bounds.left).max(1) as f32 / width as f32;
    (
        ((lp.0 & 0xffff) as u16 as i16) as f32 / scale,
        (((lp.0 >> 16) & 0xffff) as u16 as i16) as f32 / scale,
    )
}
unsafe fn size_to_content(hwnd: HWND, scene: &Scene, expanded: bool) {
    let width = scene.width();
    let mut r = RECT::default();
    if GetWindowRect(hwnd, &mut r).is_err() {
        return;
    }
    let mut monitor = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !GetMonitorInfoW(
        MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
        &mut monitor,
    )
    .as_bool()
    {
        return;
    }
    let area = monitor.rcWork;
    let height = scene.base_height() + if expanded { DETAIL_HEIGHT } else { 0 };
    let scale = (GetDpiForWindow(hwnd).max(96) as f32 / 96.)
        .min((area.right - area.left).max(1) as f32 / width as f32)
        .min((area.bottom - area.top).max(1) as f32 / height as f32);
    let w = (width as f32 * scale).floor().max(1.) as i32;
    let h = (height as f32 * scale).floor().max(1.) as i32;
    // Preserve horizontal center when switching between 3-card and 4-card layouts.
    let prev_w = (r.right - r.left).max(1);
    let left = if (prev_w - w).abs() > 16 {
        r.left + (prev_w - w) / 2
    } else {
        r.left
    };
    let _ = SetWindowPos(
        hwnd,
        None,
        left.clamp(area.left, area.right - w),
        r.top.clamp(area.top, area.bottom - h),
        w,
        h,
        SWP_NOACTIVATE | SWP_NOZORDER,
    );
    let _ = InvalidateRect(Some(hwnd), None, false);
}
unsafe fn handle_click(hwnd: HWND, state: &mut Native, x: f32, y: f32) {
    if x >= state.scene.close_start() && x <= state.scene.width() as f32 && y < 30. {
        if state.managed {
            state.dismissed = true;
            let _ = ShowWindow(hwnd, SW_HIDE);
        } else {
            let _ = DestroyWindow(hwnd);
        }
    } else if state.scene.selected.is_some()
        && (350. + state.scene.detail_offset()..373. + state.scene.detail_offset()).contains(&y)
        && (609. ..749.).contains(&x)
    {
        let delta = if x < 679. { -100. } else { 100. };
        state.scene.scroll = (state.scene.scroll + delta).clamp(0., state.scene.max_scroll);
        let _ = InvalidateRect(Some(hwnd), None, false);
    } else if (34. ..state.scene.card_bottom()).contains(&y) {
        let index = ((x - 9.) / 250.).floor() as isize;
        if x >= 9.
            && (0..state.scene.cards.len() as isize).contains(&index)
            && x < 9. + index as f32 * 250. + 242.
        {
            let selected = if state.scene.selected == Some(index as usize) {
                None
            } else {
                Some(index as usize)
            };
            if state.scene.select(selected).is_err() {
                state.error = true;
            }
            let expanded = state.scene.selected.is_some();
            size_to_content(hwnd, &state.scene, expanded);
        }
    }
}
unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        let create = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
    }
    let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Native;
    if pointer.is_null() {
        return DefWindowProcW(hwnd, message, wp, lp);
    }
    let state = &mut *pointer;
    match message {
        WM_NCHITTEST => {
            let mut bounds = RECT::default();
            let _ = GetWindowRect(hwnd, &mut bounds);
            let scale = (bounds.right - bounds.left).max(1) as f32 / state.scene.width() as f32;
            let x = (((lp.0 & 0xffff) as u16 as i16) as i32 - bounds.left) as f32 / scale;
            let y = ((((lp.0 >> 16) & 0xffff) as u16 as i16) as i32 - bounds.top) as f32 / scale;
            return LRESULT(if (0. ..state.scene.close_start()).contains(&x)
                && (0. ..30.).contains(&y)
            {
                HTCAPTION as isize
            } else if !state.scene.interactive
                && !(x >= state.scene.close_start()
                    && x <= state.scene.width() as f32
                    && y < 30.)
            {
                HTTRANSPARENT as isize
            } else {
                HTCLIENT as isize
            });
        }
        WM_EXITSIZEMOVE => {
            state.position_dirty = true;
            let expanded = state.scene.selected.is_some();
            size_to_content(hwnd, &state.scene, expanded);
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            state.surface = None;
            state.target = None;
            let _ = InvalidateRect(Some(hwnd), None, false);
            state.recover = true;
            LRESULT(0)
        }
        WM_MOUSEWHEEL if state.scene.interactive => {
            if state.scene.selected.is_some() {
                let steps = ((wp.0 >> 16) as u16 as i16) as f32 / 120.;
                state.scene.scroll =
                    (state.scene.scroll - steps * 42.).clamp(0., state.scene.max_scroll);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == 73 => {
            if state.deadline.is_some_and(|t| Instant::now() >= t) {
                KillTimer(Some(hwnd), 73).ok();
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_CLOSE if state.managed => {
            state.dismissed = true;
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            BeginPaint(hwnd, &mut paint);
            state.paints += 1;
            if state.draw(hwnd).is_err() {
                state.error = true;
            }
            let _ = EndPaint(hwnd, &paint);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let area = &*(lp.0 as *const RECT);
            state.surface = None;
            state.target = None;
            state.position_dirty = true;
            let expanded = state.scene.selected.is_some();
            let _ = SetWindowPos(
                hwnd,
                None,
                area.left,
                area.top,
                area.right - area.left,
                area.bottom - area.top,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
            size_to_content(hwnd, &state.scene, expanded);
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_SIZE => {
            if let Some(style) = &mut state.corners {
                style.resize(hwnd.0);
            }
            if let Some(target) = &state.target {
                if target
                    .Resize(&D2D_SIZE_U {
                        width: (lp.0 as u32 & 0xffff).max(1),
                        height: ((lp.0 as u32 >> 16) & 0xffff).max(1),
                    })
                    .is_err()
                {
                    state.surface = None;
                    state.target = None;
                }
            }
            // Resize discards the render target contents, even when the frame is unchanged.
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = logical_point(hwnd, lp, state.scene.width());
            if state.scene.interactive
                || (x >= state.scene.close_start() && x <= state.scene.width() as f32 && y < 30.)
            {
                handle_click(hwnd, state, x, y);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DefWindowProcW(hwnd, message, wp, lp)
        }
        _ => DefWindowProcW(hwnd, message, wp, lp),
    }
}
struct OwnWindow {
    hwnd: HWND,
    state: Box<Native>,
    _dpi: ThreadDpi,
    memory: fuze_worker_host::window_memory::Memory,
}
struct ThreadDpi(DPI_AWARENESS_CONTEXT);
impl Drop for ThreadDpi {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                SetThreadDpiAwarenessContext(self.0);
            }
        }
    }
}
impl OwnWindow {
    fn new(offline: bool) -> std::result::Result<Self, Box<dyn std::error::Error>> {
        unsafe {
            let mut state = Box::new(Native::new()?);
            let dpi = ThreadDpi(SetThreadDpiAwarenessContext(
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            ));
            let instance = GetModuleHandleW(None)?;
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: instance.into(),
                lpszClassName: w!("FuzeIsolatedD2DProbe"),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            });
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                w!("FuzeIsolatedD2DProbe"),
                if offline {
                    w!("符择 · 离线三卡预览")
                } else {
                    w!("符择 · 海克斯推荐")
                },
                WS_POPUP,
                40,
                40,
                WIDTH as i32,
                HEIGHT as i32,
                None,
                None,
                Some(instance.into()),
                Some((&mut *state as *mut Native).cast()),
            )?;
            let window = Self {
                hwnd,
                state,
                _dpi: dpi,
                memory: fuze_worker_host::window_memory::Memory::new("direct-cards", offline),
            };
            // This is our own non-activating overlay HWND, never a game window.
            let mut window = window;
            if !offline {
                window.state.scene.interactive = false;
                // Our recommendation must not be read back as game title text when dragged
                // over a card. Never applies display affinity to the game or another process.
                let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            }
            window.state.corners = Some(crate::window_style::Corners::new(hwnd.0, true));
            let scale = GetDpiForWindow(hwnd) as f32 / 96.;
            let win_w = (WIDTH as f32 * scale) as i32;
            let win_h = (window.state.scene.base_height() as f32 * scale) as i32;
            // Default placement: horizontally centered directly above the in-game augment cards
            // using the centered 16:9 viewport (supports 16:9, 21:9, 16:10). User drag overrides via memory.restore().
            let (default_x, default_y) = {
                let mut monitor = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(
                    MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY),
                    &mut monitor,
                )
                .as_bool()
                {
                    let mon_w = (monitor.rcMonitor.right - monitor.rcMonitor.left).max(1) as u32;
                    let mon_h = (monitor.rcMonitor.bottom - monitor.rcMonitor.top).max(1) as u32;
                    let (origin_x, ui_w, ui_h) = fuze_contract::titles::ui_viewport(mon_w, mon_h);
                    let origin_y = (f64::from(mon_h) - ui_h) / 2.;
                    let cx = monitor.rcMonitor.left as f64 + origin_x + ui_w / 2.;
                    let x = (cx - win_w as f64 / 2.).round() as i32;
                    let y = (monitor.rcMonitor.top as f64 + origin_y + ui_h * 0.015).round() as i32;
                    (
                        x.clamp(monitor.rcWork.left, (monitor.rcWork.right - win_w).max(monitor.rcWork.left)),
                        y.clamp(monitor.rcWork.top, (monitor.rcWork.bottom - win_h).max(monitor.rcWork.top)),
                    )
                } else {
                    (40, 40)
                }
            };
            SetWindowPos(
                hwnd,
                None,
                default_x,
                default_y,
                win_w,
                win_h,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )?;
            window.memory.restore(hwnd.0);
            size_to_content(hwnd, &window.state.scene, false);
            Ok(window)
        }
    }
}
impl Drop for OwnWindow {
    fn drop(&mut self) {
        unsafe {
            if IsWindow(Some(self.hwnd)).as_bool() {
                self.memory.remember_fixed(
                    self.hwnd.0,
                    self.state.scene.width(),
                    self.state.scene.base_height(),
                );
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}
/// Owned by the Slint event thread. Input frames have already passed capture/classification retention.
pub struct HostOverlay {
    offline: bool,
    window: OwnWindow,
    _com: Com,
    frame: Option<std::sync::Arc<Frame>>,
    last_accepted: Option<std::sync::Arc<Frame>>,
    gate: Option<fuze_contract::ContextGate>,
    context: u64,
    generation: u64,
    selection_cycle: u64,
    dataset: String,
    ids: CardSlots<Option<u32>>,
    revisions: u64,
    preview_mode: bool,
    download: bool,
    art: Option<ArtService>,
    art_request: Option<ArtRequest>,
    art_reply: ArtReply,
    art_retry: Instant,
}
impl HostOverlay {
    /// Evidence must follow the frame accepted by the UI context gate, including
    /// supplementary data. A rejected incoming frame must not update advice.
    pub fn accepted_frame(&self) -> Option<std::sync::Arc<Frame>> {
        self.frame.clone()
    }
    pub fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.window.hwnd).as_bool() }
    }
    pub fn reference(
        &mut self,
        view: std::sync::Arc<crate::stage_cards::Comparison>,
    ) -> Result<()> {
        let scene = &mut self.window.state.scene;
        if scene.cards.layout() != view.decisions.layout()
            || std::sync::Arc::ptr_eq(&scene.reference, &view)
            || *scene.reference == *view
        {
            return Ok(());
        }
        let previous_height = scene.base_height();
        scene.reference = view;
        for route in scene.reference.future_targets.iter().flatten() {
            if !route.icon.is_empty() && !scene.image_cache.contains_key(&route.icon) {
                if let Some(image) = crate::public_art::bytes(&route.icon)
                    .and_then(|bytes| image::load_from_memory(bytes).ok())
                {
                    if scene.image_cache.len() >= 128 {
                        scene.image_cache.clear();
                    }
                    scene
                        .image_cache
                        .insert(route.icon.clone(), image.into_rgba8());
                }
            }
        }
        scene.select(scene.selected)?;
        if let Some(target) = &self.window.state.target {
            unsafe {
                if let Some(surface) = self.window.state.surface.as_mut() {
                    surface.sync(&self.window.state.scene, target)?;
                } else {
                    self.window.state.surface =
                        Some(Surface::new(&self.window.state.scene, target)?);
                }
            }
        }
        self.revisions += 1;
        unsafe {
            if previous_height != self.window.state.scene.base_height() {
                size_to_content(
                    self.window.hwnd,
                    &self.window.state.scene,
                    self.window.state.scene.selected.is_some(),
                );
            }
            let _ = InvalidateRect(Some(self.window.hwnd), None, false);
        }
        self.request_art();
        Ok(())
    }
    pub fn new(offline: bool) -> std::result::Result<Self, Box<dyn std::error::Error>> {
        let com = Com::new()?;
        let mut window = OwnWindow::new(offline)?;
        window.state.managed = true;
        Ok(Self {
            offline,
            window,
            _com: com,
            frame: None,
            last_accepted: None,
            gate: None,
            context: 0,
            generation: 0,
            selection_cycle: 0,
            dataset: String::new(),
            ids: Default::default(),
            revisions: 0,
            preview_mode: false,
            download: false,
            art: None,
            art_request: None,
            art_reply: ArtReply::default(),
            art_retry: Instant::now(),
        })
    }
    /// Called by the existing UI tick even if host data is unchanged. No per-tick file IO.
    pub fn placement(&mut self) -> bool {
        // Existing UI tick also consumes artwork completions when OCR/model data is unchanged.
        // No file/network/decode work here, and no extra timer or window activation.
        if self.poll_art().is_err() {
            return false;
        }
        unsafe {
            if self.window.state.recover {
                self.window.state.recover = false;
                size_to_content(
                    self.window.hwnd,
                    &self.window.state.scene,
                    self.window.state.scene.selected.is_some(),
                );
                self.window.state.position_dirty = true;
            }
            if self.window.state.position_dirty {
                self.window.state.position_dirty = false;
                self.window.memory.remember_fixed(
                    self.window.hwnd.0,
                    self.window.state.scene.width(),
                    self.window.state.scene.base_height(),
                );
            }
        }
        !self.window.memory.failed()
    }
    pub fn update(
        &mut self,
        frame: Option<std::sync::Arc<Frame>>,
        visible: bool,
    ) -> std::result::Result<bool, Box<dyn std::error::Error>> {
        let Some(frame) = frame else {
            if self.frame.is_none() {
                return Ok(true);
            }
            self.frame = None;
            self.art = None;
            self.art_request = None;
            self.art_reply = ArtReply::default();
            self.ids = Default::default();
            self.window.state.scene.select(None)?;
            unsafe {
                size_to_content(self.window.hwnd, &self.window.state.scene, false);
                KillTimer(Some(self.window.hwnd), 73).ok();
                let _ = ShowWindow(self.window.hwnd, SW_HIDE);
            }
            return Ok(true);
        };
        let previous_width = self.window.state.scene.width();
        let previous_height = self.window.state.scene.base_height();
        let same = self.last_accepted.as_deref() == Some(&frame);
        if same && self.frame.is_some() {
            let should_show = visible
                && !self.window.state.dismissed
                && !frame.deadline.is_some_and(|t| Instant::now() >= t);
            if unsafe { IsWindowVisible(self.window.hwnd).as_bool() } == should_show {
                return Ok(true);
            }
        }
        if !same {
            if frame.context < self.context
                || (frame.context == self.context
                    && (frame.snapshot.generation < self.generation
                        || frame.snapshot.dataset_version != self.dataset))
            {
                return Ok(false);
            }
            if frame.context > self.context
                || frame.snapshot.generation > self.generation
                || self.gate.is_none()
            {
                let mut gate = fuze_contract::ContextGate::new(
                    frame.snapshot.generation,
                    frame.snapshot.dataset_version.clone(),
                );
                if !gate.accept(&frame.snapshot) {
                    return Ok(false);
                }
                self.gate = Some(gate);
                self.context = frame.context;
                self.generation = frame.snapshot.generation;
                if self.dataset != frame.snapshot.dataset_version {
                    self.window.state.scene.image_cache.clear();
                    self.window.state.scene.icon_urls.clear();
                }
                self.dataset = frame.snapshot.dataset_version.clone();
                self.window.state.dismissed = false;
                self.window.state.scene.reference = std::sync::Arc::new(
                    crate::stage_cards::Comparison::for_layout(frame.snapshot.slots.layout()),
                );
                self.window.state.scene.select(None)?;
            } else if !self.gate.as_mut().unwrap().accept(&frame.snapshot) {
                return Ok(false);
            }
        }
        if self.selection_cycle != frame.selection_cycle {
            self.selection_cycle = frame.selection_cycle;
            self.window.state.dismissed = false;
        }
        if !same || self.frame.is_none() {
            let cards = frame_cards(&frame);
            let ids = cards.each_ref().map(|c| c.id);
            if ids != self.ids {
                // A reroll or partial OCR result is still the same selection window.
                // Only a confirmed closure/new context can undo the user's dismissal.
                self.ids = ids;
                self.window.state.scene.reference = std::sync::Arc::new(
                    crate::stage_cards::Comparison::for_layout(frame.snapshot.slots.layout()),
                );
                self.window.state.scene.select(None)?;
            }
            let skill_choice = frame
                .snapshot
                .slots
                .iter()
                .any(fuze_contract::skill_choice::is_slot);
            let caption = if skill_choice && frame.retained {
                "五杀摇滚 · 技能强化 · 暂留上次结果"
            } else if skill_choice {
                "五杀摇滚 · 技能强化"
            } else if self.preview_mode {
                "公开数据样例"
            } else if frame.retained {
                "刷新或遮挡中 · 暂留上次结果"
            } else if frame
                .cards
                .iter()
                .flatten()
                .any(|a| a.provenance.contains("腾讯101推荐"))
            {
                "腾讯101参考"
            } else {
                ""
            }
            .to_string();
            let scene = &mut self.window.state.scene;
            if cards != scene.cards || caption != scene.caption {
                scene.icons = cards
                    .iter()
                    .map(|card| {
                        if let Some(image) = scene.image_cache.get(&card.icon) {
                            return image.clone();
                        }
                        let image = crate::public_art::bytes(&card.icon)
                            .and_then(|b| image::load_from_memory(b).ok())
                            .map(|i| i.into_rgba8())
                            .unwrap_or_else(|| image::RgbaImage::new(1, 1));
                        if scene.image_cache.len() >= 128 {
                            scene.image_cache.clear();
                        }
                        // A missing icon is not a successful cached image. A late download
                        // must replace the placeholder even when the recognized card stays the same.
                        if image.width() > 1 {
                            scene.image_cache.insert(card.icon.clone(), image.clone());
                        }
                        image
                    })
                    .collect();
                scene.icon_urls.extend(cards.iter().filter_map(|c| {
                    c.id.filter(|_| !c.icon.is_empty())
                        .map(|id| (id, c.icon.clone()))
                }));
                scene.cards = cards;
                scene.caption = caption;
                scene.select(scene.selected)?;
                // Existing target & cached route textures survive data changes; sync incrementally.
                if let Some(target) = &self.window.state.target {
                    unsafe {
                        if let Some(surface) = self.window.state.surface.as_mut() {
                            surface.sync(&self.window.state.scene, target)?;
                        } else {
                            self.window.state.surface =
                                Some(Surface::new(&self.window.state.scene, target)?);
                        }
                    }
                }
                self.revisions += 1;
                unsafe {
                    let _ = InvalidateRect(Some(self.window.hwnd), None, false);
                }
            }
        }
        self.window.state.deadline = frame.deadline;
        let expired = frame.deadline.is_some_and(|t| Instant::now() >= t);
        unsafe {
            if previous_width != self.window.state.scene.width()
                || previous_height != self.window.state.scene.base_height()
            {
                size_to_content(
                    self.window.hwnd,
                    &self.window.state.scene,
                    self.window.state.scene.selected.is_some(),
                );
            }
            KillTimer(Some(self.window.hwnd), 73).ok();
            let mut show = visible && !expired && !self.window.state.dismissed;
            if show {
                if let Some(deadline) = frame.deadline {
                    let ms = deadline
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .saturating_add(1)
                        .clamp(1, 2500) as u32;
                    if SetTimer(Some(self.window.hwnd), 73, ms, None) == 0 {
                        show = false;
                    }
                }
            }
            // SW_SHOWNOACTIVATE is mandatory, including repeat shows and preference changes.
            if IsWindowVisible(self.window.hwnd).as_bool() != show {
                let _ = ShowWindow(
                    self.window.hwnd,
                    if show { SW_SHOWNOACTIVATE } else { SW_HIDE },
                );
                if show {
                    let _ = InvalidateRect(Some(self.window.hwnd), None, false);
                }
            }
        }
        self.last_accepted = Some(frame.clone());
        self.frame = Some(frame);
        self.request_art();
        Ok(true)
    }
    pub fn options(&mut self, download: bool) {
        if self.download != download {
            self.download = download;
            self.request_art();
        }
    }
    fn request_art(&mut self) {
        let scene = &self.window.state.scene;
        let mut urls: Vec<_> = scene
            .cards
            .iter()
            .filter(|c| {
                c.id.is_some() && !c.icon.is_empty() && !scene.image_cache.contains_key(&c.icon)
            })
            .map(|c| c.icon.clone())
            .collect();
        for id in scene.reference.combos.iter().flat_map(|c| &c.ids) {
            if let Some(url) = scene
                .icon_urls
                .get(id)
                .filter(|url| !scene.image_cache.contains_key(*url))
            {
                if !urls.contains(url) {
                    urls.push(url.clone());
                }
            }
        }
        for route in scene.reference.future_targets.iter().flatten() {
            if !route.icon.is_empty()
                && !scene.image_cache.contains_key(&route.icon)
                && !urls.contains(&route.icon)
            {
                urls.push(route.icon.clone());
            }
        }
        if self.frame.is_none() || urls.is_empty() {
            self.art = None;
            self.art_request = None;
            self.art_reply = ArtReply::default();
            return;
        }
        let request = ArtRequest {
            presentation: Some(std::sync::Arc::new(Default::default())),
            version: self.dataset.clone(),
            id: 0,
            icons: urls,
            download: self.download && !self.offline,
        };
        if self.art_request.as_ref() == Some(&request) {
            return;
        }
        if self.art.is_none() {
            self.art = ArtService::new(vec![], self.offline).ok();
        }
        if let Some(service) = &self.art {
            service.request(Some(request.clone()));
            self.art_request = Some(request);
            self.art_reply = ArtReply::default();
            self.art_retry = Instant::now() + std::time::Duration::from_secs(60);
        }
    }
    fn poll_art(&mut self) -> Result<()> {
        let Some(service) = &self.art else {
            return Ok(());
        };
        let reply = service
            .changed(&self.art_reply)
            .filter(|r| r.key == self.art_request);
        let mut changed = false;
        if let Some(reply) = reply {
            let scene = &mut self.window.state.scene;
            for (url, pic) in &reply.icons {
                if !scene.image_cache.contains_key(url) {
                    let mut rgba = pic.bgra.clone();
                    for pixel in rgba.chunks_exact_mut(4) {
                        pixel.swap(0, 2);
                    }
                    if let Some(image) = image::RgbaImage::from_raw(48, 48, rgba) {
                        if scene.image_cache.len() >= 128 {
                            scene.image_cache.clear();
                        }
                        scene.image_cache.insert(url.clone(), image);
                        changed = true;
                    }
                }
            }
            for (i, card) in scene.cards.iter().enumerate() {
                if let Some(image) = scene.image_cache.get(&card.icon) {
                    // Several augments can share one asset. Fill every card position,
                    // even when an earlier position decoded this URL in the same reply.
                    if scene.icons[i].width() <= 1 {
                        scene.icons[i] = image.clone();
                        changed = true;
                    }
                }
            }
            self.art_reply = reply;
        }
        if changed {
            if let Some(target) = &self.window.state.target {
                unsafe {
                    if let Some(surface) = self.window.state.surface.as_mut() {
                        surface.sync(&self.window.state.scene, target)?;
                    } else {
                        self.window.state.surface =
                            Some(Surface::new(&self.window.state.scene, target)?);
                    }
                }
            }
            self.revisions += 1;
            unsafe {
                let _ = InvalidateRect(Some(self.window.hwnd), None, false);
            }
        }
        if Instant::now() >= self.art_retry {
            // Bounded retry after a transient CDN failure. No per-frame request loop.
            service.request(None);
            service.request(self.art_request.clone());
            self.art_reply = ArtReply::default();
            self.art_retry = Instant::now() + std::time::Duration::from_secs(60);
        }
        if changed {
            self.request_art();
        }
        Ok(())
    }
    pub fn dismiss(&mut self) {
        self.window.state.dismissed = true;
        unsafe {
            let _ = ShowWindow(self.window.hwnd, SW_HIDE);
        }
    }
    pub fn preview(
        &mut self,
        frame: std::sync::Arc<Frame>,
        visible: bool,
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        if !self.offline {
            return Err("preview-isolation".into());
        }
        self.preview_mode = true;
        self.update(Some(frame), visible)?;
        Ok(())
    }
    pub fn ids(&self) -> CardSlots<Option<u32>> {
        self.ids
    }
    pub fn revisions(&self) -> u64 {
        self.revisions
    }
    pub fn hidden(&self) -> bool {
        unsafe { !IsWindowVisible(self.window.hwnd).as_bool() }
    }
    pub fn dismissed(&self) -> bool {
        self.window.state.dismissed
    }
    fn pixels(&self) -> std::result::Result<image::RgbaImage, Box<dyn std::error::Error>> {
        self.pixels_at_height(
            self.window.state.scene.base_height()
                + if self.window.state.scene.selected.is_some() {
                    DETAIL_HEIGHT
                } else {
                    0
                },
        )
    }
    fn pixels_at_height(
        &self,
        height: u32,
    ) -> std::result::Result<image::RgbaImage, Box<dyn std::error::Error>> {
        let width = self.window.state.scene.width();
        unsafe {
            let imaging: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let bitmap = imaging.CreateBitmap(
                width,
                height,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnLoad,
            )?;
            let mut props = properties(D2D1_RENDER_TARGET_TYPE_SOFTWARE, 96.);
            props.pixelFormat.alphaMode = D2D1_ALPHA_MODE_PREMULTIPLIED;
            let target = self
                .window
                .state
                .scene
                .factory
                .CreateWicBitmapRenderTarget(&bitmap, &props)?;
            let surface = Surface::new(&self.window.state.scene, &target)?;
            surface.draw(&self.window.state.scene, &target, false)?;
            let mut pixels = vec![0u8; (width * height * 4) as usize];
            bitmap.CopyPixels(std::ptr::null(), width * 4, &mut pixels)?;
            for pixel in pixels.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
            image::RgbaImage::from_raw(width, height, pixels)
                .ok_or_else(|| "overlay-review-image-size".into())
        }
    }
    pub fn render(&self, path: &Path) -> std::result::Result<(), Box<dyn std::error::Error>> {
        self.pixels()?.save(path)?;
        Ok(())
    }
    /// Synthetic hidden-window review; no input messages or production position storage.
    pub fn review_reference(
        &mut self,
        output: &Path,
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        if !self.offline || !self.hidden() {
            return Err("stage-review-isolation".into());
        }
        let cards = self.window.state.scene.cards.clone();
        let ids = self.ids;
        let mut source = reference_fixture(ids);
        if let &[Some(a), Some(b), Some(c)] = &*ids {
            if a != b && a != c && b != c {
                source.combinations = Some(vec![
                    fuze_worker_host::stage_reference::Combination {
                        ids: vec![a, b],
                        win: 0.62,
                        samples: 1000,
                    },
                    fuze_worker_host::stage_reference::Combination {
                        ids: vec![a, c],
                        win: 0.61,
                        samples: 900,
                    },
                ]);
            }
        }
        let view = std::sync::Arc::new(reference_view_fixture_with_source(&cards, Some(source)));
        self.reference(view.clone())?;
        let revisions = self.revisions;
        self.reference(view)?;
        if cards != self.window.state.scene.cards
            || ids != self.ids
            || revisions != self.revisions
            || !self.hidden()
        {
            return Err("stage-reference-changed-recommendation-or-repainted".into());
        }
        let interactive = self.window.state.scene.interactive;
        self.window.state.scene.interactive = false;
        let result = (|| {
            // Exercise the production event gate on our hidden window, not handle_click().
            // This dispatches only to our own HWND; it sends no system or game input.
            unsafe {
                SendMessageW(
                    self.window.hwnd,
                    WM_LBUTTONUP,
                    None,
                    Some(LPARAM(100 | (196 << 16))),
                );
            }
            if self.window.state.scene.selected.is_some() {
                return Err("passive-stage-reference-opened-details".into());
            }
            review_visible_reference_layout(&self.window.state.scene)?;
            let shown = self.pixels()?;
            let reference = self.window.state.scene.reference.clone();
            let layouts =
                std::array::from_fn::<_, 3, _>(|i| self.window.state.scene.card_layout(i));
            let card_bottom = self.window.state.scene.card_bottom();
            let has_footer = !reference.footer.is_empty();
            let mut contrasting = (*reference).clone();
            for history in contrasting.history.iter_mut() {
                if let Some(rate) = &mut history.rate {
                    rate.value = if rate.value == 0. { 1. } else { 0. };
                }
            }
            for route in contrasting.routes.iter_mut().flatten() {
                route.partners = "绘制对照伙伴".into();
                if let Some(rate) = &mut route.rate {
                    rate.value = if rate.value == 0. { 1. } else { 0. };
                }
            }
            for target in contrasting
                .future_targets
                .iter_mut()
                .filter_map(|targets| targets.first_mut())
            {
                target.name = "绘制对照伙伴".into();
            }
            if has_footer {
                contrasting.footer = "离线绘制对照".into();
            }
            self.window.state.scene.reference = std::sync::Arc::new(contrasting);
            // Change only visible content. Module presence, layout and card
            // backgrounds stay identical, so resizing cannot satisfy the check.
            if self.window.state.scene.base_height() != shown.height()
                || (0..3)
                    .any(|i| self.window.state.scene.card_layout(i).bottom != layouts[i].bottom)
            {
                return Err("reference-content-comparison-changed-layout".into());
            }
            let contrasted = self.pixels_at_height(shown.height());
            self.window.state.scene.reference = reference.clone();
            let contrasted = contrasted?;
            let changed = |x: u32, y: u32, width: u32, height: u32| {
                (y..y + height).any(|y| {
                    (x..x + width).any(|x| shown.get_pixel(x, y) != contrasted.get_pixel(x, y))
                })
            };
            for (index, card) in cards.iter().enumerate() {
                if card
                    .id
                    .is_none_or(|id| fuze_contract::skill_choice::get(id).is_some())
                {
                    continue;
                }
                let x = 23 + index as u32 * 250;
                if let Some(y) = layouts[index].history {
                    if !changed(x, y as u32 + 16, 112, 40) {
                        return Err("passive-history-reference-not-painted".into());
                    }
                }
                for row in 0..reference.routes[index]
                    .iter()
                    .filter(|r| r.kind != crate::stage_cards::RouteKind::Future)
                    .take(2)
                    .count()
                {
                    if !changed(
                        x + 10,
                        layouts[index].routes as u32 + row as u32 * 52 + 21,
                        192,
                        19,
                    ) {
                        return Err("passive-route-reference-not-painted".into());
                    }
                }
                if !reference.future_targets[index].is_empty()
                    && !changed(x + 34, layouts[index].future as u32 + 21, 170, 19)
                {
                    return Err("passive-future-reference-not-painted".into());
                }
            }
            if has_footer && !changed(14, card_bottom as u32 + 8, 732, 17) {
                return Err("passive-reference-footer-not-painted".into());
            }
            shown.save(output.join("host-cards-four-stage-reference.png"))?;

            // The live adapter supplies meaningful stage directions from an
            // explicit synthetic comparison; raw four-column data is not drawn.
            let contrast =
                reference_view_fixture_with_source(&cards, Some(reference_contrast_fixture(ids)));
            let contrast_layouts = contrast.stage_contrast.clone();
            self.window.state.scene.reference = std::sync::Arc::new(contrast.clone());
            review_visible_reference_layout(&self.window.state.scene)?;
            let contrast_image = self.pixels()?;
            let positions =
                std::array::from_fn::<_, 3, _>(|i| self.window.state.scene.card_layout(i));
            let mut reversed = contrast;
            for stage in reversed.stage_contrast.iter_mut().flatten() {
                for direction in stage.orders.iter_mut().flatten() {
                    *direction = direction.reverse();
                }
            }
            self.window.state.scene.reference = std::sync::Arc::new(reversed);
            if self.window.state.scene.base_height() != contrast_image.height() {
                return Err("stage-direction-comparison-changed-layout".into());
            }
            let reversed = self.pixels_at_height(contrast_image.height())?;
            for (index, contrast) in contrast_layouts.iter().enumerate() {
                if contrast.is_none() {
                    continue;
                }
                let y = positions[index]
                    .stage
                    .ok_or("stage-reference-layout-missing")? as u32;
                let x = 100 + index as u32 * 250;
                if !(y + 6..y + 28).any(|y| {
                    (x..x + 124).any(|x| contrast_image.get_pixel(x, y) != reversed.get_pixel(x, y))
                }) {
                    return Err("passive-stage-directions-not-painted".into());
                }
            }
            contrast_image.save(output.join("host-cards-stage-contrast.png"))?;

            let mut missing = reference_view_fixture_with_source(&cards, None);
            if missing.stage_contrast.iter().any(Option::is_some)
                || missing.routes.iter().any(|routes| !routes.is_empty())
                || missing.stage_rates.iter().flatten().any(Option::is_some)
            {
                return Err("missing-reference-created-module".into());
            }
            self.window.state.scene.reference = std::sync::Arc::new(missing.clone());
            if (0..3).any(|i| self.window.state.scene.card_layout(i).stage.is_some()) {
                return Err("missing-reference-reserved-stage-space".into());
            }
            let missing_image = self.pixels()?;
            // Legacy diagnostics and absence messages remain available offline;
            // none may leak back into the passive production card.
            missing.source = "阶段未就绪 · 组合未就绪".into();
            missing.reasons =
                CardSlots::from_fn(Layout::Three, |_| "缺少统计，测试不应绘制".into());
            missing.stage_summary = CardSlots::from_fn(Layout::Three, |_| "阶段资料未就绪".into());
            missing.values =
                CardSlots::from_fn(Layout::Three, |_| std::array::from_fn(|_| "99.9%".into()));
            missing.samples =
                CardSlots::from_fn(Layout::Three, |_| std::array::from_fn(|_| "123456".into()));
            for history in missing.history.iter_mut() {
                history.interval = "约95%区间：样本量未提供".into();
            }
            self.window.state.scene.reference = std::sync::Arc::new(missing);
            if missing_image != self.pixels()? {
                return Err("missing-reference-placeholder-painted".into());
            }
            missing_image.save(output.join("host-cards-missing-reference.png"))?;
            self.window.state.scene.reference = reference;
            if cards != self.window.state.scene.cards || ids != self.ids || !self.hidden() {
                return Err("passive-stage-reference-changed-cards-or-visibility".into());
            }
            Ok(())
        })();
        self.window.state.scene.interactive = interactive;
        result
    }
    /// Synthetic hidden-window review; no input messages or production position storage.
    pub fn review_description(
        &mut self,
        output: &Path,
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        if !self.offline || !self.hidden() {
            return Err("review-isolation".into());
        }
        let original = self.window.state.scene.cards[0].description.clone();
        for index in 0..3 {
            unsafe {
                handle_click(
                    self.window.hwnd,
                    &mut self.window.state,
                    100. + index as f32 * 250.,
                    90.,
                );
            }
            if self.window.state.scene.selected != Some(index) {
                return Err("card-click-route".into());
            }
            unsafe {
                handle_click(
                    self.window.hwnd,
                    &mut self.window.state,
                    100. + index as f32 * 250.,
                    90.,
                );
            }
            if self.window.state.scene.selected.is_some() {
                return Err("card-collapse-route".into());
            }
        }
        unsafe {
            handle_click(self.window.hwnd, &mut self.window.state, 255., 90.);
        }
        if self.window.state.scene.selected.is_some() {
            return Err("card-gap-click".into());
        }
        self.window.state.scene.cards[0].description =
            "合成说明：保留中文换行、长文本和未知领取轮次，仅供开发验证。".repeat(35);
        self.window.state.scene.select(Some(0))?;
        if self.window.state.scene.max_scroll <= 0. {
            return Err("description-scroll-missing".into());
        }
        unsafe {
            size_to_content(self.window.hwnd, &self.window.state.scene, true);
        }
        self.render(&output.join("host-cards-description-top.png"))?;
        let detail_offset = self.window.state.scene.detail_offset();
        unsafe {
            handle_click(
                self.window.hwnd,
                &mut self.window.state,
                710.,
                360. + detail_offset,
            );
        }
        if self.window.state.scene.scroll <= 0. {
            return Err("description-down-click".into());
        }
        unsafe {
            handle_click(
                self.window.hwnd,
                &mut self.window.state,
                640.,
                360. + detail_offset,
            );
        }
        if self.window.state.scene.scroll != 0. {
            return Err("description-up-click".into());
        }
        self.window.state.scene.scroll = self.window.state.scene.max_scroll;
        self.render(&output.join("host-cards-description-bottom.png"))?;
        self.window.state.scene.cards[0].description.clear();
        self.window.state.scene.select(Some(0))?;
        if self.window.state.scene.max_scroll != 0. {
            return Err("description-scroll-stale".into());
        }
        self.render(&output.join("host-cards-description-missing.png"))?;
        self.window.state.scene.cards[0].description = original;
        self.window.state.scene.select(None)?;
        unsafe {
            size_to_content(self.window.hwnd, &self.window.state.scene, false);
        }
        if !self.hidden() {
            return Err("review-window-visible".into());
        }
        unsafe {
            handle_click(self.window.hwnd, &mut self.window.state, 740., 15.);
        }
        if !self.dismissed() || !self.hidden() {
            return Err("card-close-click".into());
        }
        self.window.state.dismissed = false;
        Ok(())
    }
}
#[cfg(test)]
mod skill_tests {
    use super::*;
    #[test]
    fn maestro_popup_keeps_the_last_two_columns_when_the_second_title_is_missing(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let mut overlay = HostOverlay::new(true)?;
        let mut publisher =
            fuze_worker_host::overlay_frame::Publisher::new(Vec::new(), Default::default());
        let mut snapshot = fuze_contract::Snapshot {
            schema_version: 1,
            generation: 1,
            sequence: 1,
            dataset_version: "maestro-fixture".into(),
            selection_confirmed: false,
            actual_stage: fuze_contract::ActualStage::Unknown,
            slots: [
                (1047, "关键暴击"),
                (3116, "将他们放倒倒倒"),
                (3060, "单曲红人"),
                (1996, "升级：耀光"),
            ]
            .map(|(id, name)| Slot::Known {
                id,
                name: name.into(),
                confidence: 1.,
            })
            .into(),
        };
        publisher.publish(snapshot.clone(), true, false, None);
        assert!(overlay.update(publisher.current(), false)?);
        let full = overlay.pixels()?;
        assert_eq!(full.width(), 1010);
        snapshot.sequence += 1;
        snapshot.slots[1] = Slot::Unreadable;
        publisher.publish(snapshot, true, false, None);
        assert!(overlay.update(publisher.current(), false)?);
        assert_eq!(
            overlay.ids(),
            [Some(1047), None, Some(3060), Some(1996)].into()
        );
        assert!(overlay.hidden());
        let partial = overlay.pixels()?;
        assert_eq!(partial.width(), full.width());
        let title = |image: &image::RgbaImage, column: u32| {
            image::imageops::crop_imm(image, 82 + 250 * column, 49, 155, 46).to_image()
        };
        assert_ne!(title(&partial, 1), title(&full, 1));
        for column in [0, 2, 3] {
            assert_eq!(title(&partial, column), title(&full, column));
        }
        Ok(())
    }

    #[test]
    fn reference_fixture_history_and_missing_stage_follow_live_adapter() {
        use fuze_data::contextual_advice::{Choice, StagePattern};
        let mut cards: [Card; 3] = std::array::from_fn(|i| Card {
            id: Some(i as u32 + 1),
            title: format!("合成符文{}", i + 1),
            win: "52.0%".into(),
            score: Some([0.9, 0.8, 0.7][i]),
            ..Default::default()
        });
        let frame = reference_frame_fixture(&cards);
        let history = frame.history.as_ref().unwrap();
        let interval = |id| {
            history.by_augment[&id]
                .comparison
                .as_ref()
                .unwrap()
                .interval
                .unwrap()
        };
        let narrow = interval(1);
        let small = interval(2);
        assert!(small.upper - small.lower > 2. * (narrow.upper - narrow.lower));
        let shown = reference_view_fixture(&cards);
        assert!(shown
            .history
            .iter()
            .all(|h| h.delta == "-8.0 个百分点" && h.relation == "低于英雄均值"));
        assert_eq!(shown.history[0].samples, "1088 场");
        assert_eq!(shown.history[1].samples, "199 场 · 少样本");
        assert_eq!(shown.history[0].rate.unwrap().games, Some(1088));
        assert_eq!(shown.history[0].hero_rate, Some(0.6));
        assert_eq!(shown.history[0].interval, "约95%区间 49.0–55.0%");
        assert_eq!(shown.history[1].interval, "约95%区间 45.1–58.8%");

        let missing = reference_view_fixture_with_source(&cards, None);
        assert_eq!(missing.history, shown.history);
        assert!(missing.preferred(0, Some(1)));
        assert_eq!(missing.decisions[0].choice, Choice::Preferred);
        assert!(missing
            .decisions
            .iter()
            .all(|d| d.stage.pattern == StagePattern::Unavailable));
        assert!(missing.values.iter().flatten().all(|value| value == "—"));
        assert!(missing
            .combos
            .iter()
            .all(|combo| combo.summary == "组合数据尚未就绪"));
        assert!(missing.current_combos.iter().all(|current| !current));
        assert!(missing.routes.iter().all(Vec::is_empty));
        assert!(missing.stage_contrast.iter().all(Option::is_none));
        assert!(missing.stage_rates.iter().flatten().all(Option::is_none));
        assert_eq!(
            cards.each_ref().map(|card| card.score),
            [Some(0.9), Some(0.8), Some(0.7)]
        );

        cards[2].win = "62.0%".into();
        let higher = reference_view_fixture_with_source(&cards, None);
        assert_eq!(higher.history[2].delta, "+2.0 个百分点");
        assert_eq!(higher.history[2].relation, "高于英雄均值");
    }

    #[test]
    fn single_future_route_keeps_partner_name_with_alternatives_without_icons() {
        use fuze_worker_host::stage_reference::Combination;
        let mut snapshot = reference_fixture([Some(1), None, None]);
        snapshot.combinations = Some(
            (0..10)
                .map(|i| Combination {
                    ids: vec![1, if i == 0 { 1004 } else { 2000 + i }],
                    win: 0.62,
                    samples: 1000 - i as u64,
                })
                .collect(),
        );
        let mut cards = [
            Card {
                id: Some(1),
                title: "合成候选".into(),
                win: "52.0%".into(),
                ..Default::default()
            },
            Card {
                id: Some(1004),
                title: "回归基本功".into(),
                ..Default::default()
            },
            Card::default(),
        ];
        // The live display adapter needs no icon catalogue to retain a real
        // partner name. Another offered card is still missing, not owned.
        let reference = reference_view_fixture_with_source(&cards, Some(snapshot.clone()));
        let route = &reference.routes[0][0];
        assert_eq!(route.kind, crate::stage_cards::RouteKind::Future);
        assert_eq!(route.ids, [1004]);
        assert_eq!(route.partners, "回归基本功");
        assert_eq!(route.rate.unwrap().value, 0.62);
        assert_eq!(reference.combo_alternatives[0], 9);

        let long_name = "合成很长很长的待选符文全名";
        cards[1].title = long_name.into();
        let reference = reference_view_fixture_with_source(&cards, Some(snapshot));
        let short = format!("{}…", long_name.chars().take(11).collect::<String>());
        assert_eq!(reference.routes[0][0].partners, short);
        assert!(reference.combos[0].detail.contains(long_name));
    }

    #[test]
    fn evidence_follows_only_the_accepted_frame(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let mut publisher =
            fuze_worker_host::overlay_frame::Publisher::new(vec![], Default::default());
        publisher.publish(
            fuze_contract::Snapshot {
                schema_version: 1,
                generation: 1,
                sequence: 1,
                dataset_version: "16.22".into(),
                selection_confirmed: false,
                actual_stage: fuze_contract::ActualStage::Unknown,
                slots: [
                    Slot::Known {
                        id: 1004,
                        name: "秘术冲拳".into(),
                        confidence: 1.,
                    },
                    Slot::Unreadable,
                    Slot::Unreadable,
                ]
                .into(),
            },
            true,
            false,
            None,
        );
        let accepted = publisher.current().unwrap();
        let mut overlay = HostOverlay::new(true)?;
        assert!(overlay.update(Some(accepted.clone()), false)?);
        let mut stale = (*accepted).clone();
        stale.snapshot.dataset_version = "16.21".into();
        stale.snapshot.sequence += 1;
        assert!(!overlay.update(Some(std::sync::Arc::new(stale)), false)?);
        assert!(std::sync::Arc::ptr_eq(
            &accepted,
            &overlay.accepted_frame().unwrap()
        ));
        assert_eq!(
            overlay.accepted_frame().unwrap().snapshot.dataset_version,
            "16.22"
        );
        overlay.update(None, false)?;
        assert!(overlay.accepted_frame().is_none());
        assert!(overlay.hidden());
        Ok(())
    }
    #[test]
    fn typed_decision_is_the_only_gold_border_source(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        use fuze_data::{
            contextual_advice::{self, Candidate, Choice},
            decision_evidence::Rate,
        };
        let _com = Com::new()?;
        let mut scene = Scene::new()?;
        scene.interactive = false;
        let scores = [0.95, 0.7, 0.8];
        for (i, score) in scores.into_iter().enumerate() {
            scene.cards[i].score = Some(score);
        }
        let candidates: [Candidate; 3] = std::array::from_fn(|i| Candidate {
            id: scene.cards[i].id,
            score: Some(scores[i]),
            stages: [Some(Rate {
                value: [0.6, 0.8, 0.4][i],
                games: Some(10_000),
                wins: None,
            }); 4],
            ..Default::default()
        });
        let mut reference = reference_view_fixture(&scene.cards);
        reference.decisions = contextual_advice::decide(&candidates).into();
        let names = scene
            .cards
            .iter()
            .filter_map(|c| Some((c.id?, c.title.clone())))
            .collect();
        for i in 0..3 {
            reference.reasons[i] = crate::stage_cards::reason_text(&reference.decisions[i], &names);
            reference.stage_summary[i] = crate::stage_cards::stage_text(&reference.decisions[i]);
        }
        reference_candidate_stages(&mut reference, &candidates);
        assert_eq!(reference.decisions[1].choice, Choice::Preferred);
        assert!(!reference.preferred(0, scene.cards[0].id));
        assert!(reference.preferred(1, scene.cards[1].id));
        assert!(!reference.preferred(1, scene.cards[0].id));
        scene.reference = std::sync::Arc::new(reference);
        unsafe {
            let imaging: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let height = scene.base_height();
            let bitmap = imaging.CreateBitmap(
                WIDTH,
                height,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnLoad,
            )?;
            let mut props = properties(D2D1_RENDER_TARGET_TYPE_SOFTWARE, 96.);
            props.pixelFormat.alphaMode = D2D1_ALPHA_MODE_PREMULTIPLIED;
            let target = scene.factory.CreateWicBitmapRenderTarget(&bitmap, &props)?;
            let pixels = |scene: &Scene| -> Result<Vec<u8>> {
                Surface::new(scene, &target)?.draw(scene, &target, false)?;
                let mut pixels = vec![0; (WIDTH * height * 4) as usize];
                bitmap.CopyPixels(std::ptr::null(), WIDTH * 4, &mut pixels)?;
                Ok(pixels)
            };
            let expected = pixels(&scene)?;
            scene.cards[0].score = None;
            scene.cards[2].score = Some(1.);
            assert_eq!(expected, pixels(&scene)?); // A raw score change cannot repaint a different gold frame.
            let mut changed = (*scene.reference).clone();
            changed.decisions[1].candidate_id = Some(99999);
            scene.reference = std::sync::Arc::new(changed);
            let mismatched = pixels(&scene)?;
            assert!((35..scene.card_bottom() as u32).any(|y| {
                let pixel = ((y * WIDTH + 259) * 4) as usize;
                expected[pixel..pixel + 4] != mismatched[pixel..pixel + 4]
            }));
            assert!(scene.selected.is_none());
        }
        Ok(())
    }
    #[test]
    fn cards_ignore_clicks_keep_close_drag_and_repaint(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let _com = Com::new()?;
        let mut window = OwnWindow::new(true)?;
        unsafe {
            window.state.scene.interactive = false;
            let mut bounds = RECT::default();
            GetWindowRect(window.hwnd, &mut bounds)?;
            let point = LPARAM(
                ((bounds.left + 10) as u16 as isize) | (((bounds.top + 10) as u16 as isize) << 16),
            );
            assert_eq!(
                SendMessageW(window.hwnd, WM_NCHITTEST, None, Some(point)).0,
                HTCAPTION as isize
            );

            SendMessageW(
                window.hwnd,
                WM_LBUTTONUP,
                None,
                Some(LPARAM(100 | (100 << 16))),
            );
            assert!(window.state.scene.selected.is_none());
            window.state.draw(window.hwnd)?;
            window.state.surface = None;
            window.state.draw(window.hwnd)?;
            assert!(window.state.surface.is_some());
            SendMessageW(
                window.hwnd,
                WM_SIZE,
                None,
                Some(LPARAM(WIDTH as isize | ((HEIGHT as isize) << 16))),
            );
            window.state.draw(window.hwnd)?;
            SendMessageW(window.hwnd, WM_DISPLAYCHANGE, None, None);
            assert!(window.state.target.is_none());
            window.state.draw(window.hwnd)?;
            assert!(!IsWindowVisible(window.hwnd).as_bool());
            window.state.managed = true;
            SendMessageW(
                window.hwnd,
                WM_LBUTTONUP,
                None,
                Some(LPARAM(735 | (15 << 16))),
            );
            assert!(window.state.dismissed);
        }
        Ok(())
    }

    #[test]
    fn automatic_combination_reference_renders_without_opening_details(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let _com = Com::new()?;
        let mut scene = Scene::new()?;
        scene.interactive = false;
        let scores = scene.cards.each_ref().map(|c| c.score);
        let ids = scene.cards.each_ref().map(|c| c.id);
        let sample = reference_fixture(ids);
        let mut reference = reference_view_fixture_with_source(&scene.cards, Some(sample));
        reference.combos[0] = fuze_worker_host::augment_combos::Reference {
            heading: "当前搭配 · 秘术冲拳".into(),
            summary: "搭配历史胜率 65.0% · 6819 场".into(),
            ids: vec![10],
            partners: "秘术冲拳".into(),
            statistic: "两符文搭配胜率\n65.0% · 6819 场".into(),
            detail: "搭配历史胜率 · ARAMKit 16.22\n与 秘术冲拳：65.0% · 6819 场".into(),
        };
        reference.combos[2] = fuze_worker_host::augment_combos::Reference {
            heading: "当前搭配 · 已选符文甲 + 已选符文乙 + 已选符文丙".into(),
            summary: "搭配历史胜率 42.0% · 120 场 · 少样本".into(),
            ids: vec![10, 11, 12],
            partners: "已选符文甲 + 已选符文乙 + 已选符文丙".into(),
            statistic: "多符文搭配胜率\n42.0% · 120 场 · 少样本".into(),
            detail: "合成少样本组合".into(),
        };
        reference.current_combos = [true, false, true].into();
        reference.routes[0] = vec![reference_route_fixture(
            crate::stage_cards::RouteKind::Current,
            &[10],
            "秘术冲拳",
            Some((0.65, 6819)),
        )];
        reference.routes[2] = vec![reference_route_fixture(
            crate::stage_cards::RouteKind::Current,
            &[10, 11, 12],
            "已选符文甲等3项",
            Some((0.42, 120)),
        )];
        scene.reference = std::sync::Arc::new(reference);
        for (i, id) in [10, 11, 12].into_iter().enumerate() {
            let url = format!("fixture-{id}");
            scene.icon_urls.insert(id, url.clone());
            scene.image_cache.insert(url, scene.icons[i].clone());
        }
        assert!(scene.selected.is_none() && scene.detail.is_none());
        assert_eq!(scene.cards.each_ref().map(|c| c.score), scores);
        review_visible_reference_layout(&scene)?;
        unsafe {
            let imaging: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let height = scene.base_height();
            let bitmap = imaging.CreateBitmap(
                WIDTH,
                height,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnLoad,
            )?;
            let mut props = properties(D2D1_RENDER_TARGET_TYPE_SOFTWARE, 96.);
            props.pixelFormat.alphaMode = D2D1_ALPHA_MODE_PREMULTIPLIED;
            let target = scene.factory.CreateWicBitmapRenderTarget(&bitmap, &props)?;
            let surface = Surface::new(&scene, &target)?;
            surface.draw(&scene, &target, false)?;
            let mut shown = vec![0; (WIDTH * height * 4) as usize];
            bitmap.CopyPixels(std::ptr::null(), WIDTH * 4, &mut shown)?;
            let layouts = [scene.card_layout(0), scene.card_layout(2)];
            let original = scene.reference.clone();
            let mut contrasting = (*original).clone();
            for route in contrasting.routes.iter_mut().flatten() {
                route.partners = "绘制对照伙伴".into();
                if let Some(rate) = &mut route.rate {
                    rate.value = if rate.value == 0. { 1. } else { 0. };
                }
            }
            scene.reference = std::sync::Arc::new(contrasting);
            assert_eq!(scene.base_height(), height);
            Surface::new(&scene, &target)?.draw(&scene, &target, false)?;
            let mut contrasted = vec![0; shown.len()];
            bitmap.CopyPixels(std::ptr::null(), WIDTH * 4, &mut contrasted)?;
            for (i, layout) in [0, 2].into_iter().zip(layouts) {
                assert!(
                    (layout.routes as u32 + 21..layout.routes as u32 + 40).any(|y| {
                        (33 + i * 250..225 + i * 250).any(|x| {
                            let pixel = ((y * WIDTH + x) * 4) as usize;
                            shown[pixel..pixel + 4] != contrasted[pixel..pixel + 4]
                        })
                    })
                );
            }
            scene.reference = original;
            if let Some(path) = std::env::var_os("FUZE_COMBO_REVIEW") {
                let mut pixels = shown.clone();
                for pixel in pixels.chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                }
                image::save_buffer(
                    Path::new(&path),
                    &pixels,
                    WIDTH,
                    height,
                    image::ColorType::Rgba8,
                )?;
            }
            scene.image_cache.remove("fixture-12");
            let missing = Surface::new(&scene, &target)?;
            missing.draw(&scene, &target, false)?;
            let mut without_icons = vec![0; shown.len()];
            bitmap.CopyPixels(std::ptr::null(), WIDTH * 4, &mut without_icons)?;
            assert_eq!(shown, without_icons);
        }
        Ok(())
    }
    #[test]
    fn recommendation_evidence_offscreen() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let _com = Com::new()?;
        let mut cards = fuze_worker_host::overlay_frame::skill_cards();
        for (i, a) in cards.iter_mut().take(3).enumerate() {
            a.id = i as u32 + 1;
            a.name = ["海洋龙魂", "家园卫士", "蓝色屏障"][i].into();
            a.win = [Some(0.5508), Some(0.5506), None][i];
            a.pick = Some(0.12);
            a.description = "离线合成展示，不读取游戏或个人数据。".into();
            a.provenance = "胜率来源：对局统计 / WORLD · 补丁 16.21".into();
            a.evidence = fuze_data::recommendations::Evidence::from_stats(&serde_json::json!({
                "games": ([Some(423u64), None, None][i]), "rank":i+1,
                "rankSource":fuze_data::tencent::SOURCE,"winRateSource":"fixture",
                "winRateDate":"2026-10-24"}));
        }
        let mut publisher = fuze_worker_host::overlay_frame::Publisher::new(
            cards[..3].to_vec(),
            [(1, 0.9), (2, 0.8), (3, 0.7)].into_iter().collect(),
        );
        publisher.publish(
            fuze_contract::Snapshot {
                schema_version: 1,
                generation: 1,
                sequence: 1,
                dataset_version: "fixture".into(),
                selection_confirmed: false,
                actual_stage: fuze_contract::ActualStage::Unknown,
                slots: CardSlots::from_fn(Layout::Three, |i| Slot::Known {
                    id: i as u32 + 1,
                    name: cards[i].name.clone(),
                    confidence: 1.,
                }),
            },
            true,
            false,
            None,
        );
        let mut scene = Scene::new()?;
        scene.cards = frame_cards(&publisher.current().unwrap());
        scene.reference = crate::stage_cards::Reference::preview(&publisher.current().unwrap(), 4);
        assert_eq!(scene.cards[0].samples, "胜率样本 · 423 场");
        assert_eq!(scene.cards[1].samples, "胜率样本数未提供");
        assert_eq!(scene.cards[2].samples, "暂无胜率统计");
        assert!(scene.cards[2].ranking.contains("第 3"));
        assert!(scene.cards[0].description.contains("2026-10-24"));
        assert_eq!(
            scene.cards.map(|c| c.score),
            [Some(0.9), Some(0.8), Some(0.7)].into()
        );
        scene.cards = frame_cards(&publisher.current().unwrap());
        scene.select(Some(0))?;
        unsafe {
            let imaging: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let height = scene.base_height() + DETAIL_HEIGHT;
            let bitmap = imaging.CreateBitmap(
                WIDTH,
                height,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnLoad,
            )?;
            let mut props = properties(D2D1_RENDER_TARGET_TYPE_SOFTWARE, 96.);
            props.pixelFormat.alphaMode = D2D1_ALPHA_MODE_PREMULTIPLIED;
            let target = scene.factory.CreateWicBitmapRenderTarget(&bitmap, &props)?;
            Surface::new(&scene, &target)?.draw(&scene, &target, false)?;
            if let Some(path) = std::env::var_os("FUZE_EVIDENCE_REVIEW") {
                let mut pixels = vec![0; (WIDTH * height * 4) as usize];
                bitmap.CopyPixels(std::ptr::null(), WIDTH * 4, &mut pixels)?;
                for pixel in pixels.chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                }
                image::save_buffer(
                    Path::new(&path),
                    &pixels,
                    WIDTH,
                    height,
                    image::ColorType::Rgba8,
                )?;
            }
        }
        Ok(())
    }
    #[test]
    fn skill_cards_render_offscreen_without_statistics_or_stage_reference(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let _com = Com::new()?;
        let mut publisher =
            fuze_worker_host::overlay_frame::Publisher::new(vec![], Default::default());
        publisher.publish(
            fuze_contract::Snapshot {
                schema_version: 1,
                generation: 1,
                sequence: 1,
                dataset_version: "zh-CN@16.20.4-augments16.21".into(),
                selection_confirmed: false,
                actual_stage: fuze_contract::ActualStage::Unknown,
                slots: ["重型", "力量", "厄运"]
                    .map(|n| fuze_contract::skill_choice::read(n, 1.).unwrap())
                    .into(),
            },
            true,
            false,
            None,
        );
        let mut scene = Scene::new()?;
        scene.cards = frame_cards(&publisher.current().unwrap());
        scene.caption = "五杀摇滚 · 技能强化".into();
        scene.icons = scene
            .cards
            .iter()
            .map(|card| {
                image::load_from_memory(crate::public_art::bytes(&card.icon).unwrap())
                    .unwrap()
                    .into_rgba8()
            })
            .collect();
        assert!(scene
            .cards
            .iter()
            .all(|c| c.score.is_none() && c.win == "—" && c.pick == "—"));
        scene.select(Some(2))?;
        assert!(scene.detail.is_some());
        // WIC render target only: no HWND, application startup, input or game access.
        unsafe {
            let imaging: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let height = scene.base_height() + DETAIL_HEIGHT;
            let bitmap = imaging.CreateBitmap(
                WIDTH,
                height,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnLoad,
            )?;
            let mut props = properties(D2D1_RENDER_TARGET_TYPE_SOFTWARE, 96.);
            props.pixelFormat.alphaMode = D2D1_ALPHA_MODE_PREMULTIPLIED;
            let target = scene.factory.CreateWicBitmapRenderTarget(&bitmap, &props)?;
            Surface::new(&scene, &target)?.draw(&scene, &target, false)?;
            if let Some(path) = std::env::var_os("FUZE_SKILL_REVIEW") {
                let mut pixels = vec![0u8; (WIDTH * height * 4) as usize];
                bitmap.CopyPixels(std::ptr::null(), WIDTH * 4, &mut pixels)?;
                for pixel in pixels.chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                }
                image::save_buffer(
                    Path::new(&path),
                    &pixels,
                    WIDTH,
                    height,
                    image::ColorType::Rgba8,
                )?;
            }
        }
        Ok(())
    }
}

/// Review only the text and typed modules actually painted on passive cards.
/// Partner names intentionally use one-line ellipsis; numerical labels do not.
fn review_visible_reference_layout(
    scene: &Scene,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let fits = |text: &str, format: usize, width: f32, height: f32, ellipsis: bool| {
        let text: Vec<_> = text.encode_utf16().collect();
        unsafe {
            let layout = scene
                .dw
                .CreateTextLayout(&text, &scene.formats[format], width, 32768.)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            Ok::<_, windows::core::Error>(
                metrics.height <= height
                    && (ellipsis || metrics.width <= width)
                    && (!ellipsis || metrics.lineCount <= 1),
            )
        }
    };
    for (i, card) in scene.cards.iter().enumerate() {
        if card
            .id
            .is_none_or(|id| fuze_contract::skill_choice::get(id).is_some())
        {
            continue;
        }
        let layout = scene.card_layout(i);
        let history = &scene.reference.history[i];
        if let Some((label, _, _)) = scene
            .reference
            .decision(i, card.id)
            .and_then(|decision| choice_badge(decision.choice))
        {
            let width = label.chars().count() as f32 * 12. + 18.;
            if !fits(label, 8, width - 16., 20., false)?
                || !fits(
                    concise_reason(&scene.reference, i, card.id),
                    6,
                    TITLE_WIDTH - width - 6.,
                    18.,
                    false,
                )?
            {
                return Err(format!("choice-label-clipped:{i}").into());
            }
        }
        if let Some(y) = layout.history {
            let rate = history.rate.ok_or("history-layout-without-typed-rate")?;
            let win = format!("{:.1}%", rate.value * 100.);
            if !fits(&win, 3, 112., 40., false)? || y + 72. > layout.bottom {
                return Err(format!("history-value-clipped:{i}").into());
            }
            if let Some(n) = history.rate.and_then(|rate| rate.games) {
                let samples = if n < 200 {
                    format!("{} · 少样本", sample_count(n))
                } else {
                    sample_count(n)
                };
                if !fits(&samples, 11, 132., 17., false)? {
                    return Err(format!("history-samples-clipped:{i}").into());
                }
            }
            if let (Some(hero), Some(delta)) = (history.hero_rate, history.delta_points) {
                if !fits(
                    &format!("英雄均值 {:.1}%", hero * 100.),
                    7,
                    100.,
                    16.,
                    false,
                )? || !fits(&format!("{delta:+.1} 个百分点"), 6, 100., 18., false)?
                {
                    return Err(format!("history-baseline-clipped:{i}").into());
                }
            }
        }
        if let Some(stage) = &scene.reference.stage_contrast[i] {
            let y = layout.stage.ok_or("stage-layout-missing")?;
            if stage.other_slot >= scene.cards.len() || stage.other_slot == i || y + 34. > layout.bottom {
                return Err(format!("stage-layout-invalid:{i}").into());
            }
            if !fits("分次对比", 7, 62., 15., false)?
                || !fits(
                    &format!(
                        "对{}卡",
                        crate::stage_cards::slot_label(scene.cards.len(), stage.other_slot)
                    ),
                    6,
                    62.,
                    16.,
                    false,
                )?
            {
                return Err(format!("stage-label-clipped:{i}").into());
            }
        } else if layout.stage.is_some() {
            return Err("empty-stage-reserved-space".into());
        }
        for (row, route) in scene.reference.routes[i]
            .iter()
            .filter(|r| r.kind != crate::stage_cards::RouteKind::Future)
            .take(2)
            .enumerate()
        {
            use crate::stage_cards::RouteKind;
            let label = match route.kind {
                RouteKind::Current => "当前搭配",
                RouteKind::Future => "后续留意",
                RouteKind::CrossHero => "跨英雄参考",
            };
            let rate = route.rate.filter(|_| route.kind != RouteKind::CrossHero);
            let label = if rate.and_then(|rate| rate.games).is_some_and(|n| n < 200) {
                format!("{label} · 少样本")
            } else {
                label.into()
            };
            if route.ids.is_empty()
                || route.partners.trim().is_empty()
                || !fits(&label, 7, 124., 16., false)?
                || !fits(
                    &route.partners,
                    9,
                    if rate.is_some() { 136. } else { 192. },
                    19.,
                    true,
                )?
                || layout.routes + row as f32 * 52. + 44. > layout.bottom
            {
                return Err(format!("route-label-clipped:{i}:{row}").into());
            }
            if let Some(rate) = rate {
                if !fits(&format!("{:.1}%", rate.value * 100.), 12, 54., 20., false)? {
                    return Err(format!("route-value-clipped:{i}:{row}").into());
                }
                if let Some(n) = rate.games {
                    let samples = sample_count(n);
                    if !fits(&samples, 11, 60., 17., false)? {
                        return Err(format!("route-samples-clipped:{i}:{row}").into());
                    }
                }
            }
        }
        if let Some(primary) = scene.reference.future_targets[i].first() {
            if !fits(&primary.name, 9, 170., 19., true)? || layout.future + 44. > layout.bottom {
                return Err(format!("future-primary-clipped:{i}").into());
            }
            let (items, height) = scene.future_secondary_layout(i);
            for item in items {
                if !fits(
                    &scene.reference.future_targets[i][item.index].name,
                    13,
                    item.width - 18.,
                    18.,
                    true,
                )? {
                    return Err(format!("future-target-clipped:{i}").into());
                }
            }
            if height > 0. && layout.future + 52. + height > layout.bottom {
                return Err(format!("future-secondary-clipped:{i}").into());
            }
        }
        if let Some(notice) = &scene.reference.mechanisms[i] {
            if !fits(&notice.summary, 6, 196., 31., false)?
                || layout.notice.is_none_or(|y| y + 36. > layout.bottom)
            {
                return Err(format!("mechanism-notice-clipped:{i}").into());
            }
        }
        if layout.bottom > scene.card_bottom() {
            return Err("card-module-outside-panel".into());
        }
    }
    if !scene.reference.footer.is_empty()
        && (!fits(&scene.reference.footer, 7, 732., 17., false)?
            || scene.card_bottom() + 25. > scene.base_height() as f32)
    {
        return Err("reference-footer-clipped".into());
    }
    Ok(())
}

fn reference_route_fixture(
    kind: crate::stage_cards::RouteKind,
    ids: &[u32],
    partners: &str,
    statistic: Option<(f64, u64)>,
) -> crate::stage_cards::RouteDisplay {
    crate::stage_cards::RouteDisplay {
        kind,
        ids: ids.to_vec(),
        partners: partners.into(),
        rate: statistic.map(|(value, games)| fuze_data::decision_evidence::Rate {
            value,
            games: Some(games),
            wins: None,
        }),
    }
}

/// Populate offline stage graphics from the same typed candidate evidence used
/// by the existing decision, never by parsing a formatted percentage or reason.
fn reference_candidate_stages(
    reference: &mut crate::stage_cards::Comparison,
    candidates: &[fuze_data::contextual_advice::Candidate; 3],
) {
    use fuze_data::contextual_advice::{self, Reason};
    for i in 0..3 {
        reference.stage_rates[i] = candidates[i].stages;
        let requested = match reference.decisions[i].reason {
            Reason::StageAdvantage { other } | Reason::StageAlternative { other } => Some(other),
            _ => None,
        };
        reference.stage_contrast[i] = candidates
            .iter()
            .enumerate()
            .filter(|(other, _)| *other != i)
            .filter_map(|(other_slot, candidate)| {
                contextual_advice::stage_contrast(&candidates[i], candidate).map(|contrast| {
                    (
                        requested == Some(contrast.other),
                        other_slot,
                        contrast.orders,
                    )
                })
            })
            .max_by_key(|(requested, _, _)| *requested)
            .map(|(_, other_slot, orders)| crate::stage_cards::StageDisplay { other_slot, orders });
    }
}

fn reference_fixture(
    ids: impl Into<CardSlots<Option<u32>>>,
) -> fuze_worker_host::stage_reference::Snapshot {
    use fuze_worker_host::stage_reference::{Row, Snapshot};
    let ids = ids.into();
    let mut rows: [Vec<Row>; 5] = Default::default();
    for stage in 1..=4 {
        for (index, id) in ids.iter().copied().enumerate() {
            let Some(id) = id else { continue };
            if index == 2 && stage == 4 {
                continue;
            }
            rows[stage].push(Row {
                id,
                win: 0.49 + (stage + index) as f64 * 0.025,
                pick: 0.12,
                samples: if index == 1 && stage == 2 {
                    199
                } else {
                    531 + stage as u64
                },
            });
        }
    }
    Snapshot {
        combinations: Some(Vec::new()),
        schema: 1,
        champion: 4,
        patch: "16.20".into(),
        date: "2026-10-16".into(),
        data_path: String::new(),
        fetched: fuze_worker_host::stage_reference::now(),
        rows,
    }
}

fn reference_contrast_fixture(
    ids: CardSlots<Option<u32>>,
) -> fuze_worker_host::stage_reference::Snapshot {
    let mut source = reference_fixture(ids);
    for stage in 1..=4 {
        for (i, row) in source.rows[stage].iter_mut().enumerate() {
            row.win = if i == 0 {
                if stage <= 2 {
                    0.8
                } else {
                    0.4
                }
            } else {
                0.6
            };
            row.samples = 10_000;
        }
    }
    source
}

/// Synthetic data for isolated WIC/hidden-window review, never a live data fallback.
/// Parsing display percentages is confined to this offline fixture so the mock
/// history describes the exact rates already drawn on the cards.
fn reference_frame_fixture(cards: &[Card]) -> Frame {
    use fuze_data::{
        decision_evidence::{HeroReference, HistoryContext, Rate, Scope},
        recommendations::{Evidence, Recommendation},
    };
    let scope = Scope {
        source: fuze_data::aramkit::SOURCE.into(),
        patch: "16.20".into(),
        date: "2026-10-16".into(),
        region: "地区未标明".into(),
    };
    let recommendations = cards
        .iter()
        .enumerate()
        .filter_map(|(i, card)| {
            let value = card.win.strip_suffix('%')?.parse::<f64>().ok()? / 100.;
            if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                return None;
            }
            Some((
                card.id?,
                Recommendation {
                    evidence: Evidence {
                        games: Some(if i == 1 { 199 } else { 1088 }),
                        win_date: scope.date.clone(),
                        ..Default::default()
                    },
                    win_rate: Some(value),
                    pick_rate: None,
                    score: card.score,
                    origin: scope.source.clone(),
                    region: scope.region.clone(),
                    patch: scope.patch.clone(),
                },
            ))
        })
        .collect();
    let history = HistoryContext::new(
        "16.20".into(),
        4,
        Some(HeroReference {
            champion: 4,
            rate: Rate {
                value: 0.6,
                games: Some(10_000),
                wins: None,
            },
            scope,
        }),
        &recommendations,
    );
    let layout = if cards.len() == 4 {
        Layout::Four
    } else {
        Layout::Three
    };
    Frame {
        context: 1,
        selection_cycle: 1,
        snapshot: fuze_contract::Snapshot {
            schema_version: 1,
            generation: 1,
            sequence: 1,
            dataset_version: "16.20".into(),
            selection_confirmed: false,
            actual_stage: fuze_contract::ActualStage::Unknown,
            slots: CardSlots::from_fn(layout, |i| {
                let card = &cards[i];
                card.id.map_or(Slot::Unreadable, |id| Slot::Known {
                    id,
                    name: card.title.clone(),
                    confidence: 1.,
                })
            }),
        },
        retained: false,
        deadline: None,
        cards: layout.empty_slots(),
        scores: CardSlots::from_fn(layout, |i| cards[i].score),
        history: Some(std::sync::Arc::new(history)),
    }
}

fn reference_view_fixture_with_source(
    cards: &[Card],
    source: Option<fuze_worker_host::stage_reference::Snapshot>,
) -> crate::stage_cards::Comparison {
    let frame = reference_frame_fixture(cards);
    let mut view = (*crate::stage_cards::Reference::review(&frame, 4, source)).clone();
    view.source.push_str(" · 离线合成比较样例");
    view
}

fn reference_view_fixture(cards: &[Card]) -> crate::stage_cards::Comparison {
    let ids = [cards[0].id, cards[1].id, cards[2].id];
    reference_view_fixture_with_source(cards, Some(reference_fixture(ids)))
}
/// Narrow artwork review: public bundle, synthetic missing URL and an isolated disk cache.
/// Real worker completion updates the same frame. No download, discovery or system input.
pub fn review_icons(
    data: &Path,
    output: &Path,
) -> std::result::Result<serde_json::Value, Box<dyn std::error::Error>> {
    use fuze_contract::{ActualStage, Snapshot};
    use fuze_worker_host::{overlay_frame::Publisher, update_io};
    std::fs::create_dir_all(output)?;
    let roots = [fuze_data::Root {
        path: data.into(),
        source: fuze_data::Source::Bundled,
    }];
    let prepared = fuze_data::prepare(&roots, fuze_data::Locale::ZhCn, fuze_data::Scope::Ocr)?;
    let catalog = prepared.recognition_cards();
    let mut unique = std::collections::HashSet::new();
    for card in &catalog {
        if card.icon.is_empty() || !unique.insert(card.icon.clone()) {
            continue;
        }
        image::load_from_memory(
            crate::public_art::bytes(&card.icon).ok_or("bundled-icon-missing")?,
        )?;
    }
    let cards: Vec<_> = catalog
        .into_iter()
        .filter(|c| crate::public_augment_art::bytes(&c.icon).is_some())
        .take(3)
        .collect();
    if cards.len() != 3 {
        return Err("icon-review-data".into());
    }
    let mut snapshot = Snapshot {
        schema_version: 1,
        generation: 1,
        sequence: 1,
        dataset_version: prepared.identity(),
        selection_confirmed: false,
        actual_stage: ActualStage::Unknown,
        slots: CardSlots::from_fn(Layout::Three, |i| Slot::Known {
            id: cards[i].id,
            name: cards[i].name.clone(),
            confidence: 1.,
        }),
    };
    let mut publisher = Publisher::with_catalog(vec![], cards.clone(), Default::default());
    publisher.publish(snapshot.clone(), true, false, None);
    let frame = publisher.current().unwrap();
    if frame.cards.iter().any(|c| {
        c.as_ref()
            .is_none_or(|c| c.icon.is_empty() || c.win.is_some() || c.pick.is_some())
    }) {
        return Err("icon-metadata-fallback".into());
    }
    let before = unsafe { GetForegroundWindow() };
    let mut overlay = HostOverlay::new(true)?;
    overlay.update(Some(frame), false)?;
    if overlay
        .window
        .state
        .scene
        .icons
        .iter()
        .any(|i| i.width() <= 1)
    {
        return Err("bundled-icon-not-rendered".into());
    }
    overlay.render(&output.join("bundled-three-icons.png"))?;
    let mut late = cards.clone();
    late[0].icon = "https://cdn.dtodo.cn/hextech/augment-icons/fuze_icon_review.png".into();
    let url = late[0].icon.clone();
    late[1].icon = url.clone();
    let mut publisher = Publisher::with_catalog(vec![], late, Default::default());
    snapshot.sequence += 1;
    publisher.publish(snapshot, true, false, None);
    overlay.update(publisher.current(), false)?;
    overlay.render(&output.join("missing-icon-placeholder.png"))?;
    let ids = overlay.ids();
    let revision = overlay.revisions();
    overlay.window.state.scene.select(Some(1))?;
    overlay.dismiss();
    // The cache root is private to this explicit child review, never the installed app's data.
    let previous = std::env::var_os("LOCALAPPDATA");
    struct Restore(Option<std::ffi::OsString>);
    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(v) = &self.0 {
                std::env::set_var("LOCALAPPDATA", v);
            } else {
                std::env::remove_var("LOCALAPPDATA");
            }
        }
    }
    let _restore = Restore(previous);
    let profile = output.join("isolated-profile");
    let cache = profile.join("FuzeRustPreview/icon-cache");
    std::fs::create_dir_all(&cache)?;
    let key = format!("{}|{url}", prepared.identity());
    let hash = update_io::hex(&update_io::digest(key.as_bytes(), false)?);
    std::fs::write(
        cache.join(format!("{hash}.png")),
        crate::public_art::bytes(&cards[0].icon).unwrap(),
    )?;
    std::env::set_var("LOCALAPPDATA", profile);
    let service = ArtService::new(vec![], false)?;
    let request = overlay.art_request.clone().ok_or("icon-request-missing")?;
    if request.download {
        return Err("icon-review-download-enabled".into());
    }
    service.request(Some(request));
    overlay.art = Some(service);
    let until = Instant::now() + std::time::Duration::from_secs(3);
    while !overlay.window.state.scene.image_cache.contains_key(&url) {
        if Instant::now() >= until || !overlay.placement() {
            return Err("icon-worker-not-published".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    if overlay.ids() != ids
        || overlay.revisions() != revision + 1
        || overlay
            .window
            .state
            .scene
            .icons
            .iter()
            .any(|i| i.width() <= 1)
        || !overlay.dismissed()
        || !overlay.hidden()
        || overlay.window.state.scene.selected != Some(1)
    {
        return Err("icon-refresh-state-changed".into());
    }
    overlay.window.state.scene.select(None)?;
    overlay.render(&output.join("late-cache-icon.png"))?;
    // A partial OCR, refresh, and temporary empty publication must respect X.
    let mut changed = publisher.current().unwrap().snapshot.clone();
    changed.sequence += 1;
    changed.slots[1] = Slot::Unreadable;
    publisher.publish(changed.clone(), true, false, None);
    overlay.update(publisher.current(), false)?;
    if !overlay.dismissed() {
        return Err("partial-reopened-dismissed-window".into());
    }
    overlay.update(None, false)?;
    changed.sequence += 1;
    publisher.publish(changed.clone(), true, false, None);
    overlay.update(publisher.current(), false)?;
    if !overlay.dismissed() {
        return Err("temporary-empty-reopened-dismissed-window".into());
    }
    publisher.end_selection();
    changed.sequence += 1;
    publisher.publish(changed, true, false, None);
    overlay.update(publisher.current(), false)?;
    if overlay.dismissed() {
        return Err("new-selection-stayed-dismissed".into());
    }
    if before != unsafe { GetForegroundWindow() } {
        return Err("icon-review-foreground-changed".into());
    }
    let report = serde_json::json!({"passed":true,"bundled_unique_icons":unique.len(),"missing_statistics_keep_icons":true,"late_cache_without_new_ocr":true,"shared_icon_fills_all_positions":true,"single_icon_repaint":true,"description_and_dismissal_preserved":true,"placeholder_rendered":true,"foreground_unchanged":true,"game_access":false,"network":false,"system_input":false});
    std::fs::write(
        output.join("icon-review.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    Ok(report)
}
pub fn review(output: &Path) -> std::result::Result<serde_json::Value, Box<dyn std::error::Error>> {
    let _com = Com::new()?;
    let mut scene = Scene::new()?;
    scene.interactive = false;
    scene.reference = std::sync::Arc::new(reference_view_fixture(&scene.cards));
    let mut cases = Vec::new();
    let corpus: serde_json::Value =
        serde_json::from_str(include_str!("../tests/augment-title-corpus.json"))?;
    let names = corpus["names"].as_array().ok_or("title-corpus-invalid")?;
    let mut max_title_height = 0f32;
    for value in names {
        let name = value.as_str().ok_or("title-corpus-invalid")?;
        let utf16 = name.encode_utf16().collect::<Vec<_>>();
        unsafe {
            // Measure without a height limit so clipping cannot make the test pass.
            let layout =
                scene
                    .dw
                    .CreateTextLayout(&utf16, &scene.formats[5], TITLE_WIDTH, 32768.)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            max_title_height = max_title_height.max(metrics.height);
            if metrics.height > TITLE_HEIGHT || metrics.width > TITLE_WIDTH || metrics.lineCount > 2
            {
                return Err(format!(
                    "real-title-does-not-fit:{name}:{:?}",
                    (metrics.width, metrics.height, metrics.lineCount)
                )
                .into());
            }
        }
    }
    unsafe {
        let imaging: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        for dpi in [96u32, 120, 144, 168, 192] {
            let width = WIDTH * dpi / 96;
            let height = HEIGHT * dpi / 96;
            let bitmap = imaging.CreateBitmap(
                width,
                height,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnLoad,
            )?;
            let mut props = properties(D2D1_RENDER_TARGET_TYPE_SOFTWARE, dpi as f32);
            props.pixelFormat.alphaMode = D2D1_ALPHA_MODE_PREMULTIPLIED;
            let target = scene.factory.CreateWicBitmapRenderTarget(&bitmap, &props)?;
            let surface = Surface::new(&scene, &target)?;
            surface.draw(&scene, &target, false)?;
            let mut timings = Vec::new();
            for _ in 0..24 {
                let at = Instant::now();
                surface.draw(&scene, &target, false)?;
                timings.push(at.elapsed().as_secs_f64() * 1000.);
            }
            let original = scene.cards.clone();
            let original_icons = scene.icons.clone();
            let original_reference = scene.reference.clone();
            for variant in [
                "complete",
                "partial",
                "long-title",
                "overflow-title",
                "missing-data",
                "missing-stage-data",
                "stage-and-combo",
                "context-override",
                "future-route",
                "stage-contrast",
                "cross-hero-route",
                "cross-hero-long-route",
                "mechanism-notice",
            ] {
                scene.cards = original.clone();
                scene.icons = original_icons.clone();
                scene.reference = original_reference.clone();
                if variant == "partial" {
                    scene.cards[1] = Card::default();
                    scene.reference = std::sync::Arc::new(reference_view_fixture(&scene.cards));
                } else if variant == "long-title" {
                    scene.cards[0].title = "踢踏舞".into();
                    scene.cards[1].title = "你摸不到".into();
                    scene.cards[2].title = "任务：沃格勒特的巫师帽".into();
                    for (i, icon) in [
                        "tapdancer_large.png",
                        "canttouchthis_large.png",
                        "quest_woogletswitchcap_large.png",
                    ]
                    .iter()
                    .enumerate()
                    {
                        let bytes = crate::public_art::bytes(&format!(
                            "https://cdn.dtodo.cn/hextech/augment-icons/{icon}"
                        ))
                        .ok_or("title-fixture-icon-missing")?;
                        scene.icons[i] = image::load_from_memory(bytes)?.into_rgba8();
                    }
                } else if variant == "overflow-title" {
                    scene.cards[2].title = "超长强化符文名称".repeat(10);
                } else if variant == "missing-data" {
                    scene.cards[0].score = None;
                    scene.cards[0].win = "—".into();
                    scene.cards[0].pick = "—".into();
                    let mut reference = reference_view_fixture(&scene.cards);
                    reference.history[0] =
                        crate::stage_cards::Comparison::default().history[0].clone();
                    scene.reference = std::sync::Arc::new(reference);
                    if scene.card_layout(0).history.is_some() {
                        return Err("missing-history-fixture-reserved-module".into());
                    }
                } else if variant == "missing-stage-data" {
                    scene.reference =
                        std::sync::Arc::new(reference_view_fixture_with_source(&scene.cards, None));
                    if scene.reference.stage_contrast.iter().any(Option::is_some)
                        || scene
                            .reference
                            .routes
                            .iter()
                            .any(|routes| !routes.is_empty())
                        || (0..3).any(|i| scene.card_layout(i).stage.is_some())
                    {
                        return Err("missing-stage-fixture-has-empty-module".into());
                    }
                } else if variant == "stage-and-combo" {
                    let mut reference = (*original_reference).clone();
                    reference.combos[0] = fuze_worker_host::augment_combos::Reference {
                        heading: "当前搭配 · 秘术冲拳".into(),
                        summary: "搭配历史胜率 62.0% · 532 场".into(),
                        ids: vec![10],
                        partners: "秘术冲拳".into(),
                        statistic: "两符文搭配胜率\n62.0% · 532 场".into(),
                        detail: "合成组合参考".into(),
                    };
                    reference.current_combos[0] = true;
                    reference.routes[0] = vec![reference_route_fixture(
                        crate::stage_cards::RouteKind::Current,
                        &[10],
                        "秘术冲拳",
                        Some((0.62, 532)),
                    )];
                    scene.reference = std::sync::Arc::new(reference);
                } else if variant == "context-override" {
                    use fuze_data::{
                        contextual_advice::{self, Candidate},
                        decision_evidence::Rate,
                    };
                    let mut reference = (*original_reference).clone();
                    scene.cards[0].score = Some(0.95);
                    scene.cards[1].title = "任务：沃格勒特的巫师帽".into();
                    let candidates: [Candidate; 3] = std::array::from_fn(|i| Candidate {
                        id: scene.cards[i].id,
                        score: scene.cards[i].score,
                        stages: [Some(Rate {
                            value: [0.6, 0.8, 0.4][i],
                            games: Some(10000),
                            wins: None,
                        }); 4],
                        ..Default::default()
                    });
                    reference.decisions = contextual_advice::decide(&candidates).into();
                    let names = scene
                        .cards
                        .iter()
                        .filter_map(|c| Some((c.id?, c.title.clone())))
                        .collect();
                    for i in 0..3 {
                        reference.reasons[i] =
                            crate::stage_cards::reason_text(&reference.decisions[i], &names);
                        reference.stage_summary[i] =
                            crate::stage_cards::stage_text(&reference.decisions[i]);
                        reference.values[i] =
                            std::array::from_fn(|_| format!("{:.1}%", [60., 80., 40.][i]));
                        reference.samples[i] = std::array::from_fn(|_| "10000".into());
                    }
                    reference_candidate_stages(&mut reference, &candidates);
                    scene.reference = std::sync::Arc::new(reference);
                } else if variant == "future-route" {
                    let mut reference = (*original_reference).clone();
                    reference.combos[0] = fuze_worker_host::augment_combos::Reference {
                        heading: "后续留意 · 很长的待选符文甲 + 待选符文乙 + 待选符文丙".into(),
                        summary: "该搭配历史胜率 42.0% · 120 场 · 少样本".into(),
                        ids: vec![1004, 1011, 12317],
                        partners: "很长的待选符文甲 + 待选符文乙 + 待选符文丙".into(),
                        statistic: "后续路线历史胜率\n42.0% · 120 场 · 少样本".into(),
                        detail: "合成三项缺失前置；所有ID与缺失数均须直显。".into(),
                    };
                    reference.combo_alternatives[0] = 7;
                    reference.combos[1] = fuze_worker_host::augment_combos::Reference {
                        heading: "后续留意 · 回归基本功".into(),
                        summary: "该搭配历史胜率 62.0% · 532 场".into(),
                        ids: vec![1004],
                        partners: "回归基本功".into(),
                        statistic: "后续路线历史胜率\n62.0% · 532 场".into(),
                        detail: "合成单前置路线：回归基本功；无图标时仍须保留可读名称。".into(),
                    };
                    reference.combo_alternatives[1] = 9;
                    reference.combo_secondary[0] = "另后续 · 小蜜蜂！！！".into();
                    reference.combo_secondary[1] = "另后续 · 无限循环往复".into();
                    reference.routes[0] = vec![
                        reference_route_fixture(
                            crate::stage_cards::RouteKind::Future,
                            &[1004, 1011, 12317],
                            "很长的待选符文甲等3项",
                            Some((0.42, 120)),
                        ),
                        reference_route_fixture(
                            crate::stage_cards::RouteKind::Future,
                            &[3086],
                            "小蜜蜂！！！",
                            None,
                        ),
                    ];
                    reference.routes[1] = vec![
                        reference_route_fixture(
                            crate::stage_cards::RouteKind::Future,
                            &[1004],
                            "回归基本功",
                            Some((0.62, 532)),
                        ),
                        reference_route_fixture(
                            crate::stage_cards::RouteKind::Future,
                            &[1388],
                            "无限循环往复",
                            None,
                        ),
                    ];
                    let future_target = |id, name: &str| crate::stage_cards::RouteTarget {
                        id,
                        name: name.into(),
                        icon: match id {
                            1004 => {
                                "https://cdn.dtodo.cn/hextech/augment-icons/backtobasics_large.png"
                            }
                            1011 => {
                                "https://cdn.dtodo.cn/hextech/augment-icons/canttouchthis_large.png"
                            }
                            _ => "",
                        }
                        .into(),
                    };
                    reference.future_targets[0] = vec![
                        future_target(1004, "回归基本功"),
                        future_target(1011, "你摸不到"),
                        future_target(12317, "潘朵拉的盒子"),
                        future_target(3086, "小蜜蜂！！！"),
                    ];
                    reference.future_targets[1] = vec![
                        future_target(1004, "回归基本功"),
                        future_target(1388, "无限循环往复"),
                    ];
                    scene.reference = std::sync::Arc::new(reference);
                } else if variant == "stage-contrast" {
                    let source = reference_contrast_fixture(scene.cards.each_ref().map(|c| c.id));
                    scene.reference = std::sync::Arc::new(reference_view_fixture_with_source(
                        &scene.cards,
                        Some(source),
                    ));
                } else if variant == "cross-hero-route" || variant == "cross-hero-long-route" {
                    use fuze_data::combination_routes::{Index, Route};
                    let mut reference = (*original_reference).clone();
                    let candidate = scene.cards[0].id.ok_or("route-fixture-id")?;
                    let mut index = Index {
                        dataset: "16.20".into(),
                        patch: "16.20".into(),
                        date: "2026-10-16".into(),
                        data_path: "data/16.20-20261016-000000000000".into(),
                        champions: 2,
                        rows: vec![
                            Route {
                                members: vec![candidate, 1004],
                                champions: vec![17, 157],
                            },
                            Route {
                                members: vec![candidate, 1388],
                                champions: vec![17],
                            },
                        ],
                    };
                    let mut names = std::collections::HashMap::from([
                        (1004, "回归基本功".into()),
                        (1388, "无限循环往复".into()),
                    ]);
                    if variant == "cross-hero-long-route" {
                        index.rows = vec![
                            Route {
                                members: vec![candidate, 90001, 90002, 90003],
                                champions: vec![17],
                            },
                            Route {
                                members: vec![candidate, 90004, 90005, 90006],
                                champions: vec![157],
                            },
                        ];
                        for id in 90001..=90006 {
                            names.insert(id, format!("非常长的合成强化目标名称{id}"));
                        }
                    }
                    let evidence = fuze_worker_host::cross_hero_routes::evaluate(
                        Some(&index),
                        4,
                        "16.20",
                        "16.20",
                        &[],
                        candidate,
                    )
                    .ok_or("route-fixture-evidence")?;
                    reference.cross_hero[0] = Some(fuze_worker_host::cross_hero_routes::present(
                        &evidence, &names,
                    ));
                    reference.routes[0] = evidence
                        .routes
                        .iter()
                        .take(2)
                        .map(|route| {
                            let ids = if route.missing.is_empty() {
                                &route.required
                            } else {
                                &route.missing
                            };
                            let partners = ids
                                .iter()
                                .map(|id| {
                                    names
                                        .get(id)
                                        .cloned()
                                        .unwrap_or_else(|| format!("强化 #{id}"))
                                })
                                .collect::<Vec<_>>()
                                .join(" + ");
                            reference_route_fixture(
                                crate::stage_cards::RouteKind::CrossHero,
                                ids,
                                &partners,
                                None,
                            )
                        })
                        .collect();
                    scene.reference = std::sync::Arc::new(reference);
                } else if variant == "mechanism-notice" {
                    scene.cards[0].id = Some(12317);
                    scene.cards[0].title = "潘朵拉的盒子".into();
                    scene.cards[1].id = Some(1011);
                    scene.cards[1].title = "你摸不到".into();
                    let mut reference = reference_view_fixture(&scene.cards);
                    let owned = [(1004, "回归基本功".into())];
                    for i in 0..2 {
                        reference.mechanisms[i] = fuze_data::mechanism_reference::notice(
                            scene.cards[i].id.unwrap(),
                            &owned,
                            "16.22",
                        );
                    }
                    scene.reference = std::sync::Arc::new(reference);
                }
                // Review visible labels and numbers, not the legacy diagnostics
                // deliberately omitted from the production card.
                review_visible_reference_layout(&scene)
                    .map_err(|error| format!("contextual-layout:{variant}:{error}"))?;
                let partial = variant == "partial";
                let height = scene.base_height() * dpi / 96;
                let bitmap = imaging.CreateBitmap(
                    width,
                    height,
                    &GUID_WICPixelFormat32bppPBGRA,
                    WICBitmapCacheOnLoad,
                )?;
                let target = scene.factory.CreateWicBitmapRenderTarget(&bitmap, &props)?;
                let surface = Surface::new(&scene, &target)?;
                surface.draw(&scene, &target, partial)?;
                let mut pixels = vec![0u8; (width * height * 4) as usize];
                bitmap.CopyPixels(std::ptr::null(), width * 4, &mut pixels)?;
                for p in pixels.chunks_exact_mut(4) {
                    p.swap(0, 2);
                }
                image::save_buffer(
                    output.join(format!("direct-{dpi}-{variant}.png")),
                    &pixels,
                    width,
                    height,
                    image::ColorType::Rgba8,
                )?;
            }
            scene.cards = original;
            scene.icons = original_icons;
            scene.reference = original_reference;
            cases.push(serde_json::json!({"dpi":dpi,"render":crate::telemetry::samples(&timings)}));
        }
        let before = GetForegroundWindow();
        let mut native = OwnWindow::new(true)?;
        let corners = crate::window_style::review(native.hwnd.0)?;
        let mut timings = Vec::new();
        native.state.draw(native.hwnd)?;
        for _ in 0..24 {
            let at = Instant::now();
            native.state.draw(native.hwnd)?;
            timings.push(at.elapsed().as_secs_f64() * 1000.);
        }
        // Explicit cache recreation is not actual driver/device-loss coverage.
        native.state.surface = None;
        native.state.target = None;
        native.state.draw(native.hwnd)?;
        let styles = GetWindowLongPtrW(native.hwnd, GWL_EXSTYLE) as u32;
        let visible = IsWindowVisible(native.hwnd).as_bool();
        let foreground_unchanged = before == GetForegroundWindow();
        let cpu_start = crate::telemetry::cpu_ms();
        let start = Instant::now();
        let paints = native.state.paints;
        while start.elapsed().as_millis() < 800 {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, Some(native.hwnd), 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let cpu_end = crate::telemetry::cpu_ms();
        let cpu_delta = if cpu_start >= 0. && cpu_end >= cpu_start {
            Some(cpu_end - cpu_start)
        } else {
            None
        };
        let required = WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0;
        let flags = styles & required == required;
        if visible || !flags || native.state.error {
            return Err("hidden window invariant failed".into());
        }
        Ok(
            serde_json::json!({"offscreen_renderer":"wic_software_directwrite","title_corpus_checked":names.len(),"max_title_height":max_title_height,"title_font_size":20,"cases":cases,"corners":corners,"native_hidden":{"backend":native.state.backend,"render":crate::telemetry::samples(&timings),"noactivate_toolwindow_topmost":flags,"visible":visible,"foreground_unchanged_observed":foreground_unchanged,"idle_wall_ms":start.elapsed().as_secs_f64()*1000.,"idle_process_cpu_ms":cpu_delta,"idle_paints":native.state.paints-paints,"resource_recreation":true},"real_device_loss_verified":false,"live_overlay_verified":false}),
        )
    }
}
pub fn interactive() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let _com = Com::new()?;
    let window = OwnWindow::new(true)?;
    unsafe {
        let _ = ShowWindow(window.hwnd, SW_SHOWNOACTIVATE);
        while IsWindow(Some(window.hwnd)).as_bool() {
            let mut message = MSG::default();
            let status = GetMessageW(&mut message, None, 0, 0).0;
            if status == -1 {
                return Err(windows::core::Error::from_win32().into());
            }
            if status == 0 {
                break;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    Ok(())
}
