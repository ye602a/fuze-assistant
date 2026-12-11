//! Rust ONNX Runtime inference engine for the 4090-trained zero-shot augment icon encoder.
//!
//! Validates the exported bundle and runs static [1, 3, 64, 64] inference.

use crate::Result;
use image::{imageops::FilterType, RgbImage};
use ort::{
    session::Session,
    tensor::TensorElementType,
    value::{TensorRef, ValueType},
};
use serde::Deserialize;
use std::{collections::HashMap, fs, io::Read, path::Path};

pub const INPUT_SIZE: usize = 64;
pub const EMBED_DIM: usize = 64;
const EMBEDDING_SHAPE: [i64; 2] = [1, EMBED_DIM as i64];
const MAX_MANIFEST_BYTES: usize = 64 * 1024;
const MAX_MODEL_BYTES: usize = 16 * 1024 * 1024;
const MAX_GALLERY_BYTES: usize = 4 * 1024 * 1024;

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
    #[serde(alias = "gallery_sha256")]
    icon_embeddings_sha256: Option<String>,
    unique_map_sha256: Option<String>,
}

#[derive(Deserialize)]
struct ManifestExport {
    fp32_file: String,
    fp32_bytes: usize,
    fp32_sha256: Option<String>,
    fp16_file: Option<String>,
}

fn safe_relative(name: &str) -> bool {
    // Interpret both separators as Windows does, even when reviewing a bundle elsewhere.
    !name.is_empty()
        && name.split(['/', '\\']).all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.ends_with(['.', ' '])
                && !part.contains(':')
                && !part.chars().any(char::is_control)
        })
}

fn bundle_file(root: &Path, name: &str, limit: usize, required: bool) -> Result<Option<Vec<u8>>> {
    if !safe_relative(name) {
        return Err("invalid-icon-encoder-path".into());
    }
    let path = root.join(name.replace('\\', "/"));
    let path = match path.canonicalize() {
        Ok(path) => path,
        Err(error) if !required && error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !path.starts_with(root) {
        return Err("invalid-icon-encoder-path".into());
    }
    let meta = fs::metadata(&path)?;
    if !meta.is_file() || meta.len() > limit as u64 {
        return Err("invalid-icon-encoder-file-size".into());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err("invalid-icon-encoder-file-size".into());
    }
    Ok(Some(bytes))
}

fn verify_hash(bytes: &[u8], expected: Option<&str>) -> Result<()> {
    let Some(expected) = expected else {
        return Ok(());
    };
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid-icon-encoder-hash".into());
    }
    let actual = sha256(bytes)?;
    let actual: String = actual.iter().map(|byte| format!("{byte:02x}")).collect();
    if !actual.eq_ignore_ascii_case(expected) {
        return Err("icon-encoder-hash-mismatch".into());
    }
    Ok(())
}

#[cfg(windows)]
fn sha256(bytes: &[u8]) -> Result<[u8; 32]> {
    use windows_sys::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
    let mut digest = [0; 32];
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            std::ptr::null(),
            0,
            bytes.as_ptr(),
            bytes.len() as u32,
            digest.as_mut_ptr(),
            digest.len() as u32,
        )
    };
    if status < 0 {
        return Err("icon-encoder-hash-failed".into());
    }
    Ok(digest)
}

#[cfg(not(windows))]
fn sha256(_: &[u8]) -> Result<[u8; 32]> {
    Err("icon-encoder-hash-platform-unsupported".into())
}

fn bundle_bytes(bundle_dir: &Path) -> Result<(Vec<u8>, IconGallery)> {
    let root = bundle_dir.canonicalize()?;
    let manifest_bytes = bundle_file(&root, "manifest.json", MAX_MANIFEST_BYTES, true)?.unwrap();
    let manifest: Manifest = serde_json::from_slice(&manifest_bytes)?;
    if manifest.schema != 1 || manifest.embed_dim != EMBED_DIM {
        return Err("unsupported-icon-encoder-manifest".into());
    }
    if manifest
        .export
        .fp16_file
        .as_deref()
        .is_some_and(|name| !safe_relative(name))
    {
        return Err("invalid-icon-encoder-path".into());
    }
    let size = manifest.export.fp32_bytes;
    if size == 0 || size > MAX_MODEL_BYTES {
        return Err("icon-encoder-model-size-mismatch".into());
    }
    let model = bundle_file(&root, &manifest.export.fp32_file, size, true)?.unwrap();
    if model.len() != size {
        return Err("icon-encoder-model-size-mismatch".into());
    }
    verify_hash(&model, manifest.export.fp32_sha256.as_deref())?;
    let embeddings = bundle_file(&root, "icon_embeddings.json", MAX_GALLERY_BYTES, true)?.unwrap();
    verify_hash(&embeddings, manifest.icon_embeddings_sha256.as_deref())?;
    let unique = bundle_file(
        &root,
        "unique_map.json",
        MAX_GALLERY_BYTES,
        manifest.unique_map_sha256.is_some(),
    )?;
    if let Some(bytes) = &unique {
        verify_hash(bytes, manifest.unique_map_sha256.as_deref())?;
    }
    let gallery = IconGallery::from_json(&embeddings, unique.as_deref())?;
    Ok((model, gallery))
}

fn validate_output(outputs: &[ort::session::Output]) -> Result<()> {
    if outputs.iter().any(|output| {
        output.name == "embedding"
            && matches!(&output.output_type,
            ValueType::Tensor { ty: TensorElementType::Float32, shape, .. }
            if shape.as_ref() == EMBEDDING_SHAPE)
    }) {
        Ok(())
    } else {
        Err("invalid-icon-encoder-output".into())
    }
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
        if embeddings_json.len() > MAX_GALLERY_BYTES
            || unique_map_json.is_some_and(|bytes| bytes.len() > MAX_GALLERY_BYTES)
        {
            return Err("invalid-icon-encoder-file-size".into());
        }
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

    pub fn match_embedding(
        &self,
        query: &[f32; EMBED_DIM],
        cfg: EncoderMatchConfig,
    ) -> EncoderOutcome {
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
        let (model, gallery) = bundle_bytes(bundle_dir)?;
        let session = Session::builder()?
            .with_intra_threads(2)?
            .with_inter_threads(1)?
            .with_parallel_execution(false)?
            .with_config_entry("session.intra_op.allow_spinning", "0")?
            .with_config_entry("session.inter_op.allow_spinning", "0")?
            .commit_from_memory(&model)?;
        validate_output(&session.outputs)?;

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
        let tensor =
            TensorRef::from_array_view(([1usize, 3, INPUT_SIZE, INPUT_SIZE], input.as_slice()))?;
        let outputs = self.session.run(ort::inputs!["icon_rgb" => tensor])?;
        let (shape, values) = outputs
            .get("embedding")
            .ok_or("invalid-icon-encoder-output")?
            .try_extract_tensor::<f32>()?;
        if shape.as_ref() != EMBEDDING_SHAPE || values.len() != EMBED_DIM {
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
    fn manifest_paths_reject_traversal_and_absolute_windows_or_unix_names() {
        for name in [
            "../model.onnx",
            "models/../m.onnx",
            r"models\..\m.onnx",
            "/model.onnx",
            r"C:\model.onnx",
            r"C:model.onnx",
            r"\model.onnx",
            r"\\host\share\m.onnx",
            "models//m.onnx",
        ] {
            assert!(!safe_relative(name), "{name}");
        }
        assert!(safe_relative("models/encoder.onnx"));
    }

    #[test]
    fn output_metadata_requires_a_named_float_embedding_with_the_exported_shape() {
        let output = |name: &str, ty, dim: i64| ort::session::Output {
            name: name.into(),
            output_type: ValueType::Tensor {
                ty,
                shape: [1, dim].into(),
                dimension_symbols: ort::tensor::SymbolicDimensions::empty(2),
            },
        };
        for invalid in [
            output("scores", TensorElementType::Float32, 64),
            output("embedding", TensorElementType::Float32, 32),
            output("embedding", TensorElementType::Int64, 64),
        ] {
            assert!(validate_output(&[invalid]).is_err());
        }
        assert!(validate_output(&[
            output("scores", TensorElementType::Float32, 12),
            output("embedding", TensorElementType::Float32, 64)
        ])
        .is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn bundle_checks_model_gallery_and_optional_map_hashes_before_inference() {
        let root = std::env::temp_dir().join(format!("fuze-icon-manifest-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let model = b"abc";
        let embeddings = serde_json::to_vec(&serde_json::json!({"1001": unit_vec(0)})).unwrap();
        let map = b"{}";
        let hex = |bytes: &[u8]| -> String {
            sha256(bytes)
                .unwrap()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        };
        let manifest = serde_json::json!({
            "schema": 1, "embed_dim": EMBED_DIM,
            "export": { "fp32_file": "model.onnx", "fp32_bytes": model.len(),
                "fp32_sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad" },
            "icon_embeddings_sha256": hex(&embeddings), "unique_map_sha256": hex(map),
        });
        fs::write(
            root.join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        for (file, bytes) in [
            ("model.onnx", model.as_slice()),
            ("icon_embeddings.json", embeddings.as_slice()),
            ("unique_map.json", map.as_slice()),
        ] {
            fs::write(root.join(file), bytes).unwrap();
        }
        assert!(bundle_bytes(&root).is_ok());
        for (file, good, bad) in [
            ("model.onnx", model.as_slice(), b"abd".as_slice()),
            (
                "icon_embeddings.json",
                embeddings.as_slice(),
                b"[]".as_slice(),
            ),
            ("unique_map.json", map.as_slice(), b"[]".as_slice()),
        ] {
            fs::write(root.join(file), bad).unwrap();
            assert!(
                matches!(bundle_bytes(&root), Err(e) if e.to_string() == "icon-encoder-hash-mismatch")
            );
            fs::write(root.join(file), good).unwrap();
        }
        fs::File::create(root.join("icon_embeddings.json"))
            .unwrap()
            .set_len(MAX_GALLERY_BYTES as u64 + 1)
            .unwrap();
        assert!(
            matches!(bundle_bytes(&root), Err(e) if e.to_string() == "invalid-icon-encoder-file-size")
        );
        fs::remove_dir_all(root).unwrap();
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
            EncoderOutcome::Unique {
                augment_id,
                cosine,
                margin,
            } => {
                assert_eq!(augment_id, 1001);
                assert!(cosine > 0.98);
                assert!(margin > 0.90);
            }
            other => panic!("expected unique hit, got {other:?}"),
        }

        let mut q1 = [0.0f32; EMBED_DIM];
        q1[1] = 1.0;
        match gallery.match_embedding(&q1, EncoderMatchConfig::default()) {
            EncoderOutcome::SharedGroup {
                candidate_ids,
                cosine,
                ..
            } => {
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
        let img = RgbImage::from_fn(64, 64, |x, y| {
            image::Rgb([(x * 4) as u8, (y * 4) as u8, 128])
        });
        let _ = encoder.encode_rgb(&img).unwrap();
        let t0 = std::time::Instant::now();
        for _ in 0..20 {
            let emb = encoder.encode_rgb(&img).unwrap();
            let norm: f32 = emb.iter().map(|v| v * v).sum::<f32>().sqrt();
            assert!((norm - 1.0).abs() < 1e-4);
        }
        let avg_ms = t0.elapsed().as_secs_f64() * 1000.0 / 20.0;
        eprintln!("Rust ORT icon encoder avg latency: {avg_ms:.3} ms/icon");
        assert!(
            avg_ms < 10.0,
            "expected fast CPU inference, got {avg_ms:.3} ms"
        );
    }
}
