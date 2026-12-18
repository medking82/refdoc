//! Candidate retrieval (legacy exact search + sidecar OR search) and feature-based re-ranking.

use crate::glossary::{expand_zh, synonyms};
use crate::index::{index_path, ready};
use crate::text::{camel_split, has_camel, is_stop, raw_tokens, stem, url_words, words};
use crate::{excerpt, find_all, validate, Hit, Query, CATALOGS, IDENTS, NOTE, SQL_EXACT, SQL_TAIL};
use anyhow::Result;
use rusqlite::{params_from_iter, Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// One query word with the stems that count as a match (the word, its synonyms, glossary terms).
const LEGACY_N: usize = 25;
const SUMMARY_WEIGHT: f64 = 3.0;
const PRELIM: usize = 100;
const MAX_GROUPS: usize = 4;
/// Sections of one page kept among the sidecar candidates, so a page with hundreds of sections
/// (a type's whole method list) cannot fill the candidate list by itself.
const PER_PAGE: usize = 16;

struct Group {
    surface: Vec<String>,
    stems: HashSet<String>,
}

struct Analysis {
    groups: Vec<Group>,
    /// Flags, dotted or snake_case identifiers: must appear verbatim in the answer.
    hard: Vec<String>,
    /// camelCase tokens and the stems of their parts; the whole word or every part must be present.
    compounds: Vec<(String, Vec<String>)>,
    /// Camel-case or hard identifiers, lowercase, for exact-title matching.
    whole: Vec<String>,
    tokens: Vec<String>,
    query_words: Vec<String>,
}

fn is_cjk(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c) || ('\u{3400}'..='\u{4dbf}').contains(&c)
}

fn analyze(phrase: &str) -> Analysis {
    let hard = find_all(&IDENTS, phrase, 12);
    let (expanded, _) = expand_zh(phrase);
    let mut groups: Vec<Group> = Vec::new();
    let mut whole = Vec::new();
    let mut compounds = Vec::new();
    let mut tokens = Vec::new();
    let mut query_words = Vec::new();
    for tok in raw_tokens(&expanded) {
        if tok.chars().any(is_cjk) {
            continue;
        }
        tokens.push(tok.clone());
        if has_camel(&tok) {
            whole.push(tok.to_lowercase());
            compounds.push((
                tok.to_lowercase(),
                camel_split(&tok).iter().map(|w| stem(w)).collect(),
            ));
        }
        for w in camel_split(&tok) {
            if is_stop(&w) || (w.chars().count() < 2 && !w.chars().all(|c| c.is_ascii_digit())) {
                continue;
            }
            if groups.iter().any(|g| g.surface.first() == Some(&w)) {
                continue;
            }
            let mut surface = vec![w.clone()];
            let mut stems: HashSet<String> = HashSet::from([stem(&w)]);
            for s in synonyms(&w) {
                surface.push(s.to_string());
                stems.insert(stem(s));
            }
            query_words.push(w);
            groups.push(Group { surface, stems });
        }
    }
    for h in &hard {
        whole.push(h.to_lowercase());
    }
    Analysis {
        groups,
        hard,
        compounds,
        whole,
        tokens,
        query_words,
    }
}

struct Cand {
    rowid: i64,
    url: String,
    digest: String,
    checked: String,
    changed: Value,
    error: bool,
    listed: bool,
    pending: bool,
    expired: bool,
    title: String,
    section: String,
    line: Value,
    body: String,
    fts_rank: Option<usize>,
    legacy_rank: Option<usize>,
    score: f64,
    cov_all: f64,
    /// Stems of the page summary (sidecar `summary` column), shared by all its sections.
    summary: HashSet<String>,
}

fn fetch(db: &Connection, rowid: i64, product: &str) -> Result<Option<Cand>> {
    let mut stmt = db.prepare_cached(
        "SELECT p.url, i.digest, i.checked, i.changed, p.error, p.listed, p.digest!=i.digest, \
         julianday('now')-julianday(i.checked)>2, parts.title, parts.section, parts.line, parts.body \
         FROM parts JOIN pages p ON p.rowid=parts.page JOIN indexed i ON i.id=p.rowid \
         WHERE parts.rowid=? AND p.site=?",
    )?;
    let mut rows = stmt.query((rowid, product))?;
    let Some(r) = rows.next()? else {
        return Ok(None);
    };
    let v = |i| crate::value(r, i);
    Ok(Some(Cand {
        rowid,
        url: r.get(0)?,
        digest: r.get(1)?,
        checked: r.get(2)?,
        changed: v(3)?,
        error: r.get_ref(4)? != rusqlite::types::ValueRef::Null,
        listed: r.get::<_, i64>(5)? != 0,
        pending: r.get::<_, i64>(6)? != 0,
        expired: r.get::<_, i64>(7)? != 0,
        title: r.get(8)?,
        section: r.get(9)?,
        line: v(10)?,
        body: r.get(11)?,
        fts_rank: None,
        legacy_rank: None,
        score: 0.0,
        cov_all: 0.0,
        summary: HashSet::new(),
    }))
}

fn legacy_rowids(db: &Connection, product: &str, phrase: &str) -> Result<Vec<i64>> {
    let terms = find_all(&crate::TERMS, phrase, 12);
    if terms.is_empty() {
        return Ok(vec![]);
    }
    let expr = terms
        .iter()
        .map(|t| format!("\"{t}\""))
        .collect::<Vec<_>>()
        .join(" AND ");
    let identifiers = find_all(&IDENTS, phrase, 12);
    let sql = format!(
        "SELECT parts.rowid FROM parts JOIN pages p ON p.rowid=parts.page JOIN indexed i ON i.id=p.rowid \
         WHERE parts MATCH ? AND p.site=?{}{}",
        SQL_EXACT.repeat(identifiers.len()),
        SQL_TAIL
    );
    let mut bind: Vec<&str> = vec![expr.as_str(), product];
    bind.extend(identifiers.iter().map(String::as_str));
    let t = phrase.trim();
    bind.extend([t, t]);
    let mut stmt = db.prepare(&sql)?;
    let ids = stmt
        .query_map(params_from_iter(bind), |r| r.get::<_, i64>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(ids)
}

/// Largest document count of any indexed term sharing the word's first four letters (0 = unknown).
/// Four, not more: Porter stems shorten words (`cached` is stored as `cach`).
fn doc_freq(idx: &Connection, word: &str) -> i64 {
    let p: String = word.to_lowercase().chars().take(4).collect();
    let Some(last) = p.chars().last() else {
        return 1;
    };
    let mut hi = p.clone();
    hi.pop();
    hi.push(char::from_u32(last as u32 + 1).unwrap_or(last));
    idx.query_row(
        "SELECT max(doc) FROM vocab WHERE term>=?1 AND term<?2",
        (&p, &hi),
        |r| r.get::<_, Option<i64>>(0),
    )
    .ok()
    .flatten()
    .unwrap_or(0)
}

/// OR-query over the rarest groups only: common words add cost, not selectivity.
fn rare_fts(idx: &Connection, a: &Analysis) -> String {
    let mut ranked: Vec<(i64, &Group)> = a
        .groups
        .iter()
        .map(|g| (doc_freq(idx, &g.surface[0]), g))
        .collect();
    ranked.sort_by_key(|(df, _)| *df);
    let mut fts: Vec<String> = Vec::new();
    for (_, g) in ranked.into_iter().take(MAX_GROUPS) {
        for s in &g.surface {
            let q = format!("\"{}\"", s.replace('"', ""));
            if !fts.contains(&q) {
                fts.push(q);
            }
        }
    }
    for t in &a.tokens {
        if has_camel(t) {
            fts.push(format!("\"{}\"", t.to_lowercase()));
        }
    }
    fts.join(" OR ")
}

/// An identifier as a whole token: not glued to a word character on either side, and a flag
/// (`-X`, `--name`) in its exact case with no further `-` before it. `-n` is not in
/// `non-negative` or `--name`, and `-x` is not `-X`.
fn has_ident(text: &str, ident: &str) -> bool {
    let flag = ident.starts_with('-');
    let (hay, needle) = if flag {
        (text.to_string(), ident.to_string())
    } else {
        (text.to_lowercase(), ident.to_lowercase())
    };
    let word = |c: char| c.is_alphanumeric() || c == '_';
    hay.match_indices(&needle).any(|(at, m)| {
        let before = hay[..at].chars().next_back();
        let after = hay[at + m.len()..].chars().next();
        !before.is_some_and(|c| word(c) || (flag && c == '-')) && !after.is_some_and(word)
    })
}

struct Doc {
    title: HashSet<String>,
    path: HashSet<String>,
    section: HashSet<String>,
    body: HashSet<String>,
    lead: HashSet<String>,
    title_len: usize,
    title_norm: String,
}

fn stems_of(ws: Vec<String>) -> HashSet<String> {
    ws.iter().map(|w| stem(w)).collect()
}

fn doc_of(c: &Cand) -> Doc {
    let tw = words(&c.title);
    Doc {
        title_len: tw.len().max(1),
        title_norm: tw.join(" "),
        title: stems_of(tw),
        path: stems_of(url_words(&c.url)),
        section: stems_of(words(&c.section)),
        body: stems_of(words(&c.body)),
        lead: if c.section.is_empty() {
            stems_of(words(&c.body.chars().take(320).collect::<String>()))
        } else {
            HashSet::new()
        },
    }
}

fn score(a: &Analysis, c: &mut Cand, d: &Doc) {
    let g = a.groups.len().max(1) as f64;
    let hit = |set: &HashSet<String>, grp: &Group| grp.stems.iter().any(|s| set.contains(s));
    let (mut t, mut p, mut s, mut all, mut b, mut ld) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    let mut sm = 0.0;
    for grp in &a.groups {
        let (ht, hp, hs, hb) = (
            hit(&d.title, grp),
            hit(&d.path, grp),
            hit(&d.section, grp),
            hit(&d.body, grp),
        );
        t += ht as u8 as f64;
        p += hp as u8 as f64;
        s += hs as u8 as f64;
        b += hb as u8 as f64;
        ld += hit(&d.lead, grp) as u8 as f64;
        sm += hit(&c.summary, grp) as u8 as f64;
        all += (ht || hp || hs || hb) as u8 as f64;
    }
    let (cov_t, cov_p, cov_s, cov_all, cov_b) = (t / g, p / g, s / g, all / g, b / g);
    let qnorm = a.query_words.join(" ");
    let title_lower = c.title.trim().to_lowercase();
    let exact = (d.title_norm == qnorm
        || a.whole
            .iter()
            .any(|w| *w == title_lower || title_lower.ends_with(&format!(" {w}"))))
        as u8 as f64;
    let precision = if t > 0.0 { t / d.title_len as f64 } else { 0.0 };
    let legacy = c.legacy_rank.map_or(0.0, |r| 2.0 / (1.0 + r as f64));
    let fts = c.fts_rank.map_or(0.0, |r| 1.0 / (1.0 + r as f64 / 8.0));
    let overview = (c.section.is_empty()) as u8 as f64 * 0.3;
    let penalty = if !c.listed || c.error { 5.0 } else { 0.0 };
    c.cov_all = cov_all;
    c.score = 4.0 * cov_t
        + 2.5 * cov_p
        + 1.0 * cov_s
        + 1.5 * cov_all
        + 1.0 * cov_b
        + 3.0 * exact
        + 2.0 * (ld / g)
        + SUMMARY_WEIGHT * (sm / g)
        + 1.5 * precision * cov_t
        + legacy
        + fts
        + overview
        - penalty;
}

fn run_phrase(
    q: &Query,
    db: &Connection,
    idx: &Connection,
    phrase: &str,
    via: &'static str,
    report_failed: bool,
) -> Result<Vec<Hit>> {
    let a = analyze(phrase);
    if a.groups.is_empty() && a.hard.is_empty() {
        return Ok(vec![]);
    }
    // Unknown-word guard: a long word that appears nowhere in any indexed doc means the query asks
    // for something the documentation does not contain.
    for g in &a.groups {
        let w = &g.surface[0];
        if g.surface.len() == 1 && w.chars().count() >= 6 && doc_freq(idx, w) == 0 {
            return Ok(vec![]);
        }
    }
    let mut cands: HashMap<i64, Cand> = HashMap::new();
    for (rank, id) in legacy_rowids(db, &q.product, phrase)?
        .into_iter()
        .take(LEGACY_N)
        .enumerate()
    {
        if let Some(mut c) = fetch(db, id, &q.product)? {
            c.legacy_rank = Some(rank);
            cands.insert(id, c);
        }
    }
    let fts = rare_fts(idx, &a);
    if !fts.is_empty() {
        let mut stmt = idx.prepare_cached(
            "SELECT rowid FROM (SELECT rowid, s, row_number() OVER (PARTITION BY page ORDER BY s, rowid) n \
             FROM (SELECT rowid, page, bm25(idx,8.0,5.0,3.0,1.0,0.0,0.0,6.0) s FROM idx WHERE idx MATCH ?1)) \
             WHERE n<=?2 ORDER BY s, rowid LIMIT 120",
        )?;
        let ids: Vec<i64> = stmt
            .query_map(
                (
                    format!(
                        "site : \"{}\" AND ({})",
                        crate::index::site_token(&q.product),
                        fts
                    ),
                    PER_PAGE as i64,
                ),
                |r| r.get(0),
            )?
            .collect::<std::result::Result<_, _>>()?;
        for (rank, id) in ids.into_iter().enumerate() {
            match cands.get_mut(&id) {
                Some(c) => c.fts_rank = Some(rank),
                None => {
                    if let Some(mut c) = fetch(db, id, &q.product)? {
                        c.fts_rank = Some(rank);
                        cands.insert(id, c);
                    }
                }
            }
        }
    }
    // Stage 1 ranks on cheap signals (title, path, section, retrieval ranks); only the best
    // PRELIM candidates pay for body tokenization in stage 2.
    let mut pre: Vec<Cand> = cands.into_values().collect();
    let mut summary_of = idx.prepare_cached("SELECT summary FROM idx WHERE rowid=?")?;
    for c in pre.iter_mut() {
        let text: Option<String> = summary_of
            .query_row([c.rowid], |r| r.get::<_, Option<String>>(0))
            .optional()?
            .flatten();
        c.summary = stems_of(words(&text.unwrap_or_default()));
        let rough = c.legacy_rank.map_or(0.0, |r| 2.0 / (1.0 + r as f64))
            + c.fts_rank.map_or(0.0, |r| 1.0 / (1.0 + r as f64 / 8.0));
        let tw: HashSet<String> = stems_of(words(&c.title));
        let pw: HashSet<String> = stems_of(url_words(&c.url));
        let m = a
            .groups
            .iter()
            .filter(|g| {
                g.stems
                    .iter()
                    .any(|s| tw.contains(s) || pw.contains(s) || c.summary.contains(s))
            })
            .count() as f64;
        c.score = rough + 3.0 * m / a.groups.len().max(1) as f64;
    }
    pre.sort_by(|x, y| y.score.total_cmp(&x.score).then(x.rowid.cmp(&y.rowid)));
    pre.truncate(PRELIM);
    let mut list: Vec<(Cand, Doc)> = pre
        .into_iter()
        .map(|c| {
            let d = doc_of(&c);
            (c, d)
        })
        .collect();
    for (c, d) in list.iter_mut() {
        score(&a, c, d);
    }
    list.sort_by(|x, y| {
        y.0.score
            .total_cmp(&x.0.score)
            .then(x.0.rowid.cmp(&y.0.rowid))
    });
    // Several flags in one question (`python -m ... -X`) are often documented in different
    // sections of one page: the hit must carry at least one, and its page all of them.
    let mut page_text: HashMap<String, String> = HashMap::new();
    let mut verbatim = |c: &Cand, d: &Doc| -> Result<bool> {
        let hay = format!("{}\n{}\n{}\n{}", c.url, c.title, c.section, c.body).to_lowercase();
        let mut hard = a.hard.iter().all(|h| hay.contains(&h.to_lowercase()));
        // The relaxed rule reads far more text, so it matches strictly (`has_ident`) and the hit's
        // own section, not the page-wide URL or title, must carry one of the identifiers.
        let own = format!("{}\n{}", c.section, c.body);
        if !hard && a.hard.len() > 1 && a.hard.iter().any(|h| has_ident(&own, h)) {
            if !page_text.contains_key(&c.url) {
                let text: String = db
                    .prepare_cached(
                        "SELECT group_concat(parts.body, char(10)) FROM pages p JOIN blocks b ON b.page=p.rowid \
                         JOIN parts ON parts.rowid=b.part WHERE p.url=?",
                    )?
                    .query_row([&c.url], |r| r.get::<_, Option<String>>(0))?
                    .unwrap_or_default();
                page_text.insert(c.url.clone(), text);
            }
            let page = &page_text[&c.url];
            hard = a.hard.iter().all(|h| has_ident(page, h));
        }
        Ok(hard
            && a.compounds.iter().all(|(whole, parts)| {
                hay.contains(whole.as_str())
                    || parts.iter().all(|p| {
                        d.title.contains(p)
                            || d.path.contains(p)
                            || d.section.contains(p)
                            || d.body.contains(p)
                    })
            }))
    };
    let needed = if a.groups.len() >= 2 { 0.6 } else { 1.0 };
    let mut seen = HashSet::new();
    let mut hits = Vec::new();
    for (c, d) in list {
        if c.cov_all + 1e-9 < needed || !verbatim(&c, &d)? || !seen.insert(c.url.clone()) {
            continue;
        }
        let stale = c.error || !c.listed || c.expired || c.pending || report_failed;
        let examples = page_examples(db, &c.url, &c.body, &a)?;
        hits.push(Hit {
            snippet: excerpt(&c.body, &a.hard, &a.tokens),
            url: c.url,
            title: c.title,
            section: c.section,
            line: c.line,
            sha256: c.digest,
            checked: c.checked,
            changed: c.changed,
            via,
            listed: c.listed,
            stale,
            examples,
            product: None,
            score: c.score,
        });
        if hits.len() == q.limit as usize {
            break;
        }
    }
    Ok(hits)
}

/// Code blocks for a hit: the matched section first; otherwise the page's other sections that
/// mention a query word (document order), so API pages whose examples sit under "Examples" still
/// return them.
fn page_examples(
    db: &Connection,
    url: &str,
    section: &str,
    a: &Analysis,
) -> Result<Vec<crate::Example>> {
    let own = crate::examples_for(url, section);
    if !own.is_empty() {
        return Ok(own);
    }
    let words: Vec<String> = a
        .tokens
        .iter()
        .map(|t| t.to_lowercase())
        .filter(|t| t.chars().count() >= 3 && !is_stop(t))
        .collect();
    if words.is_empty() {
        return Ok(own);
    }
    let mut stmt = db.prepare_cached(
        "SELECT parts.body FROM pages p JOIN blocks b ON b.page=p.rowid JOIN parts ON parts.rowid=b.part \
         WHERE p.url=? ORDER BY parts.line LIMIT 200",
    )?;
    let mut out = Vec::new();
    for body in stmt.query_map([url], |r| r.get::<_, String>(0))? {
        let body = body?;
        let lower = body.to_lowercase();
        if !words.iter().any(|w| lower.contains(w.as_str())) {
            continue;
        }
        for e in crate::examples_for(url, &body) {
            if out.len() < 3 && !out.contains(&e) {
                out.push(e);
            }
        }
        if out.len() >= 3 {
            break;
        }
    }
    Ok(out)
}

fn open_ro(p: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(
        crate::platform::ro_uri(p),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
}

/// One product's report and ranked hits; `None` when the product is not in the snapshot.
struct ProductHits {
    hits: Vec<Hit>,
    report: Value,
    catalog: &'static str,
}

fn product_hits(
    q: &Query,
    product: &str,
    db: &Connection,
    idx: &Connection,
) -> Result<Option<ProductHits>> {
    let report: Option<String> = db
        .query_row("SELECT report FROM sites WHERE site=?", [product], |r| {
            r.get(0)
        })
        .ok();
    let Some(report) = report else {
        return Ok(None);
    };
    let report: Value = serde_json::from_str(&report)?;
    let catalog = CATALOGS
        .iter()
        .find(|(p, _)| *p == product)
        .map(|(_, c)| *c)
        .unwrap();
    let failed =
        report["errors"].get(catalog).is_some() || report["interrupted"].as_bool().unwrap_or(false);
    // A question without any Latin-script word can only match through the built-in glossary;
    // the caller's hints are a better translation, so they go first in that case.
    let latin = q.query.chars().any(|c| c.is_ascii_alphanumeric());
    let hints = q.hints.iter().map(|h| ("hint", h.as_str()));
    let query = std::iter::once(("query", q.query.as_str()));
    let phrases: Vec<(&'static str, &str)> = if latin || q.hints.is_empty() {
        query.chain(hints).collect()
    } else {
        hints.chain(query).collect()
    };
    let one = Query {
        product: product.to_string(),
        products: vec![],
        ..q.clone()
    };
    let mut hits = Vec::new();
    for (via, phrase) in phrases {
        hits = run_phrase(&one, db, idx, phrase, via, failed)?;
        if !hits.is_empty() {
            break;
        }
    }
    Ok(Some(ProductHits {
        hits,
        report,
        catalog,
    }))
}

/// Ranked search; `Ok(None)` when the sidecar index is missing or stale.
pub fn search_ranked(q: &Query, path: &Path) -> Result<Option<Value>> {
    validate(q)?;
    if !path.exists() || !ready(path) {
        return Ok(None);
    }
    let db = open_ro(path)?;
    let idx = open_ro(&index_path(path))?;
    db.execute_batch("BEGIN")?;
    let Some(ph) = product_hits(q, &q.product, &db, &idx)? else {
        return Ok(Some(json!({"status": "not_indexed", "hits": []})));
    };
    Ok(Some(json!({
        "product": q.product,
        "status": if ph.hits.is_empty() { "insufficient_evidence" } else { "matched" },
        "hits": ph.hits,
        "catalog": ph.catalog,
        "last_run": ph.report["finished"],
        "sync_errors": ph.report["errors"].as_object().map_or(0, |e| e.len()),
        "engine": "ranked",
        "note": NOTE,
    })))
}

/// Up to four products (given, or chosen by their best hit), merged by one score and deduplicated.
pub fn search_multi(q: &Query, path: &Path) -> Result<Option<Value>> {
    validate(q)?;
    if !path.exists() || !ready(path) {
        return Ok(None);
    }
    let candidates: Vec<String> = if q.products.is_empty() {
        CATALOGS.iter().map(|(p, _)| p.to_string()).collect()
    } else {
        q.products.clone()
    };
    // Products are independent: search them on parallel threads, each with its own read-only
    // connections (rusqlite connections are not shared across threads).
    let workers = candidates.len().clamp(1, 7);
    let chunks: Vec<Vec<String>> = (0..workers)
        .map(|w| {
            candidates
                .iter()
                .skip(w)
                .step_by(workers)
                .cloned()
                .collect()
        })
        .collect();
    let results: Vec<Result<Vec<(String, ProductHits)>>> = std::thread::scope(|s| {
        let handles: Vec<_> = chunks
            .iter()
            .map(|chunk| {
                s.spawn(move || -> Result<Vec<(String, ProductHits)>> {
                    let db = open_ro(path)?;
                    let idx = open_ro(&index_path(path))?;
                    db.execute_batch("BEGIN")?;
                    let mut out = Vec::new();
                    for p in chunk {
                        if let Some(ph) = product_hits(q, p, &db, &idx)? {
                            if !ph.hits.is_empty() {
                                out.push((p.clone(), ph));
                            }
                        }
                    }
                    Ok(out)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("search thread panicked")))
            })
            .collect()
    });
    let mut found: Vec<(String, ProductHits)> = Vec::new();
    for r in results {
        found.extend(r?);
    }
    // Deterministic order before the stable score sort: catalog order.
    found.sort_by_key(|(p, _)| CATALOGS.iter().position(|(c, _)| c == p));
    let best = |ph: &ProductHits| ph.hits.iter().map(|h| h.score).fold(f64::MIN, f64::max);
    found.sort_by(|a, b| best(&b.1).total_cmp(&best(&a.1)));
    found.truncate(4);
    let mut hits: Vec<Hit> = Vec::new();
    let mut sync_errors = 0;
    for (p, ph) in &mut found {
        sync_errors += ph.report["errors"].as_object().map_or(0, |e| e.len());
        for mut h in std::mem::take(&mut ph.hits) {
            h.product = Some(p.clone());
            hits.push(h);
        }
    }
    hits.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut seen = HashSet::new();
    hits.retain(|h| seen.insert(h.url.clone()));
    hits.truncate(q.limit as usize);
    Ok(Some(json!({
        "products": found.iter().map(|(p, _)| p).collect::<Vec<_>>(),
        "status": if hits.is_empty() { "insufficient_evidence" } else { "matched" },
        "hits": hits,
        "sync_errors": sync_errors,
        "engine": "ranked",
        "note": NOTE,
    })))
}
