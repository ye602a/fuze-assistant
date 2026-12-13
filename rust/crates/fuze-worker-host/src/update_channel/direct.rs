//! Optional companion to the legacy archive. Count reuse in compressed bytes,
//! the same units as network traffic, excluding the archive header and index.
use super::{decode_hex, run_pool, Manifest, RangeFetch, Release, Session, TransferEvent, CHUNK};
use crate::{
    managed_install as install, private_update::hash_reader_with_algorithm, update_io,
    update_progress, Result,
};
use serde::Deserialize;
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Read, Seek, Write},
    os::windows::fs::OpenOptionsExt,
    path::Path,
};

pub(super) const LIMIT: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileIndex {
    schema: u32,
    revision: String,
    archive_size: u64,
    files: Vec<Entry>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: String,
    size: u64,
    sha256: String,
    offset: u64,
    compressed: u64,
}

impl FileIndex {
    fn validate(&self, manifest: &Manifest) -> Result<()> {
        if self.schema != 1
            || self.revision != manifest.revision
            || self.archive_size != manifest.size
            || self.files.is_empty()
            || self.files.len() > 1024
        {
            return Err("install-index");
        }
        install::validate_entries(
            self.files
                .iter()
                .map(|e| (e.path.as_str(), e.size, e.compressed)),
        )?;
        let mut end = self.files[0].offset;
        if !(12..=12 + 512 * 1024).contains(&end) {
            return Err("install-index");
        }
        for entry in &self.files {
            decode_hex(&entry.sha256, 32)?;
            if entry.offset != end || entry.compressed == 0 {
                return Err("install-entry");
            }
            end = end
                .checked_add(entry.compressed)
                .filter(|v| *v <= self.archive_size)
                .ok_or("install-entry")?;
        }
        if end != self.archive_size {
            return Err("install-index");
        }
        Ok(())
    }
}

impl Session {
    /// `Ok(None)` means this release has no readable official companion. The caller can still
    /// fall back to blockmap/full transfer constrained by the official manifest SHA-512.
    /// `Ok(Some(expected))` returns the official SHA-256 inventory of every staged file.
    /// IMPORTANT: `.files.json` is fetched strictly from official GitHub (never a mirror),
    /// while `.fuz` byte-ranges may accelerate over mirrors because every file is verified
    /// against the official `.files.json` SHA-256 digests.
    pub fn direct_file_update(
        &self,
        release: &Release,
        root: &Path,
        destination: &Path,
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Result<Option<std::collections::BTreeMap<String, (u64, Vec<u8>)>>> {
        let Some(url) = &release.files else {
            return Ok(None);
        };
        let index =
            update_io::retry_transient(cancel, 1, || self.bytes_official(url, LIMIT, cancel));
        stage_files_inventory(
            &release.manifest,
            index,
            root,
            destination,
            &self.range_fetcher(release, cancel, &update_progress::received),
            cancel,
            &update_progress::transfer_event,
        )
    }
}

/// RAII guard ensuring temporary download/inflate files are ALWAYS deleted on drop.
struct TempFileGuard(std::path::PathBuf);
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct ScratchDirGuard(std::path::PathBuf);
impl Drop for ScratchDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Fail-closed cleanup of any unexpected file inside `destination` not listed in the official index.
fn prune_extra_files(
    root: &Path,
    dir: &Path,
    allowed: &std::collections::HashSet<String>,
) -> Result<()> {
    for entry in fs::read_dir(dir).map_err(|_| "install-read")? {
        let entry = entry.map_err(|_| "install-read")?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|_| "install-read")?;
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err("install-reparse");
        }
        if meta.is_dir() {
            prune_extra_files(root, &path, allowed)?;
        } else if meta.is_file() {
            let rel = path.strip_prefix(root).map_err(|_| "install-path")?;
            let logical = rel
                .to_string_lossy()
                .replace('\\', "/")
                .to_ascii_lowercase();
            if !allowed.contains(&logical) {
                fs::remove_file(&path).map_err(|_| "install-write")?;
            }
        } else {
            return Err("install-entry");
        }
    }
    Ok(())
}

#[cfg(test)]
fn stage_files(
    manifest: &Manifest,
    index: Result<Vec<u8>>,
    root: &Path,
    destination: &Path,
    fetch: &RangeFetch<'_>,
    cancel: &(dyn Fn() -> bool + Sync),
    notify: &dyn Fn(TransferEvent),
) -> Result<bool> {
    stage_files_inventory(manifest, index, root, destination, fetch, cancel, notify)
        .map(|opt| opt.is_some())
}

fn stage_files_inventory(
    manifest: &Manifest,
    index: Result<Vec<u8>>,
    root: &Path,
    destination: &Path,
    fetch: &RangeFetch<'_>,
    cancel: &(dyn Fn() -> bool + Sync),
    notify: &dyn Fn(TransferEvent),
) -> Result<Option<std::collections::BTreeMap<String, (u64, Vec<u8>)>>> {
    if cancel() {
        return Err("update-cancelled");
    }
    let bytes = match index {
        Ok(b) => b,
        // Missing or transiently unreachable companion `.files.json` falls back to L2/L3;
        // policy/auth/cancellation errors propagate to the caller without bypassing the whitelist.
        Err(
            "update-not-found"
            | "update-network"
            | "update-server-busy"
            | "update-rate-limited"
            | "update-http-status"
            | "update-cancelled-or-timeout"
            | "update-size",
        ) => return Ok(None),
        Err(error) => return Err(error),
    };
    if bytes.len() > LIMIT {
        return Ok(None);
    }
    let Ok(index) = serde_json::from_slice::<FileIndex>(&bytes) else {
        return Ok(None);
    };
    index.validate(manifest)?;
    install::safe_dir(destination)?;
    // Keep all transient chunk/inflate scratch files OUTSIDE `destination` (`version/`)
    // so an interrupted run can never leave unexpected `.fuze-z`/`.fuze-part` files in `version/`.
    let scratch_dir = destination
        .parent()
        .unwrap_or(destination)
        .join(".fuze-tmp");
    let _ = fs::remove_dir_all(&scratch_dir);
    install::safe_dir(&scratch_dir)?;
    let _scratch_guard = ScratchDirGuard(scratch_dir.clone());
    let allowed_paths: std::collections::HashSet<String> = index
        .files
        .iter()
        .map(|e| e.path.to_ascii_lowercase())
        .collect();
    prune_extra_files(destination, destination, &allowed_paths)?;
    let mut expected_inventory = std::collections::BTreeMap::new();
    for entry in &index.files {
        expected_inventory.insert(
            entry.path.clone(),
            (entry.size, decode_hex(&entry.sha256, 32)?),
        );
    }
    let size = index.files.iter().map(|entry| entry.compressed).sum();
    let mut reuse = 0;
    notify(TransferEvent::Files { size, reuse });
    let mut changed = Vec::new();
    run_pool(
        index.files.len(),
        |i| {
            if cancel() {
                return Err("update-cancelled");
            }
            let entry = &index.files[i];
            let target = destination.join(&entry.path);
            install::safe_dir(target.parent().ok_or("install-path")?)?;
            // 1. Reuse already-staged & verified file from a prior interrupted attempt (true file-level resume).
            if target.exists() {
                if entry.verify_existing(&target, cancel)? {
                    return Ok(true);
                }
                let _ = fs::remove_file(&target);
            }
            // 2. Reuse verified unchanged file from the active installation via zero-copy hardlink (or copy fallback).
            if entry.reuse(&root.join(&entry.path), &target, cancel)? {
                return Ok(true);
            }
            if entry.path == "fuze-ui-lab.exe" {
                return entry.reuse(&root.join("FUZE.exe"), &target, cancel);
            }
            Ok(false)
        },
        |i, matched| {
            let entry = &index.files[i];
            if matched {
                reuse += entry.compressed;
                notify(TransferEvent::Files { size, reuse });
            } else {
                changed.push(entry);
            }
            Ok(0)
        },
    )?;

    // Split large changed files (> CHUNK) into concurrent sub-ranges so a single large binary
    // (such as FUZE.exe or fuze-ocr-worker.exe) saturates all 8 download workers instead of
    // crawling on one TCP stream.
    struct ChunkTask {
        file_idx: usize,
        part_idx: usize,
        offset: u64,
        length: u64,
    }
    let mut tasks = Vec::new();
    let mut parts_per_file = Vec::with_capacity(changed.len());
    for (file_idx, entry) in changed.iter().enumerate() {
        let count = entry.compressed.div_ceil(CHUNK).max(1) as usize;
        parts_per_file.push(count);
        for part_idx in 0..count {
            let rel = part_idx as u64 * CHUNK;
            let len = (entry.compressed - rel).min(CHUNK);
            tasks.push(ChunkTask {
                file_idx,
                part_idx,
                offset: entry.offset + rel,
                length: len,
            });
        }
    }

    struct PendingFile {
        file: File,
        _guard: TempFileGuard,
        received: Vec<bool>,
        remaining: usize,
    }
    let mut assembled: HashMap<usize, PendingFile> = HashMap::new();
    let transfer_result = run_pool(
        tasks.len(),
        |task_idx| {
            let task = &tasks[task_idx];
            let bytes = update_io::retry_transient(cancel, 2, || fetch(task.offset, task.length))?;
            if bytes.len() as u64 != task.length {
                return Err("update-range");
            }
            Ok(bytes)
        },
        |task_idx, bytes| {
            if cancel() {
                return Err("update-cancelled");
            }
            let task = &tasks[task_idx];
            let entry = changed[task.file_idx];
            let target = destination.join(&entry.path);
            if parts_per_file[task.file_idx] == 1 {
                entry.inflate_reader(
                    io::Cursor::new(bytes.as_slice()),
                    &scratch_dir,
                    task.file_idx,
                    &target,
                    cancel,
                )?;
                return Ok(0);
            }
            let pending = match assembled.entry(task.file_idx) {
                std::collections::hash_map::Entry::Occupied(o) => o.into_mut(),
                std::collections::hash_map::Entry::Vacant(v) => {
                    let temp = scratch_dir.join(format!("chunk-{}.fuze-z", task.file_idx));
                    let _ = fs::remove_file(&temp);
                    let guard = TempFileGuard(temp.clone());
                    let file = OpenOptions::new()
                        .create_new(true)
                        .read(true)
                        .write(true)
                        .open(&temp)
                        .map_err(|_| "install-write")?;
                    file.set_len(entry.compressed)
                        .map_err(|_| "install-write")?;
                    v.insert(PendingFile {
                        file,
                        _guard: guard,
                        received: vec![false; parts_per_file[task.file_idx]],
                        remaining: parts_per_file[task.file_idx],
                    })
                }
            };
            if !pending.received[task.part_idx] {
                pending
                    .file
                    .seek(io::SeekFrom::Start(task.part_idx as u64 * CHUNK))
                    .and_then(|_| pending.file.write_all(&bytes))
                    .map_err(|_| "install-write")?;
                pending.received[task.part_idx] = true;
                pending.remaining -= 1;
            }
            if pending.remaining == 0 {
                let mut done = assembled.remove(&task.file_idx).unwrap();
                done.file.flush().map_err(|_| "install-write")?;
                done.file.rewind().map_err(|_| "install-read")?;
                let inflate_res = entry.inflate_reader(
                    io::BufReader::with_capacity(262_144, done.file),
                    &scratch_dir,
                    task.file_idx,
                    &target,
                    cancel,
                );
                inflate_res?;
            }
            Ok(0)
        },
    );
    drop(assembled);
    transfer_result?;
    if cancel() {
        return Err("update-cancelled");
    }
    install::validate_unpacked_policy(destination, &manifest.revision)?;
    Ok(Some(expected_inventory))
}

struct HashingWriter<'a> {
    out: BufWriter<File>,
    hasher: update_io::StreamingHasher,
    cancel: &'a dyn Fn() -> bool,
    failed: Option<&'static str>,
}
impl Write for HashingWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if (self.cancel)() {
            self.failed = Some("update-cancelled");
            // Never return ErrorKind::Interrupted: std::io::copy auto-retries Interrupted forever!
            return Err(io::Error::other("cancelled"));
        }
        if let Err(err) = self.hasher.update(buf) {
            self.failed = Some(err);
            return Err(io::Error::other(err));
        }
        self.out.write_all(buf)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

impl Entry {
    fn matches(&self, file: &mut File, cancel: &dyn Fn() -> bool) -> Result<bool> {
        Ok(hash_reader_with_algorithm(file, cancel, false)? == decode_hex(&self.sha256, 32)?)
    }

    fn verify_existing(&self, path: &Path, cancel: &dyn Fn() -> bool) -> Result<bool> {
        if crate::local_setup::regular(path).is_err() {
            return Ok(false);
        }
        let Ok(mut file) = OpenOptions::new().read(true).share_mode(1).open(path) else {
            return Ok(false);
        };
        if file.metadata().map_err(|_| "install-read")?.len() != self.size {
            return Ok(false);
        }
        self.matches(&mut file, cancel)
    }

    fn reuse(&self, path: &Path, target: &Path, cancel: &dyn Fn() -> bool) -> Result<bool> {
        if !path.exists() {
            return Ok(false);
        }
        install::safe_dir(path.parent().ok_or("install-path")?)?;
        crate::local_setup::regular(path)?;
        // Keep the same read-only, write-denying handle through hash and buffered copy
        // so staged payloads stay strictly content-isolated from live installed files.
        let Ok(mut file) = OpenOptions::new().read(true).share_mode(1).open(path) else {
            return Ok(false);
        };
        if file.metadata().map_err(|_| "install-read")?.len() != self.size
            || !self.matches(&mut file, cancel)?
        {
            return Ok(false);
        }
        file.rewind().map_err(|_| "install-read")?;
        let mut output = BufWriter::with_capacity(
            262_144,
            File::create_new(target).map_err(|_| "install-write")?,
        );
        if io::copy(&mut file, &mut output).map_err(|_| "install-write")? != self.size {
            return Err("install-file-size");
        }
        output.flush().map_err(|_| "install-write")?;
        Ok(true)
    }

    fn inflate_reader<R: Read>(
        &self,
        reader: R,
        scratch_dir: &Path,
        file_idx: usize,
        target: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> Result<()> {
        let temp = scratch_dir.join(format!("inflate-{file_idx}.fuze-part"));
        let _ = fs::remove_file(&temp);
        let _guard = TempFileGuard(temp.clone());
        let file = File::create_new(&temp).map_err(|_| "install-write")?;
        let mut writer = HashingWriter {
            out: BufWriter::with_capacity(262_144, file),
            hasher: update_io::StreamingHasher::new(false)?,
            cancel,
            failed: None,
        };
        let mut decoder = flate2::read::DeflateDecoder::new(reader).take(self.size + 1);
        let copied = match io::copy(&mut decoder, &mut writer) {
            Ok(n) => n,
            Err(_) => {
                let err = writer.failed.unwrap_or("install-deflate");
                drop(writer);
                return Err(err);
            }
        };
        if copied != self.size {
            drop(writer);
            return Err("install-file-size");
        }
        if decoder.into_inner().total_in() != self.compressed {
            drop(writer);
            return Err("install-compressed-size");
        }
        if writer.flush().is_err() {
            drop(writer);
            return Err("install-write");
        }
        let HashingWriter { out, hasher, .. } = writer;
        drop(out);
        let digest = hasher.finish()?;
        if digest != decode_hex(&self.sha256, 32)? {
            return Err("update-file-hash");
        }
        let _ = fs::remove_file(target);
        fs::rename(&temp, target).map_err(|_| "install-write")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, io::Write, sync::Mutex};

    fn fixture() -> (Manifest, serde_json::Value, Vec<u8>) {
        let revision = "0123456789ab";
        let mut files = Vec::new();
        let mut archive = vec![0; 128];
        for path in [
            "build.json",
            "preview.json",
            "fuze-rust-host.exe",
            "fuze-ocr-worker.exe",
            "fuze-update.exe",
            "onnxruntime.dll",
            "fuze-ui-lab.exe",
        ] {
            let bytes = match path {
                "build.json" => json!({"revision":revision,"channel":"rust-development-preview","sequence":2,"desktopExecutable":"FUZE.exe"}).to_string(),
                "preview.json" => json!({"bundled_data":"resources/client-data","worker":"fuze-ocr-worker.exe","ort":"onnxruntime.dll","model":"resources/inference.onnx","dictionary":"resources/dictionary.json","locale":"auto","backend":"auto"}).to_string(),
                _ => path.into(),
            };
            let mut encoder =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(bytes.as_bytes()).unwrap();
            let packed = encoder.finish().unwrap();
            files.push(json!({"path":path,"size":bytes.len(),"compressed":packed.len(),"offset":archive.len(),
                "sha256":update_io::hex(&update_io::digest(bytes.as_bytes(),false).unwrap())}));
            archive.extend(packed);
        }
        let manifest = Manifest {
            schema: 1,
            channel: "rust-preview".into(),
            revision: revision.into(),
            sequence: 2,
            archive: format!("Fuze-Rust-{revision}.fuz"),
            size: archive.len() as u64,
            sha512: update_io::hex(&update_io::digest(&archive, true).unwrap()),
            blockmap_sha256: "00".repeat(32),
        };
        (
            manifest,
            json!({"schema":1,"revision":revision,"archive_size":archive.len(),"files":files}),
            archive,
        )
    }

    #[test]
    fn direct_reuses_formal_and_matching_files_and_checks_exact_changed_range() {
        let (manifest, mut index, archive) = fixture();
        let dir = std::env::temp_dir().join(format!("fuze-direct-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let root = dir.join("installed");
        let read =
            |start: u64, len: u64| Ok(archive[start as usize..(start + len) as usize].to_vec());
        let raw = || Ok(serde_json::to_vec(&index).unwrap());
        assert!(stage_files(&manifest, raw(), &dir, &root, &read, &|| false, &|_| {}).unwrap());
        fs::rename(root.join("fuze-ui-lab.exe"), root.join("FUZE.exe")).unwrap();
        let name = "fuze-update.exe";
        fs::write(root.join(name), vec![7; name.len()]).unwrap();
        let changed = &index["files"][4];
        let range = (
            changed["offset"].as_u64().unwrap(),
            changed["compressed"].as_u64().unwrap(),
        );
        let requested = Mutex::new(Vec::new());
        let event = std::cell::Cell::new(None);
        let dest = dir.join("version");
        assert!(stage_files(
            &manifest,
            raw(),
            &root,
            &dest,
            &|start, len| {
                requested.lock().unwrap().push((start, len));
                read(start, len)
            },
            &|| false,
            &|e| event.set(Some(e))
        )
        .unwrap());
        assert_eq!(requested.into_inner().unwrap(), [range]);
        let size = manifest.size - 128;
        assert_eq!(
            event.get(),
            Some(TransferEvent::Files {
                size,
                reuse: size - range.1
            })
        );
        assert_eq!(fs::read(dest.join(name)).unwrap(), name.as_bytes());
        assert_eq!(
            fs::read(dest.join("fuze-ui-lab.exe")).unwrap(),
            b"fuze-ui-lab.exe"
        );
        assert!(!dest.join("package.fuz").exists() && !dest.join("package.blockmap").exists());
        assert!(stage_files(
            &manifest,
            raw(),
            &dest,
            &dir.join("all-reused"),
            &|_, _| panic!("no range needed"),
            &|| false,
            &|_| {}
        )
        .unwrap());

        index["files"][4]["sha256"] = "00".repeat(32).into();
        assert_eq!(
            stage_files(
                &manifest,
                Ok(serde_json::to_vec(&index).unwrap()),
                &root,
                &dir.join("corrupt"),
                &read,
                &|| false,
                &|_| {}
            ),
            Err("update-file-hash")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unavailable_companion_falls_back_before_creating_stage_but_cancellation_is_terminal() {
        let (manifest, _, _) = fixture();
        let path = std::env::temp_dir().join(format!("fuze-no-index-{}", std::process::id()));
        let stage = |result, cancelled| {
            stage_files(
                &manifest,
                result,
                &path,
                &path,
                &|_, _| panic!(),
                &|| cancelled,
                &|_| panic!(),
            )
        };
        for unavailable in [
            Err("update-not-found"),
            Err("update-network"),
            Ok(b"{".to_vec()),
            Ok(vec![0; LIMIT + 1]),
        ] {
            assert_eq!(stage(unavailable, false), Ok(false));
        }
        assert_eq!(
            stage(Err("update-cancelled-or-timeout"), true),
            Err("update-cancelled")
        );
        assert!(!path.exists());
    }

    #[test]
    fn direct_index_rejects_untrusted_identity_paths_sizes_and_ranges() {
        let (manifest, index, _) = fixture();
        for (key, value) in [
            ("/schema", json!(2)),
            ("/revision", json!("aaaaaaaaaaaa")),
            ("/archive_size", json!(1)),
            ("/files/0/offset", json!(u64::MAX)),
            ("/files/1/compressed", json!(0)),
            ("/files/2/path", json!("../unsafe")),
            ("/files/3/sha256", json!("x".repeat(64))),
            ("/files/4/path", json!("build.json")),
            ("/files/5/path", json!("README.txt")),
            ("/files/6/size", json!(129 * 1024 * 1024)),
        ] {
            let mut bad = index.clone();
            *bad.pointer_mut(key).unwrap() = value;
            assert!(
                serde_json::from_value::<FileIndex>(bad)
                    .unwrap()
                    .validate(&manifest)
                    .is_err(),
                "{key}"
            );
        }
        let mut bad: FileIndex = serde_json::from_value(index).unwrap();
        for entry in &mut bad.files {
            entry.size = 128 * 1024 * 1024;
        }
        assert_eq!(bad.validate(&manifest), Err("install-expanded-limit"));
    }

    #[test]
    fn direct_splits_large_changed_files_and_resumes_existing_staged_files() {
        let (mut manifest, mut index, _) = fixture();
        let revision = manifest.revision.clone();
        // Make one entry exceed CHUNK (2 MiB) compressed (incompressible xorshift64 payload)
        // so it exercises multi-chunk splitting and disk-backed reassembly without deadlocking run_pool.
        let mut big = vec![0u8; 3 * 1024 * 1024 + 137];
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        for b in &mut big {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = (x & 0xff) as u8;
        }
        let mut archive = vec![0u8; 128];
        let mut files = Vec::new();
        for entry in index["files"].as_array().unwrap() {
            let path = entry["path"].as_str().unwrap();
            let raw_bytes: Vec<u8> = if path == "onnxruntime.dll" {
                big.clone()
            } else {
                match path {
                    "build.json" => json!({"revision":revision,"channel":"rust-development-preview","sequence":2,"desktopExecutable":"FUZE.exe"}).to_string().into_bytes(),
                    "preview.json" => json!({"bundled_data":"resources/client-data","worker":"fuze-ocr-worker.exe","ort":"onnxruntime.dll","model":"resources/inference.onnx","dictionary":"resources/dictionary.json","locale":"auto","backend":"auto"}).to_string().into_bytes(),
                    _ => path.as_bytes().to_vec(),
                }
            };
            let mut enc =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
            enc.write_all(&raw_bytes).unwrap();
            let packed = enc.finish().unwrap();
            files.push(json!({
                "path": path,
                "size": raw_bytes.len(),
                "compressed": packed.len(),
                "offset": archive.len(),
                "sha256": update_io::hex(&update_io::digest(&raw_bytes, false).unwrap())
            }));
            archive.extend(packed);
        }
        manifest.size = archive.len() as u64;
        manifest.sha512 = update_io::hex(&update_io::digest(&archive, true).unwrap());
        index = json!({"schema":1,"revision":revision,"archive_size":archive.len(),"files":files});
        let raw_idx = serde_json::to_vec(&index).unwrap();

        let dir = std::env::temp_dir().join(format!("fuze-direct-big-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        let dest = dir.join("staged-version");
        let calls = Mutex::new(Vec::new());
        assert!(stage_files(
            &manifest,
            Ok(raw_idx.clone()),
            &dir,
            &dest,
            &|start, len| {
                assert!(len <= CHUNK);
                calls.lock().unwrap().push((start, len));
                Ok(archive[start as usize..(start + len) as usize].to_vec())
            },
            &|| false,
            &|_| {}
        )
        .unwrap());
        // The >2 MiB compressed onnxruntime.dll must have been split into >= 2 chunks.
        assert!(calls.lock().unwrap().len() >= files.len() + 1);
        assert_eq!(fs::read(dest.join("onnxruntime.dll")).unwrap(), big);

        // Re-running against the SAME destination reuses every verified file with 0 network calls!
        assert!(stage_files(
            &manifest,
            Ok(raw_idx),
            &dir,
            &dest,
            &|_, _| panic!("staged files must be reused without network calls"),
            &|| false,
            &|_| {}
        )
        .unwrap());

        // Cancelling mid-inflate must return immediately (never infinite-loop in std::io::copy)
        // and clean up all temporary scratch files.
        let cancel_dest = dir.join("cancel-version");
        let cancel_flag = std::sync::atomic::AtomicBool::new(false);
        let entry: Entry = serde_json::from_value(index["files"][5].clone()).unwrap();
        let compressed_slice =
            &archive[entry.offset as usize..(entry.offset + entry.compressed) as usize];
        fs::create_dir(&cancel_dest).unwrap();
        let scratch = dir.join("cancel-scratch");
        fs::create_dir(&scratch).unwrap();
        cancel_flag.store(true, std::sync::atomic::Ordering::Release);
        assert_eq!(
            entry.inflate_reader(
                io::Cursor::new(compressed_slice),
                &scratch,
                0,
                &cancel_dest.join("onnxruntime.dll"),
                &|| cancel_flag.load(std::sync::atomic::Ordering::Acquire)
            ),
            Err("update-cancelled")
        );
        assert_eq!(fs::read_dir(&scratch).unwrap().count(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }
}
