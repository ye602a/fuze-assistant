//! Independent latest-request detail and icon workers. No network/file/decode work on the window or OCR threads.
use crate::Result;
use fuze_data::{champion_detail::Detail, Locale, Root, Scope};
use std::{
    collections::HashMap,
    io::{Read, Write},
    path::PathBuf,
    sync::{Arc, Condvar, Mutex},
};
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub presentation: Option<Arc<Detail>>,
    pub version: String,
    pub id: u32,
    pub icons: Vec<String>,
    pub download: bool,
}
#[derive(Clone)]
pub struct Picture {
    pub bgra: Vec<u8>,
}
#[derive(Clone, Default)]
pub struct Reply {
    pub key: Option<Request>,
    pub detail: Option<Arc<Detail>>,
    pub error: Option<&'static str>,
    pub icons: HashMap<String, Arc<Picture>>,
    pub serial: u64,
}
#[derive(Default)]
struct State {
    desired: Option<Request>,
    generation: u64,
    stop: bool,
    reply: Reply,
}
pub struct Service {
    state: Arc<(Mutex<State>, Condvar)>,
}
impl Service {
    pub fn new(roots: Vec<Root>, offline: bool) -> Result<Self> {
        let state = Arc::new((Mutex::new(State::default()), Condvar::new()));
        let icons = state.clone();
        std::thread::Builder::new()
            .name("fuze-champion-icons".into())
            .spawn(move || run_icons(icons, offline))
            .map_err(|_| "champion-icons-thread")?;
        let shared = state.clone();
        std::thread::Builder::new()
            .name("fuze-champion-assets".into())
            .spawn(move || {
                let (lock, wake) = &*shared;
                let mut details = HashMap::<(String, u32), Arc<Detail>>::new();
                let mut seen = 0;
                loop {
                    let Ok(mut s) = lock.lock() else { return };
                    while !s.stop && s.generation == seen {
                        s = match wake.wait(s) {
                            Ok(s) => s,
                            Err(_) => return,
                        };
                    }
                    if s.stop {
                        return;
                    }
                    seen = s.generation;
                    let Some(req) = s.desired.clone() else {
                        continue;
                    };
                    drop(s);
                    let cancelled = || {
                        lock.lock()
                            .map(|s| s.stop || s.generation != seen)
                            .unwrap_or(true)
                    };
                    let key = (req.version.clone(), req.id);
                    let detail = if let Some(d) = &req.presentation {
                        Ok(d.clone())
                    } else {
                        details
                            .get(&key)
                            .cloned()
                            .map(Ok)
                            .unwrap_or_else(|| load(&roots, &req).map(Arc::new))
                    };
                    if cancelled() {
                        continue;
                    }
                    if let Ok(d) = &detail {
                        if req.presentation.is_none() {
                            if details.len() >= 32 {
                                details.clear();
                            }
                            details.insert(key, d.clone());
                        }
                    }
                    let mut reply = Reply {
                        key: Some(req.clone()),
                        detail: detail.clone().ok(),
                        error: detail.err(),
                        ..Default::default()
                    };
                    publish(lock, seen, &mut reply);
                    wake.notify_all();
                }
            })
            .map_err(|_| {
                if let Ok(mut s) = state.0.lock() {
                    s.stop = true;
                    state.1.notify_all();
                }
                "champion-assets-thread"
            })?;
        Ok(Self { state })
    }
    pub fn request(&self, value: Option<Request>) {
        if let Ok(mut s) = self.state.0.lock() {
            if s.desired != value {
                s.desired = value;
                s.generation = s.generation.wrapping_add(1);
                s.reply = Reply::default();
                self.state.1.notify_all();
            }
        }
    }
    pub fn changed(&self, previous: &Reply) -> Option<Reply> {
        let s = self.state.0.lock().ok()?;
        if s.reply.key.is_none() && s.desired.is_some() {
            return None;
        }
        (s.reply.key != previous.key || s.reply.serial != previous.serial).then(|| s.reply.clone())
    }
    /// Only explicit viewport changes reprioritize images. Details stay in the worker cache.
    pub fn prioritize(&self, icons: Vec<String>) {
        if let Ok(mut s) = self.state.0.lock() {
            if let Some(req) = s.desired.as_mut() {
                if req.icons != icons {
                    req.icons = icons;
                    s.generation = s.generation.wrapping_add(1);
                    self.state.1.notify_all();
                }
            }
        }
    }
}

fn run_icons(shared: Arc<(Mutex<State>, Condvar)>, offline: bool) {
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::{Duration, Instant},
    };
    let (lock, wake) = &*shared;
    let cache = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|p| p.join("FuzeRustPreview/icon-cache"));
    let memory = Mutex::new(HashMap::<String, (Instant, Arc<Picture>)>::new());
    // Per-URL exponential backoff so one 404 or transient error never stalls the other 95 icons.
    let retry = Mutex::new(HashMap::<String, (Instant, u8)>::new());
    let mut seen = 0;
    loop {
        let Ok(mut s) = lock.lock() else { return };
        while !s.stop && (s.generation == seen || s.desired.is_none() || s.reply.key != s.desired) {
            s = match wake.wait(s) {
                Ok(s) => s,
                Err(_) => return,
            };
        }
        if s.stop {
            return;
        }
        seen = s.generation;
        let req = s.desired.clone().unwrap();
        let reply = Mutex::new(s.reply.clone());
        drop(s);
        let cancelled = || {
            lock.lock()
                .map(|s| s.stop || s.generation != seen)
                .unwrap_or(true)
        };
        let mut urls = req.icons.clone();
        if let Ok(r) = reply.lock() {
            if let Some(d) = &r.detail {
                urls.extend(d.augments.iter().take(24).map(|a| a.icon.clone()));
                for l in &d.lines {
                    urls.extend(l.icons.iter().cloned());
                }
            }
        }
        let mut unique = std::collections::HashSet::new();
        urls.retain(|u| unique.insert(u.clone()));
        urls.truncate(96);
        let cursor = AtomicUsize::new(0);
        let workers = urls.len().clamp(1, 4);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| loop {
                    if cancelled() {
                        break;
                    }
                    let idx = cursor.fetch_add(1, Ordering::Relaxed);
                    let Some(url) = urls.get(idx) else {
                        break;
                    };
                    let key = format!("{}|{url}", req.version);
                    let cached_mem = memory.lock().ok().and_then(|mut m| {
                        m.get_mut(&key).map(|(at, pic)| {
                            *at = Instant::now();
                            pic.clone()
                        })
                    });
                    let pic = cached_mem.or_else(|| {
                        let blocked = retry.lock().ok().is_some_and(|r| {
                            r.get(&key).is_some_and(|(at, attempts)| {
                                *attempts >= 3 || Instant::now() < *at
                            })
                        });
                        let result = picture(
                            url,
                            &key,
                            if offline { None } else { cache.as_ref() },
                            offline || !req.download || blocked,
                            &cancelled,
                        );
                        if result
                            .as_ref()
                            .err()
                            .is_some_and(|e| e.starts_with("update-"))
                        {
                            if let Ok(mut r) = retry.lock() {
                                let attempt = r.get(&key).map_or(1, |(_, n)| n.saturating_add(1));
                                let delay = match attempt {
                                    1 => 2,
                                    2 => 10,
                                    _ => 30,
                                };
                                r.insert(
                                    key.clone(),
                                    (Instant::now() + Duration::from_secs(delay), attempt),
                                );
                            }
                        }
                        result.ok().map(Arc::new)
                    });
                    if let Some(pic) = pic {
                        if let Ok(mut m) = memory.lock() {
                            if m.len() >= 256 {
                                // Evict the oldest half instead of wiping the whole cache.
                                let mut stamps: Vec<_> =
                                    m.iter().map(|(k, (at, _))| (*at, k.clone())).collect();
                                stamps.sort_by_key(|(at, _)| *at);
                                for (_, old_key) in stamps.into_iter().take(128) {
                                    m.remove(&old_key);
                                }
                            }
                            m.insert(key, (Instant::now(), pic.clone()));
                        }
                        if let Ok(mut r) = reply.lock() {
                            r.icons.insert(url.clone(), pic);
                            publish(lock, seen, &mut r);
                        }
                    }
                });
            }
        });
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        if let Ok(mut s) = self.state.0.lock() {
            s.stop = true;
            self.state.1.notify_all();
        }
    }
}
fn publish(lock: &Mutex<State>, generation: u64, reply: &mut Reply) {
    if let Ok(mut s) = lock.lock() {
        if s.generation == generation && !s.stop {
            reply.serial += 1;
            s.reply = reply.clone();
        }
    }
}
fn load(roots: &[Root], r: &Request) -> Result<Detail> {
    let (locale, _) = r.version.split_once('@').ok_or("detail-version")?;
    let locale = match locale {
        "zh-CN" => Locale::ZhCn,
        "zh-TW" => Locale::ZhTw,
        "en-US" => Locale::EnUs,
        _ => return Err("detail-locale"),
    };
    let data = fuze_data::current_augments::prepare_identity(
        roots,
        locale,
        Scope::Detail(r.id),
        &r.version,
    )?;
    if data.identity() != r.version {
        return Err("detail-version-changed");
    }
    data.champion_detail(r.id)
}
pub(crate) fn icon_path(url: &str) -> Result<&str> {
    if let Some(p) = url.strip_prefix("https://game.gtimg.cn/images/lol/act/img/item/") {
        if p.strip_suffix(".png").is_some_and(|id| {
            !id.is_empty() && id.len() <= 6 && id.bytes().all(|b| b.is_ascii_digit())
        }) {
            return Ok(&url["https://game.gtimg.cn".len()..]);
        }
        return Err("icon-path");
    }
    if let Some(p) = url.strip_prefix("https://raw.communitydragon.org") {
        if p == "/16.21/plugins/rcp-be-lol-game-data/global/default/assets/maps/particles/kiwi/magicmissile_small.png" {
            return Ok(p);
        }
        let base = "/16.21/plugins/rcp-be-lol-game-data/global/default/assets/ux/";
        let relative = p.strip_prefix(base).ok_or("icon-path")?;
        let file = relative
            .strip_prefix("kiwi/augments/icons/")
            .or_else(|| relative.strip_prefix("cherry/augments/icons/"))
            .ok_or("icon-path")?;
        if file.len() <= 100
            && file.ends_with(".png")
            && !file.contains("..")
            && file
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
        {
            return Ok(p);
        }
        return Err("icon-path");
    }
    if let Some(path) = url.strip_prefix("https://data.aramkit.cn/") {
        fuze_data::aramkit::icon(path)?;
        return Ok(&url["https://data.aramkit.cn".len()..]);
    }
    let p = url
        .strip_prefix("https://cdn.dtodo.cn")
        .ok_or("icon-origin")?;
    let relative = p.strip_prefix("/hextech/").ok_or("icon-path")?;
    let (kind, file) = relative.split_once('/').ok_or("icon-path")?;
    if ![
        "champion-icons",
        "item-icons",
        "augment-icons",
        "summoner-spell-icons",
    ]
    .contains(&kind)
        || !file.ends_with(".png")
        || file.len() > 100
        || file.is_empty()
        || !file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
        || file.contains("..")
    {
        return Err("icon-path");
    }
    Ok(p)
}
pub fn decode(bytes: &[u8]) -> Result<Picture> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| "icon-format")?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(512);
    limits.max_image_height = Some(512);
    limits.max_alloc = Some(4 * 1024 * 1024);
    reader.limits(limits);
    let image = reader
        .decode()
        .map_err(|_| "icon-decode")?
        .resize_exact(48, 48, image::imageops::FilterType::Triangle)
        .to_rgba8();
    let mut bgra = image.into_raw();
    for p in bgra.chunks_exact_mut(4) {
        let a = p[3] as u32;
        let r = p[0];
        p[0] = ((p[2] as u32 * a + 26 * (255 - a)) / 255) as u8;
        p[1] = ((p[1] as u32 * a + 17 * (255 - a)) / 255) as u8;
        p[2] = ((r as u32 * a + 6 * (255 - a)) / 255) as u8;
        p[3] = 255;
    }
    Ok(Picture { bgra })
}
fn icon_endpoint(url: &str) -> Result<(&str, &str)> {
    let path = icon_path(url)?;
    // Confirmed 404 in the data provider's item catalog. Tencent's current
    // public item catalog supplies this exact replacement; no general redirects.
    if url == "https://cdn.dtodo.cn/hextech/item-icons/4004.png" {
        return Ok(("game.gtimg.cn", "/images/lol/act/img/item/4004.png"));
    }
    Ok((
        if url.starts_with("https://data.aramkit.cn/") {
            "data.aramkit.cn"
        } else if url.starts_with("https://game.gtimg.cn/") {
            "game.gtimg.cn"
        } else if url.starts_with("https://raw.communitydragon.org/") {
            "raw.communitydragon.org"
        } else {
            "cdn.dtodo.cn"
        },
        path,
    ))
}
/// Bounded public image cache access for native frontends. Call only on a worker thread.
pub fn picture(
    url: &str,
    key: &str,
    cache: Option<&PathBuf>,
    offline: bool,
    cancel: &dyn Fn() -> bool,
) -> Result<Picture> {
    let (host, path) = icon_endpoint(url)?;
    let file = cache.and_then(|root| {
        crate::managed_install::safe_dir(root).ok()?;
        let hash = crate::update_io::hex(&crate::update_io::digest(key.as_bytes(), false).ok()?);
        Some(root.join(format!("{hash}.png")))
    });
    if let Some(f) = &file {
        use std::os::windows::fs::MetadataExt;
        if std::fs::symlink_metadata(f)
            .is_ok_and(|m| m.file_attributes() & 0x400 == 0 && m.len() <= 512 * 1024)
        {
            let mut bytes = Vec::new();
            if std::fs::File::open(f)
                .and_then(|f| f.take(512 * 1024 + 1).read_to_end(&mut bytes))
                .is_ok()
            {
                if let Ok(p) = decode(&bytes) {
                    return Ok(p);
                }
            }
        }
    }
    // Existing embedded/disk artwork remains usable after a data-source migration.
    if offline || host == "cdn.dtodo.cn" {
        return Err("icon-offline");
    }
    let bytes = crate::update_io::retry_transient(cancel, 1, || {
        crate::update_io::get(host, path, 512 * 1024, None, None, cancel)
    })?;
    let pic = decode(&bytes)?;
    if !cancel() {
        if let Some(f) = file {
            if let Some(dir) = f.parent() {
                prune_icon_disk_cache(dir, 1024, 128);
            }
            if let Ok(mut out) = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(f)
            {
                let _ = out.write_all(&bytes);
            }
        }
    }
    Ok(pic)
}
/// Bounded LRU-by-mtime eviction for the icon disk cache so it stays capped without freezing at 256 files.
fn prune_icon_disk_cache(dir: &std::path::Path, limit: usize, evict: usize) {
    use std::os::windows::fs::MetadataExt;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("png") {
            continue;
        }
        if let Ok(meta) = std::fs::symlink_metadata(&path) {
            if meta.is_file() && meta.file_attributes() & 0x400 == 0 {
                let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                files.push((mtime, path));
            }
        }
    }
    if files.len() < limit {
        return;
    }
    files.sort_by_key(|(mtime, _)| *mtime);
    for (_, old) in files.into_iter().take(evict) {
        let _ = std::fs::remove_file(old);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aramkit_webp_decodes_and_only_public_asset_paths_are_accepted() {
        let mut bytes = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut bytes)
            .encode(&[200, 100, 50, 255], 1, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        let pic = decode(&bytes).unwrap();
        assert_eq!(&pic.bgra[..4], &[50, 100, 200, 255]);
        assert_eq!(
            icon_endpoint("https://data.aramkit.cn/assets/champion/145-abcdef.webp"),
            Ok(("data.aramkit.cn", "/assets/champion/145-abcdef.webp"))
        );
        for url in [
            "https://data.aramkit.cn.evil/assets/champion/145.webp",
            "https://data.aramkit.cn/assets/champion/../145.webp",
            "https://data.aramkit.cn/assets/champion/145.webp?key=abc",
        ] {
            assert!(icon_endpoint(url).is_err());
        }
    }
    #[test]
    fn missing_spectral_cutlass_icon_uses_the_exact_official_replacement() {
        assert_eq!(
            icon_endpoint("https://cdn.dtodo.cn/hextech/item-icons/4004.png"),
            Ok(("game.gtimg.cn", "/images/lol/act/img/item/4004.png"))
        );
        assert_eq!(
            icon_endpoint("https://cdn.dtodo.cn/hextech/item-icons/3089.png"),
            Ok(("cdn.dtodo.cn", "/hextech/item-icons/3089.png"))
        );
        assert!(icon_endpoint("https://cdn.dtodo.cn.evil/hextech/item-icons/4004.png").is_err());
        assert!(
            icon_endpoint("https://cdn.dtodo.cn/hextech/item-icons/4004.png?redirect=1").is_err()
        );
    }
    #[test]
    fn current_client_icons_use_only_the_pinned_asset_directories() {
        let data = fuze_data::current_augments::metadata().unwrap();
        for row in data["data"].as_array().unwrap() {
            assert!(
                icon_path(row["iconUrl"].as_str().unwrap()).is_ok(),
                "{}",
                row["id"]
            );
        }
        for suffix in ["../secret.png", "a.png?x=1", "a/b.png"] {
            assert!(icon_path(&format!("https://raw.communitydragon.org/16.21/plugins/rcp-be-lol-game-data/global/default/assets/ux/kiwi/augments/icons/{suffix}")).is_err());
        }
        assert!(icon_path("https://raw.communitydragon.org/16.22/plugins/rcp-be-lol-game-data/global/default/assets/ux/kiwi/augments/icons/a.png").is_err());
    }
    #[test]
    fn cached_icons_work_without_network_and_versions_are_isolated() {
        let root = std::env::temp_dir().join(format!("fuze-icon-test-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let url = "https://cdn.dtodo.cn/hextech/item-icons/1.png";
        let key = format!("zh-CN@1.0|{url}");
        let hash = crate::update_io::hex(&crate::update_io::digest(key.as_bytes(), false).unwrap());
        let file = root.join(format!("{hash}.png"));
        image::RgbaImage::from_pixel(16, 16, image::Rgba([200, 100, 50, 255]))
            .save(&file)
            .unwrap();
        let p = picture(url, &key, Some(&root), true, &|| false).unwrap();
        assert_eq!(p.bgra.len(), 48 * 48 * 4);
        assert_eq!(&p.bgra[..4], &[50, 100, 200, 255]);
        assert!(picture(url, "zh-CN@2.0", Some(&root), true, &|| false).is_err());
        assert!(decode(b"invalid png").is_err());
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
    #[test]
    fn reject_untrusted_icon_urls() {
        for s in [
            "https://evil.test/a.png",
            "https://cdn.dtodo.cn.evil/hextech/item-icons/1.png",
            "https://cdn.dtodo.cn/hextech/item-icons/../a.png",
            "https://cdn.dtodo.cn/hextech/item-icons/1.png?token=a",
        ] {
            assert!(icon_path(s).is_err());
        }
        assert!(icon_path("https://cdn.dtodo.cn/hextech/item-icons/1.png").is_ok());
        assert!(icon_path("https://cdn.dtodo.cn/hextech/champion-icons/21.png").is_ok());
    }
    #[test]
    fn stale_publication_cannot_replace_new_selection() {
        let lock = Mutex::new(State {
            generation: 2,
            ..Default::default()
        });
        let mut r = Reply::default();
        publish(&lock, 1, &mut r);
        assert_eq!(lock.lock().unwrap().reply.serial, 0);
        publish(&lock, 2, &mut r);
        assert_eq!(lock.lock().unwrap().reply.serial, 1);
    }
}
