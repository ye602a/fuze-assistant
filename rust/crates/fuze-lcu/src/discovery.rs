//! Explicit opt-in native discovery; never invoked by offline prototypes or tests.
//! Process metadata, adjacent lockfile, then PID-scoped WMI command arguments. No dumps, memory reads or shell.
use crate::{
    process_watch::{Handle, Watch},
    reconnect::{Reconnect, State},
    transport::ReadOnlyClient,
    wipe, Credentials, Error, Result,
};
use std::{
    fs::File,
    io::Read,
    mem::{size_of, zeroed},
    path::PathBuf,
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::*,
    System::{Diagnostics::ToolHelp::*, Threading::*},
};
struct Secret(Vec<u8>);
impl Drop for Secret {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}
struct Candidate {
    process: Watch,
    pid: u32,
    credentials: Credentials,
    root: PathBuf,
}
/// Explicit user-requested history IO only; checks the discovered process identity.
pub struct HistorySession {
    process: Watch,
    pid: u32,
    client: ReadOnlyClient,
}
impl HistorySession {
    pub fn open(manual: Option<&std::path::Path>) -> crate::history::Result<Self> {
        let c = discover(manual)
            .map_err(|_| "history-discovery-failed")?
            .ok_or("history-client-unavailable")?;
        if !c.alive() {
            return Err("history-client-unavailable");
        }
        let client = ReadOnlyClient::new(c.credentials).map_err(|_| "history-connect-failed")?;
        Ok(Self {
            process: c.process,
            pid: c.pid,
            client,
        })
    }
    /// Called only after a player's explicit item-set button, never from the monitor.
    pub fn install_item_sets(
        &self,
        champion: u32,
        sets: &[serde_json::Value],
    ) -> crate::history::Result<()> {
        if !self.process.alive() {
            return Err("item-sets-client-unavailable");
        }
        self.client.install_item_sets(self.pid, champion, sets)
    }
    pub fn owner(&self) -> crate::history::Result<crate::history::Owner> {
        if !self.process.alive() {
            return Err("history-client-unavailable");
        }
        self.client.history_owner(self.pid)
    }
    pub fn rows(
        &self,
        owner: &crate::history::Owner,
    ) -> crate::history::Result<Vec<crate::history::Match>> {
        self.rows_page(owner, 0)
    }
    pub fn sgp_rows(
        &self,
        owner: &crate::history::Owner,
        start: u32,
    ) -> crate::history::Result<Vec<crate::history::Match>> {
        if !self.process.alive() {
            return Err("history-client-unavailable");
        }
        let result = self.client.history_sgp(self.pid, owner, start);
        if !self.process.alive() {
            return Err("history-client-unavailable");
        }
        result
    }
    pub fn rows_page(
        &self,
        owner: &crate::history::Owner,
        start: u32,
    ) -> crate::history::Result<Vec<crate::history::Match>> {
        // The host brackets this request with owner()/phase verification.
        // Parsing independently rejects any participant belonging to a different owner.
        if !self.process.alive() {
            return Err("history-client-unavailable");
        }
        let result = self.client.history_rows(self.pid, owner, start);
        if !self.process.alive() {
            return Err("history-client-unavailable");
        }
        result
    }
}
impl Candidate {
    fn alive(&self) -> bool {
        self.process.alive()
    }
}
fn discover_sources() -> Result<Option<Candidate>> {
    match discover_lockfile() {
        Ok(Some(c)) => Ok(Some(c)),
        Err(Error::AmbiguousClient) => Err(Error::AmbiguousClient),
        previous => match discover_command() {
            Ok(None) => previous,
            other => other,
        },
    }
}
fn discover(manual: Option<&std::path::Path>) -> Result<Option<Candidate>> {
    let automatic = discover_sources();
    with_directory_fallback(automatic, manual, |root| {
        let observed = crate::process_watch::observations(true)?;
        let Some(found) = crate::directory_auth::discover(root, &observed)? else {
            return Ok(None);
        };
        let pid = found.observation.pid;
        let process = Watch::from_observation(found.observation);
        if !process.alive() {
            return Err(Error::Discovery);
        }
        Ok(Some(Candidate {
            process,
            pid,
            credentials: found.credentials,
            root: found.root,
        }))
    })
}
pub(crate) fn with_directory_fallback<T>(
    automatic: Result<Option<T>>,
    manual: Option<&std::path::Path>,
    read: impl FnOnce(&std::path::Path) -> Result<Option<T>>,
) -> Result<Option<T>> {
    match automatic {
        Ok(Some(c)) => Ok(Some(c)),
        Err(Error::AmbiguousClient) => Err(Error::AmbiguousClient),
        other => {
            if let Some(root) = manual {
                read(root)
            } else {
                other
            }
        }
    }
}
fn process_image_path(process: HANDLE) -> Option<PathBuf> {
    let mut path = [0u16; 1024];
    let mut length = path.len() as u32;
    unsafe {
        if QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut length) != 0 {
            return Some(PathBuf::from(String::from_utf16_lossy(
                &path[..length as usize],
            )));
        }
        if GetLastError() != ERROR_INSUFFICIENT_BUFFER {
            return None;
        }
        let mut path = vec![0u16; 32768];
        length = path.len() as u32;
        (QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut length) != 0)
            .then(|| PathBuf::from(String::from_utf16_lossy(&path[..length as usize])))
    }
}

fn discover_command() -> Result<Option<Candidate>> {
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(Error::Discovery);
        }
        let snapshot = Handle(snapshot);
        let mut row: PROCESSENTRY32W = zeroed();
        row.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snapshot.0, &mut row) == 0 {
            return Err(Error::Discovery);
        }
        let mut found = None;
        let mut denied = false;
        loop {
            let end = row
                .szExeFile
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(row.szExeFile.len());
            if String::from_utf16_lossy(&row.szExeFile[..end])
                .eq_ignore_ascii_case("LeagueClientUx.exe")
            {
                let p = OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    0,
                    row.th32ProcessID,
                );
                if p.is_null() {
                    denied = true;
                } else {
                    let process = Handle(p);
                    let image = process_image_path(p);
                    if image.is_none() {
                        denied = true;
                    }
                    if let Some(image) = image {
                        if !image.file_name().is_some_and(|s| {
                            s.to_string_lossy()
                                .eq_ignore_ascii_case("LeagueClientUx.exe")
                        }) {
                            return Err(Error::Discovery);
                        }
                        let root = image.parent().ok_or(Error::Discovery)?.to_path_buf();
                        if !root.join("LeagueClient.exe").is_file() {
                            return Err(Error::Discovery);
                        }
                        // Tencent may hide WMI command arguments and omit lockfile.
                        // Read only this live UX process's startup log as the last fallback.
                        let credentials = crate::command_line::credentials(row.th32ProcessID)
                            .or_else(|_| {
                                crate::client_log::credentials(
                                    &root,
                                    row.th32ProcessID,
                                    crate::process_watch::started(p),
                                )
                            });
                        match credentials {
                            Ok(credentials) => {
                                let candidate = Candidate {
                                    process: Watch::Retained(process),
                                    pid: row.th32ProcessID,
                                    credentials,
                                    root,
                                };
                                if candidate.alive() {
                                    if found.is_some() {
                                        return Err(Error::AmbiguousClient);
                                    }
                                    found = Some(candidate);
                                }
                            }
                            Err(_) => denied = true,
                        }
                    }
                }
            }
            if Process32NextW(snapshot.0, &mut row) == 0 {
                if GetLastError() != ERROR_NO_MORE_FILES {
                    return Err(Error::Discovery);
                }
                break;
            }
        }
        if denied {
            return Err(Error::Discovery);
        }
        Ok(found)
    }
}
fn discover_lockfile() -> Result<Option<Candidate>> {
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(Error::Discovery);
        }
        let snapshot = Handle(snapshot);
        let mut row: PROCESSENTRY32W = zeroed();
        row.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snapshot.0, &mut row) == 0 {
            return Err(Error::Discovery);
        }
        let mut found = None;
        let mut denied = false;
        loop {
            let end = row
                .szExeFile
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(row.szExeFile.len());
            if String::from_utf16_lossy(&row.szExeFile[..end])
                .eq_ignore_ascii_case("LeagueClient.exe")
            {
                let process = OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    0,
                    row.th32ProcessID,
                );
                if process.is_null() {
                    denied = true;
                } else {
                    let process = Handle(process);
                    let image = process_image_path(process.0);
                    if image.is_none() {
                        denied = true;
                    }
                    if let Some(image) = image {
                        if image.file_name().is_some_and(|n| {
                            n.to_string_lossy().eq_ignore_ascii_case("LeagueClient.exe")
                        }) {
                            let lock = image.with_file_name("lockfile");
                            let credentials = (|| {
                                // Reserve the complete bounded read up front: reallocating a
                                // partially read secret would leave an unwiped old allocation.
                                let mut secret = Secret(Vec::with_capacity(1025));
                                File::open(lock)
                                    .map_err(|_| Error::Discovery)?
                                    .take(1025)
                                    .read_to_end(&mut secret.0)
                                    .map_err(|_| Error::Discovery)?;
                                let text =
                                    std::str::from_utf8(&secret.0).map_err(|_| Error::AuthInput)?;
                                Credentials::from_lockfile(text, row.th32ProcessID)
                            })();
                            match credentials {
                                Ok(credentials) => {
                                    let candidate = Candidate {
                                        process: Watch::Retained(process),
                                        pid: row.th32ProcessID,
                                        credentials,
                                        root: image.parent().ok_or(Error::Discovery)?.to_path_buf(),
                                    };
                                    if candidate.alive() {
                                        if found.is_some() {
                                            return Err(Error::AmbiguousClient);
                                        }
                                        found = Some(candidate);
                                    }
                                }
                                Err(_) => denied = true,
                            }
                        }
                    }
                }
            }
            if Process32NextW(snapshot.0, &mut row) == 0 {
                if GetLastError() != ERROR_NO_MORE_FILES {
                    return Err(Error::Discovery);
                }
                break;
            }
        }
        // Do not guess one client when another matching process could not be inspected.
        if denied {
            return Err(Error::Discovery);
        }
        Ok(found)
    }
}
struct Connected {
    ux_pid: Option<u32>,
    socket: Option<crate::websocket::Socket>,
    socket_retry: u64,
    process: Watch,
    pid: u32,
    client: ReadOnlyClient,
    locale: LocaleCache,
    root: PathBuf,
}
#[derive(Default)]
struct LocaleCache {
    value: Option<crate::locale::Locale>,
    refresh_at: u64,
}

impl LocaleCache {
    fn invalidate(&mut self) {
        *self = Self::default();
    }

    fn refresh(
        &mut self,
        now: u64,
        polling: bool,
        read: impl FnOnce() -> Option<crate::locale::Locale>,
    ) {
        if now >= self.refresh_at && (self.value.is_none() || polling) {
            self.value = read();
            self.refresh_at = now.saturating_add(if self.value.is_some() { 30_000 } else { 5_000 });
        }
    }
}
/// Own this on a dedicated control/IO thread. `poll` is synchronous, bounded per WinHTTP
/// operation, not hard-cancellable. Caller schedules `wake_at`; no UI/OCR thread invocation.
pub struct AutoClient {
    manual: Option<PathBuf>,
    dirty: bool,
    dirty_full: bool,
    dirty_champ_select: bool,
    last_read: u64,
    last_full_read: u64,
    verified_at: Option<Instant>,
    connection: Option<Connected>,
    retry: Reconnect,
    epoch: Instant,
    context: Option<crate::context::Context>,
}
impl Default for AutoClient {
    fn default() -> Self {
        Self {
            manual: None,
            dirty: false,
            dirty_full: false,
            dirty_champ_select: false,
            last_read: 0,
            last_full_read: 0,
            verified_at: None,
            connection: None,
            retry: Reconnect::default(),
            epoch: Instant::now(),
            context: None,
        }
    }
}
impl AutoClient {
    /// Called at most once per verified game/reconnect by the monitor, outside OCR/UI work.
    pub fn journal_owner(&self) -> crate::history::Result<(crate::history::Owner, u64)> {
        let c = self
            .connection
            .as_ref()
            .ok_or("journal-client-unavailable")?;
        if !c.process.alive() {
            return Err("journal-client-unavailable");
        }
        let result = c.client.journal_owner(c.pid)?;
        if !c.process.alive() || self.context.and_then(|c| c.observed_game_id()) != Some(result.1) {
            return Err("journal-context-changed");
        }
        Ok(result)
    }
    /// Read-only confirmation after a swap POST was already accepted by LCU:
    /// checks whether ownership landed or the target left the bench without sending another POST.
    pub fn check_bench_grab(&self, game: u64, hero: u32) -> Result<crate::bench::Attempt> {
        let c = self.connection.as_ref().ok_or(Error::Discovery)?;
        if !c.process.alive() {
            return Err(Error::Discovery);
        }
        let phase = c.client.phase(c.pid)?;
        if phase == fuze_runtime::session::Phase::Disconnected {
            return Ok(crate::bench::Attempt::Retry);
        }
        if phase != fuze_runtime::session::Phase::ChampSelect {
            return Ok(crate::bench::Attempt::Stop);
        }
        let (current_game, own, lobby) = c.client.current_bench(c.pid)?;
        if current_game == 0 {
            return Ok(crate::bench::Attempt::Retry);
        }
        if current_game != game {
            return Ok(crate::bench::Attempt::Stop);
        }
        if own == Some(hero) {
            return Ok(crate::bench::Attempt::Acquired);
        }
        match lobby {
            Some(l) if l.offers(game, hero) => Ok(crate::bench::Attempt::Retry),
            Some(_) => Ok(crate::bench::Attempt::Stop),
            None => Ok(crate::bench::Attempt::Retry),
        }
    }
    /// Run on the existing LCU worker. Re-read the phase and bench before each POST to the verified lobby.
    pub fn grab_bench(
        &self,
        game: u64,
        hero: u32,
        active: &std::sync::atomic::AtomicBool,
    ) -> Result<crate::bench::Attempt> {
        let c = self.connection.as_ref().ok_or(Error::Discovery)?;
        if !c.process.alive() {
            return Err(Error::Discovery);
        }
        let phase = c.client.phase(c.pid)?;
        if phase == fuze_runtime::session::Phase::Disconnected {
            return Ok(crate::bench::Attempt::Retry);
        }
        if phase != fuze_runtime::session::Phase::ChampSelect {
            return Ok(crate::bench::Attempt::Stop);
        }
        let (current_game, own, lobby) = c.client.current_bench(c.pid)?;
        if current_game == 0 {
            return Ok(crate::bench::Attempt::Retry);
        }
        if current_game != game {
            return Ok(crate::bench::Attempt::Stop);
        }
        if own == Some(hero) {
            return Ok(crate::bench::Attempt::Acquired);
        }
        crate::bench::attempt(lobby, game, hero, active, |target| {
            c.client.swap_bench(c.pid, target)
        })
    }
    pub fn with_fallback(manual: Option<PathBuf>) -> Self {
        Self {
            manual,
            ..Default::default()
        }
    }
    pub fn verified_at(&self) -> Option<Instant> {
        self.verified_at
    }
    pub fn locale(&self) -> Option<crate::locale::Locale> {
        self.connection.as_ref().and_then(|c| c.locale.value)
    }
    pub fn event_observed(&self) -> bool {
        self.connection
            .as_ref()
            .and_then(|c| c.socket.as_ref())
            .is_some_and(|s| s.event_observed)
    }
    pub fn context(&self) -> Option<crate::context::Context> {
        self.context
    }
    pub fn game_root(&self) -> Option<&std::path::Path> {
        self.connection.as_ref().map(|c| c.root.as_path())
    }
    pub fn wake_at(&self) -> Option<u64> {
        self.retry.wake_at()
    }
    pub fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis().min(u64::MAX as u128) as u64
    }
    pub fn pause(&mut self) {
        self.context = None;
        self.verified_at = None;
        self.connection = None;
        self.retry.pause();
    }
    pub fn resume(&mut self) {
        self.retry.resume(self.now_ms());
    }
    pub fn poll(&mut self) -> State {
        let now = self.now_ms();
        if let Some(connection) = &mut self.connection {
            if let Some(socket) = &mut connection.socket {
                let events = socket.poll();
                if socket.take_locale_changed() {
                    connection.locale.invalidate();
                    self.dirty = true;
                    self.dirty_full = true;
                }
                match events {
                    Ok(dirty) => {
                        if dirty {
                            self.dirty = true;
                            if socket.take_full_dirty() {
                                self.dirty_full = true;
                            }
                            if socket.take_champ_select_dirty() {
                                self.dirty_champ_select = true;
                            }
                        }
                    }
                    Err(_) => {
                        connection.socket = None;
                        connection.locale.invalidate();
                        connection.socket_retry = now.saturating_add(30000);
                        self.dirty = true;
                        self.dirty_full = true;
                    }
                }
            }
        }
        if self.dirty {
            self.retry
                .refresh_at(now.max(self.last_read.saturating_add(25)));
        }
        if !self.retry.due(self.now_ms()) {
            return self.retry.state();
        }
        let previous_context = self.context.take();
        self.verified_at = None;
        let champ_select_only = self.dirty_champ_select && !self.dirty_full;
        self.dirty = false;
        self.dirty_full = false;
        self.dirty_champ_select = false;
        let result = (|| {
            if let Some(c) = &self.connection {
                // Without a retained handle, do not retain credentials across polls.
                // Re-read the live PID's files and authenticate again after the backoff.
                if c.process.refresh_required() || !c.process.alive() {
                    self.connection = None;
                }
            }
            let mut reconnected = false;
            if self.connection.is_none() {
                let Some(c) = discover(self.manual.as_deref())? else {
                    return Ok(None);
                };
                self.connection = Some(Connected {
                    ux_pid: None,
                    socket: None,
                    socket_retry: 0,
                    process: c.process,
                    pid: c.pid,
                    client: ReadOnlyClient::new(c.credentials)?,
                    locale: LocaleCache::default(),
                    root: c.root,
                });
                reconnected = true;
            }
            let now = self.now_ms();
            let c = self.connection.as_mut().ok_or(Error::Discovery)?;
            let mut did_full_read = false;
            let mut context = if !reconnected
                && champ_select_only
                && now.saturating_sub(self.last_full_read) < 1000
                && previous_context.is_some_and(|prev| {
                    prev.phase == fuze_runtime::session::Phase::ChampSelect && prev.supported
                }) {
                let prev = previous_context.unwrap();
                match c.client.refresh_champ_select(c.pid, &prev) {
                    Ok(ctx) => ctx,
                    Err(_) => {
                        did_full_read = true;
                        c.client.context(c.pid)?
                    }
                }
            } else {
                did_full_read = true;
                c.client.context(c.pid)?
            };
            if did_full_read {
                self.last_full_read = now;
            }
            if context.phase == fuze_runtime::session::Phase::ChampSelect {
                let ux_alive = c.ux_pid.is_some_and(|pid| unsafe {
                    let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
                    if h.is_null() {
                        false
                    } else {
                        let guard = Handle(h);
                        WaitForSingleObject(guard.0, 0) == WAIT_TIMEOUT
                    }
                });
                if !ux_alive {
                    // Lockfile auth can belong to LeagueClient.exe; its UX child owns the window.
                    // Re-resolve if the UX child process restarted mid-session.
                    c.ux_pid = crate::process_watch::observations(false)
                        .ok()
                        .and_then(|rows| {
                            let mut matches = rows.iter().filter(|row| {
                                row.kind == crate::directory_auth::Kind::Ux
                                    && (row.pid == c.pid || row.parent == c.pid)
                            });
                            let pid = matches.next()?.pid;
                            matches.next().is_none().then_some(pid)
                        });
                }
            }
            if let Some(lobby) = context.bench_lobby.as_mut() {
                lobby.ux_pid = c.ux_pid.unwrap_or(0);
            }
            if c.socket.is_none() && now >= c.socket_retry {
                c.socket = c.client.websocket().ok();
                c.socket_retry = now.saturating_add(30_000);
                if c.socket.is_some() {
                    c.locale.invalidate();
                }
            }
            let polling = !c
                .socket
                .as_ref()
                .is_some_and(|socket| socket.event_observed);
            c.locale
                .refresh(now, polling, || c.client.locale(c.pid).ok());
            if !c.process.alive() {
                return Err(Error::Discovery);
            }
            self.context = Some(context);
            self.verified_at = Some(Instant::now());
            Ok(Some(context.phase))
        })();
        if result.is_err() {
            self.connection = None;
        } // Drops credentials; rediscover on next backoff.
        self.retry.finish(result, self.now_ms());
        self.last_read = self.now_ms();
        if self.event_observed() && matches!(self.retry.state(), State::Connected(_)) {
            let cap = if matches!(
                self.retry.state(),
                State::Connected(fuze_runtime::session::Phase::ChampSelect)
            ) {
                1000
            } else {
                5000
            };
            self.retry.refresh_at(self.last_read.saturating_add(cap));
        }
        self.retry.state()
    }
}

#[cfg(test)]
mod locale_cache_tests {
    use super::*;
    use crate::locale::Locale;

    #[test]
    fn polling_refreshes_infrequently_and_socket_transitions_invalidate_immediately() {
        let mut locale = LocaleCache::default();
        locale.refresh(0, true, || Some(Locale::ZhCn));
        locale.refresh(29_999, true, || panic!("refreshed too soon"));
        assert_eq!(locale.value, Some(Locale::ZhCn));
        locale.refresh(30_000, true, || Some(Locale::EnUs));
        assert_eq!(locale.value, Some(Locale::EnUs));
        locale.refresh(60_000, false, || panic!("healthy socket uses its events"));
        locale.invalidate(); // Socket disconnected.
        locale.refresh(60_001, true, || Some(Locale::ZhCn));
        locale.invalidate(); // Socket reconnected.
        locale.refresh(60_002, false, || Some(Locale::ZhTw));
        assert_eq!(locale.value, Some(Locale::ZhTw));
    }
}
