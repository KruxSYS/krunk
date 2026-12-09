//! Address-bar query time on a large history (0.35.0 baseline and after the frecency change).
//!
//! `cargo test -p core --release omnibox_bench_50k -- --ignored --nocapture`
//!
//! Seeds an in-memory database with 50,000 URLs on 3,000 hosts and 400,000 visits spread over
//! a year, plus 500 bookmarks, then times `omnibox::query` over 200 typed prefixes (each
//! typed letter by letter, as the address bar asks) and prints p50 / p95 / max.

use crate::omnibox;
use crate::storage::{Store, BOOKMARKS_BAR};
use rusqlite::params;
use std::time::Instant;

const URLS: usize = 50_000;
const HOSTS: usize = 3_000;
const VISITS: usize = 400_000;
const DAY_MS: i64 = 86_400_000;
const NOW: i64 = 1_765_000_000_000;

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

const SYL: &[&str] = &[
    "ka", "ro", "mi", "tu", "se", "lo", "pa", "ne", "vi", "do", "ra", "ze", "fo", "gu", "hi", "bel", "cor", "dan",
    "ex", "for", "gal", "hub", "ion", "jet", "kit", "lum", "max", "nor", "oak", "pix",
];

fn host_name(r: &mut Lcg) -> String {
    let n = 2 + r.below(3);
    let mut s = String::new();
    for _ in 0..n {
        s.push_str(SYL[r.below(SYL.len())]);
    }
    let tld = ["com", "org", "net", "de", "io", "co.uk"][r.below(6)];
    format!("{s}.{tld}")
}

/// Seeds `store` and returns the host names.
pub(crate) fn seed(store: &Store) -> Vec<String> {
    let mut r = Lcg(42);
    let hosts: Vec<String> = (0..HOSTS).map(|_| host_name(&mut r)).collect();
    let tx = store.conn.unchecked_transaction().unwrap();
    {
        let mut ins_url = tx
            .prepare("INSERT OR IGNORE INTO urls(url, title, visit_count, last_visit) VALUES (?1, ?2, 0, 0)")
            .unwrap();
        for i in 0..URLS {
            // A few busy hosts, a long tail (squared index).
            let h = &hosts[(r.below(HOSTS) * r.below(HOSTS)) / HOSTS];
            let www = if r.below(3) == 0 { "www." } else { "" };
            let path = if i % 7 == 0 { String::new() } else { format!("{}/{}", SYL[r.below(SYL.len())], i) };
            let url = format!("https://{www}{h}/{path}");
            let title = format!("{} {} page {i}", SYL[r.below(SYL.len())], h);
            ins_url.execute(params![url, title]).unwrap();
        }
        let ids: Vec<i64> = {
            let mut st = tx.prepare("SELECT id FROM urls").unwrap();
            st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
        };
        let mut ins_visit = tx.prepare("INSERT INTO visits(url_id, ts, device) VALUES (?1, ?2, '')").unwrap();
        for _ in 0..VISITS {
            // Popular pages get most visits.
            let id = ids[(r.below(ids.len()) * r.below(ids.len())) / ids.len()];
            let ts = NOW - (r.below(365) as i64) * DAY_MS - r.below(DAY_MS as usize) as i64;
            ins_visit.execute(params![id, ts]).unwrap();
        }
        tx.execute_batch(
            "UPDATE urls SET visit_count = (SELECT count(*) FROM visits v WHERE v.url_id = urls.id),
                             last_visit = (SELECT coalesce(max(ts), 0) FROM visits v WHERE v.url_id = urls.id);",
        )
        .unwrap();
    }
    tx.commit().unwrap();
    for i in 0..500 {
        let h = &hosts[r.below(HOSTS)];
        store.add_bookmark(BOOKMARKS_BAR, &format!("Bookmark {i} {h}"), &format!("https://{h}/b{i}")).unwrap();
    }
    crate::omnibox_bench::after_seed(store);
    hosts
}

/// Hook for schema versions that keep derived data (frecency): recomputed after seeding.
pub(crate) fn after_seed(store: &Store) {
    store.recompute_all_frecency().unwrap();
}

/// The typed texts: host prefixes (1–6 letters), title words and a few misses.
fn prefixes(hosts: &[String]) -> Vec<String> {
    let mut r = Lcg(7);
    let mut out = Vec::new();
    for i in 0..200 {
        let t = match i % 4 {
            0 | 1 => {
                let h = &hosts[r.below(hosts.len())];
                h.chars().take(1 + r.below(6)).collect()
            }
            2 => SYL[r.below(SYL.len())].to_string(),
            _ => format!("zq{}", r.below(1000)),
        };
        out.push(t);
    }
    out
}

#[test]
#[ignore]
fn omnibox_bench_50k() {
    let store = Store::open_in_memory().unwrap();
    let t0 = Instant::now();
    let hosts = seed(&store);
    eprintln!("seeded in {:?}", t0.elapsed());
    let template = "https://www.google.com/search?q={searchTerms}";
    let mut times: Vec<f64> = Vec::new();
    for p in prefixes(&hosts) {
        // Letter by letter, as typed.
        for n in 1..=p.chars().count() {
            let text: String = p.chars().take(n).collect();
            let t = Instant::now();
            let (rows, _) = omnibox::query(&store, &text, template);
            times.push(t.elapsed().as_secs_f64() * 1000.0);
            assert!(!rows.is_empty());
        }
    }
    times.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let pct = |p: f64| times[((times.len() as f64 - 1.0) * p).round() as usize];
    eprintln!(
        "omnibox::query over {} keystrokes: p50 {:.2} ms, p95 {:.2} ms, max {:.2} ms",
        times.len(),
        pct(0.5),
        pct(0.95),
        times[times.len() - 1]
    );
}
