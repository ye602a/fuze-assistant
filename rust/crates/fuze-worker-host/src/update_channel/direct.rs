//! Optional companion to the legacy archive. Count reuse in compressed bytes,
//! the same units as network traffic, excluding the archive header and index.
use super::{decode_hex, run_pool, Manifest, RangeFetch, Release, Session, TransferEvent};
use crate::{
    managed_install as install, private_update::hash_reader_with_algorithm, update_io,
    update_progress, Result,
};
use serde::Deserialize;
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek},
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
    /// False means this release has no readable companion. The caller can still
    /// use its original blockmap/full path. Integrity errors are terminal.
    pub fn direct_file_update(
        &self,
        release: &Release,
        root: &Path,
        destination: &Path,
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Result<bool> {
        let Some(url) = &release.files else {
            return Ok(false);
        };
        let index = self.bytes(url, LIMIT, cancel);
        stage_files(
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

fn stage_files(
    manifest: &Manifest,
    index: Result<Vec<u8>>,
    root: &Path,
    destination: &Path,
    fetch: &RangeFetch<'_>,
    cancel: &(dyn Fn() -> bool + Sync),
    notify: &dyn Fn(TransferEvent),
) -> Result<bool> {
    if cancel() {
        return Err("update-cancelled");
    }
    let Some(index) = index
        .ok()
        .filter(|b| b.len() <= LIMIT)
        .and_then(|b| serde_json::from_slice::<FileIndex>(&b).ok())
    else {
        return Ok(false);
    };
    index.validate(manifest)?;
    if destination.exists() {
        return Err("install-stage-exists");
    }
    install::safe_dir(destination)?;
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
    run_pool(
        changed.len(),
        |i| {
            let entry = changed[i];
            let bytes =
                update_io::retry_transient(cancel, 2, || fetch(entry.offset, entry.compressed))?;
            entry.inflate(&bytes, &destination.join(&entry.path), cancel)
        },
        |_, ()| Ok(0),
    )?;
    if cancel() {
        return Err("update-cancelled");
    }
    install::validate_unpacked_policy(destination, &manifest.revision)?;
    Ok(true)
}

impl Entry {
    fn matches(&self, file: &mut File, cancel: &dyn Fn() -> bool) -> Result<bool> {
        Ok(hash_reader_with_algorithm(file, cancel, false)? == decode_hex(&self.sha256, 32)?)
    }

    fn reuse(&self, path: &Path, target: &Path, cancel: &dyn Fn() -> bool) -> Result<bool> {
        if !path.exists() {
            return Ok(false);
        }
        install::safe_dir(path.parent().ok_or("install-path")?)?;
        crate::local_setup::regular(path)?;
        // Keep the same read-only, write-denying handle through hash and copy.
        let Ok(mut file) = OpenOptions::new().read(true).share_mode(1).open(path) else {
            return Ok(false);
        };
        if file.metadata().map_err(|_| "install-read")?.len() != self.size
            || !self.matches(&mut file, cancel)?
        {
            return Ok(false);
        }
        file.rewind().map_err(|_| "install-read")?;
        let mut output = File::create_new(target).map_err(|_| "install-write")?;
        if io::copy(&mut file, &mut output).map_err(|_| "install-write")? != self.size {
            return Err("install-file-size");
        }
        Ok(true)
    }

    fn inflate(&self, bytes: &[u8], target: &Path, cancel: &dyn Fn() -> bool) -> Result<()> {
        if bytes.len() as u64 != self.compressed {
            return Err("update-range");
        }
        let mut file = File::create_new(target).map_err(|_| "install-write")?;
        let mut decoder = flate2::read::DeflateDecoder::new(bytes).take(self.size + 1);
        if io::copy(&mut decoder, &mut file).map_err(|_| "install-deflate")? != self.size {
            return Err("install-file-size");
        }
        if decoder.into_inner().total_in() != self.compressed {
            return Err("install-compressed-size");
        }
        file.rewind().map_err(|_| "install-read")?;
        if !self.matches(&mut file, cancel)? {
            return Err("update-file-hash");
        }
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
}
