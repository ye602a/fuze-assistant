//! Artwork fingerprints for identifying known augment icons before title OCR.

use fuze_contract::titles::Region;

const SHAPE_SIDE: usize = 12;
const SHAPE_LEN: usize = SHAPE_SIDE * SHAPE_SIDE;
const MAX_LUMA: u64 = 255 * 256;
const MIN_SHAPE_NORM: f32 = 1e-3;
pub const MAX_ENTRIES: usize = 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct IconFingerprint {
    dhash: u64,
    shape: [f32; SHAPE_LEN],
}

impl IconFingerprint {
    /// Read a crop from a top-down BGRA8 frame with full, possibly padded rows.
    pub fn from_bgra(
        bgra: &[u8],
        width: u32,
        height: u32,
        stride_bytes: usize,
        region: Region,
    ) -> Option<Self> {
        Self::from_pixels::<4>(bgra, width, height, stride_bytes, region)
    }

    /// Read a crop from a top-down, tightly packed RGB8 frame.
    pub fn from_rgb(rgb: &[u8], width: u32, height: u32, region: Region) -> Option<Self> {
        let stride_bytes = (width as usize).checked_mul(3)?;
        Self::from_pixels::<3>(rgb, width, height, stride_bytes, region)
    }

    fn from_pixels<const PIXEL_BYTES: usize>(
        pixels: &[u8],
        width: u32,
        height: u32,
        stride_bytes: usize,
        region: Region,
    ) -> Option<Self> {
        if region.width == 0
            || region.height == 0
            || region.x.checked_add(region.width)? > width
            || region.y.checked_add(region.height)? > height
            || stride_bytes < (width as usize).checked_mul(PIXEL_BYTES)?
            || pixels.len() < stride_bytes.checked_mul(height as usize)?
        {
            return None;
        }

        let cell_area = u64::from(region.width) * u64::from(region.height);
        let max_cell_sum = cell_area.checked_mul(MAX_LUMA)?;
        let luminance = |x: usize, y: usize| {
            let i = y * stride_bytes + x * PIXEL_BYTES;
            let (r, b) = if PIXEL_BYTES == 4 {
                (pixels[i + 2], pixels[i])
            } else {
                (pixels[i], pixels[i + 2])
            };
            // Integer BT.601 weights scaled by 256 keep equal gradient cells equal.
            77 * u32::from(r) + 150 * u32::from(pixels[i + 1]) + 29 * u32::from(b)
        };

        let sums = area_sums::<SHAPE_SIDE, SHAPE_SIDE>(region, luminance);
        let mut shape = [0.0; SHAPE_LEN];
        let scale = (max_cell_sum as f32).recip();
        for (value, sum) in shape.iter_mut().zip(sums.into_iter().flatten()) {
            *value = sum as f32 * scale;
        }
        let mean = shape.iter().sum::<f32>() / SHAPE_LEN as f32;
        let mut norm_squared = 0.0;
        for value in &mut shape {
            *value -= mean;
            norm_squared += *value * *value;
        }
        let norm = norm_squared.sqrt();
        if norm < MIN_SHAPE_NORM {
            return None;
        }
        let inverse_norm = norm.recip();
        for value in &mut shape {
            *value *= inverse_norm;
        }

        let mut dhash = 0;
        for row in area_sums::<9, 8>(region, luminance) {
            for pair in row.windows(2) {
                dhash = (dhash << 1) | u64::from(pair[0] > pair[1]);
            }
        }
        Some(Self { dhash, shape })
    }

    pub fn hamming_distance(&self, other: &Self) -> u32 {
        (self.dhash ^ other.dhash).count_ones()
    }

    pub fn cosine_similarity(&self, other: &Self) -> f32 {
        // Independent lanes let the optimizer vectorize the dot product.
        let mut dot = [0.0; 4];
        for (left, right) in self.shape.chunks_exact(4).zip(other.shape.chunks_exact(4)) {
            for i in 0..4 {
                dot[i] += left[i] * right[i];
            }
        }
        dot.into_iter().sum::<f32>().clamp(-1.0, 1.0)
    }
}

/// Sum box-filtered cells in integer coordinates. A pixel spans `COLS` by `ROWS`
/// units, so every output cell has the same area, even for subpixel boundaries.
fn area_sums<const COLS: usize, const ROWS: usize>(
    region: Region,
    luminance: impl Fn(usize, usize) -> u32,
) -> [[u64; COLS]; ROWS] {
    let (cols, rows) = (COLS as u64, ROWS as u64);
    let (cell_width, cell_height) = (u64::from(region.width), u64::from(region.height));
    let (origin_x, origin_y) = (region.x as usize, region.y as usize);
    std::array::from_fn(|row| {
        let top = row as u64 * cell_height;
        let bottom = top + cell_height;
        std::array::from_fn(|col| {
            let left = col as u64 * cell_width;
            let right = left + cell_width;
            let source_columns = left / cols..right.div_ceil(cols);
            let mut sum = 0;
            for y in top / rows..bottom.div_ceil(rows) {
                let pixel_top = y * rows;
                let overlap_y = bottom.min(pixel_top + rows) - top.max(pixel_top);
                for x in source_columns.clone() {
                    let pixel_left = x * cols;
                    let overlap_x = right.min(pixel_left + cols) - left.max(pixel_left);
                    let value = luminance(origin_x + x as usize, origin_y + y as usize);
                    sum += u64::from(value) * overlap_x * overlap_y;
                }
            }
            sum
        })
    })
}

#[derive(Clone, Copy, Debug)]
pub struct MatchConfig {
    pub max_hamming: u32,
    pub min_cosine: f32,
    pub min_margin: f32,
}

impl Default for MatchConfig {
    fn default() -> Self {
        Self {
            max_hamming: 10,
            min_cosine: 0.90,
            min_margin: 0.05,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IconMatch {
    pub augment_id: u32,
    pub cosine: f32,
    pub hamming: u32,
    pub margin: f32,
}

#[derive(Default)]
pub struct IconBank {
    entries: Vec<(u32, IconFingerprint)>,
}

impl IconBank {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Insert one template per nonzero augment ID, replacing it if already present.
    pub fn insert(&mut self, augment_id: u32, fp: IconFingerprint) -> bool {
        if augment_id == 0 {
            return false;
        }
        if let Some((_, existing)) = self.entries.iter_mut().find(|entry| entry.0 == augment_id) {
            *existing = fp;
        } else if self.len() < MAX_ENTRIES {
            self.entries.push((augment_id, fp));
        } else {
            return false;
        }
        true
    }

    /// Rank the entire bank by cosine before applying the confidence gates.
    pub fn match_best(&self, query: &IconFingerprint, cfg: MatchConfig) -> Option<IconMatch> {
        let (mut best, rest) = self.entries.split_first()?;
        let mut best_cosine = query.cosine_similarity(&best.1);
        let mut second_cosine = f32::NEG_INFINITY;
        for entry in rest {
            let cosine = query.cosine_similarity(&entry.1);
            let runner_up = if cosine > best_cosine || (cosine == best_cosine && entry.0 < best.0) {
                let previous = best_cosine;
                best = entry;
                best_cosine = cosine;
                previous
            } else {
                cosine
            };
            second_cosine = second_cosine.max(runner_up);
        }

        let margin = if rest.is_empty() {
            best_cosine
        } else {
            best_cosine - second_cosine
        };
        let hamming = query.hamming_distance(&best.1);
        (best_cosine != second_cosine
            && best_cosine >= cfg.min_cosine
            && hamming <= cfg.max_hamming
            && margin >= cfg.min_margin)
            .then_some(IconMatch {
                augment_id: best.0,
                cosine: best_cosine,
                hamming,
                margin,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIDE: u32 = 72;
    const FULL_ICON: Region = Region {
        x: 0,
        y: 0,
        width: SIDE,
        height: SIDE,
    };

    fn artwork(x: u32, y: u32) -> u8 {
        if (18..54).contains(&x) && (18..42).contains(&y) {
            160
        } else if (30..54).contains(&x) && (42..54).contains(&y) {
            96
        } else {
            32
        }
    }

    fn gray_fingerprint(sample: impl Fn(u32, u32) -> u8) -> IconFingerprint {
        let mut rgb = Vec::new();
        for y in 0..SIDE {
            for x in 0..SIDE {
                rgb.extend_from_slice(&[sample(x, y); 3]);
            }
        }
        IconFingerprint::from_rgb(&rgb, SIDE, SIDE, FULL_ICON).unwrap()
    }

    fn shifted_artwork(x: u32, y: u32) -> u8 {
        artwork(x.saturating_sub(1), y.saturating_sub(1))
    }

    #[test]
    fn padded_bgra_and_rgb_produce_the_same_exact_match() {
        let width = SIDE + 5;
        let height = SIDE + 7;
        let region = Region {
            x: 2,
            y: 3,
            ..FULL_ICON
        };
        let stride = width as usize * 4 + 7;
        let mut rgb = Vec::new();
        let mut bgra = vec![255; stride * height as usize];
        for y in 0..height {
            for x in 0..width {
                let intensity = artwork(x.saturating_sub(region.x), y.saturating_sub(region.y));
                let red = intensity;
                let green = intensity / 2 + 16;
                let blue = 255 - intensity;
                rgb.extend_from_slice(&[red, green, blue]);
                let i = y as usize * stride + x as usize * 4;
                bgra[i..i + 4].copy_from_slice(&[blue, green, red, x as u8]);
            }
        }
        let reference = IconFingerprint::from_rgb(&rgb, width, height, region).unwrap();
        let query = IconFingerprint::from_bgra(&bgra, width, height, stride, region).unwrap();
        assert_eq!(reference, query);
        assert!(query.dhash != 0);
        assert!(query.shape.iter().sum::<f32>().abs() < 1e-4);

        let mut bank = IconBank::new();
        assert!(bank.insert(7, reference));
        let hit = bank.match_best(&query, MatchConfig::default()).unwrap();
        assert_eq!(hit.augment_id, 7);
        assert_eq!(hit.hamming, 0);
        assert!(hit.cosine > 0.9999);
        assert_eq!(hit.margin, hit.cosine);
    }

    #[test]
    fn area_average_weights_partial_pixels() {
        let region = Region {
            width: 2,
            height: 1,
            ..FULL_ICON
        };
        assert_eq!(
            area_sums::<3, 1>(region, |x, _| x as u32 * 10),
            [[0, 10, 20]]
        );
    }

    #[test]
    fn brightness_and_contrast_changes_preserve_the_match() {
        let mut bank = IconBank::new();
        assert!(bank.insert(7, gray_fingerprint(artwork)));
        let dimmed = gray_fingerprint(|x, y| artwork(x, y) / 2 + 16);
        let brightened = gray_fingerprint(|x, y| (u16::from(artwork(x, y)) * 5 / 4 + 20) as u8);
        for query in [dimmed, brightened] {
            let hit = bank.match_best(&query, MatchConfig::default()).unwrap();
            assert_eq!(hit.augment_id, 7);
            assert_eq!(hit.hamming, 0);
            assert!(hit.cosine > 0.9999);
        }
    }

    #[test]
    fn tolerates_one_pixel_shift_in_both_axes() {
        let mut bank = IconBank::new();
        assert!(bank.insert(7, gray_fingerprint(artwork)));
        let query = gray_fingerprint(shifted_artwork);
        let hit = bank.match_best(&query, MatchConfig::default()).unwrap();
        assert_eq!(hit.augment_id, 7);
        assert!(hit.cosine < 1.0);
    }

    #[test]
    fn uniform_regions_are_rejected() {
        let rgb = vec![127; (SIDE * SIDE * 3) as usize];
        let bgra = vec![0; (SIDE * SIDE * 4) as usize];
        assert!(IconFingerprint::from_rgb(&rgb, SIDE, SIDE, FULL_ICON).is_none());
        assert!(
            IconFingerprint::from_bgra(&bgra, SIDE, SIDE, SIDE as usize * 4, FULL_ICON).is_none()
        );
    }

    #[test]
    fn distinct_artwork_is_rejected() {
        let mut bank = IconBank::new();
        assert!(bank.insert(7, gray_fingerprint(artwork)));
        let query = gray_fingerprint(|x, y| 255 - artwork(x, y));
        let cfg = MatchConfig {
            max_hamming: 64,
            ..MatchConfig::default()
        };
        assert_eq!(bank.match_best(&query, cfg), None);
    }

    #[test]
    fn close_runner_up_counts_even_when_its_hash_fails() {
        let query = gray_fingerprint(artwork);
        let mut runner_up = gray_fingerprint(shifted_artwork);
        runner_up.dhash = !query.dhash;
        let mut bank = IconBank::new();
        assert!(bank.insert(7, query.clone()));
        assert!(bank.insert(9, runner_up));
        assert_eq!(bank.match_best(&query, MatchConfig::default()), None);

        let cfg = MatchConfig {
            min_margin: 0.0,
            ..MatchConfig::default()
        };
        let hit = bank.match_best(&query, cfg).unwrap();
        assert_eq!(hit.augment_id, 7);
        assert!(hit.margin > 0.0 && hit.margin < MatchConfig::default().min_margin);
    }

    #[test]
    fn does_not_fall_back_when_the_top_cosine_fails_the_hash_gate() {
        let query = gray_fingerprint(artwork);
        let mut wrong_hash = query.clone();
        wrong_hash.dhash = !query.dhash;
        let mut bank = IconBank::new();
        assert!(bank.insert(9, gray_fingerprint(shifted_artwork)));
        assert!(bank.insert(7, wrong_hash));
        let cfg = MatchConfig {
            min_margin: 0.0,
            ..MatchConfig::default()
        };
        assert_eq!(bank.match_best(&query, cfg), None);
    }

    #[test]
    fn exact_ties_are_rejected_in_both_insertion_orders() {
        let query = gray_fingerprint(artwork);
        let cfg = MatchConfig {
            min_margin: 0.0,
            ..MatchConfig::default()
        };
        for ids in [[7, 9], [9, 7]] {
            let mut bank = IconBank::new();
            for id in ids {
                assert!(bank.insert(id, query.clone()));
            }
            assert_eq!(bank.match_best(&query, cfg), None);
        }
    }

    #[test]
    fn bank_capacity_allows_replacement_and_clear() {
        let original = gray_fingerprint(artwork);
        let replacement = gray_fingerprint(|x, y| 255 - artwork(x, y));
        let mut bank = IconBank::new();
        assert!(bank.is_empty());
        assert_eq!(bank.match_best(&original, MatchConfig::default()), None);
        assert!(!bank.insert(0, original.clone()));
        for id in 1..=MAX_ENTRIES as u32 {
            assert!(bank.insert(id, original.clone()));
        }
        assert!(!bank.insert(MAX_ENTRIES as u32 + 1, original));
        assert!(bank.insert(7, replacement.clone()));
        assert_eq!(bank.len(), MAX_ENTRIES);
        let hit = bank
            .match_best(&replacement, MatchConfig::default())
            .unwrap();
        assert_eq!(hit.augment_id, 7);
        bank.clear();
        assert!(bank.is_empty());
        assert!(bank.insert(8, replacement));
    }

    #[test]
    fn invalid_bounds_and_buffers_return_none() {
        let width = 2;
        let height = 2;
        let region = Region {
            width,
            height,
            ..FULL_ICON
        };
        let rgb = [0, 0, 0, 255, 255, 255, 0, 0, 0, 255, 255, 255];
        let bgra = [
            0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 255, 255, 255, 255, 255,
        ];
        assert!(IconFingerprint::from_rgb(&rgb, width, height, region).is_some());
        assert!(IconFingerprint::from_bgra(&bgra, width, height, 8, region).is_some());
        for invalid in [
            Region { x: 1, ..region },
            Region { y: 1, ..region },
            Region {
                x: u32::MAX,
                ..region
            },
            Region { width: 0, ..region },
            Region {
                height: 0,
                ..region
            },
        ] {
            assert!(IconFingerprint::from_rgb(&rgb, width, height, invalid).is_none());
            assert!(IconFingerprint::from_bgra(&bgra, width, height, 8, invalid).is_none());
        }
        assert!(IconFingerprint::from_rgb(&rgb[..11], width, height, region).is_none());
        assert!(IconFingerprint::from_bgra(&bgra[..15], width, height, 8, region).is_none());
        assert!(IconFingerprint::from_bgra(&bgra, width, height, 7, region).is_none());
        assert!(IconFingerprint::from_bgra(&bgra, width, height, usize::MAX, region).is_none());
        assert!(IconFingerprint::from_rgb(&[], u32::MAX, u32::MAX, region).is_none());
    }
}
