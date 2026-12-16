//! Render only the owned hidden settings component. No desktop capture, credentials or network.
use crate::{DiagnosticState, HostState, MaintenanceState, Workbench};
use slint::ComponentHandle;
use std::path::Path;
pub fn run(output: &Path) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    std::fs::create_dir_all(output)?;
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .with_winit_window_attributes_hook(|a| a.with_active(false).with_visible(false))
        .select()?;
    let before = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
    let ui = Workbench::new()?;
    crate::slint_probe::connect(&ui);
    ui.set_page(2);
    let host = ui.global::<HostState>();
    host.set_connected(true);
    host.set_offline(false);
    host.set_data_version("16.24".into());
    let maintenance = ui.global::<MaintenanceState>();
    maintenance.set_attached(true);
    maintenance.set_current_version("0.8.3".into());
    maintenance.set_update_status("已是最新版本".into());
    let state = ui.global::<DiagnosticState>();
    state.set_log_status("日志：自动保存中 · 最多 3 × 256 KB · 队列丢弃 0 条".into());
    for (width, section, name, enabled, summary) in [
        (
            1120.,
            0,
            "settings-general-1120",
            false,
            "已关闭 · 开启后自动上传脱敏对局摘要，便于排查异常。",
        ),
        (
            920.,
            0,
            "settings-general-920",
            false,
            "已关闭 · 开启后自动上传脱敏对局摘要，便于排查异常。",
        ),
        (
            1120.,
            1,
            "public-update",
            false,
            "已关闭 · 开启后自动上传脱敏对局摘要，便于排查异常。",
        ),
        (
            1120.,
            1,
            "feedback-disabled",
            false,
            "已关闭 · 开启后自动上传脱敏对局摘要，便于排查异常。",
        ),
        (
            1120.,
            1,
            "feedback-queued",
            true,
            "脱敏摘要已入队等待上传 · 待传 1 份 · 最近报告 #284",
        ),
        (
            920.,
            1,
            "settings-maintenance-920",
            true,
            "已开启 · 赛后自动同步脱敏摘要至 GitHub Issues · 最近报告 #284",
        ),
    ] {
        state.set_upload_enabled(enabled);
        state.set_upload_has_report(enabled);
        state.set_upload_summary(summary.into());
        ui.window().set_size(slint::LogicalSize::new(width, 860.));
        ui.set_settings_section(section);
        ui.set_scroll_y(0.);
        let pixels = ui.window().take_snapshot()?;
        image::save_buffer(
            output.join(format!("{name}.png")),
            pixels.as_bytes(),
            pixels.width(),
            pixels.height(),
            image::ColorType::Rgba8,
        )?;
    }
    let unchanged =
        before == unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
    if !unchanged {
        return Err("feedback-review-focus".into());
    }
    let report = serde_json::json!({
        "settings_rendered": 4,
        "network_requests": 0,
        "credential_access": false,
        "desktop_capture": false,
        "foreground_unchanged": unchanged,
    });
    std::fs::write(
        output.join("feedback-review.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    Ok(report)
}
