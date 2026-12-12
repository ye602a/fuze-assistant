//! Selection screen evidence from bounded pixel samples, without OCR or encoding.
use crate::{
    titles::{four_center, regions, ui_viewport, Atlas, Region},
    CardSlots, Layout,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Evidence {
    Visible,
    /// Three title-shaped regions without reroll evidence: only skill OCR may admit this.
    TitlesOnly,
    Partial,
    Absent,
    Uncertain,
}

pub fn buttons(width: u32, height: u32) -> Result<[Region; 3], &'static str> {
    regions(width, height)?;
    let (origin_x, ui_w, ui_h) = ui_viewport(width, height);
    let origin_y = (height as f64 - ui_h) / 2.;
    Ok(std::array::from_fn(|i| Region {
        x: (origin_x + (0.2305 + i as f64 * 0.1855 + 0.168 * 0.56) * ui_w).round() as u32,
        y: (origin_y + 0.63 * ui_h).round() as u32,
        width: (0.168 * 0.34 * ui_w).round().max(1.) as u32,
        height: (0.045 * ui_h).round().max(1.) as u32,
    }))
}

pub fn buttons_for(
    width: u32,
    height: u32,
    layout: Layout,
) -> Result<CardSlots<Region>, &'static str> {
    let ordinary = buttons(width, height)?;
    let (origin_x, ui_w, ui_h) = ui_viewport(width, height);
    let origin_y = (height as f64 - ui_h) / 2.;
    Ok(match layout {
        Layout::Three => ordinary.into(),
        Layout::Four => CardSlots::from_fn(layout, |i| Region {
            // The center of each reroll is four pixels right of its card at 1080p.
            // Sample the straight middle of the border, away from rounded corners.
            x: (origin_x + (four_center(i) + (4. - 21.) / 1920.) * ui_w).round() as u32,
            y: (origin_y + 728. / 1080. * ui_h).round() as u32,
            width: (42. / 1920. * ui_w).round() as u32,
            height: (60. / 1080. * ui_h).round() as u32,
        }),
    })
}

fn sample(atlas: &Atlas<'_>, slot: usize, mut take: impl FnMut(u8, u8, u8)) -> usize {
    let w = atlas.title_width as usize;
    let h = atlas.title_height as usize;
    let mut count = 0;
    for y in (0..h).step_by((h / 48).max(1)) {
        for x in (0..w).step_by((w / 120).max(1)) {
            let i = (y * w * atlas.layout.count() + slot * w + x) * 4;
            let p = &atlas.bytes()[i..i + 3];
            take(p[2], p[1], p[0]);
            count += 1;
        }
    }
    count
}

fn title_visible(atlas: &Atlas<'_>, slot: usize) -> bool {
    let (mut bright, mut dark) = (0, 0);
    let n = sample(atlas, slot, |r, g, b| {
        bright += usize::from(r > 180 && g > 180 && b > 170);
        dark += usize::from(r.max(g).max(b) < 55);
    }) as f64;
    bright as f64 / n >= 0.004 && dark as f64 / n >= 0.72
}

/// Relaxed dark-UI check used only alongside multiple reroll buttons so an
/// already-open selection screen whose title bands are partially occluded by
/// an in-game hover tooltip (dark tooltip panel + dense text/borders) stays
/// `Partial` rather than dropping to `Uncertain` and prematurely closing.
fn occluded_title_visible(atlas: &Atlas<'_>, slot: usize) -> bool {
    let (mut bright, mut dark) = (0, 0);
    let n = sample(atlas, slot, |r, g, b| {
        bright += usize::from(r > 180 && g > 180 && b > 170);
        dark += usize::from(r.max(g).max(b) < 75);
    }) as f64;
    bright as f64 / n >= 0.004 && dark as f64 / n >= 0.35
}

/// Count aligned horizontal button borders, independent of gold/gray button color.
/// The older three-slot color probe can see the four-card frames as button pixels.
pub fn aligned_four_buttons(atlas: &Atlas<'_>) -> usize {
    debug_assert_eq!(atlas.layout, Layout::Four);
    let w = atlas.title_width as usize;
    let h = atlas.title_height as usize;
    let row_step = (h / 28).max(1);
    let brightness = |slot, x, y| {
        let offset: usize = (y * w * 4 + slot * w + x) * 4;
        atlas.bytes()[offset..offset + 3]
            .iter()
            .map(|&v| i16::from(v))
            .sum::<i16>()
    };
    let tops: [Option<usize>; 4] = std::array::from_fn(|slot| {
        (row_step..h / 2)
            .map(|y| {
                let strong = (0..7)
                    .filter(|&i| {
                        let x = (w - 1) * i / 6;
                        brightness(slot, x, y) - brightness(slot, x, y - row_step) >= 90
                    })
                    .count();
                (y, strong)
            })
            .filter(|&(_, strong)| strong >= 5)
            .max_by_key(|&(y, strong)| (strong, std::cmp::Reverse(y)))
            .map(|(y, _)| y)
    });
    tops.iter()
        .flatten()
        .map(|&y| {
            tops.iter()
                .flatten()
                .filter(|&&r| y.abs_diff(r) <= row_step)
                .count()
        })
        .max()
        .unwrap_or(0)
}

/// Recognize the four-card geometry independently of the reroll controls.
/// Three framed slots suffice while the fourth card is animating.
pub fn has_four_card_borders(
    width: usize,
    height: usize,
    pixel: impl Fn(usize, usize, usize) -> [u8; 3],
) -> bool {
    // The title crops cut just inside the sides of each Maestro card. Compare
    // each upright side against the darker interior, above the title line.
    let edge = (width * 6 / 100).max(1);
    let inset = width / 6;
    let span = height * 2 / 3;
    let brightness = |p: [u8; 3]| p.into_iter().map(i16::from).sum::<i16>();
    (0..4)
        .filter(|&slot| {
            let upright = |side: std::ops::Range<usize>, inward: fn(usize, usize) -> usize| {
                side.into_iter().any(|x| {
                    (0..20)
                        .filter(|&row| {
                            let y = row * span / 19;
                            let inside = pixel(slot, inward(x, inset), y);
                            inside.into_iter().all(|v| v < 65)
                                && brightness(pixel(slot, x, y)) - brightness(inside) >= 90
                        })
                        .take(16)
                        .count()
                        == 16
                })
            };
            upright(0..edge, |x, n| x + n) && upright(width - edge..width, |x, n| x - n)
        })
        .take(3)
        .count()
        == 3
}

pub fn classify_four(titles: &Atlas<'_>, aligned_buttons: usize, card_borders: bool) -> Evidence {
    let has_title = (0..4).any(|slot| title_visible(titles, slot));
    let has_occluded_title = has_title || (0..4).any(|slot| occluded_title_visible(titles, slot));
    if card_borders {
        return if has_title {
            Evidence::Visible
        } else {
            Evidence::Partial
        };
    }
    match (has_title, has_occluded_title, aligned_buttons) {
        (true, _, 2..) => Evidence::Visible,
        (true, _, 1) | (false, true, 2..) => Evidence::Partial,
        (false, _, 0) => Evidence::Absent,
        _ => Evidence::Uncertain,
    }
}

pub fn classify(titles: &Atlas<'_>, buttons: &Atlas<'_>) -> Evidence {
    let mut title_slots = 0;
    let mut occluded_title_slots = 0;
    let mut button_slots = 0;
    for slot in 0..3 {
        let visible = title_visible(titles, slot);
        title_slots += usize::from(visible);
        occluded_title_slots += usize::from(visible || occluded_title_visible(titles, slot));
        let mut button = 0;
        let n = sample(buttons, slot, |r, g, b| {
            let max = r.max(g).max(b);
            let min = r.min(g).min(b);
            // Preserve v0.6.3's muted/disabled button and bright-border evidence.
            // Stricter replacement thresholds lost valid partially occluded cards
            // after downscaling, even though their title was readable by OCR.
            let gray = (65..=190).contains(&max) && max - min <= 60;
            let gold = r >= 100 && (70..=190).contains(&g) && b <= 135;
            let cyan = g >= 105 && b >= 105 && r <= 120;
            let border = max >= 145 && min >= 105 && max - min <= 85;
            button += usize::from(gray || gold || cyan || border);
        }) as f64;
        button_slots += usize::from(button as f64 / n >= 0.08);
    }
    if button_slots >= 2 && title_slots >= 1 {
        Evidence::Visible
    } else if title_slots == 3 && button_slots == 0 {
        Evidence::TitlesOnly
    } else if (button_slots >= 1 && title_slots >= 1)
        || (button_slots >= 2 && occluded_title_slots >= 1)
    {
        Evidence::Partial
    } else if button_slots == 0 && title_slots == 0 {
        Evidence::Absent
    } else {
        Evidence::Uncertain
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_button_layouts_follow_the_centered_viewport() {
        for ((w, h), (x, y)) in [
            ((3440, 1440), (440, 0)),
            ((5120, 1440), (1280, 0)),
            ((2560, 1600), (0, 80)),
        ] {
            let shift = |r: Region| Region {
                x: r.x + x,
                y: r.y + y,
                ..r
            };
            assert_eq!(
                buttons(w, h).unwrap(),
                buttons(2560, 1440).unwrap().map(shift)
            );
            for layout in [Layout::Three, Layout::Four] {
                assert_eq!(
                    buttons_for(w, h, layout).unwrap(),
                    buttons_for(2560, 1440, layout).unwrap().map(shift)
                );
            }
        }
    }

    #[test]
    fn three_titles_without_buttons_only_admit_the_skill_probe() {
        let (w, h) = (120, 48);
        let mut t = vec![0u8; w * h * 12];
        let mut b = vec![0u8; t.len()];
        for slot in 0..3 {
            for x in 20..60 {
                let i = (24 * w * 3 + slot * w + x) * 4;
                t[i..i + 3].fill(220);
            }
        }
        let evidence = |b: &[u8]| {
            classify(
                &Atlas::new(&t, w as u32, h as u32).unwrap(),
                &Atlas::new(b, w as u32, h as u32).unwrap(),
            )
        };
        assert_eq!(evidence(&b), Evidence::TitlesOnly);
        // One remaining reroll button retains the existing partial-screen path.
        for y in 0..h {
            for x in 0..w {
                let i = (y * w * 3 + x) * 4;
                b[i..i + 3].fill(125);
            }
        }
        assert_eq!(evidence(&b), Evidence::Partial);
        b.fill(125);
        assert_eq!(evidence(&b), Evidence::Visible);
    }
    #[test]
    fn requires_titles_and_multiple_buttons_and_handles_dark_or_busy_scenes() {
        let mut t = vec![0u8; 120 * 48 * 12];
        let mut b = vec![0u8; t.len()];
        let evidence = |t: &[u8], b: &[u8]| {
            classify(
                &Atlas::new(t, 120, 48).unwrap(),
                &Atlas::new(b, 120, 48).unwrap(),
            )
        };
        assert_eq!(evidence(&t, &b), Evidence::Absent);
        for i in 0..300 {
            t[i * 4..i * 4 + 3].fill(220);
        }
        assert_eq!(evidence(&t, &b), Evidence::TitlesOnly);
        b.fill(125);
        assert_eq!(evidence(&t, &b), Evidence::Visible);
        t.fill(220);
        assert_eq!(evidence(&t, &b), Evidence::Uncertain);
        for (w, h) in [(1280, 720), (1920, 1080), (3840, 2160)] {
            for r in buttons(w, h).unwrap() {
                assert!(r.x + r.width <= w && r.y + r.height <= h);
            }
        }
    }

    #[test]
    fn hover_tooltip_occluding_all_three_titles_stays_partial_while_buttons_remain() {
        let (w, h) = (120usize, 48usize);
        // Simulate a dark hover tooltip with dense text/icons across all 3 title crops:
        // ~50% dark (<75) backdrop + ~50% brighter text/icons, so strict title_visible (dark>=72%)
        // is false on every slot, yet occluded_title_visible is true.
        let mut t = vec![0u8; w * h * 12];
        for y in 0..h {
            for x in 0..w * 3 {
                let i = (y * w * 3 + x) * 4;
                if y < h / 2 {
                    t[i..i + 3].copy_from_slice(&[64, 52, 40]); // dark petrol tooltip backdrop (<75)
                } else {
                    t[i..i + 3].copy_from_slice(&[200, 200, 200]); // tooltip body text / icons
                }
            }
        }
        let mut b = vec![0u8; t.len()];
        // Without reroll buttons, a lone dark tooltip must remain Absent (never opens).
        assert_eq!(
            classify(
                &Atlas::new(&t, w as u32, h as u32).unwrap(),
                &Atlas::new(&b, w as u32, h as u32).unwrap(),
            ),
            Evidence::Absent
        );
        // With 2+ visible reroll buttons at the bottom, tooltip-occluded titles stay Partial.
        b.fill(125);
        assert_eq!(
            classify(
                &Atlas::new(&t, w as u32, h as u32).unwrap(),
                &Atlas::new(&b, w as u32, h as u32).unwrap(),
            ),
            Evidence::Partial
        );
        // Symmetric four-card hover tooltip check.
        let mut t4 = vec![0u8; w * h * 16];
        for y in 0..h {
            for x in 0..w * 4 {
                let i = (y * w * 4 + x) * 4;
                if y < h / 2 {
                    t4[i..i + 3].copy_from_slice(&[64, 52, 40]);
                } else {
                    t4[i..i + 3].copy_from_slice(&[200, 200, 200]);
                }
            }
        }
        let atlas4 = Atlas::with_layout(&t4, w as u32, h as u32, Layout::Four).unwrap();
        assert_eq!(classify_four(&atlas4, 2, false), Evidence::Partial);
        assert_eq!(classify_four(&atlas4, 0, false), Evidence::Absent);
    }
}
