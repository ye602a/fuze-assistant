use fuze_contract::{
    selection_pixels::Evidence,
    titles::{ui_viewport, Region},
};

#[derive(Clone, Copy, Default)]
pub enum PickProbe {
    #[default]
    Off,
    Offer,
    Click,
}

impl PickProbe {
    pub(crate) fn regions(
        self,
        evidence: Option<Evidence>,
        (width, height): (u32, u32),
    ) -> Option<[Region; 2]> {
        if matches!(self, Self::Off)
            || (matches!(self, Self::Offer) && evidence != Some(Evidence::Visible))
        {
            return None;
        }
        // The inventory is anchored to the physical bottom edge. Card art is
        // part of the centered selection panel and has a separate viewport.
        let center = width / 2;
        let hud_left = center.saturating_sub(height * 55 / 100);
        let hud_right = center.saturating_sub(height * 12 / 100);
        let hud_top = height * 884 / 1000;
        let (origin_x, ui_w, ui_h) = ui_viewport(width, height);
        let origin_y = (height as f64 - ui_h) / 2.;
        let left_in_panel = (ui_w * 212. / 1000.).floor() - (ui_h * 61. / 1000.).floor();
        let cards_left = (origin_x + left_in_panel.max(0.)) as u32;
        let cards_right = width - cards_left;
        if hud_right <= hud_left {
            return None;
        }
        Some([
            Region {
                x: hud_left,
                y: hud_top,
                width: hud_right - hud_left,
                height: height - hud_top,
            },
            Region {
                x: cards_left,
                y: (origin_y + ui_h * 227. / 1000.) as u32,
                width: cards_right - cards_left,
                height: (ui_h * 118. / 1000.) as u32,
            },
        ])
    }
}

/// Two short strips of a sampled frame. Their coordinates are in physical screen pixels.
#[derive(Clone, Copy)]
pub struct PixelStrip<'a> {
    bytes: &'a [u8],
    stride: usize,
    bounds: Region,
}

impl<'a> PixelStrip<'a> {
    pub fn new(bytes: &'a [u8], stride: usize, bounds: Region) -> Option<Self> {
        if bounds.width == 0
            || bounds.height == 0
            || stride < bounds.width as usize * 4
            || bytes.len()
                < (bounds.height as usize - 1)
                    .checked_mul(stride)?
                    .checked_add(bounds.width as usize * 4)?
        {
            return None;
        }
        Some(Self {
            bytes,
            stride,
            bounds,
        })
    }

    #[inline]
    pub fn luminance(&self, x: i32, y: i32) -> f32 {
        let x = (x as u32).wrapping_sub(self.bounds.x);
        let y = (y as u32).wrapping_sub(self.bounds.y);
        if x >= self.bounds.width || y >= self.bounds.height {
            return 0.;
        }
        let i = y as usize * self.stride + x as usize * 4;
        let b = u16::from(self.bytes[i]);
        let g = u16::from(self.bytes[i + 1]);
        let r = u16::from(self.bytes[i + 2]);
        f32::from(b + 5 * g + 2 * r) / 8.
    }

    /// Sample a centered `side x side` square from this BGRA strip into an exact
    /// 64x64 RGB8 buffer for the <1MB augment icon encoder.
    pub fn rgb_square_64(&self, cx: f32, cy: f32, side: f32) -> Option<Vec<u8>> {
        if !cx.is_finite() || !cy.is_finite() || !side.is_finite() || side < 8.0 {
            return None;
        }
        let half = side * 0.5;
        let left = cx - half;
        let top = cy - half;
        let right = cx + half;
        let bottom = cy + half;
        let bx0 = self.bounds.x as f32;
        let by0 = self.bounds.y as f32;
        let bx1 = (self.bounds.x + self.bounds.width) as f32;
        let by1 = (self.bounds.y + self.bounds.height) as f32;
        if left < bx0 - 1.0 || top < by0 - 1.0 || right > bx1 + 1.0 || bottom > by1 + 1.0 {
            return None;
        }
        const N: usize = 64;
        let mut out = vec![0u8; N * N * 3];
        let max_x = self.bounds.width - 1;
        let max_y = self.bounds.height - 1;
        for dy in 0..N {
            let fy = ((top + (dy as f32 + 0.5) * side / N as f32) - by0).clamp(0.0, max_y as f32);
            let y0 = (fy.floor() as u32).min(max_y);
            let y1 = (y0 + 1).min(max_y);
            let wy = fy - y0 as f32;
            let row0 = y0 as usize * self.stride;
            let row1 = y1 as usize * self.stride;
            for dx in 0..N {
                let fx =
                    ((left + (dx as f32 + 0.5) * side / N as f32) - bx0).clamp(0.0, max_x as f32);
                let x0 = (fx.floor() as u32).min(max_x);
                let x1 = (x0 + 1).min(max_x);
                let wx = fx - x0 as f32;
                let w00 = (1.0 - wx) * (1.0 - wy);
                let w10 = wx * (1.0 - wy);
                let w01 = (1.0 - wx) * wy;
                let w11 = wx * wy;
                let i00 = row0 + x0 as usize * 4;
                let i10 = row0 + x1 as usize * 4;
                let i01 = row1 + x0 as usize * 4;
                let i11 = row1 + x1 as usize * 4;
                let dst = (dy * N + dx) * 3;
                // BGRA -> RGB
                for (dst_c, src_c) in [(0, 2), (1, 1), (2, 0)] {
                    let v = self.bytes[i00 + src_c] as f32 * w00
                        + self.bytes[i10 + src_c] as f32 * w10
                        + self.bytes[i01 + src_c] as f32 * w01
                        + self.bytes[i11 + src_c] as f32 * w11;
                    out[dst + dst_c] = v.round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        Some(out)
    }
}

#[derive(Clone, Copy)]
pub struct PickPixels<'a> {
    pub screen: (u32, u32),
    pub hud: PixelStrip<'a>,
    pub cards: PixelStrip<'a>,
}

impl<'a> PickPixels<'a> {
    /// Extract all visible card icon squares into a contiguous `layout.count() * 64 * 64 * 3`
    /// RGB8 buffer using the exact centered panel geometry shared with `augment_picks::hud`.
    pub fn card_icons_rgb64(&self, layout: fuze_contract::Layout) -> Option<Vec<u8>> {
        let (w, h) = self.screen;
        let regions = fuze_contract::titles::regions_for(w, h, layout).ok()?;
        let (origin_x, ui_w, ui_h) = ui_viewport(w, h);
        let origin_y = (f64::from(h) - ui_h) / 2.;
        let cy = (origin_y + ui_h * 0.286) as f32;
        let side = (ui_h * 0.116) as f32;
        let mut packed = Vec::with_capacity(layout.count() * 64 * 64 * 3);
        for i in 0..layout.count() {
            let cx = match layout {
                fuze_contract::Layout::Three => {
                    (origin_x + ui_w * (0.309 + 0.191 * i as f64)) as f32
                }
                fuze_contract::Layout::Four => regions[i].x as f32 + regions[i].width as f32 / 2.,
            };
            packed.extend_from_slice(&self.cards.rgb_square_64(cx, cy, side)?);
        }
        Some(packed)
    }
    pub(crate) fn packed(
        bytes: &'a [u8],
        [hud, cards]: [Region; 2],
        screen: (u32, u32),
    ) -> Option<Self> {
        let stride = (hud.width + cards.width) as usize * 4;
        Some(Self {
            screen,
            hud: PixelStrip::new(bytes, stride, hud)?,
            cards: PixelStrip::new(bytes.get(hud.width as usize * 4..)?, stride, cards)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supplementation_fits_the_roi_budget_and_stays_off_between_offers() {
        for screen in [
            (852, 480),
            (1920, 1080),
            (2560, 1440),
            (4096, 2160),
            (3440, 1440),
            (5120, 1440),
            (2560, 1600),
        ] {
            assert!(PickProbe::Off
                .regions(Some(Evidence::Visible), screen)
                .is_none());
            assert!(PickProbe::Offer
                .regions(Some(Evidence::Absent), screen)
                .is_none());
            assert!(PickProbe::Click
                .regions(Some(Evidence::Absent), screen)
                .is_some());
            let areas = PickProbe::Offer
                .regions(Some(Evidence::Visible), screen)
                .unwrap();
            assert!(areas.iter().map(|r| r.width).sum::<u32>() <= 4096);
            assert!(areas.iter().all(|r| {
                r.height <= 256 && r.x + r.width <= screen.0 && r.y + r.height <= screen.1
            }));
        }
    }

    #[test]
    fn card_strip_follows_the_viewport_and_hud_stays_at_the_bottom() {
        let [_, base_cards] = PickProbe::Click.regions(None, (2560, 1440)).unwrap();
        for ((w, h), (x, y)) in [
            ((3440, 1440), (440, 0)),
            ((5120, 1440), (1280, 0)),
            ((2560, 1600), (0, 80)),
        ] {
            let [hud, cards] = PickProbe::Click.regions(None, (w, h)).unwrap();
            assert_eq!(hud.y + hud.height, h);
            assert_eq!(
                cards,
                Region {
                    x: base_cards.x + x,
                    y: base_cards.y + y,
                    ..base_cards
                }
            );
        }
    }

    #[test]
    fn card_icons_rgb64_samples_bgra_to_rgb_for_both_layouts() {
        let (w, h) = (1920u32, 1080u32);
        let [hud_r, cards_r] = PickProbe::Offer
            .regions(Some(Evidence::Visible), (w, h))
            .unwrap();
        let hud_bytes = vec![0u8; (hud_r.width * hud_r.height * 4) as usize];
        let mut card_bytes = vec![0u8; (cards_r.width * cards_r.height * 4) as usize];
        for px in card_bytes.chunks_exact_mut(4) {
            px.copy_from_slice(&[10, 20, 30, 255]);
        }
        let pick = PickPixels {
            screen: (w, h),
            hud: PixelStrip::new(&hud_bytes, hud_r.width as usize * 4, hud_r).unwrap(),
            cards: PixelStrip::new(&card_bytes, cards_r.width as usize * 4, cards_r).unwrap(),
        };
        for layout in [fuze_contract::Layout::Three, fuze_contract::Layout::Four] {
            let icons = pick.card_icons_rgb64(layout).unwrap();
            assert_eq!(icons.len(), layout.count() * 64 * 64 * 3);
            assert_eq!(&icons[..3], &[30, 20, 10]);
            assert_eq!(&icons[icons.len() - 3..], &[30, 20, 10]);
        }
        assert!(pick.cards.rgb_square_64(0.0, 0.0, 64.0).is_none());
        assert!(pick.cards.rgb_square_64(960.0, 300.0, 4.0).is_none());
    }
}
