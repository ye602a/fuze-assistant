//! Read-only local preparation. No network, writes, scanning user profiles, or per-frame IO.
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};
pub mod aramkit;
pub mod build_synergy;
pub mod champion_detail;
pub mod combination_routes;
pub mod contextual_advice;
pub mod current_augments;
pub mod decision_evidence;
pub mod detail_cache;
pub mod enemy_comp;
pub mod enemy_threats;
pub mod item_sets;
pub mod mechanism_reference;
pub mod recognition;
pub mod recommendations;
pub mod reroll_ev;
pub mod signature_augments;
pub mod team_comp;
pub mod tencent;
#[cfg(test)]
mod history_scope_tests {
    #[test]
    fn history_prepares_only_display_catalogues() {
        let manifest = serde_json::json!({"files":{"augments.json":{},"champions.json":{},"items.json":{},"champion-shards/index.json":{},"champion-shards/1.json":{}}});
        let files = super::required(&manifest, super::Scope::History).unwrap();
        assert_eq!(files.len(), 3);
        assert!(files.contains_key("items.json"));
        assert!(!files.keys().any(|p| p.starts_with("champion-shards/")));
    }
}
pub type Result<T> = std::result::Result<T, &'static str>;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Locale {
    ZhCn,
    ZhTw,
    EnUs,
}
impl Locale {
    pub fn code(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::ZhTw => "zh-TW",
            Self::EnUs => "en-US",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Scope {
    Ocr,
    Champions,
    History,
    Champion(u32),
    Detail(u32),
    Full,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Source {
    Cache,
    Bundled,
}
#[derive(Clone)]
pub struct Root {
    pub path: PathBuf,
    pub source: Source,
}
/// All loaded JSON belongs to one locale/version/root. Preparation is not activation.
pub struct Prepared {
    locale: Locale,
    version: String,
    source: Source,
    scope: Scope,
    documents: BTreeMap<String, Value>,
    catalog: HashMap<String, u32>,
    mechanisms: Option<Arc<mechanism_reference::Rules>>,
    current_augments: bool,
}
impl Prepared {
    pub fn locale(&self) -> Locale {
        self.locale
    }
    pub fn version(&self) -> &str {
        &self.version
    }
    /// Player-facing metadata only; identity/version remain the immutable cache key.
    pub fn display_version(&self) -> String {
        let meta = self.documents.values().find(|v| {
            v["dataVersion"].as_str() == Some(self.version.as_str()) && v["dataDate"].is_string()
        });
        display_version(&self.version, meta.and_then(|v| v["dataDate"].as_str()))
    }
    pub fn source(&self) -> Source {
        self.source
    }
    pub fn scope(&self) -> Scope {
        self.scope
    }
    pub fn identity(&self) -> String {
        format!(
            "{}@{}{}",
            self.locale.code(),
            self.version,
            if self.current_augments {
                current_augments::IDENTITY_SUFFIX
            } else {
                ""
            }
        )
    }
    pub fn document(&self, path: &str) -> Option<&Value> {
        self.documents.get(path)
    }
    pub fn catalog(&self) -> &HashMap<String, u32> {
        &self.catalog
    }
    pub fn mechanisms(&self) -> Option<&Arc<mechanism_reference::Rules>> {
        self.mechanisms.as_ref()
    }
}
#[derive(Default)]
pub struct Active {
    data: Option<Arc<Prepared>>,
    generation: u64,
}
impl Active {
    /// Swap the already prepared snapshot once. In-flight readers retain their old Arc safely.
    pub fn activate(&mut self, next: Prepared) -> Result<u64> {
        let generation = self
            .generation
            .checked_add(1)
            .ok_or("data-generation-overflow")?;
        self.data = Some(Arc::new(next));
        self.generation = generation;
        Ok(generation)
    }
    pub fn snapshot(&self) -> Option<Arc<Prepared>> {
        self.data.clone()
    }
}
pub fn safe_path(value: &str) -> Result<&str> {
    if value.is_empty() || value.len() > 240 || value.contains('\\') {
        return Err("data-unsafe-path");
    }
    for part in value.split('/') {
        let base = part.split('.').next().unwrap_or("").to_ascii_lowercase();
        let device = ["con", "prn", "aux", "nul"].contains(&base.as_str())
            || (base.len() == 4
                && (base.starts_with("com") || base.starts_with("lpt"))
                && matches!(base.as_bytes()[3], b'1'..=b'9'));
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.trim() != part
            || part.ends_with('.')
            || part
                .chars()
                .any(|c| c.is_control() || r#":*?"<>|"#.contains(c))
            || device
        {
            return Err("data-unsafe-path");
        }
    }
    Ok(value)
}
// Data versions currently use numeric dot components. Unsupported schemes are never guessed newer.
fn version(value: &str) -> Result<Vec<u64>> {
    if value.len() > 64 {
        return Err("data-version");
    }
    let mut parts = Vec::new();
    for part in value.split('.') {
        if part.is_empty() || !part.bytes().all(|c| c.is_ascii_digit()) {
            return Err("data-version");
        }
        parts.push(part.parse().map_err(|_| "data-version")?);
    }
    if parts.len() > 6 {
        return Err("data-version");
    }
    while parts.last() == Some(&0) && parts.len() > 1 {
        parts.pop();
    }
    Ok(parts)
}
fn read_bytes(root: &Path, relative: &str, limit: u64) -> Result<Vec<u8>> {
    safe_path(relative)?;
    let mut file = root.to_path_buf();
    for part in relative.split('/') {
        file.push(part);
        let metadata = fs::symlink_metadata(&file).map_err(|_| "data-missing")?;
        if metadata.file_type().is_symlink() {
            return Err("data-link");
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if metadata.file_attributes() & 0x400 != 0 {
                return Err("data-reparse");
            }
        }
    }
    let file = fs::canonicalize(file).map_err(|_| "data-missing")?;
    if !file.starts_with(root) {
        return Err("data-outside-root");
    }
    let mut bytes = Vec::new();
    fs::File::open(file)
        .map_err(|_| "data-read")?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "data-read")?;
    if bytes.is_empty() || bytes.len() as u64 > limit {
        return Err("data-size");
    }
    Ok(bytes)
}
fn read(root: &Path, relative: &str, limit: u64) -> Result<(Value, u64)> {
    let bytes = read_bytes(root, relative, limit)?;
    let value = serde_json::from_slice(&bytes).map_err(|_| "data-json")?;
    Ok((value, bytes.len() as u64))
}
fn declared(value: &Value, locale: Locale, ver: &str, require_locale: bool) -> Result<()> {
    let meta = value.get("meta").unwrap_or(value);
    let lang = meta.get("locale").or_else(|| value.get("locale"));
    match lang.and_then(Value::as_str) {
        Some(lang) if lang != locale.code() => return Err("data-locale"),
        None if require_locale => return Err("data-locale"),
        _ => {}
    }
    if let Some(v) = meta.get("dataVersion").or_else(|| value.get("dataVersion")) {
        if v.as_str() != Some(ver) {
            return Err("data-version-mismatch");
        }
    }
    Ok(())
}
fn catalog(value: &Value) -> Result<HashMap<String, u32>> {
    let entries = value
        .get("data")
        .unwrap_or(value)
        .as_array()
        .ok_or("data-augment-shape")?;
    if entries.is_empty() || entries.len() > 10000 {
        return Err("data-augment-count");
    }
    let mut result = HashMap::new();
    for entry in entries {
        let id = entry
            .get("id")
            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
            .filter(|id| *id > 0 && *id <= u32::MAX as u64)
            .ok_or("data-augment-id")? as u32;
        let name = entry
            .get("name")
            .and_then(Value::as_str)
            .ok_or("data-augment-name")?;
        if name.chars().count() > 80 || name.chars().any(char::is_control) {
            return Err("data-augment-name");
        }
        let name: String = name.chars().filter(|c| !c.is_whitespace()).collect();
        if name.is_empty() {
            return Err("data-augment-name");
        }
        if result.insert(name, id).is_some_and(|old| old != id) {
            return Err("data-ambiguous-name");
        }
    }
    Ok(result)
}
fn required(manifest: &Value, scope: Scope) -> Result<BTreeMap<String, u64>> {
    let mut files = BTreeMap::from([("augments.json".into(), 0)]);
    if matches!(scope, Scope::Champions | Scope::History) {
        files.insert("champions.json".into(), 0);
    }
    if scope == Scope::History {
        files.insert("items.json".into(), 0);
    }
    if scope == Scope::Full {
        for p in ["champions.json", "items.json", "champion-shards/index.json"] {
            files.insert(p.into(), 0);
        }
    }
    if matches!(scope, Scope::Champion(_) | Scope::Detail(_)) {
        files.insert("champion-shards/index.json".into(), 0);
        if matches!(scope, Scope::Detail(_)) {
            files.insert("items.json".into(), 0);
        }
    }
    let mut add = |path: &str, entry: &Value| -> Result<()> {
        safe_path(path)?;
        if path == "augments.json"
            || scope == Scope::Champions && path == "champions.json"
            || scope == Scope::History && ["champions.json", "items.json"].contains(&path)
            || scope == Scope::Full
                && (["champions.json", "items.json"].contains(&path)
                    || path.starts_with("champion-shards/"))
        {
            let bytes = entry.get("bytes").and_then(Value::as_u64).unwrap_or(0);
            if bytes > 32 * 1024 * 1024 {
                return Err("data-size");
            }
            files.insert(path.into(), bytes);
        }
        Ok(())
    };
    match manifest.get("files") {
        Some(Value::Array(entries)) if entries.len() <= 1024 => {
            for entry in entries {
                let path = entry
                    .get("path")
                    .or_else(|| entry.get("logicalPath"))
                    .and_then(Value::as_str)
                    .ok_or("data-manifest-path")?;
                add(path, entry)?;
            }
        }
        Some(Value::Object(entries)) if entries.len() <= 1024 => {
            for (path, entry) in entries {
                add(path, entry)?;
            }
        }
        _ => return Err("data-manifest-files"),
    }
    if files.len() > 512 {
        return Err("data-file-count");
    }
    Ok(files)
}
fn load(
    root: &Path,
    prefix: &str,
    locale: Locale,
    ver: &str,
    source: Source,
    scope: Scope,
) -> Result<Prepared> {
    let (manifest, _) = read(root, &format!("{prefix}/manifest.json"), 2 * 1024 * 1024)?;
    declared(&manifest, locale, ver, locale != Locale::ZhCn)?;
    let files = required(&manifest, scope)?;
    let mut documents = BTreeMap::new();
    let mut total = 0;
    for (path, expected) in files {
        let (value, size) = read(root, &format!("{prefix}/{path}"), 32 * 1024 * 1024)?;
        total += size;
        if total > 128 * 1024 * 1024 || expected > 0 && size != expected {
            return Err("data-size");
        }
        declared(&value, locale, ver, false)?;
        documents.insert(path, value);
    }
    if let Scope::Champion(champion) | Scope::Detail(champion) = scope {
        let index = documents
            .get("champion-shards/index.json")
            .ok_or("data-shard-index")?;
        let entries = index
            .get("shards")
            .and_then(Value::as_array)
            .ok_or("data-shard-index")?;
        if entries.len() > 512 {
            return Err("data-file-count");
        }
        let mut selected = None;
        for entry in entries {
            if entry
                .get("championIds")
                .and_then(Value::as_array)
                .is_some_and(|ids| ids.iter().any(|id| id.as_u64() == Some(champion as u64)))
            {
                if selected.is_some() {
                    return Err("data-ambiguous-shard");
                }
                selected = entry.get("path").and_then(Value::as_str);
            }
        }
        let path = selected.ok_or("data-champion-missing")?;
        if !path.starts_with("champion-shards/") || path == "champion-shards/index.json" {
            return Err("data-shard-path");
        }
        let (value, _) = read(root, &format!("{prefix}/{path}"), 32 * 1024 * 1024)?;
        declared(&value, locale, ver, false)?;
        documents.insert(path.into(), value);
    }
    let catalog = catalog(
        documents
            .get("augments.json")
            .ok_or("data-augments-missing")?,
    )?;
    // Optional hot-patchable mechanism rules sidecar (`mechanisms.json`).
    // Missing or malformed sidecar falls back cleanly to built-in rules.
    let mechanisms = read_bytes(root, &format!("{prefix}/mechanisms.json"), 256 * 1024)
        .ok()
        .and_then(|bytes| mechanism_reference::from_json(&bytes).ok())
        .map(Arc::new);
    documents.insert("manifest.json".into(), manifest);
    Ok(Prepared {
        locale,
        version: ver.into(),
        source,
        scope,
        documents,
        catalog,
        mechanisms,
        current_augments: false,
    })
}
/// Roots are explicitly supplied by the host. No disk scan, automatic directory creation or network.
pub fn prepare(roots: &[Root], locale: Locale, scope: Scope) -> Result<Prepared> {
    let mut data = prepare_version(roots, locale, scope, None)?;
    data.apply_current_augments()?;
    Ok(data)
}
/// Pin a consumer to its displayed version even if current.json advances in the meantime.
/// Only numeric versions under the supplied roots are allowed; never mix documents.
pub fn prepare_version(
    roots: &[Root],
    locale: Locale,
    scope: Scope,
    expected: Option<&str>,
) -> Result<Prepared> {
    if roots.len() > 8 {
        return Err("data-root-count");
    }
    if let Some(ver) = expected {
        version(ver)?;
    }
    let mut candidates = Vec::new();
    for root in roots {
        let Ok(path) = fs::canonicalize(&root.path) else {
            continue;
        };
        if let Some(ver) = expected {
            candidates.push((version(ver)?, path, root.source, ver.to_string()));
            continue;
        }
        let names = if locale == Locale::ZhCn {
            vec!["current.json".into(), "current.zh-CN.json".into()]
        } else {
            vec![format!("current.{}.json", locale.code())]
        };
        for name in names {
            let Ok((pointer, _)) = read(&path, &name, 65536) else {
                continue;
            };
            if pointer.get("schemaVersion").and_then(Value::as_u64) != Some(3) {
                continue;
            }
            let Some(ver) = pointer.get("dataVersion").and_then(Value::as_str) else {
                continue;
            };
            let Ok(order) = version(ver) else { continue };
            if declared(&pointer, locale, ver, locale != Locale::ZhCn).is_err() {
                continue;
            }
            candidates.push((order, path.clone(), root.source, ver.to_string()));
        }
    }
    candidates.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| (a.2 != Source::Cache).cmp(&(b.2 != Source::Cache)))
    });
    for (_, root, source, ver) in candidates {
        let mut prefixes = vec![format!("versions/{}/{ver}", locale.code())];
        if locale == Locale::ZhCn {
            prefixes.push(format!("versions/{ver}"));
        }
        for prefix in prefixes {
            if let Ok(data) = load(&root, &prefix, locale, &ver, source, scope) {
                return Ok(data);
            }
        }
    }
    Err("data-no-complete-local-version")
}

/// Strip snapshot revisions only for presentation. Dates come from source metadata.
pub fn display_version(identity: &str, date: Option<&str>) -> String {
    let version = identity.rsplit('@').next().unwrap_or(identity);
    let patch = recognition::patch(version)
        .map(|_| version.split('.').take(2).collect::<Vec<_>>().join("."));
    let label = patch.unwrap_or_else(|| "版本未知".into());
    match date.filter(|d| {
        d.len() == 10
            && d.bytes().enumerate().all(|(i, b)| {
                if i == 4 || i == 7 {
                    b == b'-'
                } else {
                    b.is_ascii_digit()
                }
            })
    }) {
        Some(date) => format!("{label} · {date} 更新"),
        None => label,
    }
}
#[cfg(test)]
mod display_version_tests {
    #[test]
    fn snapshot_id_is_not_a_date_and_legacy_versions_remain_readable() {
        let identity = "zh-CN@16.22.1794190210597";
        assert_eq!(
            super::display_version(identity, Some("2026-11-08")),
            "16.22 · 2026-11-08 更新"
        );
        assert_eq!(super::display_version(identity, None), "16.22");
        assert_eq!(
            super::display_version("zh-CN@16.21.5-augments16.21", None),
            "16.21"
        );
    }

    #[test]
    fn optional_mechanisms_sidecar_overrides_or_falls_back_cleanly() {
        let dir = std::env::temp_dir().join(format!("fuze-data-mech-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ver_dir = dir.join("versions").join("zh-CN").join("16.23");
        std::fs::create_dir_all(&ver_dir).unwrap();
        std::fs::write(
            dir.join("current.json"),
            r#"{"schemaVersion":3,"locale":"zh-CN","dataVersion":"16.23"}"#,
        )
        .unwrap();
        std::fs::write(
            ver_dir.join("manifest.json"),
            r#"{"locale":"zh-CN","dataVersion":"16.23","files":{"augments.json":{}}}"#,
        )
        .unwrap();
        std::fs::write(
            ver_dir.join("augments.json"),
            r#"{"data":[{"id":1004,"name":"回归基本功"},{"id":1152,"name":"钢化你心"}]}"#,
        )
        .unwrap();
        let root = vec![super::Root {
            path: dir.clone(),
            source: super::Source::Bundled,
        }];
        // Without sidecar: mechanisms is None (falls back to built-in).
        let base =
            super::prepare_version(&root, super::Locale::ZhCn, super::Scope::Ocr, None).unwrap();
        assert!(base.mechanisms().is_none());
        // With valid sidecar: overrides cue cleanly.
        std::fs::write(
            ver_dir.join("mechanisms.json"),
            r#"{"cues":[{"augment_id":1152,"heading":"热更任务","summary":"热更摘要"}]}"#,
        )
        .unwrap();
        let patched =
            super::prepare_version(&root, super::Locale::ZhCn, super::Scope::Ocr, None).unwrap();
        let notice = patched
            .mechanisms()
            .unwrap()
            .active_notice(1152, &[], None)
            .unwrap();
        assert_eq!(notice.heading, "热更任务");
        assert_eq!(notice.summary, "热更摘要");
        // Malformed sidecar does not break data preparation.
        std::fs::write(ver_dir.join("mechanisms.json"), b"{bad").unwrap();
        let fallback =
            super::prepare_version(&root, super::Locale::ZhCn, super::Scope::Ocr, None).unwrap();
        assert!(fallback.mechanisms().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
