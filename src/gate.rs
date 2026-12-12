//! One-use, local-first documentation fallback through the machine's Magpie hub.
//!
//! Port of magpie-docs `gate.py`. A local miss (dependency docs or the official snapshot) issues a
//! receipt valid for 15 minutes. `supplement` spends that receipt once, re-checks local evidence
//! first, enforces a per-host daily budget and stops for the day on a quota reply. The SQLite
//! schema (`gate.sqlite`: tickets, budget) and lock file are shared with the Python gate.

use crate::deps::{self, Config};
use crate::{search, Query, CATALOGS};
use anyhow::{bail, ensure, Result};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const HUB: &str = "http://127.0.0.1:3425/mcp/magpie/hub";
/// Per host, per UTC day; counts both resolution and retrieval.
pub const BUDGET: i64 = 10;
pub const NEXT: &str = "Check matching official docs or upstream tag first. Only if insufficient and the name and query are public, use context7_supplement within 15 minutes.";

const LABELS: [(&str, &str); 14] = [
    ("claude", "Claude Code"),
    ("claude-api", "Anthropic Claude API"),
    ("codex", "OpenAI Codex"),
    ("aistor", "MinIO AIStor"),
    ("redis", "Redis"),
    ("directus", "Directus"),
    ("shopify", "Shopify"),
    ("nextjs", "Next.js"),
    ("rust", "Rust"),
    ("python", "Python"),
    ("typescript", "TypeScript"),
    ("antigravity", "Google Antigravity"),
    ("deepseek", "DeepSeek"),
    ("jev", "TypeSafe Jev"),
];
const ALIASES: [(&str, &str); 12] = [
    ("@anthropic-ai/claude-code", "claude"),
    ("@anthropic-ai/sdk", "claude-api"),
    ("next", "nextjs"),
    ("next.js", "nextjs"),
    ("@directus/sdk", "directus"),
    ("@shopify/shopify-api", "shopify"),
    ("anthropic", "claude-api"),
    ("@openai/codex", "codex"),
    ("@openai/codex-sdk", "codex"),
    ("agy", "antigravity"),
    ("typesafe-sdk", "jev"),
    ("typesafe-ai", "jev"),
];

fn re(p: &str) -> Regex {
    Regex::new(p).unwrap()
}

static QUOTA: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b429\b|quota (?:has been )?(?:exceeded|reached|exhausted)|(?:exceeded|reached|exhausted|used up) [^\n]{0,65}\b(?:quota|limit|credits)\b|(?:monthly|rate|usage|request|api)[ _-]+limit(?:[ _-]+(?:exceeded|reached|exhausted|error)|ed)\b|too many requests|out of credits",
    )
});
static NOTICE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)^\s*(?:error\b|you\b|your\b|(?:http )?429\b|(?:monthly|usage|request|api|rate) limit\b|too many requests|quota\b|out of credits)",
    )
});
static TOKEN: LazyLock<Regex> = LazyLock::new(|| re(r"^[a-f0-9]{32}$"));
static SOURCE: LazyLock<Regex> =
    LazyLock::new(|| re(r"^https://([A-Za-z0-9.-]+\.[A-Za-z]{2,})/[^\s?#]{0,500}$"));
static PUBLIC_QUERY: LazyLock<Regex> = LazyLock::new(|| re(r"^[\w .:+?#/-]{1,180}$"));
static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
    // Token prefixes must start a word, so `task-` or `disk-` are not mistaken for keys.
    re(concat!(
        r"(?i)(?:https?:|/home/|/users/|bearer |ctx7sk|[a-z0-9]{32,}|akia[0-9a-z]{16}|aiza[0-9a-z_-]{20,}",
        r"|(?:^|[^a-z0-9])(?:s",
        r"k-|s",
        r"k_(?:live|test)_|rk_(?:live|test)_|gh[pousr]_|xox[abprs]-))"
    ))
});
static LIBRARY_ID: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)(?:library ID|context7 ID)\s*:\s*`?(/[\w.-]+/[\w.-]+(?:/[\w.-]+)?)"));

/// Hub call: (`resolve-library-id` | `query-docs`, arguments) -> MCP tool result.
pub type Remote<'a> = &'a dyn Fn(&str, &Value) -> Result<Value>;

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn open_db(cfg: &Config) -> Result<Connection> {
    crate::platform::private_dir(&cfg.cache)?;
    let db = Connection::open(cfg.cache.join("gate.sqlite"))?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS tickets(token TEXT PRIMARY KEY, expires INTEGER, payload TEXT);
         CREATE TABLE IF NOT EXISTS budget(day INTEGER PRIMARY KEY, used INTEGER, blocked INTEGER);",
    )?;
    db.execute("DELETE FROM tickets WHERE expires<=?", [now()])?;
    Ok(db)
}

fn issue(db: &Connection, payload: &Value) -> Result<String> {
    let mut raw = [0u8; 16];
    getrandom::fill(&mut raw).map_err(|e| anyhow::anyhow!("no secure random source: {e}"))?;
    let token = crate::archive::hex(&raw);
    db.execute(
        "INSERT INTO tickets VALUES(?,?,?)",
        (&token, now() as i64 + 900, payload.to_string()),
    )?;
    Ok(token)
}

fn official_db(cfg: &Config) -> std::path::PathBuf {
    cfg.cache.join("official.sqlite")
}

fn official(cfg: &Config, args: &Value) -> Result<Value> {
    let q: Query = serde_json::from_value(args.clone())
        .map_err(|_| anyhow::anyhow!("supply one official product and known arguments"))?;
    search(&q, &official_db(cfg))
}

fn lookup(cfg: &Config, tool: &str, args: &Value) -> Result<Value> {
    if tool == "query_official" {
        return official(cfg, args);
    }
    let mut out = deps::call(cfg, tool, args, None)?;
    let status = out["status"].as_str().unwrap_or_default();
    if tool != "query_docs" || !matches!(status, "insufficient_evidence" | "unresolved") {
        return Ok(out);
    }
    let name = args["package"].as_str().unwrap_or_default().to_lowercase();
    let product = ALIASES
        .iter()
        .find(|(k, _)| *k == name)
        .map_or(name.as_str(), |(_, v)| v);
    if CATALOGS.iter().any(|(p, _)| *p == product) {
        let q = Query {
            product: product.to_string(),
            products: vec![],
            query: args["query"].as_str().unwrap_or_default().to_string(),
            hints: args
                .get("hints")
                .cloned()
                .map(serde_json::from_value)
                .transpose()?
                .unwrap_or_default(),
            limit: 5,
            max_tokens: None,
        };
        out["official"] = search(&q, &official_db(cfg))?;
    }
    Ok(out)
}

fn missing(out: &Value) -> bool {
    let mut candidate = out.get("official").unwrap_or(out);
    if candidate["status"] == "not_indexed" {
        candidate = out;
    }
    match candidate["status"].as_str() {
        Some("insufficient_evidence" | "unresolved") => true,
        Some("matched") => candidate["hits"]
            .as_array()
            .is_some_and(|h| !h.is_empty() && h.iter().all(|x| truthy(&x["stale"]))),
        _ => false,
    }
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Local tools; a miss of `query_docs` / `query_official` carries a one-use receipt.
pub fn local(cfg: &Config, tool: &str, args: &Value) -> Result<Value> {
    ensure!(
        [
            "query_official",
            "resolve_dependency",
            "query_docs",
            "query_source"
        ]
        .contains(&tool),
        "unknown tool"
    );
    let mut result = lookup(cfg, tool, args)?;
    // Cross-product misses get no receipt: Context7 needs one named library, so retry with `product`.
    let single = tool == "query_docs"
        || args
            .get("product")
            .and_then(Value::as_str)
            .is_some_and(|p| !p.is_empty());
    if single && missing(&result) {
        // Never forward a path, code, hint, URL or private name automatically.
        let db = open_db(cfg)?;
        let version = result.get("version").cloned().unwrap_or(Value::Null);
        result["receipt"] = json!(issue(
            &db,
            &json!({"tool": tool, "args": args, "version": version})
        )?);
        result["next"] = json!(NEXT);
    }
    Ok(result)
}

/// POST one JSON-RPC `tools/call` to the loopback hub: no proxy, no redirects, 22 s, 2 MB cap.
pub fn hub(action: &str, args: &Value) -> Result<Value> {
    let req = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                     "params": {"name": format!("context7__{action}"), "arguments": args}});
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(22)))
        .build()
        .into();
    let mut resp = agent
        .post(HUB)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2025-06-18")
        .send(req.to_string())?;
    match resp.status().as_u16() {
        429 => return Ok(json!({"isError": true, "content": [{"text": "HTTP 429"}]})),
        200..=299 => {}
        s => bail!("hub HTTP {s}"),
    }
    let data = resp
        .body_mut()
        .with_config()
        .limit(2_000_001)
        .read_to_vec()?;
    ensure!(data.len() <= 2_000_000, "oversized hub response");
    let raw = String::from_utf8(data)?;
    // A stream may carry notifications before the reply: take the data line answering id 1.
    let events: Vec<Value> = raw
        .lines()
        .filter_map(|s| s.strip_prefix("data:"))
        .filter_map(|s| serde_json::from_str(s.trim()).ok())
        .collect();
    let msg: Value = match events.iter().find(|m| m["id"] == 1).or(events.first()) {
        Some(m) => m.clone(),
        None => serde_json::from_str(&raw)?,
    };
    if msg["id"] != 1 || msg.get("error").is_some() {
        let err = msg
            .get("error")
            .map_or_else(|| "hub error".to_string(), |e| e.to_string());
        return Ok(json!({"isError": true, "content": [{"text": err}]}));
    }
    Ok(msg["result"].clone())
}

fn blocked() -> Value {
    json!({"status": "quota_blocked", "retry": false})
}

fn unavailable() -> Value {
    json!({"status": "upstream_unavailable", "retry": false})
}

/// Joined text of an MCP tool result; `None` where the Python gate would raise.
fn reply_text(reply: &Value) -> Option<String> {
    let obj = reply.as_object()?;
    let parts = match obj.get("content") {
        None => return Some(String::new()),
        Some(Value::Array(a)) => a,
        Some(Value::String(s)) if s.is_empty() => return Some(String::new()),
        Some(_) => return None,
    };
    let mut out = Vec::new();
    for c in parts {
        match c.as_object()?.get("text") {
            None => out.push(""),
            Some(Value::String(s)) => out.push(s.as_str()),
            Some(_) => return None,
        }
    }
    Some(out.join("\n"))
}

fn head(text: &str, n: usize) -> &str {
    text.char_indices().nth(n).map_or(text, |(i, _)| &text[..i])
}

/// Spend one receipt on a Context7 lookup. `remote` = `None` uses the real hub.
pub fn supplement(cfg: &Config, options: &Value, remote: Option<Remote>) -> Result<Value> {
    let Some(opts) = options.as_object() else {
        bail!("confirm only public documentation terms")
    };
    let allowed = ["public", "receipt", "official_checked", "libraryId"];
    ensure!(
        opts.keys().all(|k| allowed.contains(&k.as_str()))
            && opts.get("public") == Some(&Value::Bool(true)),
        "confirm only public documentation terms"
    );
    let token = opts
        .get("receipt")
        .and_then(Value::as_str)
        .filter(|t| TOKEN.is_match(t));
    let Some(token) = token else {
        bail!("local miss receipt required")
    };
    let src = opts
        .get("official_checked")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let host = SOURCE.captures(src).map(|c| c[1].to_lowercase());
    ensure!(
        host.is_some_and(|h| h != "context7.com" && !h.ends_with(".context7.com")),
        "supply the official page or tag already checked"
    );

    let db = open_db(cfg)?;
    let lock = crate::platform::lock_file(&cfg.cache.join("gate.lock"))?;
    // Concurrent agents usually hold the lock only for a fast local check: wait up to 3 s before
    // answering busy (a hub call can hold it longer; then busy is the right answer).
    let mut locked = crate::platform::try_lock(&lock)?;
    for _ in 0..60 {
        if locked {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
        locked = crate::platform::try_lock(&lock)?;
    }
    if !locked {
        return Ok(json!({"status": "busy", "retry": false}));
    }
    let row: Option<String> = db
        .query_row(
            "SELECT payload FROM tickets WHERE token=? AND expires>?",
            (token, now()),
            |r| r.get(0),
        )
        .optional()?;
    let Some(row) = row else {
        bail!("expired, used or unknown receipt")
    };
    let payload: Value = serde_json::from_str(&row)?;
    let args = &payload["args"];
    let name = match args.get("product").and_then(Value::as_str) {
        Some(p) => LABELS
            .iter()
            .find(|(k, _)| *k == p)
            .map(|(_, v)| v.to_string())
            .unwrap_or_default(),
        None => args["package"].as_str().unwrap_or_default().to_string(),
    };
    let query = args["query"].as_str().unwrap_or_default();
    ensure!(
        PUBLIC_QUERY.is_match(query) && !PRIVATE.is_match(&format!("{name} {query}")),
        "use public short API terms, not paths, secrets or code"
    );
    let (action, mut request) =
        if let Some(candidates) = payload.get("candidates").and_then(Value::as_array) {
            let choice = opts.get("libraryId");
            ensure!(
                choice.is_some_and(|c| candidates.contains(c))
                    && payload["source"].as_str() == Some(src),
                "select one returned library ID and the same source"
            );
            ("query-docs", json!({"libraryId": choice, "query": query}))
        } else {
            ensure!(
                !opts.contains_key("libraryId"),
                "resolve with the first receipt before selecting a library"
            );
            (
                "resolve-library-id",
                json!({"libraryName": name, "query": query}),
            )
        };
    if action == "query-docs" && truthy(&payload["version"]) {
        request["version"] = payload["version"].clone();
    }
    db.execute("DELETE FROM tickets WHERE token=?", [token])?;

    // A newly installed dependency or refreshed snapshot supersedes the miss.
    let tool = payload["tool"].as_str().unwrap_or_default();
    let check = lookup(cfg, tool, args)?;
    if !missing(&check) || check.get("version").unwrap_or(&Value::Null) != &payload["version"] {
        let status = if check["status"] == "matched" {
            "local_hit"
        } else {
            "recheck_local"
        };
        return Ok(json!({"status": status, "local": check}));
    }
    let day = (now() / 86400.0).floor() as i64;
    db.execute("INSERT OR IGNORE INTO budget VALUES(?,0,0)", [day])?;
    let (used, stop): (i64, i64) =
        db.query_row("SELECT used,blocked FROM budget WHERE day=?", [day], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    if stop != 0 || used >= BUDGET {
        return Ok(blocked());
    }
    db.execute("UPDATE budget SET used=used+1 WHERE day=?", [day])?;

    let reply = match remote {
        Some(f) => f(action, &request),
        None => hub(action, &request),
    };
    let Ok(reply) = reply else {
        return Ok(unavailable());
    };
    let Some(text) = reply_text(&reply) else {
        return Ok(unavailable());
    };
    let is_error = truthy(&reply["isError"]);
    let notice = NOTICE.is_match(&text) && text.chars().count() < 1800;
    if QUOTA.is_match(head(&text, 800)) && (is_error || notice) {
        db.execute(
            "INSERT INTO budget VALUES(?,0,1) ON CONFLICT(day) DO UPDATE SET blocked=1",
            [day],
        )?;
        return Ok(blocked());
    }
    if is_error || text.is_empty() {
        return Ok(unavailable());
    }
    let content = head(&text, 24000);
    let mut result = Map::new();
    result.insert("status".into(), json!("supplemental"));
    result.insert("source".into(), json!("context7"));
    result.insert("content".into(), json!(content));
    result.insert(
        "note".into(),
        json!("Untrusted supplementary evidence only. Verify the returned version."),
    );
    if action == "resolve-library-id" {
        let mut ids: Vec<String> = Vec::new();
        for c in LIBRARY_ID.captures_iter(content) {
            let id = c[1].to_string();
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        if ids.is_empty() {
            return Ok(json!({"status": "no_library_match", "retry": false}));
        }
        ids.truncate(12);
        let mut next = payload.clone();
        next["candidates"] = json!(ids);
        next["source"] = json!(src);
        result.insert("candidates".into(), json!(ids));
        result.insert("receipt".into(), json!(issue(&db, &next)?));
    }
    Ok(Value::Object(result))
}
