//! Fixed repository, explicit channel, bounded redirect session and one full-download fallback.
use crate::{
    private_update::{self, Target},
    update_credential::Secret,
    update_io, Result,
};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    sync::{mpsc, Arc, Mutex},
};
mod direct;
pub const RELEASE: &str =
    "https://api.github.com/repos/ye602a/fuze-assistant/releases/tags/rust-preview";
pub const PUBLIC_DOWNLOAD: &str =
    "https://github.com/ye602a/fuze-assistant/releases/download/rust-preview/";
pub struct Session {
    secret: Option<Secret>,
}
// A route belongs to a single archive across official + optional public mirror endpoints.
// Serialize only discovery/failover, never requests using a healthy resolved route.
// Arc identity distinguishes concurrent expiry/failover events.
struct ArchiveRoute {
    candidates: Vec<(String, String)>,
    state: Mutex<RouteState>,
}
struct RouteState {
    index: usize,
    resolved: Option<Result<Arc<str>>>,
    first_origin_recoverable: Option<&'static str>,
}
impl ArchiveRoute {
    fn new(original: &str, public: bool) -> Self {
        let candidates = if public {
            private_update::public_route_urls(original)
        } else {
            vec![("GitHub 通道".to_owned(), original.to_owned())]
        };
        Self::from_candidates(candidates)
    }
    fn from_candidates(candidates: Vec<(String, String)>) -> Self {
        Self {
            candidates,
            state: Mutex::new(RouteState {
                index: 0,
                resolved: None,
                first_origin_recoverable: None,
            }),
        }
    }
    fn should_failover(error: &str, is_mirror: bool) -> bool {
        (is_mirror && error == "update-not-found")
            || matches!(
                error,
                "update-network"
                    | "update-cancelled-or-timeout"
                    | "update-rate-limited"
                    | "update-server-busy"
                    | "update-forbidden"
                    | "update-unauthorized"
                    | "update-http-status"
                    | "update-range"
                    | "update-redirect"
                    | "update-redirect-policy"
                    | "update-redirect-limit"
                    | "private-url"
            )
    }
    fn fetch<T>(
        &self,
        cancel: &dyn Fn() -> bool,
        request: impl Fn(&str, &dyn Fn(&str)) -> Result<(String, T)>,
    ) -> Result<T> {
        let mut refreshes = 0u8;
        loop {
            if cancel() {
                return Err("update-cancelled");
            }
            let mut guard = self.state.lock().map_err(|_| "update-download-worker")?;
            let active_index = guard.index;
            let (label, origin) = self.candidates[active_index].clone();
            if let Some(cached) = guard.resolved.clone().transpose()? {
                drop(guard);
                match request(&cached, &|_| {}) {
                    Ok((_, value)) => return Ok(value),
                    Err(error) if !cancel() && Self::should_failover(error, active_index > 0) => {
                        guard = self.state.lock().map_err(|_| "update-download-worker")?;
                        if active_index == 0 && guard.first_origin_recoverable.is_none() {
                            guard.first_origin_recoverable = Some(error);
                        }
                        if guard.index != active_index {
                            drop(guard);
                            continue;
                        }
                        if guard
                            .resolved
                            .clone()
                            .transpose()?
                            .is_some_and(|new| !Arc::ptr_eq(&cached, &new))
                            && refreshes < 4
                        {
                            // Another thread refreshed this route's CDN URL; re-enter the unified loop
                            // so if the refreshed URL also fails, failover still advances to mirrors.
                            refreshes += 1;
                            drop(guard);
                            continue;
                        }
                        // First try refreshing this route's redirect once if it was a cached CDN URL;
                        // if it fails again or was already the origin, advance to the next mirror.
                        if &*cached != origin.as_str()
                            && refreshes < 4
                            && matches!(
                                error,
                                "update-forbidden" | "update-unauthorized" | "update-http-status"
                            )
                        {
                            refreshes += 1;
                            guard.resolved = None;
                        } else if guard.index + 1 < self.candidates.len() {
                            guard.index += 1;
                            guard.resolved = None;
                            refreshes = 0;
                            crate::update_progress::set_route(&self.candidates[guard.index].0);
                            drop(guard);
                            continue;
                        } else {
                            let preserved = guard.first_origin_recoverable;
                            return Err(if active_index > 0 && error == "update-not-found" {
                                preserved.unwrap_or(error)
                            } else {
                                error
                            });
                        }
                    }
                    Err(error) => {
                        let preserved = self
                            .state
                            .lock()
                            .ok()
                            .and_then(|g| g.first_origin_recoverable);
                        return Err(if active_index > 0 && error == "update-not-found" {
                            preserved.unwrap_or(error)
                        } else {
                            error
                        });
                    }
                }
            }
            crate::update_progress::set_route(&label);
            // WinHTTP validates the redirect, 206 and Content-Range before the
            // first body write. Release waiting workers at that point, even if
            // the rest of this first response is slow.
            let discovery = Cell::new(Some(guard));
            let publish = |target: &str| {
                if let Some(mut g) = discovery.take() {
                    g.resolved = Some(Ok(target.into()));
                }
            };
            match request(&origin, &publish) {
                Ok((target, value)) => {
                    publish(&target);
                    return Ok(value);
                }
                Err(error) => {
                    let mut preserved = None;
                    if !cancel() && Self::should_failover(error, active_index > 0) {
                        let mut g = match discovery.take() {
                            Some(g) => g,
                            None => self.state.lock().map_err(|_| "update-download-worker")?,
                        };
                        if active_index == 0 && g.first_origin_recoverable.is_none() {
                            g.first_origin_recoverable = Some(error);
                        }
                        preserved = g.first_origin_recoverable;
                        // If another concurrent worker already rotated to a newer route,
                        // retry on the new active route instead of aborting the pool.
                        if g.index != active_index {
                            drop(g);
                            continue;
                        }
                        if g.index + 1 < self.candidates.len() {
                            g.index += 1;
                            g.resolved = None;
                            refreshes = 0;
                            crate::update_progress::set_route(&self.candidates[g.index].0);
                            drop(g);
                            continue;
                        }
                        if matches!(
                            error,
                            "update-forbidden" | "update-unauthorized" | "update-http-status"
                        ) {
                            g.resolved = Some(Err(error));
                        }
                    } else if active_index > 0 && error == "update-not-found" {
                        preserved = discovery
                            .take()
                            .map(|g| g.first_origin_recoverable)
                            .unwrap_or_else(|| {
                                self.state
                                    .lock()
                                    .ok()
                                    .and_then(|g| g.first_origin_recoverable)
                            });
                    }
                    return Err(if active_index > 0 && error == "update-not-found" {
                        preserved.unwrap_or(error)
                    } else {
                        error
                    });
                }
            }
        }
    }
}
struct Received<'a> {
    out: &'a mut dyn Write,
    progress: &'a dyn Fn(u64),
}
impl Write for Received<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let count = self.out.write(bytes)?;
        (self.progress)(count as u64);
        Ok(count)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}
impl Session {
    /// Explicit developer verification uses an anonymous pipe, never argv or a saved credential.
    pub fn with_secret(secret: Secret) -> Self {
        Self {
            secret: Some(secret),
        }
    }
    pub fn public() -> Self {
        Self { secret: None }
    }
    pub(crate) fn uses_credential(&self) -> bool {
        self.secret.is_some()
    }
    pub fn private() -> Result<Self> {
        Ok(Self {
            secret: Some(crate::update_credential::read()?),
        })
    }
    pub fn download(
        &self,
        url: &str,
        limit: usize,
        range: Option<(u64, u64, u64)>,
        out: &mut dyn Write,
        cancel: &dyn Fn() -> bool,
    ) -> Result<()> {
        self.download_resolved(url, limit, range, out, cancel)
            .map(|_| ())
    }
    fn download_resolved(
        &self,
        url: &str,
        limit: usize,
        range: Option<(u64, u64, u64)>,
        out: &mut dyn Write,
        cancel: &dyn Fn() -> bool,
    ) -> Result<String> {
        self.download_resolved_with(url, out, &|host, path, auth, output| {
            update_io::transfer(host, path, limit, auth, range, cancel, output)
        })
    }
    #[cfg(test)]
    fn download_with(
        &self,
        url: &str,
        out: &mut dyn Write,
        transfer: &dyn Fn(&str, &str, Option<&str>, &mut dyn Write) -> Result<Option<String>>,
    ) -> Result<()> {
        self.download_resolved_with(url, out, transfer).map(|_| ())
    }
    fn download_resolved_with(
        &self,
        url: &str,
        out: &mut dyn Write,
        transfer: &dyn Fn(&str, &str, Option<&str>, &mut dyn Write) -> Result<Option<String>>,
    ) -> Result<String> {
        let allow_mirrors = self.secret.is_none();
        let mut current = url.to_owned();
        let mut cdn = false;
        for _ in 0..4 {
            let (host, path, auth) =
                match private_update::target_with_policy(&current, allow_mirrors)? {
                    Target::Api(p) if !cdn => {
                        ("api.github.com", p, self.secret.as_ref().map(Secret::text))
                    }
                    Target::Cdn { host, path } => {
                        cdn = true;
                        (host, path, None)
                    }
                    _ => return Err("update-redirect-policy"),
                };
            match transfer(host, path, auth, out)? {
                None => return Ok(current),
                Some(next) => {
                    if !matches!(
                        private_update::target_with_policy(&next, allow_mirrors)?,
                        Target::Cdn { .. }
                    ) {
                        return Err("update-redirect-policy");
                    }
                    current = next;
                }
            }
        }
        Err("update-redirect-limit")
    }
    /// Fetch trusted metadata (release manifests and `.files.json` hash indexes) strictly from
    /// official GitHub endpoints only — mirrors may NEVER supply verification hashes.
    pub fn bytes_official(
        &self,
        url: &str,
        limit: usize,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Vec<u8>> {
        crate::update_progress::set_route(if self.secret.is_some() {
            "GitHub 私有通道"
        } else {
            "GitHub 官方直连"
        });
        let mut b = Vec::new();
        self.download_resolved_with(url, &mut b, &|host, path, auth, output| {
            // Even on public channel, never accept a mirror host for trusted metadata.
            if !matches!(
                private_update::target_with_policy(&format!("https://{host}{path}"), false),
                Ok(_)
            ) {
                return Err("update-redirect-policy");
            }
            update_io::transfer(host, path, limit, auth, None, cancel, output)
        })?;
        Ok(b)
    }
    /// Fetch hash-verified binary artifacts (e.g. `.blockmap` verified against official `blockmap_sha256`),
    /// trying official GitHub first and failing over to public mirrors on transport/mirror faults.
    pub fn bytes(&self, url: &str, limit: usize, cancel: &dyn Fn() -> bool) -> Result<Vec<u8>> {
        if self.secret.is_some() {
            return self.bytes_official(url, limit, cancel);
        }
        let routes = private_update::public_route_urls(url);
        let mut last_error = "update-network";
        for (idx, (label, candidate)) in routes.into_iter().enumerate() {
            if cancel() {
                return Err("update-cancelled");
            }
            crate::update_progress::set_route(&label);
            let mut b = Vec::new();
            match self.download(&candidate, limit, None, &mut b, cancel) {
                Ok(()) => return Ok(b),
                Err(error) => {
                    last_error = error;
                    // Only official origin (idx == 0) 404 is authoritative; a stale mirror 404 rotates.
                    if cancel() || (idx == 0 && error == "update-not-found") {
                        return Err(error);
                    }
                }
            }
        }
        Err(last_error)
    }
    /// Reuse the validated redirect across all requests for this archive.
    pub fn range_fetcher<'a>(
        &'a self,
        release: &'a Release,
        cancel: &'a (dyn Fn() -> bool + Sync),
        progress: &'a (dyn Fn(u64) + Sync),
    ) -> impl Fn(u64, u64) -> Result<Vec<u8>> + Sync + 'a {
        self.ranges(&release.archive, release.manifest.size, cancel, progress)
    }
    fn ranges<'a>(
        &'a self,
        url: &'a str,
        size: u64,
        cancel: &'a (dyn Fn() -> bool + Sync),
        progress: &'a (dyn Fn(u64) + Sync),
    ) -> impl Fn(u64, u64) -> Result<Vec<u8>> + Sync + 'a {
        let route = ArchiveRoute::new(url, self.secret.is_none());
        move |offset: u64, length: u64| {
            if length == 0 || offset.checked_add(length).is_none_or(|end| end > size) {
                return Err("update-range");
            }
            route.fetch(cancel, |target, publish| {
                let mut bytes = Vec::with_capacity(length as usize);
                let final_url =
                    self.download_resolved_with(target, &mut bytes, &|host, path, auth, out| {
                        let first = Cell::new(true);
                        update_io::transfer(
                            host,
                            path,
                            length as usize,
                            auth,
                            Some((offset, offset + length - 1, size)),
                            cancel,
                            &mut Received {
                                out,
                                progress: &|count| {
                                    if first.replace(false) {
                                        publish(&format!("https://{host}{path}"));
                                    }
                                    progress(count);
                                },
                            },
                        )
                    })?;
                Ok((final_url, bytes))
            })
        }
    }
    /// Full archive transfer with bounded range requests. All bytes are downloaded; no baseline
    /// is trusted. This avoids a single slow response holding an update worker for minutes.
    pub fn archive(
        &self,
        url: &str,
        size: u64,
        out: &mut dyn Write,
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Result<()> {
        self.archive_observed(url, size, out, cancel, &|_| {})
    }
    pub fn archive_observed(
        &self,
        url: &str,
        size: u64,
        out: &mut dyn Write,
        cancel: &(dyn Fn() -> bool + Sync),
        progress: &(dyn Fn(u64) + Sync),
    ) -> Result<()> {
        self.archive_from_observed(url, size, 0, out, cancel, progress)
    }
    /// Append only the requested suffix; the caller must still verify the whole package.
    pub fn archive_from_observed(
        &self,
        url: &str,
        size: u64,
        offset: u64,
        out: &mut dyn Write,
        cancel: &(dyn Fn() -> bool + Sync),
        progress: &(dyn Fn(u64) + Sync),
    ) -> Result<()> {
        if size == 0 || size > 512 * 1024 * 1024 || offset > size {
            return Err("update-size");
        }
        if cancel() {
            return Err("update-cancelled");
        }
        if offset == size {
            return Ok(());
        }
        let started = std::time::Instant::now();
        let cancelled = || cancel() || started.elapsed() > std::time::Duration::from_secs(600);
        let fetch = self.ranges(url, size, &cancelled, progress);
        let written = Cell::new(false);
        let result = transfer_chunks(
            offset,
            size,
            &mut Received {
                out,
                progress: &|_| written.set(true),
            },
            &fetch,
            &cancelled,
        );
        // A non-range server (or mirror stripping Range / returning 404) may be retried as a
        // stream across candidate routes only before the first sequential write.
        if matches!(
            result,
            Err("update-http-status"
                | "update-range"
                | "update-network"
                | "update-server-busy"
                | "update-not-found")
        ) && offset == 0
            && !written.get()
            && !cancelled()
        {
            let routes = if self.secret.is_none() {
                private_update::public_route_urls(url)
            } else {
                vec![("GitHub 通道".to_owned(), url.to_owned())]
            };
            let mut last = result;
            for (idx, (label, candidate)) in routes.into_iter().enumerate() {
                if cancelled() {
                    return Err("update-cancelled");
                }
                crate::update_progress::set_route(&label);
                let wrote_any = Cell::new(false);
                match self.download(
                    &candidate,
                    size as usize,
                    None,
                    &mut Received {
                        out,
                        progress: &|n| {
                            if n > 0 {
                                wrote_any.set(true);
                            }
                            progress(n);
                        },
                    },
                    &cancelled,
                ) {
                    Ok(()) => return Ok(()),
                    Err(error) => {
                        last = Err(error);
                        if wrote_any.get()
                            || cancelled()
                            || (idx == 0 && error == "update-not-found")
                        {
                            return last;
                        }
                    }
                }
            }
            return last;
        }
        result
    }
    pub fn check(&self, cancel: &dyn Fn() -> bool) -> Result<Release> {
        if self.secret.is_none() {
            // Manifest discovery MUST come from official GitHub only (never an untrusted mirror).
            return check_public(&|url, limit| {
                update_io::retry_transient(cancel, 2, || self.bytes_official(url, limit, cancel))
            });
        }
        self.check_private(cancel)
    }
    /// Optional display information never determines whether an update exists or can install.
    pub fn describe(&self, release: &mut Release, cancel: &dyn Fn() -> bool) {
        if release.version.is_some() {
            return;
        }
        let details = self.bytes_official(RELEASE, 2 * 1024 * 1024, cancel);
        apply_description(release, details);
    }
    fn check_private(&self, cancel: &dyn Fn() -> bool) -> Result<Release> {
        let raw: serde_json::Value =
            serde_json::from_slice(&self.bytes(RELEASE, 2 * 1024 * 1024, cancel)?)
                .map_err(|_| "update-release-format")?;
        if raw["tag_name"] != "rust-preview" || raw["draft"] != false || raw["prerelease"] != true {
            return Err("update-release-channel");
        }
        let assets = raw["assets"]
            .as_array()
            .filter(|a| a.len() <= 100)
            .ok_or("update-release-assets")?;
        let asset = |name: &str| -> Result<(String, u64)> {
            let list: Vec<_> = assets.iter().filter(|a| a["name"] == name).collect();
            if list.len() != 1 {
                return Err("update-release-assets");
            }
            let id = list[0]["id"]
                .as_u64()
                .filter(|n| *n > 0)
                .ok_or("update-release-assets")?;
            let size = list[0]["size"].as_u64().ok_or("update-release-assets")?;
            Ok((
                format!("https://api.github.com/repos/ye602a/fuze-assistant/releases/assets/{id}"),
                size,
            ))
        };
        let (url, size) = asset("rust-update.json")?;
        if size > 16384 {
            return Err("update-manifest-size");
        }
        let manifest: Manifest = serde_json::from_slice(&self.bytes(&url, 16384, cancel)?)
            .map_err(|_| "update-manifest-format")?;
        manifest.validate()?;
        let (archive, bytes) = asset(&manifest.archive)?;
        let (map, mapbytes) = asset(&(manifest.archive.clone() + ".blockmap"))?;
        if bytes != manifest.size || mapbytes > 8 * 1024 * 1024 {
            return Err("update-asset-size");
        }
        let files = asset(&format!("Fuze-Rust-{}.files.json", manifest.revision))
            .ok()
            .filter(|(_, size)| *size <= direct::LIMIT as u64)
            .map(|(url, _)| url);
        Ok(Release {
            files,
            notes: release_notes(raw["body"].as_str().unwrap_or_default()),
            version: release_version(assets, &manifest.revision),
            manifest,
            archive,
            map,
        })
    }
}
fn check_public(fetch: &dyn Fn(&str, usize) -> Result<Vec<u8>>) -> Result<Release> {
    match fetch(&format!("{PUBLIC_DOWNLOAD}rust-update-v2.json"), 16384) {
        Ok(bytes) => return described_release(&bytes),
        Err("update-not-found") => {} // Older publication has no v2 endpoint yet.
        Err(error) => return Err(error),
    }
    public_release(&fetch(
        &format!("{PUBLIC_DOWNLOAD}rust-update.json"),
        16384,
    )?)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DescribedManifest {
    version: String,
    notes: String,
    manifest: Manifest,
}
fn described_release(bytes: &[u8]) -> Result<Release> {
    let data: DescribedManifest =
        serde_json::from_slice(bytes).map_err(|_| "update-manifest-format")?;
    data.manifest.validate()?;
    if !crate::build_identity::semantic_version(&data.version) || data.notes.len() > 8192 {
        return Err("update-manifest-policy");
    }
    Ok(Release {
        files: Some(format!(
            "{PUBLIC_DOWNLOAD}Fuze-Rust-{}.files.json",
            data.manifest.revision
        )),
        archive: format!("{PUBLIC_DOWNLOAD}{}", data.manifest.archive),
        map: format!("{PUBLIC_DOWNLOAD}{}.blockmap", data.manifest.archive),
        manifest: data.manifest,
        version: Some(data.version),
        notes: release_notes(&data.notes),
    })
}
fn public_release(bytes: &[u8]) -> Result<Release> {
    let manifest: Manifest = serde_json::from_slice(bytes).map_err(|_| "update-manifest-format")?;
    manifest.validate()?;
    Ok(Release {
        files: Some(format!(
            "{PUBLIC_DOWNLOAD}Fuze-Rust-{}.files.json",
            manifest.revision
        )),
        archive: format!("{PUBLIC_DOWNLOAD}{}", manifest.archive),
        map: format!("{PUBLIC_DOWNLOAD}{}.blockmap", manifest.archive),
        manifest,
        notes: String::new(),
        version: None,
    })
}
fn apply_description(release: &mut Release, details: Result<Vec<u8>>) {
    let Ok(bytes) = details else { return };
    let Ok(raw) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return;
    };
    if raw["tag_name"] != "rust-preview" || raw["draft"] != false || raw["prerelease"] != true {
        return;
    }
    let Some(assets) = raw["assets"].as_array() else {
        return;
    };
    // A moving channel must not attach another build's release notes to this manifest.
    let Some(version) = release_version(assets, &release.manifest.revision) else {
        return;
    };
    if !raw["body"]
        .as_str()
        .unwrap_or_default()
        .contains(&release.manifest.revision)
    {
        return;
    }
    release.version = Some(version);
    release.notes = release_notes(raw["body"].as_str().unwrap_or_default());
}
pub(crate) const CHUNK: u64 = 2 * 1024 * 1024;
const WORKERS: usize = 8;
const BUFFERED: usize = 16;

/// At most six tasks in flight. The caller consumes completions immediately and
/// reports how many are still buffered awaiting an earlier sequential write.
/// Reserve one slot for the missing head so the reorder map cannot deadlock.
pub(crate) fn run_pool<T: Send>(
    count: usize,
    work: impl Fn(usize) -> Result<T> + Sync,
    mut consume: impl FnMut(usize, T) -> Result<usize>,
) -> Result<()> {
    let workers = count.min(WORKERS);
    let (dispatch, jobs) = mpsc::sync_channel(workers);
    let jobs = Mutex::new(jobs);
    let (finished, results) = mpsc::sync_channel(workers);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let (jobs, finished, work) = (&jobs, finished.clone(), &work);
            scope.spawn(move || loop {
                let job = jobs.lock().unwrap().recv();
                let Ok(index) = job else { break };
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(index)))
                    .unwrap_or(Err("update-download-worker"));
                if finished.send((index, result)).is_err() {
                    break;
                }
            });
        }
        drop(finished);
        let (mut next, mut active, mut buffered) = (0, 0, 0);
        let mut error = None;
        loop {
            while error.is_none()
                && next < count
                && active < workers
                && active + buffered <= BUFFERED
            {
                dispatch.send(next).map_err(|_| "update-download-worker")?;
                next += 1;
                active += 1;
            }
            if active == 0 {
                break;
            }
            let (index, result) = results.recv().map_err(|_| "update-download-worker")?;
            active -= 1;
            let result = result.and_then(|value| {
                if error.is_none() {
                    buffered = consume(index, value)?;
                }
                Ok(())
            });
            // Drain in-flight requests. A transport fault must not hide an
            // access-policy or local IO failure and trigger a full retry.
            if let Err(e) = result {
                if error.is_none_or(|prior| can_retry_full(prior) && !can_retry_full(e)) {
                    error = Some(e);
                }
            }
        }
        drop(dispatch);
        error.map_or(Ok(()), Err)
    })
}

fn transfer_chunks(
    offset: u64,
    total: u64,
    out: &mut dyn Write,
    fetch: &RangeFetch<'_>,
    cancel: &(dyn Fn() -> bool + Sync),
) -> Result<()> {
    let mut pending = std::collections::BTreeMap::new();
    let mut head = 0;
    run_pool(
        (total - offset).div_ceil(CHUNK) as usize,
        |index| {
            let start = offset + index as u64 * CHUNK;
            let length = (total - start).min(CHUNK);
            let bytes = update_io::retry_transient(cancel, 2, || fetch(start, length))?;
            if bytes.len() as u64 != length {
                return Err("update-range");
            }
            Ok(bytes)
        },
        |index, bytes| {
            if cancel() {
                return Err("update-cancelled-or-timeout");
            }
            if index != head {
                pending.insert(index, bytes);
            } else {
                out.write_all(&bytes).map_err(|_| "update-write")?;
                head += 1;
                while let Some(block) = pending.remove(&head) {
                    out.write_all(&block).map_err(|_| "update-write")?;
                    head += 1;
                }
            }
            Ok(pending.len())
        },
    )
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema: u32,
    pub channel: String,
    pub revision: String,
    pub sequence: u64,
    pub archive: String,
    pub size: u64,
    pub sha512: String,
    pub blockmap_sha256: String,
}
pub fn revision(v: &str) -> bool {
    v.len() == 12
        && v.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}
pub fn decode_hex(v: &str, count: usize) -> Result<Vec<u8>> {
    if v.len() != count * 2 || !v.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("update-digest-format");
    }
    (0..count)
        .map(|i| u8::from_str_radix(&v[i * 2..i * 2 + 2], 16).map_err(|_| "update-digest-format"))
        .collect()
}
impl Manifest {
    pub fn validate(&self) -> Result<()> {
        if self.schema != 1
            || self.channel != "rust-preview"
            || !revision(&self.revision)
            || self.sequence == 0
            || self.archive != format!("Fuze-Rust-{}.fuz", self.revision)
            || self.size == 0
            || self.size > 512 * 1024 * 1024
        {
            return Err("update-manifest-policy");
        }
        decode_hex(&self.sha512, 64)?;
        decode_hex(&self.blockmap_sha256, 32)?;
        Ok(())
    }
}
pub struct Release {
    pub notes: String,
    pub version: Option<String>,
    pub manifest: Manifest,
    pub archive: String,
    pub map: String,
    pub files: Option<String>,
}
// Read the version only from a Setup asset tied to the selected manifest revision.
// Do not extend the strict manifest: deployed v0.7.0 updaters reject unknown fields.
fn release_version(assets: &[serde_json::Value], revision: &str) -> Option<String> {
    let suffix = format!("-preview-{revision}-windows-x64.exe");
    let versions: Vec<_> = assets
        .iter()
        .filter_map(|a| {
            a["name"]
                .as_str()?
                .strip_prefix("FUZE-Setup-")?
                .strip_suffix(&suffix)
        })
        .filter(|v| crate::build_identity::semantic_version(v))
        .collect();
    (versions.len() == 1).then(|| versions[0].to_owned())
}
#[derive(Serialize, Debug, PartialEq)]
pub struct Transfer {
    pub mode: &'static str,
    pub downloaded: u64,
    pub fallback: bool,
}
type RangeFetch<'a> = dyn Fn(u64, u64) -> Result<Vec<u8>> + Sync + 'a;
type FullFetch<'a> = dyn Fn(&mut File) -> Result<()> + 'a;
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TransferEvent {
    Files { size: u64, reuse: u64 },
    Delta { size: u64, reuse: u64 },
    Full { size: u64, fallback: bool },
    Verify,
}
// Local output failures, cancellation, access and redirect-policy errors must not
// silently start another download. Only recoverable delta/transport faults retry.
fn can_retry_full(error: &str) -> bool {
    matches!(
        error,
        "update-map-hash"
            | "delta-map-gzip"
            | "delta-map-limit"
            | "delta-map-format"
            | "delta-baseline"
            | "delta-range"
            | "delta-final-hash"
            | "delta-size"
            | "update-network"
            | "update-server-busy"
            | "update-rate-limited"
            | "update-http-status"
            | "update-range"
    )
}
/// Caller owns a new staging file; cancellation is terminal and never triggers a full retry.
pub fn fetch_with(
    manifest: &Manifest,
    destination: &Path,
    baseline: Option<(&Path, &[u8])>,
    new_map: &[u8],
    range: &RangeFetch<'_>,
    full: &FullFetch<'_>,
    cancel: &(dyn Fn() -> bool + Sync),
) -> Result<Transfer> {
    fetch_observed(
        manifest,
        destination,
        baseline,
        new_map,
        range,
        full,
        cancel,
        &|_| {},
    )
}
pub fn fetch_observed(
    manifest: &Manifest,
    destination: &Path,
    baseline: Option<(&Path, &[u8])>,
    new_map: &[u8],
    range: &RangeFetch<'_>,
    full: &FullFetch<'_>,
    cancel: &(dyn Fn() -> bool + Sync),
    notify: &dyn Fn(TransferEvent),
) -> Result<Transfer> {
    fetch_observed_locked(
        manifest,
        destination,
        baseline,
        new_map,
        range,
        full,
        cancel,
        notify,
    )
    .map(|(transfer, _)| transfer)
}

/// Same as `fetch_observed`, returning the open write/delete-locked (`FILE_SHARE_READ` + `DELETE`)
/// SHA-512-verified archive `File` handle so callers can unpack and move it without any TOCTOU gap.
pub fn fetch_observed_locked(
    manifest: &Manifest,
    destination: &Path,
    baseline: Option<(&Path, &[u8])>,
    new_map: &[u8],
    range: &RangeFetch<'_>,
    full: &FullFetch<'_>,
    cancel: &(dyn Fn() -> bool + Sync),
    notify: &dyn Fn(TransferEvent),
) -> Result<(Transfer, File)> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::{
        Foundation::{GENERIC_READ, GENERIC_WRITE},
        Storage::FileSystem::{DELETE, FILE_SHARE_READ},
    };
    manifest.validate()?;
    if cancel() {
        return Err("update-cancelled");
    }
    let expected = decode_hex(&manifest.sha512, 64)?;
    let mut output = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
        .share_mode(FILE_SHARE_READ)
        .open(destination)
        .map_err(|_| "update-stage")?;
    let mut fallback = false;
    if let Some((old, map)) = baseline {
        let attempt = (|| {
            if update_io::digest(new_map, false)? != decode_hex(&manifest.blockmap_sha256, 32)? {
                return Err("update-map-hash");
            }
            let mut old = File::open(old).map_err(|_| "delta-baseline")?;
            let plan = private_update::plan(
                map,
                old.metadata().map_err(|_| "delta-baseline")?.len(),
                new_map,
                manifest.size,
            )?;
            let reuse = plan
                .iter()
                .map(|op| match op {
                    private_update::Operation::Copy { length, .. } => *length,
                    _ => 0,
                })
                .sum();
            notify(TransferEvent::Delta {
                size: manifest.size,
                reuse,
            });
            output.set_len(manifest.size).map_err(|_| "update-stage")?;
            private_update::reconstruct_observed(
                &mut old,
                &mut output,
                &plan,
                manifest.size,
                &expected,
                range,
                cancel,
                &|| notify(TransferEvent::Verify),
            )
        })();
        match attempt {
            Ok(downloaded) => {
                output.sync_all().map_err(|_| "update-stage")?;
                return Ok((
                    Transfer {
                        mode: "delta",
                        downloaded,
                        fallback: false,
                    },
                    output,
                ));
            }
            Err(error) => {
                if cancel() {
                    return Err("update-cancelled");
                }
                if !can_retry_full(error) {
                    return Err(error);
                }
                fallback = true;
            }
        }
        output.set_len(0).map_err(|_| "update-stage")?;
        output
            .seek(SeekFrom::Start(0))
            .map_err(|_| "update-stage")?;
    }
    if cancel() {
        return Err("update-cancelled");
    }
    notify(TransferEvent::Full {
        size: manifest.size,
        fallback,
    });
    full(&mut output)?;
    if cancel() {
        return Err("update-cancelled");
    }
    if output.metadata().map_err(|_| "update-stage")?.len() != manifest.size {
        return Err("update-size");
    }
    notify(TransferEvent::Verify);
    output
        .seek(SeekFrom::Start(0))
        .map_err(|_| "update-stage")?;
    if private_update::hash_reader(&mut output, cancel)? != expected {
        return Err("update-final-hash");
    }
    output.sync_all().map_err(|_| "update-stage")?;
    Ok((
        Transfer {
            mode: "full",
            downloaded: manifest.size,
            fallback,
        },
        output,
    ))
}
pub fn bounded(path: &Path, max: u64) -> Result<Vec<u8>> {
    let mut b = Vec::new();
    File::open(path)
        .map_err(|_| "update-read")?
        .take(max + 1)
        .read_to_end(&mut b)
        .map_err(|_| "update-read")?;
    if b.len() as u64 > max {
        return Err("update-size");
    }
    Ok(b)
}
#[cfg(test)]
mod tests {
    fn public_manifest_fixture() -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schema":1,"channel":"rust-preview","revision":"0123456789ab","sequence":2,
            "archive":"Fuze-Rust-0123456789ab.fuz","size":8,
            "sha512":"a".repeat(128),"blockmap_sha256":"b".repeat(64)
        }))
        .unwrap()
    }
    #[test]
    fn public_check_uses_only_public_manifest_and_validated_asset_names() {
        let calls = Cell::new(0);
        let release = check_public(&|url, limit| {
            calls.set(calls.get() + 1);
            if url.ends_with("rust-update-v2.json") {
                return Err("update-not-found");
            }
            assert_eq!(url, format!("{PUBLIC_DOWNLOAD}rust-update.json"));
            assert_eq!(limit, 16384);
            Ok(public_manifest_fixture())
        })
        .unwrap();
        assert_eq!(calls.get(), 2);
        for url in [
            &release.archive,
            &release.map,
            release.files.as_ref().unwrap(),
        ] {
            assert!(matches!(
                private_update::target(url),
                Ok(Target::Cdn {
                    host: "github.com",
                    ..
                })
            ));
        }
        let mut bad: serde_json::Value =
            serde_json::from_slice(&public_manifest_fixture()).unwrap();
        bad["archive"] = "../another.fuz".into();
        assert!(public_release(&serde_json::to_vec(&bad).unwrap()).is_err());
        assert!(private_update::target(
            "https://github.com/another/repo/releases/download/rust-preview/rust-update.json"
        )
        .is_err());
    }
    #[test]
    fn described_manifest_keeps_display_and_download_together() {
        let raw = serde_json::json!({"version":"0.7.8","notes":"- 修复英雄详情空白",
            "manifest":serde_json::from_slice::<serde_json::Value>(&public_manifest_fixture()).unwrap()});
        let calls = Cell::new(0);
        let release = check_public(&|url, _| {
            calls.set(calls.get() + 1);
            assert!(url.ends_with("rust-update-v2.json"));
            Ok(serde_json::to_vec(&raw).unwrap())
        })
        .unwrap();
        assert_eq!(calls.get(), 1);
        assert_eq!(release.version.as_deref(), Some("0.7.8"));
        assert!(release.notes.contains("修复英雄详情空白"));
        assert!(release.archive.contains(&release.manifest.revision));
        let mut invalid = raw.clone();
        invalid["version"] = "not-a-version".into();
        assert!(described_release(&serde_json::to_vec(&invalid).unwrap()).is_err());
        assert_eq!(
            check_public(&|_, _| Err("update-cancelled-or-timeout")).err(),
            Some("update-cancelled-or-timeout")
        );
        assert!(check_public(&|_, _| Ok(b"broken".to_vec())).is_err());
        // Deployed parsers still accept the unchanged inner legacy manifest.
        assert!(public_release(&serde_json::to_vec(&raw["manifest"]).unwrap()).is_ok());
    }
    #[test]
    fn unavailable_or_stale_notes_do_not_invalidate_public_update() {
        let mut release = public_release(&public_manifest_fixture()).unwrap();
        for details in [
            Err("update-forbidden"),
            Err("update-cancelled-or-timeout"),
            Ok(b"bad json".to_vec()),
        ] {
            apply_description(&mut release, details);
            assert_eq!(release.manifest.revision, "0123456789ab");
            assert!(release.notes.is_empty());
            assert!(release.version.is_none());
        }
        let raw = serde_json::json!({"tag_name":"rust-preview","draft":false,"prerelease":true,
            "assets":[{"name":"FUZE-Setup-0.7.3-preview-0123456789ab-windows-x64.exe"}],
            "body":"### 本次更新\n- 修复更新检测\n\n构建 0123456789ab"});
        let mut stale = raw.clone();
        stale["body"] = "### 本次更新\n- 不属于这个构建\n构建 aaaaaaaaaaaa".into();
        apply_description(&mut release, Ok(serde_json::to_vec(&stale).unwrap()));
        assert!(release.notes.is_empty());
        assert!(release.version.is_none());
        apply_description(&mut release, Ok(serde_json::to_vec(&raw).unwrap()));
        assert_eq!(release.version.as_deref(), Some("0.7.3"));
        assert!(release.notes.contains("修复更新检测"));
    }
    #[test]
    fn version_label_uses_only_matching_setup_asset() {
        let assets = serde_json::json!([
            {"name":"FUZE-Setup-0.7.0-preview-aaaaaaaaaaaa-windows-x64.exe"},
            {"name":"FUZE-Setup-0.7.1-preview-bbbbbbbbbbbb-windows-x64.exe"}
        ]);
        assert_eq!(
            super::release_version(assets.as_array().unwrap(), "bbbbbbbbbbbb"),
            Some("0.7.1".into())
        );
        assert_eq!(
            super::release_version(assets.as_array().unwrap(), "cccccccccccc"),
            None
        );
        assert!(!crate::build_identity::semantic_version("bbbbbbbbbbbb"));
        assert!(!crate::build_identity::semantic_version("0.7.01"));
        assert!(crate::build_identity::semantic_version(
            crate::build_identity::APP_VERSION.trim()
        ));
    }
    use super::*;
    #[test]
    fn archive_reuses_validated_route_without_reauthorizing_cdn_or_retrying_denial() {
        let session = Session::with_secret(Secret::new(b"fixture".to_vec()).unwrap());
        let route = ArchiveRoute::new(RELEASE, false);
        let api = std::sync::atomic::AtomicUsize::new(0);
        let cdn = std::sync::atomic::AtomicUsize::new(0);
        let fetch = |_, length| {
            route.fetch(&|| false, |url, _| {
                let mut bytes = Vec::new();
                let target =
                    session.download_resolved_with(url, &mut bytes, &|host, _, auth, out| {
                        if host == "api.github.com" {
                            assert!(auth.is_some());
                            api.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            Ok(Some(
                                "https://release-assets.githubusercontent.com/fixture".into(),
                            ))
                        } else {
                            assert!(auth.is_none());
                            cdn.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            out.write_all(&vec![7; length as usize]).unwrap();
                            Ok(None)
                        }
                    })?;
                Ok((target, bytes))
            })
        };
        assert_eq!(fetch(0, 16).unwrap(), vec![7; 16]); // Serial probe publishes the route.
        let mut out = Vec::new();
        transfer_chunks(16, 4 * 1024 * 1024 + 17, &mut out, &fetch, &|| false).unwrap();
        assert_eq!(api.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(cdn.load(std::sync::atomic::Ordering::Relaxed), 4);
        assert!(out.iter().all(|b| *b == 7));
        let denied: Result<()> = route.fetch(&|| false, |url, _| {
            session
                .download_resolved_with(url, &mut Vec::new(), &|host, _, auth, _| {
                    assert_ne!(host, "api.github.com");
                    assert!(auth.is_none());
                    Err("update-access-or-release")
                })
                .map(|target| (target, ()))
        });
        assert_eq!(denied, Err("update-access-or-release"));
        assert!(ArchiveRoute::new(RELEASE, false)
            .state
            .lock()
            .unwrap()
            .resolved
            .is_none());
        let failed = ArchiveRoute::new(RELEASE, false);
        assert_eq!(
            failed.fetch::<()>(&|| false, |_, _| Err("update-range")),
            Err("update-range")
        );
        assert!(failed.state.lock().unwrap().resolved.is_none());
    }
    #[test]
    fn initial_route_releases_workers_before_the_first_body_finishes() {
        let route = ArchiveRoute::new(RELEASE, false);
        let (sent, ready) = mpsc::channel();
        let ready = Mutex::new(ready);
        run_pool(
            2,
            |_| {
                route.fetch(&|| false, |url, publish| {
                    if url == RELEASE {
                        publish("resolved");
                        ready
                            .lock()
                            .unwrap()
                            .recv_timeout(std::time::Duration::from_secs(3))
                            .map_err(|_| "validation-window-stalled")?;
                    } else {
                        assert_eq!(url, "resolved");
                        sent.send(()).unwrap();
                    }
                    Ok(("resolved".into(), ()))
                })
            },
            |_, ()| Ok(0),
        )
        .unwrap();
        let denied = ArchiveRoute::new(RELEASE, false);
        let attempts = Cell::new(0);
        for _ in 0..WORKERS {
            assert_eq!(
                denied.fetch::<()>(&|| false, |_, _| {
                    attempts.set(attempts.get() + 1);
                    Err("update-http-status")
                }),
                Err("update-http-status")
            );
        }
        assert_eq!(attempts.get(), 1);
    }

    #[test]
    fn expired_cdn_is_refreshed_once_across_concurrent_requests() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Barrier,
        };
        for error in [
            "update-forbidden",
            "update-unauthorized",
            "update-http-status",
        ] {
            let route = ArchiveRoute::new(RELEASE, false);
            route
                .fetch(&|| false, |_, _| Ok(("expired".into(), ())))
                .unwrap();
            let together = Barrier::new(WORKERS);
            let refreshed = AtomicUsize::new(0);
            run_pool(
                WORKERS,
                |_| {
                    route.fetch(&|| false, |url, _| match url {
                        "expired" => {
                            together.wait();
                            Err(error)
                        }
                        RELEASE => {
                            refreshed.fetch_add(1, Ordering::Relaxed);
                            Ok(("new".into(), ()))
                        }
                        "new" => Ok(("new".into(), ())),
                        _ => panic!("unexpected route"),
                    })
                },
                |_, ()| Ok(0),
            )
            .unwrap();
            assert_eq!(refreshed.load(Ordering::Relaxed), 1);
            let attempts = Cell::new(0);
            assert_eq!(
                route.fetch::<()>(&|| false, |_, _| {
                    attempts.set(attempts.get() + 1);
                    Err(error)
                }),
                Err(error)
            );
            assert_eq!(attempts.get(), 2);
        }
        for (suffix, ok) in [
            ("0123456789ab.files.json", true),
            ("0123456789AB.files.json", false),
            ("0123456789ab.files.json?x", false),
        ] {
            assert_eq!(
                private_update::target(&format!("{PUBLIC_DOWNLOAD}Fuze-Rust-{suffix}")).is_ok(),
                ok
            );
        }
        // Public archive route fails over automatically across official timeout -> mirror 404 -> next mirror
        // (using deterministic fixed candidates so host env FUZE_UPDATE_MIRROR cannot perturb assertions).
        let official = format!("{PUBLIC_DOWNLOAD}Fuze-Rust-0123456789ab.fuz");
        let m1 = format!("https://ghfast.top/{official}");
        let m2 = format!("https://gh-proxy.com/{official}");
        let public_route = ArchiveRoute::from_candidates(vec![
            ("GitHub 官方直连".into(), official.clone()),
            ("加速镜像 #1".into(), m1.clone()),
            ("加速镜像 #2".into(), m2.clone()),
        ]);
        let seen = Mutex::new(Vec::new());
        let val = public_route
            .fetch(&|| false, |url, _| {
                seen.lock().unwrap().push(url.to_owned());
                if url == official {
                    Err("update-cancelled-or-timeout")
                } else if url == m1 {
                    Err("update-not-found")
                } else {
                    Ok((url.to_owned(), 42u32))
                }
            })
            .unwrap();
        assert_eq!(val, 42);
        let history = seen.lock().unwrap();
        assert_eq!(*history, vec![official.clone(), m1.clone(), m2.clone()]);
        // Official origin 404 remains authoritative (does not silently rotate to mirrors).
        let missing_route = ArchiveRoute::from_candidates(vec![
            ("GitHub 官方直连".into(), official.clone()),
            ("加速镜像 #1".into(), m1.clone()),
        ]);
        let missing_seen = Mutex::new(Vec::new());
        assert_eq!(
            missing_route.fetch::<()>(&|| false, |url, _| {
                missing_seen.lock().unwrap().push(url.to_owned());
                Err("update-not-found")
            }),
            Err("update-not-found")
        );
        assert_eq!(missing_seen.lock().unwrap().len(), 1);
        // Official Range failure + mirror 404 exhaustion preserves original `update-range`
        // so L2 `can_retry_full` cleanly falls back to official full GET.
        let range_fallback = ArchiveRoute::from_candidates(vec![
            ("GitHub 官方直连".into(), official.clone()),
            ("加速镜像 #1".into(), m1),
            ("加速镜像 #2".into(), m2),
        ]);
        let err = range_fallback
            .fetch::<()>(&|| false, |url, _| {
                if url == official {
                    Err("update-range")
                } else {
                    Err("update-not-found")
                }
            })
            .unwrap_err();
        assert_eq!(err, "update-range");
        assert!(can_retry_full(err));
        // A second concurrent/follow-up worker entering AFTER route already rotated to mirrors
        // must STILL observe the shared preserved `update-range` instead of mirror 404.
        let err_second = range_fallback
            .fetch::<()>(&|| false, |_, _| Err("update-not-found"))
            .unwrap_err();
        assert_eq!(err_second, "update-range");
    }
    #[test]
    fn redirects_strip_authorization_and_never_return_to_api() {
        let session = Session::with_secret(Secret::new(b"fixture".to_vec()).unwrap());
        let calls = Cell::new(0);
        let mut output = Vec::new();
        session
            .download_with(RELEASE, &mut output, &|host, _, auth, out| {
                calls.set(calls.get() + 1);
                if host == "api.github.com" {
                    assert!(auth.is_some());
                    Ok(Some(
                        "https://release-assets.githubusercontent.com/fixture".into(),
                    ))
                } else {
                    assert!(auth.is_none());
                    out.write_all(b"fixture").unwrap();
                    Ok(None)
                }
            })
            .unwrap();
        assert_eq!(calls.get(), 2);
        assert_eq!(output, b"fixture");
        assert_eq!(
            session.download_with(
                "https://release-assets.githubusercontent.com/fixture",
                &mut Vec::new(),
                &|_, _, auth, _| {
                    assert!(auth.is_none());
                    Ok(Some(RELEASE.into()))
                }
            ),
            Err("update-redirect-policy")
        );
        let calls = Cell::new(0);
        assert_eq!(
            Session::public().download_with(RELEASE, &mut Vec::new(), &|_, _, auth, _| {
                assert!(auth.is_none());
                calls.set(calls.get() + 1);
                Ok(Some(
                    "https://release-assets.githubusercontent.com/loop".into(),
                ))
            }),
            Err("update-redirect-limit")
        );
        assert_eq!(calls.get(), 4);
    }
    fn blockmap(last: &str) -> Vec<u8> {
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        serde_json::to_writer(
            &mut gzip,
            &serde_json::json!({"version":"2","files":[{
            "name":"file","offset":0,"sizes":[4,4],"checksums":["same",last]}]}),
        )
        .unwrap();
        gzip.finish().unwrap()
    }
    #[test]
    fn delta_progress_and_terminal_errors_preserve_retry_boundary() {
        let dir =
            std::env::temp_dir().join(format!("fuze-transfer-boundary-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let old = dir.join("old");
        std::fs::write(&old, b"AAAABBBB").unwrap();
        let old_map = blockmap("old");
        let map = blockmap("new");
        let payload = b"AAAACCCC";
        let manifest = Manifest {
            schema: 1,
            channel: "rust-preview".into(),
            revision: "0123456789ab".into(),
            sequence: 2,
            archive: "Fuze-Rust-0123456789ab.fuz".into(),
            size: 8,
            sha512: update_io::hex(&update_io::digest(payload, true).unwrap()),
            blockmap_sha256: update_io::hex(&update_io::digest(&map, false).unwrap()),
        };
        let events = std::cell::RefCell::new(Vec::new());
        let path = dir.join("delta");
        let result = fetch_observed(
            &manifest,
            &path,
            Some((&old, &old_map)),
            &map,
            &|offset, length| {
                assert_eq!((offset, length), (4, 4));
                Ok(b"CCCC".to_vec())
            },
            &|_| panic!("valid delta must not download full"),
            &|| false,
            &|e| events.borrow_mut().push(e),
        )
        .unwrap();
        assert_eq!(
            result,
            Transfer {
                mode: "delta",
                downloaded: 4,
                fallback: false
            }
        );
        assert_eq!(
            *events.borrow(),
            vec![
                TransferEvent::Delta { size: 8, reuse: 4 },
                TransferEvent::Verify
            ]
        );
        assert_eq!(std::fs::read(&path).unwrap(), payload);
        std::fs::remove_file(path).unwrap();
        for error in [
            "update-cancelled-or-timeout",
            "delta-cancelled",
            "update-access-or-release",
            "update-redirect-policy",
            "private-url",
            "update-write",
            "delta-write",
            "delta-hash",
        ] {
            let path = dir.join("terminal");
            assert_eq!(
                fetch_with(
                    &manifest,
                    &path,
                    Some((&old, &old_map)),
                    &map,
                    &|_, _| Err(error),
                    &|_| panic!("terminal error must not retry"),
                    &|| false
                ),
                Err(error)
            );
            std::fs::remove_file(path).unwrap();
        }
        // The copied baseline is corrupt: reuse must not bypass the final package digest.
        std::fs::write(&old, b"XXXXBBBB").unwrap();
        let full = Cell::new(0);
        let path = dir.join("fallback");
        events.borrow_mut().clear();
        let result = fetch_observed(
            &manifest,
            &path,
            Some((&old, &old_map)),
            &map,
            &|_, _| Ok(b"CCCC".to_vec()),
            &|out| {
                full.set(full.get() + 1);
                out.write_all(payload).unwrap();
                Ok(())
            },
            &|| false,
            &|e| events.borrow_mut().push(e),
        )
        .unwrap();
        assert_eq!(full.get(), 1);
        assert!(result.fallback);
        assert_eq!(
            *events.borrow(),
            vec![
                TransferEvent::Delta { size: 8, reuse: 4 },
                TransferEvent::Verify,
                TransferEvent::Full {
                    size: 8,
                    fallback: true
                },
                TransferEvent::Verify
            ]
        );
        assert_eq!(std::fs::read(&path).unwrap(), payload);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(old).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
    #[test]
    fn bounded_parallel_chunks_preserve_order_and_reject_short_ranges() {
        let total = 14 * CHUNK + 17;
        let active = std::sync::atomic::AtomicUsize::new(0);
        let peak = std::sync::atomic::AtomicUsize::new(0);
        let mut out = Vec::new();
        transfer_chunks(
            0,
            total,
            &mut out,
            &|offset, length| {
                let count = active.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                peak.fetch_max(count, std::sync::atomic::Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(5));
                let result = vec![(offset / CHUNK) as u8; length as usize];
                active.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                Ok(result)
            },
            &|| false,
        )
        .unwrap();
        assert_eq!(out.len() as u64, total);
        for (i, block) in out.chunks(CHUNK as usize).enumerate() {
            assert!(block.iter().all(|b| *b == i as u8));
        }
        assert!(peak.load(std::sync::atomic::Ordering::SeqCst) <= WORKERS);
        assert_eq!(
            transfer_chunks(0, 16, &mut Vec::new(), &|_, _| Ok(vec![]), &|| false),
            Err("update-range")
        );
        assert_eq!(
            transfer_chunks(0, 16, &mut Vec::new(), &|_, _| panic!(), &|| true),
            Err("update-cancelled-or-timeout")
        );
    }
    #[test]
    fn ordered_window_refills_before_later_blocks_and_drains_terminal_errors() {
        use std::sync::{mpsc, Mutex};
        let (started, ready) = mpsc::channel();
        let ready = Mutex::new(ready);
        let mut out = Vec::new();
        transfer_chunks(
            0,
            (BUFFERED as u64 + 3) * CHUNK,
            &mut out,
            &|offset, length| {
                let index = offset / CHUNK;
                if index == 0 {
                    ready
                        .lock()
                        .unwrap()
                        .recv_timeout(std::time::Duration::from_secs(2))
                        .map_err(|_| "validation-window-stalled")?;
                }
                if index == BUFFERED as u64 {
                    started.send(()).unwrap();
                }
                Ok(vec![index as u8; length as usize])
            },
            &|| false,
        )
        .unwrap();
        for (index, block) in out.chunks(CHUNK as usize).enumerate() {
            assert!(block.iter().all(|b| *b == index as u8));
        }
        let calls = std::sync::atomic::AtomicUsize::new(0);
        assert_eq!(
            transfer_chunks(
                0,
                6 * CHUNK,
                &mut Vec::new(),
                &|offset, _| {
                    calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    Err(if offset == CHUNK {
                        "update-access-or-release"
                    } else {
                        "update-network"
                    })
                },
                &|| false
            ),
            Err("update-access-or-release")
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1 + 5 * 3);
    }
    #[test]
    fn full_fallback_is_once_and_cancellation_never_retries() {
        let dir = std::env::temp_dir().join(format!("fuze-update-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("old");
        std::fs::write(&old, b"old").unwrap();
        let payload = b"new fixture package";
        let manifest = Manifest {
            schema: 1,
            channel: "rust-preview".into(),
            revision: "0123456789ab".into(),
            sequence: 2,
            archive: "Fuze-Rust-0123456789ab.fuz".into(),
            size: payload.len() as u64,
            sha512: update_io::hex(&update_io::digest(payload, true).unwrap()),
            blockmap_sha256: "00".repeat(32),
        };
        let full = Cell::new(0);
        let path = dir.join("new");
        let _ = std::fs::remove_file(&path);
        let result = fetch_with(
            &manifest,
            &path,
            Some((&old, b"invalid")),
            b"invalid",
            &|_, _| panic!("bad map must not download ranges"),
            &|out| {
                full.set(full.get() + 1);
                out.write_all(payload).unwrap();
                Ok(())
            },
            &|| false,
        )
        .unwrap();
        assert_eq!(full.get(), 1);
        assert!(result.fallback);
        assert_eq!(std::fs::read(&path).unwrap(), payload);
        let cancel = dir.join("cancel");
        assert_eq!(
            fetch_with(
                &manifest,
                &cancel,
                None,
                b"",
                &|_, _| panic!(),
                &|_| panic!(),
                &|| true
            ),
            Err("update-cancelled")
        );
        assert!(!cancel.exists());
        let corrupt = dir.join("corrupt");
        let _ = std::fs::remove_file(&corrupt);
        assert_eq!(
            fetch_with(
                &manifest,
                &corrupt,
                None,
                b"",
                &|_, _| panic!(),
                &|out| {
                    out.write_all(&vec![0; payload.len()]).unwrap();
                    Ok(())
                },
                &|| false
            ),
            Err("update-final-hash")
        );
        for p in [old, path, corrupt] {
            std::fs::remove_file(p).unwrap();
        }
        let _ = std::fs::remove_dir(dir);
    }
}

/// Plain, bounded release summary; never render remote HTML or execute links.
pub fn release_notes(body: &str) -> String {
    let lines: Vec<_> = body
        .lines()
        .map(str::trim)
        .filter(|s| s.starts_with("- ") || s.starts_with("* "))
        .filter(|s| !s.contains("http") && !s.contains("sha256") && !s.contains("SHA256"))
        .take(5)
        .map(|s| s.chars().take(120).collect::<String>())
        .collect();
    if lines.is_empty() {
        "本次发布暂未提供简短更新说明。".into()
    } else {
        lines.join("\n")
    }
}

#[cfg(test)]
mod summary_tests {
    #[test]
    fn summary_is_bounded_and_does_not_render_remote_html() {
        assert_eq!(
            super::release_notes("# Release\n- 修复识别\n- https://example.org/file\n- 改进更新"),
            "- 修复识别\n- 改进更新"
        );
        assert!(
            super::release_notes(&"- 长文本".repeat(1000))
                .chars()
                .count()
                <= 120
        );
        assert!(!super::release_notes("").is_empty());
    }
}
