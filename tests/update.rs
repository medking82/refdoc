//! Behavior port of magpie-docs `test_reference.py` and `test_manuals.py` (updater side).

use refdoc::update::{
    catalog_changes, links, next_pages, normalize, python_pages, rebuild, save_catalog_state,
    status, sync_failed, sync_has_warnings, sync_site, HttpError, Reply, CATALOG_URLS,
};
use refdoc::{search_legacy, Query};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

fn tmp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("refdoc-update-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("test.sqlite")
}

fn catalog(site: &str) -> &'static str {
    CATALOG_URLS.iter().find(|(s, _)| *s == site).unwrap().1
}

fn ok(body: &str, etag: &str) -> anyhow::Result<Reply> {
    Ok(Some((
        body.as_bytes().to_vec(),
        etag.to_string(),
        String::new(),
    )))
}

fn lookup(path: &Path, product: &str, query: &str, hints: &[&str]) -> Value {
    let q = Query {
        product: product.into(),
        products: vec![],
        query: query.into(),
        hints: hints.iter().map(|s| s.to_string()).collect(),
        limit: 5,
        max_tokens: None,
    };
    search_legacy(&q, path).unwrap()
}

const URL: &str = "https://docs.typesafe.ai/primitives/noul.md";
const BODY: &str =
    "# Noul\n\n## Response\nThe noul returns a probability for a true or false statement.\n";

/// Scripted `jev` site: an index with one valid link (and one look-alike host) and one page.
struct Jev {
    index: Mutex<String>,
    reply: Mutex<Option<(String, String)>>, // None = 304 Not Modified
    requests: Mutex<Vec<(String, String, String)>>,
}

impl Jev {
    fn new() -> Jev {
        Jev {
            index: Mutex::new(format!(
                "- [Noul]({URL})\n- [x](https://docs.typesafe.ai.evil.test/x.md)"
            )),
            reply: Mutex::new(Some((BODY.into(), "v1".into()))),
            requests: Mutex::default(),
        }
    }
    fn fetch(&self, url: &str, etag: &str, modified: &str) -> anyhow::Result<Reply> {
        self.requests
            .lock()
            .unwrap()
            .push((url.into(), etag.into(), modified.into()));
        if url == catalog("jev") {
            return ok(&self.index.lock().unwrap(), "");
        }
        assert_eq!(url, URL);
        Ok(self
            .reply
            .lock()
            .unwrap()
            .clone()
            .map(|(b, e)| (b.into_bytes(), e, String::new())))
    }
    fn sync(&self, path: &Path) -> Value {
        sync_site(
            "jev",
            path,
            &|u: &str, e: &str, m: &str| self.fetch(u, e, m),
            false,
        )
        .unwrap()
    }
    fn set(&self, body: Option<&str>, etag: &str) {
        *self.reply.lock().unwrap() = body.map(|b| (b.to_string(), etag.to_string()));
    }
}

#[test]
fn conditional_refresh() {
    let path = tmp("cond");
    let jev = Jev::new();
    assert_eq!(jev.sync(&path)["added"], 1);
    jev.set(None, "");
    assert_eq!(jev.sync(&path)["not_modified"], 1);
    assert_eq!(
        jev.requests.lock().unwrap().last().unwrap(),
        &(URL.to_string(), "v1".to_string(), String::new())
    );
    assert_eq!(status(&path).unwrap()["jev"]["pages"], 1);
}

#[test]
fn incremental_search_and_fallback() {
    let path = tmp("incr");
    let jev = Jev::new();
    jev.sync(&path);
    assert_eq!(rebuild(&path).unwrap(), 1);
    jev.set(Some(BODY), "v2");
    assert_eq!(jev.sync(&path)["identical"], 1);
    assert_eq!(rebuild(&path).unwrap(), 0);
    let old = lookup(&path, "jev", "probability", &[])["hits"][0].clone();
    assert_eq!(
        (
            old["url"].as_str(),
            old["section"].as_str(),
            old["line"].as_i64()
        ),
        (Some(URL), Some("Response"), Some(4))
    );
    assert!(lookup(&path, "codex", "probability", &[])["hits"]
        .as_array()
        .is_none_or(|h| h.is_empty()));
    jev.set(Some(&BODY.replace("probability", "likelihood")), "");
    assert_eq!(jev.sync(&path)["changed"], 1);
    assert_eq!(rebuild(&path).unwrap(), 1);
    assert!(lookup(&path, "jev", "probability", &[])["hits"]
        .as_array()
        .unwrap()
        .is_empty());
    let current = lookup(&path, "jev", "likelihood", &[])["hits"][0].clone();
    assert_ne!(current["sha256"], old["sha256"]);
    jev.set(Some("<html>Access denied</html>"), "");
    assert!(jev.sync(&path)["errors"].get(URL).is_some());
    assert_eq!(rebuild(&path).unwrap(), 0);
    let fallback = lookup(&path, "jev", "likelihood", &[])["hits"][0].clone();
    assert_eq!(fallback["checked"], current["checked"]);
    assert_eq!(fallback["stale"], true);
}

#[test]
fn api_title_in_front_matter_and_code_fences() {
    let path = tmp("front");
    let url = "https://platform.claude.com/docs/en/api/versioning.md";
    let body = "---\ntitle: API versions\nurl: https://platform.claude.com/docs/en/api/versioning\n---\n\nSend anthropic-version with all requests.\n```sh\n# Not a title\nexample\n```";
    let index = format!("[Versions]({url})");
    sync_site(
        "claude-api",
        &path,
        &|t: &str, _: &str, _: &str| ok(if t == url { body } else { &index }, ""),
        false,
    )
    .unwrap();
    rebuild(&path).unwrap();
    let hit = lookup(&path, "claude-api", "版本", &["anthropic-version"])["hits"][0].clone();
    assert_eq!(
        (hit["title"].as_str(), hit["via"].as_str()),
        (Some("API versions"), Some("hint"))
    );
}

#[test]
fn broken_catalog_keeps_old_snapshot() {
    let path = tmp("broken");
    let jev = Jev::new();
    jev.sync(&path);
    rebuild(&path).unwrap();
    *jev.index.lock().unwrap() = "<html>not an index</html>".into();
    assert!(jev.sync(&path)["errors"].get(catalog("jev")).is_some());
    assert_eq!(
        lookup(&path, "jev", "probability", &[])["hits"][0]["stale"],
        true
    );
}

#[test]
fn identifier_uses_literal_not_words() {
    let path = tmp("ident");
    let jev = Jev::new();
    jev.set(Some("# MCP configuration\n## MCP servers\nMCP servers are available from the developer settings.\n## Local\nUse mcp_servers in config.toml.\n"), "");
    jev.sync(&path);
    rebuild(&path).unwrap();
    let sections: Vec<String> = lookup(&path, "jev", "mcp_servers", &[])["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["section"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(sections, ["Local"]);
    assert!(lookup(&path, "jev", "mcp.servers", &[])["hits"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(lookup(&path, "jev", "--available", &[])["hits"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn reject_heading_only_response() {
    let path = tmp("heading");
    let jev = Jev::new();
    jev.sync(&path);
    rebuild(&path).unwrap();
    jev.set(
        Some("# Missing\n## Only a heading and no actual content remains here\n"),
        "",
    );
    assert!(jev.sync(&path)["errors"].get(URL).is_some());
    assert_eq!(rebuild(&path).unwrap(), 0);
    assert_eq!(
        lookup(&path, "jev", "probability", &[])["hits"][0]["stale"],
        true
    );
}

#[test]
fn retry_after_rate_limit_checks_remaining_pages() {
    let path = tmp("429");
    let jev = Jev::new();
    let second = URL.replace("noul", "score");
    jev.index
        .lock()
        .unwrap()
        .push_str(&format!("\n- [Score]({second})"));
    let limited = Mutex::new(false);
    let remote = |url: &str, e: &str, m: &str| -> anyhow::Result<Reply> {
        if url == URL && *limited.lock().unwrap() {
            return Err(HttpError(429).into());
        }
        if url == second {
            return Ok(jev
                .reply
                .lock()
                .unwrap()
                .clone()
                .map(|(b, e)| (b.into_bytes(), e, String::new())));
        }
        jev.fetch(url, e, m)
    };
    sync_site("jev", &path, &remote, false).unwrap();
    *limited.lock().unwrap() = true;
    assert_eq!(
        sync_site("jev", &path, &remote, false).unwrap()["interrupted"],
        true
    );
    *limited.lock().unwrap() = false;
    jev.set(Some(&BODY.replace("probability", "likelihood")), "v2");
    assert_eq!(
        sync_site("jev", &path, &remote, true).unwrap()["changed"],
        2
    );
}

// ---------------------------------------------------------------- test_manuals.py

#[test]
fn bounded_catalogs() {
    for (key, base, slug) in [
        ("aistor", "https://docs.min.io/aistor/", "developers/"),
        ("redis", "https://redis.io/docs/latest/", "commands/set/"),
        (
            "shopify",
            "https://shopify.dev/docs/",
            "api/admin-graphql/latest/queries/products",
        ),
    ] {
        let bad = ["../bad", "?bad", "#bad", "%2e", "//bad", "?redirect=other"];
        let mut urls = vec![
            format!("{base}{slug}"),
            format!("{}{slug}", base.replacen('.', "x.", 1)),
        ];
        urls.extend(bad.iter().map(|s| format!("{base}{slug}{s}")));
        let text: String = urls.iter().map(|u| format!("<loc>{u}</loc>")).collect();
        assert_eq!(links(key, &text).len(), 1, "{key}");
    }
    let d = links(
        "directus",
        "[a](https://directus.com/docs/raw/guides/items.md) [b](https://bad.test/x.md)",
    );
    assert_eq!(
        d.into_iter().collect::<Vec<_>>(),
        ["https://directus.com/docs/raw/guides/items.md"]
    );
    assert!(!links("typescript", "href=\"/docs/handbook/../x.html\"")
        .contains("https://www.typescriptlang.org/docs/handbook/../x.html"));
}

#[test]
fn next_bundle_local_and_incremental() {
    let path = tmp("next");
    let data = Mutex::new(String::from("---\ntitle: App Router\nurl: \"https://nextjs.org/docs/app\"\n---\n\nRead about the App Router and generateMetadata here.\n```\n---\ntitle: Example\n---\n```\n"));
    let fetch = |url: &str, _: &str, _: &str| {
        assert_eq!(url, catalog("nextjs"));
        ok(&data.lock().unwrap(), "ET")
    };
    assert_eq!(
        sync_site("nextjs", &path, &fetch, false).unwrap()["added"],
        1
    );
    assert_eq!(rebuild(&path).unwrap(), 1);
    assert_eq!(
        sync_site("nextjs", &path, &fetch, false).unwrap()["identical"],
        1
    );
    assert_eq!(rebuild(&path).unwrap(), 0);
    *data.lock().unwrap() =
        "---\ntitle: Error\nurl: \"https://bad.test/docs/a\"\n---\nBad page".into();
    assert!(
        !sync_site("nextjs", &path, &fetch, false).unwrap()["errors"]
            .as_object()
            .unwrap()
            .is_empty()
    );
    let hit = lookup(&path, "nextjs", "generateMetadata", &[])["hits"][0].clone();
    assert_eq!(hit["stale"], true);
    assert!(hit["snippet"].as_str().unwrap().contains("title: Example"));
}

#[test]
fn python_archive() {
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut buf);
        for p in ["library/asyncio-task", "../../other"] {
            z.start_file(
                format!("python-3.15-docs-text/{p}.txt"),
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            std::io::Write::write_all(
                &mut z,
                b"Tasks\n*****\n\nUse asyncio.create_task() for coroutines.\n",
            )
            .unwrap();
        }
        z.finish().unwrap();
    }
    let pages = python_pages(buf.get_ref(), "3.15").unwrap();
    assert_eq!(
        pages.keys().collect::<Vec<_>>(),
        ["https://docs.python.org/3.15/library/asyncio-task.html"]
    );
    let body = pages.values().next().unwrap();
    assert!(body.contains("asyncio.create_task"));
    assert_eq!(
        body, "# Tasks\n\nUse asyncio.create_task() for coroutines.",
        "matches CPython output"
    );
}

#[test]
fn next_bad_middle_page_never_falls_into_prior_page() {
    for invalid in ["second?bad", "third#fragment", "../else"] {
        let doc: String = ["first", invalid, "last"]
            .iter()
            .map(|s| format!("---\ntitle: Router\nurl: \"https://nextjs.org/docs/{s}\"\n---\nBody for {s}.\n"))
            .collect();
        assert!(next_pages(&doc).is_err(), "{invalid}");
    }
}

#[test]
fn empty_directus_navigation_categories() {
    assert!(links(
        "directus",
        "[Migration](https://directus.com/docs/raw/tutorials/migration.md)"
    )
    .is_empty());
}

#[test]
fn shopify_template_and_canonical_redirect() {
    let base = "https://shopify.dev/docs/apps/build/orders-fulfillment/order-management-apps/";
    let got = links(
        "shopify",
        &format!("<loc>{base}manage-test-orders</loc><loc>{base}edit-orders</loc>"),
    );
    assert_eq!(
        got.into_iter().collect::<Vec<_>>(),
        [format!("{base}edit-orders.md")]
    );
    let body = "# 404\n\nThe `404` template renders page content that is shown to customers.";
    assert_eq!(
        normalize(
            "shopify",
            body,
            "https://shopify.dev/docs/storefronts/themes/architecture/templates/404.md"
        )
        .unwrap(),
        body
    );
    assert!(normalize("shopify", body, "https://shopify.dev/docs/other.md").is_err());
}

#[test]
fn primary_api_title_beats_cross_reference() {
    let path = tmp("redis");
    let pages = [
        (
            "commands/set",
            format!(
                "# SET\n\nUse NX with EX to create a key with expiration. {}",
                "Further command details. ".repeat(40)
            ),
        ),
        (
            "commands/msetex",
            "# MSETEX\n\nSET NX EX is similar to this command.".to_string(),
        ),
    ];
    let base = "https://redis.io/docs/latest/";
    let fetch = |url: &str, _: &str, _: &str| {
        if url == catalog("redis") {
            return ok(
                &pages
                    .iter()
                    .map(|(p, _)| format!("<loc>{base}{p}/</loc>"))
                    .collect::<String>(),
                "",
            );
        }
        let key = url
            .strip_prefix(base)
            .unwrap()
            .strip_suffix("/index.html.md")
            .unwrap();
        ok(&pages.iter().find(|(p, _)| *p == key).unwrap().1, "")
    };
    assert!(sync_site("redis", &path, &fetch, false).unwrap()["errors"]
        .as_object()
        .unwrap()
        .is_empty());
    rebuild(&path).unwrap();
    assert_eq!(
        lookup(&path, "redis", "SET NX EX", &[])["hits"][0]["title"],
        "SET"
    );
}

#[test]
fn html_boundaries() {
    for (key, start, end) in [
        ("aistor", "<article id=\"nd-page\">", "</article>"),
        (
            "typescript",
            "<main><div id=\"handbook-content\"><h1>Handbook</h1><article>",
            "</article></div></main>",
        ),
        ("rust", "<main>", "</main>"),
    ] {
        let page = format!("{start}<h1>Reference</h1><nav>Discard</nav><p>Meaningful text for our reference page.</p><script>Discard</script><pre># Not a header</pre>{end}<article>Discard</article>");
        let out = normalize(key, &page, "").unwrap();
        assert!(!out.contains("Discard"), "{key}: {out}");
        assert!(
            normalize(key, page.split(end).next().unwrap(), "").is_err(),
            "{key}"
        );
    }
}

#[test]
fn entities_and_cdata_follow_python_html_parser() {
    let page = "<article><h1>T&amp;C &lt;x&gt; &copy; &#169; &#x41;</h1><p>Body text long enough to be a real document &nbsp;here.</p><script>if (a</article>) {}</script><p>tail</p></article>";
    let out = normalize("deepseek", page, "").unwrap();
    assert!(out.starts_with("# T&C <x> © © A"), "{out:?}");
    assert!(
        out.contains("tail"),
        "script content must not end the article: {out:?}"
    );
}

#[test]
fn large_pages_normalize_in_linear_time() {
    // Several MB with tens of thousands of attributed tags, like doc.rust-lang.org print pages.
    let row = "<div class=\"x\" id=\"y\"><span class=\"kw\">fn</span> <a href=\"#a\" title=\"t\">item</a></div>\n";
    let page = format!("<main><h1>Reference</h1><p>Meaningful text for our reference page.</p>{}<script>var a = '</div>';</script></main>", row.repeat(40_000));
    let t = std::time::Instant::now();
    let out = normalize("rust", &page, "").unwrap();
    assert!(out.contains("fn item"));
    assert!(
        t.elapsed().as_secs_f64() < 3.0,
        "took {:?} for {} bytes",
        t.elapsed(),
        page.len()
    );
}

#[test]
fn hostile_tags_do_not_panic_or_stall() {
    for filler in [" ", "/", "a=\"", "x "] {
        let page = format!("<main><h1>Reference</h1><p>Meaningful text for our reference page.</p><a{}>tail</main>", filler.repeat(600_000));
        let t = std::time::Instant::now();
        let _ = normalize("rust", &page, "");
        assert!(
            t.elapsed().as_secs_f64() < 3.0,
            "{filler:?}: {:?}",
            t.elapsed()
        );
    }
}

#[test]
fn hourly_check_only_flags_changed_catalogs() {
    let path = tmp("hourly");
    let jev = Jev::new();
    jev.sync(&path); // creates the database
    let sent = Mutex::new(Vec::new());
    let body = Mutex::new(format!("- [Noul]({URL})"));
    let fetch = |url: &str, etag: &str, _: &str| -> anyhow::Result<Reply> {
        sent.lock()
            .unwrap()
            .push((url.to_string(), etag.to_string()));
        if url != catalog("jev") {
            return Err(HttpError(404).into());
        }
        if etag == "e1"
            && body.lock().unwrap().contains("Noul")
            && !body.lock().unwrap().contains("Score")
        {
            return Ok(None); // 304
        }
        ok(&body.lock().unwrap(), "e1")
    };
    let only_jev = ["jev".to_string()];
    // No stored state: changed.
    let changes = catalog_changes(&path, &fetch, &only_jev).unwrap();
    assert_eq!(
        changes.iter().map(|c| c.site.as_str()).collect::<Vec<_>>(),
        ["jev"]
    );
    save_catalog_state(&path, &changes).unwrap();
    // Same catalog: the stored ETag is sent and a 304 means unchanged.
    assert!(catalog_changes(&path, &fetch, &only_jev)
        .unwrap()
        .is_empty());
    assert_eq!(sent.lock().unwrap().last().unwrap().1, "e1");
    // New content: changed again (ETag ignored because the body differs).
    body.lock()
        .unwrap()
        .push_str(&format!("\n- [Score]({})", URL.replace("noul", "score")));
    assert_eq!(catalog_changes(&path, &fetch, &only_jev).unwrap().len(), 1);
    // A fetch error is not a change (the daily run reports it).
    assert!(catalog_changes(
        &path,
        &|_: &str, _: &str, _: &str| Err(HttpError(500).into()),
        &only_jev
    )
    .unwrap()
    .is_empty());
}

#[test]
fn catalog_state_needs_a_fully_clean_sync() {
    use refdoc::update::sync_is_clean;
    use serde_json::json;
    assert!(sync_is_clean(&json!({"errors": {}})));
    assert!(
        !sync_is_clean(&json!({"errors": {"https://x/a.md": "HTTP 500"}})),
        "page errors: retry next hour"
    );
    assert!(
        !sync_is_clean(&json!({"errors": {}, "interrupted": true})),
        "429: retry next hour"
    );
}

#[test]
fn directus_catalog_without_raw_prefix() {
    let d = links(
        "directus",
        "[all](https://directus.com/docs/llms-full.txt) [a](https://directus.com/docs/guides/items.md) \
         [old](https://directus.com/docs/raw/guides/old.md) [m](https://directus.com/docs/mcp) \
         [stub](https://directus.com/docs/tutorials/workflows.md) [b](https://bad.test/x.md)",
    );
    assert_eq!(
        d.into_iter().collect::<Vec<_>>(),
        [
            "https://directus.com/docs/guides/items.md",
            "https://directus.com/docs/raw/guides/old.md"
        ]
    );
}

const DX: &str = "https://directus.com/docs";

/// `(body, ETag)` or an HTTP status.
type Served = Result<(String, String), u16>;

/// Scripted Directus: a catalog and one reply per URL (missing URL = HTTP 404).
struct Directus {
    index: Mutex<String>,
    pages: Mutex<std::collections::HashMap<String, Served>>,
    requests: Mutex<Vec<(String, String)>>,
}

impl Directus {
    fn new() -> Directus {
        Directus {
            index: Mutex::default(),
            pages: Mutex::default(),
            requests: Mutex::default(),
        }
    }
    fn list(&self, paths: &[&str]) {
        *self.index.lock().unwrap() = paths.iter().map(|p| format!("[x]({DX}{p}) ")).collect();
    }
    fn serve(&self, path: &str, body: &str, etag: &str) {
        self.pages
            .lock()
            .unwrap()
            .insert(format!("{DX}{path}"), Ok((body.into(), etag.into())));
    }
    fn fail(&self, path: &str, code: u16) {
        self.pages
            .lock()
            .unwrap()
            .insert(format!("{DX}{path}"), Err(code));
    }
    fn sync(&self, path: &Path) -> Value {
        let fetch = |url: &str, etag: &str, _: &str| {
            if url == catalog("directus") {
                return ok(&self.index.lock().unwrap(), "");
            }
            self.requests
                .lock()
                .unwrap()
                .push((url.to_string(), etag.to_string()));
            match self.pages.lock().unwrap().get(url) {
                Some(Ok((body, tag))) => ok(body, tag),
                Some(Err(code)) => Err(HttpError(*code).into()),
                None => Err(HttpError(404).into()),
            }
        };
        sync_site("directus", path, &fetch, false).unwrap()
    }
}

fn manual(topic: &str) -> String {
    format!(
        "# {topic}\n\n{}",
        format!("Read {topic} with readItems and createDirectus from the SDK. ").repeat(30)
    )
}

fn rows(path: &Path, sql: &str) -> Vec<(String, i64)> {
    let db = rusqlite::Connection::open(path).unwrap();
    let mut stmt = db.prepare(sql).unwrap();
    let out = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    out
}

#[test]
fn directus_pages_keep_their_row_when_the_url_loses_raw() {
    let path = tmp("directus-move");
    let dx = Directus::new();
    dx.list(&["/raw/guides/items.md", "/raw/guides/files.md"]);
    dx.serve("/raw/guides/items.md", &manual("items"), "r1");
    dx.serve("/raw/guides/files.md", &manual("files"), "r2");
    assert_eq!(dx.sync(&path)["added"], 2);
    rebuild(&path).unwrap();
    let before = rows(&path, "SELECT url,rowid FROM pages ORDER BY rowid");
    // The vendor now lists the same pages without /raw/, with reworded text.
    dx.list(&["/guides/items.md", "/guides/files.md"]);
    dx.serve(
        "/guides/items.md",
        &manual("items").replace("Read", "Fetch"),
        "n1",
    );
    dx.serve(
        "/guides/files.md",
        &manual("files").replace("Read", "Fetch"),
        "n2",
    );
    dx.requests.lock().unwrap().clear();
    let r = dx.sync(&path);
    assert_eq!(
        (
            r["moved"].as_i64(),
            r["changed"].as_i64(),
            r["added"].as_i64(),
            r["unlisted"].as_i64()
        ),
        (Some(2), Some(2), Some(0), Some(0)),
        "{r}"
    );
    // Same rows under the listed URLs; the old URL's validators are not sent to the new URL.
    let after = rows(&path, "SELECT url,rowid FROM pages ORDER BY rowid");
    assert_eq!(
        after.iter().map(|r| r.1).collect::<Vec<_>>(),
        before.iter().map(|r| r.1).collect::<Vec<_>>()
    );
    assert!(after.iter().all(|r| !r.0.contains("/raw/")), "{after:?}");
    assert!(dx
        .requests
        .lock()
        .unwrap()
        .iter()
        .all(|(u, etag)| !u.contains("/raw/") && etag.is_empty()));
    assert_eq!(rebuild(&path).unwrap(), 2);
    let hits = lookup(&path, "directus", "readItems", &[])["hits"].clone();
    let urls: Vec<&str> = hits
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["url"].as_str().unwrap())
        .collect();
    assert!(
        !urls.is_empty() && urls.iter().all(|u| !u.contains("/raw/")),
        "{urls:?}"
    );
}

#[test]
fn directus_move_cannot_lose_the_stored_manual() {
    use refdoc::update::sync_is_clean;
    let path = tmp("directus-outage");
    let dx = Directus::new();
    let pages = ["a", "b", "c", "d", "e"];
    let raw: Vec<String> = pages
        .iter()
        .map(|p| format!("/raw/guides/{p}.md"))
        .collect();
    let new: Vec<String> = pages.iter().map(|p| format!("/guides/{p}.md")).collect();
    dx.list(&raw.iter().map(String::as_str).collect::<Vec<_>>());
    for p in &raw {
        dx.serve(p, &manual(p), "");
    }
    assert_eq!(dx.sync(&path)["added"], 5);
    let stored = rows(&path, "SELECT body,length(body) FROM pages ORDER BY rowid");
    dx.list(&new.iter().map(String::as_str).collect::<Vec<_>>());
    // The new URLs answer 200 with an outage page too short to be a document.
    for p in &new {
        dx.serve(p, "# Service unavailable\n\nRetry later.", "");
    }
    let r = dx.sync(&path);
    assert_eq!(r["errors"].as_object().unwrap().len(), 5, "{r}");
    assert!(!sync_is_clean(&r) && sync_failed("directus", &r));
    assert_eq!(
        rows(&path, "SELECT body,length(body) FROM pages ORDER BY rowid"),
        stored
    );
    // A longer outage page passes as a document but is far shorter: all held, the site fails,
    // and the hold never turns into an acceptance while the whole site looks like this.
    for p in &new {
        dx.serve(
            p,
            "# Service unavailable\n\nThe documentation is temporarily unavailable, retry later.",
            "",
        );
    }
    let r = dx.sync(&path);
    assert_eq!(
        (r["held"].as_object().unwrap().len(), r["changed"].as_i64()),
        (5, Some(0)),
        "{r}"
    );
    assert!(sync_failed("directus", &r) && sync_has_warnings(&r));
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("UPDATE refdoc_held SET first_seen=first_seen-90000", [])
        .unwrap();
    let r = dx.sync(&path);
    assert_eq!(
        (r["held"].as_object().unwrap().len(), r["changed"].as_i64()),
        (5, Some(0)),
        "{r}"
    );
    assert_eq!(
        rows(&path, "SELECT body,length(body) FROM pages ORDER BY rowid"),
        stored
    );
    let manifest = rows(&path, "SELECT catalog,1 FROM sites")[0].0.clone();
    assert_eq!(manifest.matches(".md").count(), 5, "{manifest}");
}

#[test]
fn directus_navigation_stub_and_redirected_page() {
    let path = tmp("directus-stub");
    let dx = Directus::new();
    let stub =
        "---\ntitle: Integrations\ndescription: Connect tools.\n---\n\n<IntegrationsList />\n";
    dx.list(&[
        "/guides/items.md",
        "/guides/integrations.md",
        "/tutorials/stripe.md",
        "/tutorials/gone.md",
    ]);
    dx.serve("/guides/items.md", &manual("items"), "");
    // A navigation category: front matter and a component tag, no text.
    dx.serve("/guides/integrations.md", stub, "");
    // The vendor redirects this Markdown URL to HTML; the old raw URL still serves it.
    dx.fail("/tutorials/stripe.md", 301);
    dx.serve(
        "/raw/tutorials/stripe.md",
        "# Stripe hook\n\nCreate new customers in Stripe from a custom hook.\n",
        "s1",
    );
    // 404 with no raw copy either: an ordinary page error.
    let r = dx.sync(&path);
    assert_eq!(
        r["errors"].as_object().unwrap().keys().collect::<Vec<_>>(),
        [&format!("{DX}/tutorials/gone.md")],
        "{r}"
    );
    assert_eq!(
        (
            r["added"].as_i64(),
            r["skipped"].as_i64(),
            r["listed"].as_i64()
        ),
        (Some(2), Some(1), Some(3)),
        "{r}"
    );
    assert!(
        !sync_failed("directus", &r),
        "one page of three is a warning"
    );
    assert!(sync_has_warnings(&r), "--strict still fails on it");
    rebuild(&path).unwrap();
    let hit = lookup(&path, "directus", "Stripe customers hook", &[])["hits"][0].clone();
    assert_eq!(hit["url"], format!("{DX}/tutorials/stripe.md"));
    let manifest = rows(&path, "SELECT catalog,1 FROM sites")[0].0.clone();
    assert!(
        !manifest.contains("integrations") && manifest.contains("stripe.md"),
        "{manifest}"
    );
    // A stored page that later becomes a stub is unlisted (kept, stale), not a permanent error.
    dx.serve(
        "/guides/items.md",
        &stub.replace("Integrations", "Items"),
        "",
    );
    let r = dx.sync(&path);
    assert!(
        r["errors"].get(format!("{DX}/guides/items.md")).is_none(),
        "{r}"
    );
    assert_eq!(
        rows(
            &path,
            "SELECT url,listed FROM pages WHERE url LIKE '%items.md'"
        ),
        [(format!("{DX}/guides/items.md"), 0)]
    );
    assert!(!rows(&path, "SELECT catalog,1 FROM sites")[0]
        .0
        .contains("items.md"));
    // Only this shape is a stub: other sites, and Directus pages without front matter, are errors.
    let why = |site, raw| {
        normalize(site, raw, "https://x/y.md")
            .unwrap_err()
            .to_string()
    };
    assert_eq!(why("jev", stub), "missing document");
    assert_eq!(why("directus", stub), "navigation stub");
    assert_eq!(
        why("directus", "# Service unavailable\n\nRetry later."),
        "missing document"
    ); // The description from the front matter is part of the page, as it was in the raw format.
    assert_eq!(
        normalize(
            "directus",
            "---\ntitle: Extensions\ndescription: All about extensions\n---\n\nLearn about extensions\n",
            "https://x/y.md"
        )
        .unwrap(),
        "# Extensions\n\n> All about extensions\n\nLearn about extensions"
    );
}

#[test]
fn directus_many_stubs_are_an_outage_not_a_catalog_change() {
    let path = tmp("directus-stubs");
    let dx = Directus::new();
    let paths: Vec<String> = (0..6).map(|i| format!("/guides/p{i}.md")).collect();
    dx.list(&paths.iter().map(String::as_str).collect::<Vec<_>>());
    for p in &paths {
        dx.serve(p, &manual(p), "");
    }
    assert_eq!(dx.sync(&path)["added"], 6);
    for p in &paths {
        dx.serve(p, "---\ntitle: Docs\n---\n\n<Maintenance />\n", "");
    }
    let r = dx.sync(&path);
    assert_eq!(r["errors"].as_object().unwrap().len(), 6, "{r}");
    assert!(sync_failed("directus", &r));
    assert_eq!(
        rows(&path, "SELECT url,listed FROM pages WHERE listed").len(),
        6
    );
    assert_eq!(
        rows(&path, "SELECT catalog,1 FROM sites")[0]
            .0
            .matches(".md")
            .count(),
        6
    );
}

#[test]
fn directus_rate_limit_on_the_raw_fallback_stops_the_site() {
    let path = tmp("directus-429");
    let dx = Directus::new();
    dx.list(&["/guides/a.md", "/guides/b.md", "/guides/c.md"]);
    for p in ["a", "b", "c"] {
        dx.fail(&format!("/guides/{p}.md"), 301);
        dx.fail(&format!("/raw/guides/{p}.md"), 429);
    }
    let r = dx.sync(&path);
    assert_eq!(r["interrupted"], true, "{r}");
    assert_eq!(
        dx.requests.lock().unwrap().len(),
        2,
        "one page, one fallback, then stop"
    );
    assert!(sync_failed("directus", &r));
}

#[test]
fn persistent_shrink_is_held_then_accepted() {
    use refdoc::update::sync_is_clean;
    let path = tmp("shrink");
    let jev = Jev::new();
    let long = format!(
        "{BODY}{}",
        "More detail about the noul primitive. ".repeat(40)
    );
    let short = "# Noul\n\n## Response\nThe noul page moved; this stub keeps a short summary.\n";
    jev.set(Some(&long), "v1");
    jev.sync(&path);
    rebuild(&path).unwrap();
    let before = lookup(&path, "jev", "probability", &[])["hits"][0].clone();
    // First sight of a much shorter page: keep the old text, flag it stale, not a failure.
    jev.set(Some(short), "v2");
    let r = jev.sync(&path);
    assert!(r["errors"].as_object().unwrap().is_empty(), "{r}");
    assert!(r["held"].get(URL).is_some(), "{r}");
    assert!(sync_is_clean(&r) && !sync_failed("jev", &json_listed(&r, 900)));
    assert!(sync_has_warnings(&r), "--strict reports a held page");
    assert_eq!(rebuild(&path).unwrap(), 0);
    let held = lookup(&path, "jev", "probability", &[])["hits"][0].clone();
    assert_eq!(
        (held["sha256"].clone(), held["stale"].clone()),
        (before["sha256"].clone(), Value::Bool(true))
    );
    // Same short page a little later: still held, and the request still carries the validator of
    // the stored copy, not of the rejected one.
    assert!(jev.sync(&path)["held"].get(URL).is_some());
    assert_eq!(jev.requests.lock().unwrap().last().unwrap().1, "v1");
    // A different short page restarts the clock.
    let db = rusqlite::Connection::open(&path).unwrap();
    let age = |hours: i64| {
        db.execute(
            "UPDATE refdoc_held SET first_seen=first_seen-?",
            [hours * 3600],
        )
        .unwrap();
    };
    age(30);
    jev.set(Some(&short.replace("short summary", "brief summary")), "v3");
    assert!(jev.sync(&path)["held"].get(URL).is_some());
    // Unchanged for longer than the hold period: accepted as a normal change.
    age(21);
    let r = jev.sync(&path);
    assert_eq!(r["changed"], 1, "{r}");
    assert!(r["held"].as_object().unwrap().is_empty());
    assert_eq!(rebuild(&path).unwrap(), 1);
    let now = lookup(&path, "jev", "brief summary", &[])["hits"][0].clone();
    assert_eq!(now["stale"], false);
    assert_eq!(rows(&path, "SELECT url,first_seen FROM refdoc_held"), []);
    assert_eq!(jev.sync(&path)["identical"], 1);
    assert_eq!(jev.requests.lock().unwrap().last().unwrap().1, "v3");
}

fn json_listed(report: &Value, listed: u64) -> Value {
    let mut r = report.clone();
    r["listed"] = listed.into();
    r
}

#[test]
fn held_page_recovers_when_the_full_text_returns() {
    let short = "# Noul\n\n## Response\nTemporarily unavailable, please retry later.\n";
    for back in ["same text", "not modified"] {
        let path = tmp(&format!("shrink-back-{}", &back[..3]));
        let jev = Jev::new();
        let long = format!(
            "{BODY}{}",
            "More detail about the noul primitive. ".repeat(40)
        );
        jev.set(Some(&long), "v1");
        jev.sync(&path);
        jev.set(Some(short), "v2");
        assert!(jev.sync(&path)["held"].get(URL).is_some());
        assert_eq!(rows(&path, "SELECT url,1 FROM refdoc_held").len(), 1);
        let key = if back == "same text" {
            jev.set(Some(&long), "v1");
            "identical"
        } else {
            jev.set(None, "");
            "not_modified"
        };
        let r = jev.sync(&path);
        assert_eq!(r[key], 1, "{back}: {r}");
        assert!(r["held"].as_object().unwrap().is_empty());
        assert_eq!(rows(&path, "SELECT url,1 FROM refdoc_held"), [], "{back}");
        rebuild(&path).unwrap();
        assert_eq!(
            lookup(&path, "jev", "probability", &[])["hits"][0]["stale"],
            false,
            "{back}"
        );
    }
}

#[test]
fn ripe_holds_are_released_only_after_the_whole_site_was_seen() {
    let path = tmp("shrink-order");
    let dx = Directus::new();
    let paths: Vec<String> = (0..8).map(|i| format!("/guides/p{i}.md")).collect();
    dx.list(&paths.iter().map(String::as_str).collect::<Vec<_>>());
    for p in &paths {
        dx.serve(p, &manual(p), "");
    }
    assert_eq!(dx.sync(&path)["added"], 8);
    let stored = rows(&path, "SELECT url,length(body) FROM pages ORDER BY url");
    let short = "# Docs\n\nThe documentation is temporarily unavailable, retry later.";
    // Three pages shrink and stay short for a day: within the limit, they would be accepted.
    for p in &paths[..3] {
        dx.serve(p, short, "");
    }
    assert_eq!(dx.sync(&path)["held"].as_object().unwrap().len(), 3);
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("UPDATE refdoc_held SET first_seen=first_seen-90000", [])
        .unwrap();
    // On the next run three more pages, later in the catalog, are short as well.
    for p in &paths[3..6] {
        dx.serve(p, short, "");
    }
    let r = dx.sync(&path);
    assert_eq!(
        (r["held"].as_object().unwrap().len(), r["changed"].as_i64()),
        (6, Some(0)),
        "{r}"
    );
    assert!(sync_failed("directus", &r));
    assert_eq!(
        rows(&path, "SELECT url,length(body) FROM pages ORDER BY url"),
        stored
    );
    // Back to three short pages: the ripe ones are accepted.
    for p in &paths[3..6] {
        dx.serve(p, &manual(p), "");
    }
    let r = dx.sync(&path);
    assert_eq!(
        (r["held"].as_object().unwrap().len(), r["changed"].as_i64()),
        (0, Some(3)),
        "{r}"
    );
    assert_eq!(rows(&path, "SELECT url,1 FROM refdoc_held"), []);
    assert_eq!(
        rows(&path, "SELECT url,1 FROM pages WHERE error IS NOT NULL"),
        []
    );
}

#[test]
fn hold_is_dropped_when_the_page_then_fails() {
    let path = tmp("shrink-error");
    let jev = Jev::new();
    jev.set(
        Some(&format!(
            "{BODY}{}",
            "More detail about the noul primitive. ".repeat(40)
        )),
        "v1",
    );
    jev.sync(&path);
    jev.set(
        Some("# Noul\n\n## Response\nTemporarily unavailable, please retry later.\n"),
        "v2",
    );
    assert!(jev.sync(&path)["held"].get(URL).is_some());
    jev.set(Some("<html>Access denied</html>"), "");
    assert!(jev.sync(&path)["errors"].get(URL).is_some());
    assert_eq!(rows(&path, "SELECT url,1 FROM refdoc_held"), []);
}

#[test]
fn hold_ends_when_the_page_leaves_the_catalog() {
    let path = tmp("shrink-unlisted");
    let jev = Jev::new();
    jev.set(
        Some(&format!(
            "{BODY}{}",
            "More detail about the noul primitive. ".repeat(40)
        )),
        "v1",
    );
    jev.sync(&path);
    jev.set(
        Some("# Noul\n\n## Response\nTemporarily unavailable, please retry later.\n"),
        "v2",
    );
    assert!(jev.sync(&path)["held"].get(URL).is_some());
    *jev.index.lock().unwrap() = "- [Other](https://docs.typesafe.ai/primitives/other.md)".into();
    let other = Jev::new();
    *other.index.lock().unwrap() = jev.index.lock().unwrap().clone();
    let fetch = |url: &str, _: &str, _: &str| {
        if url == catalog("jev") {
            return ok(&other.index.lock().unwrap(), "");
        }
        ok(BODY, "o1")
    };
    assert_eq!(
        sync_site("jev", &path, &fetch, false).unwrap()["unlisted"],
        1
    );
    assert_eq!(rows(&path, "SELECT url,1 FROM refdoc_held"), []);
}

#[test]
fn exit_status_separates_page_errors_from_site_failures() {
    use serde_json::json;
    let page = |n: usize| -> Value {
        (0..n)
            .map(|i| (format!("https://x/{i}.md"), json!("HTTP 503")))
            .collect::<serde_json::Map<_, _>>()
            .into()
    };
    assert!(!sync_failed("jev", &json!({"errors": {}, "listed": 900})));
    assert!(
        !sync_failed("jev", &json!({"errors": page(2), "listed": 900})),
        "two of 900 pages: a warning"
    );
    assert!(
        !sync_failed("jev", &json!({"errors": page(3), "listed": 20})),
        "up to three pages tolerated"
    );
    assert!(
        sync_failed("jev", &json!({"errors": page(4), "listed": 20})),
        "four of 20 pages"
    );
    assert!(
        sync_failed("jev", &json!({"errors": page(19), "listed": 900})),
        "more than 2%"
    );
    assert!(
        sync_failed("jev", &json!({"errors": page(3), "listed": 3})),
        "every listed page failed"
    );
    assert!(
        sync_failed(
            "jev",
            &json!({"errors": {}, "held": page(19), "listed": 900})
        ),
        "mass shrink"
    );
    assert!(!sync_failed(
        "jev",
        &json!({"errors": {}, "held": page(2), "listed": 900})
    ));
    assert!(
        sync_failed(
            "jev",
            &json!({"errors": page(2), "held": page(2), "listed": 20})
        ),
        "errors and held pages count together"
    );
    assert!(
        sync_failed("jev", &json!({"errors": {catalog("jev"): "HTTP 500"}})),
        "catalog error"
    );
    assert!(
        sync_failed(
            "jev",
            &json!({"errors": {}, "interrupted": true, "listed": 900})
        ),
        "429"
    );
    assert!(!sync_has_warnings(&json!({"errors": {}, "held": {}})));
    assert!(sync_has_warnings(&json!({"errors": page(1), "held": {}})));
    assert!(sync_has_warnings(&json!({"errors": {}, "held": page(1)})));
}
