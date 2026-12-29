#![cfg_attr(
    all(windows, not(test), not(feature = "dev-review")),
    windows_subsystem = "windows"
)]

mod art_cache;
mod bench_strip;
#[cfg(any(test, feature = "dev-review"))]
mod capture_review;
mod champ_crown;
mod champion_actions;
mod champion_art;
#[cfg_attr(
    not(any(test, feature = "dev-review")),
    allow(dead_code, reason = "Includes standalone champion review helpers")
)]
mod champion_bridge;
#[cfg(any(test, feature = "dev-review"))]
mod closure_review;
#[cfg(feature = "ui-audit")]
mod control_review;
#[cfg_attr(
    not(any(test, feature = "dev-review")),
    allow(dead_code, reason = "The recovery review shares the desktop runner")
)]
mod desktop_runner;
#[cfg(any(test, feature = "dev-review"))]
mod detail_review;
mod diagnostic_bridge;
#[cfg_attr(
    not(any(test, feature = "dev-review")),
    allow(dead_code, reason = "Includes rendering review helpers")
)]
mod direct;
mod feedback;
mod feedback_bridge;
#[cfg(any(test, feature = "dev-review"))]
mod feedback_review;
#[cfg(any(test, feature = "dev-review"))]
mod font_probe;
mod game_windows;
#[cfg_attr(
    not(any(test, feature = "dev-review")),
    allow(dead_code, reason = "Includes offline review setup and record access")
)]
mod host_bridge;
#[cfg(any(test, feature = "dev-review"))]
mod host_review;
#[cfg_attr(
    not(any(test, feature = "dev-review")),
    allow(dead_code, reason = "Host reviews inspect the shell binding")
)]
mod lifecycle;
mod maintenance_bridge;
#[cfg(any(test, feature = "dev-review"))]
mod maintenance_review;
#[cfg(any(test, feature = "dev-review"))]
mod manual_profile;
mod motion;
#[cfg(any(test, feature = "dev-review"))]
mod motion_review;
#[cfg_attr(
    not(any(test, feature = "dev-review")),
    allow(dead_code, reason = "Host reviews inspect the native menu and window")
)]
mod native_shell;
#[cfg(any(test, feature = "dev-review"))]
mod overlay_review;
mod public_art;
mod public_augment_art;
#[cfg_attr(
    not(any(test, feature = "dev-review")),
    allow(dead_code, reason = "Host review fixtures share the record bridge")
)]
mod record_bridge;
#[cfg(all(feature = "gpu", any(test, feature = "dev-review")))]
mod skia_surface_probe;
#[cfg(any(test, feature = "dev-review"))]
mod slint_probe;
mod stage_bridge;
mod stage_cards;
mod startup;
mod status_view;
mod telemetry;
mod unbound_bridge;
mod window_style;
slint::include_modules!();

fn show_launch_error(message: &str) {
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(
            std::ptr::null_mut(),
            wide(message).as_ptr(),
            wide("FUZE").as_ptr(),
            0x10,
        );
    }
}

fn launch_portable_direct(parent: &std::path::Path) -> Result<(), String> {
    use fuze_worker_host::{managed_install as install, runtime_prerequisites};
    if install::desktop_running() {
        return Err("install-close-preview-first".into());
    }
    let directory = install::application_directory(parent).map_err(|e| e.to_string())?;
    fuze_worker_host::in_place_update::recover_on_startup(&directory).map_err(|e| e.to_string())?;
    install::finalize_player_layout(&directory).map_err(|e| e.to_string())?;
    runtime_prerequisites::check_launch(&directory).map_err(|e| e.to_string())?;
    let config = directory.join("preview.json");
    if !config.is_file() {
        return Err("bundle-file-missing".into());
    }
    desktop_runner::run(&config, false, false, "none").map_err(|e| e.to_string())?;
    Ok(())
}

fn format_launch_error(parent: &std::path::Path, error: &str) -> String {
    if error == "install-close-preview-first" || error == "desktop-already-running" {
        return "FUZE 已在运行，请查看任务栏或系统托盘。".into();
    }
    if let Some(guidance) = fuze_worker_host::runtime_prerequisites::guidance(error) {
        let diag = fuze_worker_host::runtime_prerequisites::diagnose_failure(parent, error);
        return format!("{guidance}\n\n详情：{diag}\n[诊断代码: {error}]");
    }
    let detail = match error {
        "bundle-file-missing" => "缺少核心启动文件（preview.json / OCR 模型 / 运行库），请确认已完整解压整个压缩包，不要只复制单个 EXE。",
        "desktop-session-timeout" | "desktop-first-render" => "桌面渲染初始化超时，可能被显卡驱动或安全软件阻塞，请尝试关闭拦截后重试。",
        "desktop-software-failed" | "desktop-graphics-failed" => "界面渲染启动失败（GPU 与软件兼容模式均不可用），请检查显卡驱动状态。",
        "install-build" | "install-frontend" | "install-frontend-missing" => "程序目录缺少有效的 build.json 或主程序文件，请重新完整解压压缩包。",
        _ => "FUZE 启动失败。请确认已完整解压压缩包并查看下方诊断代码。",
    };
    let _ = parent;
    format!("{detail}\n\n[诊断代码: {error}]")
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => {
            // Launch directly in-process (avoiding a redundant outer FUZE.exe wrapper process).
            let executable = std::env::current_exe()?;
            let parent = executable.parent().ok_or("launch-directory")?;
            if let Err(error) = launch_portable_direct(parent) {
                show_launch_error(&format_launch_error(parent, &error));
                return Err(error.into());
            }
        }
        Some("--check-enemy-threats")
            if args.len() == 1 || (args.len() == 2 && args[1] == "--required") =>
        {
            let coverage = fuze_worker_host::enemy_tab_scanner::check_bundle(args.len() == 2)
                .map_err(|e| format!("enemy-check-{e:?}"))?;
            let result = match coverage {
                Some((heroes, singles, combos)) => serde_json::json!({
                    "ready": true, "heroes": heroes, "singles": singles,
                    "combos": combos, "game_access": false
                }),
                None => serde_json::json!({"skipped": true, "game_access": false}),
            };
            println!("{result}");
        }
        Some("--check-launch") if args.len() == 2 => {
            let dir = std::path::Path::new(&args[1]);
            let app_dir = fuze_worker_host::managed_install::application_directory(dir)?;
            fuze_worker_host::runtime_prerequisites::check_launch(&app_dir)?;
            let program = fuze_worker_host::managed_install::desktop_program(&app_dir)?;
            let config = app_dir.join("preview.json");
            if !config.is_file() {
                return Err("bundle-file-missing".into());
            }
            // Parse preview.json and verify all required runtime assets exist on disk
            // (mirrors the real double-click launch path instead of only checking file presence).
            let raw = std::fs::read_to_string(&config).map_err(|_| "bundle-config-unreadable")?;
            let cfg: serde_json::Value =
                serde_json::from_str(&raw).map_err(|_| "bundle-config-invalid")?;
            let check_rel = |key: &str, expect_dir: bool| -> Result<(), Box<dyn std::error::Error>> {
                let rel = cfg
                    .get(key)
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("bundle-config-missing-key")?;
                let p = app_dir.join(rel);
                if expect_dir {
                    if !p.is_dir() {
                        return Err(format!("bundle-missing:{key}").into());
                    }
                } else if !p.is_file() {
                    return Err(format!("bundle-missing:{key}").into());
                }
                Ok(())
            };
            check_rel("bundled_data", true)?;
            check_rel("worker", false)?;
            check_rel("ort", false)?;
            check_rel("model", false)?;
            check_rel("dictionary", false)?;
            println!(
                "{}",
                serde_json::json!({
                    "launch_preflight_ok": true,
                    "program": program.file_name().and_then(|s| s.to_str()).unwrap_or(""),
                    "game_access": false
                })
            );
        }
        #[cfg(any(test, feature = "dev-review"))]
        Some("--review-icons") if args.len()==3 => println!("{}",direct::review_icons(std::path::Path::new(&args[1]),std::path::Path::new(&args[2]))?),
        #[cfg(any(test, feature = "dev-review"))]
        Some("--review-close") if args.len()==3 => println!("{}",host_review::close_only(std::path::Path::new(&args[1]),std::path::Path::new(&args[2]))?),
        #[cfg(any(test, feature = "dev-review"))]
        Some("--review-feedback") if args.len()==2 => println!("{}",feedback_review::run(std::path::Path::new(&args[1]))?),
        #[cfg(any(test, feature = "dev-review"))]
        Some("--review-capture") => println!("{}",capture_review::run(&args[1..])?),
        #[cfg(any(test, feature = "dev-review"))]
        Some("--review-details") if (2..=3).contains(&args.len()) => println!("{}",detail_review::run(std::path::Path::new(&args[1]),args.get(2).map(|p| std::path::Path::new(p)))?),
        #[cfg(any(test, feature = "dev-review"))]
        Some("--review-motion") if args.len()==2 => println!("{}",motion_review::run(std::path::Path::new(&args[1]))?),
        #[cfg(feature = "ui-audit")]
        Some("--review-controls") if args.len()==2 => println!("{}",control_review::run(std::path::Path::new(&args[1]))?),
        Some("--desktop" | "--managed-desktop" | "--desktop-smoke" | "--managed-desktop-smoke") if args.len()==2 => {
            let smoke=args[0].ends_with("smoke");
            let report=desktop_runner::run(std::path::Path::new(&args[1]),smoke,args[0].starts_with("--managed"),"none")?;
            if smoke { println!("{report}"); }
        },
        Some("--render-session") => desktop_runner::child(&args[1..])?,
        #[cfg(any(test, feature = "dev-review"))]
        Some("--review-recovery") if args.len()==3 => println!("{}",desktop_runner::review(std::path::Path::new(&args[1]),std::path::Path::new(&args[2]))?),
        #[cfg(any(test, feature = "dev-review"))]
        Some("--review-host") if args.len() == 3 => println!("{}", host_review::run(std::path::Path::new(&args[1]), std::path::Path::new(&args[2]))?),
        #[cfg(any(test, feature = "dev-review"))]
        Some("--host-offline") if args.len() == 2 => {
            slint::BackendSelector::new().backend_name("winit".into()).renderer_name(if cfg!(feature="gpu") {"skia"} else {"software"}.into()).with_winit_window_attributes_hook(|a|a.with_active(false)).select()?;
            let ui = Workbench::new()?;
            slint_probe::connect(&ui);
            let binding = host_bridge::attach(&ui, host_bridge::offline_config(std::path::Path::new(&args[1])), true)?;
            let _lifecycle = lifecycle::attach(&ui,binding.session.clone(),true,true)?;
            let _maintenance = maintenance_bridge::attach(&ui,binding.session.clone(),true,None)?;
            ui.show()?;
            slint::run_event_loop_until_quit()?;
        }
        #[cfg(any(test, feature = "dev-review"))]
        Some("--manual-profile") if args.len()==3 => manual_profile::run(&args[1],std::path::Path::new(&args[2]))?,
        #[cfg(all(feature = "gpu", any(test, feature = "dev-review")))]
        Some("--review-skia-surface") if args.len()==3 => {
            println!("{}",skia_surface_probe::review(&args[1],std::path::Path::new(&args[2]))?);
        }
        #[cfg(any(test, feature = "dev-review"))]
        Some("--profile-fonts") if args.len() == 4 => {
            if !matches!(args[2].as_str(), "file" | "resident") {return Err("unknown font mode".into());}
            let font=font_probe::prepare(args[2]=="resident")?;
            let mut result=slint_probe::native_review(&args[1],std::path::Path::new(&args[3]))?;
            result["font_probe"]=font;
            std::fs::write(std::path::Path::new(&args[3]).join("font-profile.json"),serde_json::to_vec_pretty(&result)?)?;
            println!("{}",result);
        }
        #[cfg(any(test, feature = "dev-review"))]
        Some("--review-native") if args.len() == 3 => {
            println!("{}", slint_probe::native_review(&args[1], std::path::Path::new(&args[2]))?);
        }
        #[cfg(any(test, feature = "dev-review"))]
        Some("--review-direct") if args.len() == 2 => {
            let output = std::path::Path::new(&args[1]);
            std::fs::create_dir_all(output)?;
            println!("{}", direct::review(output)?);
        }
        #[cfg(any(test, feature = "dev-review"))]
        Some("--review") if args.len() == 2 => {
            let output = std::path::Path::new(&args[1]);
            std::fs::create_dir_all(output)?;
            let slint = slint_probe::review(output)?;
            let direct = direct::review(output)?;
            let report = serde_json::json!({
                "schema": 1, "game_access": false, "system_input": false,
                "slint": slint, "direct2d": direct,
                "acceptance": "prototype_only",
                "manual_pending": ["real_ime", "mixed_monitor_dpi", "rdp_reconnect", "exclusive_fullscreen", "slint_gpu"]
            });
            std::fs::write(output.join("report.json"), serde_json::to_vec_pretty(&report)?)?;
            println!("{}", report);
        }
        Some("--interactive") if args.len() <= 2 => {
            let renderer = args.get(1).map(String::as_str).unwrap_or(if cfg!(feature="gpu") {"skia"} else {"software"});
            if !matches!(renderer, "software" | "skia" | "skia-software") { return Err("unsupported renderer".into()); }
            if renderer != "software" && !cfg!(feature = "gpu") { return Err("build with --features gpu first".into()); }
            motion::configure(renderer == "skia");
            slint::BackendSelector::new().backend_name("winit".into()).renderer_name(renderer.into()).select()?;
            let ui = Workbench::new()?;
            startup::connect_workbench(&ui);
            ui.run()?;
        }
        Some("--overlay") if args.len() == 1 => direct::interactive()?,
        Some(flag)
            if flag.starts_with("--review")
                || matches!(
                    flag,
                    "--host-offline" | "--manual-profile" | "--profile-fonts"
                ) =>
        {
            return Err(format!("unsupported-cli-flag-for-build:{flag}").into());
        }
        #[cfg(any(test, feature = "dev-review"))]
        _ => println!("FUZE 开发入口：--review 输出目录（离线/隐藏自有窗口）；--desktop-smoke 配置文件（隔离启动检查）；--interactive [software|skia]（离线预览）；--desktop 配置文件（真实宿主，需空闲时主动运行）。阶段验收前不替换稳定版。"),
        #[cfg(not(any(test, feature = "dev-review")))]
        _ => println!("FUZE 启动入口：--desktop-smoke 配置文件（隔离启动检查）；--interactive [software|skia]（离线预览）；--desktop 配置文件（真实宿主，需空闲时主动运行）。"),
    }
    Ok(())
}
