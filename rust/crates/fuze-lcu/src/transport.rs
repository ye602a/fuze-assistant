//! Fixed loopback HTTPS. Player-initiated writes use dedicated item-set and bench endpoints.
//! Temporary identity responses are reduced to local hero context, never logged or returned.
use super::{basic, parse_phase, status, wipe, Credentials, Endpoint, Error, Result};
use fuze_runtime::session::Phase;
use std::{
    cell::RefCell,
    collections::HashSet,
    ffi::c_void,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::Win32::Networking::WinHttp::*;
#[path = "sgp.rs"]
mod sgp;
struct Handle(*mut c_void);
impl Handle {
    fn new(p: *mut c_void) -> Result<Self> {
        if p.is_null() {
            Err(Error::Transport)
        } else {
            Ok(Self(p))
        }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn ok(value: i32) -> Result<()> {
    if value == 0 {
        Err(Error::Transport)
    } else {
        Ok(())
    }
}
fn option(handle: &Handle, name: u32, value: u32) -> Result<()> {
    ok(unsafe { WinHttpSetOption(handle.0, name, (&value as *const u32).cast(), 4) })
}
pub(crate) struct Header(pub(crate) Vec<u16>);
impl Header {
    pub(crate) fn new(c: &Credentials) -> Self {
        let mut encoded = basic(&c.secret);
        let mut header: Vec<u16> = "Authorization: Basic ".encode_utf16().collect();
        header.extend(encoded.iter().map(|b| *b as u16));
        header.extend("\r\n".encode_utf16());
        wipe(&mut encoded);
        Self(header)
    }
}
impl Drop for Header {
    fn drop(&mut self) {
        for word in &mut self.0 {
            unsafe { std::ptr::write_volatile(word, 0) }
        }
    }
}
/// Run on an owned background IO worker, never UI/OCR threads. WinHTTP timeouts are per-operation,
/// not a hard cancellation deadline; the future event-loop host must provide process supervision.
pub struct ReadOnlyClient {
    connection: Handle,
    _session: Handle,
    credentials: Credentials,
}
impl ReadOnlyClient {
    pub(crate) fn journal_owner(
        &self,
        pid: u32,
    ) -> crate::history::Result<(crate::history::Owner, u64)> {
        let before = self.context(pid).map_err(|_| "journal-context")?;
        let game = before.observed_game_id().ok_or("journal-context")?;
        let summoner = self.history_value(pid, Endpoint::SummonerIdentity)?;
        let mut routing = Vec::new();
        for endpoint in [Endpoint::Authorization, Endpoint::ChatMe] {
            if let Ok(v) = self.history_value(pid, endpoint) {
                routing.push(v);
            }
        }
        let owner = crate::history::Owner::from_values(&summoner, &routing)?;
        let after = self.context(pid).map_err(|_| "journal-context")?;
        if before != after {
            return Err("journal-context-changed");
        }
        let verified = self.history_value(pid, Endpoint::SummonerIdentity)?;
        if crate::history::Owner::from_values(&verified, &routing)? != owner {
            return Err("journal-account-changed");
        }
        Ok((owner, game))
    }
    fn history_value(
        &self,
        pid: u32,
        endpoint: Endpoint,
    ) -> crate::history::Result<serde_json::Value> {
        let (_, mut body) = self.request(pid, endpoint).map_err(|e| match e {
            Error::Unauthorized => "history-auth-failed",
            Error::NotFound => "history-endpoint-unavailable",
            Error::ResponseLimit => "history-response-limit",
            _ => "history-request-failed",
        })?;
        let parsed = serde_json::from_slice(&body).map_err(|_| "history-invalid-response");
        wipe(&mut body);
        parsed
    }
    pub(crate) fn history_owner(&self, pid: u32) -> crate::history::Result<crate::history::Owner> {
        let phase = self.history_value(pid, Endpoint::Phase)?;
        if !matches!(
            phase.as_str(),
            Some("None" | "Lobby" | "WaitingForStats" | "PreEndOfGame" | "EndOfGame")
        ) {
            return Err("history-idle-required");
        }
        let summoner = self.history_value(pid, Endpoint::SummonerIdentity)?;
        let mut routing = Vec::new();
        for endpoint in [Endpoint::Authorization, Endpoint::ChatMe] {
            if let Ok(value) = self.history_value(pid, endpoint) {
                routing.push(value);
            }
        }
        crate::history::Owner::from_values(&summoner, &routing)
    }
    pub(crate) fn history_rows(
        &self,
        pid: u32,
        owner: &crate::history::Owner,
        start: u32,
    ) -> crate::history::Result<Vec<crate::history::Match>> {
        if start > 950 || start % 50 != 0 {
            return Err("history-page-limit");
        }
        let local=if start==0 {self.history_value(pid,Endpoint::History)}else{
            let path=format!("/lol-match-history/v1/products/lol/current-summoner/matches?begIndex={start}&endIndex={}",start+49);
            self.request_at(pid,&path,"GET",&[],4*1024*1024,false).map_err(|_|"history-request-failed").and_then(|(_,mut bytes)|{let result=serde_json::from_slice(&bytes).map_err(|_|"history-invalid-response");wipe(&mut bytes);result})
        }.and_then(|v|crate::history::parse(owner,&v));
        local
    }
    pub(crate) fn history_sgp(
        &self,
        pid: u32,
        owner: &crate::history::Owner,
        start: u32,
    ) -> crate::history::Result<Vec<crate::history::Match>> {
        if start > 950 || start % 50 != 0 {
            return Err("history-page-limit");
        }
        if &self.history_owner(pid)? != owner {
            return Err("history-account-changed");
        }
        let token = self.history_value(pid, Endpoint::Entitlements)?;
        let result = sgp::fetch(owner, &token, start);
        if &self.history_owner(pid)? != owner {
            return Err("history-account-changed");
        }
        result
    }
    pub(crate) fn install_item_sets(
        &self,
        pid: u32,
        champion: u32,
        sets: &[serde_json::Value],
    ) -> crate::history::Result<()> {
        let verify = || -> crate::history::Result<(u64, u64)> {
            let c = self
                .context(pid)
                .map_err(|_| "item-sets-client-unavailable")?;
            if c.phase != Phase::ChampSelect || c.champion != Some(champion) {
                return Err("item-sets-selection-changed");
            }
            let s = self.history_value(pid, Endpoint::SummonerIdentity)?;
            let id = |key: &str| {
                s[key]
                    .as_u64()
                    .filter(|n| *n > 0 && *n <= 9_007_199_254_740_991)
                    .ok_or("item-sets-account-unavailable")
            };
            Ok((id("summonerId")?, id("accountId")?))
        };
        let identity = verify()?;
        let (summoner, account) = identity;
        let path = format!("/lol-item-sets/v1/item-sets/{summoner}/sets");
        let (_, mut bytes) = self
            .request_at(pid, &path, "GET", &[], 1024 * 1024, false)
            .map_err(|_| "item-sets-read-failed")?;
        let current = serde_json::from_slice(&bytes).map_err(|_| "item-sets-current-invalid");
        wipe(&mut bytes);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| "item-sets-clock")?
            .as_millis() as u64;
        let merged = crate::item_sets::merge(&current?, sets, champion, account, now)?;
        if verify()? != identity {
            return Err("item-sets-account-changed");
        }
        let mut bytes = serde_json::to_vec(&merged).map_err(|_| "item-sets-invalid")?;
        let result = self
            .request_at(pid, &path, "PUT", &bytes, 0, true)
            .map(|_| ())
            .map_err(|_| "item-sets-write-failed");
        wipe(&mut bytes);
        result?;
        let (_, mut saved) = self
            .request_at(pid, &path, "GET", &[], 1024 * 1024, false)
            .map_err(|_| "item-sets-readback-failed")?;
        let decoded = serde_json::from_slice(&saved).map_err(|_| "item-sets-readback-failed");
        wipe(&mut saved);
        crate::item_sets::verify_saved(&merged, &decoded?)
    }
    pub(crate) fn current_bench(
        &self,
        pid: u32,
    ) -> Result<(u64, Option<u32>, Option<crate::bench::Lobby>)> {
        let (_, mut bytes) = self.request(pid, Endpoint::ChampSelect)?;
        let session = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidPhase);
        wipe(&mut bytes);
        let session: serde_json::Value = session?;
        let game = if let Some(id) = session["gameId"].as_u64().filter(|id| *id > 0) {
            id
        } else {
            let flow = self
                .history_value(pid, Endpoint::Gameflow)
                .map_err(|_| Error::InvalidPhase)?;
            let supported_queue = flow["gameData"]["queue"]["id"]
                .as_u64()
                .is_some_and(crate::context::is_supported_queue);
            if flow["phase"] != "ChampSelect" || !supported_queue {
                return Ok((0, None, None));
            }
            flow["gameData"]["gameId"].as_u64().unwrap_or(0)
        };
        let own = session["localPlayerCellId"].as_u64().and_then(|cell| {
            session["myTeam"]
                .as_array()?
                .iter()
                .find(|p| p["cellId"].as_u64() == Some(cell))?["championId"]
                .as_u64()
                .and_then(|id| u32::try_from(id).ok())
                .filter(|id| *id > 0)
        });
        Ok((game, own, crate::bench::Lobby::parse(&session, game)))
    }
    pub(crate) fn swap_bench(&self, pid: u32, hero: u32) -> Result<crate::bench::Attempt> {
        // Each attempt is preceded by a fresh phase, game and target-pool check.
        let path = format!("/lol-champ-select/v1/session/bench/swap/{hero}");
        let (code, _) = self.request_at(pid, &path, "POST", &[], 0, true)?;
        crate::bench::response(code)
    }
    pub fn websocket(&self) -> Result<crate::websocket::Socket> {
        crate::websocket::Socket::connect(&self.credentials)
    }
    pub fn locale(&self, pid: u32) -> Result<crate::locale::Locale> {
        let (_, mut body) = self.request(pid, Endpoint::Locale)?;
        let result = crate::locale::parse(&body);
        wipe(&mut body);
        result
    }
    pub fn context(&self, current_pid: u32) -> Result<crate::context::Context> {
        match self.context_once(current_pid) {
            // Two sequential reads (/gameflow-phase then /session) can race a phase
            // transition (e.g. ChampSelect -> GameStart -> InProgress). Retry once
            // immediately instead of dropping the session and flashing LCU-PHASE.
            Err(Error::InvalidPhase) => self.context_once(current_pid),
            other => other,
        }
    }
    fn context_once(&self, current_pid: u32) -> Result<crate::context::Context> {
        let phase = self.phase(current_pid)?;
        if !matches!(
            phase,
            Phase::ChampSelect | Phase::Loading | Phase::InProgress
        ) {
            return Ok(crate::context::Context::idle(phase));
        }
        let (_, mut flow) = self.request(current_pid, Endpoint::Gameflow)?;
        let endpoint = if phase == Phase::ChampSelect {
            Endpoint::ChampSelect
        } else {
            Endpoint::SummonerIdentity
        };
        let result = (|| {
            let (_, mut player) = self.request(current_pid, endpoint)?;
            let result = crate::context::parse(phase, &flow, &player);
            wipe(&mut player);
            let mut context = result?;
            // Keep locked bench heroes visible and targetable. Availability is
            // decided by the swap endpoint; temporary rejection uses its retry path.
            if let Some(selection) = context.selection.as_mut().filter(|s| s.choices.is_some()) {
                if let Ok((code, mut body)) = self.request(current_pid, Endpoint::SubsetChampions) {
                    selection.choices = Some(if code == 200 {
                        crate::context::subset(&body).unwrap_or([0; 3])
                    } else {
                        [0; 3]
                    });
                    wipe(&mut body);
                }
            }
            Ok(context)
        })();
        wipe(&mut flow);
        result
    }
    /// Lightweight ChampSelect refresh triggered by champ-select WebSocket events.
    /// Fetches only `/lol-champ-select/v1/session` (plus subset picks if active).
    pub fn refresh_champ_select(
        &self,
        current_pid: u32,
        previous: &crate::context::Context,
    ) -> Result<crate::context::Context> {
        let (_, mut player) = self.request(current_pid, Endpoint::ChampSelect)?;
        let result = previous.update_champ_select(&player);
        wipe(&mut player);
        let mut context = result?;
        if let Some(selection) = context.selection.as_mut().filter(|s| s.choices.is_some()) {
            if let Ok((code, mut body)) = self.request(current_pid, Endpoint::SubsetChampions) {
                selection.choices = Some(if code == 200 {
                    crate::context::subset(&body).unwrap_or([0; 3])
                } else {
                    [0; 3]
                });
                wipe(&mut body);
            }
        }
        Ok(context)
    }
    pub fn new(credentials: Credentials) -> Result<Self> {
        unsafe {
            let session = Handle::new(WinHttpOpen(
                wide("Fuze-Rust-local").as_ptr(),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                null(),
                null(),
                0,
            ))?;
            ok(WinHttpSetTimeouts(session.0, 500, 500, 500, 500))?;
            let connection = Handle::new(WinHttpConnect(
                session.0,
                wide("127.0.0.1").as_ptr(),
                credentials.port,
                0,
            ))?;
            Ok(Self {
                connection,
                _session: session,
                credentials,
            })
        }
    }
    pub fn phase(&self, current_pid: u32) -> Result<Phase> {
        let (status, body) = self.request(current_pid, Endpoint::Phase)?;
        parse_phase(status, &body)
    }
    fn request(&self, current_pid: u32, endpoint: Endpoint) -> Result<(u32, Vec<u8>)> {
        let limit = if matches!(endpoint, Endpoint::Phase) {
            128
        } else if matches!(endpoint, Endpoint::History) {
            4 * 1024 * 1024
        } else {
            256 * 1024
        };
        self.request_at(current_pid, endpoint.path(), "GET", &[], limit, false)
    }
    // Private transport: only typed endpoint methods reach here.
    fn request_at(
        &self,
        current_pid: u32,
        path: &str,
        method: &str,
        payload: &[u8],
        limit: usize,
        status_only: bool,
    ) -> Result<(u32, Vec<u8>)> {
        if !self.credentials.belongs_to(current_pid) {
            return Err(Error::AuthInput);
        }
        unsafe {
            let request = Handle::new(WinHttpOpenRequest(
                self.connection.0,
                wide(method).as_ptr(),
                wide(path).as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            ))?;
            option(
                &request,
                WINHTTP_OPTION_REDIRECT_POLICY,
                WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
            )?;
            option(
                &request,
                WINHTTP_OPTION_DISABLE_FEATURE,
                WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION,
            )?;
            // LCU's local certificate exception is confined to this fixed loopback request.
            option(
                &request,
                WINHTTP_OPTION_SECURITY_FLAGS,
                SECURITY_FLAG_IGNORE_UNKNOWN_CA | SECURITY_FLAG_IGNORE_CERT_CN_INVALID,
            )?;
            let mut header = Header::new(&self.credentials);
            if method == "PUT" {
                header
                    .0
                    .extend("Content-Type: application/json\r\n".encode_utf16());
            }
            ok(WinHttpSendRequest(
                request.0,
                header.0.as_ptr(),
                header.0.len() as u32,
                if payload.is_empty() {
                    null()
                } else {
                    payload.as_ptr().cast()
                },
                payload.len() as u32,
                payload.len() as u32,
                0,
            ))?;
            drop(header);
            ok(WinHttpReceiveResponse(request.0, null_mut()))?;
            let mut code = 0u32;
            let mut size = 4u32;
            ok(WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&mut code as *mut u32).cast(),
                &mut size,
                null_mut(),
            ))?;
            let write_ok = matches!(method, "PUT" | "POST") && (200..300).contains(&code);
            let bench_response =
                method == "POST" && path.starts_with("/lol-champ-select/v1/session/bench/swap/");
            if !write_ok && !bench_response {
                status(code)?;
            }
            // Deliberately never read the body of status-only probes or successful writes.
            if status_only {
                return Ok((code, Vec::new()));
            }
            let started = Instant::now();
            let mut body = Vec::with_capacity(limit.min(4096));
            for _ in 0..=limit.div_ceil(4096) {
                if started.elapsed() > Duration::from_secs(2) {
                    return Err(Error::Transport);
                }
                let mut buffer = [0u8; 4096];
                let mut read = 0u32;
                ok(WinHttpReadData(
                    request.0,
                    buffer.as_mut_ptr().cast(),
                    buffer.len() as u32,
                    &mut read,
                ))?;
                if read == 0 {
                    return Ok((code, body));
                }
                if body.len() + read as usize > limit {
                    return Err(Error::ResponseLimit);
                }
                body.extend_from_slice(&buffer[..read as usize]);
            }
            Err(Error::ResponseLimit)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Team {
    Order,
    Chaos,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnemyPlayer {
    pub row: usize,
    pub localized: Option<String>,
    pub champion: String,
    pub level: u8,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveState {
    pub level: u8,
    pub dead: Option<bool>,
    pub enemies: Vec<String>,
    pub local_team: Option<Team>,
    pub enemy_players: Vec<EnemyPlayer>,
}
/// Read-only Live Client Data. Identities are used only for an exact local match.
/// Only levels, local death state/team and enemy champion names leave the parser.
pub fn active_player_state() -> Result<LiveState> {
    let mut active = live_probe(1)?;
    let level = parse_active_player_level(&active);
    let mut players = if level.is_ok() {
        live_probe(3).ok()
    } else {
        None
    };
    let details = players
        .as_deref()
        .map(|p| parse_live_details(&active, p))
        .unwrap_or_default();
    wipe(&mut active);
    if let Some(p) = &mut players {
        wipe(p);
    }
    level.map(|level| LiveState { level, ..details })
}
#[cfg(test)]
fn parse_active_dead(active: &[u8], players: &[u8]) -> Option<bool> {
    parse_live_details(active, players).dead
}

fn parse_live_details(active: &[u8], players: &[u8]) -> LiveState {
    use serde_json::Value;
    fn field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
        v.get(key)?.as_str().filter(|s| !s.is_empty())
    }
    fn local_player<'a>(active: &Value, players: &'a [Value]) -> Option<&'a Value> {
        for key in ["riotId", "summonerName", "riotIdGameName"] {
            let Some(value) = field(active, key) else {
                continue;
            };
            let mut matches = players.iter().filter(|p| field(p, key) == Some(value));
            let Some(found) = matches.next() else {
                continue;
            };
            if matches.next().is_some() {
                return None;
            }
            // Only missing higher-priority fields permit fallback. A malformed
            // or contradictory ID must never be overridden by a matching name.
            for higher in ["riotId", "summonerName"] {
                if higher == key {
                    break;
                }
                if let Some(expected) = field(active, higher) {
                    // Untagged legacy IDs cannot corroborate a different name.
                    if higher == "riotId" && !expected.contains('#') && expected != value {
                        return None;
                    }
                    if let Some(actual) = found.get(higher) {
                        if !actual.is_null() && actual != "" && actual != expected {
                            return None;
                        }
                    }
                }
            }
            return Some(found);
        }
        None
    }
    let parsed = || {
        if active.len() > 256 * 1024 || players.len() > 256 * 1024 {
            return None;
        }
        let a: Value = serde_json::from_slice(active).ok()?;
        if a.get("riotId")
            .is_some_and(|v| !v.is_null() && !v.is_string())
        {
            return None;
        }
        let players: Vec<Value> = serde_json::from_slice(players).ok()?;
        if players.len() > 64 {
            return None;
        }
        let local = local_player(&a, &players)?;
        let local_team = field(local, "team").unwrap_or_default();
        let mut state = LiveState {
            dead: local["isDead"].as_bool(),
            local_team: match local_team {
                "ORDER" => Some(Team::Order),
                "CHAOS" => Some(Team::Chaos),
                _ => None,
            },
            ..Default::default()
        };
        if state.local_team.is_some() {
            let mut seen = HashSet::new();
            let opposing = if local_team == "ORDER" {
                "CHAOS"
            } else {
                "ORDER"
            };
            for (row, enemy) in players
                .iter()
                .filter(|p| field(p, "team") == Some(opposing))
                .enumerate()
            {
                let localized = field(enemy, "championName").and_then(clean_champion_name);
                let Some(name) = field(enemy, "rawChampionName")
                    .and_then(clean_champion_name)
                    .or_else(|| localized.clone())
                else {
                    continue;
                };
                if seen.insert(name.to_lowercase()) {
                    state.enemies.push(name.clone());
                    state.enemy_players.push(EnemyPlayer {
                        row,
                        localized,
                        champion: name,
                        level: enemy["level"]
                            .as_u64()
                            .filter(|n| (1..=30).contains(n))
                            .unwrap_or(0) as u8,
                    });
                    if state.enemies.len() == 5 {
                        break;
                    }
                }
            }
        }
        Some(state)
    };
    parsed().unwrap_or_default()
}

fn clean_champion_name(raw: &str) -> Option<String> {
    const PREFIX: &str = "game_character_displayname_";
    let clean: String = raw.chars().filter(|c| !c.is_control()).collect();
    let clean = clean.trim();
    let name = if clean
        .get(..PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(PREFIX))
    {
        clean[PREFIX.len()..].trim()
    } else {
        clean
    };
    (!name.is_empty()).then(|| name.chars().take(64).collect())
}
struct LiveClient {
    connection: Handle,
    _session: Handle,
}

thread_local! {
    static LIVE_CLIENT: RefCell<Option<LiveClient>> = const { RefCell::new(None) };
}

pub(crate) fn live_probe(index: usize) -> Result<Vec<u8>> {
    let (path, limit) = match index {
        0 => ("/swagger/v3/openapi.json", 2 * 1024 * 1024),
        1 => ("/liveclientdata/activeplayer", 256 * 1024),
        2 => ("/liveclientdata/eventdata", 256 * 1024),
        3 => ("/liveclientdata/playerlist", 256 * 1024),
        _ => return Err(Error::AuthInput),
    };
    LIVE_CLIENT.with(|cached| {
        let mut cached = cached.borrow_mut();
        if cached.is_none() {
            *cached = Some(LiveClient::new()?);
        }
        let result = cached.as_ref().unwrap().probe(path, limit);
        if matches!(result, Err(Error::Transport)) {
            // Drop a failed pool so the next probe can connect to a restarted live client.
            *cached = None;
        }
        result
    })
}

impl LiveClient {
    fn new() -> Result<Self> {
        unsafe {
            let session = Handle::new(WinHttpOpen(
                wide("Fuze-level-local").as_ptr(),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                null(),
                null(),
                0,
            ))?;
            ok(WinHttpSetTimeouts(session.0, 300, 300, 300, 300))?;
            let connection = Handle::new(WinHttpConnect(
                session.0,
                wide("127.0.0.1").as_ptr(),
                2999,
                0,
            ))?;
            Ok(Self {
                connection,
                _session: session,
            })
        }
    }

    fn probe(&self, path: &str, limit: usize) -> Result<Vec<u8>> {
        const READ_BYTES: usize = 4096;
        struct Body(Vec<u8>);
        impl Drop for Body {
            fn drop(&mut self) {
                wipe(&mut self.0);
            }
        }
        struct Scratch([u8; READ_BYTES]);
        impl Drop for Scratch {
            fn drop(&mut self) {
                wipe(&mut self.0);
            }
        }
        unsafe {
            let request = Handle::new(WinHttpOpenRequest(
                self.connection.0,
                wide("GET").as_ptr(),
                wide(path).as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            ))?;
            option(
                &request,
                WINHTTP_OPTION_REDIRECT_POLICY,
                WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
            )?;
            option(
                &request,
                WINHTTP_OPTION_DISABLE_FEATURE,
                WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION,
            )?;
            option(
                &request,
                WINHTTP_OPTION_SECURITY_FLAGS,
                SECURITY_FLAG_IGNORE_UNKNOWN_CA | SECURITY_FLAG_IGNORE_CERT_CN_INVALID,
            )?;
            ok(WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0))?;
            ok(WinHttpReceiveResponse(request.0, null_mut()))?;
            let mut code = 0u32;
            let mut size = 4u32;
            ok(WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&mut code as *mut u32).cast(),
                &mut size,
                null_mut(),
            ))?;
            if code != 200 {
                return Err(Error::HttpStatus);
            }
            let started = Instant::now();
            let mut body = Body(Vec::with_capacity(READ_BYTES));
            let mut buffer = Scratch([0; READ_BYTES]);
            for _ in 0..(limit / READ_BYTES + 1) {
                if started.elapsed() > Duration::from_millis(900) {
                    return Err(Error::Transport);
                }
                let mut read = 0;
                ok(WinHttpReadData(
                    request.0,
                    buffer.0.as_mut_ptr().cast(),
                    READ_BYTES as u32,
                    &mut read,
                ))?;
                if read == 0 {
                    return Ok(std::mem::take(&mut body.0));
                }
                if body.0.len() + read as usize > limit {
                    return Err(Error::ResponseLimit);
                }
                body.0.extend_from_slice(&buffer.0[..read as usize]);
            }
            Err(Error::ResponseLimit)
        }
    }
}

pub fn parse_active_player_level(body: &[u8]) -> Result<u8> {
    #[derive(serde::Deserialize)]
    struct Level {
        level: u8,
    }
    if body.len() > 65536 {
        return Err(Error::ResponseLimit);
    }
    let value: Level = serde_json::from_slice(body).map_err(|_| Error::HttpStatus)?;
    (1..=30)
        .contains(&value.level)
        .then_some(value.level)
        .ok_or(Error::HttpStatus)
}
#[cfg(test)]
mod level_tests {
    use super::*;
    #[test]
    fn death_signal_requires_one_exact_active_player_and_never_guesses_from_team() {
        let a = br##"{"riotId":"fixture#one","level":8}"##;
        assert_eq!(parse_active_dead(a,br##"[{"riotId":"fixture#other","isDead":true},{"riotId":"fixture#one","isDead":false}]"##),Some(false));
        assert_eq!(
            parse_active_dead(a, br##"[{"riotId":"fixture#one","isDead":true}]"##),
            Some(true)
        );
        assert_eq!(
            parse_active_dead(a, br##"[{"riotId":"fixture#other","isDead":true}]"##),
            None
        );
        assert_eq!(parse_active_dead(a,br##"[{"riotId":"fixture#one","isDead":true},{"riotId":"fixture#one","isDead":false}]"##),None);
        assert_eq!(parse_active_dead(br##"{"level":8}"##, b"[]"), None);
    }
    #[test]
    fn enemy_names_are_sanitized_deduplicated_and_exclude_the_active_team() {
        let active = br##"{"riotId":"local#private","level":8}"##;
        let players = serde_json::to_vec(&serde_json::json!([
            {"riotId":"local#private","team":"CHAOS","isDead":true,"rawChampionName":"Ezreal"},
            {"riotId":"ally#private","team":"CHAOS","rawChampionName":"Ahri"},
            {"riotId":"neutral#private","team":"","rawChampionName":"Sion"},
            {"riotId":"one#private","team":"ORDER","rawChampionName":"GAME_CHARACTER_DISPLAYNAME_So\nra\tka","championName":"索拉卡"},
            {"riotId":"two#private","team":"ORDER","rawChampionName":"soraka"},
            {"riotId":"three#private","team":"ORDER","championName":"  蒙多医生  "},
            {"riotId":"four#private","team":"ORDER","rawChampionName":"game_character_displayname_","championName":"Kaisa"},
            {"riotId":"five#private","team":"ORDER","championName":"甲".repeat(65)},
            {"riotId":"six#private","team":"ORDER","rawChampionName":"Zac"},
            {"riotId":"seven#private","team":"ORDER","rawChampionName":"Vladimir"}
        ])).unwrap();
        let state = parse_live_details(active, &players);
        assert_eq!(state.dead, Some(true));
        assert_eq!(state.local_team, Some(Team::Chaos));
        assert_eq!(
            state.enemies,
            [
                "Soraka".into(),
                "蒙多医生".into(),
                "Kaisa".into(),
                "甲".repeat(64),
                "Zac".into()
            ]
        );
    }

    #[test]
    fn enemy_team_requires_one_exact_active_riot_id_and_a_known_side() {
        let active = br##"{"riotId":"local#one"}"##;
        for players in [
            br##"[{"riotId":"LOCAL#one","team":"ORDER","isDead":false},{"riotId":"enemy#one","team":"CHAOS","rawChampionName":"Soraka"}]"##.as_slice(),
            br##"[{"riotId":"local#one","team":"ORDER","isDead":false},{"riotId":"local#one","team":"CHAOS","isDead":true},{"riotId":"enemy#one","team":"CHAOS","rawChampionName":"Soraka"}]"##,
        ] {
            assert_eq!(parse_live_details(active, players), LiveState::default());
        }
        for team in ["", "UNKNOWN"] {
            let players = serde_json::to_vec(&serde_json::json!([
                {"riotId":"local#one","team":team,"isDead":false},
                {"riotId":"enemy#one","team":"CHAOS","rawChampionName":"Soraka"}
            ]))
            .unwrap();
            assert_eq!(
                parse_live_details(active, &players),
                LiveState {
                    dead: Some(false),
                    ..Default::default()
                }
            );
        }
    }

    #[test]
    fn identity_fields_never_become_enemy_names() {
        let state = parse_live_details(
            br##"{"riotId":"local#secret","summonerName":"local-secret"}"##,
            br##"[
                {"riotId":"local#secret","summonerName":"local-secret","team":"ORDER","isDead":false},
                {"riotId":"enemy#secret","summonerName":"enemy-secret","team":"CHAOS"},
                {"riotId":"second#secret","summonerName":"second-secret","team":"CHAOS","championName":"Soraka"}
            ]"##,
        );
        assert_eq!(state.enemies, ["Soraka"]);
        assert!(!format!("{state:?}").contains("secret"));
    }
    #[test]
    fn missing_id_allows_unique_fallback_without_compacting_bad_rows() {
        let a = br##"{"riotId":"me#001","summonerName":"me"}"##;
        let p = br#"[{"summonerName":"me","team":"ORDER"},{"team":"CHAOS","championName":4},{"team":"CHAOS","rawChampionName":"Alt","championName":"Hero","isDead":"bad"}]"#;
        let state = parse_live_details(a, p);
        assert_eq!(state.local_team, Some(Team::Order));
        let enemy = &state.enemy_players[0];
        assert_eq!(
            (
                enemy.row,
                enemy.champion.as_str(),
                enemy.localized.as_deref()
            ),
            (1, "Alt", Some("Hero"))
        );
        let conflict = br#"[{"riotId":"different","summonerName":"me","team":"ORDER"}]"#;
        assert_eq!(parse_live_details(a, conflict), LiveState::default());
    }
    #[test]
    fn fallback_is_unique_exact_and_never_overrides_riot_id() {
        let players = br#"[
            {"summonerName":"private","team":"ORDER","isDead":true},
            {"team":"CHAOS","championName":"B","level":30},
            {"team":"ORDER","championName":"Ally","level":4},
            {"team":"CHAOS","championName":"b","level":8},
            {"team":"CHAOS","championName":"A","level":1},
            {"team":"CHAOS","championName":"C","level":31},
            {"team":"CHAOS","championName":"D","level":-1},
            {"team":"CHAOS","championName":"E","level":"7"},
            {"team":"CHAOS","championName":"F","level":9}
        ]"#;
        for active in [
            br#"{"riotId":"","summonerName":"private"}"#.as_slice(),
            br#"{"summonerName":"private"}"#,
            br#"{"summonerName":"priv\u0061te"}"#,
        ] {
            let state = parse_live_details(active, players);
            assert_eq!(state.local_team, Some(Team::Order));
            assert_eq!(state.dead, Some(true));
            assert_eq!(state.enemies, ["B", "A", "C", "D", "E"]);
            assert_eq!(
                state
                    .enemy_players
                    .iter()
                    .map(|p| (p.champion.as_str(), p.level))
                    .collect::<Vec<_>>(),
                [("B", 30), ("A", 1), ("C", 0), ("D", 0), ("E", 0)]
            );
            assert!(!format!("{state:?}").contains("private"));
            let duplicate = br#"[{"summonerName":"private","team":"ORDER"},{"summonerName":"private","team":"CHAOS"}]"#;
            assert_eq!(parse_live_details(active, duplicate), LiveState::default());
        }
        for active in [
            br#"{"riotId":"other","summonerName":"private"}"#.as_slice(),
            br#"{"summonerName":"Private"}"#,
            br#"{}"#,
        ] {
            assert_eq!(parse_live_details(active, players), LiveState::default());
        }
    }
    #[test]
    fn only_integer_level_survives_untrusted_response() {
        assert_eq!(
            parse_active_player_level(
                br#"{"level":7,"summonerName":"fixture-private","nested":{"identity":"discard"}}"#
            ),
            Ok(7)
        );
        for body in [
            br#"{"level":0}"#.as_slice(),
            br#"{"level":31}"#,
            br#"{"level":"7"}"#,
            br#"{"level":7.5}"#,
            br#"{}"#,
            br#"{"level":3,"level":7}"#,
        ] {
            assert!(parse_active_player_level(body).is_err());
        }
        assert_eq!(
            parse_active_player_level(&vec![b' '; 65537]),
            Err(Error::ResponseLimit)
        );
    }
}
