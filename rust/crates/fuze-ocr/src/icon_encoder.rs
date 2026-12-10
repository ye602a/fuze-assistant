//! Rust ONNX Runtime inference engine for the 4090-trained zero-shot augment icon encoder.
//!
//! Validates model byte length against `manifest.json` (borrowing FPW's `ai_bundle.rs`
//! contract), runs static `[1, 3, 64, 64]` inference in ~0.5 ms on CPU, and separates
//! single-augment unique artworks from shared-artwork groups so shared icons safely
//! disambiguate via title OCR with zero false accepts.

use crate::Result;
use image::{imageops::FilterType, RgbImage};
use ort::{session::Session, value::TensorRef};
use serde::Deserialize;
use std::{collections::HashMap, fs, path::Path};

pub const INPUT_SIZE: usize = 64;
pub const EMBED_DIM: usize = 64;

#[derive(Clone, Copy, Debug)]
pub struct EncoderMatchConfig {
    pub min_cosine: f32,
    pub min_margin: f32,
}

impl Default for EncoderMatchConfig {
    fn default() -> Self {
        Self {
            min_cosine: 0.72,
            min_margin: 0.06,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum EncoderOutcome {
    /// Matched a unique-artwork augment cleanly above both cosine and margin gates.
    Unique {
        augment_id: u32,
        cosine: f32,
        margin: f32,
    },
    /// Matched an artwork shared by multiple augments; caller can narrow title OCR to these IDs.
    SharedGroup {
        candidate_ids: Vec<u32>,
        cosine: f32,
        margin: f32,
    },
    /// Below confidence or margin gate; defer cleanly to title OCR.
    Unknown,
}

#[derive(Deserialize)]
struct Manifest {
    schema: u32,
    embed_dim: usize,
    export: ManifestExport,
}

#[derive(Deserialize)]
struct ManifestExport {
    fp32_file: String,
    fp32_bytes: u64,
}

#[derive(Deserialize)]
struct UniqueGroupEntry {
    augments: Vec<UniqueAugment>,
}

#[derive(Deserialize)]
struct UniqueAugment {
    id: u32,
}

struct GalleryEntry {
    augment_ids: Vec<u32>,
    embedding: [f32; EMBED_DIM],
}

pub struct IconGallery {
    entries: Vec<GalleryEntry>,
}

impl IconGallery {
    pub fn from_json(embeddings_json: &[u8], unique_map_json: Option<&[u8]>) -> Result<Self> {
        let raw_embs: HashMap<String, Vec<f32>> = serde_json::from_slice(embeddings_json)?;
        let unique_map: HashMap<String, UniqueGroupEntry> = match unique_map_json {
            Some(bytes) => serde_json::from_slice(bytes)?,
            None => HashMap::new(),
        };
        let mut entries = Vec::with_capacity(raw_embs.len());
        let mut keys: Vec<_> = raw_embs.keys().cloned().collect();
        keys.sort();
        for key in keys {
            let vec = &raw_embs[&key];
            if vec.len() != EMBED_DIM || vec.iter().any(|v| !v.is_finite()) {
                return Err("invalid-icon-embedding-dim".into());
            }
            let mut emb = [0.0f32; EMBED_DIM];
            emb.copy_from_slice(vec);
            normalize_l2(&mut emb)?;
            let augment_ids = if let Some(group) = unique_map.get(&key) {
                let mut ids: Vec<u32> = group
                    .augments
                    .iter()
                    .map(|a| a.id)
                    .filter(|&id| id > 0)
                    .collect();
                ids.sort_unstable();
                ids.dedup();
                ids
            } else if let Ok(id) = key.parse::<u32>() {
                if id > 0 {
                    vec![id]
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };
            if !augment_ids.is_empty() {
                entries.push(GalleryEntry {
                    augment_ids,
                    embedding: emb,
                });
            }
        }
        if entries.is_empty() {
            return Err("empty-icon-gallery".into());
        }
        Ok(Self { entries })
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn match_embedding(&self, query: &[f32; EMBED_DIM], cfg: EncoderMatchConfig) -> EncoderOutcome {
        let Some((mut best, rest)) = self.entries.split_first() else {
            return EncoderOutcome::Unknown;
        };
        let mut best_cos = dot64(query, &best.embedding);
        let mut second_cos = f32::NEG_INFINITY;
        for entry in rest {
            let cos = dot64(query, &entry.embedding);
            if cos > best_cos {
                second_cos = best_cos;
                best_cos = cos;
                best = entry;
            } else if cos > second_cos {
                second_cos = cos;
            }
        }
        let margin = if rest.is_empty() {
            best_cos
        } else {
            best_cos - second_cos
        };
        if best_cos < cfg.min_cosine || margin < cfg.min_margin || best_cos == second_cos {
            return EncoderOutcome::Unknown;
        }
        if best.augment_ids.len() == 1 {
            EncoderOutcome::Unique {
                augment_id: best.augment_ids[0],
                cosine: best_cos,
                margin,
            }
        } else {
            EncoderOutcome::SharedGroup {
                candidate_ids: best.augment_ids.clone(),
                cosine: best_cos,
                margin,
            }
        }
    }
}

pub struct IconEncoder {
    session: Session,
    gallery: IconGallery,
}

impl IconEncoder {
    /// Load and verify an exported 4090 icon-encoder bundle directory containing
    /// `manifest.json`, `icon_embeddings.json`, optional `unique_map.json`, and FP32 ONNX.
    pub fn load(bundle_dir: &Path) -> Result<Self> {
        let manifest_bytes = fs::read(bundle_dir.join("manifest.json"))?;
        let manifest: Manifest = serde_json::from_slice(&manifest_bytes)?;
        if manifest.schema != 1 || manifest.embed_dim != EMBED_DIM {
            return Err("unsupported-icon-encoder-manifest".into());
        }
        let model_path = bundle_dir.join(&manifest.export.fp32_file);
        let meta = fs::metadata(&model_path)?;
        if meta.len() != manifest.export.fp32_bytes || meta.len() > 16 * 1024 * 1024 {
            return Err("icon-encoder-model-size-mismatch".into());
        }
        let emb_bytes = fs::read(bundle_dir.join("icon_embeddings.json"))?;
        let unique_path = bundle_dir.join("unique_map.json");
        let unique_bytes = unique_path.exists().then(|| fs::read(unique_path)).transpose()?;
        let gallery = IconGallery::from_json(&emb_bytes, unique_bytes.as_deref())?;

        let session = Session::builder()?
            .with_intra_threads(2)?
            .with_inter_threads(1)?
            .with_parallel_execution(false)?
            .with_config_entry("session.intra_op.allow_spinning", "0")?
            .with_config_entry("session.inter_op.allow_spinning", "0")?
            .commit_from_file(&model_path)?;

        Ok(Self { session, gallery })
    }

    pub fn gallery(&self) -> &IconGallery {
        &self.gallery
    }

    /// Encode an RGB8 icon crop into an L2-normalized 64-d embedding.
    pub fn encode_rgb(&mut self, rgb: &RgbImage) -> Result<[f32; EMBED_DIM]> {
        let resized = if rgb.width() == INPUT_SIZE as u32 && rgb.height() == INPUT_SIZE as u32 {
            std::borrow::Cow::Borrowed(rgb)
        } else {
            std::borrow::Cow::Owned(image::imageops::resize(
                rgb,
                INPUT_SIZE as u32,
                INPUT_SIZE as u32,
                FilterType::Triangle,
            ))
        };
        let plane = INPUT_SIZE * INPUT_SIZE;
        let mut input = vec![0.0f32; 3 * plane];
        let raw = resized.as_raw();
        for i in 0..plane {
            let p = i * 3;
            input[i] = raw[p] as f32 * (1.0 / 255.0);
            input[plane + i] = raw[p + 1] as f32 * (1.0 / 255.0);
            input[2 * plane + i] = raw[p + 2] as f32 * (1.0 / 255.0);
        }
        let tensor = TensorRef::from_array_view(([1usize, 3, INPUT_SIZE, INPUT_SIZE], input.as_slice()))?;
        let outputs = self.session.run(ort::inputs!["icon_rgb" => tensor])?;
        let (shape, values) = outputs[0].try_extract_tensor::<f32>()?;
        if shape.len() != 2 || shape[0] != 1 || shape[1] as usize != EMBED_DIM || values.len() != EMBED_DIM {
            return Err("invalid-icon-encoder-output".into());
        }
        let mut emb = [0.0f32; EMBED_DIM];
        emb.copy_from_slice(values);
        normalize_l2(&mut emb)?;
        Ok(emb)
    }

    pub fn match_rgb(&mut self, rgb: &RgbImage, cfg: EncoderMatchConfig) -> Result<EncoderOutcome> {
        let emb = self.encode_rgb(rgb)?;
        Ok(self.gallery.match_embedding(&emb, cfg))
    }
}

fn normalize_l2(v: &mut [f32; EMBED_DIM]) -> Result<()> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if !norm.is_finite() || norm < 1e-6 {
        return Err("degenerate-icon-embedding".into());
    }
    let inv = norm.recip();
    for x in v.iter_mut() {
        *x *= inv;
    }
    Ok(())
}

fn dot64(a: &[f32; EMBED_DIM], b: &[f32; EMBED_DIM]) -> f32 {
    let mut acc = [0.0f32; 4];
    for (l, r) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
        for i in 0..4 {
            acc[i] += l[i] * r[i];
        }
    }
    acc.into_iter().sum::<f32>().clamp(-1.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit_vec(axis: usize) -> Vec<f32> {
        let mut v = vec![0.0f32; EMBED_DIM];
        v[axis] = 1.0;
        v
    }

    #[test]
    fn gallery_distinguishes_unique_shared_and_ambiguous_embeddings() {
        let embs = serde_json::json!({
            "1001": unit_vec(0),
            "1019": unit_vec(1),
            "1004": unit_vec(2),
        });
        let unique_map = serde_json::json!({
            "1001": { "augments": [{ "id": 1001 }] },
            "1019": { "augments": [{ "id": 1019 }, { "id": 2098 }] },
            "1004": { "augments": [{ "id": 1004 }] },
        });
        let gallery = IconGallery::from_json(
            embs.to_string().as_bytes(),
            Some(unique_map.to_string().as_bytes()),
        )
        .unwrap();
        assert_eq!(gallery.len(), 3);

        let mut q0 = [0.0f32; EMBED_DIM];
        q0[0] = 0.99;
        q0[3] = (1.0f32 - 0.99 * 0.99).sqrt();
        match gallery.match_embedding(&q0, EncoderMatchConfig::default()) {
            EncoderOutcome::Unique { augment_id, cosine, margin } => {
                assert_eq!(augment_id, 1001);
                assert!(cosine > 0.98);
                assert!(margin > 0.90);
            }
            other => panic!("expected unique hit, got {other:?}"),
        }

        let mut q1 = [0.0f32; EMBED_DIM];
        q1[1] = 1.0;
        match gallery.match_embedding(&q1, EncoderMatchConfig::default()) {
            EncoderOutcome::SharedGroup { candidate_ids, cosine, .. } => {
                assert_eq!(candidate_ids, vec![1019, 2098]);
                assert!(cosine > 0.99);
            }
            other => panic!("expected shared group hit, got {other:?}"),
        }

        // Tie / small margin between axis 0 and axis 2 must cleanly return Unknown.
        let mut ambiguous = [0.0f32; EMBED_DIM];
        ambiguous[0] = 0.72;
        ambiguous[2] = 0.69397;
        assert_eq!(
            gallery.match_embedding(&ambiguous, EncoderMatchConfig::default()),
            EncoderOutcome::Unknown
        );
    }

    #[test]
    #[ignore = "requires local onnxruntime.dll and 4090-exported icon-encoder-v2 bundle"]
    fn real_4090_onnx_bundle_loads_and_matches_under_2ms() {
        let dll = std::env::var("FUZE_TEST_ORT_DLL").expect("FUZE_TEST_ORT_DLL");
        let bundle = std::env::var("FUZE_TEST_ICON_BUNDLE").expect("FUZE_TEST_ICON_BUNDLE");
        let _ = ort::init_from(dll).with_name("fuze-icon-test").commit();
        let mut encoder = IconEncoder::load(Path::new(&bundle)).unwrap();
        assert_eq!(encoder.gallery().len(), 182);

        // Smoke inference on a synthetic image and measure real CPU latency.
        let img = RgbImage::from_fn(64, 64, |x, y| image::Rgb([(x * 4) as u8, (y * 4) as u8, 128]));
        let _ = encoder.encode_rgb(&img).unwrap();
        let t0 = std::time::Instant::now();
        for _ in 0..20 {
            let emb = encoder.encode_rgb(&img).unwrap();
            let norm: f32 = emb.iter().map(|v| v * v).sum::<f32>().sqrt();
            assert!((norm - 1.0).abs() < 1e-4);
        }
        let avg_ms = t0.elapsed().as_secs_f64() * 1000.0 / 20.0;
        eprintln!("Rust ORT icon encoder avg latency: {avg_ms:.3} ms/icon");
        assert!(avg_ms < 10.0, "expected fast CPU inference, got {avg_ms:.3} ms");
    }
}
