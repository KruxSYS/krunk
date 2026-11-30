//! Regression tests for the 2026-11 audit (`.pipeline/audit-2026-11.md`).

use super::*;
use std::time::Duration;

/// The same database as `e`, through a pool of only `n` connections.
async fn small_pool(e: &Env, n: u32) -> Env {
    let admin_url = std::env::var("KRUNK_TEST_DATABASE_URL").unwrap();
    let name: String = sqlx::query_scalar("SELECT current_database()").fetch_one(&e.db).await.unwrap();
    let url = format!("{}/{name}", admin_url.rsplit_once('/').unwrap().0);
    let db = PgPoolOptions::new().max_connections(n).acquire_timeout(Duration::from_secs(3)).connect(&url).await.unwrap();
    let mut state = e.state.clone();
    state.db = db.clone();
    Env { state, db }
}

/// A1-01: an unauthenticated pairing claim never holds two pooled connections at once, so a
/// burst of junk claims can't stall the whole API.
#[tokio::test]
async fn a1_01_pair_claims_never_hold_two_connections() {
    let Some(e) = env().await else { return };
    let e = small_pool(&e, 2).await;
    let started = std::time::Instant::now();
    let claims = (0..6).map(|_| {
        let e = &e;
        async move {
            let mut b = Browser::new();
            b.post(e, "pair/claim", json!({"token": crate::crypto::new_token()})).await.status
        }
    });
    let statuses = tokio::time::timeout(Duration::from_secs(10), futures_util::future::join_all(claims))
        .await
        .expect("claims stalled");
    assert!(statuses.iter().all(|s| *s == StatusCode::NOT_FOUND || *s == StatusCode::TOO_MANY_REQUESTS), "{statuses:?}");
    assert!(started.elapsed() < Duration::from_secs(2), "took {:?}", started.elapsed());
}
