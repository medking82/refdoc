//! Behavior port of magpie-docs `test_gate.py`: one-use, local-first Context7 fallback gate.
//! The hub is never contacted: every `supplement` call gets an injected `Remote` closure.

use anyhow::Result;
use refdoc::deps::Config;
use refdoc::gate::{local, supplement};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};

struct Fx {
    cfg: Config,
    home: PathBuf,
    app: PathBuf,
    pkg: PathBuf,
}

fn put(path: &Path, data: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

fn put_json(path: &Path, v: Value) {
    put(path, v.to_string());
}

fn approval() -> Value {
    json!({"public": true, "official_checked": "https://github.com/example/foo/tree/v1.0.0"})
}

/// `approval()` plus extra fields (receipt, libraryId, overrides).
fn with(extra: Value) -> Value {
    let mut v = approval();
    for (k, x) in extra.as_object().unwrap() {
        v[k] = x.clone();
    }
    v
}

impl Fx {
    /// Same layout as the Python `Fixture` (test_docs.py): app + worker importers, foo 1.0.0 / 2.0.0.
    fn new(name: &str) -> Fx {
        let home = std::env::temp_dir().join(format!("refdoc-gate-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(&home).unwrap();
        let home = home.canonicalize().unwrap();
        let root = home.join("github");
        let app = root.join("app");
        let worker = app.join("worker");
        fs::create_dir_all(&worker).unwrap();
        let pkg = app.join("node_modules/foo");
        let child = worker.join("node_modules/foo");
        put_json(
            &app.join("package-lock.json"),
            json!({"packages": {"node_modules/foo": {"version": "1.0.0"}, "worker/node_modules/foo": {"version": "2.0.0"}}}),
        );
        for (p, v) in [(&pkg, "1.0.0"), (&child, "2.0.0")] {
            put_json(
                &p.join("package.json"),
                json!({"name": "foo", "version": v}),
            );
        }
        put(&worker.join("index.ts"), "");
        Fx {
            cfg: Config {
                root,
                cache: home.join("cache"),
                home: home.clone(),
            },
            home,
            app,
            pkg,
        }
    }

    fn lookup(&self, query: &str) -> Value {
        json!({"path": self.app.to_str().unwrap(), "package": "foo", "query": query})
    }

    /// `query_docs` for `foo`; asserts it is a miss and returns the receipt.
    fn receipt(&self, query: &str) -> String {
        let r = local(&self.cfg, "query_docs", &self.lookup(query)).unwrap();
        r["receipt"]
            .as_str()
            .unwrap_or_else(|| panic!("no receipt: {r}"))
            .to_string()
    }

    fn ask(&self, hub: &Hub, options: Value) -> Result<Value> {
        supplement(
            &self.cfg,
            &options,
            Some(&|action, args| hub.call(action, args)),
        )
    }

    /// Receipt for the second (query-docs) step, after a scripted resolution of `/example/foo`.
    fn second(&self, query: &str) -> Value {
        let token = self.receipt(query);
        let hub = Hub::always(id_reply("/example/foo"));
        let choice = self.ask(&hub, with(json!({"receipt": token}))).unwrap();
        with(json!({"receipt": choice["receipt"], "libraryId": "/example/foo"}))
    }

    fn sql(&self) -> Connection {
        Connection::open(self.cfg.cache.join("gate.sqlite")).unwrap()
    }

    fn tickets(&self) -> i64 {
        self.sql()
            .query_row("SELECT count(*) FROM tickets", [], |r| r.get(0))
            .unwrap()
    }

    fn official(&self) -> PathBuf {
        official_db(&self.cfg.cache)
    }
}

/// Scripted hub: replays queued replies (or one repeated reply) and records every call.
struct Hub {
    queue: RefCell<VecDeque<Result<Value>>>,
    always: Option<Value>,
    calls: RefCell<Vec<(String, Value)>>,
}

impl Hub {
    fn always(reply: Value) -> Hub {
        Hub {
            queue: RefCell::default(),
            always: Some(reply),
            calls: RefCell::default(),
        }
    }
    fn seq(replies: Vec<Result<Value>>) -> Hub {
        Hub {
            queue: RefCell::new(replies.into()),
            always: None,
            calls: RefCell::default(),
        }
    }
    /// Any call fails the test: the request must never leave the host.
    fn forbidden() -> Hub {
        Hub::seq(vec![])
    }
    fn call(&self, action: &str, args: &Value) -> Result<Value> {
        self.calls
            .borrow_mut()
            .push((action.to_string(), args.clone()));
        if let Some(v) = &self.always {
            return Ok(v.clone());
        }
        self.queue
            .borrow_mut()
            .pop_front()
            .expect("unexpected hub call: request must not leave the host")
    }
    fn count(&self) -> usize {
        self.calls.borrow().len()
    }
    fn last(&self) -> (String, Value) {
        self.calls.borrow().last().cloned().unwrap()
    }
}

fn text(t: &str) -> Value {
    json!({"content": [{"type": "text", "text": t}]})
}

fn id_reply(id: &str) -> Value {
    text(&format!("- Context7-compatible library ID: {id}"))
}

// ---------------------------------------------------------------- official.sqlite fixture (tests/search.rs)

fn official_db(dir: &Path) -> PathBuf {
    let path = dir.join("official.sqlite");
    if path.exists() {
        return path;
    }
    std::fs::create_dir_all(dir).unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE pages(url TEXT PRIMARY KEY,site,etag,modified,digest,body,checked,changed,error,listed,previous);
         CREATE TABLE sites(site TEXT PRIMARY KEY,checked,catalog,prior,report);
         CREATE TABLE indexed(id INTEGER PRIMARY KEY,digest,checked,changed);
         CREATE VIRTUAL TABLE parts USING fts5(title,section,body,page UNINDEXED,line UNINDEXED);
         CREATE TABLE blocks(page INTEGER,part INTEGER PRIMARY KEY);",
    )
    .unwrap();
    let now = "2999-01-01T00:00:00+00:00";
    let report = r#"{"errors":{},"finished":"2999-01-01T00:00:00+00:00"}"#;
    db.execute(
        "INSERT INTO sites VALUES('nextjs',?,?,NULL,?)",
        (now, "https://nextjs.org/docs/llms-full.txt", report),
    )
    .unwrap();
    drop(db);
    let pages = [
        (
            "https://nextjs.org/docs/revalidatePath",
            "revalidatePath",
            "Purge cached data on demand for a path. Use revalidatePath('/blog') after a mutation.",
            1,
        ),
        (
            "https://nextjs.org/docs/caching",
            "Caching",
            "Caching overview mentions revalidatePath and other APIs for cached data.",
            1,
        ),
        (
            "https://nextjs.org/docs/old",
            "Old page",
            "Retired page about retiredApi.",
            0,
        ),
    ];
    for (url, title, body, listed) in pages {
        add_page(&path, url, title, body, listed);
    }
    path
}

fn add_page(path: &Path, url: &str, title: &str, body: &str, listed: i64) {
    let db = Connection::open(path).unwrap();
    let now = "2999-01-01T00:00:00+00:00";
    let id: i64 = db
        .query_row("SELECT coalesce(max(rowid),0)+1 FROM pages", [], |r| {
            r.get(0)
        })
        .unwrap();
    db.execute(
        "INSERT INTO pages(rowid,url,site,digest,body,checked,changed,listed) VALUES(?,?,?,?,?,?,?,?)",
        (id, url, "nextjs", format!("d{id}"), body, now, now, listed),
    )
    .unwrap();
    db.execute(
        "INSERT INTO indexed VALUES(?,?,?,?)",
        (id, format!("d{id}"), now, now),
    )
    .unwrap();
    db.execute(
        "INSERT INTO parts VALUES(?,?,?,?,?)",
        (title, "", body, id, 1),
    )
    .unwrap();
    let part = db.last_insert_rowid();
    db.execute("INSERT INTO blocks VALUES(?,?)", (id, part))
        .unwrap();
}

// ---------------------------------------------------------------- ports of test_gate.py

#[test]
fn must_miss_before_supplement() {
    let fx = Fx::new("must-miss");
    assert!(fx
        .ask(&Hub::forbidden(), with(json!({"receipt": "0".repeat(32)})))
        .is_err());
    put(&fx.pkg.join("foo.js"), "export function uniqueSymbol() {}");
    let r = local(&fx.cfg, "query_docs", &fx.lookup("uniqueSymbol")).unwrap();
    assert_eq!(r["status"], "matched");
    assert!(r.get("receipt").is_none());
    let dep = local(
        &fx.cfg,
        "resolve_dependency",
        &json!({"path": fx.app.to_str().unwrap(), "package": "foo"}),
    )
    .unwrap();
    assert!(dep.get("receipt").is_none());
}

#[test]
fn quota_stops_other_clients() {
    let fx = Fx::new("quota-others");
    let hub = Hub::always(text("Monthly limit reached"));
    let r = fx.receipt("uniqueSymbol");
    assert_eq!(
        fx.ask(&hub, with(json!({"receipt": r}))).unwrap()["status"],
        "quota_blocked"
    );
    let r = fx.receipt("otherSymbol");
    assert_eq!(
        fx.ask(&hub, with(json!({"receipt": r}))).unwrap()["status"],
        "quota_blocked"
    );
    assert_eq!(hub.count(), 1);
}

#[test]
fn bound_id_and_replay() {
    let fx = Fx::new("bound-id");
    let receipt = fx.receipt("uniqueSymbol");
    let hub = Hub::always(id_reply("/example/foo"));
    assert!(fx
        .ask(&hub, with(json!({"receipt": receipt, "public": false})))
        .is_err());
    assert!(fx
        .ask(
            &hub,
            with(json!({"receipt": receipt, "libraryId": "/other/project"}))
        )
        .is_err());
    assert_eq!(hub.count(), 0, "rejected calls must not spend quota");
    let choice = fx.ask(&hub, with(json!({"receipt": receipt}))).unwrap();
    assert_eq!(choice["candidates"], json!(["/example/foo"]));
    assert!(
        fx.ask(&hub, with(json!({"receipt": receipt}))).is_err(),
        "receipts are one-use"
    );
    let second = choice["receipt"].as_str().unwrap().to_string();
    assert!(fx
        .ask(
            &hub,
            with(json!({"receipt": second, "libraryId": "/other/project"}))
        )
        .is_err());
    fx.ask(
        &hub,
        with(json!({"receipt": second, "libraryId": "/example/foo"})),
    )
    .unwrap();
    assert_eq!(
        hub.last().1,
        json!({"libraryId": "/example/foo", "query": "uniqueSymbol", "version": "1.0.0"})
    );
    assert_eq!(hub.last().0, "query-docs");
    assert_eq!(hub.count(), 2);
}

#[test]
fn reverse_order_quota() {
    let fx = Fx::new("reverse");
    let hub = Hub::always(
        json!({"isError": true, "content": [{"text": "You have exceeded your monthly quota."}]}),
    );
    for _ in 0..2 {
        let token = fx.receipt("uniqueSymbol");
        assert_eq!(
            fx.ask(&hub, with(json!({"receipt": token}))).unwrap()["status"],
            "quota_blocked"
        );
    }
    assert_eq!(hub.count(), 1);
}

#[test]
fn normal_rate_limit_document_is_not_an_error() {
    let fx = Fx::new("rate-doc");
    let token = fx.receipt("uniqueSymbol");
    let hub = Hub::seq(vec![
        Ok(text("- Context7-compatible library ID: /example/foo")),
        Ok(text("# Rate limiting\nHTTP 429 means too many requests.")),
    ]);
    let choice = fx.ask(&hub, with(json!({"receipt": token}))).unwrap();
    let result = fx
        .ask(
            &hub,
            with(json!({"receipt": choice["receipt"], "libraryId": "/example/foo"})),
        )
        .unwrap();
    assert_eq!(result["status"], "supplemental");
    assert_eq!(result["source"], "context7");
}

#[test]
fn recheck_local() {
    let fx = Fx::new("recheck");
    let token = fx.receipt("uniqueSymbol");
    put(&fx.pkg.join("index.js"), "function uniqueSymbol() {}");
    let hub = Hub::forbidden();
    let r = fx.ask(&hub, with(json!({"receipt": token}))).unwrap();
    assert_eq!(r["status"], "local_hit");
    assert_eq!(r["local"]["status"], "matched");
    assert_eq!(hub.count(), 0);
}

// ---------------------------------------------------------------- receipts and local-first lookup

#[test]
fn miss_adds_receipt_and_next() {
    let fx = Fx::new("receipt-shape");
    let r = local(&fx.cfg, "query_docs", &fx.lookup("uniqueSymbol")).unwrap();
    assert_eq!(r["status"], "insufficient_evidence");
    let token = r["receipt"].as_str().unwrap();
    assert!(
        token.len() == 32
            && token
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "{token}"
    );
    assert_eq!(
        r["next"],
        "Check matching official docs or upstream tag first. Only if insufficient and the name and query are public, use context7_supplement within 15 minutes."
    );
    let db = fx.sql();
    let (n, expires, payload): (i64, i64, String) = db
        .query_row(
            "SELECT count(*), expires, payload FROM tickets WHERE token=?",
            [token],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(n, 1);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    assert!(
        (now + 895..=now + 905).contains(&expires),
        "15 minute expiry, got {}",
        expires - now
    );
    let p: Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(p["tool"], "query_docs");
    assert_eq!(p["version"], "1.0.0");
    assert_eq!(p["args"], fx.lookup("uniqueSymbol"));
    // Schema shared with the Python gate.
    let tables: Vec<String> = db
        .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|x| x.unwrap())
        .collect();
    assert_eq!(tables, ["budget", "tickets"]);
}

#[test]
fn expired_receipt_is_rejected_and_pruned() {
    let fx = Fx::new("expired");
    let token = fx.receipt("uniqueSymbol");
    fx.sql()
        .execute("UPDATE tickets SET expires=1", [])
        .unwrap();
    assert!(fx
        .ask(&Hub::forbidden(), with(json!({"receipt": token})))
        .is_err());
    assert_eq!(fx.tickets(), 0);
}

#[test]
fn other_local_tools_never_issue_receipts_and_unknown_tool_fails() {
    let fx = Fx::new("tools");
    let src = local(&fx.cfg, "query_source", &fx.lookup("noSuchThing")).unwrap();
    assert_eq!(src["status"], "insufficient_evidence");
    assert!(src.get("receipt").is_none());
    assert!(local(&fx.cfg, "nope", &fx.lookup("x")).is_err());
    assert!(local(
        &fx.cfg,
        "query_docs",
        &json!({"path": fx.app.to_str().unwrap(), "package": "foo", "query": ""})
    )
    .is_err());
}

#[test]
fn query_official_hit_has_no_receipt_and_miss_does() {
    let fx = Fx::new("official-direct");
    fx.official();
    let hit = local(
        &fx.cfg,
        "query_official",
        &json!({"product": "nextjs", "query": "revalidatePath"}),
    )
    .unwrap();
    assert_eq!(hit["status"], "matched");
    assert!(hit.get("receipt").is_none());
    let miss = local(
        &fx.cfg,
        "query_official",
        &json!({"product": "nextjs", "query": "zzzMissing"}),
    )
    .unwrap();
    assert_eq!(miss["status"], "insufficient_evidence");
    assert!(miss["receipt"].is_string() && miss["next"].is_string());
    // All hits stale (only the unlisted page matches) counts as a miss.
    let stale = local(
        &fx.cfg,
        "query_official",
        &json!({"product": "nextjs", "query": "retiredApi"}),
    )
    .unwrap();
    assert_eq!(stale["status"], "matched");
    assert_eq!(stale["hits"][0]["stale"], true);
    assert!(stale["receipt"].is_string());
    // Unknown product / unknown field are errors, not misses.
    assert!(local(
        &fx.cfg,
        "query_official",
        &json!({"product": "nope", "query": "x"})
    )
    .is_err());
    assert!(local(
        &fx.cfg,
        "query_official",
        &json!({"product": "nextjs", "query": "x", "path": "/etc"})
    )
    .is_err());
}

#[test]
fn cross_product_miss_has_no_receipt() {
    let fx = Fx::new("official-auto");
    fx.official();
    let r = local(&fx.cfg, "query_official", &json!({"query": "zzzMissing"})).unwrap();
    assert_eq!(r["status"], "insufficient_evidence");
    assert!(
        r.get("receipt").is_none(),
        "Context7 needs one named library: {r}"
    );
}

#[test]
fn query_official_not_indexed_is_not_a_miss() {
    let fx = Fx::new("official-missing-db"); // no official.sqlite at all
    let r = local(
        &fx.cfg,
        "query_official",
        &json!({"product": "nextjs", "query": "revalidatePath"}),
    )
    .unwrap();
    assert_eq!(r["status"], "not_indexed");
    assert!(r.get("receipt").is_none());
}

#[test]
fn aliased_package_falls_back_to_official_docs_under_official_key() {
    let fx = Fx::new("alias");
    fx.official();
    let args = |q: &str| json!({"path": fx.app.to_str().unwrap(), "package": "next", "query": q});
    // `next` is not installed (unresolved) but aliases to the nextjs catalog.
    let hit = local(&fx.cfg, "query_docs", &args("revalidatePath")).unwrap();
    assert_eq!(hit["status"], "unresolved");
    assert_eq!(hit["official"]["status"], "matched");
    assert!(
        hit.get("receipt").is_none(),
        "official evidence is sufficient"
    );
    let miss = local(&fx.cfg, "query_docs", &args("zzzMissing")).unwrap();
    assert_eq!(miss["official"]["status"], "insufficient_evidence");
    assert!(miss["receipt"].is_string() && miss["next"].is_string());
    // Case-insensitive known product name, no alias needed.
    let upper =
        json!({"path": fx.app.to_str().unwrap(), "package": "Next", "query": "revalidatePath"});
    assert_eq!(
        local(&fx.cfg, "query_docs", &upper).unwrap()["official"]["status"],
        "matched"
    );
    // Unknown package: no official key at all.
    let other = local(
        &fx.cfg,
        "query_docs",
        &json!({"path": fx.app.to_str().unwrap(), "package": "bar", "query": "x"}),
    )
    .unwrap();
    assert!(other.get("official").is_none());
    assert!(other["receipt"].is_string());
}

#[test]
fn official_not_indexed_falls_back_to_local_status() {
    let fx = Fx::new("alias-not-indexed");
    fx.official(); // contains nextjs only
                   // `redis` is a known product but this snapshot has no rows for it.
    let r = local(
        &fx.cfg,
        "query_docs",
        &json!({"path": fx.app.to_str().unwrap(), "package": "redis", "query": "x"}),
    )
    .unwrap();
    assert_eq!(r["official"]["status"], "not_indexed");
    assert_eq!(r["status"], "unresolved");
    assert!(
        r["receipt"].is_string(),
        "unresolved local + not_indexed official is a miss"
    );
    // Installed package matched locally while official is not indexed: no miss.
    put(
        &fx.app.join("node_modules/redis/package.json"),
        json!({"name": "redis", "version": "4.0.0"}).to_string(),
    );
    put(
        &fx.app.join("node_modules/redis/index.js"),
        "function connectClient() {}",
    );
    let r = local(
        &fx.cfg,
        "query_docs",
        &json!({"path": fx.app.to_str().unwrap(), "package": "redis", "query": "connectClient"}),
    )
    .unwrap();
    assert_eq!(r["status"], "matched");
    assert!(r.get("official").is_none(), "matched locally: no fallback");
    assert!(r.get("receipt").is_none());
}

#[test]
fn official_fallback_prefers_official_status_and_names_the_product() {
    let fx = Fx::new("official-flow");
    fx.official();
    let args = json!({"product": "nextjs", "query": "zzzMissing"});
    let token = local(&fx.cfg, "query_official", &args).unwrap()["receipt"]
        .as_str()
        .unwrap()
        .to_string();
    let hub = Hub::seq(vec![Ok(id_reply("/vercel/next.js"))]);
    let choice = fx.ask(&hub, with(json!({"receipt": token}))).unwrap();
    assert_eq!(
        hub.last(),
        (
            "resolve-library-id".to_string(),
            json!({"libraryName": "Next.js", "query": "zzzMissing"})
        )
    );
    assert_eq!(choice["candidates"], json!(["/vercel/next.js"]));
    // No version for official-docs tickets: the query-docs request carries only id + query.
    let hub2 = Hub::seq(vec![Ok(text("# docs"))]);
    let done = fx
        .ask(
            &hub2,
            with(json!({"receipt": choice["receipt"], "libraryId": "/vercel/next.js"})),
        )
        .unwrap();
    assert_eq!(done["status"], "supplemental");
    assert_eq!(
        hub2.last(),
        (
            "query-docs".to_string(),
            json!({"libraryId": "/vercel/next.js", "query": "zzzMissing"})
        )
    );
}

#[test]
fn official_snapshot_refresh_supersedes_the_miss() {
    let fx = Fx::new("official-refresh");
    let db = fx.official();
    let args = json!({"path": fx.app.to_str().unwrap(), "package": "next", "query": "freshApi"});
    let token = local(&fx.cfg, "query_docs", &args).unwrap()["receipt"]
        .as_str()
        .unwrap()
        .to_string();
    add_page(
        &db,
        "https://nextjs.org/docs/fresh",
        "freshApi",
        "freshApi is documented here.",
        1,
    );
    let hub = Hub::forbidden();
    let r = fx.ask(&hub, with(json!({"receipt": token}))).unwrap();
    // Local status stays `unresolved` (package not installed), so the gate reports a recheck, not a hit.
    assert_eq!(r["status"], "recheck_local");
    assert_eq!(r["local"]["official"]["status"], "matched");
    assert_eq!(hub.count(), 0);
}

#[test]
fn version_change_supersedes_the_miss() {
    let fx = Fx::new("version");
    let token = fx.receipt("uniqueSymbol");
    put_json(
        &fx.app.join("package-lock.json"),
        json!({"packages": {"node_modules/foo": {"version": "1.0.1"}}}),
    );
    put_json(
        &fx.pkg.join("package.json"),
        json!({"name": "foo", "version": "1.0.1"}),
    );
    let hub = Hub::forbidden();
    let r = fx.ask(&hub, with(json!({"receipt": token}))).unwrap();
    assert_eq!(r["status"], "recheck_local");
    assert_eq!(r["local"]["version"], "1.0.1");
    assert_eq!(
        fx.tickets(),
        0,
        "the receipt is consumed even when the recheck supersedes it"
    );
}

// ---------------------------------------------------------------- supplement validation

#[test]
fn approval_fields_are_validated() {
    let fx = Fx::new("validation");
    let token = fx.receipt("uniqueSymbol");
    let hub = Hub::forbidden();
    let good = approval();
    let src = |u: &str| with(json!({"receipt": token, "official_checked": u}));
    let bad: Vec<Value> = vec![
        json!({"official_checked": good["official_checked"], "receipt": token}), // public missing
        with(json!({"receipt": token, "public": "true"})),
        with(json!({"receipt": token, "public": 1})),
        with(json!({"receipt": token, "extra": 1})),
        with(json!({"receipt": "A".repeat(32)})),
        with(json!({"receipt": "0".repeat(31)})),
        with(json!({"receipt": format!("{token}0")})),
        with(json!({"receipt": 5})),
        with(json!({})),                           // no receipt
        json!({"public": true, "receipt": token}), // no official_checked
        src("http://github.com/example/foo"),
        src("https://context7.com/foo/bar"),
        src("https://CONTEXT7.com/foo/bar"),
        src("https://github.com"), // no path
        src("https://github.com/a?b=c"),
        src("https://github.com/a#frag"),
        src("https://github.com/a b"),
        src("https://localhost/x"),
        src("https://user@github.com/x"),
        src("https://github.com:8443/x"),
        src(&format!("https://github.com/{}", "a".repeat(501))),
        with(json!({"receipt": token, "official_checked": 7})),
    ];
    for (i, options) in bad.into_iter().enumerate() {
        assert!(
            fx.ask(&hub, options.clone()).is_err(),
            "case {i} should be rejected: {options}"
        );
    }
    assert!(fx.ask(&hub, json!("not an object")).is_err());
    assert_eq!(hub.count(), 0);
    assert_eq!(fx.tickets(), 1, "validation failures keep the receipt");
    // Subdomains of context7.com are not an official source either.
    assert!(fx.ask(&hub, src("https://www.context7.com/foo")).is_err());
    assert_eq!(fx.tickets(), 1);
    // Boundary case that is accepted: a 500-character path on an official host.
    let hub = Hub::always(id_reply("/example/foo"));
    let ok = src(&format!("https://docs.example.org/{}", "a".repeat(500)));
    assert_eq!(fx.ask(&hub, ok).unwrap()["status"], "supplemental");
}

#[test]
fn private_names_secrets_and_code_are_rejected_without_consuming_the_receipt() {
    let fx = Fx::new("secrets");
    let long_word = "a".repeat(40);
    let many = "a ".repeat(91);
    for q in [
        "see https://x.example/y",
        "ghp_abc123",
        "sk-live-thing",
        "Bearer token",
        "/home/me/x",
        "/Users/me/x",
        "ctx7sk-abc",
        long_word.as_str(),
        "foo(bar)",
        many.as_str(),
    ] {
        let token = fx.receipt(q);
        let hub = Hub::forbidden();
        assert!(
            fx.ask(&hub, with(json!({"receipt": token}))).is_err(),
            "{q:?} must be rejected"
        );
        assert_eq!(hub.count(), 0);
    }
    assert_eq!(fx.tickets(), 10);
    // A private-looking package name is rejected by the gate, not just the query.
    let args =
        json!({"path": fx.app.to_str().unwrap(), "package": "sk-secretpackage", "query": "x"});
    let r = local(&fx.cfg, "query_docs", &args).unwrap();
    let hub = Hub::forbidden();
    assert!(fx
        .ask(&hub, with(json!({"receipt": r["receipt"]})))
        .is_err());
    assert_eq!(hub.count(), 0);
}

#[test]
fn libraryid_before_resolution_is_rejected() {
    let fx = Fx::new("early-id");
    let token = fx.receipt("uniqueSymbol");
    let hub = Hub::forbidden();
    assert!(fx
        .ask(
            &hub,
            with(json!({"receipt": token, "libraryId": "/example/foo"}))
        )
        .is_err());
    assert_eq!(fx.tickets(), 1);
}

#[test]
fn second_step_must_use_the_same_source() {
    let fx = Fx::new("same-source");
    let token = fx.receipt("uniqueSymbol");
    let hub = Hub::always(id_reply("/example/foo"));
    let choice = fx.ask(&hub, with(json!({"receipt": token}))).unwrap();
    let other = with(
        json!({"receipt": choice["receipt"], "libraryId": "/example/foo", "official_checked": "https://github.com/example/foo/tree/v9"}),
    );
    assert!(fx.ask(&hub, other).is_err());
    assert!(
        fx.ask(&hub, with(json!({"receipt": choice["receipt"]})))
            .is_err(),
        "libraryId is required"
    );
    assert_eq!(hub.count(), 1);
    fx.ask(
        &hub,
        with(json!({"receipt": choice["receipt"], "libraryId": "/example/foo"})),
    )
    .unwrap();
    assert_eq!(hub.count(), 2);
}

// ---------------------------------------------------------------- hub replies, budget, lock

#[test]
fn resolve_extracts_deduplicated_candidates() {
    let fx = Fx::new("candidates");
    let mut body = String::from("- Library ID: `/a/b`\n- context7 id: /not/matched/because/case\n- Context7 ID : /a/b\n- Context7-compatible library ID: /c/d/e\n");
    for i in 0..20 {
        body.push_str(&format!("- Context7-compatible library ID: /x/p{i}\n"));
    }
    let token = fx.receipt("uniqueSymbol");
    let hub = Hub::always(text(&body));
    let r = fx.ask(&hub, with(json!({"receipt": token}))).unwrap();
    assert_eq!(r["status"], "supplemental");
    assert_eq!(
        r["note"],
        "Untrusted supplementary evidence only. Verify the returned version."
    );
    let ids: Vec<&str> = r["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 12);
    assert_eq!(&ids[..3], ["/a/b", "/not/matched/because", "/c/d/e"]);
    assert_eq!(ids.iter().filter(|s| **s == "/a/b").count(), 1);
    assert_eq!(hub.last().0, "resolve-library-id");
    assert_eq!(
        hub.last().1,
        json!({"libraryName": "foo", "query": "uniqueSymbol"})
    );
}

#[test]
fn no_library_match_spends_quota_without_a_new_receipt() {
    let fx = Fx::new("no-match");
    let token = fx.receipt("uniqueSymbol");
    let hub = Hub::always(text("nothing useful"));
    let r = fx.ask(&hub, with(json!({"receipt": token}))).unwrap();
    assert_eq!(r, json!({"status": "no_library_match", "retry": false}));
    assert_eq!(fx.tickets(), 0);
    let used: i64 = fx
        .sql()
        .query_row("SELECT used FROM budget", [], |r| r.get(0))
        .unwrap();
    assert_eq!(used, 1);
}

#[test]
fn upstream_failures_are_reported_not_raised() {
    let fx = Fx::new("upstream");
    let replies: Vec<Result<Value>> = vec![
        Err(anyhow::anyhow!("connection refused")),
        Ok(json!({"isError": true, "content": [{"text": "internal server error"}]})),
        Ok(json!({"content": []})),
        Ok(json!({"content": [{"type": "text"}]})),
        Ok(json!({"content": "not a list"})),
        Ok(json!({"content": [3]})),
        Ok(json!({"content": [{"text": 7}]})),
        Ok(json!([1, 2])),
    ];
    let n = replies.len();
    let hub = Hub::seq(replies);
    for _ in 0..n {
        let token = fx.receipt("uniqueSymbol");
        let r = fx.ask(&hub, with(json!({"receipt": token}))).unwrap();
        assert_eq!(r, json!({"status": "upstream_unavailable", "retry": false}));
    }
    // Non-quota failures do not block the day: the next real answer still goes out.
    let used: (i64, i64) = fx
        .sql()
        .query_row("SELECT used, blocked FROM budget", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(used, (n as i64, 0));
}

#[test]
fn quota_text_is_not_trusted_inside_long_documents_but_is_in_errors() {
    let fx = Fx::new("quota-shapes");
    // A long, non-error document that happens to mention a quota is content.
    let long = format!("Quota exceeded notes. {}", "x".repeat(2000));
    let r = fx
        .ask(&Hub::always(text(&long)), fx.second("uniqueSymbol"))
        .unwrap();
    assert_eq!(r["status"], "supplemental");
    // The same text flagged isError is a quota stop.
    let token = fx.receipt("uniqueSymbol");
    let r = fx
        .ask(
            &Hub::always(json!({"isError": true, "content": [{"text": "HTTP 429"}]})),
            with(json!({"receipt": token})),
        )
        .unwrap();
    assert_eq!(r, json!({"status": "quota_blocked", "retry": false}));
    let (_, blocked): (i64, i64) = fx
        .sql()
        .query_row("SELECT used, blocked FROM budget", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(blocked, 1);
    // Quota phrase beyond the first 800 characters is ignored.
    let fx = Fx::new("quota-shapes-2");
    let token = fx.receipt("uniqueSymbol");
    let late = format!("Error: {}{}", "x".repeat(900), " quota exceeded");
    let r = fx
        .ask(
            &Hub::always(json!({"isError": true, "content": [{"text": late}]})),
            with(json!({"receipt": token})),
        )
        .unwrap();
    assert_eq!(r["status"], "upstream_unavailable");
}

#[test]
fn notice_without_error_flag_is_a_quota_stop_when_short() {
    let fx = Fx::new("notice");
    for (i, t) in [
        "You have reached your usage limit exceeded",
        "Error: too many requests",
        "429 Too Many Requests",
        "Out of credits",
    ]
    .iter()
    .enumerate()
    {
        let fx2 = Fx::new(&format!("notice-{i}"));
        let token = fx2.receipt("uniqueSymbol");
        let r = fx2
            .ask(&Hub::always(text(t)), with(json!({"receipt": token})))
            .unwrap();
        assert_eq!(r["status"], "quota_blocked", "{t}");
    }
    let doc = text("Rate limiting guide: exceeded the quota? Retry later.");
    assert_eq!(
        fx.ask(&Hub::always(doc), fx.second("uniqueSymbol"))
            .unwrap()["status"],
        "supplemental"
    );
}

#[test]
fn content_is_capped_at_24000_chars_and_joined() {
    let fx = Fx::new("cap");
    let options = fx.second("uniqueSymbol");
    let reply = json!({"content": [{"text": "é".repeat(20000)}, {"text": "b".repeat(20000)}]});
    let r = fx.ask(&Hub::always(reply), options).unwrap();
    let c = r["content"].as_str().unwrap();
    assert_eq!(c.chars().count(), 24000);
    assert_eq!(c.chars().nth(20000), Some('\n'));
}

#[test]
fn daily_budget_is_ten_calls_per_utc_day() {
    let fx = Fx::new("budget");
    let hub = Hub::always(id_reply("/example/foo"));
    for _ in 0..10 {
        let token = fx.receipt("uniqueSymbol");
        assert_eq!(
            fx.ask(&hub, with(json!({"receipt": token}))).unwrap()["status"],
            "supplemental"
        );
    }
    assert_eq!(hub.count(), 10);
    let token = fx.receipt("uniqueSymbol");
    let r = fx.ask(&hub, with(json!({"receipt": token}))).unwrap();
    assert_eq!(r, json!({"status": "quota_blocked", "retry": false}));
    assert_eq!(hub.count(), 10);
    // The attempt consumed its receipt, as in the Python gate.
    assert_eq!(
        fx.tickets(),
        10,
        "ten second-step receipts remain, the blocked one is gone"
    );
    // Yesterday's exhausted day does not block today.
    let day = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        / 86400;
    fx.sql().execute("DELETE FROM budget", []).unwrap();
    fx.sql()
        .execute("INSERT INTO budget VALUES(?,10,1)", [day - 1])
        .unwrap();
    let token = fx.receipt("uniqueSymbol");
    assert_eq!(
        fx.ask(&hub, with(json!({"receipt": token}))).unwrap()["status"],
        "supplemental"
    );
    // A blocked flag on today's row blocks even with budget left.
    fx.sql()
        .execute("UPDATE budget SET used=0, blocked=1 WHERE day=?", [day])
        .unwrap();
    let token = fx.receipt("uniqueSymbol");
    assert_eq!(
        fx.ask(&hub, with(json!({"receipt": token}))).unwrap()["status"],
        "quota_blocked"
    );
}

#[test]
fn short_contention_waits_instead_of_answering_busy() {
    let fx = Fx::new("contention");
    let token = fx.receipt("uniqueSymbol");
    let lock = refdoc::platform::lock_file(&fx.cfg.cache.join("gate.lock")).unwrap();
    fs4::FileExt::lock(&lock).unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(400));
        drop(lock);
    });
    let hub = Hub::always(id_reply("/example/foo"));
    assert_eq!(
        fx.ask(&hub, with(json!({"receipt": token}))).unwrap()["status"],
        "supplemental"
    );
    release.join().unwrap();
}

#[test]
fn concurrent_call_returns_busy_and_keeps_the_receipt() {
    let fx = Fx::new("busy");
    let token = fx.receipt("uniqueSymbol");
    let lock = refdoc::platform::lock_file(&fx.cfg.cache.join("gate.lock")).unwrap();
    fs4::FileExt::lock(&lock).unwrap();
    let hub = Hub::forbidden();
    let r = fx.ask(&hub, with(json!({"receipt": token}))).unwrap();
    assert_eq!(r, json!({"status": "busy", "retry": false}));
    drop(lock);
    let hub = Hub::always(id_reply("/example/foo"));
    assert_eq!(
        fx.ask(&hub, with(json!({"receipt": token}))).unwrap()["status"],
        "supplemental"
    );
    // Nothing is left locked afterwards.
    let again = refdoc::platform::lock_file(&fx.cfg.cache.join("gate.lock")).unwrap();
    assert!(refdoc::platform::try_lock(&again).unwrap());
    let _ = &fx.home;
}

#[test]
fn word_boundary_secret_patterns() {
    let fx = Fx::new("patterns");
    let key = |p: &str, rest: &str| format!("{p}{rest}");
    for q in [
        key("AKIA", "ABCDEFGHIJKLMNOP"),
        key("xoxb", "-123-abc"),
        key("sk_live", "_abc123"),
        key("AIza", "SyA1234567890abcdefghij"),
    ] {
        let token = fx.receipt(&q);
        assert!(
            fx.ask(&Hub::forbidden(), with(json!({"receipt": token})))
                .is_err(),
            "{q} must be rejected"
        );
    }
    for q in ["task-runner config", "disk-usage limits"] {
        let token = fx.receipt(q);
        let r = fx
            .ask(
                &Hub::always(id_reply("/example/foo")),
                with(json!({"receipt": token})),
            )
            .unwrap();
        assert_eq!(r["status"], "supplemental", "{q} is an ordinary term");
    }
}
