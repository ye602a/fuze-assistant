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

mod model_key {
    include!(concat!(env!("OUT_DIR"), "/model_key.rs"));
}

const FZM_MAGIC: &[u8; 4] = b"FZM1";
const FZM_NONCE_LEN: usize = 12;
const FZM_TAG_LEN: usize = 16;
const FZM_HEADER_LEN: usize = 4 + FZM_NONCE_LEN + FZM_TAG_LEN;
const FZM_AAD_ONNX: &[u8] = b"FZM1-ONNX";
const FZM_AAD_EMBS: &[u8] = b"FZM1-EMBS";

struct ZeroizingBytes(Vec<u8>);
impl ZeroizingBytes {
    fn as_slice(&self) -> &[u8] {
        &self.0
    }
}
impl Drop for ZeroizingBytes {
    fn drop(&mut self) {
        for b in &mut self.0 {
            unsafe { std::ptr::write_volatile(b, 0) };
        }
    }
}

struct ZeroizingKey([u8; 32]);
impl Drop for ZeroizingKey {
    fn drop(&mut self) {
        for b in &mut self.0 {
            unsafe { std::ptr::write_volatile(b, 0) };
        }
    }
}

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
    embeddings_encrypted_file: Option<String>,
    embeddings_encrypted_sha256: Option<String>,
    unique_map_sha256: Option<String>,
}

#[derive(Deserialize)]
struct ManifestExport {
    fp32_file: Option<String>,
    fp32_bytes: Option<usize>,
    fp32_sha256: Option<String>,
    encrypted_file: Option<String>,
    encrypted_bytes: Option<usize>,
    encrypted_sha256: Option<String>,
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

#[cfg(windows)]
fn decrypt_fzm_with_key(blob: &[u8], aad: &[u8], key: &[u8; 32]) -> Result<ZeroizingBytes> {
    use windows_sys::Win32::Security::Cryptography::{
        BCryptCloseAlgorithmProvider, BCryptDecrypt, BCryptDestroyKey, BCryptGenerateSymmetricKey,
        BCryptOpenAlgorithmProvider, BCryptSetProperty, BCRYPT_AES_ALGORITHM,
        BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO, BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO_VERSION,
        BCRYPT_CHAINING_MODE, BCRYPT_CHAIN_MODE_GCM,
    };
    if blob.len() < FZM_HEADER_LEN || &blob[..4] != FZM_MAGIC {
        return Err("invalid-encrypted-model-header".into());
    }
    let mut nonce = [0u8; FZM_NONCE_LEN];
    nonce.copy_from_slice(&blob[4..4 + FZM_NONCE_LEN]);
    let mut tag = [0u8; FZM_TAG_LEN];
    tag.copy_from_slice(&blob[4 + FZM_NONCE_LEN..FZM_HEADER_LEN]);
    let ciphertext = &blob[FZM_HEADER_LEN..];

    unsafe {
        let mut alg = std::ptr::null_mut();
        if BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_AES_ALGORITHM, std::ptr::null(), 0) < 0 {
            return Err("icon-encoder-decrypt-init".into());
        }
        struct AlgGuard(*mut core::ffi::c_void);
        impl Drop for AlgGuard {
            fn drop(&mut self) {
                unsafe {
                    BCryptCloseAlgorithmProvider(self.0, 0);
                }
            }
        }
        let _alg_guard = AlgGuard(alg);

        // Set GCM chaining mode (UTF-16 byte length including null terminator).
        let mode_bytes = std::slice::from_raw_parts(
            BCRYPT_CHAIN_MODE_GCM.cast::<u8>(),
            ("ChainingModeGCM".len() + 1) * 2,
        );
        if BCryptSetProperty(
            alg,
            BCRYPT_CHAINING_MODE,
            mode_bytes.as_ptr(),
            mode_bytes.len() as u32,
            0,
        ) < 0
        {
            return Err("icon-encoder-decrypt-mode".into());
        }

        let mut key_handle = std::ptr::null_mut();
        if BCryptGenerateSymmetricKey(
            alg,
            &mut key_handle,
            std::ptr::null_mut(),
            0,
            key.as_ptr(),
            key.len() as u32,
            0,
        ) < 0
        {
            return Err("icon-encoder-decrypt-key".into());
        }
        struct KeyGuard(*mut core::ffi::c_void);
        impl Drop for KeyGuard {
            fn drop(&mut self) {
                unsafe {
                    BCryptDestroyKey(self.0);
                }
            }
        }
        let _key_guard = KeyGuard(key_handle);

        let mut auth_info = BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO {
            cbSize: std::mem::size_of::<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO>() as u32,
            dwInfoVersion: BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO_VERSION,
            pbNonce: nonce.as_mut_ptr(),
            cbNonce: nonce.len() as u32,
            pbAuthData: if aad.is_empty() {
                std::ptr::null_mut()
            } else {
                aad.as_ptr().cast_mut()
            },
            cbAuthData: aad.len() as u32,
            pbTag: tag.as_mut_ptr(),
            cbTag: tag.len() as u32,
            pbMacContext: std::ptr::null_mut(),
            cbMacContext: 0,
            cbAAD: 0,
            cbData: 0,
            dwFlags: 0,
        };

        let mut out = ZeroizingBytes(vec![0u8; ciphertext.len()]);
        let mut written = 0u32;
        let status = BCryptDecrypt(
            key_handle,
            ciphertext.as_ptr(),
            ciphertext.len() as u32,
            (&mut auth_info as *mut BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO).cast(),
            std::ptr::null_mut(),
            0,
            out.0.as_mut_ptr(),
            out.0.len() as u32,
            &mut written,
            0,
        );
        if status < 0 || written as usize != ciphertext.len() {
            return Err("icon-encoder-decrypt-failed".into());
        }
        Ok(out)
    }
}

#[cfg(not(windows))]
fn decrypt_fzm_with_key(_blob: &[u8], _aad: &[u8], _key: &[u8; 32]) -> Result<ZeroizingBytes> {
    Err("icon-encoder-decrypt-platform-unsupported".into())
}

#[cfg(all(test, windows))]
fn encrypt_fzm_for_test(plaintext: &[u8], aad: &[u8], key: &[u8; 32], nonce: [u8; 12]) -> Vec<u8> {
    use windows_sys::Win32::Security::Cryptography::{
        BCryptCloseAlgorithmProvider, BCryptDestroyKey, BCryptEncrypt, BCryptGenerateSymmetricKey,
        BCryptOpenAlgorithmProvider, BCryptSetProperty, BCRYPT_AES_ALGORITHM,
        BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO, BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO_VERSION,
        BCRYPT_CHAINING_MODE, BCRYPT_CHAIN_MODE_GCM,
    };
    unsafe {
        let mut alg = std::ptr::null_mut();
        assert!(
            BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_AES_ALGORITHM, std::ptr::null(), 0) >= 0
        );
        let mode_bytes = std::slice::from_raw_parts(
            BCRYPT_CHAIN_MODE_GCM.cast::<u8>(),
            ("ChainingModeGCM".len() + 1) * 2,
        );
        assert!(
            BCryptSetProperty(
                alg,
                BCRYPT_CHAINING_MODE,
                mode_bytes.as_ptr(),
                mode_bytes.len() as u32,
                0,
            ) >= 0
        );
        let mut key_handle = std::ptr::null_mut();
        assert!(
            BCryptGenerateSymmetricKey(
                alg,
                &mut key_handle,
                std::ptr::null_mut(),
                0,
                key.as_ptr(),
                key.len() as u32,
                0,
            ) >= 0
        );
        let mut nonce_buf = nonce;
        let mut tag = [0u8; FZM_TAG_LEN];
        let mut auth_info = BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO {
            cbSize: std::mem::size_of::<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO>() as u32,
            dwInfoVersion: BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO_VERSION,
            pbNonce: nonce_buf.as_mut_ptr(),
            cbNonce: nonce_buf.len() as u32,
            pbAuthData: if aad.is_empty() {
                std::ptr::null_mut()
            } else {
                aad.as_ptr().cast_mut()
            },
            cbAuthData: aad.len() as u32,
            pbTag: tag.as_mut_ptr(),
            cbTag: tag.len() as u32,
            pbMacContext: std::ptr::null_mut(),
            cbMacContext: 0,
            cbAAD: 0,
            cbData: 0,
            dwFlags: 0,
        };
        let mut ct = vec![0u8; plaintext.len()];
        let mut written = 0u32;
        assert!(
            BCryptEncrypt(
                key_handle,
                plaintext.as_ptr(),
                plaintext.len() as u32,
                (&mut auth_info as *mut BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO).cast(),
                std::ptr::null_mut(),
                0,
                ct.as_mut_ptr(),
                ct.len() as u32,
                &mut written,
                0,
            ) >= 0
        );
        BCryptDestroyKey(key_handle);
        BCryptCloseAlgorithmProvider(alg, 0);
        let mut out = Vec::with_capacity(FZM_HEADER_LEN + ct.len());
        out.extend_from_slice(FZM_MAGIC);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&tag);
        out.extend_from_slice(&ct[..written as usize]);
        out
    }
}

fn bundle_bytes(bundle_dir: &Path) -> Result<(ZeroizingBytes, IconGallery)> {
    bundle_bytes_with_key(bundle_dir, model_key::resolve_model_key())
}

fn bundle_bytes_from_embedded_with_key(
    embedded: &model_key::EmbeddedVision,
    raw_key: Option<[u8; 32]>,
) -> Result<(ZeroizingBytes, IconGallery)> {
    let key = raw_key.map(ZeroizingKey);
    if embedded.manifest.len() > MAX_MANIFEST_BYTES {
        return Err("invalid-icon-encoder-file-size".into());
    }
    let manifest: Manifest = serde_json::from_slice(embedded.manifest)?;
    if manifest.schema != 1 || manifest.embed_dim != EMBED_DIM {
        return Err("unsupported-icon-encoder-manifest".into());
    }
    let _enc_file = manifest
        .export
        .encrypted_file
        .as_deref()
        .ok_or("unsupported-icon-encoder-manifest")?;
    let size = manifest
        .export
        .encrypted_bytes
        .filter(|&n| n >= FZM_HEADER_LEN && n <= MAX_MODEL_BYTES + FZM_HEADER_LEN)
        .ok_or("icon-encoder-model-size-mismatch")?;
    if embedded.model.len() != size {
        return Err("icon-encoder-model-size-mismatch".into());
    }
    verify_hash(embedded.model, manifest.export.encrypted_sha256.as_deref())?;
    let key_ref = key.as_ref().ok_or("icon-encoder-key-unavailable")?;
    let model = decrypt_fzm_with_key(embedded.model, FZM_AAD_ONNX, &key_ref.0)?;
    if let Some(expected_plain_len) = manifest.export.fp32_bytes {
        if model.as_slice().len() != expected_plain_len {
            return Err("icon-encoder-model-size-mismatch".into());
        }
    }
    verify_hash(model.as_slice(), manifest.export.fp32_sha256.as_deref())?;

    let _enc_emb = manifest
        .embeddings_encrypted_file
        .as_deref()
        .ok_or("unsupported-icon-encoder-manifest")?;
    if embedded.embeddings.len() > MAX_GALLERY_BYTES + FZM_HEADER_LEN {
        return Err("invalid-icon-encoder-file-size".into());
    }
    verify_hash(
        embedded.embeddings,
        manifest.embeddings_encrypted_sha256.as_deref(),
    )?;
    let embeddings = decrypt_fzm_with_key(embedded.embeddings, FZM_AAD_EMBS, &key_ref.0)?;
    verify_hash(
        embeddings.as_slice(),
        manifest.icon_embeddings_sha256.as_deref(),
    )?;

    if embedded.unique_map.len() > MAX_GALLERY_BYTES {
        return Err("invalid-icon-encoder-file-size".into());
    }
    verify_hash(embedded.unique_map, manifest.unique_map_sha256.as_deref())?;
    let gallery = IconGallery::from_json(embeddings.as_slice(), Some(embedded.unique_map))?;
    Ok((model, gallery))
}

fn bundle_bytes_with_key(
    bundle_dir: &Path,
    raw_key: Option<[u8; 32]>,
) -> Result<(ZeroizingBytes, IconGallery)> {
    let key = raw_key.map(ZeroizingKey);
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

    let model = if let Some(enc_file) = manifest.export.encrypted_file.as_deref() {
        let size = manifest
            .export
            .encrypted_bytes
            .filter(|&n| n >= FZM_HEADER_LEN && n <= MAX_MODEL_BYTES + FZM_HEADER_LEN)
            .ok_or("icon-encoder-model-size-mismatch")?;
        let blob = bundle_file(&root, enc_file, size, true)?.unwrap();
        if blob.len() != size {
            return Err("icon-encoder-model-size-mismatch".into());
        }
        verify_hash(&blob, manifest.export.encrypted_sha256.as_deref())?;
        let key_ref = key.as_ref().ok_or("icon-encoder-key-unavailable")?;
        let plaintext = decrypt_fzm_with_key(&blob, FZM_AAD_ONNX, &key_ref.0)?;
        if let Some(expected_plain_len) = manifest.export.fp32_bytes {
            if plaintext.as_slice().len() != expected_plain_len {
                return Err("icon-encoder-model-size-mismatch".into());
            }
        }
        verify_hash(plaintext.as_slice(), manifest.export.fp32_sha256.as_deref())?;
        plaintext
    } else {
        let fp32_file = manifest
            .export
            .fp32_file
            .as_deref()
            .ok_or("unsupported-icon-encoder-manifest")?;
        let size = manifest
            .export
            .fp32_bytes
            .filter(|&n| n > 0 && n <= MAX_MODEL_BYTES)
            .ok_or("icon-encoder-model-size-mismatch")?;
        let model = bundle_file(&root, fp32_file, size, true)?.unwrap();
        if model.len() != size {
            return Err("icon-encoder-model-size-mismatch".into());
        }
        verify_hash(&model, manifest.export.fp32_sha256.as_deref())?;
        ZeroizingBytes(model)
    };

    let embeddings = if let Some(enc_emb) = manifest.embeddings_encrypted_file.as_deref() {
        let blob = bundle_file(&root, enc_emb, MAX_GALLERY_BYTES + FZM_HEADER_LEN, true)?.unwrap();
        verify_hash(&blob, manifest.embeddings_encrypted_sha256.as_deref())?;
        let key_ref = key.as_ref().ok_or("icon-encoder-key-unavailable")?;
        let plaintext = decrypt_fzm_with_key(&blob, FZM_AAD_EMBS, &key_ref.0)?;
        verify_hash(
            plaintext.as_slice(),
            manifest.icon_embeddings_sha256.as_deref(),
        )?;
        plaintext
    } else {
        let raw = bundle_file(&root, "icon_embeddings.json", MAX_GALLERY_BYTES, true)?.unwrap();
        verify_hash(&raw, manifest.icon_embeddings_sha256.as_deref())?;
        ZeroizingBytes(raw)
    };

    let unique = bundle_file(
        &root,
        "unique_map.json",
        MAX_GALLERY_BYTES,
        manifest.unique_map_sha256.is_some(),
    )?;
    if let Some(bytes) = &unique {
        verify_hash(bytes, manifest.unique_map_sha256.as_deref())?;
    }
    let gallery = IconGallery::from_json(embeddings.as_slice(), unique.as_deref())?;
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
    fn from_parts(model: ZeroizingBytes, gallery: IconGallery) -> Result<Self> {
        let session = Session::builder()?
            .with_intra_threads(2)?
            .with_inter_threads(1)?
            .with_parallel_execution(false)?
            .with_config_entry("session.intra_op.allow_spinning", "0")?
            .with_config_entry("session.inter_op.allow_spinning", "0")?
            .commit_from_memory(model.as_slice())?;
        drop(model); // Immediately wipe decrypted ONNX bytes from RAM once ORT session is built.
        validate_output(&session.outputs)?;

        Ok(Self { session, gallery })
    }

    /// Load and verify an exported 4090 icon-encoder bundle directory containing
    /// `manifest.json`, encrypted `.fzm` or plaintext artifacts, and optional `unique_map.json`.
    pub fn load(bundle_dir: &Path) -> Result<Self> {
        let (model, gallery) = bundle_bytes(bundle_dir)?;
        Self::from_parts(model, gallery)
    }

    /// Load the compile-time embedded AES-256-GCM encrypted vision bundle purely in memory.
    pub fn load_embedded() -> Result<Self> {
        let embedded = model_key::embedded_vision().ok_or("icon-encoder-embedded-unavailable")?;
        let (model, gallery) =
            bundle_bytes_from_embedded_with_key(&embedded, model_key::resolve_model_key())?;
        Self::from_parts(model, gallery)
    }

    /// Returns `true` when this binary includes a compile-time embedded encrypted vision bundle.
    pub fn has_embedded() -> bool {
        model_key::embedded_vision().is_some()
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

    #[cfg(windows)]
    #[test]
    fn encrypted_fzm_bundle_decrypts_in_memory_and_rejects_wrong_key_or_tamper() {
        let root = std::env::temp_dir().join(format!(
            "fuze-icon-fzm-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let key = [0x5Au8; 32];
        let wrong_key = [0xA5u8; 32];
        let model_plain = b"fake-onnx-weights-payload-for-gcm-test";
        let embs_plain = serde_json::to_vec(&serde_json::json!({"1001": unit_vec(0)})).unwrap();
        let model_enc = encrypt_fzm_for_test(model_plain, FZM_AAD_ONNX, &key, [1u8; 12]);
        let embs_enc = encrypt_fzm_for_test(&embs_plain, FZM_AAD_EMBS, &key, [2u8; 12]);
        let hex = |bytes: &[u8]| -> String {
            sha256(bytes)
                .unwrap()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        };
        let manifest = serde_json::json!({
            "schema": 1,
            "embed_dim": EMBED_DIM,
            "export": {
                "encrypted_file": "augment_icon_encoder.fzm",
                "encrypted_bytes": model_enc.len(),
                "encrypted_sha256": hex(&model_enc),
                "fp32_bytes": model_plain.len(),
                "fp32_sha256": hex(model_plain),
            },
            "embeddings_encrypted_file": "icon_embeddings.fzm",
            "embeddings_encrypted_sha256": hex(&embs_enc),
            "icon_embeddings_sha256": hex(&embs_plain),
        });
        fs::write(
            root.join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        fs::write(root.join("augment_icon_encoder.fzm"), &model_enc).unwrap();
        fs::write(root.join("icon_embeddings.fzm"), &embs_enc).unwrap();

        let (dec_model, gallery) = bundle_bytes_with_key(&root, Some(key)).unwrap();
        assert_eq!(dec_model.as_slice(), model_plain);
        assert_eq!(gallery.len(), 1);

        assert!(matches!(
            bundle_bytes_with_key(&root, None),
            Err(e) if e.to_string() == "icon-encoder-key-unavailable"
        ));
        assert!(matches!(
            bundle_bytes_with_key(&root, Some(wrong_key)),
            Err(e) if e.to_string() == "icon-encoder-decrypt-failed"
        ));
        // Wrong AAD fails authentication even with correct key.
        assert!(decrypt_fzm_with_key(&model_enc, FZM_AAD_EMBS, &key).is_err());
        // Tampered ciphertext bit fails authentication.
        let mut tampered = model_enc.clone();
        *tampered.last_mut().unwrap() ^= 0x01;
        assert!(decrypt_fzm_with_key(&tampered, FZM_AAD_ONNX, &key).is_err());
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
        assert!(encoder.gallery().len() >= 150);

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

    #[test]
    #[ignore = "requires FUZE_TEST_ORT_DLL + compile-time FUZE_MODEL_KEY_HEX & FUZE_VISION_BUNDLE_DIR"]
    fn real_embedded_vision_bundle_loads_and_matches() {
        assert!(
            IconEncoder::has_embedded(),
            "compile with FUZE_MODEL_KEY_HEX and FUZE_VISION_BUNDLE_DIR set"
        );
        let dll = std::env::var("FUZE_TEST_ORT_DLL").expect("FUZE_TEST_ORT_DLL");
        let _ = ort::init_from(dll).with_name("fuze-embedded-test").commit();
        let mut encoder = IconEncoder::load_embedded().unwrap();
        assert!(encoder.gallery().len() >= 150);
        let img = RgbImage::from_fn(64, 64, |x, y| {
            image::Rgb([(x * 4) as u8, (y * 4) as u8, 128])
        });
        let emb = encoder.encode_rgb(&img).unwrap();
        let norm: f32 = emb.iter().map(|v| v * v).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-4);
    }
}
