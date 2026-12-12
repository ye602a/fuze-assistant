//! Updates replace the selected application directory; no version copies or rollback pointer.
use crate::{managed_install as install, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

/// The updater must run outside the application so its own EXE/DLLs can be replaced.
/// Launch the GUI executable directly; no shell participates in the update lifecycle.
pub fn handoff(private: bool, confirmed: bool) -> Result<()> {
    let executable = std::env::current_exe().map_err(|_| "update-location")?;
    launch_helper(&executable, private, confirmed, None).map(|_| ())
}

/// Run the existing updater outside the install directory while the desktop keeps running.
pub fn launch_background(
    directory: &Path,
    signal: &str,
    revision: &str,
) -> Result<std::process::Child> {
    launch_helper(
        &directory.join("fuze-update.exe"),
        false,
        true,
        Some((signal, revision)),
    )
}
fn launch_helper(
    executable: &Path,
    private: bool,
    confirmed: bool,
    background: Option<(&str, &str)>,
) -> Result<std::process::Child> {
    let adjacent = executable.parent().ok_or("update-location")?;
    let directory = if recovery_pending(adjacent) {
        adjacent.to_path_buf()
    } else {
        install::application_directory(adjacent)?
    };
    spawn_helper(
        executable,
        &directory,
        if private {
            "--update-directory-private"
        } else {
            "--update-directory"
        },
        confirmed,
        background,
    )
}

pub fn launch_recovery(executable: &Path, directory: &Path) -> Result<()> {
    spawn_helper(executable, directory, "--recover-directory", false, None).map(|_| ())
}

fn spawn_helper(
    executable: &Path,
    directory: &Path,
    action: &str,
    confirmed: bool,
    background: Option<(&str, &str)>,
) -> Result<std::process::Child> {
    let temporary = std::env::temp_dir().join(format!(
        "fuze-update-helper-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "install-clock")?
            .as_nanos()
    ));
    fs::create_dir(&temporary).map_err(|_| "update-helper-directory")?;
    let result = (|| {
        let helper = temporary.join("fuze-update.exe");
        fs::copy(&executable, &helper).map_err(|_| "update-helper-copy")?;
        crate::runtime_prerequisites::supply_app_local(&temporary, &directory)?;
        let mut command = Command::new(&helper);
        command.arg(action).arg(directory);
        command.env_remove("FUZE_UPDATE_LAUNCHER_PID");
        if background.is_none()
            && std::env::current_exe()
                .and_then(fs::canonicalize)
                .is_ok_and(|current| {
                    fs::canonicalize(directory.join("fuze-update.exe")).ok() == Some(current)
                })
        {
            // This launcher is itself a possible rollback target. The copied helper
            // must wait for its image to be released before restoring that file.
            command.env("FUZE_UPDATE_LAUNCHER_PID", std::process::id().to_string());
        }
        if confirmed {
            command.arg("--confirmed");
        }
        if let Some((signal, revision)) = background {
            command
                .env("FUZE_UPDATE_READY", signal)
                .env("FUZE_UPDATE_PARENT", std::process::id().to_string())
                .env("FUZE_UPDATE_REVISION", revision);
        }
        command
            .current_dir(&temporary)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x08000000)
            .spawn()
            .map_err(|_| "update-helper-start")
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&temporary);
    }
    result
}

/// The newly installed EXE waits for the temporary GUI to exit, removes that exact helper,
/// after the new client is healthy. This avoids deleting a running Windows image.
pub fn finish_update(directory: &Path) -> Result<()> {
    let helper = std::env::current_exe().map_err(|_| "update-location")?;
    let temporary = helper.parent().ok_or("update-location")?;
    checked_helper_directory(temporary)?;
    Command::new(directory.join("fuze-update.exe"))
        .arg("--cleanup-update")
        .arg(temporary)
        .arg(std::process::id().to_string())
        .env_remove("FUZE_UPDATE_READY")
        .env_remove("FUZE_UPDATE_PARENT")
        .env_remove("FUZE_UPDATE_REVISION")
        .env_remove("FUZE_DESKTOP_SUPERVISOR")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x08000000)
        .spawn()
        .map_err(|_| "update-helper-start")?;
    Ok(())
}
fn checked_helper_directory(path: &Path) -> Result<std::path::PathBuf> {
    let root = fs::canonicalize(std::env::temp_dir()).map_err(|_| "update-helper-directory")?;
    let resolved = fs::canonicalize(path).map_err(|_| "update-helper-directory")?;
    if resolved.parent() != Some(root.as_path())
        || !resolved
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("fuze-update-helper-"))
    {
        return Err("update-helper-directory");
    }
    install::safe_dir(&resolved)?;
    Ok(resolved)
}
pub fn cleanup_after_update(temporary: &Path, pid: u32) -> Result<()> {
    let temporary = checked_helper_directory(temporary)?;
    let expected = fs::canonicalize(temporary.join("fuze-update.exe"))
        .map_err(|_| "update-helper-directory")?;
    wait_for_launcher(pid, &expected)?;
    fs::remove_dir_all(temporary).map_err(|_| "update-helper-cleanup")
}

/// An installed updater copied itself to a temporary directory before this run.
pub fn wait_for_installed_launcher(directory: &Path) -> Result<()> {
    let Some(pid) = std::env::var_os("FUZE_UPDATE_LAUNCHER_PID") else {
        return Ok(());
    };
    let pid = pid
        .to_str()
        .and_then(|value| value.parse().ok())
        .ok_or("update-parent")?;
    let expected =
        fs::canonicalize(directory.join("fuze-update.exe")).map_err(|_| "update-location")?;
    wait_for_launcher(pid, &expected)
}

fn wait_for_launcher(pid: u32, expected: &Path) -> Result<()> {
    use windows_sys::Win32::{Foundation::*, System::Threading::*};
    if pid == 0 || pid == std::process::id() {
        return Err("update-parent");
    }
    unsafe {
        let process = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        );
        if !process.is_null() {
            let mut image = [0u16; 32768];
            let mut size = image.len() as u32;
            let matches = QueryFullProcessImageNameW(process, 0, image.as_mut_ptr(), &mut size)
                != 0
                && fs::canonicalize(std::path::PathBuf::from(String::from_utf16_lossy(
                    &image[..size as usize],
                )))
                .as_deref()
                .ok()
                    == Some(expected);
            // An exited process may no longer expose its image name.
            let exited = WaitForSingleObject(process, 0) == WAIT_OBJECT_0
                || (matches && WaitForSingleObject(process, 30000) == WAIT_OBJECT_0);
            CloseHandle(process);
            if !exited {
                return Err("update-parent-timeout");
            }
        } else if GetLastError() != ERROR_INVALID_PARAMETER {
            return Err("update-parent");
        }
    }
    Ok(())
}

const JOURNAL: &str = ".fuze-recovery.json";
const JOURNAL_LIMIT: u64 = 1024 * 1024;
static RECOVERY_DETAIL: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    committed: bool,
    formal_layout: bool,
    stage: Option<String>,
    files: Vec<Replacement>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Replacement {
    target: String,
    backup: Option<String>,
    staged: bool,
}

pub fn recovery_detail() -> Option<String> {
    RECOVERY_DETAIL.lock().ok()?.clone()
}

fn recovery_failure(code: &'static str, details: String) -> &'static str {
    if let Ok(mut detail) = RECOVERY_DETAIL.lock() {
        *detail = Some(details);
    }
    code
}

pub fn recovery_pending(directory: &Path) -> bool {
    exists(&directory.join(JOURNAL)).unwrap_or(true)
}

/// Run under the installation lock, before reading the installed build or starting a retry.
pub fn recover(directory: &Path) -> Result<()> {
    let path = directory.join(JOURNAL);
    if !recovery_pending(directory) {
        return Ok(());
    }
    crate::local_setup::regular(&path)?;
    let journal: Journal =
        serde_json::from_slice(&crate::update_channel::bounded(&path, JOURNAL_LIMIT)?)
            .map_err(|_| "update-recovery-journal")?;
    let mut targets = std::collections::HashSet::new();
    if journal
        .stage
        .as_deref()
        .is_some_and(|name| !stage_name(name))
        || journal.files.iter().any(|entry| {
            !allowed(&entry.target)
                || !targets.insert(entry.target.to_ascii_lowercase())
                || entry
                    .backup
                    .as_ref()
                    .is_some_and(|b| *b != format!("{}.fuze-bak", entry.target))
                || (!entry.staged && (entry.target != "fuze-ui-lab.exe" || entry.backup.is_none()))
        })
    {
        return Err("update-recovery-journal");
    }
    resolve(directory, &journal)
}

/// Fast-path startup recovery for direct `FUZE.exe` launches: O(1) no-op when no update
/// journal exists, otherwise acquires the installation lock and resolves the interrupted update.
pub fn recover_on_startup(directory: &Path) -> Result<()> {
    if !recovery_pending(directory) {
        return Ok(());
    }
    let _lock = install::lock(directory)?;
    recover(directory)
}

/// Swap and launch while the caller owns the installation lock. Keep the download stage
/// until the transaction resolves so retries can distinguish cleanup from rollback.
pub fn apply(directory: &Path, payload: &Path, stage: &Path) -> Result<()> {
    let stage_name = stage
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| self::stage_name(name))
        .filter(|_| stage.parent() == Some(directory) && payload == stage.join("version"))
        .ok_or("update-recovery-stage")?;
    let journal = replace_with(directory, payload, Some(stage_name), durable_rename)?;
    confirm_launch(
        directory,
        journal,
        || {
            crate::update_progress::STAGE.store(6, std::sync::atomic::Ordering::Release);
            install::start_updated(directory)
        },
        true,
    )
}

pub(crate) fn apply_smoke(directory: &Path, payload: &Path) -> Result<()> {
    let journal = replace_with(directory, payload, None, durable_rename)?;
    confirm_launch(
        directory,
        journal,
        || install::start_smoke(directory),
        false,
    )
}

fn confirm_launch(
    directory: &Path,
    mut journal: Journal,
    launch: impl FnOnce() -> Result<()>,
    relaunch_previous: bool,
) -> Result<()> {
    if let Err(launch_error) = launch() {
        resolve(directory, &journal)?;
        if relaunch_previous {
            // After restoring the previous build on health-check failure, try to bring the
            // player's working old version back up instead of leaving them with no window.
            let _ = install::start_updated(directory);
        }
        return Err(launch_error);
    }
    // A crash while deleting backups must resume cleanup, never roll back a tested build
    // with only some of its backups left.
    journal.committed = true;
    save_journal(directory, &journal)?;
    resolve(directory, &journal)
}

fn stage_name(name: &str) -> bool {
    name.strip_prefix("pending-")
        .and_then(|suffix| suffix.split_once('-'))
        .is_some_and(|(pid, stamp)| {
            pid.parse::<u32>().is_ok()
                && stamp.parse::<u128>().is_ok()
                && pid.bytes().chain(stamp.bytes()).all(|b| b.is_ascii_digit())
        })
}

fn allowed(relative: &str) -> bool {
    install::allowed(relative)
        || ["package.fuz", "package.blockmap", "FUZE.exe"].contains(&relative)
}

fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn durable_rename(from: &Path, to: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>()
    };
    if unsafe {
        MoveFileExW(
            wide(from).as_ptr(),
            wide(to).as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn save_journal(directory: &Path, journal: &Journal) -> Result<()> {
    let path = directory.join(JOURNAL);
    let temp = with_suffix(&path, ".tmp");
    let data = serde_json::to_vec(journal).map_err(|_| "update-recovery-journal")?;
    if data.len() as u64 > JOURNAL_LIMIT {
        return Err("update-recovery-journal");
    }
    let result = (|| -> io::Result<()> {
        // An interrupted journal write leaves only this reserved temporary filename.
        remove_file(&temp)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(&data)?;
        file.sync_all()?;
        drop(file);
        durable_rename(&temp, &path)
    })();
    result
        .map_err(|error| recovery_failure("update-recovery-journal", format!("{JOURNAL}: {error}")))
}

fn resolve(directory: &Path, journal: &Journal) -> Result<()> {
    let mut failures = Vec::new();
    for entry in journal.files.iter().rev() {
        let target = directory.join(&entry.target);
        let result = (|| -> io::Result<()> {
            install::safe_dir(target.parent().unwrap()).map_err(io::Error::other)?;
            let staged = with_suffix(&target, ".fuze-new");
            // A still-staged replacement has not displaced the original target.
            let swapped = !entry.staged || !exists(&staged)?;
            if let Some(backup) = &entry.backup {
                let backup = directory.join(backup);
                if journal.committed || !swapped {
                    remove_file(&backup)?;
                } else if exists(&backup)? {
                    crate::local_setup::regular(&backup).map_err(io::Error::other)?;
                    durable_rename(&backup, &target)?;
                }
            } else if !journal.committed && swapped {
                remove_file(&target)?;
            }
            remove_file(&staged)?;
            remove_file(&with_suffix(&target, ".fuze-bak.tmp"))
        })();
        if let Err(error) = result {
            failures.push(format!("{}: {error}", entry.target));
        }
    }
    let code = if journal.committed {
        "update-commit-cleanup"
    } else {
        "update-restore-file"
    };
    if !failures.is_empty() {
        return Err(recovery_failure(
            code,
            failures.join(
                "
",
            ),
        ));
    }
    if journal.committed && journal.formal_layout {
        install::remove_obsolete_player_files(directory);
    }
    if let Some(stage) = &journal.stage {
        let path = directory.join(stage);
        let result = (|| -> io::Result<()> {
            if exists(&path)? {
                install::safe_dir(&path).map_err(io::Error::other)?;
                // The stage survives until launch is confirmed. A direct update
                // has no new archive. Leave the previous baseline intact on rollback.
                let payload = path.join("version");
                // On cleanup retry a partially removed stage may already have
                // lost package.fuz. The journal still records an archive swap.
                if journal.committed
                    && payload.is_dir()
                    && !journal
                        .files
                        .iter()
                        .any(|entry| entry.target == "package.fuz")
                    && !exists(&payload.join("package.fuz"))?
                {
                    for name in ["package.fuz", "package.blockmap"] {
                        let cache = directory.join(name);
                        if exists(&cache)? {
                            crate::local_setup::regular(&cache).map_err(io::Error::other)?;
                            remove_file(&cache)?;
                        }
                    }
                }
                fs::remove_dir_all(&path)?;
            }
            Ok(())
        })();
        result.map_err(|e| recovery_failure(code, format!("{stage}: {e}")))?;
    }
    remove_file(&directory.join(JOURNAL))
        .map_err(|e| recovery_failure(code, format!("{JOURNAL}: {e}")))
}

fn stage_copy(from: &Path, to: &Path) -> io::Result<()> {
    let mut source = fs::File::open(from)?;
    let mut file = OpenOptions::new().write(true).create_new(true).open(to)?;
    io::copy(&mut source, &mut file)?;
    file.sync_all()
}

fn replace_with(
    directory: &Path,
    payload: &Path,
    stage: Option<&str>,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> Result<Journal> {
    if recovery_pending(directory) {
        return Err("update-recovery-required");
    }
    let current = install::bundled_version(directory)?;
    let next = install::bundled_version(payload)?;
    if next.sequence <= current.sequence || next.revision == current.revision {
        return Err("install-old-or-rejected");
    }
    let build: serde_json::Value = serde_json::from_slice(&crate::update_channel::bounded(
        &payload.join("build.json"),
        16384,
    )?)
    .map_err(|_| "install-build")?;
    let formal_layout = build["desktopExecutable"] == "FUZE.exe";
    let mut files = Vec::new();
    collect(payload, payload, &mut files)?;
    files.sort_by_key(|p| p == Path::new("build.json"));

    let mut journal = Journal {
        committed: false,
        formal_layout,
        stage: stage.map(str::to_owned),
        files: Vec::new(),
    };
    let mut changed = Vec::new();
    let legacy = directory.join("fuze-ui-lab.exe");
    if formal_layout && exists(&legacy).map_err(|_| "update-replace-file")? {
        preflight_target(&legacy)?;
        journal.files.push(Replacement {
            target: "fuze-ui-lab.exe".into(),
            backup: Some("fuze-ui-lab.exe.fuze-bak".into()),
            staged: false,
        });
    }
    let mut targets = std::collections::HashSet::new();
    for relative in files {
        let logical = relative.to_string_lossy().replace('\\', "/");
        let name = if formal_layout && logical == "fuze-ui-lab.exe" {
            "FUZE.exe"
        } else {
            &logical
        };
        if !targets.insert(name.to_ascii_lowercase()) {
            return Err("install-entry");
        }
        let target = directory.join(name);
        if !same_contents(&payload.join(&relative), &target)? {
            crate::update_progress::file_started(&relative);
            let had_target = preflight_target(&target)?;
            journal.files.push(Replacement {
                target: name.into(),
                backup: had_target.then(|| format!("{name}.fuze-bak")),
                staged: true,
            });
            changed.push(relative);
        }
    }

    save_journal(directory, &journal)?;
    crate::update_progress::begin_files(changed.len());
    let swap_result = (|| -> io::Result<()> {
        for (entry, relative) in journal
            .files
            .iter()
            .filter(|entry| entry.staged)
            .zip(&changed)
        {
            crate::update_progress::file_started(relative);
            let target = directory.join(&entry.target);
            stage_copy(&payload.join(relative), &with_suffix(&target, ".fuze-new"))?;
            if let Some(backup) = &entry.backup {
                let temp = with_suffix(&target, ".fuze-bak.tmp");
                stage_copy(&target, &temp)?;
                durable_rename(&temp, &directory.join(backup))?;
            }
        }
        for entry in journal.files.iter().filter(|entry| !entry.staged) {
            let backup = entry.backup.as_ref().unwrap();
            rename(&directory.join(&entry.target), &directory.join(backup))?;
        }
        for (entry, relative) in journal
            .files
            .iter()
            .filter(|entry| entry.staged)
            .zip(&changed)
        {
            crate::update_progress::file_started(relative);
            let target = directory.join(&entry.target);
            rename(&with_suffix(&target, ".fuze-new"), &target)?;
            crate::update_progress::file_finished(relative);
        }
        Ok(())
    })();
    if swap_result.is_err() {
        resolve(directory, &journal)?;
        return Err("update-replace-file");
    }
    Ok(journal)
}

fn with_suffix(target: &Path, suffix: &str) -> PathBuf {
    let mut path = target.as_os_str().to_owned();
    path.push(suffix);
    path.into()
}

fn preflight_target(target: &Path) -> Result<bool> {
    install::safe_dir(target.parent().ok_or("install-path")?)?;
    for suffix in [".fuze-bak", ".fuze-bak.tmp", ".fuze-new"] {
        if exists(&with_suffix(target, suffix)).unwrap_or(true) {
            return Err("update-replace-file");
        }
    }
    let present = exists(target).map_err(|_| "update-replace-file")?;
    if present {
        crate::local_setup::regular(target)?;
        OpenOptions::new()
            .write(true)
            .share_mode(0)
            .open(target)
            .map_err(|_| "update-file-in-use")?;
    }
    Ok(present)
}

fn same_contents(source: &Path, target: &Path) -> Result<bool> {
    use std::io::Read;
    if !target.exists() {
        return Ok(false);
    }
    crate::local_setup::regular(target)?;
    let mut old = match fs::File::open(target) {
        Ok(file) => file,
        // Let the existing write preflight report an occupied target before changing files.
        Err(_) => return Ok(false),
    };
    let mut new = fs::File::open(source).map_err(|_| "update-compare-file")?;
    let size = new.metadata().map_err(|_| "update-compare-file")?.len();
    if old.metadata().map_err(|_| "update-compare-file")?.len() != size {
        return Ok(false);
    }
    let mut left = [0u8; 65536];
    let mut right = [0u8; 65536];
    let mut remaining = size;
    while remaining > 0 {
        let n = remaining.min(left.len() as u64) as usize;
        new.read_exact(&mut left[..n])
            .map_err(|_| "update-compare-file")?;
        old.read_exact(&mut right[..n])
            .map_err(|_| "update-compare-file")?;
        if left[..n] != right[..n] {
            return Ok(false);
        }
        remaining -= n as u64;
    }
    Ok(true)
}

fn collect(root: &Path, directory: &Path, files: &mut Vec<std::path::PathBuf>) -> Result<()> {
    install::safe_dir(directory)?;
    for entry in fs::read_dir(directory).map_err(|_| "install-read")? {
        let entry = entry.map_err(|_| "install-read")?;
        let path = entry.path();
        if entry.file_type().map_err(|_| "install-read")?.is_dir() {
            collect(root, &path, files)?;
        } else {
            crate::local_setup::regular(&path)?;
            let relative = path.strip_prefix(root).map_err(|_| "install-path")?;
            let logical = relative.to_string_lossy().replace('\\', "/");
            if !install::allowed(&logical)
                && !["package.fuz", "package.blockmap"].contains(&logical.as_str())
            {
                return Err("install-entry");
            }
            files.push(relative.to_owned());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn replace(directory: &Path, payload: &Path) -> Result<()> {
        replace_with(directory, payload, None, durable_rename)
            .and_then(|journal| confirm_launch(directory, journal, || Ok(()), false))
    }

    fn bundle(path: &Path, revision: &str, sequence: u64) {
        fs::create_dir_all(path).unwrap();
        fs::write(path.join("build.json"), serde_json::json!({"revision":revision,"sequence":sequence,"channel":"rust-development-preview"}).to_string()).unwrap();
        fs::write(path.join("fuze-update.exe"), revision).unwrap();
        fs::write(path.join("fuze-ui-lab.exe"), revision).unwrap();
    }
    #[test]
    fn direct_commit_reclaims_only_the_obsolete_baseline_after_health_confirmation() {
        let _state = crate::update_progress::TEST_STATE.lock().unwrap();
        let root = std::env::temp_dir().join(format!("fuze-direct-commit-{}", std::process::id()));
        let stage = "pending-1-1";
        let payload = root.join(stage).join("version");
        let caches = ["package.fuz", "package.blockmap"];
        bundle(&root, "111111111111", 1);
        for name in caches {
            fs::write(root.join(name), b"old").unwrap();
        }
        for commit in [false, true] {
            bundle(&payload, "222222222222", 2);
            let journal = replace_with(&root, &payload, Some(stage), durable_rename).unwrap();
            for name in caches {
                assert_eq!(fs::read(root.join(name)).unwrap(), b"old");
            }
            let result = if commit {
                Ok(())
            } else {
                Err("install-launch")
            };
            assert_eq!(confirm_launch(&root, journal, || result, false), result);
            for name in caches {
                assert_eq!(root.join(name).exists(), !commit);
            }
            assert!(!root.join(stage).exists());
        }
        // A fallback still installs its archive even when a cleanup retry
        // finds only part of the stage left.
        bundle(&payload, "333333333333", 3);
        for name in caches {
            fs::write(payload.join(name), b"new").unwrap();
        }
        let mut journal = replace_with(&root, &payload, Some(stage), durable_rename).unwrap();
        journal.committed = true;
        save_journal(&root, &journal).unwrap();
        fs::remove_file(payload.join("package.fuz")).unwrap();
        recover(&root).unwrap();
        for name in caches {
            assert_eq!(fs::read(root.join(name)).unwrap(), b"new");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unchanged_runtime_is_not_replaced_even_when_write_locked() {
        let _state = crate::update_progress::TEST_STATE.lock().unwrap();
        let root =
            std::env::temp_dir().join(format!("fuze-unchanged-runtime-{}", std::process::id()));
        let current = root.join("current");
        let payload = root.join("payload");
        bundle(&current, "111111111111", 1);
        bundle(&payload, "222222222222", 2);
        let dll = current.join("vcruntime140.dll");
        fs::write(&dll, b"same runtime").unwrap();
        fs::write(payload.join("vcruntime140.dll"), b"same runtime").unwrap();
        let held = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&dll)
            .unwrap();
        replace(&current, &payload).unwrap();
        assert_eq!(fs::read(&dll).unwrap(), b"same runtime");
        assert_eq!(
            install::bundled_version(&current).unwrap().revision,
            "222222222222"
        );
        drop(held);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn occupied_program_aborts_before_changing_any_files() {
        let _state = crate::update_progress::TEST_STATE.lock().unwrap();
        let root =
            std::env::temp_dir().join(format!("fuze-occupied-update-{}", std::process::id()));
        let current = root.join("current");
        let payload = root.join("payload");
        bundle(&current, "111111111111", 1);
        bundle(&payload, "222222222222", 2);
        let held = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(current.join("fuze-ui-lab.exe"))
            .unwrap();
        assert_eq!(replace(&current, &payload), Err("update-file-in-use"));
        assert_eq!(
            install::bundled_version(&current).unwrap().revision,
            "111111111111"
        );
        drop(held);
        assert_eq!(
            fs::read_to_string(current.join("fuze-ui-lab.exe")).unwrap(),
            "111111111111"
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn replacement_keeps_the_launch_directory_without_backups_or_user_file_changes() {
        let _state = crate::update_progress::TEST_STATE.lock().unwrap();
        let root = std::env::temp_dir().join(format!("fuze-in-place-{}", std::process::id()));
        let directory = root.join("application");
        let payload = root.join("download");
        bundle(&directory, "111111111111", 1);
        bundle(&payload, "222222222222", 2);
        // An unrelated/stale managed pointer must never redirect this bundle's shortcut.
        fs::write(directory.join("current.json"), "invalid old pointer").unwrap();
        assert_eq!(
            install::application_directory(&directory).unwrap(),
            directory
        );
        fs::remove_file(directory.join("current.json")).unwrap();
        fs::write(directory.join("preferences.json"), "user settings").unwrap();
        fs::write(directory.join("unins000.exe"), "existing uninstaller").unwrap();
        let locked = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(directory.join("fuze-ui-lab.exe"))
            .unwrap();
        assert_eq!(replace(&directory, &payload), Err("update-file-in-use"));
        assert_eq!(
            install::bundled_version(&directory).unwrap().revision,
            "111111111111"
        );
        assert_eq!(
            fs::read_to_string(directory.join("fuze-update.exe")).unwrap(),
            "111111111111"
        );
        drop(locked);
        replace(&directory, &payload).unwrap();
        assert_eq!(
            install::bundled_version(&directory).unwrap().revision,
            "222222222222"
        );
        assert_eq!(
            fs::read_to_string(directory.join("fuze-ui-lab.exe")).unwrap(),
            "222222222222"
        );
        assert_eq!(
            fs::read_to_string(directory.join("preferences.json")).unwrap(),
            "user settings"
        );
        assert_eq!(
            fs::read_to_string(directory.join("unins000.exe")).unwrap(),
            "existing uninstaller"
        );
        assert!(!directory.join("versions").exists());
        assert!(!directory.join("current.json").exists());
        assert_eq!(
            replace(&directory, &payload),
            Err("install-old-or-rejected")
        );
        fs::remove_dir_all(root).unwrap();
    }

    fn assert_no_swap_files(directory: &Path) {
        assert!(!recovery_pending(directory));
        for entry in fs::read_dir(directory).unwrap() {
            let name = entry.unwrap().file_name();
            let name = name.to_string_lossy();
            assert!(!name.ends_with(".fuze-bak") && !name.ends_with(".fuze-new"));
        }
    }

    #[test]
    fn transport_exe_replaces_the_installed_fuze_exe() {
        let _state = crate::update_progress::TEST_STATE.lock().unwrap();
        let root = std::env::temp_dir().join(format!("fuze-mapped-update-{}", std::process::id()));
        let current = root.join("current");
        let payload = root.join("payload");
        bundle(&current, "111111111111", 1);
        bundle(&payload, "222222222222", 2);
        fs::write(current.join("FUZE.exe"), b"old player").unwrap();
        // Both names can be present after an interrupted update in an older client.
        fs::write(current.join("fuze-ui-lab.exe"), b"stale transport name").unwrap();
        fs::write(
            payload.join("build.json"),
            br#"{"revision":"222222222222","sequence":2,"channel":"rust-development-preview","uiFrontend":"slint","desktopExecutable":"FUZE.exe"}"#,
        )
        .unwrap();

        replace(&current, &payload).unwrap();

        assert_eq!(fs::read(current.join("FUZE.exe")).unwrap(), b"222222222222");
        assert!(!current.join("fuze-ui-lab.exe").exists());
        assert_no_swap_files(&current);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_build_swap_restores_previous_bytes_and_removes_new_files() {
        let _state = crate::update_progress::TEST_STATE.lock().unwrap();
        let root = std::env::temp_dir().join(format!("fuze-failed-swap-{}", std::process::id()));
        let current = root.join("current");
        let payload = root.join("payload");
        bundle(&current, "111111111111", 1);
        bundle(&payload, "222222222222", 2);
        fs::write(current.join("FUZE.exe"), b"old player").unwrap();
        fs::write(payload.join("dxil.dll"), b"new file").unwrap();
        let prior_build = fs::read(current.join("build.json")).unwrap();

        fs::write(
            payload.join("build.json"),
            br#"{"revision":"222222222222","sequence":2,"channel":"rust-development-preview","uiFrontend":"slint","desktopExecutable":"FUZE.exe"}"#,
        ).unwrap();

        let result = replace_with(&current, &payload, None, |from, to| {
            if from.ends_with("build.json.fuze-new") {
                assert_eq!(
                    fs::read(current.join("fuze-update.exe")).unwrap(),
                    b"222222222222"
                );
                assert!(!current.join("fuze-ui-lab.exe").exists());
                assert!(current.join("dxil.dll").exists());
                assert_eq!(fs::read(to).unwrap(), prior_build);
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            fs::rename(from, to)
        });

        assert_eq!(result.map(|_| ()), Err("update-replace-file"));
        assert_eq!(fs::read(current.join("build.json")).unwrap(), prior_build);
        assert_eq!(fs::read(current.join("FUZE.exe")).unwrap(), b"old player");
        for name in ["fuze-ui-lab.exe", "fuze-update.exe"] {
            assert_eq!(fs::read(current.join(name)).unwrap(), b"111111111111");
        }
        assert!(!current.join("dxil.dll").exists());
        assert_no_swap_files(&current);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn staging_failure_leaves_live_files_and_existing_stage_untouched() {
        let _state = crate::update_progress::TEST_STATE.lock().unwrap();
        let root = std::env::temp_dir().join(format!("fuze-failed-stage-{}", std::process::id()));
        let current = root.join("current");
        let payload = root.join("payload");
        bundle(&current, "111111111111", 1);
        bundle(&payload, "222222222222", 2);
        let existing_stage = current.join("build.json.fuze-new");
        fs::write(&existing_stage, b"existing file").unwrap();

        let unexpected_swap =
            |_: &Path, _: &Path| -> std::io::Result<()> { panic!("swap after failed staging") };
        assert_eq!(
            replace_with(&current, &payload, None, unexpected_swap).map(|_| ()),
            Err("update-replace-file")
        );
        assert_eq!(fs::read(&existing_stage).unwrap(), b"existing file");
        for name in ["fuze-ui-lab.exe", "fuze-update.exe"] {
            assert_eq!(fs::read(current.join(name)).unwrap(), b"111111111111");
        }
        fs::remove_file(existing_stage).unwrap();
        assert_no_swap_files(&current);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_launch_restores_the_old_version_and_removes_new_files() {
        let _state = crate::update_progress::TEST_STATE.lock().unwrap();
        let root = std::env::temp_dir().join(format!("fuze-failed-launch-{}", std::process::id()));
        let current = root.join("current");
        let stage = current.join("pending-123-456");
        let payload = stage.join("version");
        bundle(&current, "111111111111", 1);
        bundle(&payload, "222222222222", 2);
        fs::write(payload.join("dxil.dll"), b"new file").unwrap();
        fs::write(
            payload.join("fuze-rust-host.exe"),
            b"invalid Windows executable",
        )
        .unwrap();

        let journal =
            replace_with(&current, &payload, Some("pending-123-456"), durable_rename).unwrap();
        let result = confirm_launch(
            &current,
            journal,
            || {
                assert!(recovery_pending(&current));
                assert!(stage.is_dir());
                assert_eq!(
                    fs::read(current.join("fuze-ui-lab.exe.fuze-bak")).unwrap(),
                    b"111111111111"
                );
                assert_eq!(
                    fs::read(current.join("fuze-ui-lab.exe")).unwrap(),
                    b"222222222222"
                );
                install::start_updated(&current)
            },
            false,
        );

        assert_eq!(result, Err("install-launch"));
        assert_eq!(
            install::bundled_version(&current).unwrap().revision,
            "111111111111"
        );
        assert_eq!(
            fs::read(current.join("fuze-ui-lab.exe")).unwrap(),
            b"111111111111"
        );
        assert_eq!(
            fs::read(current.join("fuze-update.exe")).unwrap(),
            b"111111111111"
        );
        assert!(!current.join("dxil.dll").exists());
        assert!(!current.join("fuze-rust-host.exe").exists());
        assert!(!stage.exists());
        assert_no_swap_files(&current);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn interrupted_update_retries_rollback_after_a_target_unlocks() {
        let _state = crate::update_progress::TEST_STATE.lock().unwrap();
        let root = std::env::temp_dir().join(format!("fuze-crash-recovery-{}", std::process::id()));
        let current = root.join("current");
        let payload = root.join("payload");
        bundle(&current, "111111111111", 1);
        bundle(&payload, "222222222222", 2);
        // Simulate process exit after the swap, before committing the health result.
        replace_with(&current, &payload, None, durable_rename).unwrap();
        let held = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(current.join("fuze-ui-lab.exe"))
            .unwrap();

        assert_eq!(recover(&current), Err("update-restore-file"));
        assert!(recovery_detail().unwrap().contains("fuze-ui-lab.exe:"));
        assert!(recovery_pending(&current));
        assert!(current.join("fuze-ui-lab.exe.fuze-bak").is_file());
        assert_eq!(
            fs::read(current.join("fuze-update.exe")).unwrap(),
            b"111111111111"
        );
        drop(held);
        recover(&current).unwrap();
        recover(&current).unwrap();
        assert_eq!(
            install::bundled_version(&current).unwrap().revision,
            "111111111111"
        );
        assert_eq!(
            fs::read(current.join("fuze-ui-lab.exe")).unwrap(),
            b"111111111111"
        );
        assert_no_swap_files(&current);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recovery_after_health_finishes_cleanup_without_restoring_old_files() {
        let _state = crate::update_progress::TEST_STATE.lock().unwrap();
        let root =
            std::env::temp_dir().join(format!("fuze-commit-recovery-{}", std::process::id()));
        let current = root.join("current");
        let payload = root.join("payload");
        bundle(&current, "111111111111", 1);
        bundle(&payload, "222222222222", 2);
        let mut journal = replace_with(&current, &payload, None, durable_rename).unwrap();
        journal.committed = true;
        save_journal(&current, &journal).unwrap();
        fs::remove_file(current.join("build.json.fuze-bak")).unwrap();

        recover(&current).unwrap();
        assert_eq!(
            install::bundled_version(&current).unwrap().revision,
            "222222222222"
        );
        assert_eq!(
            fs::read(current.join("fuze-ui-lab.exe")).unwrap(),
            b"222222222222"
        );
        assert_no_swap_files(&current);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn native_helper_receives_unicode_arguments_without_a_shell() {
        let directory =
            std::env::temp_dir().join(format!("fuze-native-绗︽嫨's-$-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        fs::write(
            directory.join("build.json"),
            r#"{"revision":"0123456789ab","sequence":1,"channel":"rust-development-preview"}"#,
        )
        .unwrap();
        let source = directory.join("stub.rs");
        fs::write(&source, r#"fn main() {
            let args: Vec<_> = std::env::args().skip(1).collect();
            assert_eq!(args.len(),3); assert_eq!(args[0],"--update-directory"); assert_eq!(args[2],"--confirmed");
            let root = std::path::PathBuf::from(&args[1]);
            std::fs::write(root.join("helper-path"), std::env::current_exe().unwrap().to_string_lossy().as_bytes()).unwrap();
        }"#).unwrap();
        assert!(Command::new("rustc")
            .arg(&source)
            .args(["--crate-name", "fuze_stub", "-o"])
            .arg(directory.join("fuze-update.exe"))
            .creation_flags(0x08000000)
            .status()
            .unwrap()
            .success());
        let mut child = launch_background(&directory, "fixture-signal", "0123456789ab").unwrap();
        assert!(child.wait().unwrap().success());
        let helper =
            std::path::PathBuf::from(fs::read_to_string(directory.join("helper-path")).unwrap());
        assert_ne!(helper.parent(), Some(directory.as_path()));
        assert!(!helper.with_file_name("run.ps1").exists());
        cleanup_after_update(helper.parent().unwrap(), child.id()).unwrap();
        assert!(!helper.exists());
        assert!(directory.join("fuze-update.exe").exists());
        fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn native_cleanup_rejects_non_helper_directories() {
        let path = std::env::temp_dir().join(format!("fuze-keep-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        fs::write(path.join("keep"), "untouched").unwrap();
        assert!(cleanup_after_update(&path, u32::MAX).is_err());
        assert!(path.join("keep").exists());
        fs::remove_dir_all(path).unwrap();
    }
}
