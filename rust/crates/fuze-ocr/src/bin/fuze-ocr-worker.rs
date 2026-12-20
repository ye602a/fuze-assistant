#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

use fuze_contract::wire::{self, ActiveBackend, Reply, Request};
use fuze_ocr::backend::{Backend, Preference, ResilientRecognizer};
use std::{collections::HashMap, fs, io, io::Read, path::PathBuf};
fn run() -> fuze_ocr::Result<()> {
    let mut gate = [0u8; 4];
    io::stdin().lock().read_exact(&mut gate)?;
    if &gate != b"FZH1" && &gate != b"FZH2" {
        return Err("worker-parent-gate".into());
    }
    let supplied_catalog = if &gate == b"FZH2" {
        Some(wire::read_catalog(&mut io::stdin().lock())?)
    } else {
        None
    };
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() != 5 {
        return Err("worker-arguments".into());
    }
    // Only public model/catalog paths and backend are arguments. No credentials or account data.
    for (file, limit) in [(&args[1], 64 * 1024 * 1024), (&args[2], 2 * 1024 * 1024)] {
        if fs::metadata(file)?.len() > limit {
            return Err("worker-input-limit".into());
        }
    }
    let dll = fs::canonicalize(&args[0])?;
    ort::init_from(dll.to_string_lossy())
        .with_name("fuze-private-worker")
        .commit()?;
    let dictionary: Vec<String> = serde_json::from_slice(&fs::read(&args[2])?)?;
    let catalog: HashMap<String, u32> = if let Some(catalog) = supplied_catalog {
        catalog
    } else {
        if fs::metadata(&args[3])?.len() > 2 * 1024 * 1024 {
            return Err("worker-input-limit".into());
        }
        serde_json::from_slice(&fs::read(&args[3])?)?
    };
    let mut engine = ResilientRecognizer::new(
        &PathBuf::from(&args[1]),
        dictionary,
        catalog,
        Preference::parse(&args[4])?,
    )?;
    engine.warm_up()?;
    // PaddleOCR stays authoritative by default. A missing experimental bundle
    // also falls back to title recognition.
    let mut icon_encoder = if std::env::var("FUZE_ENABLE_ICON_FASTPATH").as_deref() == Ok("1") {
        PathBuf::from(&args[1])
            .parent()
            .map(|p| p.join("vision"))
            .filter(|dir| dir.join("manifest.json").is_file())
            .and_then(|dir| fuze_ocr::icon_encoder::IconEncoder::load(&dir).ok())
            .or_else(|| fuze_ocr::icon_encoder::IconEncoder::load_embedded().ok())
    } else {
        None
    };
    let backend = |e: &ResilientRecognizer| {
        if e.status().active == Backend::Cpu {
            ActiveBackend::Cpu
        } else {
            ActiveBackend::DirectMl
        }
    };
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    wire::write_reply(
        &mut out,
        &Reply::Ready {
            schema: 1,
            backend: backend(&engine),
            fallback_count: engine.status().fallback_count,
        },
    )?;
    let mut last = None;
    let mut reuse = fuze_ocr::reuse::TitleReuse::default();
    while let Some(request) = Request::read(&mut input)? {
        let id = request.id;
        if last.is_some_and(|old: wire::Identity| {
            id.generation < old.generation
                || (id.generation == old.generation && id.sequence <= old.sequence)
        }) {
            return Err("worker-stale-request".into());
        }
        last = Some(id);
        let result = if let (Some(encoder), Some(icons)) =
            (icon_encoder.as_mut(), request.icons.as_deref())
        {
            // TitleReuse only compares title pixels. Icon-derived decisions
            // must neither use that cache nor seed it.
            let atlas = request.atlas()?;
            engine.run("gpu_inference_failed", |e| {
                e.recognize_atlas_with_icons(&atlas, None, Some(icons), Some(&mut *encoder))
            })
        } else if let Some(result) = reuse.get(&request) {
            Ok(result)
        } else {
            let cached = reuse.matching_slots(&request);
            let atlas = request.atlas()?;
            let result = engine.run("gpu_inference_failed", |e| {
                e.recognize_atlas_reusing(&atlas, cached.as_ref())
            });
            if let Ok(result) = &result {
                reuse.remember(request, result, cached.as_ref());
            }
            result
        };
        match result {
            Ok(result) => {
                wire::write_reply(
                    &mut out,
                    &Reply::Result {
                        id,
                        slots: result.slots,
                        title_kind: result.title_kind,
                        title_reads: result.title_reads,
                        ocr_ms: result.elapsed_ms,
                        backend: backend(&engine),
                        fallback_count: engine.status().fallback_count,
                    },
                )?;
            }
            Err(error) => {
                wire::write_reply(
                    &mut out,
                    &Reply::Failed {
                        id,
                        cause: fuze_ocr::failure_category(error.as_ref()),
                    },
                )?;
                return Err("worker-inference-failed".into());
            }
        }
    }
    Ok(())
}
fn main() {
    std::panic::set_hook(Box::new(|_| {}));
    if run().is_err() {
        std::process::exit(1);
    }
}
