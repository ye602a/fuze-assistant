//! Updates replace the selected application directory; no version copies or rollback pointer.
use crate::{managed_install as install, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle, process::CommandExt},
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

/// Summary of an explicit user-triggered FUZE process shutdown scoped to one install directory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CloseReport {
    pub found: usize,
    pub closed_graceful: usize,
    pub closed_forced: usize,
    pub failed: usize,
}
impl CloseReport {
    pub fn closed(&self) -> usize {
        self.closed_graceful + self.closed_forced
    }
}

/// Strict allowlist of FUZE runtime binaries eligible for updater-driven shutdown.
/// Never includes `fuze-update.exe` or any unrelated third-party/game binary.
pub fn is_fuze_process_name(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "fuze.exe" | "fuze-ui-lab.exe" | "fuze-rust-host.exe" | "fuze-ocr-worker.exe"
    )
}

/// Returns true only when `exe_path` resolves inside `canonical_root` and names a FUZE runtime binary.
pub fn path_in_install_dir(exe_path: &Path, canonical_root: &Path) -> bool {
    let Some(name) = exe_path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if !is_fuze_process_name(name) {
        return false;
    }
    let Ok(resolved) = fs::canonicalize(exe_path) else {
        return false;
    };
    resolved.starts_with(canonical_root)
}

/// Actively closes running FUZE runtime processes whose verified executable path resides inside
/// `install_dir`. Posts `WM_CLOSE` first for clean tray/log shutdown, then forces any stragglers.
pub fn close_fuze_processes(install_dir: &Path) -> Result<CloseReport> {
    use windows_sys::Win32::{
        Foundation::*,
        System::{ProcessStatus::EnumProcesses, Threading::*},
        UI::WindowsAndMessaging::*,
    };
    struct OwnedHandle(HANDLE);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    let canonical_root = fs::canonicalize(install_dir).map_err(|_| "update-location")?;
    let self_pid = std::process::id();

    let mut pids = vec![0u32; 1024];
    let mut returned = 0u32;
    loop {
        let cap_bytes = (pids.len() * std::mem::size_of::<u32>()) as u32;
        if unsafe { EnumProcesses(pids.as_mut_ptr(), cap_bytes, &mut returned) } == 0 {
            return Err("close-fuze-enumerate");
        }
        let count = returned as usize / std::mem::size_of::<u32>();
        if count < pids.len() || pids.len() >= 16384 {
            pids.truncate(count);
            break;
        }
        pids.resize(pids.len() * 2, 0);
    }

    let mut targets: Vec<(u32, OwnedHandle, bool)> = Vec::new();
    let mut report = CloseReport::default();

    for pid in pids {
        if pid == 0 || pid == self_pid {
            continue;
        }
        let (handle, can_terminate) = unsafe {
            let full = OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
                0,
                pid,
            );
            if !full.is_null() {
                (full, true)
            } else {
                let ro = OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    0,
                    pid,
                );
                (ro, false)
            }
        };
        if handle.is_null() {
            continue;
        }
        let owned = OwnedHandle(handle);
        let mut image = [0u16; 32768];
        let mut size = image.len() as u32;
        let ok =
            unsafe { QueryFullProcessImageNameW(owned.0, 0, image.as_mut_ptr(), &mut size) != 0 };
        if !ok || size == 0 {
            continue;
        }
        let exe_path = PathBuf::from(String::from_utf16_lossy(&image[..size as usize]));
        if !path_in_install_dir(&exe_path, &canonical_root) {
            continue;
        }
        report.found += 1;
        targets.push((pid, owned, can_terminate));
    }

    if targets.is_empty() {
        return Ok(report);
    }

    // Phase 1: Graceful WM_CLOSE to top-level windows of matched PIDs so tray icon & logs flush cleanly.
    let target_pids: std::collections::HashSet<u32> =
        targets.iter().map(|(pid, _, _)| *pid).collect();
    unsafe extern "system" fn send_close(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let pids = &*(lparam as *const std::collections::HashSet<u32>);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid != 0 && pids.contains(&pid) {
            let _ = PostMessageW(hwnd, WM_CLOSE, 0, 0);
        }
        1
    }
    unsafe {
        EnumWindows(
            Some(send_close),
            &target_pids as *const std::collections::HashSet<u32> as LPARAM,
        );
    }

    let graceful_deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
    let mut alive = vec![true; targets.len()];
    while std::time::Instant::now() < graceful_deadline {
        let mut any_alive = false;
        for (idx, (_, handle, _)) in targets.iter().enumerate() {
            if !alive[idx] {
                continue;
            }
            if unsafe { WaitForSingleObject(handle.0, 0) } == WAIT_OBJECT_0 {
                alive[idx] = false;
                report.closed_graceful += 1;
            } else {
                any_alive = true;
            }
        }
        if !any_alive {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    // Phase 2: Force-terminate any stragglers that ignored WM_CLOSE (e.g. headless worker or hung UI).
    for (idx, (_, handle, can_terminate)) in targets.iter().enumerate() {
        if !alive[idx] {
            continue;
        }
        if unsafe { WaitForSingleObject(handle.0, 0) } == WAIT_OBJECT_0 {
            alive[idx] = false;
            report.closed_graceful += 1;
            continue;
        }
        if !can_terminate {
            report.failed += 1;
            continue;
        }
        let terminated = unsafe {
            TerminateProcess(handle.0, 0) != 0
                && WaitForSingleObject(handle.0, 2000) == WAIT_OBJECT_0
        };
        if terminated {
            alive[idx] = false;
            report.closed_forced += 1;
        } else {
            report.failed += 1;
        }
    }

    drop(targets);

    // Wait briefly for Windows to release the single-instance mutex after closing processes.
    if report.closed() > 0 {
        let mutex_deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while install::desktop_running() && std::time::Instant::now() < mutex_deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    Ok(report)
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
    apply_inner(directory, payload, stage, None)
}

/// TOCTOU-free verified swap: every file copied to `.fuze-new` (and every unchanged file skipped)
/// is hashed on the fly and checked against the trusted `expected` SHA-256 inventory BEFORE any
/// live file is replaced.
pub fn apply_verified(
    directory: &Path,
    payload: &Path,
    stage: &Path,
    expected: &std::collections::BTreeMap<String, (u64, Vec<u8>)>,
) -> Result<()> {
    apply_inner(directory, payload, stage, Some(expected))
}

fn apply_inner(
    directory: &Path,
    payload: &Path,
    stage: &Path,
    expected: Option<&std::collections::BTreeMap<String, (u64, Vec<u8>)>>,
) -> Result<()> {
    let stage_name = stage
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| self::stage_name(name))
        .filter(|_| stage.parent() == Some(directory) && payload == stage.join("version"))
        .ok_or("update-recovery-stage")?;
    let journal = replace_with_verified(
        directory,
        payload,
        Some(stage_name),
        expected,
        durable_rename_locked,
    )?;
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
    let journal = replace_with(directory, payload, None, durable_rename_locked)?;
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

const STAGE_OWNER_MARKER: &str = ".fuze-stage-owner";

pub fn is_stage_dir_name(name: &str) -> bool {
    stage_name(name)
}

/// Strictly verify that `path` is an updater-owned `staged-<rev>` directory (non-reparse dir
/// containing a non-reparse `.fuze-stage-owner` JSON file with matching owner, schema, and revision).
pub fn is_owned_stage_dir(path: &Path, name: &str, expected_revision: Option<&str>) -> bool {
    let Some(dir_rev) = name.strip_prefix("staged-") else {
        return false;
    };
    if !crate::update_channel::revision(dir_rev) {
        return false;
    }
    if expected_revision.is_some_and(|exp| exp != dir_rev) {
        return false;
    }
    use std::os::windows::fs::MetadataExt;
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {
        return false;
    }
    let marker = path.join(STAGE_OWNER_MARKER);
    let Ok(m_meta) = fs::symlink_metadata(&marker) else {
        return false;
    };
    if !m_meta.is_file() || m_meta.file_attributes() & 0x400 != 0 || m_meta.len() > 4096 {
        return false;
    }
    fs::read(&marker)
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .is_some_and(|v| {
            v["owner"] == "fuze-updater" && v["schema"] == 1 && v["revision"] == dir_rev
        })
}

/// Create a fresh updater-owned `staged-<rev>` directory atomically via a unique temp directory
/// (so a crash or write failure can never leave an unmarked `staged-<rev>` behind), or reuse an
/// existing directory ONLY if its `.fuze-stage-owner` marker verifies exact ownership.
/// Refuses to claim or touch any pre-existing unowned directory with the same name.
pub fn prepare_owned_stage_dir(root: &Path, revision: &str) -> Result<PathBuf> {
    if !crate::update_channel::revision(revision) {
        return Err("update-stage");
    }
    install::safe_dir(root)?;
    let name = format!("staged-{revision}");
    let stage = root.join(&name);
    if exists(&stage).map_err(|_| "update-stage")? {
        if !is_owned_stage_dir(&stage, &name, Some(revision)) {
            return Err("update-stage-exists");
        }
        return Ok(stage);
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp = root.join(format!("pending-{}-{stamp}", std::process::id()));
    fs::create_dir(&temp).map_err(|_| "update-stage")?;
    let init = (|| -> io::Result<()> {
        let marker = serde_json::json!({
            "owner": "fuze-updater",
            "schema": 1,
            "revision": revision,
        });
        let bytes = serde_json::to_vec(&marker).map_err(io::Error::other)?;
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(temp.join(STAGE_OWNER_MARKER))?;
        f.write_all(&bytes)?;
        f.sync_all()
    })();
    if init.is_err() {
        let _ = fs::remove_dir_all(&temp);
        return Err("update-stage");
    }
    // `fs::rename` on directories never overwrites an existing target directory on Windows.
    match fs::rename(&temp, &stage) {
        Ok(()) => Ok(stage),
        Err(_) => {
            let _ = fs::remove_dir_all(&temp);
            if is_owned_stage_dir(&stage, &name, Some(revision)) {
                Ok(stage)
            } else if exists(&stage).unwrap_or(false) {
                Err("update-stage-exists")
            } else {
                Err("update-stage")
            }
        }
    }
}

fn stage_name(name: &str) -> bool {
    if let Some(revision) = name.strip_prefix("staged-") {
        return crate::update_channel::revision(revision);
    }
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

/// Atomically rename an already-open write/delete-locked file handle (`FILE_SHARE_READ` + `DELETE`)
/// onto `to` via `SetFileInformationByHandle(FileRenameInfo)`, eliminating any TOCTOU window
/// between verification and replacement.
pub fn rename_open_file(file: &fs::File, to: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        FileRenameInfo, SetFileInformationByHandle, FILE_RENAME_INFO, FILE_RENAME_INFO_0,
    };
    let abs = if to.is_absolute() {
        to.to_path_buf()
    } else {
        std::env::current_dir()?.join(to)
    };
    let utf16: Vec<u16> = abs.as_os_str().encode_wide().collect();
    let name_bytes = utf16
        .len()
        .checked_mul(2)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| io::Error::other("rename-path-too-long"))?;
    let header_offset = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let total_bytes = header_offset + (utf16.len() + 1) * 2;
    let mut storage = vec![0u64; total_bytes.div_ceil(8)];
    unsafe {
        let info = storage.as_mut_ptr() as *mut FILE_RENAME_INFO;
        (*info).Anonymous = FILE_RENAME_INFO_0 { ReplaceIfExists: 1 };
        (*info).RootDirectory = std::ptr::null_mut();
        (*info).FileNameLength = name_bytes;
        let dst = (storage.as_mut_ptr() as *mut u8).add(header_offset) as *mut u16;
        std::ptr::copy_nonoverlapping(utf16.as_ptr(), dst, utf16.len());
        if SetFileInformationByHandle(
            file.as_raw_handle() as _,
            FileRenameInfo,
            storage.as_ptr().cast(),
            total_bytes as u32,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn durable_rename_locked(file: Option<&fs::File>, from: &Path, to: &Path) -> io::Result<()> {
    match file {
        Some(locked) => rename_open_file(locked, to),
        None => durable_rename(from, to),
    }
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
                } else if journal.committed
                    && journal
                        .files
                        .iter()
                        .any(|entry| entry.target == "package.fuz")
                    && !journal
                        .files
                        .iter()
                        .any(|entry| entry.target == "package.blockmap")
                {
                    // New archive committed without a verified matching blockmap: remove any stale
                    // old blockmap so future delta updates never pair mismatched archive+map.
                    let stale_map = directory.join("package.blockmap");
                    if exists(&stale_map)? {
                        crate::local_setup::regular(&stale_map).map_err(io::Error::other)?;
                        remove_file(&stale_map)?;
                    }
                }
                // Preserve persistent `staged-<rev>` directories on rollback so the user can retry
                // installing without re-downloading; on commit, verify ownership marker before deleting.
                if stage.starts_with("staged-") {
                    if journal.committed && is_owned_stage_dir(&path, stage, None) {
                        fs::remove_dir_all(&path)?;
                    }
                } else {
                    fs::remove_dir_all(&path)?;
                }
            }
            Ok(())
        })();
        result.map_err(|e| recovery_failure(code, format!("{stage}: {e}")))?;
    }
    remove_file(&directory.join(JOURNAL))
        .map_err(|e| recovery_failure(code, format!("{JOURNAL}: {e}")))
}

/// Copy `from` into a newly created `to` opened with `FILE_SHARE_READ` + `DELETE` access (denying
/// external writers and deleters), hashing every written byte when `expected` is provided, and
/// returning the STILL-OPEN locked `File` handle so callers can atomically rename via handle.
fn stage_copy_verified(
    from: &Path,
    to: &Path,
    expected: Option<&(u64, Vec<u8>)>,
) -> io::Result<fs::File> {
    use std::io::Read;
    use windows_sys::Win32::{
        Foundation::{GENERIC_READ, GENERIC_WRITE},
        Storage::FileSystem::{DELETE, FILE_SHARE_READ},
    };
    let mut source = fs::File::open(from)?;
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
        .share_mode(FILE_SHARE_READ)
        .create_new(true)
        .open(to)?;
    let mut writer = io::BufWriter::with_capacity(262_144, &mut file);
    if let Some((expected_size, expected_sha256)) = expected {
        let mut hasher =
            crate::update_io::StreamingHasher::new(false).map_err(|e| io::Error::other(e))?;
        let mut buf = vec![0u8; 262_144];
        let mut total = 0u64;
        loop {
            let n = source.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]).map_err(|e| io::Error::other(e))?;
            writer.write_all(&buf[..n])?;
            total += n as u64;
        }
        writer.flush()?;
        drop(writer);
        file.sync_all()?;
        let digest = hasher.finish().map_err(|e| io::Error::other(e))?;
        if total != *expected_size || digest != *expected_sha256 {
            drop(file);
            let _ = remove_file(to);
            return Err(io::Error::other("update-file-hash"));
        }
        return Ok(file);
    }
    io::copy(&mut source, &mut writer)?;
    writer.flush()?;
    drop(writer);
    file.sync_all()?;
    Ok(file)
}

fn verify_file_matches(path: &Path, expected: &(u64, Vec<u8>)) -> Result<bool> {
    use std::io::Read;
    let mut file = fs::File::open(path).map_err(|_| "update-compare-file")?;
    let mut hasher = crate::update_io::StreamingHasher::new(false)?;
    let mut buf = vec![0u8; 262_144];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(|_| "update-compare-file")?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n])?;
        total += n as u64;
    }
    Ok(total == expected.0 && hasher.finish()? == expected.1)
}

fn replace_with(
    directory: &Path,
    payload: &Path,
    stage: Option<&str>,
    rename: impl Fn(Option<&fs::File>, &Path, &Path) -> io::Result<()>,
) -> Result<Journal> {
    replace_with_verified(directory, payload, stage, None, rename)
}

fn replace_with_verified(
    directory: &Path,
    payload: &Path,
    stage: Option<&str>,
    expected: Option<&std::collections::BTreeMap<String, (u64, Vec<u8>)>>,
    rename: impl Fn(Option<&fs::File>, &Path, &Path) -> io::Result<()>,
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
    if let Some(inv) = expected {
        if files.len() != inv.len() {
            return Err("update-file-hash");
        }
        for relative in &files {
            let logical = relative.to_string_lossy().replace('\\', "/");
            if !inv.contains_key(&logical) {
                return Err("install-entry");
            }
        }
    }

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
        let unchanged = same_contents(&payload.join(&relative), &target)?;
        if unchanged {
            // Even when skipping replacement of an unchanged file, verify the target matches the
            // trusted inventory so a tampered payload+target pair cannot bypass verification.
            if let Some(exp) = expected.and_then(|inv| inv.get(&logical)) {
                if !verify_file_matches(&target, exp)? {
                    return Err("update-file-hash");
                }
            }
        } else {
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
    let mut hash_failed = false;
    let mut staged_handles: Vec<fs::File> = Vec::with_capacity(changed.len());
    let swap_result = (|| -> io::Result<()> {
        for (entry, relative) in journal
            .files
            .iter()
            .filter(|entry| entry.staged)
            .zip(&changed)
        {
            crate::update_progress::file_started(relative);
            let target = directory.join(&entry.target);
            let logical = relative.to_string_lossy().replace('\\', "/");
            let exp = expected.and_then(|inv| inv.get(&logical));
            match stage_copy_verified(
                &payload.join(relative),
                &with_suffix(&target, ".fuze-new"),
                exp,
            ) {
                Ok(locked) => staged_handles.push(locked),
                Err(err) => {
                    if err.to_string() == "update-file-hash" {
                        hash_failed = true;
                    }
                    return Err(err);
                }
            }
            if let Some(backup) = &entry.backup {
                let temp = with_suffix(&target, ".fuze-bak.tmp");
                let backup_file = stage_copy_verified(&target, &temp, None)?;
                rename_open_file(&backup_file, &directory.join(backup))?;
            }
        }
        for entry in journal.files.iter().filter(|entry| !entry.staged) {
            let backup = entry.backup.as_ref().unwrap();
            rename(
                None,
                &directory.join(&entry.target),
                &directory.join(backup),
            )?;
        }
        for ((entry, relative), locked) in journal
            .files
            .iter()
            .filter(|entry| entry.staged)
            .zip(&changed)
            .zip(&staged_handles)
        {
            crate::update_progress::file_started(relative);
            let target = directory.join(&entry.target);
            rename(Some(locked), &with_suffix(&target, ".fuze-new"), &target)?;
            crate::update_progress::file_finished(relative);
        }
        Ok(())
    })();
    // Release locked `.fuze-new` handles before any rollback cleanup removes them.
    drop(staged_handles);
    if swap_result.is_err() {
        resolve(directory, &journal)?;
        return Err(if hash_failed {
            "update-file-hash"
        } else {
            "update-replace-file"
        });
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
        // Retry briefly so an exiting FUZE process or Windows Defender scan can release its handle.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        loop {
            match OpenOptions::new().write(true).share_mode(0).open(target) {
                Ok(_) => break,
                Err(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(150));
                }
                Err(_) => return Err("update-file-in-use"),
            }
        }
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
    let mut left = vec![0u8; 262_144];
    let mut right = vec![0u8; 262_144];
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
        replace_with(directory, payload, None, durable_rename_locked)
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
            let journal =
                replace_with(&root, &payload, Some(stage), durable_rename_locked).unwrap();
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
        let mut journal =
            replace_with(&root, &payload, Some(stage), durable_rename_locked).unwrap();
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

        let result = replace_with(&current, &payload, None, |file, from, to| {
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
            durable_rename_locked(file, from, to)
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

        let unexpected_swap = |_: Option<&fs::File>, _: &Path, _: &Path| -> std::io::Result<()> {
            panic!("swap after failed staging")
        };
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

        let journal = replace_with(
            &current,
            &payload,
            Some("pending-123-456"),
            durable_rename_locked,
        )
        .unwrap();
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
        replace_with(&current, &payload, None, durable_rename_locked).unwrap();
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
        let mut journal = replace_with(&current, &payload, None, durable_rename_locked).unwrap();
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

    #[test]
    fn owned_stage_refuses_preexisting_user_dir_and_verified_swap_blocks_toctou_tamper() {
        let _state = crate::update_progress::TEST_STATE.lock().unwrap();
        let root = std::env::temp_dir().join(format!("fuze-stage-toctou-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let current = root.join("current");
        bundle(&current, "111111111111", 1);

        // 1. Pre-existing unowned directory with matching `staged-<rev>` name MUST NOT be claimed or modified.
        let unowned = current.join("staged-222222222222");
        fs::create_dir(&unowned).unwrap();
        fs::write(unowned.join("sentinel.txt"), b"user data").unwrap();
        assert_eq!(
            prepare_owned_stage_dir(&current, "222222222222"),
            Err("update-stage-exists")
        );
        assert!(!is_owned_stage_dir(
            &unowned,
            "staged-222222222222",
            Some("222222222222")
        ));
        assert_eq!(
            fs::read(unowned.join("sentinel.txt")).unwrap(),
            b"user data"
        );
        fs::remove_dir_all(&unowned).unwrap();

        // 2. Freshly prepared stage gets ownership marker and can be safely reused for the same revision.
        let stage = prepare_owned_stage_dir(&current, "222222222222").unwrap();
        assert!(is_owned_stage_dir(
            &stage,
            "staged-222222222222",
            Some("222222222222")
        ));
        assert!(!is_owned_stage_dir(
            &stage,
            "staged-222222222222",
            Some("333333333333")
        ));
        assert_eq!(
            prepare_owned_stage_dir(&current, "222222222222").unwrap(),
            stage
        );

        // 3. TOCTOU tamper between verification and replace_with_verified aborts BEFORE touching live files.
        let payload = stage.join("version");
        bundle(&payload, "222222222222", 2);
        let mut expected = std::collections::BTreeMap::new();
        for name in ["build.json", "fuze-ui-lab.exe", "fuze-update.exe"] {
            let bytes = fs::read(payload.join(name)).unwrap();
            let sha = crate::update_io::digest(&bytes, false).unwrap();
            expected.insert(name.to_owned(), (bytes.len() as u64, sha));
        }
        // Tamper one staged binary after building the trusted inventory.
        fs::write(payload.join("fuze-ui-lab.exe"), b"TAMPERED2222").unwrap();
        assert_eq!(
            replace_with_verified(
                &current,
                &payload,
                Some("staged-222222222222"),
                Some(&expected),
                durable_rename_locked
            )
            .map(|_| ()),
            Err("update-file-hash")
        );
        // Live installation remains 100% untouched at 111111111111.
        assert_eq!(
            fs::read(current.join("fuze-ui-lab.exe")).unwrap(),
            b"111111111111"
        );
        assert_no_swap_files(&current);

        // 4. Restore valid staged binary and verify post-copy TOCTOU lock: while `.fuze-new`
        //    awaits handle-based atomic rename, external writes AND deletes MUST be denied.
        fs::write(payload.join("fuze-ui-lab.exe"), b"222222222222").unwrap();
        let checked_post_copy_lock = std::cell::Cell::new(false);
        let journal = replace_with_verified(
            &current,
            &payload,
            Some("staged-222222222222"),
            Some(&expected),
            |file, from, to| {
                if from.ends_with("fuze-ui-lab.exe.fuze-new") {
                    assert!(OpenOptions::new().write(true).open(from).is_err());
                    assert!(fs::remove_file(from).is_err());
                    checked_post_copy_lock.set(true);
                }
                durable_rename_locked(file, from, to)
            },
        )
        .unwrap();
        assert!(checked_post_copy_lock.get());
        confirm_launch(&current, journal, || Ok(()), false).unwrap();
        assert_eq!(
            fs::read(current.join("fuze-ui-lab.exe")).unwrap(),
            b"222222222222"
        );
        assert_no_swap_files(&current);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn close_fuze_process_allowlist_and_install_dir_boundary_are_strict() {
        let root = std::env::temp_dir().join(format!("fuze-close-scope-{}", std::process::id()));
        let sibling =
            std::env::temp_dir().join(format!("fuze-close-scope-{}-other", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&sibling);
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&sibling).unwrap();
        let canonical = fs::canonicalize(&root).unwrap();

        for allowed in [
            "FUZE.exe",
            "fuze-ui-lab.exe",
            "fuze-rust-host.exe",
            "fuze-ocr-worker.exe",
        ] {
            assert!(is_fuze_process_name(allowed), "{allowed}");
            let inside = root.join(allowed);
            fs::write(&inside, b"stub").unwrap();
            assert!(path_in_install_dir(&inside, &canonical), "{allowed} inside");

            let outside = sibling.join(allowed);
            fs::write(&outside, b"stub").unwrap();
            assert!(
                !path_in_install_dir(&outside, &canonical),
                "{allowed} outside"
            );
        }
        for rejected in [
            "fuze-update.exe",
            "League of Legends.exe",
            "notepad.exe",
            "FUZE.exe.bak",
        ] {
            assert!(!is_fuze_process_name(rejected), "{rejected}");
            let inside = root.join(rejected);
            fs::write(&inside, b"stub").unwrap();
            assert!(
                !path_in_install_dir(&inside, &canonical),
                "{rejected} must be rejected"
            );
        }
        let report = close_fuze_processes(&root).unwrap();
        assert_eq!(report, CloseReport::default());

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&sibling);
    }
}
