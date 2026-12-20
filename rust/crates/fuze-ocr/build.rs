use std::{
    env, fs,
    path::{Path, PathBuf},
};

fn parse_hex_key(raw: &str) -> Option<[u8; 32]> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, chunk) in trimmed.as_bytes().chunks_exact(2).enumerate() {
        let hi = (chunk[0] as char).to_digit(16)? as u8;
        let lo = (chunk[1] as char).to_digit(16)? as u8;
        out[i] = (hi << 4) | lo;
    }
    if out.iter().all(|&b| b == 0) {
        return None;
    }
    Some(out)
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn stage_embedded_vision(bundle_dir: &Path, out_dir: &Path) -> bool {
    const FILES: [&str; 4] = [
        "manifest.json",
        "augment_icon_encoder.fzm",
        "icon_embeddings.fzm",
        "unique_map.json",
    ];
    for name in FILES {
        let src = bundle_dir.join(name);
        println!("cargo:rerun-if-changed={}", src.display());
        if !src.is_file() {
            return false;
        }
    }
    let dst_dir = out_dir.join("embedded_vision");
    fs::create_dir_all(&dst_dir).expect("create embedded_vision dir");
    for name in FILES {
        let src = bundle_dir.join(name);
        let dst = dst_dir.join(name);
        fs::copy(&src, &dst).expect("copy encrypted vision bundle asset");
    }
    true
}

fn main() {
    println!("cargo:rerun-if-env-changed=FUZE_MODEL_KEY_HEX");
    println!("cargo:rerun-if-env-changed=FUZE_VISION_BUNDLE_DIR");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let dest = out_dir.join("model_key.rs");

    let key = env::var("FUZE_MODEL_KEY_HEX")
        .ok()
        .and_then(|v| parse_hex_key(&v));

    let has_embedded = key.is_some()
        && env::var_os("FUZE_VISION_BUNDLE_DIR")
            .map(PathBuf::from)
            .is_some_and(|dir| stage_embedded_vision(&dir, &out_dir));

    let mut code = match key {
        Some(key) => {
            // Deterministic XOR mask split so the raw 32-byte key never appears contiguously in the binary.
            let mut seed = 0x517C_C1B7_2722_0A95u64;
            for (i, &b) in key.iter().enumerate() {
                seed ^= (b as u64).wrapping_shl(((i % 8) * 8) as u32);
                seed = seed.rotate_left(13).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            }
            let mut mask = [0u8; 32];
            for chunk in mask.chunks_exact_mut(8) {
                chunk.copy_from_slice(&splitmix64(&mut seed).to_le_bytes());
            }
            let mut masked = [0u8; 32];
            for i in 0..32 {
                masked[i] = key[i] ^ mask[i];
            }
            format!(
                "pub(crate) fn resolve_model_key() -> Option<[u8; 32]> {{\n\
                 \x20   const MASK: [u8; 32] = {mask:?};\n\
                 \x20   const DATA: [u8; 32] = {masked:?};\n\
                 \x20   let mut out = [0u8; 32];\n\
                 \x20   for i in 0..32 {{\n\
                 \x20       out[i] = unsafe {{ std::ptr::read_volatile(&MASK[i]) ^ std::ptr::read_volatile(&DATA[i]) }};\n\
                 \x20   }}\n\
                 \x20   Some(out)\n\
                 }}\n"
            )
        }
        None => {
            "pub(crate) fn resolve_model_key() -> Option<[u8; 32]> {\n    None\n}\n".to_string()
        }
    };

    code.push_str(
        "#[allow(dead_code)]\n\
         pub(crate) struct EmbeddedVision {\n\
         \x20   pub manifest: &'static [u8],\n\
         \x20   pub model: &'static [u8],\n\
         \x20   pub embeddings: &'static [u8],\n\
         \x20   pub unique_map: &'static [u8],\n\
         }\n",
    );
    if has_embedded {
        code.push_str(
            "pub(crate) fn embedded_vision() -> Option<EmbeddedVision> {\n\
             \x20   Some(EmbeddedVision {\n\
             \x20       manifest: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/embedded_vision/manifest.json\")),\n\
             \x20       model: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/embedded_vision/augment_icon_encoder.fzm\")),\n\
             \x20       embeddings: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/embedded_vision/icon_embeddings.fzm\")),\n\
             \x20       unique_map: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/embedded_vision/unique_map.json\")),\n\
             \x20   })\n\
             }\n",
        );
    } else {
        code.push_str("pub(crate) fn embedded_vision() -> Option<EmbeddedVision> {\n    None\n}\n");
    }

    fs::write(dest, code).expect("write model_key.rs");
}
