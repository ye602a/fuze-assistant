//! Direct2D crown-mode overlay rendering and reroll animation presentation.
use super::*;

impl Surface {
    unsafe fn draw_crown_handle_at(
        &self,
        scene: &Scene,
        target: &ID2D1RenderTarget,
        hx: f32,
        hy: f32,
        hw: f32,
        hh: f32,
    ) {
        if let Ok(handle_path) = chamfered_path(&scene.factory, rect(hx, hy, hw, hh), 6.) {
            if let Ok(bg) = linear_gradient_v(
                target,
                hy,
                hy + hh,
                &[(0., 0x0e2027, 0.90), (1., 0x061014, 0.93)],
            ) {
                target.FillGeometry(&handle_path, &bg, None);
            } else {
                self.brush.SetColor(&color_a(BG, 0.92));
                target.FillGeometry(&handle_path, &self.brush, None);
            }
            if let Ok(border) = linear_gradient_v(
                target,
                hy,
                hy + hh,
                &[(0., GOLD, 0.72), (1., GOLD_ANTIQUE, 0.55)],
            ) {
                target.DrawGeometry(&handle_path, &border, 1.1, None);
            }
        }
        if let Ok(gem) = diamond_path(&scene.factory, hx + 14., hy + hh * 0.5, 3.5) {
            self.brush.SetColor(&color(GOLD_BRIGHT));
            target.FillGeometry(&gem, &self.brush, None);
        }
        self.draw_text_fmt(
            target,
            &scene.crown_formats.brand,
            "FUZE",
            rect(hx + 23., hy + 4., 46., 15.),
            GOLD_BRIGHT,
            0.95,
        );
        let (handle_note, handle_color) = scene.crown_handle_note();
        self.draw_text_fmt(
            target,
            &scene.crown_formats.handle_zh,
            &handle_note,
            rect(hx + 66., hy + 4., hw - 98., 15.),
            handle_color,
            0.94,
        );
        self.brush.SetColor(&color_a(LINE, 0.9));
        target.DrawLine(
            windows_numerics::Vector2 {
                X: hx + hw - 28.,
                Y: hy + 5.,
            },
            windows_numerics::Vector2 {
                X: hx + hw - 28.,
                Y: hy + hh - 5.,
            },
            &self.brush,
            1.,
            None,
        );
        self.brush.SetColor(&color_a(MUTED, 0.95));
        let cx_btn = hx + hw - 14.;
        let cy_btn = hy + hh * 0.5;
        target.DrawLine(
            windows_numerics::Vector2 {
                X: cx_btn - 3.5,
                Y: cy_btn - 3.5,
            },
            windows_numerics::Vector2 {
                X: cx_btn + 3.5,
                Y: cy_btn + 3.5,
            },
            &self.brush,
            1.25,
            None,
        );
        target.DrawLine(
            windows_numerics::Vector2 {
                X: cx_btn + 3.5,
                Y: cy_btn - 3.5,
            },
            windows_numerics::Vector2 {
                X: cx_btn - 3.5,
                Y: cy_btn + 3.5,
            },
            &self.brush,
            1.25,
            None,
        );
    }
    pub(super) unsafe fn draw_crown_handle_only(
        &self,
        scene: &Scene,
        target: &ID2D1RenderTarget,
    ) -> Result<()> {
        target.BeginDraw();
        let (_, hw) = scene.crown_handle_bounds();
        let scale = target.GetSize().width / hw.max(1.);
        target.SetTransform(&windows_numerics::Matrix3x2 {
            M11: scale,
            M12: 0.,
            M21: 0.,
            M22: scale,
            M31: 0.,
            M32: 0.,
        });
        target.Clear(Some(&D2D1_COLOR_F {
            r: 0.,
            g: 0.,
            b: 0.,
            a: 0.,
        }));
        self.draw_crown_handle_at(scene, target, 1., 1., hw - 2., CROWN_HANDLE_H);
        target.EndDraw(None, None)
    }
    pub(super) unsafe fn draw_crowns(
        &self,
        scene: &Scene,
        target: &ID2D1RenderTarget,
    ) -> Result<()> {
        self.draw_crowns_with_options(scene, target, true)
    }
    pub(super) unsafe fn draw_crowns_with_options(
        &self,
        scene: &Scene,
        target: &ID2D1RenderTarget,
        include_handle: bool,
    ) -> Result<()> {
        use fuze_data::contextual_advice::Choice;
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
        target.Clear(Some(&D2D1_COLOR_F {
            r: 0.,
            g: 0.,
            b: 0.,
            a: 0.,
        }));
        // 1. Centered micro-handle (omitted on the WS_EX_TRANSPARENT canvas when separate handle HWND is active)
        if include_handle {
            let (hx, hw) = scene.crown_handle_bounds();
            self.draw_crown_handle_at(scene, target, hx, CROWN_HANDLE_Y, hw, CROWN_HANDLE_H);
        }

        // 2. Frameless per-card Riot-native crowns locked 1:1 above each card
        for (i, card) in scene.cards.iter().enumerate() {
            let (x, w) = scene.crown_card_bounds(i);
            let y = CROWN_CARD_Y;
            let h = CROWN_CARD_H;
            let mid_x = x + w * 0.5;

            if card.id.is_none() {
                if let Ok(body) = chamfered_path(&scene.factory, rect(x, y, w, h), 9.) {
                    self.brush.SetColor(&color_a(BG, 0.62));
                    target.FillGeometry(&body, &self.brush, None);
                    self.brush.SetColor(&color_a(LINE, 0.72));
                    target.DrawGeometry(&body, &self.brush, 1.1, None);
                }
                self.draw_diamond_tier(
                    scene,
                    target,
                    x + 31.,
                    y + 32.,
                    13.,
                    "—",
                    QUIET,
                    0x0a161c,
                    0x3b535e,
                    0x1f3038,
                    false,
                    false,
                );
                self.draw_text_fmt(
                    target,
                    &scene.crown_formats.sub_strip,
                    "正在识别该卡位…",
                    rect(x + 56., y + 24., w - 72., 20.),
                    MUTED,
                    0.82,
                );
                continue;
            }

            let best = scene.reference.preferred(i, card.id);
            let choice = scene.reference.decision(i, card.id).map(|d| d.choice);
            let is_combo = scene
                .reference
                .current_combos
                .get(i)
                .copied()
                .unwrap_or(false);
            let sig = scene.reference.signatures.get(i).and_then(|s| s.as_ref());
            let is_gem = sig.is_some_and(|s| s.hidden_gem);
            let is_reroll = scene.reference.suggest_reroll && !best;
            let is_weak = !is_reroll && choice == Some(Choice::NotAdvised);
            let is_caution = is_reroll || is_weak;
            // Unified 380ms reroll / card-swap transition curves (t in 0..1; settled = 1.0).
            let anim = scene.slot_anim_state(i);
            let (anim_t, anim_prev_win, anim_is_swap) = anim
                .map(|(t, pw, sw)| (t, pw, sw))
                .unwrap_or((1.0, None, false));
            let animating = anim.is_some();
            let ease = 1.0 - (1.0 - anim_t).powi(3);
            let flash = if animating {
                (std::f32::consts::PI * anim_t).sin()
            } else {
                0.0
            };
            let crest_scale = if animating {
                let pop = 1.0 + 0.14 * flash * (1.0 - anim_t * 0.4);
                (0.58 + 0.42 * ease) * pop
            } else {
                1.0
            };
            let title_slide_y = if animating { (1.0 - ease) * 8.0 } else { 0.0 };
            let strip_slide_y = if animating { (1.0 - ease) * 5.0 } else { 0.0 };
            let text_alpha = if animating { 0.25 + 0.75 * ease } else { 1.0 };
            let energy_tint = if best || (sig.is_some() && !is_gem) {
                GOLD_BRIGHT
            } else if is_caution {
                CORAL
            } else {
                0x6bf0e5
            };

            // Soft outer aura for preferred card, hero-signature God-Roll, or active reroll flash
            if best || sig.is_some() || flash > 0.04 {
                let aura_color = if best || (sig.is_some() && !is_gem) {
                    GOLD_BRIGHT
                } else if flash > 0.04 && sig.is_none() {
                    energy_tint
                } else {
                    CYAN
                };
                let boost = flash * 0.24;
                let aura_levels: [(f32, f32, f32); 3] = if best {
                    [
                        (5.5, 0.08 + boost * 0.5, 2.2),
                        (3.2, 0.16 + boost * 0.7, 1.8),
                        (1.4, 0.28 + boost, 1.5),
                    ]
                } else if sig.is_some() {
                    [
                        (4.2, 0.06 + boost * 0.5, 1.8),
                        (2.4, 0.13 + boost * 0.7, 1.5),
                        (1.1, 0.22 + boost, 1.3),
                    ]
                } else {
                    [
                        (4.5, boost * 0.4, 1.8),
                        (2.5, boost * 0.7, 1.5),
                        (1.0, boost, 1.3),
                    ]
                };
                for (expand, alpha, stroke) in aura_levels {
                    if let Ok(aura) = chamfered_path(
                        &scene.factory,
                        rect(x - expand, y - expand, w + expand * 2., h + expand * 2.),
                        9. + expand * 0.6,
                    ) {
                        self.brush.SetColor(&color_a(aura_color, alpha.min(0.85)));
                        target.DrawGeometry(&aura, &self.brush, stroke, None);
                    }
                }
            }

            // Outer chamfered body with Riot petrol-obsidian gradient
            let body_stops: &[(f32, u32, f32)] = if best {
                &[
                    (0.0, 0x152b31, 0.95),
                    (0.42, 0x09191f, 0.96),
                    (1.0, 0x050d11, 0.97),
                ]
            } else if sig.is_some() {
                &[
                    (0.0, 0x12292f, 0.95),
                    (0.45, 0x08181e, 0.96),
                    (1.0, 0x050d11, 0.97),
                ]
            } else if is_caution {
                &[
                    (0.0, 0x1a1518, 0.93),
                    (0.5, 0x0c1317, 0.95),
                    (1.0, 0x060c0f, 0.96),
                ]
            } else {
                &[
                    (0.0, 0x0d2027, 0.93),
                    (0.48, 0x071419, 0.95),
                    (1.0, 0x050d11, 0.96),
                ]
            };
            let border_stops: &[(f32, u32, f32)] = if best {
                &[
                    (0.0, GOLD_BRIGHT, 0.98),
                    (0.45, GOLD, 0.96),
                    (1.0, GOLD_ANTIQUE, 0.92),
                ]
            } else if is_gem {
                &[(0.0, 0x7cebe0, 0.96), (0.5, CYAN, 0.92), (1.0, GOLD, 0.88)]
            } else if sig.is_some() {
                &[
                    (0.0, GOLD_BRIGHT, 0.96),
                    (0.5, GOLD, 0.92),
                    (1.0, GOLD_ANTIQUE, 0.86),
                ]
            } else if is_combo || choice == Some(Choice::Conditional) {
                &[
                    (0.0, 0x7cebe0, 0.92),
                    (0.5, CYAN, 0.85),
                    (1.0, 0x155e59, 0.80),
                ]
            } else if is_caution {
                &[
                    (0.0, CORAL, 0.82),
                    (0.55, 0x7d3c38, 0.78),
                    (1.0, 0x3b2224, 0.72),
                ]
            } else {
                &[
                    (0.0, 0x937c52, 0.78),
                    (0.55, 0x544730, 0.72),
                    (1.0, 0x2c2b26, 0.68),
                ]
            };

            if let Ok(body) = chamfered_path(&scene.factory, rect(x, y, w, h), 9.) {
                if let Ok(bg) = linear_gradient_v(target, y, y + h, body_stops) {
                    target.FillGeometry(&body, &bg, None);
                } else {
                    self.brush.SetColor(&color_a(BG, 0.95));
                    target.FillGeometry(&body, &self.brush, None);
                }
                // Horizontal Hextech energy sweep sheen across the crown when a card switches!
                if flash > 0.03 {
                    let sweep_w = 56.;
                    let sx = x - sweep_w * 0.4 + (w + sweep_w * 0.4) * ease;
                    if let Ok(sheen) = linear_gradient_h(
                        target,
                        sx,
                        sx + sweep_w,
                        &[
                            (0.0, energy_tint, 0.0),
                            (0.5, energy_tint, flash * 0.24),
                            (1.0, energy_tint, 0.0),
                        ],
                    ) {
                        target.PushAxisAlignedClip(
                            &rect(x + 3., y + 3., w - 6., h - 6.),
                            D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                        );
                        target.FillRectangle(&rect(sx, y + 3., sweep_w, h - 6.), &sheen);
                        target.PopAxisAlignedClip();
                    }
                }
                if let Ok(bevel) = linear_gradient_v(target, y, y + h, border_stops) {
                    target.DrawGeometry(
                        &body,
                        &bevel,
                        if best {
                            2.0
                        } else if sig.is_some() {
                            1.75
                        } else {
                            1.45
                        },
                        None,
                    );
                }
                if flash > 0.03 {
                    self.brush.SetColor(&color_a(energy_tint, flash * 0.68));
                    target.DrawGeometry(&body, &self.brush, 2.1, None);
                }
            }
            // Recessed inner filigree line
            if let Ok(inner) =
                chamfered_path(&scene.factory, rect(x + 4., y + 4., w - 8., h - 8.), 6.5)
            {
                let inner_rgb = if flash > 0.05 {
                    lerp_rgb(
                        if best || (sig.is_some() && !is_gem) {
                            GOLD
                        } else if is_gem || is_combo {
                            CYAN
                        } else {
                            GOLD_ANTIQUE
                        },
                        energy_tint,
                        flash * 0.85,
                    )
                } else if best || (sig.is_some() && !is_gem) {
                    GOLD
                } else if is_gem || is_combo {
                    CYAN
                } else {
                    GOLD_ANTIQUE
                };
                self.brush.SetColor(&color_a(
                    inner_rgb,
                    (if best {
                        0.42
                    } else if sig.is_some() {
                        0.36
                    } else {
                        0.24
                    } + flash * 0.42)
                        .min(0.95),
                ));
                target.DrawGeometry(&inner, &self.brush, 0.85, None);
            }

            // Preferred or God-Roll card: top-center diamond jewel; downward pointer reserved for #1 pick
            if best || sig.is_some() {
                let jewel_color = if best || !is_gem {
                    GOLD_BRIGHT
                } else {
                    0x6bf0e5
                };
                let jewel_rim = if best || !is_gem {
                    GOLD_ANTIQUE
                } else {
                    0x155e59
                };
                self.brush.SetColor(&color_a(jewel_color, 0.78));
                target.DrawLine(
                    windows_numerics::Vector2 {
                        X: mid_x - 32.,
                        Y: y,
                    },
                    windows_numerics::Vector2 {
                        X: mid_x - 7.,
                        Y: y,
                    },
                    &self.brush,
                    1.6,
                    None,
                );
                target.DrawLine(
                    windows_numerics::Vector2 {
                        X: mid_x + 7.,
                        Y: y,
                    },
                    windows_numerics::Vector2 {
                        X: mid_x + 32.,
                        Y: y,
                    },
                    &self.brush,
                    1.6,
                    None,
                );
                if let Ok(jewel) =
                    diamond_path(&scene.factory, mid_x, y, if best { 4.8 } else { 4.2 })
                {
                    self.brush.SetColor(&color(jewel_color));
                    target.FillGeometry(&jewel, &self.brush, None);
                    self.brush.SetColor(&color(jewel_rim));
                    target.DrawGeometry(&jewel, &self.brush, 1., None);
                }
            }
            if best {
                if let Ok(ptr) = pointer_down_path(&scene.factory, mid_x, y + h, 7.5, 8.5) {
                    if let Ok(grad) = linear_gradient_v(
                        target,
                        y + h,
                        y + h + 8.5,
                        &[(0., GOLD, 0.95), (1., GOLD_BRIGHT, 0.98)],
                    ) {
                        target.FillGeometry(&ptr, &grad, None);
                    } else {
                        self.brush.SetColor(&color(GOLD));
                        target.FillGeometry(&ptr, &self.brush, None);
                    }
                    self.brush.SetColor(&color_a(0x050d11, 0.8));
                    target.DrawGeometry(&ptr, &self.brush, 0.8, None);
                }
            }

            // Signature Breaking-Out Diamond Tier Crest (with pop-in re-emergence & shockwave ring on reroll!)
            let crest_cx = x + 33.;
            let crest_cy = y + 36.;
            let skill = card.id.and_then(fuze_contract::skill_choice::get);
            let (crest_letter, crest_fg, crest_fill, crest_top, crest_bot, crest_glow) =
                if let Some(choice_info) = skill {
                    (
                        choice_info.key,
                        0x4df2e4,
                        0x071e20,
                        0x7cebe0,
                        0x1ca89c,
                        false,
                    )
                } else if let Some(tier) = scene.reference.tiers.get(i).copied().flatten() {
                    let (letter, fg, fill, b_top, b_bot) = tier_diamond_palette(tier);
                    (
                        letter,
                        fg,
                        fill,
                        b_top,
                        b_bot,
                        matches!(tier, fuze_data::contextual_advice::Tier::S),
                    )
                } else {
                    (
                        if best { "S" } else { "—" },
                        if best { GOLD_BRIGHT } else { MUTED },
                        0x0e1b21,
                        if best { GOLD_BRIGHT } else { 0x6c828c },
                        if best { GOLD } else { 0x354852 },
                        best,
                    )
                };
            if animating {
                // Expanding diamond shockwave halo behind crest
                let ring_r = 17.5 + 14.5 * ease;
                let ring_a = (1.0 - ease) * 0.72;
                if ring_a > 0.02 {
                    if let Ok(ring) = diamond_path(&scene.factory, crest_cx, crest_cy, ring_r) {
                        self.brush.SetColor(&color_a(crest_top, ring_a));
                        target.DrawGeometry(&ring, &self.brush, 1.8 * (1.0 - ease * 0.5), None);
                    }
                }
                // Apply crisp scale matrix centered on (crest_cx, crest_cy) so both diamond AND breaking-out letter pop together!
                let s_total = scale * crest_scale;
                target.SetTransform(&windows_numerics::Matrix3x2 {
                    M11: s_total,
                    M12: 0.,
                    M21: 0.,
                    M22: s_total,
                    M31: crest_cx * scale * (1.0 - crest_scale),
                    M32: crest_cy * scale * (1.0 - crest_scale),
                });
            }
            self.draw_diamond_tier(
                scene,
                target,
                crest_cx,
                crest_cy,
                17.5,
                crest_letter,
                crest_fg,
                crest_fill,
                crest_top,
                crest_bot,
                false,
                crest_glow || flash > 0.25,
            );
            if animating {
                // Restore base viewport scale matrix
                target.SetTransform(&windows_numerics::Matrix3x2 {
                    M11: scale,
                    M12: 0.,
                    M21: 0.,
                    M22: scale,
                    M31: 0.,
                    M32: 0.,
                });
            }

            // ROW 1: Prominent Current Augment Identity Name (left) + Verdict (right)
            let (verdict_text, verdict_color) = if skill.is_some() {
                ("技能强化", CYAN)
            } else if sig.is_some() && is_combo {
                ("✦ 天胡成型", GOLD_BRIGHT)
            } else if is_gem {
                ("✦ 隐藏神卡", 0x4df2e4)
            } else if sig.is_some() {
                ("✦ 本命爽局", GOLD_BRIGHT)
            } else if best && is_combo {
                ("搭配优选", GOLD_BRIGHT)
            } else if best {
                ("本轮优选", GOLD_BRIGHT)
            } else if choice == Some(Choice::Conditional) {
                ("看阵容选", CYAN)
            } else if is_reroll {
                ("↻ 建议重随", CORAL)
            } else if is_weak {
                ("优先选别张", CORAL)
            } else {
                ("可选过渡", MUTED)
            };
            let title_base_color = if best || sig.is_some() {
                GOLD_BRIGHT
            } else {
                TEXT
            };
            let title_color = if anim_is_swap && flash > 0.05 {
                lerp_rgb(title_base_color, energy_tint, flash * 0.75)
            } else {
                title_base_color
            };
            self.draw_text_fmt(
                target,
                &scene.crown_formats.card_title,
                &card.title,
                rect(x + 60., y + 9. + title_slide_y, 152., 20.),
                title_color,
                text_alpha,
            );
            self.draw_text_fmt(
                target,
                &scene.crown_formats.verdict,
                verdict_text,
                rect(x + 212., y + 10. + title_slide_y, w - 224., 19.),
                verdict_color,
                text_alpha,
            );

            // ROW 2: Rolling Win Rate + Delta + Track Bar | Right Compact Sample Count
            let history = &scene.reference.history[i];
            let (win_fg, delta_fg, bar_fg) = win_rate_colors(history.delta_points, best);
            if let Some(choice_info) = skill {
                self.draw_text_fmt(
                    target,
                    &scene.crown_formats.sub_strip,
                    &format!("强化 {} 技能", choice_info.key),
                    rect(x + 60., y + 36. + title_slide_y * 0.6, 150., 20.),
                    CYAN,
                    text_alpha,
                );
            } else {
                let target_rate = history
                    .rate
                    .map(|r| r.value)
                    .or_else(|| parse_percent_rate(&card.win));
                let display_rate = match (animating, anim_prev_win, target_rate) {
                    (true, Some(prev), Some(curr)) => Some(prev + (curr - prev) * f64::from(ease)),
                    _ => target_rate,
                };
                let win_text = display_rate
                    .map(|r| format!("{:.1}%", r * 100.))
                    .unwrap_or_else(|| card.win.clone());
                let win_y = y
                    + 30.
                    + if anim_prev_win.is_none() {
                        title_slide_y * 0.7
                    } else {
                        0.0
                    };
                self.draw_text_fmt(
                    target,
                    &scene.crown_formats.win_rate,
                    &win_text,
                    rect(x + 60., win_y, 84., 28.),
                    win_fg,
                    if anim_prev_win.is_some() {
                        1.0
                    } else {
                        text_alpha
                    },
                );
                // Measure exact win-rate width so delta never collides
                let win_w = (|| -> Result<f32> {
                    let utf16: Vec<u16> = win_text.encode_utf16().collect();
                    let layout = scene.dw.CreateTextLayout(
                        &utf16,
                        &scene.crown_formats.win_rate,
                        120.,
                        32.,
                    )?;
                    let mut m = DWRITE_TEXT_METRICS::default();
                    layout.GetMetrics(&mut m)?;
                    Ok(m.width.ceil())
                })()
                .unwrap_or(62.)
                .min(76.);
                if let Some(delta) = history.delta_points {
                    let delta_str = format!("{delta:+.1}%");
                    self.draw_text_fmt(
                        target,
                        &scene.crown_formats.delta,
                        &delta_str,
                        rect(x + 60. + win_w + 5., win_y + 7., 58., 18.),
                        delta_fg,
                        text_alpha * 0.98,
                    );
                }
                if let Some(n) = history.rate.and_then(|r| r.games) {
                    let sample_short = if n < 200 {
                        format!("{}(偏少)", sample_count(n))
                    } else {
                        sample_count(n)
                    };
                    self.draw_text_fmt(
                        target,
                        &scene.crown_formats.meta,
                        &sample_short,
                        rect(x + 214., y + 39., w - 226., 16.),
                        MUTED,
                        text_alpha * 0.88,
                    );
                }
                // Sleek metallic win-rate track + hero-average diamond baseline marker
                let bar_x = x + 61.;
                let bar_y = y + 59.;
                let bar_w = 164.;
                self.rounded(target, rect(bar_x, bar_y, bar_w, 3.), 1.5, 0x12262e, None);
                if let Some(rate_val) = display_rate.filter(|r| *r > 0.) {
                    let fill_ratio = if anim_prev_win.is_none() && animating {
                        win_bar_ratio(rate_val) * ease
                    } else {
                        win_bar_ratio(rate_val)
                    };
                    self.rounded(
                        target,
                        rect(bar_x, bar_y, (bar_w * fill_ratio).max(2.), 3.),
                        1.5,
                        bar_fg,
                        None,
                    );
                }
                if let Some(hero) = history.hero_rate {
                    let bx = bar_x + bar_w * win_bar_ratio(hero);
                    if let Ok(tick) = diamond_path(&scene.factory, bx, bar_y + 1.5, 3.2) {
                        self.brush.SetColor(&color(0xd8e6ec));
                        target.FillGeometry(&tick, &self.brush, None);
                    }
                }
            }

            // ROW 3: Lower Recessed Tactical Signal Strip
            let strip_y = y + 71.;
            let strip_rect = rect(x + 12., strip_y, w - 24., 28.);
            if let Ok(strip_path) = chamfered_path(&scene.factory, strip_rect, 4.) {
                self.brush.SetColor(&color_a(0x050e12, 0.84));
                target.FillGeometry(&strip_path, &self.brush, None);
                self.brush.SetColor(&color_a(
                    if best {
                        0x4e3e20
                    } else if is_combo || is_gem {
                        0x1b4c4c
                    } else {
                        0x1b323b
                    },
                    0.85,
                ));
                target.DrawGeometry(&strip_path, &self.brush, 0.85, None);
            }
            let current_route = scene.reference.routes[i]
                .iter()
                .find(|r| r.kind == crate::stage_cards::RouteKind::Current);
            let urgent_conflict = scene.reference.mechanisms[i]
                .as_ref()
                .filter(|n| n.heading.contains("冲突") || !n.related.is_empty());
            let (strip_accent, strip_text, strip_rate): (u32, String, Option<String>) =
                if let Some(notice) = urgent_conflict {
                    (
                        CORAL,
                        format!("{} · {}", notice.heading, notice.summary),
                        None,
                    )
                } else if let Some(route) = current_route {
                    let rate_txt = route.rate.map(|r| format!("{:.1}%", r.value * 100.));
                    let prefix = if sig.is_some() {
                        "天胡组合"
                    } else {
                        "已成组合"
                    };
                    (
                        CYAN,
                        format!("{prefix} · 搭「{}」", route.partners),
                        rate_txt,
                    )
                } else if let Some(tag) = sig {
                    let sig_accent = if tag.hidden_gem {
                        0x4df2e4
                    } else {
                        GOLD_BRIGHT
                    };
                    if let Some(notice) = &scene.reference.mechanisms[i] {
                        (
                            sig_accent,
                            format!("{} · {}", notice.heading, notice.summary),
                            None,
                        )
                    } else {
                        (sig_accent, tag.callout.clone(), None)
                    }
                } else if let Some(cue) = &scene.reference.matchup_cues[i] {
                    (0x4df2e4, cue.clone(), None)
                } else if let Some(notice) = &scene.reference.mechanisms[i] {
                    (
                        GOLD_BRIGHT,
                        format!("{} · {}", notice.heading, notice.summary),
                        None,
                    )
                } else if let Some(pivot) = &scene.reference.build_pivots[i] {
                    (GOLD, pivot.clone(), None)
                } else if let Some(first_target) = scene.reference.future_targets[i].first() {
                    let extra = scene.reference.future_targets[i].len().saturating_sub(1);
                    let txt = if extra > 0 {
                        format!(
                            "可留搭配 · 后续找「{}」等{}项",
                            first_target.name,
                            extra + 1
                        )
                    } else {
                        format!("可留搭配 · 后续找「{}」", first_target.name)
                    };
                    (0x7dc4ce, txt, None)
                } else if skill.is_some() {
                    (CYAN, "+20 技能急速 · +10% 伤害/治疗/护盾".into(), None)
                } else {
                    let stages: Vec<String> = scene.reference.stage_rates[i]
                        .iter()
                        .enumerate()
                        .filter_map(|(idx, r)| {
                            r.map(|rate| format!("{}轮 {:.0}%", idx + 1, rate.value * 100.))
                        })
                        .collect();
                    if !stages.is_empty() {
                        (MUTED, stages.join(" · "), None)
                    } else if !card.ranking.is_empty() {
                        (MUTED, card.ranking.clone(), None)
                    } else {
                        (QUIET, "已识别 · 结合阵容与手感选择".into(), None)
                    }
                };

            if let Ok(dot) = diamond_path(&scene.factory, x + 22., strip_y + 14., 3.2) {
                self.brush.SetColor(&color_a(strip_accent, text_alpha));
                target.FillGeometry(&dot, &self.brush, None);
            }
            let text_w = if strip_rate.is_some() {
                w - 94.
            } else {
                w - 44.
            };
            self.draw_text_fmt(
                target,
                &scene.crown_formats.sub_strip,
                &strip_text,
                rect(x + 30., strip_y + 6. + strip_slide_y, text_w, 17.),
                if current_route.is_some() {
                    TEXT
                } else if strip_accent == MUTED || strip_accent == QUIET {
                    MUTED
                } else {
                    strip_accent
                },
                text_alpha * 0.96,
            );
            if let Some(rate_txt) = strip_rate {
                self.draw_text_fmt(
                    target,
                    &scene.crown_formats.delta,
                    &rate_txt,
                    rect(x + w - 62., strip_y + 5. + strip_slide_y, 46., 18.),
                    CYAN,
                    text_alpha,
                );
            }
        }
        target.EndDraw(None, None)
    }
}
