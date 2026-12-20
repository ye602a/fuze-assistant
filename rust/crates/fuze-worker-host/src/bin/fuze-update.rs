#![cfg_attr(windows, windows_subsystem = "windows")]
#[cfg(windows)]
fn run() -> Result<(), &'static str> {
    use fuze_worker_host::{
        in_place_update as update, managed_install as install,
        update_channel::{self, Session},
        update_credential,
    };
    use std::{fs, io::Write};
    let mut args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() == 4 && args[0] == "--verify-package" {
        use std::io::Read;
        let manifest: update_channel::Manifest = serde_json::from_slice(&update_channel::bounded(
            std::path::Path::new(&args[1]),
            16384,
        )?)
        .map_err(|_| "update-manifest-format")?;
        manifest.validate()?;
        let file = fs::File::open(&args[2]).map_err(|_| "update-read")?;
        if file.metadata().map_err(|_| "update-read")?.len() != manifest.size {
            return Err("update-size");
        }
        let mut b = Vec::new();
        file.take(512 * 1024 * 1024 + 1)
            .read_to_end(&mut b)
            .map_err(|_| "update-read")?;
        if fuze_worker_host::update_io::digest(&b, true)?
            != update_channel::decode_hex(&manifest.sha512, 64)?
        {
            return Err("update-final-hash");
        }
        drop(b);
        let target = std::path::Path::new(&args[3]);
        install::unpack(std::path::Path::new(&args[2]), target, &manifest.revision)?;
        install::check_bundle(target)?;
        println!("{{\"package_verified\":true,\"native_extracted\":true,\"worker_reaped\":true,\"game_access\":false}}");
        return Ok(());
    }
    if args.len() == 3 && matches!(args[0].as_str(), "--finish-update" | "--cleanup-update") {
        let pid = args[2].parse().map_err(|_| "update-parent")?;
        match fuze_worker_host::in_place_update::cleanup_after_update(
            std::path::Path::new(&args[1]),
            pid,
        ) {
            // A leftover temporary file must not prevent the updated client starting.
            Ok(()) | Err("update-helper-cleanup") => {}
            Err(error) => return Err(error),
        }
        if args[0] == "--cleanup-update" {
            return Ok(());
        }
        let executable = std::env::current_exe().map_err(|_| "update-location")?;
        return install::launch_current(executable.parent().ok_or("update-location")?);
    }
    let confirmed = args.last().is_some_and(|arg| arg == "--confirmed");
    if confirmed {
        args.pop();
    }
    let action = args.first().map(String::as_str).unwrap_or("--launch");
    let update_worker = matches!(action, "--update-directory" | "--update-directory-private");
    let recovery_worker = action == "--recover-directory";
    let close_fuze_action = action == "--close-fuze";
    let directory_worker = update_worker || recovery_worker;
    if (directory_worker && args.len() != 2)
        || (close_fuze_action && args.len() > 2)
        || (!directory_worker && !close_fuze_action && args.len() > 1)
    {
        return Err("update-arguments");
    }
    if close_fuze_action {
        let dir = if let Some(explicit) = args.get(1) {
            std::path::PathBuf::from(explicit)
        } else {
            let adjacent = std::env::current_exe()
                .map_err(|_| "update-location")?
                .parent()
                .ok_or("update-location")?
                .to_path_buf();
            install::application_directory(&adjacent)
                .or_else(|_| install::root())
                .unwrap_or(adjacent)
        };
        let report = update::close_fuze_processes(&dir)?;
        if !confirmed {
            let text = if report.closed() > 0 && report.failed == 0 {
                format!(
                    "已安全关闭 {} 个 FUZE 进程（优雅退出 {}，强制结束 {}）。",
                    report.closed(),
                    report.closed_graceful,
                    report.closed_forced
                )
            } else if report.failed > 0 {
                format!(
                    "已关闭 {} 个 FUZE 进程，另有 {} 个进程权限受限未能关闭，请手动退出托盘中的 FUZE 或以管理员身份运行。",
                    report.closed(),
                    report.failed
                )
            } else {
                "未发现正在运行的 FUZE 进程。".into()
            };
            message(&text, false);
        }
        return if report.failed > 0 {
            Err("install-close-preview-first")
        } else {
            Ok(())
        };
    }
    if matches!(action, "--update" | "--update-private") {
        return fuze_worker_host::in_place_update::handoff(action == "--update-private", confirmed);
    }
    if action == "--credentials" {
        return update_credential::prompt();
    }
    if action == "--forget-credentials" {
        update_credential::remove()?;
        message("私有频道令牌已删除。公开频道无需令牌。", false);
        return Ok(());
    }
    let bundled = if directory_worker {
        std::path::PathBuf::from(&args[1])
    } else {
        std::env::current_exe()
            .map_err(|_| "update-location")?
            .parent()
            .ok_or("update-location")?
            .to_path_buf()
    };
    if action == "--launch" {
        let directory = if update::recovery_pending(&bundled) {
            bundled
        } else {
            install::application_directory(&bundled)?
        };
        if update::recovery_pending(&directory) {
            let exe = std::env::current_exe().map_err(|_| "update-location")?;
            return update::launch_recovery(&exe, &directory);
        }
        return install::launch_current(&directory);
    }
    if recovery_worker {
        let root = fs::canonicalize(&bundled).map_err(|_| "update-location")?;
        let helper = std::env::current_exe().map_err(|_| "update-location")?;
        if helper.starts_with(&root) {
            return Err("update-helper-location");
        }
        let lock = install::lock(&root)?;
        if install::desktop_running() {
            return Err("install-close-preview-first");
        }
        update::wait_for_installed_launcher(&root)?;
        update::recover(&root)?;
        drop(lock);
        install::launch_current(&root)?;
        let _ = update::finish_update(&root);
        return Ok(());
    }
    let root = if update_worker {
        fs::canonicalize(&bundled).map_err(|_| "update-location")?
    } else {
        install::root()?
    };
    if action == "--uninstall-local" {
        // Run outside the managed tree so Windows can release and delete installed binaries.
        use std::os::windows::process::CommandExt;
        let temporary = std::env::temp_dir().join(format!(
            "fuze-uninstall-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| "install-clock")?
                .as_nanos()
        ));
        fs::create_dir(&temporary).map_err(|_| "uninstall-helper")?;
        install::safe_dir(&temporary)?;
        let helper = temporary.join("fuze-update.exe");
        fs::copy(
            std::env::current_exe().map_err(|_| "update-location")?,
            &helper,
        )
        .map_err(|_| "uninstall-helper")?;
        std::process::Command::new(helper)
            .arg("--uninstall-worker")
            .creation_flags(0x08000000)
            .spawn()
            .map_err(|_| "uninstall-helper")?;
        return Ok(());
    }
    if action == "--uninstall-worker" {
        if fs::canonicalize(&bundled)
            .map_err(|_| "uninstall-helper-location")?
            .starts_with(&root)
        {
            return Err("uninstall-helper-location");
        }
        if !message("卸载独立 Rust 预览版和开始菜单快捷方式？设置、个人记录、缓存与私有令牌会保留。未知文件不会删除；临时卸载工具由系统临时文件清理。", true) { return Ok(()); }
        if install::desktop_running() {
            return Err("install-close-preview-first");
        }
        let _lock = install::lock(&root)?;
        fuze_worker_host::app_registration::preflight(&root)?;
        fuze_worker_host::install_entries::uninstall(
            &root,
            &fuze_worker_host::install_entries::programs()?,
        )?;
        fuze_worker_host::app_registration::remove(&root)?;
        message("Rust 程序、快捷方式与应用登记已移除。用户数据、令牌、未识别文件和安装锁文件保留。Electron 稳定版未改动。", false);
        return Ok(());
    }
    if action == "--install-local" {
        if !message("将当前 Rust 测试包安装到独立用户目录？无需管理员权限，将登记到 Windows 已安装应用，不修改稳定版，不自动启动。安装后可删除解压目录；设置和个人记录独立保留。", true) { return Ok(()); }
        if install::desktop_running() {
            return Err("install-close-preview-first");
        }
        let _lock = install::lock(&root)?;
        fuze_worker_host::app_registration::preflight(&root)?;
        let state = install::read(&root)?;
        let repairing_pending =
            state.pending && state.current.as_ref() == Some(&install::bundled_version(&bundled)?);
        let changed = if repairing_pending {
            false
        } else {
            fuze_worker_host::local_setup::install_with(&root, &bundled, &install::check_bundle)?
        };
        fuze_worker_host::install_entries::create(
            &root,
            &bundled,
            &fuze_worker_host::install_entries::programs()?,
        )?;
        fuze_worker_host::app_registration::register(&root)?;
        message(
            if changed {
                "安装完成，已登记到 Windows 已安装应用。开始菜单已有 Fuze Rust Preview 启动与卸载快捷方式。首次启动通过健康检查后确认新版；此包仍为未签名开发预览。"
            } else {
                "当前版本已安装，启动入口已检查。没有重复安装或启动程序。"
            },
            false,
        );
        return Ok(());
    }
    if action == "--rollback" {
        if install::desktop_running() {
            return Err("install-close-preview-first");
        }
        let _lock = install::lock(&root)?;
        install::rollback(&root)?;
        fuze_worker_host::app_registration::refresh(&root)?;
        message("已切回上一版，下次启动生效。", false);
        return Ok(());
    }
    if !update_worker {
        return Err("update-arguments");
    }
    fuze_worker_host::update_progress::set_target_dir(Some(root.clone()));
    #[derive(Clone)]
    struct VerifiedStage {
        revision: String,
        sequence: u64,
        version: Option<String>,
        stage_dir: std::path::PathBuf,
        files: std::collections::BTreeMap<String, (u64, Vec<u8>)>,
    }
    static PARENT_RELEASED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    static ACTIVE_PARENT: std::sync::Mutex<Option<fuze_worker_host::update_handoff::Parent>> =
        std::sync::Mutex::new(None);
    static CONFIRMED_STAGE: std::sync::Mutex<Option<VerifiedStage>> = std::sync::Mutex::new(None);
    static CONFIRMED_REVISION: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

    fn can_fallback_from_direct(error: &str) -> bool {
        matches!(
            error,
            "update-network"
                | "update-server-busy"
                | "update-rate-limited"
                | "update-forbidden"
                | "update-unauthorized"
                | "update-http-status"
                | "update-range"
                | "update-not-found"
                | "update-redirect"
                | "update-redirect-limit"
                | "update-cancelled-or-timeout"
                | "install-index"
        )
    }

    fn hash_staged_tree(
        root: &std::path::Path,
        dir: &std::path::Path,
        out: &mut std::collections::BTreeMap<String, (u64, Vec<u8>)>,
    ) -> Result<(), &'static str> {
        for entry in fs::read_dir(dir).map_err(|_| "install-read")? {
            let entry = entry.map_err(|_| "install-read")?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(|_| "install-read")?;
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err("install-reparse");
            }
            if meta.is_dir() {
                hash_staged_tree(root, &path, out)?;
            } else if meta.is_file() {
                let rel = path
                    .strip_prefix(root)
                    .map_err(|_| "install-path")?
                    .to_string_lossy()
                    .replace('\\', "/");
                let mut file = fs::File::open(&path).map_err(|_| "install-read")?;
                let mut hasher = fuze_worker_host::update_io::StreamingHasher::new(false)?;
                let mut buf = [0u8; 65536];
                let mut total = 0u64;
                loop {
                    let n = std::io::Read::read(&mut file, &mut buf).map_err(|_| "install-read")?;
                    if n == 0 {
                        break;
                    }
                    hasher.update(&buf[..n])?;
                    total += n as u64;
                }
                out.insert(rel, (total, hasher.finish()?));
            }
        }
        Ok(())
    }

    fn verify_cached_stage(
        cached: &VerifiedStage,
        expected_root: &std::path::Path,
    ) -> Result<(), &'static str> {
        let extracted = cached.stage_dir.join("version");
        if cached.stage_dir.parent() != Some(expected_root) || !extracted.is_dir() {
            return Err("install-read");
        }
        let mut actual = std::collections::BTreeMap::new();
        hash_staged_tree(&extracted, &extracted, &mut actual)?;
        if actual != cached.files {
            return Err("update-file-hash");
        }
        let supplied =
            install::check_bundle_fast(&extracted, Some(&cached.revision), Some(cached.sequence))?;
        if !supplied.is_empty() {
            return Err("install-entry");
        }
        Ok(())
    }

    fn release_active_parent() -> Result<(), &'static str> {
        if PARENT_RELEASED.load(std::sync::atomic::Ordering::Acquire) {
            return Ok(());
        }
        let mut guard = ACTIVE_PARENT.lock().map_err(|_| "update-parent")?;
        if let Some(parent) = guard.as_mut() {
            fuze_worker_host::update_progress::present_for_handoff()?;
            // If waiting times out, `parent` remains in ACTIVE_PARENT with `signaled = true`
            // and open verified process handles so retry re-waits without re-opening the closed event.
            parent.release_resumable()?;
            *guard = None;
            PARENT_RELEASED.store(true, std::sync::atomic::Ordering::Release);
        }
        Ok(())
    }

    if !PARENT_RELEASED.load(std::sync::atomic::Ordering::Acquire) {
        let mut guard = ACTIVE_PARENT.lock().map_err(|_| "update-parent")?;
        if guard.is_none() {
            *guard = fuze_worker_host::update_handoff::Parent::from_environment(&root)?;
        }
    }
    let _lock = install::lock(&root)?;
    if update::recovery_pending(&root) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while install::desktop_running() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        if install::desktop_running() {
            return Err("install-close-preview-first");
        }
        update::wait_for_installed_launcher(&root)?;
        update::recover(&root)?;
    }
    let current = install::bundled_version(&root)?;
    let current_ver = fuze_worker_host::build_identity::package_version(&root);
    fuze_worker_host::update_progress::set_versions(current_ver.as_deref(), None);

    // Offline interactive retry path: if this updater session already downloaded & verified a
    // release into `staged-<rev>/version`, re-verify every file against the in-memory trusted
    // SHA-256 inventory (rejecting any missing/corrupt/extra file) and install with 0 network I/O!
    let cached_stage = CONFIRMED_STAGE.lock().ok().and_then(|g| g.clone());
    if let Some(cached) = cached_stage {
        if current.sequence < cached.sequence && current.revision != cached.revision {
            match verify_cached_stage(&cached, &root) {
                Ok(()) => {
                    fuze_worker_host::update_progress::set_versions(
                        current_ver.as_deref(),
                        cached.version.as_deref(),
                    );
                    fuze_worker_host::update_progress::set_staged_dir(Some(
                        cached.stage_dir.clone(),
                    ));
                    fuze_worker_host::update_progress::set_staged_ready(true);
                    fuze_worker_host::update_progress::STAGE
                        .store(3, std::sync::atomic::Ordering::Release);
                    release_active_parent()?;
                    fuze_worker_host::update_progress::STAGE
                        .store(4, std::sync::atomic::Ordering::Release);
                    if fuze_worker_host::update_progress::cancelled() {
                        return Err("update-cancelled");
                    }
                    let wait_deadline =
                        std::time::Instant::now() + std::time::Duration::from_secs(3);
                    while install::desktop_running() && std::time::Instant::now() < wait_deadline {
                        std::thread::sleep(std::time::Duration::from_millis(150));
                    }
                    if install::desktop_running() {
                        return Err("install-close-preview-first");
                    }
                    update::apply_verified(
                        &root,
                        &cached.stage_dir.join("version"),
                        &cached.stage_dir,
                        &cached.files,
                    )?;
                    let _ = fuze_worker_host::in_place_update::finish_update(&root);
                    return Ok(());
                }
                // Transient read/lock error keeps CONFIRMED_STAGE intact so offline retry survives!
                Err("install-read") => return Err("install-read"),
                Err(_) => {
                    if let Ok(mut g) = CONFIRMED_STAGE.lock() {
                        *g = None;
                    }
                    fuze_worker_host::update_progress::set_staged_ready(false);
                }
            }
        } else {
            if let Ok(mut g) = CONFIRMED_STAGE.lock() {
                *g = None;
            }
            fuze_worker_host::update_progress::set_staged_ready(false);
        }
    }

    let session = if action == "--update-directory-private" {
        match Session::private() {
            Ok(session) => session,
            Err("credential-unavailable") => {
                update_credential::prompt()?;
                Session::private()?
            }
            Err(error) => return Err(error),
        }
    } else {
        Session::public()
    };
    fuze_worker_host::update_progress::STAGE.store(1, std::sync::atomic::Ordering::Release);
    let release = session.check(&fuze_worker_host::update_progress::cancelled)?;
    // Pin confirmed release identity across both initial handoff (when FUZE_UPDATE_REVISION is set)
    // and in-session retries so a moving remote channel cannot silently swap the approved build.
    let pinned_rev = CONFIRMED_REVISION
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .or_else(|| std::env::var("FUZE_UPDATE_REVISION").ok());
    if pinned_rev
        .as_deref()
        .is_some_and(|expected| expected != release.manifest.revision)
    {
        // In standalone interactive mode, clear the stale session pin so retrying re-prompts for the new release.
        if !confirmed {
            if let Ok(mut g) = CONFIRMED_REVISION.lock() {
                *g = None;
            }
        }
        return Err("update-release-changed");
    }
    fuze_worker_host::update_progress::set_versions(
        current_ver.as_deref(),
        release.version.as_deref(),
    );
    if current.sequence >= release.manifest.sequence
        || current.revision == release.manifest.revision
    {
        return Ok(());
    }
    if !confirmed
        && !message(
            &fuze_worker_host::update_progress::translated(
                "发现版本 {}，完整包约 {} MB。更新并重启 FUZE？\n覆盖当前程序，保留个人数据。",
                &[
                    release
                        .version
                        .clone()
                        .unwrap_or_else(|| fuze_worker_host::i18n::text("版本号未提供").to_owned()),
                    (release.manifest.size / 1024 / 1024).to_string(),
                ],
            ),
            true,
        )
    {
        fuze_worker_host::update_progress::CANCEL.store(true, std::sync::atomic::Ordering::Release);
        return Err("update-cancelled");
    }
    if let Ok(mut g) = CONFIRMED_REVISION.lock() {
        *g = Some(release.manifest.revision.clone());
    }
    // Persistent per-revision staging directory: uses `create_dir` + `create_new` ownership marker
    // so an unowned pre-existing user directory with the same name is NEVER claimed or modified.
    let stage_dir_name = format!("staged-{}", release.manifest.revision);
    let stage = update::prepare_owned_stage_dir(&root, &release.manifest.revision)?;
    // Clean only directories verified by our `.fuze-stage-owner` ownership marker (never user dirs).
    if !update::recovery_pending(&root) {
        if let Ok(entries) = fs::read_dir(&root) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name != stage_dir_name && update::is_owned_stage_dir(&entry.path(), &name, None)
                {
                    let _ = fs::remove_dir_all(entry.path());
                }
            }
        }
    }
    fuze_worker_host::update_progress::set_staged_dir(Some(stage.clone()));
    let extracted = stage.join("version");

    let result = (|| {
        // Distinguish real user cancellation from the 600-second transfer deadline so timeouts
        // preserve the retryable error UI instead of silently closing as user-cancelled.
        let started = std::time::Instant::now();
        let timed_out = || started.elapsed() > std::time::Duration::from_secs(600);
        let cancelled = || fuze_worker_host::update_progress::cancelled() || timed_out();
        let classify_cancel = |err: &'static str| {
            if err == "update-cancelled"
                && !fuze_worker_host::update_progress::cancelled()
                && timed_out()
            {
                "update-cancelled-or-timeout"
            } else {
                err
            }
        };
        fuze_worker_host::update_progress::reset_transfer();
        let destination = stage.join("package.fuz");
        let _ = fs::remove_file(&destination);
        fuze_worker_host::update_progress::STAGE.store(2, std::sync::atomic::Ordering::Release);
        let direct_inventory =
            match session.direct_file_update(&release, &root, &extracted, &cancelled) {
                Ok(Some(inv)) => Some(inv),
                Ok(None) => None,
                Err("update-cancelled") => return Err(classify_cancel("update-cancelled")),
                // Only fall back to L2/L3 on transport/CDN/companion errors; never swallow local
                // disk write, permission, reparse, or hash-verification failures.
                Err(error) if !cancelled() && can_fallback_from_direct(error) => None,
                Err(error) => return Err(classify_cancel(error)),
            };
        let archive_bundle = if direct_inventory.is_some() {
            if root.join("download.resume").exists() {
                if let Ok(mut cache) =
                    fuze_worker_host::update_resume::Cache::open(&root, &release.manifest)
                {
                    let _ = cache.clear();
                }
            }
            None
        } else {
            let baseline_archive = root.join("package.fuz");
            let baseline_map =
                update_channel::bounded(&root.join("package.blockmap"), 8 * 1024 * 1024).ok();
            let old = baseline_map
                .as_deref()
                .map(|map| (baseline_archive.as_path(), map))
                .filter(|(p, _)| p.is_file());
            // Fetch optional blockmap and IMMEDIATELY verify its SHA-256 against the official manifest
            // so a corrupt/unverified mirror blockmap is NEVER used or persisted to `package.blockmap`.
            let expected_map_hash =
                update_channel::decode_hex(&release.manifest.blockmap_sha256, 32)?;
            let raw_map = session
                .bytes(&release.map, 8 * 1024 * 1024, &cancelled)
                .or_else(|e| {
                    if matches!(
                        e,
                        "update-cancelled" | "update-proxy-auth" | "update-auth-policy"
                    ) || cancelled()
                    {
                        Err(classify_cancel(e))
                    } else {
                        Ok(Vec::new())
                    }
                })?;
            let map = if !raw_map.is_empty()
                && fuze_worker_host::update_io::digest(&raw_map, false).ok()
                    == Some(expected_map_hash)
            {
                raw_map
            } else {
                Vec::new()
            };
            let resume = std::cell::RefCell::new(None);
            let transfer_result = update_channel::fetch_observed_locked(
                &release.manifest,
                &destination,
                old,
                &map,
                &session.range_fetcher(
                    &release,
                    &cancelled,
                    &fuze_worker_host::update_progress::received,
                ),
                &|out| {
                    let mut cache = resume.borrow_mut();
                    *cache =
                        fuze_worker_host::update_resume::Cache::open(&root, &release.manifest).ok();
                    let fetch = |offset, output: &mut dyn std::io::Write| {
                        session.archive_from_observed(
                            &release.archive,
                            release.manifest.size,
                            offset,
                            output,
                            &cancelled,
                            &fuze_worker_host::update_progress::received,
                        )
                    };
                    match cache.as_mut() {
                        Some(cache) => cache.transfer(
                            out,
                            &fetch,
                            &cancelled,
                            &fuze_worker_host::update_progress::resume_prefix,
                        ),
                        // An unknown/locked cache is preserved; it cannot block a fresh download.
                        None => fetch(0, out),
                    }
                },
                &cancelled,
                &fuze_worker_host::update_progress::transfer_event,
            )
            .map_err(classify_cancel);
            if transfer_result.is_ok()
                || transfer_result.as_ref().err() == Some(&"update-final-hash")
            {
                let mut cached = resume.borrow_mut();
                if cached.is_none() && root.join("download.resume").exists() {
                    *cached =
                        fuze_worker_host::update_resume::Cache::open(&root, &release.manifest).ok();
                }
                if let Some(cache) = cached.as_mut() {
                    let _ = cache.clear();
                }
            }
            let (_, locked_archive) = transfer_result?;
            Some((map, locked_archive))
        };
        fuze_worker_host::update_progress::STAGE.store(3, std::sync::atomic::Ordering::Release);
        // Build the trusted expected inventory purely from verified sources:
        // - L1 direct path: official `.files.json` FileIndex
        // - L2/L3 archive path: computed directly from the write/delete-locked, SHA-512-verified
        //   archive handle during `unpack_from_file` (plus locked `package.fuz` + verified `map`).
        let mut expected_inventory = if let Some((map, mut locked_archive)) = archive_bundle {
            use std::io::{Read, Seek, SeekFrom};
            if extracted.exists() {
                fs::remove_dir_all(&extracted).map_err(|_| "install-write")?;
            }
            let mut inv = install::unpack_from_file(
                &mut locked_archive,
                &extracted,
                &release.manifest.revision,
            )?;
            // Compute SHA-256 of `package.fuz` directly from the STILL-LOCKED SHA-512-verified handle,
            // then atomically move that handle into `extracted/package.fuz`.
            locked_archive
                .seek(SeekFrom::Start(0))
                .map_err(|_| "install-cache")?;
            let mut hasher = fuze_worker_host::update_io::StreamingHasher::new(false)?;
            let mut buf = vec![0u8; 262_144];
            let mut total = 0u64;
            loop {
                let n = locked_archive.read(&mut buf).map_err(|_| "install-cache")?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n])?;
                total += n as u64;
            }
            let pkg_sha = hasher.finish()?;
            if total != release.manifest.size {
                return Err("update-size");
            }
            let _ = fs::remove_file(extracted.join("package.fuz"));
            update::rename_open_file(&locked_archive, &extracted.join("package.fuz"))
                .map_err(|_| "install-cache")?;
            drop(locked_archive);
            inv.insert("package.fuz".to_owned(), (total, pkg_sha));
            if !map.is_empty() {
                let map_sha = fuze_worker_host::update_io::digest(&map, false)?;
                let mut f = fs::File::create(extracted.join("package.blockmap"))
                    .map_err(|_| "install-cache")?;
                f.write_all(&map).map_err(|_| "install-cache")?;
                f.sync_all().map_err(|_| "install-cache")?;
                inv.insert("package.blockmap".to_owned(), (map.len() as u64, map_sha));
            }
            inv
        } else {
            direct_inventory.unwrap()
        };
        let supplied_runtime = install::check_bundle_fast(
            &extracted,
            Some(&release.manifest.revision),
            Some(release.manifest.sequence),
        )?;
        for (name, hash) in supplied_runtime {
            expected_inventory.entry(name).or_insert(hash);
        }
        if fuze_worker_host::update_progress::cancelled() {
            return Err("update-cancelled");
        }
        // Cross-check EVERY file currently in `extracted` against `expected_inventory` (both L1
        // and L2/L3, plus only VC++ DLLs freshly supplied from the trusted runtime source) with
        // ZERO filename exemptions.
        let mut verified_files = std::collections::BTreeMap::new();
        hash_staged_tree(&extracted, &extracted, &mut verified_files)?;
        for (path, expected) in &expected_inventory {
            if verified_files.get(path) != Some(expected) {
                return Err("update-file-hash");
            }
        }
        for path in verified_files.keys() {
            if !expected_inventory.contains_key(path) {
                return Err("install-entry");
            }
        }
        let verified_for_apply = verified_files.clone();
        if let Ok(mut slot) = CONFIRMED_STAGE.lock() {
            *slot = Some(VerifiedStage {
                revision: release.manifest.revision.clone(),
                sequence: release.manifest.sequence,
                version: release.version.clone(),
                stage_dir: stage.clone(),
                files: verified_files,
            });
        }
        fuze_worker_host::update_progress::set_staged_ready(true);
        release_active_parent()?;
        fuze_worker_host::update_progress::STAGE.store(4, std::sync::atomic::Ordering::Release);
        if fuze_worker_host::update_progress::cancelled() {
            return Err("update-cancelled");
        }
        // Gracefully wait briefly for Windows to release the single-instance mutex after parent exit.
        let wait_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while install::desktop_running() && std::time::Instant::now() < wait_deadline {
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        if install::desktop_running() {
            return Err("install-close-preview-first");
        }
        update::apply_verified(&root, &extracted, &stage, &verified_for_apply)
    })();
    result?;
    // Cleanup is secondary to a successful restart; never hide startup errors in a child.
    let _ = fuze_worker_host::in_place_update::finish_update(&root);
    Ok(())
}
#[cfg(windows)]
fn message(text: &str, question: bool) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let wide = |s: &str| {
        fuze_worker_host::i18n::text(s)
            .encode_utf16()
            .chain(Some(0))
            .collect::<Vec<_>>()
    };
    unsafe {
        MessageBoxW(
            fuze_worker_host::update_progress::OWNER.load(std::sync::atomic::Ordering::Acquire)
                as _,
            wide(text).as_ptr(),
            wide("符择 · Rust 更新").as_ptr(),
            if question {
                MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2
            } else {
                MB_OK | MB_ICONINFORMATION
            },
        ) == IDYES
    }
}
fn main() {
    #[cfg(windows)]
    if std::env::args().nth(1).as_deref() != Some("--verify-package") {
        fuze_worker_host::update_progress::init_locale();
    }
    #[cfg(windows)]
    if let Err(error) = if matches!(
        std::env::args().nth(1).as_deref(),
        Some("--update-directory") | Some("--update-directory-private")
    ) {
        fuze_worker_host::update_progress::run(run)
    } else {
        run()
    } {
        if std::env::args().nth(1).as_deref() == Some("--verify-package") {
            eprintln!("{error}");
            std::process::exit(1);
        }
        if error != "update-cancelled"
            && !fuze_worker_host::update_progress::cancelled()
            && !fuze_worker_host::update_progress::ERROR_SHOWN
                .load(std::sync::atomic::Ordering::Acquire)
        {
            if let Some(guidance) = fuze_worker_host::runtime_prerequisites::guidance(error) {
                message(guidance, false);
            } else if error == "install-close-preview-first" {
                let target_dir = std::env::args()
                    .nth(2)
                    .map(std::path::PathBuf::from)
                    .filter(|p| p.is_dir())
                    .or_else(|| {
                        std::env::current_exe()
                            .ok()
                            .and_then(|p| p.parent().map(std::path::PathBuf::from))
                            .and_then(|p| {
                                fuze_worker_host::managed_install::application_directory(&p)
                                    .ok()
                                    .or(Some(p))
                            })
                    });
                if message(
                    "FUZE 仍有进程正在运行，未能继续更新或启动。\n\n是否立即关闭安装目录内的 FUZE 进程？",
                    true,
                ) {
                    if let Some(dir) = target_dir {
                        match fuze_worker_host::in_place_update::close_fuze_processes(&dir) {
                            Ok(r) if r.closed() > 0 && r.failed == 0 => {
                                message(
                                    &format!(
                                        "已关闭 {} 个 FUZE 进程（优雅退出 {}，强制结束 {}）。请重新执行刚才的操作。",
                                        r.closed(),
                                        r.closed_graceful,
                                        r.closed_forced
                                    ),
                                    false,
                                );
                            }
                            Ok(r) if r.failed > 0 => {
                                message(
                                    &format!(
                                        "已关闭 {} 个 FUZE 进程，仍有 {} 个权限受限未能关闭。请手动退出托盘中的 FUZE 后重试。",
                                        r.closed(),
                                        r.failed
                                    ),
                                    false,
                                );
                            }
                            _ => {
                                message(
                                    "未找到可自动关闭的 FUZE 进程，请手动退出托盘中的 FUZE 后重试。",
                                    false,
                                );
                            }
                        }
                    }
                }
            } else if let Some(detail) = fuze_worker_host::in_place_update::recovery_detail() {
                message(
                    &format!("更新恢复未完成（{error}）。退出 FUZE 后重试。\n{detail}"),
                    false,
                );
            } else {
                message(&fuze_worker_host::update_progress::translated("操作未完成：{}\n请关闭 FUZE 后重试。若程序文件不完整，可重新下载安装包覆盖。", &[error.to_string()]),false);
            }
        }
        std::process::exit(1);
    }
    #[cfg(not(windows))]
    std::process::exit(1);
}
