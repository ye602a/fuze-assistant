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
    core::{w, Interface, Result},
    Win32::{
        Foundation::*,
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dxgi::Common::*,
            Gdi::*,
            Imaging::*,
        },
        System::{Com::*, LibraryLoader::GetModuleHandleW, Threading::GetCurrentProcessId},
        UI::{HiDpi::*, WindowsAndMessaging::*},
    },
};
static GOOGLE_SANS_FLEX_BYTES: &[u8] = include_bytes!("../ui/assets/fonts/GoogleSansFlex.ttf");
const WIDTH: u32 = 760;
// The expanded offline inspector retains its established geometry. Production
// cards derive their smaller height from the modules that actually exist.
const HEIGHT: u32 = 440;
const TITLE_WIDTH: f32 = 154.;
const TITLE_HEIGHT: f32 = 64.;
const DETAIL_HEIGHT: u32 = 210;
// Frameless per-card crown geometry in 1080p logical game-UI pixels.
const CROWN_W_3: u32 = 1054;
const CROWN_W_4: u32 = 1448;
const CROWN_H: u32 = 170;
const CROWN_CARD_W: f32 = 320.;
const CROWN_CARD_Y: f32 = 44.;
const CROWN_CARD_H: f32 = 112.;
const CROWN_HANDLE_Y: f32 = 4.;
const CROWN_HANDLE_H: f32 = 22.;
const CROWN_ANIM_TIMER: usize = 74;
const CROWN_ANIM_MS: f32 = 380.;
// Riot-native Hextech petrol-obsidian + brushed gold + official teal palette.
const BG: u32 = 0x071419;
const PANEL: u32 = 0x0b1c23;
const GOLD: u32 = 0xc89b3c;
const GOLD_BRIGHT: u32 = 0xf5e8c8;
const GOLD_ANTIQUE: u32 = 0x785a28;
const TEXT: u32 = 0xedf4f6;
const MUTED: u32 = 0x8ea2ab;
const QUIET: u32 = 0x5c737d;
const LINE: u32 = 0x203740;
const CYAN: u32 = 0x28d4c5;
const CORAL: u32 = 0xd4746a;
const LAVENDER: u32 = 0xb695e8;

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
        Choice::Preferred => Some(("本组优选", GOLD_BRIGHT, 0x262012)),
        Choice::Conditional => Some(("留意搭配", CYAN, 0x0a2528)),
        Choice::NotAdvised => Some(("优先考虑其他卡", CORAL, 0x281619)),
        // A normal alternative or absent evidence does not need a repeated label.
        Choice::Optional | Choice::Insufficient => None,
    }
}

fn tier_diamond_palette(
    tier: fuze_data::contextual_advice::Tier,
) -> (&'static str, u32, u32, u32, u32) {
    // (letter, letter_fg, fill_bg, border_top, border_bot)
    use fuze_data::contextual_advice::Tier;
    match tier {
        Tier::S => ("S", 0xfff3d1, 0x1a160c, 0xf5e8c8, 0xc89b3c),
        Tier::A => ("A", 0x4df2e4, 0x071e20, 0x6bf0e5, 0x1ca89c),
        Tier::B => ("B", 0xdce6ec, 0x0e1b21, 0x98adb8, 0x4f646e),
        Tier::C => ("C", 0xf09288, 0x1d1114, 0xd4746a, 0x7a3834),
    }
}

/// Compress 35%..70% win rates across the full bar so practical differences stand out immediately.
fn win_bar_ratio(rate: f64) -> f32 {
    (((rate - 0.35) / 0.35) as f32).clamp(0.04, 1.0)
}

fn win_rate_colors(delta_points: Option<f64>, best: bool) -> (u32, u32, u32) {
    match delta_points {
        Some(d) if d >= 1.5 => (
            if best { GOLD_BRIGHT } else { CYAN },
            CYAN,
            if best { GOLD } else { CYAN },
        ),
        Some(d) if d <= -2.5 => (
            if best { TEXT } else { 0xeaa199 },
            CORAL,
            if best { GOLD } else { 0xa8524a },
        ),
        _ => (TEXT, MUTED, if best { GOLD } else { 0x4a636e }),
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
    color_a(rgb, 1.)
}
fn color_a(rgb: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((rgb >> 16) & 255) as f32 / 255.,
        g: ((rgb >> 8) & 255) as f32 / 255.,
        b: (rgb & 255) as f32 / 255.,
        a,
    }
}
fn lerp_rgb(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0., 1.);
    let ch = |shift: u32| -> u32 {
        let ca = ((a >> shift) & 255) as f32;
        let cb = ((b >> shift) & 255) as f32;
        (ca + (cb - ca) * t).round().clamp(0., 255.) as u32
    };
    (ch(16) << 16) | (ch(8) << 8) | ch(0)
}
fn parse_percent_rate(text: &str) -> Option<f64> {
    let trimmed = text.trim().strip_suffix('%')?;
    let pct: f64 = trimmed.parse().ok()?;
    (pct.is_finite() && (0.0..=100.0).contains(&pct)).then_some(pct / 100.0)
}
#[derive(Clone, Copy, Debug)]
struct SlotAnim {
    started: Instant,
    prev_win: Option<f64>,
    is_reroll_swap: bool,
}
unsafe fn linear_gradient_h(
    target: &ID2D1RenderTarget,
    left_x: f32,
    right_x: f32,
    stops: &[(f32, u32, f32)],
) -> Result<ID2D1LinearGradientBrush> {
    let raw: Vec<D2D1_GRADIENT_STOP> = stops
        .iter()
        .map(|&(position, rgb, alpha)| D2D1_GRADIENT_STOP {
            position,
            color: color_a(rgb, alpha),
        })
        .collect();
    let collection =
        target.CreateGradientStopCollection(&raw, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
    target.CreateLinearGradientBrush(
        &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: windows_numerics::Vector2 { X: left_x, Y: 0. },
            endPoint: windows_numerics::Vector2 { X: right_x, Y: 0. },
        },
        None,
        &collection,
    )
}
unsafe fn chamfered_path(
    factory: &ID2D1Factory,
    area: D2D_RECT_F,
    chamfer: f32,
) -> Result<ID2D1PathGeometry> {
    let path = factory.CreatePathGeometry()?;
    let sink = path.Open()?;
    let c = chamfer
        .min((area.right - area.left) * 0.45)
        .min((area.bottom - area.top) * 0.45)
        .max(0.);
    let (l, t, r, b) = (area.left, area.top, area.right, area.bottom);
    sink.BeginFigure(
        windows_numerics::Vector2 { X: l + c, Y: t },
        D2D1_FIGURE_BEGIN_FILLED,
    );
    for (x, y) in [
        (r - c, t),
        (r, t + c),
        (r, b - c),
        (r - c, b),
        (l + c, b),
        (l, b - c),
        (l, t + c),
    ] {
        sink.AddLine(windows_numerics::Vector2 { X: x, Y: y });
    }
    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
    sink.Close()?;
    Ok(path)
}
unsafe fn diamond_path(
    factory: &ID2D1Factory,
    cx: f32,
    cy: f32,
    radius: f32,
) -> Result<ID2D1PathGeometry> {
    let path = factory.CreatePathGeometry()?;
    let sink = path.Open()?;
    sink.BeginFigure(
        windows_numerics::Vector2 {
            X: cx,
            Y: cy - radius,
        },
        D2D1_FIGURE_BEGIN_FILLED,
    );
    for (x, y) in [(cx + radius, cy), (cx, cy + radius), (cx - radius, cy)] {
        sink.AddLine(windows_numerics::Vector2 { X: x, Y: y });
    }
    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
    sink.Close()?;
    Ok(path)
}
unsafe fn pointer_down_path(
    factory: &ID2D1Factory,
    cx: f32,
    top_y: f32,
    half_w: f32,
    height: f32,
) -> Result<ID2D1PathGeometry> {
    let path = factory.CreatePathGeometry()?;
    let sink = path.Open()?;
    sink.BeginFigure(
        windows_numerics::Vector2 {
            X: cx - half_w,
            Y: top_y,
        },
        D2D1_FIGURE_BEGIN_FILLED,
    );
    sink.AddLine(windows_numerics::Vector2 {
        X: cx + half_w,
        Y: top_y,
    });
    sink.AddLine(windows_numerics::Vector2 {
        X: cx,
        Y: top_y + height,
    });
    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
    sink.Close()?;
    Ok(path)
}
unsafe fn linear_gradient_v(
    target: &ID2D1RenderTarget,
    top_y: f32,
    bot_y: f32,
    stops: &[(f32, u32, f32)],
) -> Result<ID2D1LinearGradientBrush> {
    let raw: Vec<D2D1_GRADIENT_STOP> = stops
        .iter()
        .map(|&(position, rgb, alpha)| D2D1_GRADIENT_STOP {
            position,
            color: color_a(rgb, alpha),
        })
        .collect();
    let collection =
        target.CreateGradientStopCollection(&raw, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
    target.CreateLinearGradientBrush(
        &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: windows_numerics::Vector2 { X: 0., Y: top_y },
            endPoint: windows_numerics::Vector2 { X: 0., Y: bot_y },
        },
        None,
        &collection,
    )
}
struct CrownFormats {
    tier_letter: IDWriteTextFormat,
    tier_letter_compact: IDWriteTextFormat,
    card_title: IDWriteTextFormat,
    win_rate: IDWriteTextFormat,
    delta: IDWriteTextFormat,
    brand: IDWriteTextFormat,
    verdict: IDWriteTextFormat,
    meta: IDWriteTextFormat,
    sub_strip: IDWriteTextFormat,
    handle_zh: IDWriteTextFormat,
}
struct EmbeddedFont {
    dw: IDWriteFactory,
    loader: IDWriteInMemoryFontFileLoader,
    collection: IDWriteFontCollection,
}
impl Drop for EmbeddedFont {
    fn drop(&mut self) {
        unsafe {
            let _ = self.dw.UnregisterFontFileLoader(&self.loader);
        }
    }
}
unsafe fn load_google_sans_flex(dw: &IDWriteFactory) -> Option<EmbeddedFont> {
    let dw5: IDWriteFactory5 = dw.cast().ok()?;
    let loader = dw5.CreateInMemoryFontFileLoader().ok()?;
    dw5.RegisterFontFileLoader(&loader).ok()?;
    let build = (|| -> Result<IDWriteFontCollection> {
        let file = loader.CreateInMemoryFontFileReference(
            dw,
            GOOGLE_SANS_FLEX_BYTES.as_ptr().cast(),
            GOOGLE_SANS_FLEX_BYTES.len() as u32,
            None,
        )?;
        let builder = dw5.CreateFontSetBuilder()?;
        builder.AddFontFile(&file)?;
        let set = builder.CreateFontSet()?;
        let col1 = dw5.CreateFontCollectionFromFontSet(&set)?;
        col1.cast()
    })();
    match build {
        Ok(collection) => Some(EmbeddedFont {
            dw: dw.clone(),
            loader,
            collection,
        }),
        Err(_) => {
            let _ = dw5.UnregisterFontFileLoader(&loader);
            None
        }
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
    crown_mode: bool,
    reference: std::sync::Arc<crate::stage_cards::Comparison>,
    factory: ID2D1Factory,
    formats: Vec<IDWriteTextFormat>,
    crown_formats: CrownFormats,
    _embedded_font: Option<EmbeddedFont>,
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
    slot_anims: [Option<SlotAnim>; 4],
    anim_override: Option<f32>,
}
impl Scene {
    fn new() -> std::result::Result<Self, Box<dyn std::error::Error>> {
        Self::new_with_mode(false)
    }
    fn new_with_mode(crown_mode: bool) -> std::result::Result<Self, Box<dyn std::error::Error>> {
        unsafe {
            let factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let embedded_font = load_google_sans_flex(&dw);
            let make_latin = |size: f32, weight: DWRITE_FONT_WEIGHT| -> Result<IDWriteTextFormat> {
                let fmt = if let Some(ref font) = embedded_font {
                    dw.CreateTextFormat(
                        w!("Google Sans Flex"),
                        &font.collection,
                        weight,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        size,
                        w!("en-us"),
                    )?
                } else {
                    dw.CreateTextFormat(
                        w!("Segoe UI"),
                        None,
                        weight,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        size,
                        w!("en-us"),
                    )?
                };
                fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                Ok(fmt)
            };
            let make_cjk = |size: f32,
                            weight: DWRITE_FONT_WEIGHT,
                            align: DWRITE_TEXT_ALIGNMENT|
             -> Result<IDWriteTextFormat> {
                let fmt = dw.CreateTextFormat(
                    w!("Microsoft YaHei UI"),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("zh-cn"),
                )?;
                fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                fmt.SetTextAlignment(align)?;
                let trim = dw.CreateEllipsisTrimmingSign(&fmt)?;
                fmt.SetTrimming(
                    &DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        ..Default::default()
                    },
                    &trim,
                )?;
                Ok(fmt)
            };
            let tier_letter = make_latin(38., DWRITE_FONT_WEIGHT_BLACK)?;
            tier_letter.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            tier_letter.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            let tier_letter_compact = make_latin(23., DWRITE_FONT_WEIGHT_BLACK)?;
            tier_letter_compact.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            tier_letter_compact.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            let crown_formats = CrownFormats {
                tier_letter,
                tier_letter_compact,
                card_title: make_cjk(13.5, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                win_rate: make_latin(21.5, DWRITE_FONT_WEIGHT_BOLD)?,
                delta: make_latin(12.5, DWRITE_FONT_WEIGHT_SEMI_BOLD)?,
                brand: make_latin(10.5, DWRITE_FONT_WEIGHT_BOLD)?,
                verdict: make_cjk(
                    12.0,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    DWRITE_TEXT_ALIGNMENT_TRAILING,
                )?,
                meta: make_cjk(
                    10.5,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_TEXT_ALIGNMENT_TRAILING,
                )?,
                sub_strip: make_cjk(
                    11.,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                )?,
                handle_zh: make_cjk(
                    10.5,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                )?,
            };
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
                interactive: !crown_mode,
                crown_mode,
                reference: std::sync::Arc::new(Default::default()),
                factory,
                formats,
                crown_formats,
                _embedded_font: embedded_font,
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
                caption: if crown_mode {
                    String::new()
                } else {
                    "离线样例".into()
                },
                image_cache: Default::default(),
                icon_urls: Default::default(),
                dw,
                selected: None,
                detail: None,
                scroll: 0.,
                max_scroll: 0.,
                slot_anims: [None; 4],
                anim_override: None,
            })
        }
    }
    fn slot_anim_state(&self, index: usize) -> Option<(f32, Option<f64>, bool)> {
        let anim = self.slot_anims.get(index).copied().flatten()?;
        let t = self
            .anim_override
            .unwrap_or_else(|| anim.started.elapsed().as_secs_f32() * 1000. / CROWN_ANIM_MS);
        if t >= 1.0 {
            None
        } else {
            Some((t.clamp(0.0, 1.0), anim.prev_win, anim.is_reroll_swap))
        }
    }
    #[cfg(test)]
    fn has_active_anim(&self) -> bool {
        (0..self.slot_anims.len()).any(|i| self.slot_anim_state(i).is_some())
    }
    fn prune_finished_anims(&mut self) -> bool {
        let mut any_active = false;
        for slot in &mut self.slot_anims {
            if let Some(anim) = *slot {
                let t = self.anim_override.unwrap_or_else(|| {
                    anim.started.elapsed().as_secs_f32() * 1000. / CROWN_ANIM_MS
                });
                if t >= 1.0 {
                    *slot = None;
                } else {
                    any_active = true;
                }
            }
        }
        any_active
    }
    fn width(&self) -> u32 {
        if self.crown_mode {
            if self.cards.len() == 4 {
                CROWN_W_4
            } else {
                CROWN_W_3
            }
        } else {
            WIDTH + (self.cards.len() as u32 - 3) * 250
        }
    }
    fn crown_handle_note(&self) -> (String, u32) {
        if self.reference.suggest_reroll {
            let label = self
                .reference
                .reroll_advice
                .as_ref()
                .filter(|a| !a.label.is_empty())
                .map(|a| a.label.clone())
                .unwrap_or_else(|| "· 建议重随本轮".into());
            (label, CORAL)
        } else if !self.reference.enemy_summary.is_empty() {
            (format!("· {}", self.reference.enemy_summary), 0x7cebe0)
        } else if !self.caption.is_empty() {
            (self.caption.clone(), MUTED)
        } else {
            ("· 拖动微调".into(), MUTED)
        }
    }
    fn crown_handle_bounds(&self) -> (f32, f32) {
        let (note, _) = self.crown_handle_note();
        let chars = note.chars().count();
        let w = if self.reference.suggest_reroll || !self.reference.enemy_summary.is_empty() {
            (102. + chars as f32 * 10.2).clamp(186., 312.)
        } else if self.caption.is_empty() {
            152.
        } else if chars <= 8 {
            158.
        } else {
            240.
        };
        let left = (self.width() as f32 - w) * 0.5;
        (left, w)
    }
    fn crown_card_bounds(&self, index: usize) -> (f32, f32) {
        if self.cards.len() == 4 {
            (12. + index as f32 * 368., CROWN_CARD_W)
        } else {
            match index {
                0 => (12., 320.),
                1 => (366., 321.),
                _ => (721., 320.),
            }
        }
    }
    fn close_start(&self) -> f32 {
        if self.crown_mode {
            let (left, w) = self.crown_handle_bounds();
            left + w - 28.
        } else {
            self.width() as f32 - 40.
        }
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
        if self.crown_mode {
            return CROWN_H;
        }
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
    unsafe fn draw_text_fmt(
        &self,
        target: &ID2D1RenderTarget,
        format: &IDWriteTextFormat,
        text: &str,
        area: D2D_RECT_F,
        rgb: u32,
        alpha: f32,
    ) {
        self.brush.SetColor(&color_a(rgb, alpha));
        let utf16: Vec<u16> = text.encode_utf16().collect();
        target.DrawText(
            &utf16,
            format,
            &area,
            &self.brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_diamond_tier(
        &self,
        scene: &Scene,
        target: &ID2D1RenderTarget,
        cx: f32,
        cy: f32,
        radius: f32,
        letter: &str,
        fg: u32,
        fill: u32,
        border_top: u32,
        border_bot: u32,
        compact: bool,
        glow: bool,
    ) {
        if glow {
            for (dr, alpha) in [(3.2, 0.14), (1.6, 0.28)] {
                if let Ok(path) = diamond_path(&scene.factory, cx, cy, radius + dr) {
                    self.brush.SetColor(&color_a(border_top, alpha));
                    target.DrawGeometry(&path, &self.brush, 1.4, None);
                }
            }
        }
        if let Ok(outer) = diamond_path(&scene.factory, cx, cy, radius) {
            self.brush.SetColor(&color_a(fill, 0.96));
            target.FillGeometry(&outer, &self.brush, None);
            if let Ok(grad) = linear_gradient_v(
                target,
                cy - radius,
                cy + radius,
                &[(0., border_top, 1.), (1., border_bot, 1.)],
            ) {
                target.DrawGeometry(&outer, &grad, if compact { 1.5 } else { 2.2 }, None);
            } else {
                self.brush.SetColor(&color(border_top));
                target.DrawGeometry(&outer, &self.brush, if compact { 1.5 } else { 2.2 }, None);
            }
        }
        if radius >= 12. {
            if let Ok(inner) = diamond_path(&scene.factory, cx, cy, radius - 3.6) {
                self.brush.SetColor(&color_a(border_top, 0.36));
                target.DrawGeometry(&inner, &self.brush, 0.85, None);
            }
        }
        let fmt = if compact {
            &scene.crown_formats.tier_letter_compact
        } else {
            &scene.crown_formats.tier_letter
        };
        let box_r = if compact { radius + 12. } else { radius + 18. };
        let halo = if compact { 1.0 } else { 1.35 };
        let diag = halo * 0.72;
        for (ox, oy) in [
            (-halo, 0.),
            (halo, 0.),
            (0., -halo),
            (0., halo),
            (-diag, -diag),
            (diag, -diag),
            (-diag, diag),
            (diag, diag),
        ] {
            self.draw_text_fmt(
                target,
                fmt,
                letter,
                rect(
                    cx - box_r + ox,
                    cy - box_r - 0.5 + oy,
                    box_r * 2.,
                    box_r * 2.,
                ),
                0x040b0e,
                0.94,
            );
        }
        self.draw_text_fmt(
            target,
            fmt,
            letter,
            rect(cx - box_r, cy - box_r - 0.5, box_r * 2., box_r * 2.),
            fg,
            1.,
        );
    }
    unsafe fn draw(&self, scene: &Scene, target: &ID2D1RenderTarget, partial: bool) -> Result<()> {
        if scene.crown_mode {
            return self.draw_crowns(scene, target);
        }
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
                let (letter, fg, fill, b_top, b_bot) = tier_diamond_palette(tier);
                self.draw_diamond_tier(
                    scene,
                    target,
                    x + 221.,
                    51.,
                    10.5,
                    letter,
                    fg,
                    fill,
                    b_top,
                    b_bot,
                    true,
                    matches!(tier, fuze_data::contextual_advice::Tier::S),
                );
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
                self.rounded(
                    target,
                    rect(x + 14., y, 214., 24.),
                    4.,
                    0x1d1a10,
                    Some(0x524528),
                );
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
const WM_APP_REPAINT: u32 = WM_APP + 17;

#[derive(Clone, Copy, Debug, Default)]
struct CrownOffset {
    dx_norm: f64,
    dy_norm: f64,
}
impl CrownOffset {
    fn clamp(self) -> Self {
        Self {
            dx_norm: if self.dx_norm.is_finite() {
                self.dx_norm.clamp(-0.35, 0.35)
            } else {
                0.
            },
            dy_norm: if self.dy_norm.is_finite() {
                self.dy_norm.clamp(-0.05, 0.65)
            } else {
                0.
            },
        }
    }
    fn path() -> Option<std::path::PathBuf> {
        let base = std::env::var_os("LOCALAPPDATA")?;
        Some(
            std::path::PathBuf::from(base)
                .join("FuzeRustPreview")
                .join("crown-offset.json"),
        )
    }
    fn load(offline: bool) -> Self {
        if offline {
            return Self::default();
        }
        let Some(path) = Self::path() else {
            return Self::default();
        };
        let Ok(bytes) = std::fs::read(&path) else {
            return Self::default();
        };
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return Self::default();
        };
        Self {
            dx_norm: v.get("dx_norm").and_then(|n| n.as_f64()).unwrap_or(0.),
            dy_norm: v.get("dy_norm").and_then(|n| n.as_f64()).unwrap_or(0.),
        }
        .clamp()
    }
    fn save(self, offline: bool) {
        if offline {
            return;
        }
        let Some(path) = Self::path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let clamped = self.clamp();
        let body = serde_json::json!({
            "schema": 1,
            "dx_norm": clamped.dx_norm,
            "dy_norm": clamped.dy_norm,
        });
        if let Ok(bytes) = serde_json::to_vec(&body) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, &bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }
}

struct DibGuard {
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_bitmap: HGDIOBJ,
}
impl Drop for DibGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.mem_dc.is_invalid() {
                if !self.old_bitmap.is_invalid() {
                    let _ = SelectObject(self.mem_dc, self.old_bitmap);
                }
                if !self.bitmap.is_invalid() {
                    let _ = DeleteObject(self.bitmap.into());
                }
                let _ = DeleteDC(self.mem_dc);
            }
        }
    }
}
struct LayeredBuffer {
    dib: DibGuard,
    width: u32,
    height: u32,
    dc_target: ID2D1DCRenderTarget,
    surface: Option<Surface>,
}
impl LayeredBuffer {
    unsafe fn new(scene: &Scene, width: u32, height: u32) -> Result<Self> {
        let width = width.max(1);
        let height = height.max(1);
        let mem_dc = CreateCompatibleDC(None);
        if mem_dc.is_invalid() {
            return Err(windows::core::Error::from_win32());
        }
        let mut dib = DibGuard {
            mem_dc,
            bitmap: HBITMAP::default(),
            old_bitmap: HGDIOBJ::default(),
        };
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        dib.bitmap = CreateDIBSection(Some(dib.mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let old = SelectObject(dib.mem_dc, dib.bitmap.into());
        if old.is_invalid() || old.0 as isize == -1 {
            return Err(windows::core::Error::from_win32());
        }
        dib.old_bitmap = old;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.,
            dpiY: 96.,
            ..Default::default()
        };
        let dc_target = scene.factory.CreateDCRenderTarget(&props)?;
        let target: ID2D1RenderTarget = dc_target.cast()?;
        let surface = Surface::new(scene, &target)?;
        Ok(Self {
            dib,
            width,
            height,
            dc_target,
            surface: Some(surface),
        })
    }
}
struct Native {
    corners: Option<crate::window_style::Corners>,
    scene: Scene,
    target: Option<ID2D1HwndRenderTarget>,
    layered: Option<LayeredBuffer>,
    handle_layered: Option<LayeredBuffer>,
    handle_hwnd: Option<HWND>,
    canvas_hwnd: Option<HWND>,
    crown_offset: CrownOffset,
    offline: bool,
    consecutive_draw_errors: u8,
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
    fn new_with_mode(
        crown_mode: bool,
        offline: bool,
    ) -> std::result::Result<Self, Box<dyn std::error::Error>> {
        Ok(Self {
            scene: Scene::new_with_mode(crown_mode)?,
            corners: None,
            target: None,
            layered: None,
            handle_layered: None,
            handle_hwnd: None,
            canvas_hwnd: None,
            crown_offset: if crown_mode {
                CrownOffset::load(offline)
            } else {
                CrownOffset::default()
            },
            offline,
            consecutive_draw_errors: 0,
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
        if self.scene.crown_mode {
            return Ok(());
        }
        match self.draw_once(hwnd) {
            Err(error) if error.code() == D2DERR_RECREATE_TARGET => self.draw_once(hwnd),
            result => result,
        }
    }
    unsafe fn render_layered_once(
        scene: &Scene,
        slot: &mut Option<LayeredBuffer>,
        hwnd: HWND,
        handle_only: bool,
        has_separate_handle: bool,
    ) -> Result<LayeredPresent> {
        let mut bounds = RECT::default();
        GetWindowRect(hwnd, &mut bounds)?;
        let width = (bounds.right - bounds.left).max(1) as u32;
        let height = (bounds.bottom - bounds.top).max(1) as u32;
        let recreate = slot
            .as_ref()
            .is_none_or(|buf| buf.width != width || buf.height != height);
        if recreate {
            *slot = Some(LayeredBuffer::new(scene, width, height)?);
        }
        let buf = slot.as_mut().unwrap();
        let sub = RECT {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        buf.dc_target.BindDC(buf.dib.mem_dc, &sub)?;
        let target: ID2D1RenderTarget = buf.dc_target.cast()?;
        if buf.surface.is_none() {
            buf.surface = Some(Surface::new(scene, &target)?);
        }
        let surface = buf.surface.as_ref().unwrap();
        let draw_res = if handle_only {
            surface.draw_crown_handle_only(scene, &target)
        } else {
            surface.draw_crowns_with_options(scene, &target, !has_separate_handle)
        };
        if let Err(error) = draw_res {
            if error.code() == D2DERR_RECREATE_TARGET {
                *slot = None;
            }
            return Err(error);
        }
        Ok(LayeredPresent {
            hwnd,
            mem_dc: buf.dib.mem_dc,
            width: width as i32,
            height: height as i32,
        })
    }
    unsafe fn prepare_layered(&mut self, hwnd: HWND) -> Result<[Option<LayeredPresent>; 2]> {
        let has_handle = self.handle_hwnd.is_some();
        let mut main_res =
            Self::render_layered_once(&self.scene, &mut self.layered, hwnd, false, has_handle);
        if let Err(ref error) = main_res {
            if error.code() == D2DERR_RECREATE_TARGET {
                self.layered = None;
                main_res = Self::render_layered_once(
                    &self.scene,
                    &mut self.layered,
                    hwnd,
                    false,
                    has_handle,
                );
            }
        }
        let main_present = main_res?;
        let mut handle_present = None;
        if let Some(handle_hwnd) = self.handle_hwnd {
            let mut hres = Self::render_layered_once(
                &self.scene,
                &mut self.handle_layered,
                handle_hwnd,
                true,
                true,
            );
            if let Err(ref error) = hres {
                if error.code() == D2DERR_RECREATE_TARGET {
                    self.handle_layered = None;
                    hres = Self::render_layered_once(
                        &self.scene,
                        &mut self.handle_layered,
                        handle_hwnd,
                        true,
                        true,
                    );
                }
            }
            handle_present = Some(hres?);
        }
        Ok([Some(main_present), handle_present])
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
unsafe fn crown_monitor_geometry(
    monitor: &MONITORINFO,
    cards_len: usize,
    offset: CrownOffset,
    handle_bounds: (f32, f32),
) -> ((i32, i32, i32, i32), (i32, i32, i32, i32)) {
    let mon_w = (monitor.rcMonitor.right - monitor.rcMonitor.left).max(1) as u32;
    let mon_h = (monitor.rcMonitor.bottom - monitor.rcMonitor.top).max(1) as u32;
    let (origin_x, ui_w, ui_h) = fuze_contract::titles::ui_viewport(mon_w, mon_h);
    let origin_y = (f64::from(mon_h) - ui_h) / 2.;
    let scale_ui = ui_w / 1920.;
    let offset = offset.clamp();
    let (logical_x, logical_w) = if cards_len == 4 {
        (236., CROWN_W_4 as f64)
    } else {
        (433., CROWN_W_3 as f64)
    };
    let w = (logical_w * scale_ui).round().max(1.) as i32;
    let h = (CROWN_H as f64 * scale_ui).round().max(1.) as i32;
    let raw_x =
        monitor.rcMonitor.left as f64 + origin_x + logical_x * scale_ui + offset.dx_norm * ui_w;
    let raw_y = monitor.rcMonitor.top as f64 + origin_y + 18. * scale_ui + offset.dy_norm * ui_h;
    let cx = (raw_x.round() as i32).clamp(
        monitor.rcMonitor.left,
        (monitor.rcMonitor.right - w).max(monitor.rcMonitor.left),
    );
    let cy = (raw_y.round() as i32).clamp(
        monitor.rcMonitor.top,
        (monitor.rcMonitor.bottom - h).max(monitor.rcMonitor.top),
    );
    let (hx_log, hw_log) = handle_bounds;
    let hw = (hw_log as f64 * scale_ui).round().max(48.) as i32;
    let hh = ((CROWN_HANDLE_H + 2.) as f64 * scale_ui).round().max(18.) as i32;
    let hx = (cx as f64 + hx_log as f64 * scale_ui).round() as i32;
    let hy = (cy as f64 + (CROWN_HANDLE_Y - 1.) as f64 * scale_ui).round() as i32;
    (
        (cx, cy, w, h),
        (
            hx.clamp(
                monitor.rcMonitor.left,
                (monitor.rcMonitor.right - hw).max(monitor.rcMonitor.left),
            ),
            hy.clamp(
                monitor.rcMonitor.top,
                (monitor.rcMonitor.bottom - hh).max(monitor.rcMonitor.top),
            ),
            hw,
            hh,
        ),
    )
}
unsafe fn primary_monitor_info() -> Option<MONITORINFO> {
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
        Some(monitor)
    } else {
        None
    }
}
#[derive(Clone, Copy)]
struct LayeredPresent {
    hwnd: HWND,
    mem_dc: HDC,
    width: i32,
    height: i32,
}
unsafe fn show_window_pair(hwnd: HWND, handle_hwnd: Option<HWND>, show: bool) {
    if !show {
        KillTimer(Some(hwnd), CROWN_ANIM_TIMER).ok();
    }
    let cmd = if show { SW_SHOWNOACTIVATE } else { SW_HIDE };
    let _ = ShowWindow(hwnd, cmd);
    if let Some(h) = handle_hwnd {
        let _ = ShowWindow(h, cmd);
    }
}
unsafe fn client_animations_enabled() -> bool {
    let mut enabled: i32 = 1;
    SystemParametersInfoW(
        SPI_GETCLIENTAREAANIMATION,
        0,
        Some((&mut enabled as *mut i32).cast()),
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
    )
    .is_err()
        || enabled != 0
}
/// Present layered crown surfaces without holding `&mut Native` across `UpdateLayeredWindow` or `ShowWindow`.
unsafe fn present_layered_ptr(pointer: *mut Native, hwnd: HWND) {
    let prepared = { (&mut *pointer).prepare_layered(hwnd) };
    let mut ulw_res: Result<()> = Ok(());
    if let Ok(frames) = prepared {
        let src_pt = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        for frame in frames.into_iter().flatten() {
            let size = SIZE {
                cx: frame.width,
                cy: frame.height,
            };
            if let Err(err) = UpdateLayeredWindow(
                frame.hwnd,
                None,
                None,
                Some(&size),
                Some(frame.mem_dc),
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            ) {
                ulw_res = Err(err);
            }
        }
    }
    let hide_pair = {
        let s = &mut *pointer;
        match prepared.and(ulw_res) {
            Ok(()) => {
                s.backend = "layered_d2d_dc";
                s.consecutive_draw_errors = 0;
                None
            }
            Err(_) => {
                s.error = true;
                s.consecutive_draw_errors = s.consecutive_draw_errors.saturating_add(1);
                if s.consecutive_draw_errors >= 2 {
                    s.scene.slot_anims = [None; 4];
                    Some(s.handle_hwnd)
                } else {
                    None
                }
            }
        }
    };
    if let Some(handle_hwnd) = hide_pair {
        show_window_pair(hwnd, handle_hwnd, false);
    }
}
unsafe fn repaint_ptr(pointer: *mut Native, hwnd: HWND) {
    let crown_mode = (&*pointer).scene.crown_mode;
    if crown_mode {
        present_layered_ptr(pointer, hwnd);
    } else {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}
/// Inspect the live League of Legends game window's physical client rect and foreground eligibility.
unsafe fn active_game_viewport() -> Option<(RECT, bool)> {
    game_viewport(FindWindowW(w!("RiotWindowClass"), None).ok()?)
}

unsafe fn game_viewport(game_hwnd: HWND) -> Option<(RECT, bool)> {
    if game_hwnd.0.is_null() || !IsWindow(Some(game_hwnd)).as_bool() {
        return None;
    }
    if IsIconic(game_hwnd).as_bool() {
        return Some((RECT::default(), false));
    }
    let mut client = RECT::default();
    if GetClientRect(game_hwnd, &mut client).is_err() {
        return None;
    }
    let w = client.right - client.left;
    let h = client.bottom - client.top;
    if w < 640 || h < 480 {
        return None;
    }
    let mut tl = POINT {
        x: client.left,
        y: client.top,
    };
    let mut br = POINT {
        x: client.right,
        y: client.bottom,
    };
    if !ClientToScreen(game_hwnd, &mut tl).as_bool()
        || !ClientToScreen(game_hwnd, &mut br).as_bool()
    {
        return None;
    }
    let rect = RECT {
        left: tl.x,
        top: tl.y,
        right: br.x,
        bottom: br.y,
    };
    let fg = GetForegroundWindow();
    let foreground_ok = if fg == game_hwnd {
        true
    } else if !fg.0.is_null() {
        let mut fg_pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut fg_pid));
        fg_pid == GetCurrentProcessId()
    } else {
        false
    };
    Some((rect, foreground_ok))
}
unsafe fn crown_target_monitor(
    hwnd: Option<HWND>,
    handle_hwnd: Option<HWND>,
    prefer_game_monitor: bool,
) -> Option<MONITORINFO> {
    if prefer_game_monitor {
        if let Some((rc, _)) = active_game_viewport() {
            if rc.right - rc.left >= 640 && rc.bottom - rc.top >= 480 {
                return Some(MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    rcMonitor: rc,
                    rcWork: rc,
                    dwFlags: 0,
                });
            }
        }
        if let Some((left, top, right, bottom)) = fuze_worker_host::game_monitor_rect() {
            if right > left && bottom > top {
                let mut monitor = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let center = POINT {
                    x: left + (right - left) / 2,
                    y: top + (bottom - top) / 2,
                };
                if GetMonitorInfoW(
                    MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST),
                    &mut monitor,
                )
                .as_bool()
                {
                    return Some(monitor);
                }
                let rc = RECT {
                    left,
                    top,
                    right,
                    bottom,
                };
                return Some(MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    rcMonitor: rc,
                    rcWork: rc,
                    dwFlags: 0,
                });
            }
        }
    }
    if let Some(target_hwnd) = handle_hwnd.or(hwnd) {
        let mut monitor = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(
            MonitorFromWindow(target_hwnd, MONITOR_DEFAULTTOPRIMARY),
            &mut monitor,
        )
        .as_bool()
        {
            return Some(monitor);
        }
    }
    primary_monitor_info()
}
unsafe fn size_crown_windows(
    hwnd: HWND,
    handle_hwnd: Option<HWND>,
    cards_len: usize,
    offset: CrownOffset,
    handle_bounds: (f32, f32),
    prefer_game_monitor: bool,
) {
    // Anchor to the active game window's monitor (multi-monitor aware) when live,
    // falling back cleanly to the handle's current display or the primary monitor.
    let Some(monitor) = crown_target_monitor(Some(hwnd), handle_hwnd, prefer_game_monitor) else {
        return;
    };
    let ((cx, cy, cw, ch), (hx, hy, hw, hh)) =
        crown_monitor_geometry(&monitor, cards_len, offset, handle_bounds);
    let _ = SetWindowPos(hwnd, None, cx, cy, cw, ch, SWP_NOACTIVATE | SWP_NOZORDER);
    if let Some(h_hwnd) = handle_hwnd {
        let _ = SetWindowPos(h_hwnd, None, hx, hy, hw, hh, SWP_NOACTIVATE | SWP_NOZORDER);
    }
}
unsafe fn size_to_content_params(
    hwnd: HWND,
    handle_hwnd: Option<HWND>,
    crown_mode: bool,
    cards_len: usize,
    offset: CrownOffset,
    handle_bounds: (f32, f32),
    width: u32,
    base_height: u32,
    expanded: bool,
    prefer_game_monitor: bool,
) {
    if crown_mode {
        size_crown_windows(
            hwnd,
            handle_hwnd,
            cards_len,
            offset,
            handle_bounds,
            prefer_game_monitor,
        );
        return;
    }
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
    let height = base_height + if expanded { DETAIL_HEIGHT } else { 0 };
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
#[derive(Clone, Copy)]
struct SizeSnapshot {
    handle_hwnd: Option<HWND>,
    crown_mode: bool,
    cards_len: usize,
    offset: CrownOffset,
    handle_bounds: (f32, f32),
    width: u32,
    base_height: u32,
    expanded: bool,
    prefer_game_monitor: bool,
}
impl SizeSnapshot {
    fn from(state: &Native, expanded: bool) -> Self {
        Self {
            handle_hwnd: state.handle_hwnd,
            crown_mode: state.scene.crown_mode,
            cards_len: state.scene.cards.len(),
            offset: state.crown_offset,
            handle_bounds: state.scene.crown_handle_bounds(),
            width: state.scene.width(),
            base_height: state.scene.base_height(),
            expanded,
            prefer_game_monitor: !state.offline,
        }
    }
    /// Apply window sizing with ZERO live borrow of `Native` across `SetWindowPos`.
    unsafe fn apply(self, hwnd: HWND) {
        size_to_content_params(
            hwnd,
            self.handle_hwnd,
            self.crown_mode,
            self.cards_len,
            self.offset,
            self.handle_bounds,
            self.width,
            self.base_height,
            self.expanded,
            self.prefer_game_monitor,
        );
    }
}
enum ClickEffect {
    None,
    HideAll(Option<HWND>),
    DestroyAll(Option<HWND>),
    Invalidate,
    Resize {
        handle_hwnd: Option<HWND>,
        crown_mode: bool,
        cards_len: usize,
        offset: CrownOffset,
        handle_bounds: (f32, f32),
        width: u32,
        base_height: u32,
        expanded: bool,
    },
}
unsafe fn handle_click_state(state: &mut Native, x: f32, y: f32) -> ClickEffect {
    if state.scene.crown_mode {
        let (hx, hw) = state.scene.crown_handle_bounds();
        if x >= hx + hw - 28. && x <= hx + hw && y <= CROWN_HANDLE_Y + CROWN_HANDLE_H + 6. {
            if state.managed {
                state.dismissed = true;
                return ClickEffect::HideAll(state.handle_hwnd);
            } else {
                return ClickEffect::DestroyAll(state.handle_hwnd);
            }
        }
        return ClickEffect::None;
    }
    if x >= state.scene.close_start() && x <= state.scene.width() as f32 && y < 30. {
        if state.managed {
            state.dismissed = true;
            ClickEffect::HideAll(state.handle_hwnd)
        } else {
            ClickEffect::DestroyAll(state.handle_hwnd)
        }
    } else if state.scene.selected.is_some()
        && (350. + state.scene.detail_offset()..373. + state.scene.detail_offset()).contains(&y)
        && (609. ..749.).contains(&x)
    {
        let delta = if x < 679. { -100. } else { 100. };
        state.scene.scroll = (state.scene.scroll + delta).clamp(0., state.scene.max_scroll);
        ClickEffect::Invalidate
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
            ClickEffect::Resize {
                handle_hwnd: state.handle_hwnd,
                crown_mode: state.scene.crown_mode,
                cards_len: state.scene.cards.len(),
                offset: state.crown_offset,
                handle_bounds: state.scene.crown_handle_bounds(),
                width: state.scene.width(),
                base_height: state.scene.base_height(),
                expanded: state.scene.selected.is_some(),
            }
        } else {
            ClickEffect::None
        }
    } else {
        ClickEffect::None
    }
}
unsafe fn apply_click_effect(hwnd: HWND, effect: ClickEffect) {
    match effect {
        ClickEffect::None => {}
        ClickEffect::HideAll(handle) => {
            show_window_pair(hwnd, handle, false);
        }
        ClickEffect::DestroyAll(handle) => {
            if let Some(h) = handle {
                let _ = DestroyWindow(h);
            }
            let _ = DestroyWindow(hwnd);
        }
        ClickEffect::Invalidate => {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        ClickEffect::Resize {
            handle_hwnd,
            crown_mode,
            cards_len,
            offset,
            handle_bounds,
            width,
            base_height,
            expanded,
        } => {
            size_to_content_params(
                hwnd,
                handle_hwnd,
                crown_mode,
                cards_len,
                offset,
                handle_bounds,
                width,
                base_height,
                expanded,
                false,
            );
        }
    }
}
/// Dedicated interactive micro-handle window procedure for crown mode.
/// The main crown canvas uses WS_EX_TRANSPARENT for true OS-level cross-process click-through.
unsafe extern "system" fn handle_procedure(
    hwnd: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let create = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
    }
    let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Native;
    if pointer.is_null() {
        return DefWindowProcW(hwnd, message, wp, lp);
    }
    match message {
        WM_NCHITTEST => {
            let hw = { (&*pointer).scene.crown_handle_bounds().1 };
            let mut bounds = RECT::default();
            let _ = GetWindowRect(hwnd, &mut bounds);
            let scale = (bounds.right - bounds.left).max(1) as f32 / hw.max(1.);
            let x = (((lp.0 & 0xffff) as u16 as i16) as i32 - bounds.left) as f32 / scale;
            return LRESULT(if x >= hw - 28. {
                HTCLIENT as isize
            } else {
                HTCAPTION as isize
            });
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_MOVE => {
            // Keep the click-through crown canvas locked beneath the dragged handle in real time.
            let sync = {
                let s = &*pointer;
                s.canvas_hwnd
                    .map(|canvas| (canvas, s.scene.crown_handle_bounds()))
            };
            if let Some((canvas, (hx_log, hw_log))) = sync {
                let mut hb = RECT::default();
                if GetWindowRect(hwnd, &mut hb).is_ok() {
                    let scale = (hb.right - hb.left).max(1) as f64 / hw_log.max(1.) as f64;
                    let cx = (hb.left as f64 - hx_log as f64 * scale).round() as i32;
                    let cy = (hb.top as f64 - (CROWN_HANDLE_Y - 1.) as f64 * scale).round() as i32;
                    let _ = SetWindowPos(
                        canvas,
                        None,
                        cx,
                        cy,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                    );
                }
            }
            LRESULT(0)
        }
        WM_EXITSIZEMOVE => {
            let mut hb = RECT::default();
            let mut monitor = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetWindowRect(hwnd, &mut hb).is_ok()
                && GetMonitorInfoW(
                    MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY),
                    &mut monitor,
                )
                .as_bool()
            {
                let mon_w = (monitor.rcMonitor.right - monitor.rcMonitor.left).max(1) as u32;
                let mon_h = (monitor.rcMonitor.bottom - monitor.rcMonitor.top).max(1) as u32;
                let (origin_x, ui_w, ui_h) = fuze_contract::titles::ui_viewport(mon_w, mon_h);
                let origin_y = (f64::from(mon_h) - ui_h) / 2.;
                let scale_ui = ui_w / 1920.;
                let (canvas, cards_len, handle_bounds, offset) = {
                    let s = &mut *pointer;
                    let (hx_log, _) = s.scene.crown_handle_bounds();
                    let logical_x = if s.scene.cards.len() == 4 { 236. } else { 433. };
                    let default_hx = monitor.rcMonitor.left as f64
                        + origin_x
                        + (logical_x + hx_log as f64) * scale_ui;
                    let default_hy = monitor.rcMonitor.top as f64
                        + origin_y
                        + (18. + (CROWN_HANDLE_Y - 1.) as f64) * scale_ui;
                    let new_offset = CrownOffset {
                        dx_norm: (hb.left as f64 - default_hx) / ui_w.max(1.),
                        dy_norm: (hb.top as f64 - default_hy) / ui_h.max(1.),
                    }
                    .clamp();
                    s.crown_offset = new_offset;
                    s.position_dirty = true;
                    (
                        s.canvas_hwnd,
                        s.scene.cards.len(),
                        s.scene.crown_handle_bounds(),
                        new_offset,
                    )
                };
                if let Some(canvas) = canvas {
                    size_crown_windows(canvas, Some(hwnd), cards_len, offset, handle_bounds, false);
                    let _ = PostMessageW(Some(canvas), WM_APP_REPAINT, WPARAM(0), LPARAM(0));
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (hw, managed, canvas) = {
                let s = &*pointer;
                (s.scene.crown_handle_bounds().1, s.managed, s.canvas_hwnd)
            };
            let mut bounds = RECT::default();
            let _ = GetClientRect(hwnd, &mut bounds);
            let scale = (bounds.right - bounds.left).max(1) as f32 / hw.max(1.);
            let x = ((lp.0 & 0xffff) as u16 as i16) as f32 / scale;
            if x >= hw - 28. {
                if managed {
                    {
                        let s = &mut *pointer;
                        s.dismissed = true;
                        s.scene.slot_anims = [None; 4];
                    }
                    if let Some(c) = canvas {
                        show_window_pair(c, Some(hwnd), false);
                    } else {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                } else {
                    if let Some(c) = canvas {
                        KillTimer(Some(c), CROWN_ANIM_TIMER).ok();
                        let _ = DestroyWindow(c);
                    }
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let (managed, canvas) = {
                let s = &*pointer;
                (s.managed, s.canvas_hwnd)
            };
            if managed {
                {
                    let s = &mut *pointer;
                    s.dismissed = true;
                    s.scene.slot_anims = [None; 4];
                }
                if let Some(c) = canvas {
                    show_window_pair(c, Some(hwnd), false);
                } else {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, message, wp, lp)
            }
        }
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            BeginPaint(hwnd, &mut paint);
            let _ = EndPaint(hwnd, &paint);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DefWindowProcW(hwnd, message, wp, lp)
        }
        _ => DefWindowProcW(hwnd, message, wp, lp),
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
    // IMPORTANT: Never hold `&mut Native` across Win32 calls (SetWindowPos, ShowWindow,
    // DestroyWindow, UpdateLayeredWindow) that synchronously re-enter `procedure`!
    match message {
        WM_NCHITTEST => {
            let (crown_mode, width, close_start, interactive) = {
                let s = &*pointer;
                (
                    s.scene.crown_mode,
                    s.scene.width(),
                    s.scene.close_start(),
                    s.scene.interactive,
                )
            };
            if crown_mode {
                return LRESULT(HTTRANSPARENT as isize);
            }
            let mut bounds = RECT::default();
            let _ = GetWindowRect(hwnd, &mut bounds);
            let scale = (bounds.right - bounds.left).max(1) as f32 / width as f32;
            let x = (((lp.0 & 0xffff) as u16 as i16) as i32 - bounds.left) as f32 / scale;
            let y = ((((lp.0 >> 16) & 0xffff) as u16 as i16) as i32 - bounds.top) as f32 / scale;
            return LRESULT(
                if (0. ..close_start).contains(&x) && (0. ..30.).contains(&y) {
                    HTCAPTION as isize
                } else if !interactive && !(x >= close_start && x <= width as f32 && y < 30.) {
                    HTTRANSPARENT as isize
                } else {
                    HTCLIENT as isize
                },
            );
        }
        WM_EXITSIZEMOVE => {
            let (
                handle_hwnd,
                crown_mode,
                cards_len,
                offset,
                handle_bounds,
                width,
                base_height,
                expanded,
            ) = {
                let s = &mut *pointer;
                s.position_dirty = true;
                (
                    s.handle_hwnd,
                    s.scene.crown_mode,
                    s.scene.cards.len(),
                    s.crown_offset,
                    s.scene.crown_handle_bounds(),
                    s.scene.width(),
                    s.scene.base_height(),
                    s.scene.selected.is_some(),
                )
            };
            size_to_content_params(
                hwnd,
                handle_hwnd,
                crown_mode,
                cards_len,
                offset,
                handle_bounds,
                width,
                base_height,
                expanded,
                false,
            );
            if crown_mode {
                let _ = PostMessageW(Some(hwnd), WM_APP_REPAINT, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            let crown_mode = {
                let s = &mut *pointer;
                s.surface = None;
                s.target = None;
                s.layered = None;
                s.handle_layered = None;
                s.recover = true;
                s.scene.crown_mode
            };
            if crown_mode {
                let _ = PostMessageW(Some(hwnd), WM_APP_REPAINT, WPARAM(0), LPARAM(0));
            } else {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_APP_REPAINT => {
            let crown_mode = (&*pointer).scene.crown_mode;
            if crown_mode {
                present_layered_ptr(pointer, hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let invalidate = {
                let s = &mut *pointer;
                if s.scene.interactive && s.scene.selected.is_some() {
                    let steps = ((wp.0 >> 16) as u16 as i16) as f32 / 120.;
                    s.scene.scroll = (s.scene.scroll - steps * 42.).clamp(0., s.scene.max_scroll);
                    true
                } else {
                    false
                }
            };
            if invalidate {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == CROWN_ANIM_TIMER => {
            let (still_active, crown_mode) = {
                let s = &mut *pointer;
                (s.scene.prune_finished_anims(), s.scene.crown_mode)
            };
            if !still_active || !crown_mode {
                KillTimer(Some(hwnd), CROWN_ANIM_TIMER).ok();
            }
            if crown_mode {
                present_layered_ptr(pointer, hwnd);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == 73 => {
            let hide = {
                let s = &mut *pointer;
                if s.deadline.is_some_and(|t| Instant::now() >= t) {
                    s.scene.slot_anims = [None; 4];
                    Some(s.handle_hwnd)
                } else {
                    None
                }
            };
            if let Some(handle) = hide {
                KillTimer(Some(hwnd), 73).ok();
                show_window_pair(hwnd, handle, false);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let managed = {
                let s = &mut *pointer;
                if s.managed {
                    s.dismissed = true;
                    s.scene.slot_anims = [None; 4];
                    Some(s.handle_hwnd)
                } else {
                    None
                }
            };
            if let Some(handle) = managed {
                show_window_pair(hwnd, handle, false);
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, message, wp, lp)
            }
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            BeginPaint(hwnd, &mut paint);
            {
                let s = &mut *pointer;
                s.paints += 1;
                if !s.scene.crown_mode && s.draw(hwnd).is_err() {
                    s.error = true;
                }
            }
            let _ = EndPaint(hwnd, &paint);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let area = *(lp.0 as *const RECT);
            let (
                handle_hwnd,
                crown_mode,
                cards_len,
                offset,
                handle_bounds,
                width,
                base_height,
                expanded,
            ) = {
                let s = &mut *pointer;
                s.surface = None;
                s.target = None;
                s.layered = None;
                s.handle_layered = None;
                s.position_dirty = true;
                (
                    s.handle_hwnd,
                    s.scene.crown_mode,
                    s.scene.cards.len(),
                    s.crown_offset,
                    s.scene.crown_handle_bounds(),
                    s.scene.width(),
                    s.scene.base_height(),
                    s.scene.selected.is_some(),
                )
            };
            if !crown_mode {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    area.left,
                    area.top,
                    area.right - area.left,
                    area.bottom - area.top,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                );
            }
            size_to_content_params(
                hwnd,
                handle_hwnd,
                crown_mode,
                cards_len,
                offset,
                handle_bounds,
                width,
                base_height,
                expanded,
                false,
            );
            if crown_mode {
                let _ = PostMessageW(Some(hwnd), WM_APP_REPAINT, WPARAM(0), LPARAM(0));
            } else {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            let crown_mode = {
                let s = &mut *pointer;
                if let Some(style) = &mut s.corners {
                    style.resize(hwnd.0);
                }
                if !s.scene.crown_mode {
                    if let Some(target) = &s.target {
                        if target
                            .Resize(&D2D_SIZE_U {
                                width: (lp.0 as u32 & 0xffff).max(1),
                                height: ((lp.0 as u32 >> 16) & 0xffff).max(1),
                            })
                            .is_err()
                        {
                            s.surface = None;
                            s.target = None;
                        }
                    }
                }
                s.scene.crown_mode
            };
            if crown_mode {
                let _ = PostMessageW(Some(hwnd), WM_APP_REPAINT, WPARAM(0), LPARAM(0));
            } else {
                // Resize discards the render target contents, even when the frame is unchanged.
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (crown_mode, interactive, width, close_start) = {
                let s = &*pointer;
                (
                    s.scene.crown_mode,
                    s.scene.interactive,
                    s.scene.width(),
                    s.scene.close_start(),
                )
            };
            if !crown_mode {
                let (x, y) = logical_point(hwnd, lp, width);
                if interactive || (x >= close_start && x <= width as f32 && y < 30.) {
                    let effect = { handle_click_state(&mut *pointer, x, y) };
                    apply_click_effect(hwnd, effect);
                }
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
    handle_hwnd: Option<HWND>,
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
        Self::new_with_mode(offline, false)
    }
    fn new_with_mode(
        offline: bool,
        crown_mode: bool,
    ) -> std::result::Result<Self, Box<dyn std::error::Error>> {
        unsafe {
            let mut state = Box::new(Native::new_with_mode(crown_mode, offline)?);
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
            let mut ex_style = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
            if crown_mode {
                // WS_EX_LAYERED | WS_EX_TRANSPARENT gives true OS-level cross-process click-through to the game.
                ex_style |= WS_EX_LAYERED | WS_EX_TRANSPARENT;
            }
            let init_w = if crown_mode { CROWN_W_3 } else { WIDTH } as i32;
            let init_h = if crown_mode { CROWN_H } else { HEIGHT } as i32;
            let state_ptr: *mut Native = &mut *state;
            let hwnd = CreateWindowExW(
                ex_style,
                w!("FuzeIsolatedD2DProbe"),
                if offline {
                    w!("符择 · 离线三卡预览")
                } else {
                    w!("符择 · 海克斯推荐")
                },
                WS_POPUP,
                40,
                40,
                init_w,
                init_h,
                None,
                None,
                Some(instance.into()),
                Some(state_ptr.cast()),
            )?;
            let handle_hwnd = if crown_mode {
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(handle_procedure),
                    hInstance: instance.into(),
                    lpszClassName: w!("FuzeCrownHandle"),
                    hCursor: LoadCursorW(None, IDC_ARROW)?,
                    ..Default::default()
                });
                match CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                    w!("FuzeCrownHandle"),
                    w!("符择 · 浮窗控制条"),
                    WS_POPUP,
                    40,
                    40,
                    160,
                    26,
                    None,
                    None,
                    Some(instance.into()),
                    Some(state_ptr.cast()),
                ) {
                    Ok(h) => Some(h),
                    Err(e) => {
                        let _ = DestroyWindow(hwnd);
                        return Err(e.into());
                    }
                }
            } else {
                None
            };
            state.canvas_hwnd = Some(hwnd);
            state.handle_hwnd = handle_hwnd;
            let mut window = Self {
                hwnd,
                handle_hwnd,
                state,
                _dpi: dpi,
                memory: fuze_worker_host::window_memory::Memory::new("direct-cards", offline),
            };
            // This is our own non-activating overlay HWND, never a game window.
            if !offline || crown_mode {
                window.state.scene.interactive = false;
            }
            if !offline {
                // Our recommendation must not be read back as game title text when dragged
                // over a card. Never applies display affinity to the game or another process.
                let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
                if let Some(h) = handle_hwnd {
                    let _ = SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE);
                }
            }
            if !crown_mode {
                window.state.corners = Some(crate::window_style::Corners::new(hwnd.0, true));
            }
            if crown_mode {
                if let Some(monitor) = crown_target_monitor(Some(hwnd), handle_hwnd, !offline) {
                    let ((cx, cy, cw, ch), (hx, hy, hw, hh)) = crown_monitor_geometry(
                        &monitor,
                        window.state.scene.cards.len(),
                        window.state.crown_offset,
                        window.state.scene.crown_handle_bounds(),
                    );
                    SetWindowPos(hwnd, None, cx, cy, cw, ch, SWP_NOACTIVATE | SWP_NOZORDER)?;
                    if let Some(h) = handle_hwnd {
                        SetWindowPos(h, None, hx, hy, hw, hh, SWP_NOACTIVATE | SWP_NOZORDER)?;
                    }
                }
                present_layered_ptr(window.state.as_mut() as *mut Native, hwnd);
            } else {
                let (default_x, default_y, win_w, win_h) = if let Some(monitor) =
                    primary_monitor_info()
                {
                    let scale = GetDpiForWindow(hwnd) as f32 / 96.;
                    let ww = (WIDTH as f32 * scale) as i32;
                    let wh = (window.state.scene.base_height() as f32 * scale) as i32;
                    let mon_w = (monitor.rcMonitor.right - monitor.rcMonitor.left).max(1) as u32;
                    let mon_h = (monitor.rcMonitor.bottom - monitor.rcMonitor.top).max(1) as u32;
                    let (origin_x, ui_w, ui_h) = fuze_contract::titles::ui_viewport(mon_w, mon_h);
                    let origin_y = (f64::from(mon_h) - ui_h) / 2.;
                    let cx = monitor.rcMonitor.left as f64 + origin_x + ui_w / 2.;
                    let x = (cx - ww as f64 / 2.).round() as i32;
                    let y = (monitor.rcMonitor.top as f64 + origin_y + ui_h * 0.015).round() as i32;
                    (
                        x.clamp(
                            monitor.rcWork.left,
                            (monitor.rcWork.right - ww).max(monitor.rcWork.left),
                        ),
                        y.clamp(
                            monitor.rcWork.top,
                            (monitor.rcWork.bottom - wh).max(monitor.rcWork.top),
                        ),
                        ww,
                        wh,
                    )
                } else {
                    (40, 40, init_w, init_h)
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
                let snap = SizeSnapshot::from(&window.state, false);
                snap.apply(hwnd);
            }
            Ok(window)
        }
    }
}
impl Drop for OwnWindow {
    fn drop(&mut self) {
        unsafe {
            if self.state.scene.crown_mode {
                if self.state.position_dirty {
                    self.state.crown_offset.save(self.state.offline);
                }
                if let Some(h) = self.handle_hwnd.take() {
                    if IsWindow(Some(h)).as_bool() {
                        let _ = DestroyWindow(h);
                    }
                }
                if IsWindow(Some(self.hwnd)).as_bool() {
                    let _ = DestroyWindow(self.hwnd);
                }
            } else if IsWindow(Some(self.hwnd)).as_bool() {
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
        let prev_handle_w = scene.crown_handle_bounds().1;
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
            if previous_height != self.window.state.scene.base_height()
                || (self.window.state.scene.crown_mode
                    && (prev_handle_w - self.window.state.scene.crown_handle_bounds().1).abs() > 1.)
            {
                let snap = SizeSnapshot::from(
                    &self.window.state,
                    self.window.state.scene.selected.is_some(),
                );
                snap.apply(self.window.hwnd);
            }
            repaint_ptr(self.window.state.as_mut() as *mut Native, self.window.hwnd);
        }
        self.request_art();
        Ok(())
    }
    pub fn new(offline: bool) -> std::result::Result<Self, Box<dyn std::error::Error>> {
        Self::new_with_mode(offline, false)
    }
    pub fn new_crown(offline: bool) -> std::result::Result<Self, Box<dyn std::error::Error>> {
        Self::new_with_mode(offline, true)
    }
    fn new_with_mode(
        offline: bool,
        crown_mode: bool,
    ) -> std::result::Result<Self, Box<dyn std::error::Error>> {
        let com = Com::new()?;
        let mut window = OwnWindow::new_with_mode(offline, crown_mode)?;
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
                let snap = SizeSnapshot::from(
                    &self.window.state,
                    self.window.state.scene.selected.is_some(),
                );
                snap.apply(self.window.hwnd);
                if self.window.state.scene.crown_mode {
                    repaint_ptr(self.window.state.as_mut() as *mut Native, self.window.hwnd);
                } else {
                    self.window.state.position_dirty = true;
                }
            }
            // Keep live crown anchored to the game client area and auto-hide on Alt+Tab/minimize.
            if !self.offline
                && !self.preview_mode
                && self.window.state.scene.crown_mode
                && self.frame.is_some()
                && !self.window.state.dismissed
            {
                let expired = self
                    .window
                    .state
                    .deadline
                    .is_some_and(|t| Instant::now() >= t);
                let fg_ok = active_game_viewport().map_or(true, |(_, ok)| ok);
                let should_show = !expired && fg_ok;
                let is_vis = IsWindowVisible(self.window.hwnd).as_bool();
                if is_vis != should_show {
                    let handle = self.window.state.handle_hwnd;
                    if should_show {
                        let snap = SizeSnapshot::from(&self.window.state, false);
                        snap.apply(self.window.hwnd);
                        repaint_ptr(self.window.state.as_mut() as *mut Native, self.window.hwnd);
                    }
                    show_window_pair(self.window.hwnd, handle, should_show);
                }
            }
            if self.window.state.position_dirty {
                self.window.state.position_dirty = false;
                if self.window.state.scene.crown_mode {
                    self.window
                        .state
                        .crown_offset
                        .save(self.window.state.offline);
                } else {
                    self.window.memory.remember_fixed(
                        self.window.hwnd.0,
                        self.window.state.scene.width(),
                        self.window.state.scene.base_height(),
                    );
                }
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
                let snap = SizeSnapshot::from(&self.window.state, false);
                let handle = self.window.state.handle_hwnd;
                self.window.state.scene.slot_anims = [None; 4];
                snap.apply(self.window.hwnd);
                KillTimer(Some(self.window.hwnd), 73).ok();
                show_window_pair(self.window.hwnd, handle, false);
            }
            return Ok(true);
        };
        let previous_width = self.window.state.scene.width();
        let previous_height = self.window.state.scene.base_height();
        let previous_handle_w = self.window.state.scene.crown_handle_bounds().1;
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
                let mut anim_started = false;
                if scene.crown_mode && unsafe { client_animations_enabled() } {
                    let now = Instant::now();
                    for i in 0..cards.len().min(4) {
                        let new_id = cards[i].id;
                        let prev_card = scene.cards.get(i);
                        let prev_id = prev_card.and_then(|c| c.id);
                        if new_id.is_some() && new_id != prev_id {
                            let prev_win = scene
                                .reference
                                .history
                                .get(i)
                                .and_then(|h| h.rate.map(|r| r.value))
                                .or_else(|| prev_card.and_then(|c| parse_percent_rate(&c.win)));
                            scene.slot_anims[i] = Some(SlotAnim {
                                started: now,
                                prev_win,
                                is_reroll_swap: prev_id.is_some(),
                            });
                            anim_started = true;
                        }
                    }
                }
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
                    if anim_started {
                        let _ = SetTimer(Some(self.window.hwnd), CROWN_ANIM_TIMER, 16, None);
                    }
                    repaint_ptr(self.window.state.as_mut() as *mut Native, self.window.hwnd);
                }
            }
        }
        self.window.state.deadline = frame.deadline;
        let expired = frame.deadline.is_some_and(|t| Instant::now() >= t);
        unsafe {
            if previous_width != self.window.state.scene.width()
                || previous_height != self.window.state.scene.base_height()
                || (self.window.state.scene.crown_mode
                    && (previous_handle_w - self.window.state.scene.crown_handle_bounds().1).abs()
                        > 1.)
            {
                let snap = SizeSnapshot::from(
                    &self.window.state,
                    self.window.state.scene.selected.is_some(),
                );
                snap.apply(self.window.hwnd);
                if self.window.state.scene.crown_mode {
                    repaint_ptr(self.window.state.as_mut() as *mut Native, self.window.hwnd);
                }
            }
            KillTimer(Some(self.window.hwnd), 73).ok();
            let fg_ok = if !self.offline && !self.preview_mode && self.window.state.scene.crown_mode
            {
                active_game_viewport().map_or(true, |(_, ok)| ok)
            } else {
                true
            };
            let mut show = visible && !expired && !self.window.state.dismissed && fg_ok;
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
                let handle = self.window.state.handle_hwnd;
                if show && self.window.state.scene.crown_mode {
                    let snap = SizeSnapshot::from(&self.window.state, false);
                    snap.apply(self.window.hwnd);
                    repaint_ptr(self.window.state.as_mut() as *mut Native, self.window.hwnd);
                }
                show_window_pair(self.window.hwnd, handle, show);
                if show && !self.window.state.scene.crown_mode {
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
                repaint_ptr(self.window.state.as_mut() as *mut Native, self.window.hwnd);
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
        self.window.state.scene.slot_anims = [None; 4];
        let handle = self.window.state.handle_hwnd;
        unsafe {
            show_window_pair(self.window.hwnd, handle, false);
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
                let effect =
                    handle_click_state(&mut self.window.state, 100. + index as f32 * 250., 90.);
                apply_click_effect(self.window.hwnd, effect);
            }
            if self.window.state.scene.selected != Some(index) {
                return Err("card-click-route".into());
            }
            unsafe {
                let effect =
                    handle_click_state(&mut self.window.state, 100. + index as f32 * 250., 90.);
                apply_click_effect(self.window.hwnd, effect);
            }
            if self.window.state.scene.selected.is_some() {
                return Err("card-collapse-route".into());
            }
        }
        unsafe {
            let effect = handle_click_state(&mut self.window.state, 255., 90.);
            apply_click_effect(self.window.hwnd, effect);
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
            let snap = SizeSnapshot::from(&self.window.state, true);
            snap.apply(self.window.hwnd);
        }
        self.render(&output.join("host-cards-description-top.png"))?;
        let detail_offset = self.window.state.scene.detail_offset();
        unsafe {
            let effect = handle_click_state(&mut self.window.state, 710., 360. + detail_offset);
            apply_click_effect(self.window.hwnd, effect);
        }
        if self.window.state.scene.scroll <= 0. {
            return Err("description-down-click".into());
        }
        unsafe {
            let effect = handle_click_state(&mut self.window.state, 640., 360. + detail_offset);
            apply_click_effect(self.window.hwnd, effect);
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
            let snap = SizeSnapshot::from(&self.window.state, false);
            snap.apply(self.window.hwnd);
        }
        if !self.hidden() {
            return Err("review-window-visible".into());
        }
        unsafe {
            let effect = handle_click_state(&mut self.window.state, 740., 15.);
            apply_click_effect(self.window.hwnd, effect);
        }
        if !self.dismissed() || !self.hidden() {
            return Err("card-close-click".into());
        }
        self.window.state.dismissed = false;
        Ok(())
    }
}
mod crown_draw;
mod threat_banner;
pub use threat_banner::ThreatBannerOverlay;
mod review_suite;
pub use review_suite::interactive;
use review_suite::{
    reference_contrast_fixture, reference_fixture, reference_view_fixture_with_source,
    review_visible_reference_layout,
};
#[cfg(any(test, feature = "dev-review"))]
pub use review_suite::{review, review_icons};
