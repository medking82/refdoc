//! Sidecar FTS5 index derived from the shared documentation snapshot.
//!
//! The official snapshot stays untouched (it is shared with the Python updater). The sidecar adds
//! what its tokenizer cannot: Porter stemming, camelCase parts, and URL path words as a column.

use crate::text::{expand_for_index, url_words};
use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use std::path::{Path, PathBuf};

/// Indexed token for a product id, so the product restriction is a posting-list intersection.
pub fn site_token(site: &str) -> String {
    format!("site{}", site.replace(|c: char| !c.is_alphanumeric(), ""))
}

pub fn index_path(db: &Path) -> PathBuf {
    db.with_file_name("refdoc-index.sqlite")
}

fn open_ro(path: &Path) -> Result<Connection> {
    Ok(Connection::open_with_flags(
        crate::platform::ro_uri(path),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?)
}

fn fnv(h: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *h ^= *b as u64;
        *h = h.wrapping_mul(0x100000001b3);
    }
}

/// Hash of every indexed page digest: changes exactly when searchable content changes.
pub fn fingerprint(official: &Connection) -> Result<String> {
    let mut h = 0xcbf29ce484222325u64;
    let mut stmt = official.prepare("SELECT id, digest FROM indexed ORDER BY id")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        fnv(&mut h, &r.get::<_, i64>(0)?.to_le_bytes());
        fnv(&mut h, r.get::<_, String>(1)?.as_bytes());
    }
    Ok(format!("v3-{h:016x}"))
}

static READY: std::sync::Mutex<Option<(std::time::Instant, PathBuf, bool)>> =
    std::sync::Mutex::new(None);

/// True when the sidecar exists and matches the current official snapshot (cached for 20 s).
pub fn ready(official_path: &Path) -> bool {
    if let Some((at, p, ok)) = READY.lock().unwrap().as_ref() {
        if *ok && p == official_path && at.elapsed().as_secs() < 20 {
            return true;
        }
    }
    let ok = ready_uncached(official_path);
    *READY.lock().unwrap() = Some((std::time::Instant::now(), official_path.to_path_buf(), ok));
    ok
}

pub fn ready_uncached(official_path: &Path) -> bool {
    let idx = index_path(official_path);
    let check = || -> Result<bool> {
        let official = open_ro(official_path)?;
        let side = open_ro(&idx)?;
        let want = fingerprint(&official)?;
        let have: String =
            side.query_row("SELECT v FROM meta WHERE k='fingerprint'", [], |r| r.get(0))?;
        Ok(want == have)
    };
    idx.exists() && check().unwrap_or(false)
}

/// Rebuild the sidecar atomically; returns the number of indexed sections.
pub fn build(official_path: &Path) -> Result<usize> {
    let official = open_ro(official_path)?;
    let fp = fingerprint(&official)?;
    let target = index_path(official_path);
    let tmp = target.with_extension(format!("tmp{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut side = Connection::open(&tmp).context("create sidecar")?;
    side.execute_batch(
        "PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF;
         CREATE TABLE meta(k TEXT PRIMARY KEY, v TEXT);
         CREATE VIRTUAL TABLE idx USING fts5(title, path, section, body, site, page UNINDEXED,
             summary, tokenize='porter unicode61 remove_diacritics 2');",
    )?;
    // A page's summary belongs to every section of it, like its title.
    let mut summaries: std::collections::HashMap<i64, String> = std::collections::HashMap::new();
    {
        let mut stmt = official.prepare(
            "SELECT parts.page, parts.section, parts.body FROM parts \
             WHERE parts.section='' AND substr(parts.body,1,16)='```json metadata'",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let s = crate::text::summary(&r.get::<_, String>(1)?, &r.get::<_, String>(2)?);
            if !s.is_empty() {
                summaries.entry(r.get(0)?).or_insert(s);
            }
        }
    }
    let tx = side.transaction()?;
    let mut count = 0usize;
    {
        let mut ins =
            tx.prepare("INSERT INTO idx(rowid,title,path,section,body,site,page,summary) VALUES(?,?,?,?,?,?,?,?)")?;
        let mut stmt = official.prepare(
            "SELECT parts.rowid, p.site, p.url, parts.title, parts.section, parts.body, p.rowid \
             FROM parts JOIN pages p ON p.rowid=parts.page JOIN indexed i ON i.id=p.rowid",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let (id, site, url, title, section, body): (
                i64,
                String,
                String,
                String,
                String,
                String,
            ) = (
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            );
            let page: i64 = r.get(6)?;
            ins.execute((
                id,
                expand_for_index(&title),
                url_words(&url).join(" "),
                expand_for_index(&section),
                expand_for_index(&body),
                site_token(&site),
                page,
                summaries
                    .get(&page)
                    .map_or(String::new(), |s| expand_for_index(s)),
            ))?;
            count += 1;
        }
    }
    tx.execute("INSERT INTO meta VALUES('fingerprint', ?)", [&fp])?;
    tx.execute_batch("CREATE VIRTUAL TABLE vocab USING fts5vocab(idx, 'row')")?;
    tx.commit()?;
    drop(side);
    std::fs::rename(&tmp, &target)?;
    Ok(count)
}
