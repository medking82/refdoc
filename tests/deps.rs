//! Behavior port of magpie-docs `test_docs.py` / `test_locks.py`: version-constrained dependency evidence.

use base64::Engine;
use refdoc::deps::{call, Config};
use serde_json::{json, Value};
use sha2::{Digest, Sha512};
use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};

struct Fx {
    cfg: Config,
    #[cfg_attr(not(unix), allow(dead_code))] // only the Unix symlink and hard-link tests use it
    home: PathBuf,
    app: PathBuf,
    worker: PathBuf,
    pkg: PathBuf,
    child: PathBuf,
    lock: PathBuf,
}

fn put(path: &Path, data: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

fn put_json(path: &Path, v: Value) {
    put(path, v.to_string());
}

impl Fx {
    fn new(name: &str) -> Fx {
        let home = std::env::temp_dir().join(format!("refdoc-deps-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(&home).unwrap();
        let home = home.canonicalize().unwrap();
        let root = home.join("github");
        let app = root.join("app");
        let worker = app.join("worker");
        fs::create_dir_all(&worker).unwrap();
        let fx = Fx {
            cfg: Config {
                root,
                cache: home.join("cache"),
                home: home.clone(),
            },
            pkg: app.join("node_modules/foo"),
            child: worker.join("node_modules/foo"),
            lock: app.join("package-lock.json"),
            home,
            app,
            worker,
        };
        put_json(
            &fx.lock,
            json!({"packages": {"node_modules/foo": {"version": "1.0.0"}, "worker/node_modules/foo": {"version": "2.0.0"}}}),
        );
        for (p, v) in [(&fx.pkg, "1.0.0"), (&fx.child, "2.0.0")] {
            put_json(
                &p.join("package.json"),
                json!({"name": "foo", "version": v}),
            );
        }
        put(&fx.worker.join("index.ts"), "");
        fx
    }

    fn run(&self, tool: &str, base: &Path, package: &str, extra: Value) -> anyhow::Result<Value> {
        let mut args = json!({"path": base.to_str().unwrap(), "package": package});
        for (k, v) in extra.as_object().unwrap() {
            args[k] = v.clone();
        }
        call(&self.cfg, tool, &args, None)
    }

    fn q(&self, tool: &str, extra: Value) -> Value {
        self.run(tool, &self.app, "foo", extra).unwrap()
    }
}

#[test]
fn resolution_prefers_nearest_install_and_flags_conflict() {
    let fx = Fx::new("res");
    assert_eq!(
        fx.run("resolve_dependency", &fx.app, "foo", json!({}))
            .unwrap()["version"],
        "1.0.0"
    );
    assert_eq!(
        fx.run(
            "resolve_dependency",
            &fx.worker.join("index.ts"),
            "foo",
            json!({})
        )
        .unwrap()["version"],
        "2.0.0"
    );
    put_json(
        &fx.child.join("package.json"),
        json!({"name": "foo", "version": "1.0.0"}),
    );
    assert_eq!(
        fx.run("resolve_dependency", &fx.worker, "foo", json!({}))
            .unwrap()["status"],
        "conflict"
    );
}

#[cfg(unix)]
#[test]
fn escapes_are_rejected() {
    let fx = Fx::new("esc");
    assert!(fx
        .run("resolve_dependency", &fx.app, "../app", json!({}))
        .is_err());
    assert!(fx
        .run("resolve_dependency", &fx.home, "foo", json!({}))
        .is_err());
    std::os::unix::fs::symlink(&fx.home, fx.app.join("node_modules/bad")).unwrap();
    assert!(fx
        .run("resolve_dependency", &fx.app, "bad", json!({}))
        .is_err());
}

#[cfg(unix)]
#[test]
fn evidence_is_version_scoped_and_cached() {
    let fx = Fx::new("evi");
    put(
        &fx.pkg.join("a.d.ts"),
        "// public\nexport declare function greet(name: string): void;",
    );
    put(&fx.pkg.join("lib.js"), "exports.greet = function(name) {}");
    put(&fx.pkg.join("README.md"), "## greet example");
    put(&fx.child.join("lib.js"), "exports.newGreet = () => 1");
    put(
        &fx.pkg.join("node_modules/more/a.js"),
        "function newGreet() {}",
    );
    put(&fx.home.join("out.js"), "function newGreet() {}");
    std::os::unix::fs::symlink(fx.home.join("out.js"), fx.pkg.join("linked.js")).unwrap();
    let r = fx.q("query_docs", json!({"query": "greet"}));
    assert_eq!(r["hits"][0]["file"], "a.d.ts");
    assert_eq!(r["hits"][0]["line"], 2);
    assert_eq!(r["cache_hit"], false);
    let r = fx.q(
        "query_source",
        json!({"query": "怎么打招呼", "hints": ["greet"]}),
    );
    assert_eq!(r["cache_hit"], true);
    assert_eq!(r["hits"][0]["file"], "lib.js");
    assert_eq!(
        fx.q("query_docs", json!({"query": "newGreet"}))["status"],
        "insufficient_evidence"
    );
    let worker = fx
        .run(
            "query_docs",
            &fx.worker,
            "foo",
            json!({"query": "newGreet"}),
        )
        .unwrap();
    assert_eq!(worker["status"], "matched");
    put(&fx.pkg.join("lib.js"), "exports.newGreet = () => 2");
    assert!(
        fx.q("query_source", json!({"query": "newGreet"}))["hits"][0]["snippet"]
            .as_str()
            .unwrap()
            .contains("=> 2")
    );
}

#[test]
fn bad_queries_are_rejected() {
    let fx = Fx::new("bad");
    for extra in [
        json!({"query": ""}),
        json!({"query": "*"}),
        json!({"query": "foo", "limit": -1}),
        json!({"query": "foo", "hints": ["x;rm"]}),
        json!({"query": "foo", "url": "https://example.com"}),
    ] {
        assert!(
            fx.run("query_docs", &fx.app, "foo", extra.clone()).is_err(),
            "{extra}"
        );
    }
}

#[cfg(unix)]
#[test]
fn hard_links_are_not_indexed() {
    let fx = Fx::new("link");
    put(&fx.home.join("outside.txt"), "OutsideMarker");
    fs::hard_link(fx.home.join("outside.txt"), fx.pkg.join("x.js")).unwrap();
    assert_eq!(
        fx.q("query_source", json!({"query": "OutsideMarker"}))["status"],
        "insufficient_evidence"
    );
}

#[test]
fn untrusted_installed_version_is_rejected() {
    let fx = Fx::new("ver");
    put_json(
        &fx.pkg.join("package.json"),
        json!({"name": "foo", "version": "invalid data marker"}),
    );
    assert!(fx
        .run("resolve_dependency", &fx.app, "foo", json!({}))
        .is_err());
}

#[test]
fn python_record_limits_indexed_files() {
    let fx = Fx::new("py");
    put(
        &fx.app.join("uv.lock"),
        "[[package]]\nname=\"foo\"\nversion=\"2.0.1\"\n",
    );
    let site = fx.app.join(".venv/lib/python3.14/site-packages");
    put(
        &site.join("foo-2.0.1.dist-info/METADATA"),
        "Name: foo\nVersion: 2.0.1\n",
    );
    put(&site.join("foo-2.0.1.dist-info/RECORD"), "foo/main.py,,\n");
    put(&site.join("foo/main.py"), "def realName(): pass");
    put(&site.join("foo/fake.py"), "def fakeName(): pass");
    assert_eq!(
        fx.q(
            "query_source",
            json!({"ecosystem": "python", "query": "realName"})
        )["status"],
        "matched"
    );
    assert_eq!(
        fx.q(
            "query_source",
            json!({"ecosystem": "python", "query": "fakeName"})
        )["status"],
        "insufficient_evidence"
    );
}

#[test]
fn lockfile_adapters() {
    let fx = Fx::new("locks");
    let cases: [(&str, &str, String); 4] = [
        (
            "cargo",
            "Cargo.lock",
            "[[package]]\nname=\"foo\"\nversion=\"2.0.1\"\n".into(),
        ),
        (
            "python",
            "uv.lock",
            "[[package]]\nname=\"foo\"\nversion=\"2.0.1\"\n".into(),
        ),
        (
            "nuget",
            "packages.lock.json",
            json!({"dependencies": {"net10.0": {"Foo": {"resolved": "2.0.1"}}}}).to_string(),
        ),
        (
            "go",
            "go.mod",
            "module mymodule\nrequire (\n  foo v2.0.1\n)\n".into(),
        ),
    ];
    for (eco, lock, data) in cases {
        put(&fx.app.join(lock), data);
        let want = if eco == "go" { "v2.0.1" } else { "2.0.1" };
        assert_eq!(
            fx.run(
                "resolve_dependency",
                &fx.app,
                "foo",
                json!({"ecosystem": eco})
            )
            .unwrap()["version"],
            want,
            "{eco}"
        );
    }
    put(
        &fx.app.join("Cargo.lock"),
        "[[package]]\nname=\"foo\"\nversion=\"1\"\n[[package]]\nname=\"foo\"\nversion=\"2\"",
    );
    assert_eq!(
        fx.run(
            "resolve_dependency",
            &fx.app,
            "foo",
            json!({"ecosystem": "cargo"})
        )
        .unwrap()["status"],
        "ambiguous"
    );
    put(
        &fx.app.join("go.mod"),
        "require foo v1.2.3\nreplace foo => ../foo",
    );
    assert_eq!(
        fx.run(
            "resolve_dependency",
            &fx.app,
            "foo",
            json!({"ecosystem": "go"})
        )
        .unwrap()["status"],
        "unresolved"
    );
}

#[test]
fn definitions_beat_comments_and_assignments() {
    let fx = Fx::new("rank");
    put(
        &fx.pkg.join("foo.js"),
        format!(
            " * const isMatch =()=>{{}}\n{}picomatch.isMatch = function() {{}};",
            "\n".repeat(10)
        ),
    );
    assert_eq!(
        fx.q("query_source", json!({"query": "isMatch"}))["hits"][0]["line"],
        12
    );
    put(
        &fx.pkg.join("a.js"),
        format!(
            "{}foo.isMatch = (arg) => arg;\n",
            "result.isMatch = false;\n".repeat(15)
        ),
    );
    fs::remove_file(fx.pkg.join("foo.js")).unwrap();
    assert_eq!(
        fx.q("query_source", json!({"query": "isMatch"}))["hits"][0]["line"],
        16
    );
    put(
        &fx.pkg.join("b.rs"),
        format!(
            "{}pub trait Serialize {{\n",
            "x.serialize();\n".repeat(7000)
        ),
    );
    assert_eq!(
        fx.q("query_source", json!({"query": "Serialize"}))["hits"][0]["line"],
        7001
    );
}

#[test]
fn large_docs_and_public_before_private() {
    let fx = Fx::new("docs");
    put(
        &fx.pkg.join("a.xml"),
        format!(
            "{}<member name=\"T:Avalonia.StyledProperty\">",
            format!("{}\n", " ".repeat(99)).repeat(22000)
        ),
    );
    assert_eq!(
        fx.q("query_docs", json!({"query": "StyledProperty"}))["status"],
        "matched"
    );
    put(&fx.pkg.join("private/doc.rs"), "trait Serialize {}");
    put(&fx.pkg.join("src/mod.rs"), "pub trait Serialize {}");
    assert_eq!(
        fx.q("query_source", json!({"query": "Serialize"}))["hits"][0]["file"],
        "src/mod.rs"
    );
}

#[test]
fn pnpm_v9_importers() {
    let fx = Fx::new("pnpm");
    fs::remove_file(&fx.lock).unwrap();
    put(&fx.app.join("pnpm-lock.yaml"),
        "lockfileVersion: '9.0'\nimporters:\n  .:\n    dependencies:\n      foo:\n        version: 1.0.0\n  worker:\n    dependencies:\n      foo:\n        version: 2.0.0(peer@1.0.0)\n");
    assert_eq!(
        fx.run("resolve_dependency", &fx.worker, "foo", json!({}))
            .unwrap()["basis"],
        "lock+installed"
    );
    put_json(
        &fx.child.join("package.json"),
        json!({"name": "foo", "version": "2.0.1"}),
    );
    assert_eq!(
        fx.run("resolve_dependency", &fx.worker, "foo", json!({}))
            .unwrap()["status"],
        "conflict"
    );
}

fn tgz(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for (name, data) in entries {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes()); // allows "../" like a hostile archive
        h.set_cksum();
        tar.append(&h, *data).unwrap();
    }
    let raw = tar.into_inner().unwrap();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut gz, &raw).unwrap();
    gz.finish().unwrap()
}

#[test]
fn published_archive_is_verified_and_cached() {
    let fx = Fx::new("pub");
    fs::remove_dir_all(&fx.pkg).unwrap();
    let payload = tgz(&[
        (
            "package/package.json",
            br#"{"name":"foo","version":"1.0.0"}"#,
        ),
        ("package/a.js", b"exports.greet = 1"),
        ("package/../bad.js", b"exports.greet = 9"),
    ]);
    let integrity = format!(
        "sha512-{}",
        base64::engine::general_purpose::STANDARD.encode(Sha512::digest(&payload))
    );
    let mut lock: Value = serde_json::from_str(&fs::read_to_string(&fx.lock).unwrap()).unwrap();
    lock["packages"]["node_modules/foo"]["resolved"] =
        json!("https://registry.npmjs.org/foo/-/foo-1.0.0.tgz");
    lock["packages"]["node_modules/foo"]["integrity"] = json!(integrity);
    put_json(&fx.lock, lock);

    let calls = Cell::new(0);
    let bad = |_: &str| -> anyhow::Result<Vec<u8>> {
        calls.set(calls.get() + 1);
        Ok([payload.clone(), b"!".to_vec()].concat())
    };
    let good = |_: &str| -> anyhow::Result<Vec<u8>> {
        calls.set(calls.get() + 1);
        Ok(payload.clone())
    };
    let args = |q: &str, published: bool| json!({"path": fx.app.to_str().unwrap(), "package": "foo", "query": q, "published": published});

    assert_eq!(
        call(&fx.cfg, "query_docs", &args("greet", false), Some(&bad)).unwrap()["status"],
        "insufficient_evidence"
    );
    assert_eq!(calls.get(), 0, "offline mode must not download");
    assert!(
        call(&fx.cfg, "query_docs", &args("greet", true), Some(&bad)).is_err(),
        "digest mismatch must fail"
    );
    let r = call(&fx.cfg, "query_docs", &args("greet", true), Some(&good)).unwrap();
    let files: Vec<&str> = r["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["file"].as_str().unwrap())
        .collect();
    assert_eq!(files, ["a.js"]);
    assert_eq!(r["source"], "verified_archive");
    let n = calls.get();
    let again = call(&fx.cfg, "query_source", &args("greet", false), Some(&good)).unwrap();
    assert_eq!(again["cache_hit"], true);
    assert_eq!(
        calls.get(),
        n,
        "cached archive must not be downloaded again"
    );
}

#[test]
fn two_importers_get_their_own_version_and_source() {
    let fx = Fx::new("two");
    put(
        &fx.pkg.join("lib.js"),
        "exports.sharedApi = function() { return 1 }",
    );
    put(
        &fx.child.join("lib.js"),
        "exports.sharedApi = function() { return 2 }",
    );
    let app = fx.q("query_source", json!({"query": "sharedApi"}));
    let worker = fx
        .run(
            "query_source",
            &fx.worker,
            "foo",
            json!({"query": "sharedApi"}),
        )
        .unwrap();
    assert_eq!(
        (app["version"].as_str(), worker["version"].as_str()),
        (Some("1.0.0"), Some("2.0.0"))
    );
    assert!(app["directory"]
        .as_str()
        .unwrap()
        .replace('\\', "/")
        .ends_with("app/node_modules/foo"));
    assert!(worker["directory"]
        .as_str()
        .unwrap()
        .replace('\\', "/")
        .ends_with("worker/node_modules/foo"));
    assert!(app["hits"][0]["snippet"]
        .as_str()
        .unwrap()
        .contains("return 1"));
    assert!(worker["hits"][0]["snippet"]
        .as_str()
        .unwrap()
        .contains("return 2"));
    assert_eq!(
        (app["source"].as_str(), app["basis"].as_str()),
        (Some("installed"), Some("lock+installed"))
    );
}

#[test]
fn missing_exact_version_never_falls_back_to_another_version() {
    let fx = Fx::new("nover");
    fs::remove_dir_all(&fx.pkg).unwrap(); // lock says 1.0.0 but nothing installed, no archive
    put(&fx.child.join("lib.js"), "exports.sharedApi = 2");
    let r = fx.q("query_source", json!({"query": "sharedApi"}));
    assert_eq!(r["status"], "insufficient_evidence");
    assert_eq!(r["basis"], "lock_only");
    assert!(r["hits"].as_array().unwrap().is_empty());
}
