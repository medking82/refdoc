//! Version-constrained dependency evidence: lockfile adapters, installed packages, verified archives.
//!
//! Port of the Python `magpie-docs` tools `resolve_dependency`, `query_docs` and `query_source`.
//! Metadata is untrusted: nothing here runs a package manager, follows links out of the allowed
//! tree, or accepts a version that is not a plain pin.

use crate::archive::{default_fetch, published, Fetch};
use crate::source::search;
use anyhow::{bail, ensure, Result};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub const VERSION: &str = "refdoc-1";

#[derive(Debug, Clone)]
pub struct Config {
    pub root: PathBuf,
    pub cache: PathBuf,
    pub home: PathBuf,
}

impl Config {
    pub fn from_env() -> Config {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        let dir = |key: &str, default: PathBuf| {
            std::env::var_os(key).map(PathBuf::from).unwrap_or(default)
        };
        Config {
            root: dir("MAGPIE_DOCS_ROOT", home.join("github")),
            cache: dir("MAGPIE_DOCS_CACHE", home.join(".cache/magpie-docs")),
            home,
        }
    }
}

const LOCKS: [(&str, &[&str]); 5] = [
    ("npm", &["package-lock.json", "pnpm-lock.yaml"]),
    ("cargo", &["Cargo.lock"]),
    ("python", &["uv.lock", "poetry.lock"]),
    ("nuget", &["packages.lock.json"]),
    ("go", &["go.mod"]),
];

fn re(p: &str) -> Regex {
    Regex::new(p).unwrap()
}

static PIN: LazyLock<Regex> = LazyLock::new(|| re(r"^[0-9][0-9A-Za-z.+_-]{0,119}$"));
static LOCK_VERSION: LazyLock<Regex> = LazyLock::new(|| re(r"^v?[0-9][0-9a-zA-Z+._-]{0,119}$"));
static SHA512: LazyLock<Regex> = LazyLock::new(|| re(r"^sha512-[A-Za-z0-9+/]{86}==$"));
static NPM_NAME: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(?:@[A-Za-z0-9_][A-Za-z0-9_.-]*/)?[A-Za-z0-9_][A-Za-z0-9_.-]*$"));
static GO_NAME: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[A-Za-z0-9_][A-Za-z0-9_.-]*(?:/[A-Za-z0-9_][A-Za-z0-9_.-]*)*$"));
static CARGO_NAME: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9_][A-Za-z0-9_-]*$"));
static OTHER_NAME: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9_][A-Za-z0-9_.-]*$"));
static HINT: LazyLock<Regex> = LazyLock::new(|| re(r"^[\p{L}\p{N}_.:-]{1,80}$"));
static WORD: LazyLock<Regex> = LazyLock::new(|| re(r"[\p{L}\p{M}\p{N}]+"));

fn pin_ok(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| PIN.is_match(s))
}

/// Read a metadata file only if it is a plain, single-link, size-limited regular file.
pub(crate) fn text(path: &Path, limit: u64) -> Result<String> {
    let link = fs::symlink_metadata(path)?;
    let meta = fs::metadata(path)?;
    ensure!(
        meta.is_file()
            && !link.file_type().is_symlink()
            && crate::platform::nlink(&meta) == 1
            && meta.len() <= limit,
        "unsafe or oversized metadata"
    );
    let s = fs::read_to_string(path)?;
    Ok(s.strip_prefix('\u{feff}').unwrap_or(&s).to_string())
}

const META_LIMIT: u64 = 16 << 20;

fn within(path: &Path, root: &Path) -> Result<PathBuf> {
    let resolved = path
        .canonicalize()
        .map_err(|_| anyhow::anyhow!("caller path not found"))?;
    ensure!(resolved.starts_with(root), "path outside allowed root");
    Ok(resolved)
}

fn context(cfg: &Config, path: &str) -> Result<Vec<PathBuf>> {
    let root = cfg.root.canonicalize()?;
    ensure!(
        Path::new(path).is_absolute(),
        "absolute caller path required"
    );
    let base = within(Path::new(path), &root)?;
    let mut here = if base.is_dir() {
        base
    } else {
        base.parent().map(Path::to_path_buf).unwrap_or(root.clone())
    };
    let mut folders = Vec::new();
    while here != root {
        folders.push(here.clone());
        if here.join(".git").exists() {
            break;
        }
        match here.parent() {
            Some(p) => here = p.to_path_buf(),
            None => break,
        }
    }
    ensure!(
        !folders.is_empty(),
        "select a project below the workspace root"
    );
    Ok(folders)
}

fn rel_posix(path: &Path, base: &Path) -> Option<String> {
    path.strip_prefix(base).ok().map(|p| {
        p.components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/")
    })
}

fn pnpm(lock: &Path, folders: &[PathBuf], name: &str) -> Result<Map<String, Value>> {
    let raw: Value = serde_yaml_ng::from_str(&text(lock, META_LIMIT)?)?;
    let version = &raw["lockfileVersion"];
    let v = version
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| version.to_string());
    ensure!(v == "9.0", "only pnpm v9 lock format supported");
    for folder in folders {
        let importer = rel_posix(folder, lock.parent().unwrap()).unwrap_or_default();
        let importer = if importer.is_empty() {
            ".".to_string()
        } else {
            importer
        };
        if let Some(deps) = raw["importers"].get(&importer) {
            for group in ["dependencies", "optionalDependencies", "devDependencies"] {
                if let Some(dep) = deps[group].get(name) {
                    let ver = dep["version"]
                        .as_str()
                        .unwrap_or_default()
                        .split('(')
                        .next()
                        .unwrap_or_default()
                        .to_string();
                    ensure!(
                        PIN.is_match(&ver),
                        "unsupported pnpm alias or workspace link"
                    );
                    let key = rel_posix(
                        &folder.join("node_modules").join(name),
                        lock.parent().unwrap(),
                    )
                    .unwrap_or_default();
                    return Ok(Map::from_iter([(key, json!({"version": ver}))]));
                }
            }
            break;
        }
    }
    Ok(Map::new())
}

fn npm(folders: &[PathBuf], name: &str) -> Result<Map<String, Value>> {
    let lock = folders
        .iter()
        .flat_map(|p| LOCKS[0].1.iter().map(move |f| p.join(f)))
        .find(|p| p.is_file());
    let packages: Map<String, Value> = match &lock {
        Some(l) if l.file_name().is_some_and(|n| n == "pnpm-lock.yaml") => pnpm(l, folders, name)?,
        Some(l) => {
            let v: Value = serde_json::from_str(&text(l, META_LIMIT)?)?;
            v["packages"].as_object().cloned().unwrap_or_default()
        }
        None => Map::new(),
    };
    let top = folders.last().unwrap();
    let mut installed: Option<(PathBuf, PathBuf, Value)> = None;
    let mut locked: Option<(PathBuf, String, Value)> = None;
    for folder in folders {
        if folder.file_name().is_some_and(|n| n == "node_modules") {
            continue;
        }
        let candidate = folder.join("node_modules").join(name);
        if installed.is_none() && candidate.exists() {
            let target = within(&candidate, top)?;
            ensure!(
                target
                    .strip_prefix(top)?
                    .components()
                    .any(|c| c.as_os_str() == "node_modules"),
                "workspace links not indexed"
            );
            let meta: Value = serde_json::from_str(&text(&target.join("package.json"), 2 << 20)?)?;
            ensure!(
                meta["name"].as_str() == Some(name),
                "aliased dependency: cannot verify identity"
            );
            installed = Some((candidate.clone(), target, meta["version"].clone()));
        }
        if let (None, Some(l)) = (&locked, &lock) {
            if let Some(key) = rel_posix(&candidate, l.parent().unwrap()) {
                if let Some(entry) = packages.get(&key) {
                    let alias_ok = entry["name"].as_str().is_none_or(|n| n == name);
                    ensure!(
                        !entry["link"].as_bool().unwrap_or(false) && alias_ok,
                        "unresolved alias/link"
                    );
                    locked = Some((candidate.clone(), key, entry.clone()));
                }
            }
        }
        if installed.is_some() && locked.is_some() {
            break;
        }
    }
    if installed.is_none() && locked.is_none() {
        return Ok(Map::from_iter([("status".into(), json!("unresolved"))]));
    }
    let mut info = Map::new();
    info.insert(
        "lock".into(),
        lock.as_ref()
            .map_or(Value::Null, |l| json!(l.to_string_lossy())),
    );
    info.insert(
        "lock_key".into(),
        locked.as_ref().map_or(Value::Null, |l| json!(l.1)),
    );
    info.insert(
        "directory".into(),
        installed
            .as_ref()
            .map_or(Value::Null, |i| json!(i.1.to_string_lossy())),
    );
    if let Some(i) = &installed {
        ensure!(pin_ok(&i.2).is_some(), "invalid installed version");
    }
    if let Some(l) = &locked {
        ensure!(pin_ok(&l.2["version"]).is_some(), "invalid locked version");
    }
    if let (Some(i), Some(l)) = (&installed, &locked) {
        if i.0 != l.0 || i.2 != l.2["version"] {
            info.insert("status".into(), json!("conflict"));
            info.insert("installed".into(), i.2.clone());
            info.insert("locked".into(), l.2["version"].clone());
            return Ok(info);
        }
    }
    let entry = locked.as_ref().map(|l| l.2.clone()).unwrap_or(Value::Null);
    let version = installed
        .as_ref()
        .map(|i| i.2.clone())
        .unwrap_or_else(|| entry["version"].clone());
    let version = pin_ok(&version)
        .ok_or_else(|| anyhow::anyhow!("not an exact version"))?
        .to_string();
    let basis = match (&locked, &installed) {
        (Some(_), Some(_)) => "lock+installed",
        (_, Some(_)) => "installed_only",
        _ => "lock_only",
    };
    let url = format!(
        "https://registry.npmjs.org/{name}/-/{}-{version}.tgz",
        name.rsplit('/').next().unwrap()
    );
    if entry["resolved"].as_str() == Some(url.as_str())
        && entry["integrity"]
            .as_str()
            .is_some_and(|i| SHA512.is_match(i))
    {
        info.insert("archive".into(), json!(url));
        info.insert("integrity".into(), entry["integrity"].clone());
    }
    info.insert("version".into(), json!(version));
    info.insert("basis".into(), json!(basis));
    info.insert("status".into(), json!("resolved"));
    Ok(info)
}

fn normalize(name: &str) -> String {
    static RUN: LazyLock<Regex> = LazyLock::new(|| re(r"[-_.]+"));
    RUN.replace_all(name, "-").to_lowercase()
}

fn go_pins(source: &str, name: &str) -> Vec<String> {
    let mut block = String::new();
    let mut pins = Vec::new();
    for line in source.lines() {
        let mut words: Vec<&str> = line
            .split("//")
            .next()
            .unwrap_or("")
            .split_whitespace()
            .collect();
        if words.is_empty() {
            continue;
        }
        if words == [")"] {
            block.clear();
            continue;
        }
        if words.last() == Some(&"(") {
            block = words[0].to_string();
            continue;
        }
        let op = if block.is_empty() {
            words.remove(0).to_string()
        } else {
            block.clone()
        };
        if words.first().is_some_and(|w| w.trim_matches('"') == name) {
            if op == "replace" || op == "exclude" {
                return vec![];
            }
            if op == "require" && words.len() == 2 {
                pins.push(words[1].to_string());
            }
        }
    }
    pins
}

fn glob_dirs(parent: &Path, prefix: &str, suffix: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(prefix) && n.ends_with(suffix))
        })
        .collect();
    out.sort();
    out
}

fn python_location(
    lock: &Path,
    name: &str,
    version: &str,
) -> Result<Option<(PathBuf, BTreeSet<String>)>> {
    let venv = lock.parent().unwrap().join(".venv");
    if fs::symlink_metadata(&venv).is_ok_and(|m| m.file_type().is_symlink()) || !venv.is_dir() {
        return Ok(None);
    }
    let venv_real = venv.canonicalize()?;
    let mut matches = Vec::new();
    for pydir in glob_dirs(&venv.join("lib"), "python", "") {
        let site = pydir.join("site-packages");
        if !site.is_dir() || !site.canonicalize()?.starts_with(&venv_real) {
            continue;
        }
        for info in glob_dirs(&site, "", ".dist-info") {
            let meta = info.join("METADATA");
            if !meta.is_file() || meta.canonicalize()? != meta {
                continue;
            }
            if !normalize(info.file_name().unwrap().to_str().unwrap())
                .starts_with(&format!("{}-", normalize(name)))
            {
                continue;
            }
            let body = text(&meta, META_LIMIT)?;
            let field = |key: &str| {
                body.lines()
                    .find_map(|l| l.strip_prefix(&format!("{key}: ")).map(str::to_string))
            };
            if normalize(&field("Name").unwrap_or_default()) == normalize(name)
                && field("Version").as_deref() == Some(version)
            {
                let folder = site.join(normalize(name).replace('-', "_"));
                let record = info.join("RECORD");
                if folder.is_dir()
                    && !fs::symlink_metadata(&folder)?.file_type().is_symlink()
                    && record.is_file()
                {
                    let prefix = format!("{}/", folder.file_name().unwrap().to_str().unwrap());
                    let mut allowed = BTreeSet::new();
                    let data = text(&record, META_LIMIT)?;
                    for row in csv::ReaderBuilder::new()
                        .has_headers(false)
                        .flexible(true)
                        .from_reader(data.as_bytes())
                        .records()
                        .flatten()
                    {
                        if let Some(first) = row.get(0).filter(|f| f.starts_with(&prefix)) {
                            allowed.insert(first.split_once('/').unwrap().1.to_string());
                        }
                    }
                    if !allowed.is_empty() {
                        matches.push((folder, allowed));
                    }
                }
            }
        }
    }
    Ok(if matches.len() == 1 {
        matches.pop()
    } else {
        None
    })
}

fn resolve_locked(
    cfg: &Config,
    eco: &str,
    folders: &[PathBuf],
    name: &str,
) -> Result<Map<String, Value>> {
    let files = LOCKS.iter().find(|(e, _)| *e == eco).unwrap().1;
    let Some(lock) = folders
        .iter()
        .flat_map(|p| files.iter().map(move |f| p.join(f)))
        .find(|p| p.is_file())
    else {
        return Ok(Map::from_iter([
            ("status".into(), json!("unresolved")),
            ("reason".into(), json!("no supported lockfile")),
        ]));
    };
    let source = text(&lock, META_LIMIT)?;
    let rows: Vec<(String, Option<toml::Table>)> = match eco {
        "go" => go_pins(&source, name)
            .into_iter()
            .map(|v| (v, None))
            .collect(),
        "nuget" => {
            let v: Value = serde_json::from_str(&source)?;
            let mut out = Vec::new();
            for target in v["dependencies"]
                .as_object()
                .into_iter()
                .flat_map(|m| m.values())
            {
                for (key, row) in target.as_object().into_iter().flatten() {
                    if key.to_lowercase() == name.to_lowercase() {
                        if let Some(r) = row["resolved"].as_str() {
                            out.push((r.to_string(), None));
                        }
                    }
                }
            }
            out
        }
        _ => {
            let t: toml::Table = source.parse()?;
            let mut out = Vec::new();
            for p in t
                .get("package")
                .and_then(|p| p.as_array())
                .into_iter()
                .flatten()
            {
                let Some(row) = p.as_table() else { continue };
                let rn = row.get("name").and_then(|n| n.as_str()).unwrap_or_default();
                if rn == name || (eco == "python" && normalize(rn) == normalize(name)) {
                    let v = row
                        .get("version")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| anyhow::anyhow!("lock row without version"))?;
                    out.push((v.to_string(), Some(row.clone())));
                }
            }
            out
        }
    };
    let mut info = Map::new();
    info.insert("lock".into(), json!(lock.to_string_lossy()));
    info.insert("directory".into(), Value::Null);
    info.insert("basis".into(), json!("lock_only"));
    if rows.is_empty() {
        info.insert("status".into(), json!("unresolved"));
        return Ok(info);
    }
    let versions: BTreeSet<&String> = rows.iter().map(|r| &r.0).collect();
    ensure!(
        versions.iter().all(|v| LOCK_VERSION.is_match(v)),
        "invalid lock version"
    );
    if versions.len() != 1 || (rows.len() > 1 && (eco == "cargo" || eco == "python")) {
        info.insert("status".into(), json!("ambiguous"));
        info.insert("candidates".into(), json!(versions));
        return Ok(info);
    }
    let version = rows[0].0.clone();
    let mut directory: Option<PathBuf> = None;
    match eco {
        "cargo" => {
            let row = rows[0].1.as_ref().unwrap();
            let checksum = row
                .get("checksum")
                .and_then(|c| c.as_str())
                .unwrap_or_default();
            if row.get("source").and_then(|s| s.as_str())
                == Some("registry+https://github.com/rust-lang/crates.io-index")
                && checksum.len() == 64
                && checksum
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                info.insert(
                    "archive".into(),
                    json!(format!(
                        "https://static.crates.io/crates/{name}/{name}-{version}.crate"
                    )),
                );
                info.insert("integrity".into(), json!(format!("sha256-{checksum}")));
                for reg in glob_dirs(
                    &cfg.home.join(".cargo/registry/src"),
                    "index.crates.io-",
                    "",
                ) {
                    let p = reg.join(format!("{name}-{version}"));
                    if !p.is_dir() || p.canonicalize()? != p || !p.join("Cargo.toml").is_file() {
                        continue;
                    }
                    let manifest: toml::Table = text(&p.join("Cargo.toml"), META_LIMIT)?.parse()?;
                    let pkg = manifest.get("package").and_then(|p| p.as_table());
                    if pkg.and_then(|p| p.get("name")).and_then(|n| n.as_str()) == Some(name)
                        && pkg.and_then(|p| p.get("version")).and_then(|n| n.as_str())
                            == Some(version.as_str())
                    {
                        directory = Some(p);
                        break;
                    }
                }
            }
        }
        "python" => {
            if let Some((dir, allowed)) = python_location(&lock, name, &version)? {
                directory = Some(dir);
                info.insert("_allow".into(), json!(allowed));
            }
        }
        "nuget" => {
            let p = cfg
                .home
                .join(".nuget/packages")
                .join(name.to_lowercase())
                .join(version.to_lowercase());
            if p.is_dir()
                && p.canonicalize()? == p
                && p.join(format!("{}.nuspec", name.to_lowercase())).is_file()
            {
                directory = Some(p);
            }
        }
        _ => {
            info.insert(
                "basis".into(),
                json!("go.mod requirement only; MVS not evaluated"),
            );
            let module: String = name
                .chars()
                .flat_map(|c| {
                    if c.is_ascii_uppercase() {
                        vec!['!', c.to_ascii_lowercase()]
                    } else {
                        vec![c]
                    }
                })
                .collect();
            let p = cfg
                .home
                .join("go/pkg/mod")
                .join(format!("{module}@{version}"));
            let sums = lock.with_file_name("go.sum");
            let prefix = format!("{name} {version} h1:");
            if sums.is_file()
                && text(&sums, META_LIMIT)?
                    .lines()
                    .any(|l| l.starts_with(&prefix))
                && p.is_dir()
                && p.canonicalize()? == p
                && p.join("go.mod").is_file()
            {
                directory = Some(p);
            }
        }
    }
    if let Some(d) = directory {
        info.insert("directory".into(), json!(d.to_string_lossy()));
        if eco != "go" {
            info.insert("basis".into(), json!("lock+local_package"));
        }
    }
    info.insert("version".into(), json!(version));
    info.insert("status".into(), json!("resolved"));
    Ok(info)
}

fn terms_of(text: &str) -> Vec<String> {
    WORD.find_iter(text)
        .map(|m| m.as_str().to_string())
        .collect()
}

/// Dispatch one of `resolve_dependency`, `query_docs`, `query_source`.
pub fn call(cfg: &Config, tool: &str, args: &Value, fetch: Option<Fetch>) -> Result<Value> {
    ensure!(
        ["resolve_dependency", "query_docs", "query_source"].contains(&tool),
        "unknown tool"
    );
    let obj = args
        .as_object()
        .filter(|o| o.get("path").is_some_and(Value::is_string) && o.contains_key("package"));
    let Some(obj) = obj else {
        bail!("path and package required")
    };
    let mut fields = vec!["path", "package", "ecosystem"];
    let (mut terms, mut extra, mut limit, mut remote) = (vec![], vec![], 5usize, false);
    if tool != "resolve_dependency" {
        fields.extend(["query", "hints", "limit", "published"]);
        remote = match obj.get("published") {
            None => false,
            Some(v) => v
                .as_bool()
                .ok_or_else(|| anyhow::anyhow!("published must be boolean"))?,
        };
        let q = obj
            .get("query")
            .and_then(Value::as_str)
            .filter(|q| q.chars().count() <= 400);
        let Some(q) = q else {
            bail!("query required (max 400 characters)")
        };
        let mut seen = BTreeSet::new();
        terms = terms_of(q)
            .into_iter()
            .filter(|t| seen.insert(t.clone()))
            .take(12)
            .collect();
        ensure!(!terms.is_empty(), "supply search words or an API name");
        let hints: Vec<&str> = match obj.get("hints") {
            None => vec![],
            Some(Value::Array(a))
                if a.len() <= 6
                    && a.iter()
                        .all(|h| h.as_str().is_some_and(|s| HINT.is_match(s))) =>
            {
                a.iter().filter_map(Value::as_str).collect()
            }
            _ => bail!("invalid hints"),
        };
        extra = terms_of(&hints.join(" ")).into_iter().take(12).collect();
        limit = match obj.get("limit") {
            None => 5,
            Some(v) => {
                v.as_i64()
                    .filter(|l| (1..=10).contains(l))
                    .ok_or_else(|| anyhow::anyhow!("limit must be 1..10"))? as usize
            }
        };
    }
    ensure!(
        obj.keys().all(|k| fields.contains(&k.as_str())),
        "unknown option"
    );
    let name = obj["package"].as_str().unwrap_or_default();
    let folders = context(cfg, obj["path"].as_str().unwrap())?;
    let mut eco = obj
        .get("ecosystem")
        .and_then(Value::as_str)
        .unwrap_or("auto")
        .to_string();
    if eco == "auto" {
        eco = folders
            .iter()
            .find_map(|f| {
                LOCKS
                    .iter()
                    .find(|(_, files)| files.iter().any(|n| f.join(n).is_file()))
                    .map(|(e, _)| e.to_string())
            })
            .unwrap_or_else(|| "npm".into());
    }
    ensure!(
        LOCKS.iter().any(|(e, _)| *e == eco),
        "unsupported ecosystem"
    );
    let rule = match eco.as_str() {
        "npm" => &*NPM_NAME,
        "go" => &*GO_NAME,
        "cargo" => &*CARGO_NAME,
        _ => &*OTHER_NAME,
    };
    ensure!(
        !name.is_empty() && name.len() <= 180 && rule.is_match(name),
        "invalid package name"
    );
    let mut out = if eco == "npm" {
        npm(&folders, name)?
    } else {
        resolve_locked(cfg, &eco, &folders, name)?
    };
    out.insert("package".into(), json!(name));
    out.insert("ecosystem".into(), json!(eco));
    let allowed: Option<BTreeSet<String>> = out
        .remove("_allow")
        .map(serde_json::from_value)
        .transpose()?;
    if tool != "resolve_dependency" && out["status"] == "resolved" {
        let fetcher: Option<Fetch> = if remote {
            Some(fetch.unwrap_or(&default_fetch))
        } else {
            None
        };
        let bundle = |out: &Map<String, Value>| published(cfg, out, fetcher);
        return search(
            cfg,
            out,
            tool,
            &terms,
            &extra,
            limit,
            remote,
            allowed.as_ref(),
            &bundle,
        );
    }
    Ok(Value::Object(out))
}
