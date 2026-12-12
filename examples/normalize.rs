//! Time `normalize` on recorded pages: `cargo run --release --example normalize -- RECORD_DIR SITE`.
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (dir, site) = (std::path::Path::new(&args[0]), args[1].as_str());
    let host = refdoc::CATALOGS
        .iter()
        .find(|(s, _)| *s == site)
        .unwrap()
        .1
        .split('/')
        .nth(2)
        .unwrap()
        .to_string();
    for line in std::fs::read_to_string(dir.join("index.jsonl"))
        .unwrap()
        .lines()
    {
        let e: serde_json::Value = serde_json::from_str(line).unwrap();
        let url = e["url"].as_str().unwrap();
        let Some(file) = e["file"].as_str() else {
            continue;
        };
        if !url.contains(&host)
            || url.ends_with(".xml")
            || url.ends_with(".gz")
            || url.contains("index.html") && site == "rust" && url.ends_with("std/index.html")
        {
            continue;
        }
        let raw = String::from_utf8_lossy(&std::fs::read(dir.join(file)).unwrap()).into_owned();
        let t = Instant::now();
        let r = refdoc::update::normalize(site, &raw, url);
        eprintln!(
            "{:>8.1} ms {:>9} bytes {} {}",
            t.elapsed().as_secs_f64() * 1000.0,
            raw.len(),
            url,
            r.map(|b| b.len().to_string())
                .unwrap_or_else(|e| e.to_string())
        );
    }
}
