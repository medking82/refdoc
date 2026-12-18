use refdoc::{search, Query};
use rusqlite::Connection;
use std::path::PathBuf;

fn fixture(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("refdoc-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("official.sqlite");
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
            "Retired page about revalidatePath.",
            0,
        ),
    ];
    for (i, (url, title, body, listed)) in pages.iter().enumerate() {
        let id = i as i64 + 1;
        db.execute("INSERT INTO pages(rowid,url,site,digest,body,checked,changed,listed) VALUES(?,?,?,?,?,?,?,?)",
            (id, url, "nextjs", format!("d{id}"), body, now, now, listed)).unwrap();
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
    path
}

fn q(query: &str, hints: &[&str]) -> Query {
    Query {
        product: "nextjs".into(),
        products: vec![],
        query: query.into(),
        hints: hints.iter().map(|s| s.to_string()).collect(),
        limit: 5,
        max_tokens: None,
    }
}

#[test]
fn missing_database_is_not_indexed() {
    let out = search(&q("x", &[]), &PathBuf::from("/nonexistent/official.sqlite")).unwrap();
    assert_eq!(out["status"], "not_indexed");
}

#[test]
fn exact_title_ranks_first_and_unlisted_is_last_and_stale() {
    let out = search(&q("revalidatePath", &[]), &fixture("rank")).unwrap();
    let hits = out["hits"].as_array().unwrap();
    assert_eq!(out["status"], "matched");
    assert_eq!(hits[0]["title"], "revalidatePath");
    assert_eq!(hits.last().unwrap()["title"], "Old page");
    assert_eq!(hits.last().unwrap()["stale"], true);
    assert_eq!(hits[0]["stale"], false);
    assert_eq!(hits[0]["via"], "query");
}

#[test]
fn hint_is_used_only_when_query_misses() {
    let out = search(&q("如何让缓存失效", &["revalidatePath"]), &fixture("hint")).unwrap();
    assert_eq!(out["status"], "matched");
    assert_eq!(out["hits"][0]["via"], "hint");
    let miss = search(&q("如何让缓存失效", &[]), &fixture("nohint")).unwrap();
    assert_eq!(miss["status"], "insufficient_evidence");
}

#[test]
fn rejects_bad_arguments() {
    let db = fixture("args");
    let mut bad = q("x", &[]);
    bad.product = "unknown".into();
    assert!(search(&bad, &db).is_err());
    bad = q("x", &[]);
    bad.limit = 11;
    assert!(search(&bad, &db).is_err());
    assert!(search(&q("", &[]), &db).is_err());
    assert!(search(&q("x", &["1", "2", "3", "4", "5", "6", "7"]), &db).is_err());
}

#[test]
fn identifier_must_appear_verbatim() {
    let out = search(&q("revalidatePath('/blog')", &[]), &fixture("ident")).unwrap();
    let hits = out["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["title"], "revalidatePath");
}

#[test]
fn python_literal_blocks_are_examples() {
    let text = "Supplied using the prog= argument:\n\n   >>> parser = argparse.ArgumentParser(prog='myprogram')\n   >>> parser.print_help()\n   usage: myprogram [-h]\n\nNote that the program name follows.";
    let ex = refdoc::examples_for("https://docs.python.org/3.15/library/argparse.html", text);
    assert_eq!(ex.len(), 1);
    assert_eq!(ex[0].lang, "pycon");
    assert_eq!(ex[0].code, ">>> parser = argparse.ArgumentParser(prog='myprogram')\n>>> parser.print_help()\nusage: myprogram [-h]");
    // Other sites keep fence-only extraction: an indented list is not code.
    assert!(refdoc::examples_for("https://nextjs.org/docs/x", text).is_empty());
}

mod ranked {
    use super::*;
    use refdoc::index;

    fn indexed(name: &str) -> PathBuf {
        let path = fixture(name);
        index::build(&path).unwrap();
        assert!(index::ready_uncached(&path));
        path
    }

    #[test]
    fn natural_language_finds_camel_case_title_by_its_parts() {
        let out = search(&q("purge cached data for a path", &[]), &indexed("r1")).unwrap();
        assert_eq!(out["engine"], "ranked", "{out}");
        assert_eq!(out["hits"][0]["title"], "revalidatePath");
    }

    #[test]
    fn unknown_or_invented_identifier_is_not_matched() {
        let db = indexed("r2");
        for query in [
            "revalidateEverythingNow",
            "zorbulate paths",
            "revalidatePath.nonexistentMethod",
        ] {
            let out = search(&q(query, &[]), &db).unwrap();
            assert_eq!(out["status"], "insufficient_evidence", "{query}");
        }
    }

    #[test]
    fn chinese_terms_map_to_english_and_budget_trims_snippets() {
        let db = indexed("r3");
        let mut query = q("缓存 路径", &[]);
        query.max_tokens = Some(100);
        let out = search(&query, &db).unwrap();
        assert_eq!(out["status"], "matched");
        for h in out["hits"].as_array().unwrap() {
            assert!(h["snippet"].as_str().unwrap().chars().count() <= 170);
        }
    }

    #[test]
    fn caller_hints_beat_the_glossary_for_chinese_only_questions() {
        // "接口" maps to generic words in the glossary; the caller's hint is the precise term.
        let path = fixture("r5");
        let db = Connection::open(&path).unwrap();
        let now = "2999-01-01T00:00:00+00:00";
        db.execute("INSERT INTO pages(rowid,url,site,digest,body,checked,changed,listed) VALUES(9,'https://nextjs.org/docs/api','nextjs','d9','API interface overview for every interface.',?,?,1)", (now, now)).unwrap();
        db.execute("INSERT INTO indexed VALUES(9,'d9',?,?)", (now, now))
            .unwrap();
        db.execute("INSERT INTO parts VALUES('API interface','', 'API interface overview for every interface.',9,1)", []).unwrap();
        db.execute("INSERT INTO blocks VALUES(9, last_insert_rowid())", [])
            .unwrap();
        drop(db);
        index::build(&path).unwrap();
        let out = search(&q("如何核对这个接口", &["revalidatePath"]), &path).unwrap();
        assert_eq!(out["hits"][0]["via"], "hint", "{out}");
        assert_eq!(out["hits"][0]["title"], "revalidatePath");
    }

    /// Adds a Redis page (and site row) to a fixture so cross-product search has two products.
    fn with_redis(name: &str) -> PathBuf {
        let path = fixture(name);
        let db = Connection::open(&path).unwrap();
        let now = "2999-01-01T00:00:00+00:00";
        db.execute(
            "INSERT INTO sites VALUES('redis',?,?,NULL,?)",
            (
                now,
                "https://redis.io/docs/latest/sitemap.xml",
                r#"{"errors":{},"finished":"2999-01-01T00:00:00+00:00"}"#,
            ),
        )
        .unwrap();
        db.execute("INSERT INTO pages(rowid,url,site,digest,body,checked,changed,listed) VALUES(20,'https://redis.io/docs/latest/commands/expire/','redis','d20','Set a timeout on key. After the timeout has expired, the key will be deleted.',?,?,1)", (now, now)).unwrap();
        db.execute("INSERT INTO indexed VALUES(20,'d20',?,?)", (now, now))
            .unwrap();
        db.execute("INSERT INTO parts VALUES('EXPIRE','','Set a timeout on key. After the timeout has expired, the key will be deleted.',20,1)", []).unwrap();
        db.execute("INSERT INTO blocks VALUES(20, last_insert_rowid())", [])
            .unwrap();
        drop(db);
        index::build(&path).unwrap();
        path
    }

    #[test]
    fn cross_product_search_picks_the_right_product_and_labels_hits() {
        let path = with_redis("multi1");
        let mut query = q("set a timeout so the key expires", &[]);
        query.product = String::new();
        let out = search(&query, &path).unwrap();
        assert_eq!(out["hits"][0]["product"], "redis", "{out}");
        assert_eq!(out["hits"][0]["title"], "EXPIRE");
        query.query = "revalidatePath".into();
        let out = search(&query, &path).unwrap();
        assert_eq!(out["hits"][0]["product"], "nextjs");
        assert_eq!(out["products"][0], "nextjs");
        // Explicit products restrict the search.
        query.products = vec!["redis".into()];
        assert_eq!(
            search(&query, &path).unwrap()["status"],
            "insufficient_evidence"
        );
    }

    #[test]
    fn cross_product_arguments_are_validated() {
        let path = with_redis("multi2");
        let mut query = q("x", &[]);
        query.products = vec!["redis".into()]; // both product and products
        assert!(search(&query, &path).is_err());
        query.product = String::new();
        query.products = vec!["redis".into(), "redis".into()];
        assert!(search(&query, &path).is_err());
        query.products = ["redis", "nextjs", "rust", "python", "claude"]
            .map(String::from)
            .to_vec();
        assert!(search(&query, &path).is_err());
        query.products = vec!["nope".into()];
        assert!(search(&query, &path).is_err());
    }

    #[test]
    fn hits_carry_code_examples_from_the_matched_section() {
        let path = fixture("ex1");
        let db = Connection::open(&path).unwrap();
        let now = "2999-01-01T00:00:00+00:00";
        let body = "Call revalidateTag after a mutation.\n```ts\nimport { revalidateTag } from 'next/cache'\nrevalidateTag('posts')\n```\nPlain text.\n```\nnpm run build\n```";
        db.execute("INSERT INTO pages(rowid,url,site,digest,body,checked,changed,listed) VALUES(30,'https://nextjs.org/docs/revalidateTag','nextjs','d30',?,?,?,1)", (body, now, now)).unwrap();
        db.execute("INSERT INTO indexed VALUES(30,'d30',?,?)", (now, now))
            .unwrap();
        db.execute(
            "INSERT INTO parts VALUES('revalidateTag','Usage',?,30,1)",
            [body],
        )
        .unwrap();
        db.execute("INSERT INTO blocks VALUES(30, last_insert_rowid())", [])
            .unwrap();
        drop(db);
        index::build(&path).unwrap();
        let out = search(&q("revalidateTag", &[]), &path).unwrap();
        let hit = &out["hits"][0];
        assert_eq!(hit["title"], "revalidateTag");
        assert_eq!(hit["examples"][0]["lang"], "ts", "{out}");
        assert_eq!(
            hit["examples"][0]["code"],
            "import { revalidateTag } from 'next/cache'\nrevalidateTag('posts')"
        );
        assert_eq!(hit["examples"][1]["lang"], "");
        assert_eq!(hit["examples"][1]["code"], "npm run build");
        // A token budget covers the snippet and the examples together.
        let mut tight = q("revalidateTag", &[]);
        tight.max_tokens = Some(100); // about 400 characters for the single hit
        let out = search(&tight, &path).unwrap();
        let h = &out["hits"][0];
        let code: usize = h["examples"].as_array().map_or(0, |l| {
            l.iter()
                .map(|e| e["code"].as_str().unwrap().chars().count())
                .sum()
        });
        assert!(
            h["snippet"].as_str().unwrap().chars().count() - 2 + code <= 400,
            "{out}"
        );
        // No code in the section: no field at all.
        let plain = search(&q("Caching overview", &[]), &path).unwrap();
        assert!(plain["hits"][0].get("examples").is_none(), "{plain}");
    }

    #[test]
    fn cross_product_without_database_is_not_indexed() {
        let mut query = q("x", &[]);
        query.product = String::new();
        let out = search(&query, &PathBuf::from("/nonexistent/official.sqlite")).unwrap();
        assert_eq!(out["status"], "not_indexed");
    }

    #[test]
    fn stale_index_falls_back_to_exact_search() {
        let db = fixture("r4"); // no sidecar built
        let out = search(&q("revalidatePath", &[]), &db).unwrap();
        assert!(out.get("engine").is_none());
        assert_eq!(out["hits"][0]["title"], "revalidatePath");
    }

    /// Adds one page with several sections to a fixture (site nextjs) and rebuilds the sidecar.
    fn add_page(path: &std::path::Path, id: i64, url: &str, title: &str, parts: &[(&str, String)]) {
        let db = Connection::open(path).unwrap();
        let now = "2999-01-01T00:00:00+00:00";
        db.execute(
            "INSERT INTO pages(rowid,url,site,digest,body,checked,changed,listed) VALUES(?,?,'nextjs',?,?,?,?,1)",
            (id, url, format!("d{id}"), "", now, now),
        )
        .unwrap();
        db.execute(
            "INSERT INTO indexed VALUES(?,?,?,?)",
            (id, format!("d{id}"), now, now),
        )
        .unwrap();
        for (line, (section, body)) in parts.iter().enumerate() {
            db.execute(
                "INSERT INTO parts VALUES(?,?,?,?,?)",
                (title, section, body, id, line as i64 + 1),
            )
            .unwrap();
            db.execute("INSERT INTO blocks VALUES(?, last_insert_rowid())", [id])
                .unwrap();
        }
    }

    fn urls(out: &serde_json::Value) -> Vec<String> {
        out["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["url"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn one_long_page_does_not_crowd_out_other_pages() {
        let path = fixture("crowd");
        let long: Vec<(&str, String)> = (0..400)
            .map(|i| {
                (
                    "Methods",
                    format!("impl str method {i}: str slices are str."),
                )
            })
            .collect();
        add_page(
            &path,
            30,
            "https://nextjs.org/docs/primitive.str.html",
            "Primitive Type str",
            &long,
        );
        add_page(
            &path,
            31,
            "https://nextjs.org/docs/str/index.html",
            "Module str",
            &[(
                "",
                format!(
                    "Utilities for the str primitive type. {}",
                    "Unrelated filler words here. ".repeat(60)
                ),
            )],
        );
        index::build(&path).unwrap();
        let got = urls(&search(&q("str", &[]), &path).unwrap());
        assert!(
            got.iter().any(|u| u.ends_with("/str/index.html")),
            "{got:?}"
        );
        assert!(
            got.iter().any(|u| u.ends_with("primitive.str.html")),
            "{got:?}"
        );
    }

    #[test]
    fn flags_may_sit_in_different_sections_of_one_page() {
        let path = fixture("flags");
        add_page(
            &path,
            40,
            "https://nextjs.org/docs/using/cmdline.html",
            "Command line and environment",
            &[
                (
                    "Interface options",
                    "python -m module-name runs a library module as a script.".to_string(),
                ),
                (
                    "Miscellaneous options",
                    "-X dev enables development mode among the command line options.".to_string(),
                ),
            ],
        );
        add_page(
            &path,
            41,
            "https://nextjs.org/docs/library/argparse.html",
            "argparse: parser for command line options",
            &[(
                "",
                "Parse command line options of a python program; -m is not special here."
                    .to_string(),
            )],
        );
        index::build(&path).unwrap();
        let out = search(&q("python -m command line options -X", &[]), &path).unwrap();
        assert_eq!(
            urls(&out),
            ["https://nextjs.org/docs/using/cmdline.html"],
            "{out}"
        );
        // A flag only counts as a flag: `-n` is not in "non-negative" or "--name", `-x` is not `-X`.
        add_page(
            &path,
            42,
            "https://nextjs.org/docs/using/venv-cli.html",
            "venv command line",
            &[
                (
                    "Creating",
                    "python -m venv creates an environment from the command line options."
                        .to_string(),
                ),
                (
                    "Notes",
                    "A non-negative count; see --name among the command line options.".to_string(),
                ),
            ],
        );
        index::build(&path).unwrap();
        for query in [
            "python -m command line options -n",
            "python -m command line options -x",
        ] {
            let out = search(&q(query, &[]), &path).unwrap();
            assert!(
                !urls(&out).iter().any(|u| u.ends_with("venv-cli.html")),
                "{query}: {out}"
            );
        }
        // The hit's own text must carry one of the flags; a URL or title that looks like one is not enough.
        let out = search(&q("venv-cli command line options -m -q", &[]), &path).unwrap();
        assert_eq!(out["status"], "insufficient_evidence", "{out}");
        add_page(
            &path,
            43,
            "https://nextjs.org/docs/using/pack-tool.html",
            "pack-tool",
            &[
                ("Modules", "Run it with -m to pick a module.".to_string()),
                ("Quiet", "pack-tool -q prints nothing.".to_string()),
                (
                    "Archive layout",
                    "The archive layout stores compressed members in order.".to_string(),
                ),
            ],
        );
        index::build(&path).unwrap();
        let out = search(
            &q("pack-tool -m -q archive layout compressed members", &[]),
            &path,
        )
        .unwrap();
        assert_ne!(out["hits"][0]["section"], "Archive layout", "{out}");
        // A flag that is nowhere on the page is still refused, and one flag keeps the strict rule.
        let out = search(&q("python -m command line options --zap", &[]), &path).unwrap();
        assert_eq!(out["status"], "insufficient_evidence", "{out}");
        let out = search(&q("command line options -X", &[]), &path).unwrap();
        assert_eq!(out["hits"][0]["section"], "Miscellaneous options", "{out}");
        assert_eq!(out["hits"].as_array().unwrap().len(), 1, "{out}");
    }

    #[test]
    fn metadata_description_is_the_page_summary() {
        let path = fixture("summary");
        let meta = |title: &str, description: &str| {
            format!("```json metadata\n{{\n  \"schema_version\": 3,\n  \"title\": \"{title}\",\n  \"description\": \"{description}\",\n  \"categories\": [\"docs\"],\n  \"arguments\": [{{\"name\":\"key\",\"type\":\"key\"}}],\n")
        };
        add_page(
            &path,
            50,
            "https://nextjs.org/docs/commands/ttl/index.html.md",
            "TTL",
            &[
                (
                    "",
                    meta(
                        "TTL",
                        "Returns the expiration time in seconds of a \\\"key\\\".",
                    ),
                ),
                ("Examples", "> TTL mykey".to_string()),
            ],
        );
        // Many pages share a title word with the question; the command page shares none.
        for i in 0..140 {
            add_page(
                &path,
                100 + i,
                &format!("https://nextjs.org/docs/keys/{i}/index.html.md"),
                &format!("Key notes {i}"),
                &[("", format!("A long note {i} about a key."))],
            );
        }
        index::build(&path).unwrap();
        let out = search(&q("how long until a key expires", &[]), &path).unwrap();
        assert_eq!(out["hits"][0]["title"], "TTL", "{out}");
        // The summary belongs to the whole page: a later section is found through it too.
        let side = Connection::open(index::index_path(&path)).unwrap();
        let with: i64 = side
            .query_row(
                "SELECT count(*) FROM idx WHERE page=50 AND summary LIKE '%expiration%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(with, 2);
        assert_eq!(
            refdoc::text::summary("", &meta("X", "A \\\"b\\\" c")),
            "A \"b\" c"
        );
        assert_eq!(refdoc::text::summary("Examples", &meta("X", "A")), "");
        // Only a top-level key inside the fence counts, the text is capped, \\u escapes are decoded.
        let nested = "```json metadata\n{\n  \"arguments\": [{\"description\": \"inner\"}]\n}\n```\n  \"description\": \"after\"";
        assert_eq!(refdoc::text::summary("", nested), "");
        assert_eq!(
            refdoc::text::summary("", &meta("X", &"long ".repeat(200)))
                .chars()
                .count(),
            300
        );
        assert_eq!(
            refdoc::text::summary("", &meta("X", "caf\\u00e9 \\uZZZZ")),
            "caf\u{e9}  "
        );
        assert_eq!(
            refdoc::text::summary("", "```json metadata\n{\"description\": \"unterminated"),
            ""
        );
        assert_eq!(
            refdoc::text::summary("", "Plain \"description\": \"text\""),
            ""
        );
    }
}
