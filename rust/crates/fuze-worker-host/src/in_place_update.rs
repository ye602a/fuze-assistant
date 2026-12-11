//! Updates replace the selected application directory; no version copies or rollback pointer.
use crate::{managed_install as install, Result};
use std::{
    fs::{self, OpenOptions},
    os::windows::{fs::OpenOptionsExt, process::CommandExt},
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
    let directory = install::application_directory(executable.parent().ok_or("update-location")?)?;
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
        command
            .arg(if private {
                "--update-directory-private"
            } else {
                "--update-directory"
            })
            .arg(&directory);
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
    use windows_sys::Win32::{Foundation::*, System::Threading::*};
    let temporary = checked_helper_directory(temporary)?;
    if pid == 0 || pid == std::process::id() {
        return Err("update-parent");
    }
    let expected = fs::canonicalize(temporary.join("fuze-update.exe"))
        .map_err(|_| "update-helper-directory")?;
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
                .ok()
                    == Some(expected);
            // An exited process may no longer expose its image name. No process action is
            // needed in that case; cleanup still targets the validated helper directory.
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
    fs::remove_dir_all(temporary).map_err(|_| "update-helper-cleanup")
}

/// Stage verified payload files beside their targets, then swap them with rollback on error.
pub fn replace(directory: &Path, payload: &Path) -> Result<()> {
    replace_with(directory, payload, |from, to| fs::rename(from, to))
}

fn replace_with(
    directory: &Path,
    payload: &Path,
    rename: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> Result<()> {
    let current = install::bundled_version(directory)?;
    let next = install::bundled_version(payload)?;
    if next.sequence <= current.sequence || next.revision == current.revision {
        return Err("install-old-or-rejected");
    }
    let mut files = Vec::new();
    collect(payload, payload, &mut files)?;
    files.sort_by_key(|p| p == Path::new("build.json"));
    // Compare actual bytes once at installation; unchanged DLLs need no write access.
    let mut changed = Vec::new();
    let mut legacy_desktop = None;
    for relative in files {
        let target = mapped_target(directory, &relative);
        if target == directory.join("FUZE.exe") {
            let legacy = directory.join("fuze-ui-lab.exe");
            if legacy.exists() {
                legacy_desktop = Some(legacy);
            }
        }
        if !same_contents(&payload.join(&relative), &target)? {
            changed.push((relative, target));
        }
    }
    for (relative, target) in &changed {
        crate::update_progress::file_started(relative);
        preflight_target(target)?;
    }
    if let Some(legacy) = &legacy_desktop {
        preflight_target(legacy)?;
    }

    crate::update_progress::begin_files(changed.len());
    let mut staged = Vec::new();
    let stage_result = (|| -> std::io::Result<()> {
        for (relative, target) in &changed {
            crate::update_progress::file_started(relative);
            let path = with_suffix(target, ".fuze-new");
            let mut destination = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            staged.push((relative, target, path));
            let mut source = fs::File::open(payload.join(relative))?;
            std::io::copy(&mut source, &mut destination)?;
            destination.sync_all()?;
        }
        Ok(())
    })();

    let mut swapped: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let swap_result = stage_result.and_then(|()| {
        // The layout finalizer would otherwise rename a stale transport EXE over FUZE.exe.
        if let Some(legacy) = legacy_desktop {
            let backup = with_suffix(&legacy, ".fuze-bak");
            rename(&legacy, &backup)?;
            swapped.push((legacy, Some(backup)));
        }
        for (relative, target, path) in &staged {
            crate::update_progress::file_started(relative);
            let backup = if target.exists() {
                let backup = with_suffix(target, ".fuze-bak");
                rename(target, &backup)?;
                Some(backup)
            } else {
                None
            };
            let placed = rename(path, target);
            if backup.is_some() || placed.is_ok() {
                swapped.push((target.to_path_buf(), backup));
            }
            placed?;
            crate::update_progress::file_finished(relative);
        }
        Ok(())
    });
    if swap_result.is_err() {
        for (target, backup) in swapped.into_iter().rev() {
            if let Some(backup) = backup {
                // Rename replaces the new file directly and leaves the backup if restore fails.
                let _ = fs::rename(backup, target);
            } else {
                let _ = fs::remove_file(target);
            }
        }
        for (_, _, path) in staged {
            let _ = fs::remove_file(path);
        }
        return Err("update-replace-file");
    }
    for backup in swapped.into_iter().filter_map(|(_, backup)| backup) {
        let _ = fs::remove_file(backup);
    }
    install::finalize_player_layout(directory)
}

fn mapped_target(directory: &Path, relative: &Path) -> PathBuf {
    if relative == Path::new("fuze-ui-lab.exe") && directory.join("FUZE.exe").exists() {
        directory.join("FUZE.exe")
    } else {
        directory.join(relative)
    }
}

fn with_suffix(target: &Path, suffix: &str) -> PathBuf {
    let mut path = target.as_os_str().to_owned();
    path.push(suffix);
    path.into()
}

fn preflight_target(target: &Path) -> Result<()> {
    install::safe_dir(target.parent().ok_or("install-path")?)?;
    // A prior failed restore may have left the only copy of the old file here.
    match fs::symlink_metadata(with_suffix(target, ".fuze-bak")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        _ => return Err("update-replace-file"),
    }
    if target.exists() {
        crate::local_setup::regular(target)?;
        OpenOptions::new()
            .write(true)
            .share_mode(0)
            .open(target)
            .map_err(|_| "update-file-in-use")?;
    }
    Ok(())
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
    fn bundle(path: &Path, revision: &str, sequence: u64) {
        fs::create_dir_all(path).unwrap();
        fs::write(path.join("build.json"), serde_json::json!({"revision":revision,"sequence":sequence,"channel":"rust-development-preview"}).to_string()).unwrap();
        fs::write(path.join("fuze-update.exe"), revision).unwrap();
        fs::write(path.join("fuze-ui-lab.exe"), revision).unwrap();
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

        let result = replace_with(&current, &payload, |from, to| {
            if from.ends_with("build.json.fuze-new") {
                assert_eq!(
                    fs::read(current.join("fuze-update.exe")).unwrap(),
                    b"222222222222"
                );
                assert!(!current.join("fuze-ui-lab.exe").exists());
                assert!(current.join("dxil.dll").exists());
                assert!(!to.exists());
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            fs::rename(from, to)
        });

        assert_eq!(result, Err("update-replace-file"));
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
            replace_with(&current, &payload, unexpected_swap),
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
    fn native_helper_receives_unicode_arguments_without_a_shell() {
        let directory =
            std::env::temp_dir().join(format!("fuze-native-符择's-$-{}", std::process::id()));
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
