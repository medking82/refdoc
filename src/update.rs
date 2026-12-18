//! Official-documentation updater: catalog discovery, fetching, normalization and the shared
//! SQLite snapshot. Port of magpie-docs `reference.py` + `manuals.py`; the database layout and
//! stored text are identical, so either implementation can update or read the same file.

use crate::html::{parse, Article};
use anyhow::{anyhow, bail, Result};
use fancy_regex::Regex as FRegex;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read;
use std::path::Path;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const CATALOG_URLS: [(&str, &str); 14] = crate::CATALOGS;
const MANUALS: [&str; 8] = [
    "aistor",
    "redis",
    "shopify",
    "directus",
    "typescript",
    "python",
    "nextjs",
    "rust",
];
const USER_AGENT: &str = "MagpieDocs/0.4 (personal reference index)";
const LIMIT: usize = 8 * 1024 * 1024;

/// `(body bytes, ETag, Last-Modified)`, or `None` for 304 Not Modified.
pub type Reply = Option<(Vec<u8>, String, String)>;
/// `fetch(url, etag, modified)`.
pub type Fetch<'a> = &'a (dyn Fn(&str, &str, &str) -> Result<Reply> + Sync);

/// A non-success HTTP status (Python `HTTPError`).
#[derive(Debug)]
pub struct HttpError(pub u16);
impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "HTTP {}", self.0)
    }
}
impl std::error::Error for HttpError {}

/// Rejected content or catalog (Python `ValueError`).
#[derive(Debug)]
pub struct Invalid(pub String);
impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Invalid {}

/// Text decoding failure (Python `UnicodeDecodeError`).
#[derive(Debug)]
pub struct Decode;
impl std::fmt::Display for Decode {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("UnicodeDecodeError")
    }
}
impl std::error::Error for Decode {}

fn invalid(msg: &str) -> anyhow::Error {
    Invalid(msg.into()).into()
}

fn re(p: &str) -> Regex {
    Regex::new(p).unwrap()
}

fn fre(p: &str) -> FRegex {
    FRegex::new(p).unwrap()
}

/// Python `str.isspace` (Rust `char::is_whitespace` plus the C0 separators).
fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

fn py_strip(s: &str) -> &str {
    s.trim_matches(py_space)
}

/// Python `str.splitlines()`.
fn splitlines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if matches!(
            c,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        ) {
            out.push(&s[start..i]);
            let mut next = i + c.len_utf8();
            if c == '\r' && it.peek().is_some_and(|(_, d)| *d == '\n') {
                it.next();
                next += 1;
            }
            start = next;
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

fn chars(s: &str) -> usize {
    s.chars().count()
}

fn take(s: &str, n: usize) -> &str {
    s.char_indices().nth(n).map_or(s, |(i, _)| &s[..i])
}

fn decode(body: &[u8]) -> Result<String> {
    let body = body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(body);
    String::from_utf8(body.to_vec()).map_err(|_| Decode.into())
}

pub fn now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // Howard Hinnant's civil_from_days
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}+00:00",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

// ---------------------------------------------------------------- URLs

struct Split<'a> {
    path: &'a str,
    query: &'a str,
    fragment: &'a str,
}

/// `urllib.parse.urlsplit` for absolute URLs; tab/CR/LF must be removed by the caller first.
fn split(clean: &str) -> Split<'_> {
    let rest = clean.split_once("://").map_or(clean, |(_, r)| r);
    let (rest, fragment) = rest.split_once('#').unwrap_or((rest, ""));
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let cut = rest.find('/').unwrap_or(rest.len());
    Split {
        path: &rest[cut..],
        query,
        fragment,
    }
}

fn clean(url: &str) -> String {
    url.chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect()
}

fn host_of(catalog: &str) -> &str {
    let rest = catalog.split_once("://").map_or(catalog, |(_, r)| r);
    &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())]
}

fn catalog_of(site: &str) -> &'static str {
    CATALOG_URLS
        .iter()
        .find(|(s, _)| *s == site)
        .map(|(_, c)| *c)
        .unwrap()
}

static LOC: LazyLock<Regex> = LazyLock::new(|| re(r"<loc>([^<]+)</loc>"));
static MDLINK: LazyLock<Regex> = LazyLock::new(|| re(r"\]\((https://[^)]+)\)"));
static PATH_OK: LazyLock<Regex> = LazyLock::new(|| re(r"^/[a-zA-Z0-9_./-]*$"));
static CLAUDE_API: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"^/docs/en/(?:get-started|home|(?:models|build-with-claude|agents-and-tools|about-claude|release-notes)/.+|api/(?:[^/]+|(?:messages|models)/.+))\.md$",
    )
});

/// Link discovery for the six `llms.txt`/sitemap sites (Python `reference.discover`).
pub fn discover(site: &str, raw: &str) -> Result<Vec<String>> {
    let host = host_of(catalog_of(site));
    let pattern = if site == "deepseek" { &*LOC } else { &*MDLINK };
    let mut targets = BTreeSet::new();
    for c in pattern.captures_iter(raw) {
        let mut url = c[1].to_string();
        if !url.starts_with(&format!("https://{host}/")) || chars(&url) > 320 {
            continue;
        }
        let cleaned = clean(&url);
        let p = split(&cleaned);
        if !PATH_OK.is_match(p.path) || p.path.contains("..") || !p.fragment.is_empty() {
            continue;
        }
        if !p.query.is_empty()
            && !(site == "codex" && (p.query == "surface=cli" || p.query == "surface=ide"))
        {
            continue;
        }
        if site == "antigravity" && p.path.ends_with('/') {
            url = format!("{}.md", url.trim_end_matches('/'));
        }
        if (site == "codex" || site == "antigravity") && !p.path.starts_with("/docs/") {
            continue;
        }
        if site == "claude" && !p.path.starts_with("/docs/en/") {
            continue;
        }
        if url == "https://code.claude.com/docs/en/claude-tag.md" {
            url = "https://claude.com/docs/claude-tag/overview.md".into();
        }
        if site == "claude-api" && !CLAUDE_API.is_match(p.path) {
            continue;
        }
        if site == "deepseek" || split(&clean(&url)).path.ends_with(".md") {
            targets.insert(url);
        }
    }
    if !(1..=600).contains(&targets.len()) {
        return Err(invalid("invalid catalog size"));
    }
    Ok(targets.into_iter().collect())
}

static SHOP: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"^(?:/docs/(?:api/(?:usage|functions/latest|webhooks/latest|liquid|shopify-cli/(?:app|theme))(?:/.*)?|api/(?:admin-graphql|storefront)/latest(?:/(?:queries|mutations)/(?:product|inventory|collection|order|cart|metaobject|metafield|webhook|shop|bulkOperation|discount)\w*|/objects/(?:Product|ProductVariant|InventoryItem|InventoryLevel|Collection|Order|Cart|Customer|Metafield|Metaobject|Shop|DiscountNode))?|apps/build(?:/(?:authentication-authorization|events|functions|metafields|metaobjects|discounts|product-merchandising|orders-fulfillment|cli-for-apps|markets)(?:/.*)?|/checkout)?|storefronts/themes(?:/architecture(?:/.*)?)?))$",
    )
});
static REDIS: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"^(?:/docs/latest/(?:commands/[\w.-]+|develop/(?:clients|data-types|reference|using-commands|get-started|programmability)(?:/.*)?|operate/oss_and_stack/(?:install|management|reference)(?:/.*)?)/)$",
    )
});
static TS_HREF: LazyLock<Regex> = LazyLock::new(|| re(r##"href="(/docs/handbook/[^"#]+\.html)""##));
static RUST_HREF: LazyLock<Regex> =
    LazyLock::new(|| re(r#"href="((?:\w+/)?index\.html|primitive\.\w+\.html)""#));
// The catalog listed `/docs/raw/<page>.md` until December 2026 and `/docs/<page>.md` since.
static DIRECTUS: LazyLock<Regex> =
    LazyLock::new(|| re(r"\]\((https://directus.com/docs/[^)]+\.md)\)"));
static MANUAL_PATH: LazyLock<Regex> = LazyLock::new(|| re(r"^/[a-zA-Z0-9_./-]+$"));
static DIRECTUS_STUB: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^/docs/(?:raw/)?tutorials/(?:migration|projects|tips-and-tricks|workflows)\.md$")
});

/// Link selection for the developer manuals (Python `manuals.links`).
pub fn links(site: &str, raw: &str) -> BTreeSet<String> {
    let origin = format!("https://{}", host_of(catalog_of(site)));
    let urls: Vec<String> = match site {
        "typescript" => {
            let mut u: Vec<String> = TS_HREF
                .captures_iter(raw)
                .map(|c| format!("{origin}{}", &c[1]))
                .collect();
            u.push(format!("{origin}/tsconfig/"));
            u
        }
        "rust" => {
            let mut u: Vec<String> = RUST_HREF
                .captures_iter(raw)
                .map(|c| format!("{origin}/std/{}", &c[1]))
                .collect();
            u.extend(
                [
                    "book",
                    "reference",
                    "cargo",
                    "edition-guide",
                    "rust-by-example",
                ]
                .iter()
                .map(|s| format!("{origin}/{s}/print.html")),
            );
            u.extend(
                [
                    "vec/struct.Vec",
                    "option/enum.Option",
                    "result/enum.Result",
                    "string/struct.String",
                    "collections/struct.HashMap",
                    "collections/struct.HashSet",
                    "iter/trait.Iterator",
                    "sync/struct.Arc",
                    "sync/struct.Mutex",
                    "rc/struct.Rc",
                    "boxed/struct.Box",
                    "future/trait.Future",
                    "path/struct.Path",
                    "io/trait.Read",
                    "io/trait.Write",
                ]
                .iter()
                .map(|s| format!("{origin}/std/{s}.html")),
            );
            u
        }
        "directus" => DIRECTUS
            .captures_iter(raw)
            .map(|c| c[1].to_string())
            .collect(),
        _ => LOC.captures_iter(raw).map(|c| c[1].to_string()).collect(),
    };
    let mut targets = BTreeSet::new();
    for mut url in urls {
        if !url.starts_with(&format!("{origin}/")) || chars(&url) > 320 {
            continue;
        }
        let path = url[origin.len()..].to_string();
        if !MANUAL_PATH.is_match(&path) || path.contains("..") || path.contains("//") {
            continue;
        }
        // These raw navigation stubs contain just a title and an empty quote.
        if site == "directus" && DIRECTUS_STUB.is_match(&path) {
            continue;
        }
        if site == "shopify" {
            if !SHOP.is_match(&path) {
                continue;
            }
            if path
                == "/docs/apps/build/orders-fulfillment/order-management-apps/manage-test-orders"
            {
                url = format!("{}/edit-orders", url.rsplit_once('/').unwrap().0);
            }
            url.push_str(".md");
        }
        if site == "redis" {
            if !REDIS.is_match(&path) {
                continue;
            }
            url.push_str("index.html.md");
        }
        if site == "aistor" && !(path.starts_with("/aistor/") && path.ends_with('/')) {
            continue;
        }
        targets.insert(url);
    }
    targets
}

static PY_ENTRY: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:[\w-]+/)*[\w.-]+\.txt$"));
static PY_UNDERLINE: LazyLock<FRegex> = LazyLock::new(|| fre(r"(?m)^([^\n]+)\n([*=~^\-])\2{2,}$"));

/// Pages of the CPython text documentation archive (Python `manuals.python_pages`).
pub fn python_pages(data: &[u8], version: &str) -> Result<BTreeMap<String, String>> {
    let mut pages = BTreeMap::new();
    let prefix = format!("python-{version}-docs-text/");
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(data))?;
    let mut total = 0u64;
    for i in 0..archive.len() {
        total += archive.by_index_raw(i)?.size();
    }
    if archive.len() > 1800 || total > 96 * 1024 * 1024 {
        return Err(invalid("oversized Python archive"));
    }
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name()?.to_string();
        let path = name.strip_prefix(&prefix).unwrap_or(&name).to_string();
        if !name.starts_with(&prefix) || path.contains("..") || !PY_ENTRY.is_match(&path) {
            continue;
        }
        if entry.size() > 4 * 1024 * 1024 {
            return Err(invalid("oversized Python page"));
        }
        let mut raw = Vec::new();
        // The header size is untrusted: cap the decompressed bytes as well.
        (&mut entry)
            .take(4 * 1024 * 1024 + 1)
            .read_to_end(&mut raw)?;
        if raw.len() > 4 * 1024 * 1024 {
            return Err(invalid("oversized Python page"));
        }
        let text = String::from_utf8(raw).map_err(|_| anyhow::Error::from(Decode))?;
        let body = py_strip(&text);
        if body.is_empty() {
            continue;
        }
        let mut body = PY_UNDERLINE
            .replace_all(body, |c: &fancy_regex::Captures| {
                let level = "=*-=~^".find(&c[2]).unwrap() + 1;
                format!("{} {}", "#".repeat(level), &c[1])
            })
            .into_owned();
        if !body.starts_with("# ") {
            body = format!("# {}", body.trim_start_matches(['#', ' ']));
        }
        let url = format!(
            "https://docs.python.org/{version}/{}.html",
            &path[..path.len() - 4]
        );
        if pages.contains_key(&url) {
            return Err(invalid("duplicate Python URL"));
        }
        pages.insert(url, body);
    }
    Ok(pages)
}

static NEXT_FRONT: LazyLock<FRegex> =
    LazyLock::new(|| fre(r"(?m)^---\ntitle: [^\n]+\n(?:(?!^---$)[^\n]*\n)*?url:([^\n]*)$"));
static NEXT_URL: LazyLock<Regex> =
    LazyLock::new(|| re(r"^https://nextjs\.org/docs(?:/[a-zA-Z0-9_./-]+)?$"));

/// Split the Next.js `llms-full.txt` bundle at page front matter (Python `manuals.next_pages`).
pub fn next_pages(raw: &str) -> Result<BTreeMap<String, String>> {
    let mut pages = BTreeMap::new();
    let entries: Vec<(usize, String)> = NEXT_FRONT
        .captures_iter(raw)
        .map(|c| {
            c.map(|c| (c.get(0).unwrap().start(), c[1].to_string()))
                .map_err(|e| anyhow!("{e}"))
        })
        .collect::<Result<_>>()?;
    for (i, (start, url)) in entries.iter().enumerate() {
        let url = py_strip(url);
        let url = url.strip_prefix('"').unwrap_or(url);
        let url = url.strip_suffix('"').unwrap_or(url);
        if pages.contains_key(url) || url.contains("..") || !NEXT_URL.is_match(url) {
            return Err(invalid("bad Next.js URL"));
        }
        let end = entries.get(i + 1).map_or(raw.len(), |e| e.0);
        pages.insert(url.to_string(), raw[*start..end].to_string());
    }
    Ok(pages)
}

static PY_ARCHIVE: LazyLock<Regex> =
    LazyLock::new(|| re(r#"href="(archives/python-(3\.\d+)-docs-text\.zip)""#));

/// Catalog of one developer manual: target URLs and any pages already contained in the catalog.
pub fn catalog(
    site: &str,
    raw: &str,
    fetch: Fetch,
) -> Result<(Vec<String>, HashMap<String, String>)> {
    let pages: BTreeMap<String, String> = match site {
        "nextjs" => next_pages(raw)?,
        "python" => {
            let c = PY_ARCHIVE
                .captures(raw)
                .ok_or_else(|| invalid("no current Python text archive"))?;
            let zip = fetch(&format!("https://docs.python.org/3/{}", &c[1]), "", "")?
                .ok_or_else(|| invalid("not modified"))?;
            python_pages(&zip.0, &c[2])?
        }
        _ => return Ok((links(site, raw).into_iter().collect(), HashMap::new())),
    };
    Ok((pages.keys().cloned().collect(), pages.into_iter().collect()))
}

static AISTOR_ARTICLE: LazyLock<Regex> =
    LazyLock::new(|| re(r#"(?s)<article\b[^>]*\bid="nd-page"[^>]*>(.*?)</article>"#));
static TS_ARTICLE: LazyLock<Regex> =
    LazyLock::new(|| re(r#"(?s)<div id="handbook-content"[^>]*>(.*?)</article>"#));
static MAIN: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)<main\b[^>]*>(.*?)</main>"));
static ARTICLE_OPEN: LazyLock<Regex> = LazyLock::new(|| re(r"<article\b[^>]*>"));

fn article_html(site: &str, raw: &str) -> Result<String> {
    let m = if site == "aistor" {
        AISTOR_ARTICLE.captures(raw)
    } else if site == "typescript" && raw.contains("id=\"handbook-content\"") {
        TS_ARTICLE.captures(raw)
    } else {
        MAIN.captures(raw)
    };
    let m = m.ok_or_else(|| invalid("incomplete main article"))?;
    let text = m[1].replace("<article>", "").replace("</article>", "");
    let text = ARTICLE_OPEN.replace_all(&text, "");
    Ok(format!("<article>{text}</article>"))
}

static HEAD_JOIN: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^(#{1,6})[ \t]*\n+\s*"));
static NOT_MD: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^\s*<(?:!doctype|html)"));
static FRONT_TITLE: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^title: (.+)$"));
static TAG: LazyLock<Regex> = LazyLock::new(|| re(r"<[^<>\n]{0,200}>"));
static FRONT_DESC: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^description: (.+)$"));
static FIRST_H1: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^# [^\n]+"));
static ERROR_H1: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^# (?:404|Not Found|Page Not Found|Just a moment|Access Denied)\b"));

/// Normalize one fetched page to Markdown, or reject it (Python `reference.normalize`).
pub fn normalize(site: &str, raw: &str, url: &str) -> Result<String> {
    let mut raw = raw.to_string();
    if matches!(site, "aistor" | "typescript" | "rust") {
        raw = article_html(site, &raw)?;
    }
    if matches!(site, "deepseek" | "aistor" | "typescript" | "rust") {
        let mut article = Article::default();
        parse(&raw, &mut article);
        if article.active || !raw.contains("</article>") {
            return Err(invalid("incomplete article"));
        }
        raw = article.parts;
        if site != "deepseek" {
            raw = HEAD_JOIN.replace_all(&raw, "$1 ").into_owned();
        }
    } else if NOT_MD.is_match(&raw) {
        return Err(invalid("not markdown"));
    }
    let mut text = py_strip(&raw.replace("\r\n", "\n")).to_string();
    if text.starts_with("---\n") && text.contains("\n---\n") {
        let (front, rest) = text.split_once("\n---\n").unwrap();
        let title = FRONT_TITLE.captures(front).map(|c| c[1].to_string());
        let mut rest = py_strip(rest).to_string();
        // Directus lists navigation categories as pages: a title in the front matter, then
        // nothing or only component tags. Anything else that is short stays an error below.
        if site == "directus" && title.is_some() && py_strip(&TAG.replace_all(&rest, "")).is_empty()
        {
            return Err(invalid(STUB));
        }
        if let Some(t) = title {
            if !rest.starts_with("# ") {
                // Directus keeps the page summary in the front matter (its former raw format
                // printed it as a quote under the title).
                if let Some(d) = FRONT_DESC.captures(front).filter(|_| site == "directus") {
                    rest = format!("> {}\n\n{rest}", d[1].trim_matches(['"', '\'']));
                }
                rest = format!("# {}\n\n{rest}", t.trim_matches(['"', '\'']));
            }
        }
        text = rest;
    }
    let template = site == "shopify"
        && url == "https://shopify.dev/docs/storefronts/themes/architecture/templates/404.md"
        && text.starts_with("# 404\n\nThe `404` template");
    let Some(first) = FIRST_H1.find(&text) else {
        return Err(invalid("missing document"));
    };
    if chars(&text[..first.start()]) > 6000
        || chars(py_strip(&text[first.end()..])) < 25
        || (!template && ERROR_H1.is_match(first.as_str()))
    {
        return Err(invalid("missing document"));
    }
    let body = text[first.start()..].to_string();
    if sections(&body).is_empty() {
        return Err(invalid("no indexable text"));
    }
    Ok(body)
}

static HEADER: LazyLock<Regex> = LazyLock::new(|| re(r"^(#{1,6})\s+(.+)"));
static FENCE: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*(`{3,}|~{3,})"));

/// Heading-bounded blocks of at most ~2200 characters: (title, section path, start line, text).
pub fn sections(body: &str) -> Vec<(String, String, i64, String)> {
    let lines = splitlines(body);
    let Some(first) = lines.first() else {
        return vec![];
    };
    let title = take(py_strip(first.get(2..).unwrap_or("")), 250).to_string();
    let mut headings: BTreeMap<usize, String> = BTreeMap::new();
    let mut fence = String::new();
    let mut block: Vec<&str> = Vec::new();
    let (mut size, mut start) = (0usize, 0i64);
    let mut out = Vec::new();
    let path = |h: &BTreeMap<usize, String>| h.values().cloned().collect::<Vec<_>>().join(" / ");
    for (idx, line) in lines.iter().enumerate().skip(1) {
        let n = idx as i64 + 1;
        let header = if fence.is_empty() {
            HEADER.captures(line)
        } else {
            None
        };
        if !block.is_empty() && (header.is_some() || size + chars(line) > 2200) {
            out.push((title.clone(), path(&headings), start, block.join("\n")));
            block.clear();
            size = 0;
        }
        if let Some(h) = header {
            let level = h[1].len();
            headings.retain(|k, _| *k < level);
            headings.insert(level, take(py_strip(&h[2]), 200).to_string());
            continue;
        }
        if block.is_empty() && py_strip(line).is_empty() {
            continue;
        }
        if let Some(m) = FENCE.captures(line) {
            if fence.is_empty() {
                fence = m[1].to_string();
            } else if m[1].starts_with(&fence) {
                fence.clear();
            }
        }
        if block.is_empty() {
            start = n;
        }
        block.push(line);
        size += chars(line) + 1;
    }
    if !block.is_empty() {
        out.push((title, path(&headings), start, block.join("\n")));
    }
    out
}

// ---------------------------------------------------------------- fetch

/// Plain GET with conditional headers, no redirects, 20 s, 8 MiB (Python `fetch_page`).
pub fn default_fetch(url: &str, etag: &str, modified: &str) -> Result<Reply> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .into();
    let mut req = agent.get(url).header("User-Agent", USER_AGENT);
    if !etag.is_empty() {
        req = req.header("If-None-Match", etag);
    }
    if !modified.is_empty() {
        req = req.header("If-Modified-Since", modified);
    }
    let mut resp = req.call()?;
    let status = resp.status().as_u16();
    if status == 304 && (!etag.is_empty() || !modified.is_empty()) {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        return Err(HttpError(status).into());
    }
    let header = |k: &str| {
        resp.headers()
            .get(k)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string()
    };
    let (etag, modified) = (header("ETag"), header("Last-Modified"));
    let mut body = resp
        .body_mut()
        .with_config()
        .limit(LIMIT as u64 + 1)
        .read_to_vec()?;
    if status != 200 || body.len() > LIMIT {
        return Err(invalid("incomplete or oversized response"));
    }
    if url.ends_with(".gz") {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(&body[..])
            .take(LIMIT as u64 + 1)
            .read_to_end(&mut out)?;
        if out.len() > LIMIT {
            return Err(invalid("oversized sitemap"));
        }
        body = out;
    }
    Ok(Some((body, etag, modified)))
}

/// Python `reference.reason`.
pub fn reason(e: &anyhow::Error) -> String {
    if let Some(h) = e.downcast_ref::<HttpError>() {
        return h.to_string();
    }
    if let Some(v) = e.downcast_ref::<Invalid>() {
        return take(&v.0, 80).to_string();
    }
    if e.downcast_ref::<Decode>().is_some() {
        return "UnicodeDecodeError".into();
    }
    if let Some(u) = e.downcast_ref::<ureq::Error>() {
        return if matches!(u, ureq::Error::Timeout(_)) {
            "TimeoutError"
        } else {
            "URLError"
        }
        .into();
    }
    "Exception".into()
}

fn is_429(e: &anyhow::Error) -> bool {
    e.downcast_ref::<HttpError>().is_some_and(|h| h.0 == 429)
}

// ---------------------------------------------------------------- database

pub fn connect(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        crate::platform::private_dir(parent)?;
    }
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(30))?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE IF NOT EXISTS pages(url TEXT PRIMARY KEY,site,etag,modified,digest,body,checked,changed,error,listed,previous);
         CREATE TABLE IF NOT EXISTS sites(site TEXT PRIMARY KEY,checked,catalog,prior,report);",
    )?;
    Ok(db)
}

/// Per-site report plus the page count (Python `reference.status`).
pub fn status(path: &Path) -> Result<Value> {
    if !path.exists() {
        return Ok(json!({}));
    }
    let db = Connection::open_with_flags(
        crate::platform::ro_uri(path),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )?;
    let mut out = Map::new();
    let rows: Vec<(String, String)> = db
        .prepare("SELECT site,report FROM sites")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    for (site, report) in rows {
        let mut v: Value = serde_json::from_str(&report)?;
        let pages: i64 = db.query_row("SELECT count(*) FROM pages WHERE site=?", [&site], |r| {
            r.get(0)
        })?;
        v["pages"] = json!(pages);
        out.insert(site, v);
    }
    Ok(Value::Object(out))
}

/// `json.dumps(list_of_strings)` byte-for-byte, so catalogs compare equal across writers.
fn py_json_list(items: &[String]) -> String {
    let esc = |s: &String| {
        let mut out = String::from("\"");
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 || (c as u32) > 0x7e => {
                    let mut buf = [0u16; 2];
                    for u in c.encode_utf16(&mut buf) {
                        out.push_str(&format!("\\u{u:04x}"));
                    }
                }
                c => out.push(c),
            }
        }
        out.push('"');
        out
    };
    format!("[{}]", items.iter().map(esc).collect::<Vec<_>>().join(", "))
}

struct Previous {
    etag: String,
    modified: String,
    digest: Option<String>,
    error: bool,
    listed: bool,
    size: i64,
}

/// `(body, digest, ETag, Last-Modified, lost more than 60% of the stored text)`.
type Fetched = (String, String, String, String, bool);

enum Outcome {
    Skip,
    Reply(Result<Reply>),
}

/// How long a much shorter page must stay unchanged before it replaces the stored copy.
const HOLD_SECS: i64 = 20 * 3600;
const HELD: &str = "held: document shrank more than 60%";
const STUB: &str = "navigation stub";

fn epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn held_table(db: &Connection) -> Result<()> {
    // Extra table in the shared snapshot; the Python updater ignores it.
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS refdoc_held(url TEXT PRIMARY KEY, digest, first_seen INTEGER)",
    )?;
    Ok(())
}

/// Directus moved every page from `/docs/raw/<page>.md` to `/docs/<page>.md`. Give the stored row
/// the listed URL before fetching, so the page keeps its history: the new text is compared with
/// the old one (shrink guard, `previous`) and no second copy appears in a search. The validators
/// belonged to the old URL and are dropped.
fn adopt_directus_urls(db: &Connection, targets: &[String]) -> Result<i64> {
    let tx = rusqlite::Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let mut n = 0;
    for new in targets.iter().filter(|u| !u.contains("/docs/raw/")) {
        let raw = new.replacen("/docs/", "/docs/raw/", 1);
        n += tx.execute(
            "UPDATE pages SET url=?1,etag=NULL,modified=NULL WHERE url=?2 AND site='directus'
             AND NOT EXISTS (SELECT 1 FROM pages WHERE url=?1)",
            (new, &raw),
        )? as i64;
        tx.execute("DELETE FROM refdoc_held WHERE url=?", [&raw])?;
    }
    tx.commit()?;
    Ok(n)
}

/// More than this many pages of one site failing, held or turning into stubs is not a hiccup.
fn tolerated(listed: usize) -> usize {
    3.max(listed / 50)
}

/// Sync one site (Python `reference.sync_site`).
pub fn sync_site(site: &str, path: &Path, fetch: Fetch, failed_only: bool) -> Result<Value> {
    sync(site, path, fetch, failed_only, false)
}

fn truthy_text(v: rusqlite::types::ValueRef) -> bool {
    use rusqlite::types::ValueRef::*;
    match v {
        Null => false,
        Integer(i) => i != 0,
        Real(f) => f != 0.0,
        Text(t) | Blob(t) => !t.is_empty(),
    }
}

fn sync(site: &str, path: &Path, fetch: Fetch, failed_only: bool, polite: bool) -> Result<Value> {
    let catalog_url = catalog_of(site);
    let mut errors = Map::new();
    let mut count: BTreeMap<&str, i64> = [
        "added",
        "changed",
        "not_modified",
        "identical",
        "skipped",
        "unlisted",
        "moved",
    ]
    .map(|k| (k, 0))
    .into();
    let mut listed: Option<usize> = None;
    let mut interrupted = false;
    let mut held = Map::new();
    // Held pages whose short text is old enough to accept: `(url, body, digest, etag, modified)`.
    let mut ripe: Vec<(String, String, String, String, String)> = Vec::new();
    let mut stubs: BTreeSet<String> = BTreeSet::new();
    let db = connect(path)?;
    held_table(&db)?;
    let old: Option<String> = db
        .query_row("SELECT catalog FROM sites WHERE site=?", [site], |r| {
            r.get(0)
        })
        .optional()?;
    let attempt = (|| -> Result<(Vec<String>, HashMap<String, String>)> {
        let raw = fetch(catalog_url, "", "")?.ok_or_else(|| invalid("not modified"))?;
        let raw = decode(&raw.0)?;
        let (targets, pages) = if MANUALS.contains(&site) {
            let (t, p) = catalog(site, &raw, fetch)?;
            if !(1..=1800).contains(&t.len()) {
                return Err(invalid("invalid developer catalog size"));
            }
            (t, p)
        } else {
            (discover(site, &raw)?, HashMap::new())
        };
        if let Some(old) = &old {
            let n: Vec<Value> = serde_json::from_str(old)?;
            if (targets.len() as f64) < n.len() as f64 * 0.8 {
                return Err(invalid("catalog shrank more than 20%"));
            }
        }
        Ok((targets, pages))
    })();
    let (targets, mut manifest, pages) = match attempt {
        Ok((t, p)) => {
            listed = Some(t.len());
            let m = py_json_list(&t);
            (t, m, p)
        }
        Err(e) => {
            errors.insert(catalog_url.into(), json!(reason(&e)));
            (
                vec![],
                old.clone().unwrap_or_else(|| "[]".into()),
                HashMap::new(),
            )
        }
    };
    if site == "directus" {
        *count.get_mut("moved").unwrap() += adopt_directus_urls(&db, &targets)?;
    }
    let mut previous: HashMap<String, Previous> = HashMap::new();
    {
        let mut stmt = db.prepare(
            "SELECT url,etag,modified,digest,error,listed,length(body) FROM pages WHERE site=?",
        )?;
        let mut rows = stmt.query([site])?;
        while let Some(r) = rows.next()? {
            previous.insert(
                r.get(0)?,
                Previous {
                    etag: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    modified: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    digest: r.get(3)?,
                    error: truthy_text(r.get_ref(4)?),
                    listed: truthy_text(r.get_ref(5)?),
                    size: r.get::<_, Option<i64>>(6)?.unwrap_or(0),
                },
            );
        }
    }
    if !targets.is_empty() {
        let wanted: BTreeSet<&String> = targets.iter().collect();
        let tx = db.unchecked_transaction()?;
        for url in previous.keys().filter(|u| !wanted.contains(u)) {
            tx.execute("UPDATE pages SET listed=0 WHERE url=?", [url])?;
            tx.execute("DELETE FROM refdoc_held WHERE url=?", [url])?;
            *count.get_mut("unlisted").unwrap() += 1;
        }
        tx.commit()?;
    }
    let workers = if MANUALS.contains(&site) && pages.is_empty() && polite {
        3
    } else {
        1
    };
    let download = |url: &String| -> Outcome {
        let row = previous.get(url);
        if failed_only && row.is_some_and(|r| r.listed && !r.error) {
            return Outcome::Skip;
        }
        if let Some(body) = pages.get(url) {
            return Outcome::Reply(Ok(Some((
                body.clone().into_bytes(),
                String::new(),
                String::new(),
            ))));
        }
        if polite && std::env::var_os("REFDOC_REPLAY").is_none() {
            std::thread::sleep(Duration::from_millis(200));
        }
        let (etag, modified) = row.map_or((String::new(), String::new()), |r| {
            (r.etag.clone(), r.modified.clone())
        });
        let reply = fetch(url, &etag, &modified);
        // Directus redirects a few listed Markdown URLs to HTML; the former raw URL still serves them.
        if site == "directus" && !url.contains("/docs/raw/") {
            let moved = reply.as_ref().err().is_some_and(|e| {
                e.downcast_ref::<HttpError>()
                    .is_some_and(|h| (300..400).contains(&h.0) || h.0 == 404)
            });
            if moved {
                if polite && std::env::var_os("REFDOC_REPLAY").is_none() {
                    std::thread::sleep(Duration::from_millis(200));
                }
                match fetch(&url.replacen("/docs/", "/docs/raw/", 1), "", "") {
                    Ok(Some(found)) => return Outcome::Reply(Ok(Some(found))),
                    // A rate limit must stop the site, not hide behind the first error.
                    Err(e) if is_429(&e) => return Outcome::Reply(Err(e)),
                    _ => {}
                }
            }
        }
        Outcome::Reply(reply)
    };
    'batches: for (b, batch) in targets.chunks(workers).enumerate() {
        let replies: Vec<Outcome> = if workers == 1 {
            batch.iter().map(download).collect()
        } else {
            std::thread::scope(|s| {
                let handles: Vec<_> = batch.iter().map(|u| s.spawn(|| download(u))).collect();
                handles
                    .into_iter()
                    .map(|h| {
                        h.join()
                            .unwrap_or(Outcome::Reply(Err(anyhow!("worker panicked"))))
                    })
                    .collect()
            })
        };
        for (offset, (url, reply)) in batch.iter().zip(replies).enumerate() {
            let position = b * workers + offset;
            let row = previous.get(url);
            let reply = match reply {
                Outcome::Skip => {
                    *count.get_mut("skipped").unwrap() += 1;
                    continue;
                }
                Outcome::Reply(r) => r,
            };
            let checked = now();
            let parsed = (|| -> Result<Option<Fetched>> {
                let Some((raw, etag, modified)) = reply? else {
                    if row.is_some() {
                        return Ok(None);
                    }
                    return Err(invalid("not modified without a stored page"));
                };
                let raw = decode(&raw)?;
                let body = normalize(site, &raw, url)?;
                let digest = crate::archive::hex(&Sha256::digest(body.as_bytes()));
                let shrank = row.is_some_and(|r| (chars(&body) as f64) < r.size as f64 * 0.4);
                Ok(Some((body, digest, etag, modified, shrank)))
            })();
            // A page that lost more than 60% of its text keeps the stored copy until the same
            // short text has been served for HOLD_SECS: an outage page must not replace a manual,
            // but a real rewrite must not stay an error forever.
            let parsed = match parsed {
                Ok(Some((body, digest, etag, modified, true))) => {
                    let pending: Option<(String, i64)> = db
                        .query_row(
                            "SELECT digest,first_seen FROM refdoc_held WHERE url=?",
                            [url],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    let since = match pending {
                        Some((d, t)) if d == digest => t,
                        _ => epoch(),
                    };
                    db.execute(
                        "INSERT OR REPLACE INTO refdoc_held VALUES(?,?,?)",
                        (url, &digest, since),
                    )?;
                    db.execute("UPDATE pages SET error=?,listed=1 WHERE url=?", (HELD, url))?;
                    held.insert(url.clone(), json!(HELD));
                    // Old enough to accept, but only once the whole site has been seen.
                    if epoch() - since >= HOLD_SECS {
                        ripe.push((url.clone(), body, digest, etag, modified));
                    }
                    continue;
                }
                Ok(Some((body, digest, etag, modified, false))) => {
                    Ok(Some((body, digest, etag, modified)))
                }
                Ok(None) => Ok(None),
                Err(e) => Err(e),
            };
            if parsed.is_ok() {
                db.execute("DELETE FROM refdoc_held WHERE url=?", [url])?;
            }
            match parsed {
                Ok(None) => {
                    db.execute(
                        "UPDATE pages SET checked=?,error=NULL,listed=1 WHERE url=?",
                        (&checked, url),
                    )?;
                    *count.get_mut("not_modified").unwrap() += 1;
                }
                Ok(Some((body, digest, etag, modified))) => {
                    if row.is_some_and(|r| r.digest.as_deref() == Some(digest.as_str())) {
                        db.execute("UPDATE pages SET checked=?,etag=?,modified=?,error=NULL,listed=1 WHERE url=?", (&checked, &etag, &modified, url))?;
                        *count.get_mut("identical").unwrap() += 1;
                    } else {
                        db.execute(
                            "INSERT INTO pages VALUES(?,?,?,?,?,?,?,?,NULL,1,NULL)
                             ON CONFLICT(url) DO UPDATE SET previous=pages.body,body=excluded.body,digest=excluded.digest,
                             checked=excluded.checked,changed=excluded.changed,etag=excluded.etag,modified=excluded.modified,error=NULL,listed=1",
                            (url, site, &etag, &modified, &digest, &body, &checked, &checked),
                        )?;
                        *count
                            .get_mut(if row.is_some() { "changed" } else { "added" })
                            .unwrap() += 1;
                    }
                }
                Err(e) => {
                    let why = reason(&e);
                    if why == STUB {
                        stubs.insert(url.clone());
                        continue;
                    }
                    errors.insert(url.clone(), json!(why));
                    db.execute("UPDATE pages SET error=?,listed=1 WHERE url=?", (&why, url))?;
                    db.execute("DELETE FROM refdoc_held WHERE url=?", [url])?;
                    if is_429(&e) {
                        interrupted = true;
                        let tx = db.unchecked_transaction()?;
                        for remaining in &targets[position + 1..] {
                            tx.execute(
                                "UPDATE pages SET error='deferred after 429' WHERE url=?",
                                [remaining],
                            )?;
                        }
                        tx.commit()?;
                        break 'batches;
                    }
                }
            }
        }
    }
    // Many pages shrinking together is an outage or a block page, however long it lasts: accept
    // none (the site then counts as failed) until they recover or someone looks. The count is
    // taken after every page was fetched, so the catalog order cannot let some through.
    if held.len() <= tolerated(targets.len()) && !interrupted {
        let at = now();
        for (url, body, digest, etag, modified) in ripe {
            db.execute(
                "UPDATE pages SET previous=body,body=?,digest=?,checked=?,changed=?,etag=?,modified=?,error=NULL,listed=1 WHERE url=?",
                (&body, &digest, &at, &at, &etag, &modified, &url),
            )?;
            db.execute("DELETE FROM refdoc_held WHERE url=?", [&url])?;
            held.remove(&url);
            *count.get_mut("changed").unwrap() += 1;
        }
    }
    // A few navigation stubs are dropped from the catalog (a stored copy becomes unlisted, never
    // deleted). Many at once means the site is serving something else: report them as errors.
    if stubs.len() > tolerated(targets.len()) {
        for url in &stubs {
            errors.insert(url.clone(), json!(STUB));
            db.execute("UPDATE pages SET error=?,listed=1 WHERE url=?", (STUB, url))?;
        }
    } else if !stubs.is_empty() {
        for url in &stubs {
            *count.get_mut("skipped").unwrap() += 1;
            if db.execute("UPDATE pages SET listed=0,error=NULL WHERE url=?", [url])? > 0 {
                *count.get_mut("unlisted").unwrap() += 1;
            }
            db.execute("DELETE FROM refdoc_held WHERE url=?", [url])?;
        }
        let kept: Vec<String> = targets
            .iter()
            .filter(|u| !stubs.contains(*u))
            .cloned()
            .collect();
        listed = Some(kept.len());
        manifest = py_json_list(&kept);
    }
    let mut report = Map::new();
    for (k, v) in count {
        report.insert(k.into(), json!(v));
    }
    report.insert("errors".into(), Value::Object(errors));
    report.insert("held".into(), Value::Object(held));
    if let Some(n) = listed {
        report.insert("listed".into(), json!(n));
    }
    if interrupted {
        report.insert("interrupted".into(), json!(true));
    }
    report.insert("finished".into(), json!(now()));
    let report = Value::Object(report);
    db.execute(
        "INSERT INTO sites VALUES(?,?,?,NULL,?) ON CONFLICT(site) DO UPDATE SET
         checked=excluded.checked,report=excluded.report,prior=CASE WHEN sites.catalog!=excluded.catalog THEN sites.catalog ELSE sites.prior END,catalog=excluded.catalog",
        (site, now(), &manifest, report.to_string()),
    )?;
    Ok(report)
}

/// Re-index changed pages in one transaction; returns the number of re-indexed pages.
pub fn rebuild(path: &Path) -> Result<usize> {
    let mut db = connect(path)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS indexed(id INTEGER PRIMARY KEY,digest,checked,changed);
         CREATE VIRTUAL TABLE IF NOT EXISTS parts USING fts5(title,section,body,page UNINDEXED,line UNINDEXED);
         CREATE TABLE IF NOT EXISTS blocks(page INTEGER,part INTEGER PRIMARY KEY);
         CREATE INDEX IF NOT EXISTS by_page ON blocks(page);",
    )?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let dirty: Vec<i64> = tx
        .prepare("SELECT p.rowid FROM pages p LEFT JOIN indexed i ON i.id=p.rowid WHERE p.digest IS NOT i.digest")?
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    for key in &dirty {
        let body: String =
            tx.query_row("SELECT body FROM pages WHERE rowid=?", [key], |r| r.get(0))?;
        tx.execute(
            "DELETE FROM parts WHERE rowid IN (SELECT part FROM blocks WHERE page=?)",
            [key],
        )?;
        tx.execute("DELETE FROM blocks WHERE page=?", [key])?;
        for (title, section, line, text) in sections(&body) {
            tx.execute(
                "INSERT INTO parts VALUES(?,?,?,?,?)",
                (&title, &section, &text, key, line),
            )?;
            let part = tx.last_insert_rowid();
            tx.execute("INSERT INTO blocks VALUES(?,?)", (key, part))?;
        }
    }
    tx.execute(
        "INSERT OR REPLACE INTO indexed SELECT rowid,digest,checked,changed FROM pages",
        [],
    )?;
    tx.commit()?;
    Ok(dirty.len())
}

/// A site whose catalog differs from the stored state (`refdoc_catalogs`), with what to store
/// once the site has been synced.
#[derive(Debug, Clone)]
pub struct CatalogChange {
    pub site: String,
    pub etag: String,
    pub modified: String,
    pub sha256: String,
}

fn catalog_table(db: &Connection) -> Result<()> {
    // Extra table in the shared snapshot; the Python updater ignores it.
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS refdoc_catalogs(site TEXT PRIMARY KEY, etag, modified, sha256)",
    )?;
    Ok(())
}

/// Cheap hourly check: one conditional request per catalog. Returns the sites whose catalog is new
/// or changed; 304, an identical body or a fetch error count as unchanged.
pub fn catalog_changes(path: &Path, fetch: Fetch, sites: &[String]) -> Result<Vec<CatalogChange>> {
    let db = connect(path)?;
    catalog_table(&db)?;
    let selected: Vec<&str> = if sites.is_empty() {
        CATALOG_URLS.iter().map(|(s, _)| *s).collect()
    } else {
        sites.iter().map(String::as_str).collect()
    };
    let mut out = Vec::new();
    for site in selected {
        let state: Option<(String, String, String)> = db
            .query_row("SELECT coalesce(etag,''),coalesce(modified,''),coalesce(sha256,'') FROM refdoc_catalogs WHERE site=?", [site], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?;
        let (etag, modified, sha) = state.clone().unwrap_or_default();
        // 304, an identical body and fetch errors (left to the daily run) are not changes.
        if let Ok(Some((body, etag, modified))) = fetch(catalog_of(site), &etag, &modified) {
            let digest = crate::archive::hex(&Sha256::digest(&body));
            if state.is_none() || digest != sha {
                out.push(CatalogChange {
                    site: site.to_string(),
                    etag,
                    modified,
                    sha256: digest,
                });
            }
        }
    }
    Ok(out)
}

pub fn save_catalog_state(path: &Path, changes: &[CatalogChange]) -> Result<()> {
    let db = connect(path)?;
    catalog_table(&db)?;
    for c in changes {
        db.execute(
            "INSERT OR REPLACE INTO refdoc_catalogs VALUES(?,?,?,?)",
            (&c.site, &c.etag, &c.modified, &c.sha256),
        )?;
    }
    Ok(())
}

/// Saves every response (after gunzip) so another implementation can replay the same run.
fn record(dir: &Path, url: &str, reply: &Result<Reply>) {
    use std::io::Write;
    let key = crate::archive::hex(&Sha256::digest(url.as_bytes()));
    let entry = match reply {
        Ok(Some((body, etag, modified))) => {
            let _ = std::fs::write(dir.join(&key), body);
            json!({"url": url, "file": key, "etag": etag, "modified": modified})
        }
        Ok(None) => json!({"url": url, "not_modified": true}),
        Err(e) => match e.downcast_ref::<HttpError>() {
            Some(h) => json!({"url": url, "http": h.0}),
            None => {
                json!({"url": url, "error": reason(e), "value_error": e.downcast_ref::<Invalid>().is_some()})
            }
        },
    };
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock();
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("index.jsonl"))
    {
        let _ = writeln!(f, "{entry}");
    }
}

/// A sync whose catalog state may be stored: no catalog or page error and not interrupted by 429.
pub fn sync_is_clean(report: &Value) -> bool {
    report["errors"].as_object().is_some_and(|e| e.is_empty()) && report["interrupted"] != true
}

/// Whether a site's sync counts as failed for the exit status: its catalog could not be read, it
/// was cut short by 429, every listed page failed, or more pages failed or were held (counted
/// together) than a hiccup explains (over three and over 2% of the catalog). Fewer are warnings: stored copies are
/// kept, flagged stale and retried on the next run.
pub fn sync_failed(site: &str, report: &Value) -> bool {
    let size = |k: &str| report[k].as_object().map_or(0, |e| e.len());
    let (n, held) = (size("errors"), size("held"));
    let listed = report["listed"].as_u64().unwrap_or(0) as usize;
    report["errors"].get(catalog_of(site)).is_some()
        || report["interrupted"] == true
        || (n > 0 && n >= listed)
        || n + held > tolerated(listed)
}

/// `--strict`: any page error or held page fails the run.
pub fn sync_has_warnings(report: &Value) -> bool {
    ["errors", "held"]
        .iter()
        .any(|k| report[*k].as_object().is_some_and(|e| !e.is_empty()))
}

/// `refdoc update`: sync the selected sites (six in parallel), then rebuild the index.
/// Returns `false` when a site failed (`sync_failed`), or with `strict` when any page failed.
pub fn run(
    path: &Path,
    sites: &[String],
    failed_only: bool,
    index_only: bool,
    if_changed: bool,
    strict: bool,
) -> Result<bool> {
    let lock_path = path.with_extension("lock");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let lock = crate::platform::lock_file(&lock_path)?;
    if !crate::platform::try_lock(&lock)? {
        bail!("another update holds {}", lock_path.display());
    }
    drop(connect(path)?);
    let recording = std::env::var_os("REFDOC_RECORD").map(std::path::PathBuf::from);
    if let Some(dir) = &recording {
        std::fs::create_dir_all(dir)?;
    }
    // REFDOC_REPLAY=dir serves responses saved by REFDOC_RECORD instead of the network.
    let replay: Option<(std::path::PathBuf, HashMap<String, Value>)> =
        match std::env::var_os("REFDOC_REPLAY") {
            Some(dir) => {
                let dir = std::path::PathBuf::from(dir);
                let mut map = HashMap::new();
                for line in std::fs::read_to_string(dir.join("index.jsonl"))?.lines() {
                    let e: Value = serde_json::from_str(line)?;
                    map.insert(e["url"].as_str().unwrap_or_default().to_string(), e);
                }
                Some((dir, map))
            }
            None => None,
        };
    let fetch = |url: &str, etag: &str, modified: &str| -> Result<Reply> {
        if let Some((dir, map)) = &replay {
            let e = map.get(url).ok_or_else(|| anyhow!("not recorded: {url}"))?;
            if let Some(code) = e["http"].as_u64() {
                return Err(HttpError(code as u16).into());
            }
            if let Some(err) = e["error"].as_str() {
                return Err(if e["value_error"] == true {
                    invalid(err)
                } else {
                    anyhow!("{err}")
                });
            }
            if e["not_modified"] == true {
                return Ok(None);
            }
            let s = |k: &str| e[k].as_str().unwrap_or_default().to_string();
            return Ok(Some((
                std::fs::read(dir.join(s("file")))?,
                s("etag"),
                s("modified"),
            )));
        }
        let r = default_fetch(url, etag, modified);
        if let Some(dir) = &recording {
            record(dir, url, &r);
        }
        r
    };
    let mut selected: Vec<&str> = Vec::new();
    if sites.is_empty() {
        selected = CATALOG_URLS.iter().map(|(s, _)| *s).collect();
    }
    for s in sites {
        if !CATALOG_URLS.iter().any(|(c, _)| c == s) {
            bail!("unknown site {s}");
        }
        if !selected.contains(&s.as_str()) {
            selected.push(s);
        }
    }
    let any_error = std::sync::atomic::AtomicBool::new(false);
    let warnings = std::sync::atomic::AtomicUsize::new(0);
    let changes = if if_changed {
        let owned: Vec<String> = selected.iter().map(|s| s.to_string()).collect();
        let c = catalog_changes(path, &fetch, &owned)?;
        selected.retain(|s| c.iter().any(|x| x.site == *s));
        println!(
            "changed catalogs: {}",
            c.iter()
                .map(|x| x.site.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        c
    } else {
        Vec::new()
    };
    let synced_ok = std::sync::Mutex::new(Vec::<String>::new());
    if !index_only {
        let queue = std::sync::Mutex::new(selected.into_iter());
        std::thread::scope(|s| {
            for _ in 0..6 {
                s.spawn(|| loop {
                    let Some(site) = queue.lock().unwrap().next() else {
                        break;
                    };
                    match sync(site, path, &fetch, failed_only, true) {
                        Ok(r) => {
                            let errs = r["errors"].as_object().cloned().unwrap_or_default();
                            if sync_is_clean(&r) {
                                synced_ok.lock().unwrap().push(site.to_string());
                            }
                            let mut line = r.clone();
                            line["errors"] = json!(errs.len());
                            line["held"] = json!(r["held"].as_object().map_or(0, |h| h.len()));
                            line["sample"] = json!(errs
                                .iter()
                                .take(3)
                                .map(|(k, v)| json!([k, v]))
                                .collect::<Vec<_>>());
                            println!("{site} {line}");
                            if sync_failed(site, &r) || (strict && sync_has_warnings(&r)) {
                                any_error.store(true, std::sync::atomic::Ordering::Relaxed);
                            } else {
                                let held = r["held"].as_object().map_or(0, |h| h.len());
                                warnings.fetch_add(
                                    errs.len() + held,
                                    std::sync::atomic::Ordering::Relaxed,
                                );
                            }
                        }
                        Err(e) => {
                            println!("{site} failed: {e}");
                            any_error.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                });
            }
        });
    }
    // Store catalog state only for sites that were synced, so a failed sync is retried next hour.
    let ok_sites = synced_ok.into_inner().unwrap();
    let done: Vec<CatalogChange> = changes
        .into_iter()
        .filter(|c| ok_sites.contains(&c.site))
        .collect();
    save_catalog_state(path, &done)?;
    println!("reindexed {}", rebuild(path)?);
    let warnings = warnings.into_inner();
    if warnings > 0 {
        println!("warning: {warnings} page(s) failed or are held; stored copies stay and are retried on the next run");
    }
    Ok(!any_error.into_inner())
}
