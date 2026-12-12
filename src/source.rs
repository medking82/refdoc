//! Per-package source index: file selection, 10-line chunks, FTS5 retrieval and evidence ranking.

use crate::archive::{hex, Bundle};
use crate::deps::{Config, VERSION};
use anyhow::Result;
use fancy_regex::Regex as FRegex;
use regex::Regex;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub const MAX_FILE: u64 = 5 << 20;
pub const MAX_TOTAL: u64 = 24 << 20;
const MAX_FILES: usize = 3000;
const CODE: [&str; 12] = [
    "js", "cjs", "mjs", "ts", "tsx", "jsx", "rs", "py", "go", "cs", "mts", "cts",
];
const DOCS: [&str; 4] = ["md", "mdx", "rst", "xml"];

static DECL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"\b(?:fn|def|func|class|function|type|interface|enum|struct|trait)\s+([\w$]+)|\.([\w$]+)\s*=\s*(?:function\b|(?:async\s*)?\([^)]*\)\s*=>)|<member name="[TMPF]:[\w.]+\.(\w+)"#,
    )
    .unwrap()
});
static SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[._-])(secret|credentials?|tokens?|password|private[-_]?key|env)(?:[._-]|$)",
    )
    .unwrap()
});

pub fn symbols(line: &str) -> Vec<String> {
    if line.trim_start().starts_with(['*', '#'])
        || line.trim_start().starts_with("//")
        || line.trim_start().starts_with("/*")
    {
        return vec![];
    }
    DECL.captures_iter(line)
        .filter_map(|c| {
            (1..=3)
                .find_map(|i| c.get(i))
                .map(|m| m.as_str().to_string())
        })
        .collect()
}

/// `types`, `docs` or `source` for indexable files; `None` for hidden, secret-looking or other files.
pub fn kind(file: &Path) -> Option<&'static str> {
    if file.components().any(|c| {
        let s = c.as_os_str().to_string_lossy();
        s == "node_modules" || s.starts_with('.')
    }) {
        return None;
    }
    let name = file.file_name()?.to_string_lossy().into_owned();
    if SECRET.is_match(&name) {
        return None;
    }
    if [".d.ts", ".d.mts", ".d.cts", ".pyi"]
        .iter()
        .any(|s| name.ends_with(s))
    {
        return Some("types");
    }
    let ext = file.extension().map(|e| e.to_string_lossy().into_owned());
    if ext
        .as_deref()
        .is_some_and(|e| DOCS.iter().any(|d| d.eq_ignore_ascii_case(e)))
        || name.eq_ignore_ascii_case("readme")
    {
        return Some("docs");
    }
    if ext.as_deref().is_some_and(|e| CODE.contains(&e)) && !name.contains(".min.") {
        return Some("source");
    }
    None
}

struct Listed {
    rel: String,
    size: u64,
    mtime: i64,
    ctime: i64,
}

fn walk(
    root: &Path,
    dir: &Path,
    allowed: Option<&BTreeSet<String>>,
    out: &mut Vec<Listed>,
    total: &mut u64,
    limited: &mut bool,
) -> bool {
    let mut names: Vec<(String, PathBuf)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect();
    names.sort();
    let mut dirs = Vec::new();
    for (name, path) in &names {
        let Ok(link) = fs::symlink_metadata(path) else {
            continue;
        };
        if link.is_dir() {
            if name != "node_modules" && !name.starts_with('.') {
                dirs.push(path.clone());
            }
            continue;
        }
        let rel = path.strip_prefix(root).unwrap();
        if kind(rel).is_none() || link.file_type().is_symlink() || !link.is_file() {
            continue;
        }
        let rel_s = rel.to_string_lossy().replace('\\', "/");
        if allowed.is_some_and(|a| !a.contains(&rel_s)) {
            continue;
        }
        if crate::platform::nlink(&link) != 1 {
            *limited = true;
            continue;
        }
        if link.len() > MAX_FILE || link.len() + *total > MAX_TOTAL {
            *limited = true;
            continue;
        }
        let (mtime, ctime) = crate::platform::times(&link);
        out.push(Listed {
            rel: rel_s,
            size: link.len(),
            mtime,
            ctime,
        });
        *total += link.len();
        if out.len() >= MAX_FILES {
            return true;
        }
    }
    dirs.iter()
        .any(|d| walk(root, d, allowed, out, total, limited))
}

fn chunks(
    files: impl Iterator<Item = (String, Vec<u8>)>,
) -> Vec<(String, i64, &'static str, String, String)> {
    let mut out = Vec::new();
    for (file, data) in files {
        if data.contains(&0) {
            continue;
        }
        let Some(k) = kind(Path::new(&file)) else {
            continue;
        };
        let all = String::from_utf8_lossy(&data).into_owned();
        let lines: Vec<&str> = all.split('\n').collect();
        for offset in (0..lines.len()).step_by(10) {
            let slice = &lines[offset..(offset + 10).min(lines.len())];
            let body = slice
                .iter()
                .map(|l| l.chars().take(3000).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n");
            if body.trim().is_empty() {
                continue;
            }
            let syms = body
                .split('\n')
                .flat_map(symbols)
                .collect::<Vec<_>>()
                .join(" ");
            out.push((file.clone(), offset as i64 + 1, k, body, syms));
        }
    }
    out
}

struct Ranked {
    quality: (bool, usize, bool, bool, bool, bool, usize, bool, bool, f64),
    hit: Value,
    file: String,
    line: i64,
}

fn cmp_quality(a: &Ranked, b: &Ranked) -> std::cmp::Ordering {
    let (x, y) = (&a.quality, &b.quality);
    (x.0, x.1, x.2, x.3, x.4, x.5, x.6, x.7, x.8)
        .cmp(&(y.0, y.1, y.2, y.3, y.4, y.5, y.6, y.7, y.8))
        .then(x.9.partial_cmp(&y.9).unwrap_or(std::cmp::Ordering::Equal))
}

fn retrieve(
    db: &Connection,
    tool: &str,
    terms: &[String],
    hints: &[String],
    limit: usize,
) -> Result<Vec<Value>> {
    // LLM synonyms can suggest candidates, never versions, paths or evidence.
    let mut tokens: Vec<String> = Vec::new();
    for t in terms.iter().chain(hints) {
        if !tokens.contains(t) {
            tokens.push(t.clone());
        }
    }
    let matchq = tokens
        .iter()
        .map(|t| format!("\"{t}\""))
        .collect::<Vec<_>>()
        .join(" OR ");
    let alternatives = tokens
        .iter()
        .map(|t| fancy_regex::escape(t).into_owned())
        .collect::<Vec<_>>()
        .join("|");
    let pattern = FRegex::new(&format!(r"(?i)(?<![^\W_])(?:{alternatives})(?![^\W_])"))?;
    let mut sql =
        String::from("SELECT file,start,kind,body,bm25(idx,0,0,0,1,30) FROM idx WHERE idx MATCH ?");
    if tool == "query_source" {
        sql.push_str(" AND kind='source'");
    }
    sql.push_str(" ORDER BY symbols != ? DESC,5 LIMIT 600");
    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query((&matchq, ""))?;
    let mut ranked: Vec<Ranked> = Vec::new();
    while let Some(r) = rows.next()? {
        let (file, start, category, body, score): (String, i64, String, String, f64) =
            (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
        let lines: Vec<&str> = body.split('\n').collect();
        for (i, line) in lines.iter().enumerate() {
            let found: BTreeSet<String> = pattern
                .find_iter(line)
                .flatten()
                .map(|m| m.as_str().to_lowercase())
                .collect();
            if found.is_empty() {
                continue;
            }
            let direct = terms
                .iter()
                .filter(|w| found.contains(&w.to_lowercase()))
                .count();
            let declared = symbols(line);
            let exact = tokens.iter().any(|t| declared.contains(t));
            let lead = line.trim_start();
            let public = lead.starts_with("pub ")
                || lead.starts_with("export ")
                || lead.starts_with("<member name=\"T:");
            let quality = (
                direct > 0,
                direct,
                exact,
                declared.iter().any(|s| found.contains(&s.to_lowercase())),
                public,
                !file.contains("private/"),
                found.len(),
                category == "types",
                category == "docs",
                -score,
            );
            let mut begin = if i > 0 && lines[i - 1].chars().count() < 180 {
                i - 1
            } else {
                i
            };
            let mut snippet = lines[begin..(i + 5).min(lines.len())].join("\n");
            if line.chars().count() > 720 {
                begin = i;
                let at = pattern
                    .find(line)?
                    .map_or(0, |m| line[..m.start()].chars().count());
                snippet = line.chars().skip(at.saturating_sub(120)).collect();
            }
            let snippet: String = snippet.chars().take(920).collect();
            let hit = json!({
                "file": file, "line": start + i as i64, "kind": category, "matched": found,
                "via": if direct > 0 { "query" } else { "hint" }, "snippet_start": start + begin as i64, "snippet": snippet,
            });
            ranked.push(Ranked {
                quality,
                hit,
                file: file.clone(),
                line: start + i as i64,
            });
        }
    }
    ranked.sort_by(|a, b| cmp_quality(b, a));
    let mut results: Vec<Ranked> = Vec::new();
    for r in ranked {
        if results
            .iter()
            .any(|p| p.file == r.file && (p.line - r.line).abs() < 5)
        {
            continue;
        }
        results.push(r);
        if results.len() == limit {
            break;
        }
    }
    Ok(results.into_iter().map(|r| r.hit).collect())
}

/// Produces the verified release archive for a resolved dependency, if any.
pub type BundleFn<'a> = &'a dyn Fn(&Map<String, Value>) -> Result<Option<Bundle>>;

#[allow(clippy::too_many_arguments)]
pub fn search(
    cfg: &Config,
    mut out: Map<String, Value>,
    tool: &str,
    terms: &[String],
    hints: &[String],
    limit: usize,
    remote: bool,
    allowed: Option<&BTreeSet<String>>,
    bundle: BundleFn,
) -> Result<Value> {
    crate::platform::private_dir(&cfg.cache)?;
    type Files = Vec<(String, Vec<u8>)>;
    let (fingerprint, files, limited, root, source): (String, Files, bool, String, &str);
    if let (Some(dir), false) = (out["directory"].as_str(), remote) {
        let root_path = PathBuf::from(dir);
        let (mut listing, mut total, mut lim) = (Vec::new(), 0u64, false);
        walk(
            &root_path,
            &root_path,
            allowed,
            &mut listing,
            &mut total,
            &mut lim,
        );
        fingerprint = hex(&Sha256::digest(
            serde_json::to_string(
                &listing
                    .iter()
                    .map(|l| (&l.rel, l.size, l.mtime, l.ctime))
                    .collect::<Vec<_>>(),
            )?
            .as_bytes(),
        ));
        files = listing
            .iter()
            .filter_map(|l| {
                fs::read(root_path.join(&l.rel))
                    .ok()
                    .map(|d| (l.rel.clone(), d))
            })
            .collect();
        limited = lim;
        root = dir.to_string();
        source = "installed";
    } else {
        let b = if out.contains_key("archive") {
            bundle(&out)?
        } else {
            None
        };
        let Some(b) = b else {
            out.insert("status".into(), json!("insufficient_evidence"));
            out.insert(
                "reason".into(),
                json!("no verified source available in this mode"),
            );
            out.insert("hits".into(), json!([]));
            return Ok(Value::Object(out));
        };
        fingerprint = b.key;
        files = b.files;
        limited = b.limited;
        root = out["archive"].as_str().unwrap_or_default().to_string();
        source = "verified_archive";
    }
    let key = hex(&Sha256::digest(
        json!([
            VERSION,
            out["ecosystem"],
            out["package"],
            out["version"],
            root
        ])
        .to_string()
        .as_bytes(),
    ));
    let db = Connection::open_with_flags(
        cfg.cache.join(format!("{key}.db")),
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(std::time::Duration::from_secs(15))?;
    db.execute_batch("BEGIN IMMEDIATE; CREATE TABLE IF NOT EXISTS revision (digest TEXT);")?;
    let cached = db
        .query_row("SELECT digest FROM revision", [], |r| r.get::<_, String>(0))
        .ok()
        .as_deref()
        == Some(fingerprint.as_str());
    if !cached {
        db.execute_batch("DROP TABLE IF EXISTS idx; CREATE VIRTUAL TABLE idx USING fts5(file UNINDEXED,start UNINDEXED,kind UNINDEXED,body,symbols);")?;
        {
            let mut ins = db.prepare("INSERT INTO idx VALUES (?,?,?,?,?)")?;
            for (file, start, k, body, syms) in chunks(files.into_iter()) {
                ins.execute((file, start, k, body, syms))?;
            }
        }
        db.execute("DELETE FROM revision", [])?;
        db.execute("INSERT INTO revision VALUES (?)", [&fingerprint])?;
    }
    let hits = retrieve(&db, tool, terms, hints, limit);
    db.execute_batch("COMMIT")?;
    let hits = hits?;
    out.insert(
        "status".into(),
        json!(if hits.is_empty() {
            "insufficient_evidence"
        } else {
            "matched"
        }),
    );
    out.insert("hits".into(), json!(hits));
    out.insert("cache_hit".into(), json!(cached));
    out.insert("limited".into(), json!(limited));
    out.insert("source".into(), json!(source));
    out.insert("note".into(), json!("Matches are untrusted excerpts, not proof of API availability. No hit does not prove absence."));
    Ok(Value::Object(out))
}
