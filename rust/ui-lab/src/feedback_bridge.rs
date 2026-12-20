//! Existing UI polling feeds a bounded background journal and optional auto-diagnostic upload;
//! manual export stays explicit.
use crate::{DiagnosticState, HostState, Workbench};
use fuze_worker_host::{
    desktop::{frontend::Session, Status},
    github_feedback::{Client, Report, Tracker, View},
    record_export, runtime_log,
};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::mpsc::{self, Receiver},
    thread::JoinHandle,
    time::Instant,
};

const ISSUES_URL: &str = "https://github.com/ye602a/fuze-assistant/issues";

struct AutoUpload {
    client: Option<Client>,
    tracker: Option<Tracker>,
    last: Option<View>,
    epoch: Instant,
    credential: Option<Receiver<Result<(), &'static str>>>,
    pending: Vec<Report>,
    finished: bool,
}

impl AutoUpload {
    fn new(ui: &Workbench, offline: bool) -> Self {
        let client = if offline { None } else { Client::start().ok() };
        ui.global::<DiagnosticState>().set_upload_summary(
            if offline {
                "隔离界面验证：不读取凭据，不上传。"
            } else if client.is_none() {
                "自动诊断服务未能启动；本地日志仍独立保存。"
            } else {
                "正在读取自动诊断状态…"
            }
            .into(),
        );
        Self {
            client,
            tracker: None,
            last: None,
            epoch: Instant::now(),
            credential: None,
            pending: Vec::new(),
            finished: false,
        }
    }

    fn poll(&mut self, ui: &Workbench, status: &Status) {
        let state = ui.global::<DiagnosticState>();
        if let Some(rx) = &self.credential {
            let result = match rx.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Disconnected) => Some(Err("credential-worker")),
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                self.credential = None;
                state.set_upload_busy(false);
                state.set_upload_notice(
                    match result {
                        Ok(()) => "上传令牌已保存，正在验证 GitHub 授权…",
                        Err("credential-cancelled") => "已取消，现有上传令牌保持不变。",
                        _ => "上传令牌未能保存，请重试。",
                    }
                    .into(),
                );
                if result.is_ok() {
                    if let Some(c) = &self.client {
                        let _ = c.retry();
                    }
                }
            }
        }
        let Some(client) = &self.client else {
            return;
        };
        let view = client.view();
        let needs_token = matches!(
            view.authorization,
            "credential-unavailable"
                | "credential-format"
                | "feedback-auth"
                | "feedback-permission"
        ) || matches!(
            view.status,
            "credential-unavailable"
                | "credential-format"
                | "feedback-auth"
                | "feedback-permission"
        );
        state.set_upload_busy(self.credential.is_some() || view.authorization == "checking");
        if self.last.as_ref() != Some(&view) {
            state.set_upload_enabled(view.enabled);
            state.set_upload_needs_token(needs_token);
            state.set_upload_has_report(view.issue.is_some());
            let issue_suffix = view
                .issue
                .map(|n| format!(" · 最近报告 #{n}"))
                .unwrap_or_default();
            let pending_suffix = if view.pending > 0 {
                format!(" · 待传 {} 份", view.pending)
            } else {
                String::new()
            };
            let summary = if !view.enabled {
                format!("已关闭 · 开启后自动上传脱敏对局摘要，便于排查异常{issue_suffix}")
            } else if needs_token {
                match view.authorization {
                    "feedback-permission" => {
                        "令牌缺少 Issues 读写权限 · 请点击右侧「配置令牌」重新填入".into()
                    }
                    "feedback-auth" => "上传令牌已失效 · 请点击右侧「配置令牌」更新".into(),
                    _ => "需配置令牌 · 点击右侧「配置令牌」填入 GitHub Issues 令牌".into(),
                }
            } else {
                let lead = match view.status {
                    "uploading" => "正在后台上传脱敏摘要",
                    "queued" => "脱敏摘要已入队等待上传",
                    "feedback-rate-limit" => "GitHub 暂时限流，摘要保留稍后重试",
                    "feedback-network" | "feedback-response" | "feedback-not-sent" => {
                        "GitHub 暂不可达，摘要保留稍后重试"
                    }
                    _ if self.tracker.as_ref().is_some_and(Tracker::recording) => {
                        "已开启 · 正在记录本局，赛后自动同步至 GitHub Issues"
                    }
                    _ => "已开启 · 赛后自动同步脱敏摘要至 GitHub Issues",
                };
                format!("{lead}{pending_suffix}{issue_suffix}")
            };
            state.set_upload_summary(summary.into());
            self.last = Some(view.clone());
        }
        if view.enabled && view.ready {
            if self.tracker.is_none() {
                match Tracker::new() {
                    Ok(tracker) => self.tracker = Some(tracker),
                    Err(_) => {
                        state.set_upload_notice(
                            "报告标识初始化失败，已暂停自动上传；本地日志仍保留。".into(),
                        );
                        let _ = client.enable(false);
                        return;
                    }
                }
            }
            if let Some(tracker) = &mut self.tracker {
                if let Some(report) = tracker.observe(
                    runtime_log::Snapshot::from_status(status),
                    self.epoch.elapsed().as_millis() as u64,
                ) {
                    self.pending.push(report);
                }
            }
            while !self.pending.is_empty() {
                if client.submit(self.pending[0].clone()).is_err() {
                    break;
                }
                self.pending.remove(0);
            }
            if self.pending.len() > 4 {
                self.pending.truncate(4);
            }
        } else {
            self.tracker = None;
            self.pending.clear();
        }
    }

    fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        if let Some(client) = &mut self.client {
            if let Some(report) = self.tracker.as_mut().and_then(Tracker::finish) {
                self.pending.push(report);
            }
            client.finish(std::mem::take(&mut self.pending));
        }
    }
}

pub struct Binding {
    recorder: crate::feedback::Recorder,
    pending: Option<(Receiver<Result<(), &'static str>>, JoinHandle<()>)>,
    session: Rc<Session>,
    journal: Option<runtime_log::Journal>,
    upload: AutoUpload,
    log_status: (u8, u64),
}
impl Binding {
    pub fn poll(&mut self, ui: &Workbench, status: &Status, offline: bool) {
        let state = ui.global::<DiagnosticState>();
        if let Some(journal) = &mut self.journal {
            journal.observe(status);
        }
        self.upload.poll(ui, status);
        let marker = self
            .journal
            .as_ref()
            .map(|j| (j.status(), j.dropped()))
            .unwrap_or((if offline { 4 } else { 5 }, 0));
        if self.log_status != marker {
            self.log_status = marker;
            let hint = match marker.0 {
                0 => "日志：正在准备本地文件。".to_owned(),
                1 => format!(
                    "日志：自动保存中 · 最多 3 × 256 KB · 队列丢弃 {} 条",
                    marker.1
                ),
                3 => "日志未写入：另一助手实例正在使用日志文件。".into(),
                4 => "日志：隔离验证不写入个人目录。".into(),
                5 => "日志不可用：未取得本地数据目录。可重试日志。".into(),
                _ => "日志写入失败：请检查本地目录权限或剩余空间，再点重试日志。".into(),
            };
            state.set_log_status(hint.into());
            state.set_log_retry(!offline && self.journal.as_ref().is_none_or(|j| j.status() >= 2));
        }
        if self.recorder.observe(status, offline) {
            state.set_summary(self.recorder.summary().into());
            state.set_rows(ModelRc::new(VecModel::from(
                self.recorder
                    .rows()
                    .into_iter()
                    .map(Into::into)
                    .collect::<Vec<_>>(),
            )));
        }
        let result = self
            .pending
            .as_ref()
            .and_then(|(rx, _)| match rx.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Disconnected) => Some(Err("export-worker")),
                Err(mpsc::TryRecvError::Empty) => None,
            });
        if let Some(result) = result {
            if let Some((_, worker)) = self.pending.take() {
                let _ = worker.join();
            }
            self.session.end_maintenance();
            state.set_busy(false);
            notice(ui, result);
        }
    }
    pub fn finish(&mut self) {
        self.upload.finish();
        if let Some(journal) = &mut self.journal {
            journal.stop();
        }
    }
}
impl Drop for Binding {
    fn drop(&mut self) {
        self.finish();
        if let Some((_, worker)) = self.pending.take() {
            let _ = worker.join();
            self.session.end_maintenance();
        }
    }
}
fn open_url(hwnd: windows_sys::Win32::Foundation::HWND, url: &str) -> Result<(), &'static str> {
    let verb: Vec<u16> = "open\0".encode_utf16().collect();
    let target: Vec<u16> = url.encode_utf16().chain(Some(0)).collect();
    let code = unsafe {
        windows_sys::Win32::UI::Shell::ShellExecuteW(
            hwnd,
            verb.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
        )
    };
    if code as isize <= 32 {
        Err("issues-open")
    } else {
        Ok(())
    }
}
fn notice(ui: &Workbench, result: Result<(), &'static str>) {
    ui.global::<HostState>().set_notice(
        match result {
            Ok(()) => "脱敏反馈已保存到你选择的位置；没有自动上传。",
            Err("export-cancelled") => "已取消导出，没有写入文件。",
            Err("frontend-pause-required") => "请先暂停识别，再导出本次运行反馈。",
            Err("frontend-busy") => "当前操作尚未结束，请稍候再导出。",
            Err("export-create-new") => "该位置无法新建文件，可能已存在同名文件；请换一个文件名。",
            Err("export-dialog") => "保存窗口未能打开；没有写入文件，请稍后重试。",
            Err("export-path") => "请选择可写的本地文件夹，使用 .json 文件名。",
            Err("frontend-offline-operation") => "隔离验证不会打开外部窗口或系统目录。",
            Err("export-log-partial") => {
                "反馈已保存，但持久化日志有缺失或损坏，文件已注明；可检查日志状态后再导出。"
            }
            Err("log-open") => "日志目录未能打开；可以使用包内反馈脚本导出已有日志。",
            Err("captures-open") => "截图目录未能打开，请检查本地数据目录权限。",
            Err("issues-open") => "无法打开反馈网页，请手动访问 GitHub 仓库 Issues 页面。",
            Err("log-busy" | "log-unavailable") => {
                "持久化日志暂不可读取；请检查日志状态后重试，已有日志保留。"
            }
            _ => "反馈未能保存；现有文件未被覆盖，可换一个本地目录重试。",
        }
        .into(),
    );
}
pub fn attach(
    ui: &Workbench,
    session: Rc<Session>,
    diagnostics: Rc<RefCell<crate::diagnostic_bridge::Binding>>,
    offline: bool,
) -> Rc<RefCell<Binding>> {
    let upload = AutoUpload::new(ui, offline);
    let binding = Rc::new(RefCell::new(Binding {
        recorder: Default::default(),
        pending: None,
        session: session.clone(),
        journal: if offline {
            None
        } else {
            runtime_log::root().ok().map(runtime_log::Journal::start)
        },
        upload,
        log_status: (u8::MAX, 0),
    }));
    let model = binding.clone();
    let weak = ui.as_weak();
    ui.global::<DiagnosticState>().on_action(move |action| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if offline {
            notice(&ui, Err("frontend-offline-operation"));
            return;
        }
        if action == "open-issues" {
            let result = crate::lifecycle::hwnd(ui.window())
                .ok_or("issues-open")
                .and_then(|hwnd| open_url(hwnd, ISSUES_URL));
            if let Err(e) = result {
                notice(&ui, Err(e));
            } else {
                ui.global::<HostState>()
                    .set_notice("已在浏览器打开 GitHub 反馈页面。".into());
            }
            return;
        }
        if action == "upload-toggle" {
            let b = model.borrow();
            if b.upload.credential.is_some() {
                return;
            }
            if let Some(client) = &b.upload.client {
                let next = !client.view().enabled;
                if client.enable(next).is_err() {
                    ui.global::<DiagnosticState>()
                        .set_upload_notice("自动诊断开关更新失败，请稍后重试。".into());
                } else {
                    ui.global::<DiagnosticState>().set_upload_notice("".into());
                }
            }
            return;
        }
        if action == "upload-configure" {
            let mut b = model.borrow_mut();
            if b.upload.credential.is_some() {
                return;
            }
            let (tx, rx) = mpsc::channel();
            match std::thread::Builder::new()
                .name("fuze-feedback-credential".into())
                .spawn(move || {
                    let _ = tx.send(fuze_worker_host::github_feedback::configure_credential());
                }) {
                Ok(_) => {
                    b.upload.credential = Some(rx);
                    ui.global::<DiagnosticState>().set_upload_busy(true);
                    ui.global::<DiagnosticState>().set_upload_notice("".into());
                }
                Err(_) => {
                    ui.global::<DiagnosticState>()
                        .set_upload_notice("无法打开凭据输入窗口，请稍后重试。".into());
                }
            }
            return;
        }
        if action == "upload-open" {
            let issue = model
                .borrow()
                .upload
                .client
                .as_ref()
                .and_then(|c| c.view().issue);
            let result = issue.ok_or("issues-open").and_then(|n| {
                let hwnd = crate::lifecycle::hwnd(ui.window()).ok_or("issues-open")?;
                open_url(hwnd, &format!("{ISSUES_URL}/{n}"))
            });
            if let Err(e) = result {
                notice(&ui, Err(e));
            } else {
                ui.global::<HostState>()
                    .set_notice("已在浏览器打开最近一份自动诊断报告。".into());
            }
            return;
        }
        if action == "open-captures" {
            let result = (|| {
                let path =
                    fuze_worker_host::recognition_log::root().map_err(|_| "captures-open")?;
                let _ = std::fs::create_dir_all(&path);
                if !path.is_dir() {
                    return Err("captures-open");
                }
                let hwnd = crate::lifecycle::hwnd(ui.window()).ok_or("captures-open")?;
                let verb: Vec<u16> = "open\0".encode_utf16().collect();
                use std::os::windows::ffi::OsStrExt;
                let target: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
                let code = unsafe {
                    windows_sys::Win32::UI::Shell::ShellExecuteW(
                        hwnd,
                        verb.as_ptr(),
                        target.as_ptr(),
                        std::ptr::null(),
                        std::ptr::null(),
                        1,
                    )
                };
                if code as isize <= 32 {
                    Err("captures-open")
                } else {
                    Ok(())
                }
            })();
            if let Err(e) = result {
                notice(&ui, Err(e));
            } else {
                ui.global::<HostState>().set_notice(
                    "已打开本地识别截图目录（自动异常截图与 Ctrl+Shift+F10 手动截图均存放在此）。"
                        .into(),
                );
            }
            return;
        }
        if action == "open-logs" {
            let result = (|| {
                let path = runtime_log::root().map_err(|_| "log-open")?;
                if !path.is_dir() {
                    return Err("log-open");
                }
                let hwnd = crate::lifecycle::hwnd(ui.window()).ok_or("log-open")?;
                let verb: Vec<u16> = "open\0".encode_utf16().collect();
                use std::os::windows::ffi::OsStrExt;
                let target: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
                let code = unsafe {
                    windows_sys::Win32::UI::Shell::ShellExecuteW(
                        hwnd,
                        verb.as_ptr(),
                        target.as_ptr(),
                        std::ptr::null(),
                        std::ptr::null(),
                        1,
                    )
                };
                if code as isize <= 32 {
                    Err("log-open")
                } else {
                    Ok(())
                }
            })();
            if let Err(e) = result {
                notice(&ui, Err(e));
            } else {
                ui.global::<HostState>()
                    .set_notice("已请求打开日志目录；反馈时请发送导出的脱敏 JSON。".into());
            }
            return;
        }
        if action == "retry-log" {
            let mut binding = model.borrow_mut();
            if binding.journal.as_ref().is_none_or(|j| j.status() >= 2) {
                binding.journal = runtime_log::root().ok().map(runtime_log::Journal::start);
                ui.global::<HostState>()
                    .set_notice("正在重试本地日志；结果以日志状态为准。".into());
            }
            return;
        }
        if action != "export" {
            return;
        }
        if let Err(error) = session.begin_maintenance() {
            notice(&ui, Err(error));
            return;
        }
        ui.global::<DiagnosticState>().set_busy(true);
        let result = (|| {
            let claim = diagnostics.borrow().feedback();
            let bytes = model.borrow().recorder.encode(claim)?;
            let hwnd = crate::lifecycle::hwnd(ui.window()).ok_or("export-dialog")?;
            // No RefCell borrow is held while the owned native dialog runs its message loop.
            let path =
                unsafe { record_export::choose_feedback(hwnd) }?.ok_or("export-cancelled")?;
            let log = model
                .borrow()
                .journal
                .as_ref()
                .and_then(|journal| journal.export().ok());
            let log_root = runtime_log::root().ok();
            let (tx, rx) = mpsc::channel();
            let worker = std::thread::Builder::new()
                .name("fuze-feedback".into())
                .spawn(move || {
                    let result = (|| {
                        let logs = if let Some(rx) = log {
                            rx.recv_timeout(std::time::Duration::from_secs(5))
                                .unwrap_or(Err("log-unavailable"))
                        } else {
                            log_root
                                .as_ref()
                                .ok_or("log-unavailable")
                                .and_then(|root| runtime_log::read(root))
                        };
                        let mut report: serde_json::Value =
                            serde_json::from_slice(&bytes).map_err(|_| "export-encode")?;
                        report["persistentLog"] = logs.unwrap_or_else(
                            |_| serde_json::json!({"status":"unavailable","records":[]}),
                        );
                        let bytes =
                            serde_json::to_vec_pretty(&report).map_err(|_| "export-encode")?;
                        record_export::save(record_export::Request { path, bytes })?;
                        if report["persistentLog"]["status"] == "ok" {
                            Ok(())
                        } else {
                            Err("export-log-partial")
                        }
                    })();
                    let _ = tx.send(result);
                })
                .map_err(|_| "export-worker")?;
            model.borrow_mut().pending = Some((rx, worker));
            Ok(())
        })();
        if let Err(error) = result {
            session.end_maintenance();
            ui.global::<DiagnosticState>().set_busy(false);
            notice(&ui, Err(error));
        } else {
            ui.global::<HostState>()
                .set_notice("正在保存脱敏反馈…".into());
        }
    });
    binding
}
