//! Regression tests for the 2026-11 audit (`.pipeline/audit-2026-11.md`).

use super::*;
use std::time::Duration;

/// The same database as `e`, through a pool of only `n` connections.
async fn small_pool(e: &Env, n: u32) -> Env {
    let admin_url = std::env::var("KRUNK_TEST_DATABASE_URL").unwrap();
    let name: String = sqlx::query_scalar("SELECT current_database()").fetch_one(&e.db).await.unwrap();
    let url = format!("{}/{name}", admin_url.rsplit_once('/').unwrap().0);
    let db =
        PgPoolOptions::new().max_connections(n).acquire_timeout(Duration::from_secs(3)).connect(&url).await.unwrap();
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
    assert!(
        statuses.iter().all(|s| *s == StatusCode::NOT_FOUND || *s == StatusCode::TOO_MANY_REQUESTS),
        "{statuses:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(2), "took {:?}", started.elapsed());
}

async fn register_with(e: &Env, b: &mut Browser, email: &str, uc: &str) {
    let next = format!("/link?code={uc}");
    let body = json!({"email": email, "password": PW, "turnstile": ts("register"), "next": next, "link_code": uc});
    let r = b.post(e, "register", body).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.raw);
}

async fn grant_left(e: &Env, device_code: &str) -> f64 {
    let hash = crate::devices::device_code_hash(&e.state.config.keys, device_code);
    sqlx::query_scalar(
        "SELECT extract(epoch FROM expires_at - now())::float8 FROM link_grants WHERE device_code_hash = $1",
    )
    .bind(hash.as_slice())
    .fetch_one(&e.db)
    .await
    .unwrap()
}

/// A1-02: confirming the address never approves a Krunk on its own. The grant stays pending
/// and the page goes on to /link, where the user sees the device and approves it (no password:
/// the verification just signed in).
#[tokio::test]
async fn a1_02_verification_leaves_the_grant_pending() {
    let Some(e) = env().await else { return };
    let d = super::s3::Device::new();
    let (dc, uc) = d.authorize(&e).await;
    let mut b = Browser::at(d.ip);
    register_with(&e, &mut b, "victim@example.org", &uc).await;
    let link = link_token(&e.db, "victim@example.org", "verify").await;
    let r = b.post(&e, "verify-email", json!({"token": link})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.raw);
    assert_ne!(r.body["link"], "linked", "{}", r.raw);
    assert_eq!(r.body["next"], format!("/link?code={uc}"));
    assert_eq!(err(&d.poll(&e, &dc).await), "authorization_pending", "nothing approved by the mail link");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM devices").fetch_one(&e.db).await.unwrap();
    assert_eq!(n, 0);
    // The explicit confirmation on /link works right away.
    assert_eq!(b.get(&e, &format!("link/{uc}")).await.status, StatusCode::OK);
    let r = b.post(&e, &format!("link/{uc}/approve"), json!({"confirm_code": uc})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.raw);
    assert_eq!(d.poll(&e, &dc).await.status, StatusCode::OK);
}

/// A1-04: when either side has no public address (the api didn't trust Caddy, a test, an
/// internal proxy), "same IP" means nothing and the code is not attached.
#[tokio::test]
async fn a1_04_private_addresses_never_attach() {
    let Some(e) = env().await else { return };
    let d = super::s3::Device { ip: "10.9.8.7".parse().unwrap(), ua: "Krunk/0.30.2 (it-test)" };
    let (dc, uc) = d.authorize(&e).await;
    let mut b = Browser::at(d.ip);
    register_with(&e, &mut b, "private@example.org", &uc).await;
    assert!(grant_left(&e, &dc).await < 700.0, "not attached");
}

/// W-1: the login page can ask whose account a web sign-in code is for without using it up,
/// so it shows "Continue as <email>?" before signing the browser in.
#[tokio::test]
async fn w1_web_sign_in_code_can_be_checked_before_use() {
    let Some(e) = env().await else { return };
    let mut owner = super::s3::signed_in(&e, "owner@example.org").await;
    let d = super::s3::Device::new();
    let (_, access, _, _) = super::s3::linked(&e, &mut owner, &d).await;
    let r = d.call(&e, Method::POST, "device/web-sign-in", Some(json!({})), Some(&access)).await;
    let c = r.body["code"].as_str().unwrap().to_string();
    let mut site = Browser::new();
    let r = site.post(&e, "device-sign-in", json!({"code": c, "peek": true})).await;
    assert_eq!((r.status, r.body["email"].as_str()), (StatusCode::OK, Some("owner@example.org")), "{}", r.raw);
    assert!(site.cookie.is_none(), "peeking signs nothing in");
    let r = site.post(&e, "device-sign-in", json!({"code": c})).await;
    assert_eq!(r.status, StatusCode::OK, "the code still works after the peek: {}", r.raw);
    assert!(site.cookie.is_some());
    let r = Browser::new().post(&e, "device-sign-in", json!({"code": c, "peek": true})).await;
    assert_eq!(err(&r), "invalid_code", "used codes name nobody");
}

/// A1-03: removing a device also ends the website sessions it signed in (web sign-in).
#[tokio::test]
async fn a1_03_revoking_a_device_ends_its_web_sessions() {
    let Some(e) = env().await else { return };
    let mut owner = super::s3::signed_in(&e, "rev@example.org").await;
    let d = super::s3::Device::new();
    let (device_id, access, _, _) = super::s3::linked(&e, &mut owner, &d).await;
    let r = d.call(&e, Method::POST, "device/web-sign-in", Some(json!({})), Some(&access)).await;
    let c = r.body["code"].as_str().unwrap().to_string();
    let mut site = Browser::new();
    assert_eq!(site.post(&e, "device-sign-in", json!({"code": c})).await.status, StatusCode::OK);
    assert_eq!(site.get(&e, "me").await.status, StatusCode::OK);
    let mut conn = e.db.acquire().await.unwrap();
    crate::devices::revoke_device(&mut conn, device_id.parse().unwrap()).await.unwrap();
    assert_eq!(site.get(&e, "me").await.status, StatusCode::UNAUTHORIZED, "the device's web session ended");
    assert_eq!(owner.get(&e, "me").await.status, StatusCode::OK, "the owner's own session stays");
}

/// A1-06: a linked device without keys can't make the server mail the owner without end: on top
/// of 5 a minute, escrow fetches that are mailed are capped per day.
#[tokio::test]
async fn a1_06_mailed_escrow_fetches_are_capped_per_day() {
    let Some(e) = env().await else { return };
    let mut owner = super::s3::signed_in(&e, "mails@example.org").await;
    let d = super::s3::Device::new();
    let (_, access, _, _) = super::s3::linked(&e, &mut owner, &d).await;
    let mut last = StatusCode::OK;
    for _ in 0..31 {
        // Only the per-minute bucket is emptied: a patient attacker waits it out anyway.
        sqlx::query("DELETE FROM rate_limits WHERE bucket = 'keys-escrow/account'").execute(&e.db).await.unwrap();
        last = d.call(&e, Method::GET, "keys/escrow", None, Some(&access)).await.status;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS, "the 31st mailed fetch of the day is refused");
}

/// A1-07: an approved QR pairing's poll token is worth nothing once the pairing expired.
#[tokio::test]
async fn a1_07_approved_pairing_expires_for_the_poll() {
    let Some(e) = env().await else { return };
    let mut b = super::s3::signed_in(&e, "pair-exp@example.org").await;
    let start = b.post(&e, "pair/start", json!({})).await;
    let token = start.body["url"].as_str().unwrap().split_once('#').unwrap().1.to_string();
    let mut phone = Browser::new();
    let c = phone.post(&e, "pair/claim", json!({"token": token})).await;
    let poll_token = c.body["poll_token"].as_str().unwrap().to_string();
    let r = b.post(&e, "pair/approve", json!({"confirm_code": c.body["confirm_code"]})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.raw);
    sqlx::query("UPDATE pair_grants SET expires_at = now() - interval '1 second', last_poll_at = NULL")
        .execute(&e.db)
        .await
        .unwrap();
    let r = phone.post(&e, "pair/poll", json!({"poll_token": poll_token})).await;
    assert_eq!(err(&r), "expired_token", "{}", r.raw);
    assert!(phone.cookie.is_none());
}
