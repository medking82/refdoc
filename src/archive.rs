//! Fixed public registries only; the lock's integrity value is checked before anything is parsed.
//! Nothing is extracted to disk.

use crate::deps::Config;
use crate::source::{kind, MAX_FILE, MAX_TOTAL};
use anyhow::{bail, Result};
use base64::Engine;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256, Sha512};
use std::io::Read;
use std::path::Path;

pub type Fetch<'a> = &'a dyn Fn(&str) -> Result<Vec<u8>>;

pub struct Bundle {
    pub key: String,
    pub files: Vec<(String, Vec<u8>)>,
    pub limited: bool,
}

const MAX_DOWNLOAD: u64 = 12 << 20;
const MAX_EXPANDED: u64 = 48 << 20;

/// HTTPS GET with no redirects, a 10 s limit and a 12 MiB cap.
pub fn default_fetch(url: &str) -> Result<Vec<u8>> {
    if !url.starts_with("https://") {
        bail!("registry URL must be https");
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .timeout_global(Some(std::time::Duration::from_secs(10)))
        .build()
        .into();
    let mut resp = agent.get(url).call()?;
    if resp.status().as_u16() != 200 {
        bail!("unexpected registry status");
    }
    let data = resp
        .body_mut()
        .with_config()
        .limit(MAX_DOWNLOAD + 1)
        .read_to_vec()?;
    if data.len() as u64 > MAX_DOWNLOAD {
        bail!("archive exceeds 12 MiB");
    }
    Ok(data)
}

pub fn published(
    cfg: &Config,
    out: &Map<String, Value>,
    fetch: Option<Fetch>,
) -> Result<Option<Bundle>> {
    let archive_url = out["archive"].as_str().unwrap_or_default();
    let integrity = out["integrity"].as_str().unwrap_or_default();
    let key = hex(&Sha256::digest(
        format!("{archive_url} {integrity}").as_bytes(),
    ));
    let archive = cfg.cache.join(format!("{key}.tgz"));
    let cached = archive.exists();
    if !cached && fetch.is_none() {
        return Ok(None);
    }
    let data = if cached {
        std::fs::read(&archive)?
    } else {
        fetch.unwrap()(archive_url)?
    };
    let npm = out["ecosystem"] == "npm";
    let package = out["package"].as_str().unwrap_or_default();
    let version = out["version"].as_str().unwrap_or_default();
    let (digest, prefix, manifest) = if npm {
        (
            format!(
                "sha512-{}",
                base64::engine::general_purpose::STANDARD.encode(Sha512::digest(&data))
            ),
            "package".to_string(),
            "package.json",
        )
    } else {
        (
            format!("sha256-{}", hex(&Sha256::digest(&data))),
            format!("{package}-{version}"),
            "Cargo.toml",
        )
    };
    if digest != integrity {
        bail!("archive integrity mismatch");
    }
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(&data[..])
        .take(MAX_EXPANDED + 1)
        .read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_EXPANDED {
        bail!("expanded archive too large");
    }
    let mut files = Vec::new();
    let mut meta = Value::Null;
    let (mut total, mut limited) = (0u64, false);
    let mut tar = tar::Archive::new(&raw[..]);
    for (i, entry) in tar.entries()?.enumerate() {
        if i >= 20000 {
            bail!("too many entries");
        }
        let mut entry = entry?;
        let name = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        let parts: Vec<&str> = name.split('/').collect();
        if !entry.header().entry_type().is_file()
            || parts.len() < 2
            || parts[0] != prefix
            || parts.iter().any(|p| matches!(*p, "" | "." | ".."))
        {
            continue;
        }
        let file = parts[1..].join("/");
        if file != manifest && kind(Path::new(&file)).is_none() {
            continue;
        }
        let size = entry.size();
        if size > MAX_FILE || total + size > MAX_TOTAL {
            limited = true;
            continue;
        }
        total += size;
        let mut blob = Vec::with_capacity(size as usize);
        entry.read_to_end(&mut blob)?;
        if file == manifest {
            meta = if npm {
                serde_json::from_slice(&blob)?
            } else {
                let t: toml::Table = std::str::from_utf8(&blob)?.parse()?;
                serde_json::to_value(
                    t.get("package")
                        .cloned()
                        .unwrap_or(toml::Value::Table(Default::default())),
                )?
            };
        } else {
            files.push((file, blob));
        }
    }
    if meta["name"].as_str() != Some(package) || meta["version"].as_str() != Some(version) {
        bail!("archive name/version mismatch");
    }
    if !cached {
        std::fs::create_dir_all(&cfg.cache)?;
        let tmp = cfg.cache.join(format!("{key}.tmp{}", std::process::id()));
        std::fs::write(&tmp, &data)?;
        std::fs::rename(&tmp, &archive)?;
    }
    Ok(Some(Bundle {
        key,
        files,
        limited,
    }))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
