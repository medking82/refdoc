//! Behavior port of magpie-docs `test_reference.py` and `test_manuals.py` (updater side).

use refdoc::update::{
    catalog_changes, links, next_pages, normalize, python_pages, rebuild, save_catalog_state,
    status, sync_site, HttpError, Reply, CATALOG_URLS,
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
