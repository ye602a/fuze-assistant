//! One persistent child and one pipe thread. The caller must not run blocking calls on a UI loop.
#[cfg(windows)]
pub mod app_registration;
#[cfg(windows)]
pub mod augment_combos;
#[cfg(windows)]
pub mod augment_picks;
#[cfg(windows)]
pub mod cross_hero_routes;
#[cfg(windows)]
pub mod install_entries;
#[cfg(windows)]
pub mod local_setup;
#[cfg(windows)]
pub mod stage_reference;
#[cfg(windows)]
pub use fuze_capture::game_monitor_rect;
use fuze_contract::wire::{self, ActiveBackend, Reply, Request};
use std::{
    io::Write,
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    thread::{self, JoinHandle},
    time::Duration,
};
pub type Result<T> = std::result::Result<T, &'static str>;

fn worker_receive_error(error: std::sync::mpsc::RecvTimeoutError) -> &'static str {
    match error {
        std::sync::mpsc::RecvTimeoutError::Timeout => "worker-timeout",
        std::sync::mpsc::RecvTimeoutError::Disconnected => "worker-channel-closed",
    }
}

#[cfg(test)]
#[test]
fn disconnected_worker_is_not_reported_as_timeout() {
    let (sender, receiver) = std::sync::mpsc::channel::<()>();
    assert_eq!(
        worker_receive_error(
            receiver
                .recv_timeout(std::time::Duration::ZERO)
                .unwrap_err()
        ),
        "worker-timeout"
    );
    drop(sender);
    assert_eq!(
        worker_receive_error(
            receiver
                .recv_timeout(std::time::Duration::ZERO)
                .unwrap_err()
        ),
        "worker-channel-closed"
    );
}
#[cfg(windows)]
pub mod account_history;
#[cfg(windows)]
mod background_data;
#[cfg(windows)]
pub mod build_identity;
#[cfg(windows)]
pub mod cache_maintenance;
#[cfg(windows)]
mod catalog_session;
#[cfg(windows)]
pub mod champ_select;
#[cfg(windows)]
pub mod champion_assets;
#[cfg(windows)]
pub mod controller;
#[cfg(windows)]
pub mod data_update;
#[cfg(windows)]
pub mod desktop;
#[cfg(windows)]
pub mod enemy_tab_scanner;
#[cfg(windows)]
pub mod history_detail;
pub mod i18n;
#[cfg(windows)]
mod job;
#[cfg(windows)]
pub mod observation_names;
#[cfg(windows)]
pub mod tencent_data;
#[cfg(windows)]
pub use job::Job as ChildJob;
#[cfg(windows)]
pub mod capture_review;
#[cfg(windows)]
pub mod github_feedback;
#[cfg(windows)]
pub mod in_place_update;
#[cfg(windows)]
pub mod legacy_preferences;
#[cfg(windows)]
pub mod lifecycle_review;
#[cfg(windows)]
pub mod live_level;
#[cfg(windows)]
pub mod local_records;
#[cfg(windows)]
pub mod managed_install;
#[cfg(windows)]
mod overlay_art;
#[cfg(windows)]
pub mod overlay_frame;
#[cfg(windows)]
pub mod pipeline;
#[cfg(windows)]
mod post_game_history;
#[cfg(windows)]
pub mod preferences;
#[cfg(windows)]
pub mod private_update;
#[cfg(windows)]
pub mod recognition_log;
#[cfg(windows)]
pub mod record_export;
pub mod recovery;
mod retention;
#[cfg(windows)]
pub mod runtime_log;
#[cfg(windows)]
pub mod runtime_prerequisites;
#[cfg(windows)]
pub mod update_channel;
#[cfg(windows)]
pub mod update_credential;
#[cfg(windows)]
pub mod update_handoff;
#[cfg(windows)]
pub mod update_io;
#[cfg(windows)]
pub mod update_progress;
#[cfg(windows)]
pub mod update_resume;
#[cfg(windows)]
mod update_ui;
#[cfg(windows)]
pub mod update_validation;
#[cfg(windows)]
pub mod window_memory;
pub struct Worker {
    child: Child,
    send: Option<SyncSender<Request>>,
    receive: Receiver<Result<Reply>>,
    io: Option<JoinHandle<()>>,
    stopped: bool,
    #[cfg(windows)]
    job: Option<job::Job>,
    pub backend: ActiveBackend,
    pub fallback_count: u8,
}
impl Worker {
    #[cfg(windows)]
    pub(crate) fn usage(&self) -> Option<(u32, u64, u64)> {
        use std::os::windows::io::AsRawHandle;
        let (cpu, memory) = crate::resources::process(self.child.as_raw_handle())?;
        Some((self.child.id(), cpu, memory))
    }

    pub fn start(executable: &Path, args: &[String], timeout: Duration) -> Result<Self> {
        Self::start_with_catalog(executable, args, timeout, None)
    }
    pub fn start_with_catalog(
        executable: &Path,
        args: &[String],
        timeout: Duration,
        catalog: Option<std::sync::Arc<Vec<u8>>>,
    ) -> Result<Self> {
        if catalog
            .as_ref()
            .is_some_and(|b| b.is_empty() || b.len() > 2 * 1024 * 1024)
        {
            return Err("worker-catalog-limit");
        }
        let mut command = Command::new(executable);
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        #[cfg(windows)]
        let job = job::Job::new()?;
        let mut child = command.spawn().map_err(|_| "worker-start-failed")?;
        #[cfg(windows)]
        if let Err(error) = job.assign(&child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        let (send, jobs) = mpsc::sync_channel::<Request>(1);
        let (results, receive) = mpsc::channel();
        let io = thread::Builder::new()
            .name("fuze-ocr-pipe".into())
            .spawn(move || {
                // The worker cannot initialize its model until ownership is established.
                let startup = (|| -> std::io::Result<()> {
                    if let Some(bytes) = catalog {
                        input.write_all(b"FZH2")?;
                        input.write_all(&(bytes.len() as u32).to_le_bytes())?;
                        input.write_all(&bytes)?;
                    } else {
                        input.write_all(b"FZH1")?;
                    }
                    input.flush()
                })();
                if startup.is_err() {
                    let _ = results.send(Err("worker-start-gate"));
                    return;
                }
                let ready = wire::read_reply(&mut output).map_err(|_| "worker-handshake-failed");
                let valid = ready.is_ok();
                if results.send(ready).is_err() || !valid {
                    return;
                }
                while let Ok(job) = jobs.recv() {
                    let reply = job
                        .write(&mut input)
                        .map_err(|_| "worker-pipe-write")
                        .and_then(|_| {
                            wire::read_reply(&mut output).map_err(|e| match e.kind() {
                                std::io::ErrorKind::UnexpectedEof => "worker-pipe-eof",
                                std::io::ErrorKind::InvalidData => "worker-pipe-invalid-data",
                                _ => "worker-pipe-read",
                            })
                        });
                    let valid = reply.is_ok();
                    if results.send(reply).is_err() || !valid {
                        break;
                    }
                }
            })
            .map_err(|_| {
                let _ = child.kill();
                let _ = child.wait();
                "worker-thread-start"
            })?;
        let mut worker = Self {
            child,
            send: Some(send),
            receive,
            io: Some(io),
            stopped: false,
            #[cfg(windows)]
            job: Some(job),
            backend: ActiveBackend::Cpu,
            fallback_count: 0,
        };
        match worker.receive.recv_timeout(timeout) {
            Ok(Ok(Reply::Ready {
                schema: 1,
                backend,
                fallback_count,
            })) if fallback_count <= 1 => {
                worker.backend = backend;
                worker.fallback_count = fallback_count;
                Ok(worker)
            }
            _ => {
                worker.stop()?;
                Err("worker-not-ready")
            }
        }
    }
    /// Submit a single request to the async worker pipe without blocking on inference.
    pub fn submit(&mut self, request: Request) -> Result<wire::Identity> {
        request.atlas().map_err(|_| "worker-invalid-frame")?;
        if self.stopped {
            return Err("worker-stopped");
        }
        let id = request.id;
        let result = self
            .send
            .as_ref()
            .ok_or("worker-stopped")?
            .try_send(request)
            .map_err(|e| match e {
                mpsc::TrySendError::Full(_) => "worker-busy",
                mpsc::TrySendError::Disconnected(_) => "worker-channel-closed",
            });
        if result.is_err() {
            self.stop()?;
            return Err(result.unwrap_err());
        }
        Ok(id)
    }
    /// Non-blocking poll for a previously submitted request.
    pub fn try_poll(&mut self, expected: wire::Identity) -> Option<Result<Reply>> {
        if self.stopped {
            return Some(Err("worker-stopped"));
        }
        let raw = match self.receive.try_recv() {
            Ok(reply) => reply,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => Err("worker-channel-closed"),
        };
        let result = raw.and_then(|reply| {
            validate_worker_reply(&reply, expected)?;
            match &reply {
                Reply::Result {
                    backend,
                    fallback_count,
                    ..
                } => {
                    self.backend = *backend;
                    self.fallback_count = *fallback_count;
                    Ok(reply)
                }
                _ => Err("worker-invalid-result"),
            }
        });
        if result.is_err() {
            let _ = self.stop();
        }
        Some(result)
    }
    pub fn run(&mut self, request: Request, timeout: Duration) -> Result<Reply> {
        let id = self.submit(request)?;
        let result = (|| {
            let reply = self
                .receive
                .recv_timeout(timeout)
                .map_err(worker_receive_error)??;
            validate_worker_reply(&reply, id)?;
            match &reply {
                Reply::Result {
                    backend,
                    fallback_count,
                    ..
                } => {
                    self.backend = *backend;
                    self.fallback_count = *fallback_count;
                    Ok(reply)
                }
                _ => Err("worker-invalid-result"),
            }
        })();
        if result.is_err() {
            self.stop()?;
        }
        result
    }
    /// Kill only this owned child; wait before reporting stop or allowing a replacement.
    pub fn stop(&mut self) -> Result<()> {
        if self.stopped {
            return Ok(());
        }
        self.send.take();
        #[cfg(windows)]
        self.job.take(); // Also terminates any descendants if the owned worker ever creates them.
        if self
            .child
            .try_wait()
            .map_err(|_| "worker-reap-failed")?
            .is_none()
        {
            // A natural exit may race with kill; confirm with try_wait before declaring failure.
            if self.child.kill().is_err()
                && self
                    .child
                    .try_wait()
                    .map_err(|_| "worker-reap-failed")?
                    .is_none()
            {
                return Err("worker-stop-unconfirmed");
            }
        }
        self.child.wait().map_err(|_| "worker-reap-failed")?;
        if let Some(io) = self.io.take() {
            io.join().map_err(|_| "worker-io-failed")?;
        }
        self.stopped = true;
        Ok(())
    }
    pub fn stopped(&self) -> bool {
        self.stopped
    }
    #[cfg(windows)]
    pub fn verify_job_close(&mut self) -> Result<()> {
        use std::os::windows::io::AsRawHandle;
        self.job.take();
        let result = unsafe {
            windows_sys::Win32::System::Threading::WaitForSingleObject(
                self.child.as_raw_handle(),
                2000,
            )
        };
        self.stop()?;
        if result == 0 {
            Ok(())
        } else {
            Err("worker-job-close-failed")
        }
    }
}
fn validate_worker_reply(reply: &Reply, expected: fuze_contract::wire::Identity) -> Result<()> {
    match reply {
        Reply::Result { id, .. } | Reply::Failed { id, .. } if *id != expected => {
            Err("worker-result-id-mismatch")
        }
        Reply::Failed { cause, .. } => Err(cause.host_code()),
        Reply::Result {
            ocr_ms,
            fallback_count,
            ..
        } if !ocr_ms.is_finite() || *ocr_ms < 0. || *fallback_count > 1 => {
            Err("worker-invalid-result-fields")
        }
        Reply::Result { .. } => Ok(()),
        _ => Err("worker-unexpected-reply"),
    }
}

#[cfg(test)]
mod reply_diagnostic_tests {
    use super::*;
    use fuze_contract::wire::Identity;
    #[test]
    fn worker_failures_keep_their_actual_category() {
        let id = Identity {
            generation: 1,
            sequence: 2,
        };
        use fuze_contract::wire::{read_reply, write_reply, InferenceFailure as F};
        for cause in [F::Input, F::Execution, F::OutputShape, F::OutputValue] {
            let mut bytes = Vec::new();
            write_reply(&mut bytes, &Reply::Failed { id, cause }).unwrap();
            let reply = read_reply(&mut bytes.as_slice()).unwrap();
            assert_eq!(validate_worker_reply(&reply, id), Err(cause.host_code()));
        }
        let legacy: Reply =
            serde_json::from_str(r#"{"kind":"failed","id":{"generation":1,"sequence":2}}"#)
                .unwrap();
        assert_eq!(
            validate_worker_reply(&legacy, id),
            Err("worker-inference-failed")
        );
        assert_eq!(
            validate_worker_reply(
                &Reply::Failed {
                    id,
                    cause: Default::default()
                },
                id
            ),
            Err("worker-inference-failed")
        );
        let other = Identity {
            generation: 1,
            sequence: 3,
        };
        assert_eq!(
            validate_worker_reply(
                &Reply::Failed {
                    id: other,
                    cause: Default::default()
                },
                id
            ),
            Err("worker-result-id-mismatch")
        );
        let result = |ocr_ms, fallback_count| Reply::Result {
            id,
            slots: Default::default(),
            title_kind: Default::default(),
            title_reads: Default::default(),
            ocr_ms,
            backend: ActiveBackend::Cpu,
            fallback_count,
        };
        assert_eq!(validate_worker_reply(&result(1.0, 0), id), Ok(()));
        for reply in [result(f64::NAN, 0), result(-1.0, 0), result(1.0, 2)] {
            assert_eq!(
                validate_worker_reply(&reply, id),
                Err("worker-invalid-result-fields")
            );
        }
        let reply = Reply::Ready {
            schema: 1,
            backend: fuze_contract::wire::ActiveBackend::Cpu,
            fallback_count: 0,
        };
        assert_eq!(
            validate_worker_reply(&reply, id),
            Err("worker-unexpected-reply")
        );
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(windows)]
pub mod storage;

#[cfg(windows)]
pub mod recognition_sources;

#[cfg(windows)]
pub mod resources;

#[cfg(windows)]
pub mod host_config;
