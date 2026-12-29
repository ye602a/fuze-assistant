//! Tab-rail docked Direct2D Hextech crown for objective enemy god-roll alerts.
//!
//! Anchors flush onto the enemy half of League of Legends' Tab scoreboard top gold border rail
//! (`y = 0.2187 * ui_h`, clear of the center medallion & equalizer bars) so alerts fuse natively
//! into Riot's scoreboard architecture instead of floating in the corner sky.
//! Zero idle cost: hidden with no redraws when no alerts are active; auto-retracts after 4.5s.
use super::*;
use fuze_data::enemy_threats::{EnemyThreatAlert, ThreatConfidence, ThreatKind};
use fuze_lcu::transport::Team;
use std::{collections::HashSet, time::Duration};

const CROWN_W: f32 = 382.0;
const CROWN_PAD_X: f32 = 8.0;
const CROWN_CREST_H: f32 = 20.0;
const CROWN_ROW_H: f32 = 30.0;
const CROWN_RAIL_BAR_H: f32 = 3.0;
const CROWN_CHAMFER: f32 = 8.0;
const CROWN_MAX_VISIBLE: usize = 3;
const CROWN_CANVAS_W: u32 = 398; // 382 + 2 * 8
const CROWN_CANVAS_H: u32 = 136; // 14 top headroom + 20 crest + 90 rows + 3 base + 9 rail clasp
const CROWN_RAIL_Y: f32 = 127.0;

// Measured directly from live 16:9 ARAM Mayhem Tab scoreboard geometry (2000x1125):
// top gold border centerline sits at y = 247.5 (0.2202), left bevel at x = 417 (0.2085),
// right bevel at x = 1581 (0.7905), equalizer & Bee medallion occupy x = 824..1176.
const TAB_RAIL_Y_RATIO: f64 = 0.2202;
const TAB_LEFT_ANCHOR_X_RATIO: f64 = 0.2100;
const TAB_RIGHT_ANCHOR_X_RATIO: f64 = 0.7900;

const BANNER_IN_MS: f32 = 220.0;
const BANNER_LIFE_MS: f32 = 4500.0;
const BANNER_OUT_MS: f32 = 380.0;

// Sampled 1:1 from Riot's Tab scoreboard header & antique brass-gold rail.
const TAB_BG_TOP: u32 = 0x0c1f29;
const TAB_BG_BOT: u32 = 0x07141b;
const TAB_CREST_BG: u32 = 0x08161e;
const TAB_GOLD_LIGHT: u32 = 0xc9b484;
const TAB_GOLD_MID: u32 = 0xbda87b;
const TAB_GOLD_DARK: u32 = 0x856b3a;
const TAB_DIVIDER: u32 = 0x1d3440;

const ALERT_CRIMSON: u32 = 0xe86158;
const ALERT_PRISMATIC: u32 = 0xd694f6;
const ALERT_SUSPECTED: u32 = 0xd8b36a;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn pt(x: f32, y: f32) -> windows_numerics::Vector2 {
    windows_numerics::Vector2 { X: x, Y: y }
}

#[derive(Clone)]
struct ActiveAlert {
    alert: EnemyThreatAlert,
    shown_at: Instant,
}

const MAX_PENDING: usize = 18;
const PENDING_LIFE: Duration = Duration::from_secs(30);

#[derive(Default)]
struct AlertQueue {
    // Controller snapshots are cumulative. Intake is separate from successful display.
    received: usize,
    seen_keys: HashSet<String>,
    pending: Vec<(EnemyThreatAlert, Instant)>,
    active: Vec<ActiveAlert>,
    expired: u32,
}
impl AlertQueue {
    fn enqueue(&mut self, alerts: &[EnemyThreatAlert], now: Instant) {
        if alerts.len() < self.received {
            self.received = 0;
        }
        for alert in &alerts[self.received..] {
            if !self.seen_keys.contains(&alert.key)
                && !self.pending.iter().any(|(p, _)| p.key == alert.key)
            {
                self.pending.push((alert.clone(), now));
            }
        }
        self.received = alerts.len();
        self.pending.sort_by(|(a, _), (b, _)| {
            (a.confidence == ThreatConfidence::SuspectedGroup)
                .cmp(&(b.confidence == ThreatConfidence::SuspectedGroup))
                .then_with(|| b.delta_points.total_cmp(&a.delta_points))
                .then_with(|| b.win_rate.total_cmp(&a.win_rate))
                .then_with(|| a.key.cmp(&b.key))
        });
        self.expired += self.pending.len().saturating_sub(MAX_PENDING) as u32;
        self.pending.truncate(MAX_PENDING);
    }

    fn expire(&mut self, now: Instant) {
        let before = self.pending.len();
        self.pending
            .retain(|(_, at)| now.duration_since(*at) < PENDING_LIFE);
        self.expired += (before - self.pending.len()) as u32;
        self.active
            .retain(|a| now.duration_since(a.shown_at).as_secs_f32() * 1000.0 < BANNER_LIFE_MS);
    }
    fn frame(&self, now: Instant) -> Vec<(EnemyThreatAlert, f32)> {
        self.active
            .iter()
            .map(|a| {
                (
                    a.alert.clone(),
                    now.duration_since(a.shown_at).as_secs_f32() * 1000.0,
                )
            })
            .chain(self.pending.iter().map(|(alert, _)| (alert.clone(), 0.0)))
            .take(CROWN_MAX_VISIBLE)
            .collect()
    }
    fn presented(&mut self, now: Instant) {
        let n = (CROWN_MAX_VISIBLE - self.active.len()).min(self.pending.len());
        for (alert, _) in self.pending.drain(..n) {
            self.seen_keys.insert(alert.key.clone());
            self.active.push(ActiveAlert {
                alert,
                shown_at: now,
            });
        }
    }
}

fn physical_pixels() -> Result<ThreadDpi> {
    let old = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if old.0.is_null() {
        return Err(windows::core::Error::from_win32());
    }
    Ok(ThreadDpi(old))
}

struct CrownFormats {
    crest_title: IDWriteTextFormat,
    crest_meta: IDWriteTextFormat,
    pill: IDWriteTextFormat,
    headline: IDWriteTextFormat,
    rate_num: IDWriteTextFormat,
    delta_num: IDWriteTextFormat,
}

impl CrownFormats {
    unsafe fn new(
        write: &IDWriteFactory,
        num_font: &str,
        collection: Option<&IDWriteFontCollection>,
    ) -> Result<Self> {
        let make = |family: &str,
                    coll: Option<&IDWriteFontCollection>,
                    weight: DWRITE_FONT_WEIGHT,
                    size: f32,
                    align: DWRITE_TEXT_ALIGNMENT,
                    ellipsis: bool|
         -> Result<IDWriteTextFormat> {
            let fam = wide(family);
            let fmt = write.CreateTextFormat(
                windows::core::PCWSTR(fam.as_ptr()),
                coll,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("zh-CN"),
            )?;
            fmt.SetTextAlignment(align)?;
            fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            if ellipsis {
                if let Ok(sign) = write.CreateEllipsisTrimmingSign(&fmt) {
                    let trim = DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        delimiter: 0,
                        delimiterCount: 0,
                    };
                    let _ = fmt.SetTrimming(&trim, Some(&sign));
                }
            }
            Ok(fmt)
        };
        Ok(Self {
            crest_title: make(
                "Microsoft YaHei UI",
                None,
                DWRITE_FONT_WEIGHT_BOLD,
                9.5,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                false,
            )?,
            crest_meta: make(
                "Microsoft YaHei UI",
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                9.5,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                false,
            )?,
            pill: make(
                "Microsoft YaHei UI",
                None,
                DWRITE_FONT_WEIGHT_BOLD,
                9.0,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                false,
            )?,
            headline: make(
                "Microsoft YaHei UI",
                None,
                DWRITE_FONT_WEIGHT_BOLD,
                12.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                true,
            )?,
            rate_num: make(
                num_font,
                collection,
                DWRITE_FONT_WEIGHT_BOLD,
                14.0,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                false,
            )?,
            delta_num: make(
                num_font,
                collection,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                10.5,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                false,
            )?,
        })
    }
}

struct RowPalette {
    pill: Option<&'static str>,
    accent: u32,
    tint_bg: u32,
}

fn row_palette(alert: &EnemyThreatAlert) -> RowPalette {
    if alert.confidence == ThreatConfidence::SuspectedGroup {
        return RowPalette {
            pill: Some("疑似"),
            accent: ALERT_SUSPECTED,
            tint_bg: 0x261f10,
        };
    }
    if alert.kind == ThreatKind::Combo {
        return RowPalette {
            pill: Some("组合"),
            accent: ALERT_CRIMSON,
            tint_bg: 0x2b1317,
        };
    }
    match alert.rarity {
        2 => RowPalette {
            pill: None,
            accent: ALERT_PRISMATIC,
            tint_bg: 0x221530,
        },
        1 => RowPalette {
            pill: None,
            accent: GOLD_BRIGHT,
            tint_bg: 0x241d0f,
        },
        _ => RowPalette {
            pill: None,
            accent: CYAN,
            tint_bg: 0x0b2327,
        },
    }
}

fn format_samples(samples: u64) -> String {
    if samples >= 10_000 {
        format!("{:.1}万场统计", samples as f64 / 10_000.0)
    } else {
        format!("{samples} 场统计")
    }
}

/// Computes `(alpha, slide_y_px, remaining_fraction)` for architectural emergence from the Tab rail.
/// Positive `slide_y_px` tucks the crown slightly downward behind the rail line during entry/exit.
fn crown_anim(elapsed_ms: f32) -> (f32, f32, f32) {
    let remaining = (1.0 - elapsed_ms / BANNER_LIFE_MS).clamp(0.0, 1.0);
    if elapsed_ms < BANNER_IN_MS {
        let t = (elapsed_ms / BANNER_IN_MS).clamp(0.0, 1.0);
        let ease = 1.0 - (1.0 - t).powi(3);
        // Start visible on frame 0 (0.18 alpha) so alerts never look missing before tick 2.
        (0.18 + 0.82 * ease, (1.0 - ease) * 11.0, remaining)
    } else if elapsed_ms > BANNER_LIFE_MS - BANNER_OUT_MS {
        let t = ((elapsed_ms - (BANNER_LIFE_MS - BANNER_OUT_MS)) / BANNER_OUT_MS).clamp(0.0, 1.0);
        let ease = 1.0 - t * t;
        (ease, t * 7.0, remaining)
    } else {
        (1.0, 0.0, remaining)
    }
}

/// Flat-bottomed, top-chamfered Hextech crown silhouette welded onto the Tab scoreboard rail.
unsafe fn crown_shell_path(
    factory: &ID2D1Factory,
    x: f32,
    top_y: f32,
    w: f32,
    bot_y: f32,
    chamfer: f32,
) -> Result<ID2D1PathGeometry> {
    let path = factory.CreatePathGeometry()?;
    let sink = path.Open()?;
    sink.BeginFigure(pt(x, bot_y), D2D1_FIGURE_BEGIN_FILLED);
    sink.AddLines(&[
        pt(x, top_y + chamfer),
        pt(x + chamfer, top_y),
        pt(x + w - chamfer, top_y),
        pt(x + w, top_y + chamfer),
        pt(x + w, bot_y),
    ]);
    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
    sink.Close()?;
    Ok(path)
}

/// Top + side architectural border path (bottom edge sits directly on Riot's gold rail).
unsafe fn crown_border_path(
    factory: &ID2D1Factory,
    x: f32,
    top_y: f32,
    w: f32,
    bot_y: f32,
    chamfer: f32,
) -> Result<ID2D1PathGeometry> {
    let path = factory.CreatePathGeometry()?;
    let sink = path.Open()?;
    sink.BeginFigure(pt(x, bot_y), D2D1_FIGURE_BEGIN_HOLLOW);
    sink.AddLines(&[
        pt(x, top_y + chamfer),
        pt(x + chamfer, top_y),
        pt(x + w - chamfer, top_y),
        pt(x + w, top_y + chamfer),
        pt(x + w, bot_y),
    ]);
    sink.EndFigure(D2D1_FIGURE_END_OPEN);
    sink.Close()?;
    Ok(path)
}

unsafe fn paint_crown(
    factory: &ID2D1Factory,
    target: &ID2D1RenderTarget,
    brush: &ID2D1SolidColorBrush,
    fmts: &CrownFormats,
    items: &[(EnemyThreatAlert, f32)],
) -> Result<()> {
    target.BeginDraw();
    let scale = target.GetSize().width / CROWN_CANVAS_W as f32;
    target.SetTransform(&windows_numerics::Matrix3x2 {
        M11: scale,
        M12: 0.0,
        M21: 0.0,
        M22: scale,
        M31: 0.0,
        M32: 0.0,
    });
    target.Clear(Some(&D2D1_COLOR_F {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    }));

    let visible: Vec<_> = items.iter().take(CROWN_MAX_VISIBLE).collect();
    if visible.is_empty() {
        return target.EndDraw(None, None);
    }

    // Drive overall shell emergence from the freshest alert so the docked crown moves as one unified Riot piece.
    let newest_elapsed = visible
        .iter()
        .map(|(_, e)| *e)
        .fold(f32::INFINITY, f32::min);
    let (shell_alpha, slide_y, shell_remaining) = crown_anim(newest_elapsed);
    if shell_alpha <= 0.01 {
        return target.EndDraw(None, None);
    }

    let count = visible.len() as f32;
    let body_h = CROWN_CREST_H + count * CROWN_ROW_H + CROWN_RAIL_BAR_H;
    let x = CROWN_PAD_X;
    let w = CROWN_W;
    let bot_y = CROWN_RAIL_Y + slide_y;
    let top_y = bot_y - body_h;

    // Clip cleanly right below the Tab rail line so the crown emerges smoothly out of Riot's gold border.
    target.PushAxisAlignedClip(
        &rect(0.0, 0.0, CROWN_CANVAS_W as f32, CROWN_RAIL_Y + 6.5),
        D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    );

    // 1. Subtle architectural outer drop-halo for separation against bright Howling Abyss ice.
    if let Ok(halo) = crown_shell_path(
        factory,
        x - 1.5,
        top_y - 1.5,
        w + 3.0,
        bot_y + 1.0,
        CROWN_CHAMFER + 1.0,
    ) {
        brush.SetColor(&color_a(0x02070a, 0.44 * shell_alpha));
        target.FillGeometry(&halo, brush, None);
    }

    // 2. Main Tab-native petrol-obsidian body.
    if let Ok(shell) = crown_shell_path(factory, x, top_y, w, bot_y, CROWN_CHAMFER) {
        if let Ok(bg) = linear_gradient_v(
            target,
            top_y,
            bot_y,
            &[
                (0.0, TAB_BG_TOP, 0.94 * shell_alpha),
                (1.0, TAB_BG_BOT, 0.96 * shell_alpha),
            ],
        ) {
            target.FillGeometry(&shell, &bg, None);
        } else {
            brush.SetColor(&color_a(TAB_BG_TOP, 0.95 * shell_alpha));
            target.FillGeometry(&shell, brush, None);
        }
    }

    // 3. Top crest band (20px) echoing FUZE's in-game 3-card header pill.
    if let Ok(crest_clip) = crown_shell_path(
        factory,
        x + 0.5,
        top_y + 0.5,
        w - 1.0,
        top_y + CROWN_CREST_H,
        CROWN_CHAMFER - 0.5,
    ) {
        brush.SetColor(&color_a(TAB_CREST_BG, 0.94 * shell_alpha));
        target.FillGeometry(&crest_clip, brush, None);
    }
    // Delicate antique-gold hairline separating crest from rows.
    brush.SetColor(&color_a(TAB_GOLD_DARK, 0.55 * shell_alpha));
    target.DrawLine(
        pt(x + 1.0, top_y + CROWN_CREST_H),
        pt(x + w - 1.0, top_y + CROWN_CREST_H),
        brush,
        0.85,
        None,
    );
    // Crest left: gold diamond + "FUZE · 敌方天胡"
    if let Ok(dot) = diamond_path(factory, x + 13.0, top_y + CROWN_CREST_H * 0.5, 2.8) {
        brush.SetColor(&color_a(TAB_GOLD_LIGHT, 0.96 * shell_alpha));
        target.FillGeometry(&dot, brush, None);
    }
    let crest_label = wide("FUZE · 敌方天胡");
    brush.SetColor(&color_a(TAB_GOLD_LIGHT, 0.95 * shell_alpha));
    target.DrawText(
        &crest_label[..crest_label.len() - 1],
        &fmts.crest_title,
        &rect(x + 20.0, top_y + 1.0, 150.0, CROWN_CREST_H - 2.0),
        brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );
    // Crest right: sample count for single alert, or concise provenance for multi-alert.
    let meta_text = if visible.len() == 1 {
        format!("{} · 客观胜率", format_samples(visible[0].0.samples))
    } else {
        format!("{} 项高胜率提醒 · 客观统计", visible.len())
    };
    let meta_w = wide(&meta_text);
    brush.SetColor(&color_a(MUTED, 0.85 * shell_alpha));
    target.DrawText(
        &meta_w[..meta_w.len() - 1],
        &fmts.crest_meta,
        &rect(x + 175.0, top_y + 1.0, w - 186.0, CROWN_CREST_H - 2.0),
        brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );

    // 4. Compact horizontal threat rows.
    for (idx, (alert, elapsed_ms)) in visible.iter().enumerate() {
        let (row_a, _, _) = crown_anim(*elapsed_ms);
        let alpha = (row_a * shell_alpha).clamp(0.0, 1.0);
        let ry = top_y + CROWN_CREST_H + idx as f32 * CROWN_ROW_H;
        let pal = row_palette(alert);

        if idx > 0 {
            brush.SetColor(&color_a(TAB_DIVIDER, 0.78 * shell_alpha));
            target.DrawLine(pt(x + 8.0, ry), pt(x + w - 8.0, ry), brush, 0.85, None);
        }

        // Subtle left rarity sheen fading smoothly into petrol dark.
        if let Ok(sheen) = linear_gradient_h(
            target,
            x + 1.0,
            x + 112.0,
            &[(0.0, pal.tint_bg, 0.62 * alpha), (1.0, pal.tint_bg, 0.0)],
        ) {
            target.FillRectangle(&rect(x + 1.0, ry + 1.0, 111.0, CROWN_ROW_H - 2.0), &sheen);
        }

        // Crisp 2.5px left rarity tick.
        brush.SetColor(&color_a(pal.accent, 0.92 * alpha));
        target.FillRectangle(&rect(x + 1.5, ry + 5.5, 2.5, CROWN_ROW_H - 11.0), brush);

        // Faceted rarity diamond pip.
        if let Ok(pip) = diamond_path(factory, x + 13.5, ry + CROWN_ROW_H * 0.5, 3.2) {
            brush.SetColor(&color_a(pal.accent, 0.96 * alpha));
            target.FillGeometry(&pip, brush, None);
        }

        // Optional compact micro-pill for Combo or Suspected alerts.
        let mut text_x = x + 23.0;
        if let Some(pill_label) = pal.pill {
            let pill_w = 28.0;
            let pill_h = 15.0;
            let pill_y = ry + (CROWN_ROW_H - pill_h) * 0.5;
            if let Ok(pill_shape) =
                chamfered_path(factory, rect(text_x, pill_y, pill_w, pill_h), 2.5)
            {
                brush.SetColor(&color_a(pal.tint_bg, 0.94 * alpha));
                target.FillGeometry(&pill_shape, brush, None);
                brush.SetColor(&color_a(pal.accent, 0.78 * alpha));
                target.DrawGeometry(&pill_shape, brush, 0.9, None);
            }
            let pw_str = wide(pill_label);
            brush.SetColor(&color_a(pal.accent, 0.98 * alpha));
            target.DrawText(
                &pw_str[..pw_str.len() - 1],
                &fmts.pill,
                &rect(text_x, pill_y - 0.5, pill_w, pill_h),
                brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
            text_x += pill_w + 6.0;
        }

        // Clean hero · augment headline (avoid repeating "疑似" when pill already marks it).
        let clean_label = if alert.confidence == ThreatConfidence::SuspectedGroup {
            alert
                .augment_label
                .strip_prefix("疑似")
                .unwrap_or(&alert.augment_label)
        } else {
            &alert.augment_label
        };
        let headline_str = format!("{} · {}", alert.champion_name, clean_label);
        let head_w = wide(&headline_str);
        let stats_left = x + w - 114.0;
        brush.SetColor(&color_a(TEXT, alpha));
        target.DrawText(
            &head_w[..head_w.len() - 1],
            &fmts.headline,
            &rect(
                text_x,
                ry + 1.0,
                (stats_left - text_x).max(40.0),
                CROWN_ROW_H - 2.0,
            ),
            brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );

        // Right-aligned tabular winrate + delta (Google Sans Flex).
        let rate_text = format!("{:.1}%", alert.win_rate * 100.0);
        let delta_text = format!("{:+.1}%", alert.delta_points);
        let rate_w = wide(&rate_text);
        let delta_w = wide(&delta_text);
        brush.SetColor(&color_a(0xf5efe0, alpha));
        target.DrawText(
            &rate_w[..rate_w.len() - 1],
            &fmts.rate_num,
            &rect(stats_left, ry + 1.0, 56.0, CROWN_ROW_H - 2.0),
            brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
        brush.SetColor(&color_a(pal.accent, 0.96 * alpha));
        target.DrawText(
            &delta_w[..delta_w.len() - 1],
            &fmts.delta_num,
            &rect(x + w - 57.0, ry + 2.0, 47.0, CROWN_ROW_H - 2.0),
            brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }

    // 5. Antique brass-gold outer frame border matching Riot's scoreboard top rail.
    if let Ok(border_geom) = crown_border_path(factory, x, top_y, w, bot_y, CROWN_CHAMFER) {
        if let Ok(gold_grad) = linear_gradient_v(
            target,
            top_y,
            bot_y,
            &[
                (0.0, TAB_GOLD_LIGHT, 0.90 * shell_alpha),
                (1.0, TAB_GOLD_DARK, 0.78 * shell_alpha),
            ],
        ) {
            target.DrawGeometry(&border_geom, &gold_grad, 1.25, None);
        }
    }
    // Delicate specular highlight along top flat edge.
    brush.SetColor(&color_a(GOLD_BRIGHT, 0.24 * shell_alpha));
    target.DrawLine(
        pt(x + CROWN_CHAMFER + 2.0, top_y + 1.0),
        pt(x + w - CROWN_CHAMFER - 2.0, top_y + 1.0),
        brush,
        0.75,
        None,
    );

    // 6. Welded bottom rail flange + centered decay hairline + Hextech diamond clasp kissing Riot's rail.
    brush.SetColor(&color_a(TAB_GOLD_MID, 0.92 * shell_alpha));
    target.DrawLine(pt(x - 4.0, bot_y), pt(x + w + 4.0, bot_y), brush, 1.5, None);
    let decay_half = ((w - 20.0) * 0.5) * shell_remaining;
    let mid_x = x + w * 0.5;
    if decay_half > 2.0 {
        let primary_accent = row_palette(&visible[0].0).accent;
        brush.SetColor(&color_a(primary_accent, 0.85 * shell_alpha));
        target.FillRectangle(
            &rect(mid_x - decay_half, bot_y - 2.2, decay_half * 2.0, 1.6),
            brush,
        );
    }
    if let Ok(clasp) = diamond_path(factory, mid_x, bot_y, 4.6) {
        brush.SetColor(&color_a(TAB_BG_BOT, 0.98 * shell_alpha));
        target.FillGeometry(&clasp, brush, None);
        brush.SetColor(&color_a(TAB_GOLD_LIGHT, 0.96 * shell_alpha));
        target.DrawGeometry(&clasp, brush, 1.2, None);
    }
    if let Ok(pip) = diamond_path(factory, mid_x, bot_y, 1.6) {
        brush.SetColor(&color_a(GOLD_BRIGHT, 0.95 * shell_alpha));
        target.FillGeometry(&pip, brush, None);
    }

    target.PopAxisAlignedClip();
    target.EndDraw(None, None)
}

/// Computes the exact screen `(x, y, width, height)` for docking the crown flush onto the enemy half
/// of League of Legends' Tab scoreboard top gold border rail.
pub(crate) fn docked_window_rect(
    game_rect: RECT,
    local_team: Option<Team>,
) -> (i32, i32, u32, u32) {
    let gw = (game_rect.right - game_rect.left).max(1) as f64;
    let gh = (game_rect.bottom - game_rect.top).max(1) as f64;
    let (origin_x, ui_w, ui_h) = fuze_contract::titles::ui_viewport(gw as u32, gh as u32);
    let origin_y = (gh - ui_h) * 0.5;
    let scale = (ui_h / 1080.0).clamp(0.72, 2.0) as f32;
    let pw = (CROWN_CANVAS_W as f32 * scale).round().max(1.0) as u32;
    let ph = (CROWN_CANVAS_H as f32 * scale).round().max(1.0) as u32;

    // Local Order (Blue) -> enemy is Red (RIGHT half of Tab scoreboard).
    // Local Chaos (Red) or unknown -> enemy is Blue (LEFT half of Tab scoreboard).
    let px = match local_team {
        Some(Team::Order) => (game_rect.left as f64 + origin_x + ui_w * TAB_RIGHT_ANCHOR_X_RATIO
            - (CROWN_W + CROWN_PAD_X) as f64 * scale as f64)
            .round() as i32,
        Some(Team::Chaos) | None => {
            (game_rect.left as f64 + origin_x + ui_w * TAB_LEFT_ANCHOR_X_RATIO
                - CROWN_PAD_X as f64 * scale as f64)
                .round() as i32
        }
    };
    let py = (game_rect.top as f64 + origin_y + ui_h * TAB_RAIL_Y_RATIO
        - CROWN_RAIL_Y as f64 * scale as f64)
        .round() as i32;
    (px, py, pw, ph)
}

unsafe extern "system" fn banner_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

struct BannerLayered {
    dib: DibGuard,
    width: u32,
    height: u32,
    dc_target: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
}

impl BannerLayered {
    unsafe fn new(factory: &ID2D1Factory, width: u32, height: u32) -> Result<Self> {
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
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let dc_target = factory.CreateDCRenderTarget(&props)?;
        let target: ID2D1RenderTarget = dc_target.cast()?;
        let brush = target.CreateSolidColorBrush(&color(TEXT), None)?;
        Ok(Self {
            dib,
            width,
            height,
            dc_target,
            brush,
        })
    }
}

/// Tab-rail docked click-through Direct2D crown overlay for enemy augment god-roll warnings.
pub struct ThreatBannerOverlay {
    _com: Com,
    _font: Option<EmbeddedFont>,
    factory: ID2D1Factory,
    formats: CrownFormats,
    hwnd: HWND,
    layered: Option<BannerLayered>,
    visible: bool,
    local_team: Option<Team>,
    game_hwnd: Option<isize>,
    game: Option<u64>,
    queue: AlertQueue,
    display_errors: u32,
}

impl ThreatBannerOverlay {
    pub fn new(offline: bool) -> Result<Self> {
        let _dpi = physical_pixels()?;
        let _com = Com::new()?;
        let factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let write: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let font = unsafe { load_google_sans_flex(&write) };
        let (num_font, collection) = font
            .as_ref()
            .map(|f| ("Google Sans Flex", Some(&f.collection)))
            .unwrap_or(("Segoe UI", None));
        let formats = unsafe { CrownFormats::new(&write, num_font, collection)? };

        let hwnd = unsafe {
            let instance = GetModuleHandleW(None)?;
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(banner_wnd_proc),
                hInstance: instance.into(),
                lpszClassName: w!("FuzeThreatBanner"),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            });
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST,
                w!("FuzeThreatBanner"),
                w!("符择 · 敌方天胡提示"),
                WS_POPUP,
                0,
                0,
                CROWN_CANVAS_W as i32,
                CROWN_CANVAS_H as i32,
                None,
                None,
                Some(instance.into()),
                None,
            )?;
            if !offline {
                let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            }
            hwnd
        };

        Ok(Self {
            _com,
            _font: font,
            factory,
            formats,
            hwnd,
            layered: None,
            visible: false,
            local_team: None,
            game_hwnd: None,
            game: None,
            queue: Default::default(),
            display_errors: 0,
        })
    }

    pub fn is_active(&self) -> bool {
        !self.queue.active.is_empty() || !self.queue.pending.is_empty()
    }

    pub fn clear(&mut self) {
        self.queue.pending.clear();
        self.queue.active.clear();
        self.queue.received = 0;
        self.game_hwnd = None;
        self.hide();
    }

    pub fn diagnostics(
        &self,
        game: Option<u64>,
        d: &mut fuze_worker_host::enemy_tab_scanner::Diagnostics,
    ) {
        if self.game == game {
            d.shown = self.queue.seen_keys.len() as u32;
            d.expired = self.queue.expired;
            d.display_errors = self.display_errors;
        }
    }

    pub fn sync(
        &mut self,
        alerts: &[EnemyThreatAlert],
        local_team: Option<Team>,
        allow_show: bool,
        game_hwnd: Option<isize>,
        game: Option<u64>,
    ) {
        if self.game != game {
            self.clear();
            self.queue = Default::default();
            self.display_errors = 0;
            self.game = game;
        }
        if !allow_show || alerts.is_empty() {
            self.clear();
            return;
        }
        self.local_team = local_team;
        self.game_hwnd = game_hwnd;
        self.queue.enqueue(alerts, Instant::now());
        self.tick();
    }

    pub fn tick(&mut self) {
        let now = Instant::now();
        self.queue.expire(now);
        if !self.is_active() {
            self.hide();
            return;
        }
        if self.present(now).is_err() {
            self.display_errors += 1;
            self.layered = None;
            self.hide();
        }
    }

    fn present(&mut self, now: Instant) -> Result<()> {
        let _dpi = physical_pixels()?;
        unsafe {
            let Some((rect_area, true)) = self
                .game_hwnd
                .and_then(|hwnd| game_viewport(HWND(hwnd as *mut _)))
            else {
                self.hide();
                return Ok(());
            };
            let (px, py, pw, ph) = docked_window_rect(rect_area, self.local_team);

            let need_new = self
                .layered
                .as_ref()
                .is_none_or(|b| b.width != pw || b.height != ph);
            if need_new {
                self.layered = Some(BannerLayered::new(&self.factory, pw, ph)?);
            }
            let buf = self.layered.as_mut().expect("initialized banner surface");
            let rc = RECT {
                left: 0,
                top: 0,
                right: pw as i32,
                bottom: ph as i32,
            };
            buf.dc_target.BindDC(buf.dib.mem_dc, &rc)?;
            let target: ID2D1RenderTarget = buf.dc_target.cast()?;
            let items = self.queue.frame(now);
            paint_crown(&self.factory, &target, &buf.brush, &self.formats, &items)?;
            let dst_pt = POINT { x: px, y: py };
            let src_pt = POINT { x: 0, y: 0 };
            let size = SIZE {
                cx: pw as i32,
                cy: ph as i32,
            };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&dst_pt),
                Some(&size),
                Some(buf.dib.mem_dc),
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )?;
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )?;
            self.visible = true;
            self.queue.presented(Instant::now());
            Ok(())
        }
    }

    fn hide(&mut self) {
        if self.visible {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.visible = false;
        }
    }

    /// Render a transparent RGBA PNG of the Tab-rail docked Hextech crown for exact screenshot compositing.
    #[cfg(test)]
    pub(crate) fn render_review_png_with(
        path: &Path,
        samples: &[(EnemyThreatAlert, f32)],
        scale: u32,
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let _com = Com::new()?;
        let factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let write: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let wic: IWICImagingFactory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)? };
        let font = unsafe { load_google_sans_flex(&write) };
        let (num_font, collection) = font
            .as_ref()
            .map(|f| ("Google Sans Flex", Some(&f.collection)))
            .unwrap_or(("Segoe UI", None));
        let formats = unsafe { CrownFormats::new(&write, num_font, collection)? };

        let w = CROWN_CANVAS_W * scale;
        let h = CROWN_CANVAS_H * scale;
        let bitmap = unsafe {
            wic.CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?
        };
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let target = unsafe { factory.CreateWicBitmapRenderTarget(&bitmap, &props)? };
        let brush = unsafe { target.CreateSolidColorBrush(&color(TEXT), None)? };

        unsafe {
            paint_crown(&factory, &target, &brush, &formats, samples)?;
        }
        let mut raw = vec![0u8; (w * h * 4) as usize];
        unsafe {
            bitmap.CopyPixels(std::ptr::null(), w * 4, &mut raw)?;
        }
        // Un-premultiply PBGRA -> straight RGBA so PNG preserves authentic Direct2D alpha transparency.
        let mut rgba = image::RgbaImage::new(w, h);
        for (px, chunk) in rgba.pixels_mut().zip(raw.chunks_exact(4)) {
            let a = chunk[3];
            if a == 0 {
                *px = image::Rgba([0, 0, 0, 0]);
            } else {
                let af = a as f32 / 255.0;
                let r = (chunk[2] as f32 / af).round().clamp(0.0, 255.0) as u8;
                let g = (chunk[1] as f32 / af).round().clamp(0.0, 255.0) as u8;
                let b = (chunk[0] as f32 / af).round().clamp(0.0, 255.0) as u8;
                *px = image::Rgba([r, g, b, a]);
            }
        }
        rgba.save(path)?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn render_review_png(
        path: &Path,
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let samples = vec![
            (
                EnemyThreatAlert {
                    key: "51:single:1325".into(),
                    champion_id: 51,
                    champion_name: "凯特琳".into(),
                    kind: ThreatKind::Single,
                    confidence: ThreatConfidence::Confirmed,
                    rarity: 2,
                    augment_ids: vec![1325],
                    augment_label: "亮出你的剑".into(),
                    win_rate: 0.636,
                    delta_points: 14.0,
                    samples: 48_706,
                    headline: "凯特琳 · 亮出你的剑".into(),
                    detail: "胜率 63.6% (+14.0%) · 48706 场".into(),
                },
                900.0,
            ),
            (
                EnemyThreatAlert {
                    key: "157:combo:1029+3048".into(),
                    champion_id: 157,
                    champion_name: "亚索".into(),
                    kind: ThreatKind::Combo,
                    confidence: ThreatConfidence::Confirmed,
                    rarity: 2,
                    augment_ids: vec![1029, 3048],
                    augment_label: "秘术冲拳 + 弹跳蜜蜂".into(),
                    win_rate: 0.786,
                    delta_points: 19.2,
                    samples: 2_003,
                    headline: "亚索 · 秘术冲拳 + 弹跳蜜蜂".into(),
                    detail: "组合胜率 78.6% (+19.2%) · 2003 场".into(),
                },
                1600.0,
            ),
            (
                EnemyThreatAlert {
                    key: "223:suspected:1074+3058".into(),
                    champion_id: 223,
                    champion_name: "塔姆".into(),
                    kind: ThreatKind::Single,
                    confidence: ThreatConfidence::SuspectedGroup,
                    rarity: 1,
                    augment_ids: vec![1074, 3058],
                    augment_label: "疑似「小蜜蜂！！！ / 钢化你心」".into(),
                    win_rate: 0.617,
                    delta_points: 6.3,
                    samples: 14_200,
                    headline: "塔姆 · 疑似「小蜜蜂！！！ / 钢化你心」".into(),
                    detail: "胜率 61.7% (+6.3%) · 14200 场".into(),
                },
                2400.0,
            ),
        ];
        Self::render_review_png_with(path, &samples, 2)
    }
}

impl Drop for ThreatBannerOverlay {
    fn drop(&mut self) {
        unsafe {
            if IsWindow(Some(self.hwnd)).as_bool() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_waits_for_presentation_prioritizes_and_drains_overflow() {
        let now = Instant::now();
        let mut q = AlertQueue::default();
        let alerts: Vec<_> = (0..5)
            .map(|n| EnemyThreatAlert {
                key: n.to_string(),
                champion_id: 1,
                champion_name: String::new(),
                kind: ThreatKind::Single,
                confidence: ThreatConfidence::Confirmed,
                rarity: 1,
                augment_ids: vec![n],
                augment_label: String::new(),
                win_rate: 0.6,
                delta_points: n as f64,
                samples: 500,
                headline: String::new(),
                detail: String::new(),
            })
            .collect();
        q.enqueue(&alerts, now);
        q.enqueue(&alerts, now);
        let later = now + Duration::from_secs(6);
        q.expire(later);
        assert_eq!(q.pending.len(), 5);
        assert!(q.seen_keys.is_empty());
        assert_eq!(q.frame(later)[0].0.key, "4");
        q.presented(later);
        assert_eq!(q.seen_keys.len(), 3);
        assert_eq!(q.active[0].shown_at, later);
        q.expire(later + Duration::from_secs(5));
        assert_eq!(q.frame(later + Duration::from_secs(5)).len(), 2);
        q.expire(now + PENDING_LIFE);
        q.enqueue(&alerts, now + PENDING_LIFE);
        assert_eq!(q.expired, 2);
        assert!(q.pending.is_empty());
        assert_eq!(q.seen_keys.len(), 3);
    }
    #[test]
    fn crown_anim_emerges_from_rail_holds_and_retracts() {
        let (a0, dy0, rem0) = crown_anim(0.0);
        assert!((a0 - 0.18).abs() < 1e-4 && dy0 > 9.0 && (rem0 - 1.0).abs() < 1e-4);
        let (a_mid, dy_mid, rem_mid) = crown_anim(2250.0);
        assert!((a_mid - 1.0).abs() < 1e-4 && dy_mid == 0.0);
        assert!((rem_mid - 0.5).abs() < 1e-4);
        let (a_end, dy_end, rem_end) = crown_anim(BANNER_LIFE_MS);
        assert!(a_end < 0.01 && dy_end > 5.0 && rem_end == 0.0);
    }

    #[test]
    fn docked_window_rect_aligns_flush_with_enemy_tab_rail() {
        let rect_2000 = RECT {
            left: 0,
            top: 0,
            right: 2000,
            bottom: 1125,
        };
        // Local Chaos (Red) -> enemy is Blue (LEFT rail: x ≈ 420..826, rail y = 246).
        let (lx, ly, lw, lh) = docked_window_rect(rect_2000, Some(Team::Chaos));
        let scale = 1125.0 / 1080.0;
        let body_left = lx as f64 + CROWN_PAD_X as f64 * scale;
        let body_right = body_left + CROWN_W as f64 * scale;
        let rail_y = ly as f64 + CROWN_RAIL_Y as f64 * scale;
        assert!((body_left - 420.0).abs() <= 1.5, "body_left={body_left}");
        assert!(
            body_right <= 822.0,
            "must stay clear of center equalizer: {body_right}"
        );
        assert!((rail_y - 247.5).abs() <= 1.5, "rail_y={rail_y}");
        assert!(lw > 395 && lh > 130);

        // Local Order (Blue) -> enemy is Red (RIGHT rail: x ≈ 1182..1580, rail y = 247.5).
        let (rx, ry, _, _) = docked_window_rect(rect_2000, Some(Team::Order));
        let r_body_left = rx as f64 + CROWN_PAD_X as f64 * scale;
        let r_body_right = r_body_left + CROWN_W as f64 * scale;
        assert!(
            r_body_left >= 1178.0,
            "must stay clear of center equalizer: {r_body_left}"
        );
        assert!(
            (r_body_right - 1580.0).abs() <= 1.5,
            "r_body_right={r_body_right}"
        );
        assert_eq!(ly, ry);
    }

    #[test]
    fn renders_tab_docked_crown_review_pngs() {
        let out = std::env::var_os("FUZE_THREAT_BANNER_PNG")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("fuze-threat-crown-review.png"));
        ThreatBannerOverlay::render_review_png(&out).unwrap();
        let meta = std::fs::metadata(&out).unwrap();
        assert!(meta.len() > 4096);

        // Optional single-alert real-match preview if requested via env var.
        if let Some(single_out) = std::env::var_os("FUZE_THREAT_SINGLE_PNG") {
            let single = vec![(
                EnemyThreatAlert {
                    key: "51:single:1325".into(),
                    champion_id: 51,
                    champion_name: "凯特琳".into(),
                    kind: ThreatKind::Single,
                    confidence: ThreatConfidence::Confirmed,
                    rarity: 2,
                    augment_ids: vec![1325],
                    augment_label: "亮出你的剑".into(),
                    win_rate: 0.636,
                    delta_points: 14.0,
                    samples: 48_706,
                    headline: "凯特琳 · 亮出你的剑".into(),
                    detail: "胜率 63.6% (+14.0%) · 48706 场".into(),
                },
                900.0,
            )];
            ThreatBannerOverlay::render_review_png_with(Path::new(&single_out), &single, 2)
                .unwrap();
        }
    }
}
