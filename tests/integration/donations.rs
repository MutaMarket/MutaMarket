//! Behavior tests for donation ingestion against a mock ESI (the legacy
//! `GetWalletJournalJob` + `CreateDonationAction`): filtering to incoming
//! player donations, first-seen premium crediting with the confirmation
//! mail, character stubs for unknown donors, and idempotent re-runs.
//!
//! Needs the local database: `docker compose up -d postgres`.

use std::sync::{Arc, Mutex};

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use mutamarket::auth::sso::SsoClient;
use mutamarket::donations::{DonationSyncError, sync_wallet_donations};
use mutamarket::esi::EsiClient;
use serde_json::{Value, json};
use sqlx::PgPool;

/// The service character whose wallet is read (MutaMate's stand-in).
const SERVICE: i64 = 91_100_001;
/// A second service character for the token-less test, so the parallel
/// tests never touch each other's tokens.
const TOKENLESS_SERVICE: i64 = 91_100_004;
/// A donor with a user account (gets the confirmation mail).
const DONOR: i64 = 91_100_002;
/// A donor without any character row yet (gets a stub, no mail).
const STRANGER: i64 = 91_100_003;

const DONOR_JOURNAL_ID: i64 = 9_800_001;
const STRANGER_JOURNAL_ID: i64 = 9_800_004;
const JOURNAL_IDS: [i64; 4] = [DONOR_JOURNAL_ID, 9_800_002, 9_800_003, STRANGER_JOURNAL_ID];

/// Mock ESI: two wallet-journal pages with donations mixed among
/// non-donation and outgoing entries.
fn mock_esi() -> Router {
    #[derive(serde::Deserialize)]
    struct PageParam {
        page: u32,
    }

    Router::new().route(
        "/latest/characters/{character_id}/wallet/journal/",
        get(|Query(param): Query<PageParam>| async move {
            let body = if param.page == 1 {
                json!([
                    {
                        "id": DONOR_JOURNAL_ID,
                        "ref_type": "player_donation",
                        "amount": 150_000_000.0,
                        "date": "2026-08-01T12:00:00Z",
                        "first_party_id": DONOR,
                        "second_party_id": SERVICE,
                    },
                    {
                        "id": 9_800_002,
                        "ref_type": "market_transaction",
                        "amount": 500_000_000.0,
                        "date": "2026-08-01T13:00:00Z",
                        "first_party_id": DONOR,
                        "second_party_id": SERVICE,
                    },
                    {
                        "id": 9_800_003,
                        "ref_type": "player_donation",
                        "amount": -25_000_000.0,
                        "date": "2026-08-01T14:00:00Z",
                        "first_party_id": SERVICE,
                        "second_party_id": DONOR,
                    },
                ])
            } else {
                json!([
                    {
                        "id": STRANGER_JOURNAL_ID,
                        "ref_type": "player_donation",
                        "amount": 40_000_000.0,
                        "date": "2026-08-02T09:30:00Z",
                        "reason": "  thanks @everyone ",
                        "first_party_id": STRANGER,
                        "second_party_id": SERVICE,
                    },
                ])
            };
            ([("x-pages", "2")], Json(body))
        }),
    )
}

async fn start_mock(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock ESI");
    let address = listener.local_addr().expect("mock address");
    tokio::spawn(async move {
        axum::serve(listener, router).await.expect("serve mock ESI");
    });
    format!("http://{address}")
}

fn sso_stub(base: &str) -> SsoClient {
    SsoClient::new(base, "client", "secret", "http://test/eve/callback")
}

async fn setup() -> (PgPool, crate::common::db::TestDb) {
    let (pool, db) = crate::common::db::fresh().await;

    // Idempotent slate: the donations under test, the stranger stub, the
    // donor's account and premium state, the service token.
    sqlx::query("delete from donations where journal_id = any($1)")
        .bind(&JOURNAL_IDS[..])
        .execute(&pool)
        .await
        .expect("clean donations");
    sqlx::query("delete from characters where id = $1")
        .bind(STRANGER)
        .execute(&pool)
        .await
        .expect("clean stranger");
    sqlx::query("delete from users where name = 'Donation Tester'")
        .execute(&pool)
        .await
        .expect("clean user");

    let user_id: i64 =
        sqlx::query_scalar("insert into users (name) values ('Donation Tester') returning id")
            .fetch_one(&pool)
            .await
            .expect("user");
    sqlx::query(
        "insert into characters (id, name, user_id) values ($1, 'Generous Donor', $2)
         on conflict (id) do update
         set name = excluded.name, user_id = excluded.user_id,
             premium_paid_until = null, premium_paid_total = 0, premium_payment_rest = 0",
    )
    .bind(DONOR)
    .bind(user_id)
    .execute(&pool)
    .await
    .expect("seed donor");
    sqlx::query("delete from notification_outbox where user_id = $1")
        .bind(user_id)
        .execute(&pool)
        .await
        .expect("clean outbox");

    sqlx::query(
        "insert into characters (id, name) values ($1, 'MutaMate') on conflict (id) do nothing",
    )
    .bind(SERVICE)
    .execute(&pool)
    .await
    .expect("seed service character");
    sqlx::query("delete from esi_tokens where character_id = $1")
        .bind(SERVICE)
        .execute(&pool)
        .await
        .expect("clean tokens");
    sqlx::query(
        "insert into esi_tokens
         (character_id, access_token, refresh_token, token_type, character_owner_hash, scopes,
          expires_at)
         values ($1, 'wallet-access', 'refresh', 'Bearer', 'owner', $2,
                 now() + interval '20 minutes')",
    )
    .bind(SERVICE)
    .bind(vec![mutamarket::auth::scopes::READ_WALLET.to_owned()])
    .execute(&pool)
    .await
    .expect("seed token");

    (pool, db)
}

#[tokio::test]
async fn donations_are_recorded_once_and_credit_premium() {
    let (pool, _db) = setup().await;
    let esi_url = start_mock(mock_esi()).await;
    let esi = EsiClient::new(&esi_url);
    let sso = sso_stub(&esi_url);

    let stats = sync_wallet_donations(&pool, &esi, &sso, SERVICE, None)
        .await
        .expect("sync");
    assert_eq!((stats.entries, stats.donations, stats.created), (4, 2, 2));

    // The donor's donation row, confirmed.
    let (amount, confirmed): (f64, bool) =
        sqlx::query_as("select amount, confirmation_sent from donations where journal_id = $1")
            .bind(DONOR_JOURNAL_ID)
            .fetch_one(&pool)
            .await
            .expect("donor donation");
    assert_eq!(amount, 150_000_000.0);
    assert!(confirmed);

    // 150M buys one month (window-checked; the exact PHP month math is
    // pinned in the premium unit tests) and holds 50M.
    let (until_in_days, rest, total): (Option<f64>, f64, f64) = sqlx::query_as(
        "select (extract(epoch from premium_paid_until - now()) / 86400)::double precision,
                premium_payment_rest, premium_paid_total
         from characters where id = $1",
    )
    .bind(DONOR)
    .fetch_one(&pool)
    .await
    .expect("donor premium");
    let until_in_days = until_in_days.expect("premium granted");
    assert!(
        (27.0..=32.0).contains(&until_in_days),
        "one month from now, got {until_in_days} days",
    );
    assert_eq!(rest, 50_000_000.0);
    assert_eq!(total, 150_000_000.0);

    // The confirmation mail is queued for the donor's user.
    let (kind, subject, body): (String, String, String) = sqlx::query_as(
        "select o.kind, o.subject, o.body from notification_outbox o
         join users u on u.id = o.user_id
         where u.name = 'Donation Tester'",
    )
    .fetch_one(&pool)
    .await
    .expect("outbox row");
    assert_eq!(kind, "donation-received");
    assert_eq!(subject, "Donation Received - Thank You!");
    assert!(body.starts_with("Hello Generous Donor,"), "body: {body}");
    assert!(
        body.contains("your donation of 150,000,000 ISK"),
        "body: {body}"
    );
    assert!(
        body.contains("Your premium is extended by 1 month and now runs until"),
        "body: {body}"
    );
    assert!(
        body.contains("The 50,000,000 ISK left over stay on your account"),
        "body: {body}"
    );

    // The unknown donor got a stub character, a saved-up balance below a
    // month, and no mail (no user).
    let (name, until, rest): (String, Option<String>, f64) = sqlx::query_as(
        "select name, premium_paid_until::text, premium_payment_rest
         from characters where id = $1",
    )
    .bind(STRANGER)
    .fetch_one(&pool)
    .await
    .expect("stranger stub");
    assert_eq!(name, "", "stub rows have the default empty name");
    assert_eq!(until, None);
    assert_eq!(rest, 40_000_000.0);

    // Filtered entries never became donations.
    let filtered: i64 =
        sqlx::query_scalar("select count(*) from donations where journal_id in (9800002, 9800003)")
            .fetch_one(&pool)
            .await
            .expect("filtered count");
    assert_eq!(filtered, 0, "non-donations and outgoing ISK are skipped");

    // A re-run sees everything already recorded: no new rows, no second
    // credit, no second mail.
    let stats = sync_wallet_donations(&pool, &esi, &sso, SERVICE, None)
        .await
        .expect("re-run");
    assert_eq!((stats.donations, stats.created), (2, 0));
    let (rows, total, mails): (i64, f64, i64) = sqlx::query_as(
        "select (select count(*) from donations where journal_id = any($1)),
                (select premium_paid_total from characters where id = $2),
                (select count(*) from notification_outbox o
                 join users u on u.id = o.user_id where u.name = 'Donation Tester')",
    )
    .bind(&JOURNAL_IDS[..])
    .bind(DONOR)
    .fetch_one(&pool)
    .await
    .expect("re-run state");
    assert_eq!(rows, 2);
    assert_eq!(total, 150_000_000.0);
    assert_eq!(mails, 1);
}

type Captured = Arc<Mutex<Vec<Value>>>;

/// Mock Discord webhook: `/webhook` records every posted body, `/broken`
/// always fails.
fn mock_webhook(captured: Captured) -> Router {
    async fn record(State(captured): State<Captured>, Json(body): Json<Value>) -> StatusCode {
        captured.lock().expect("captured lock").push(body);
        StatusCode::NO_CONTENT
    }
    Router::new()
        .route("/webhook", post(record))
        .route("/broken", post(async || StatusCode::INTERNAL_SERVER_ERROR))
        .with_state(captured)
}

#[tokio::test]
async fn new_donations_are_announced_on_the_alert_webhook_once() {
    let (pool, _db) = setup().await;
    let esi_url = start_mock(mock_esi()).await;
    let esi = EsiClient::new(&esi_url);
    let sso = sso_stub(&esi_url);
    let captured: Captured = Arc::new(Mutex::new(Vec::new()));
    let base = start_mock(mock_webhook(captured.clone())).await;
    let webhook = format!("{base}/webhook");

    let stats = sync_wallet_donations(&pool, &esi, &sso, SERVICE, Some(&webhook))
        .await
        .expect("sync");
    assert_eq!((stats.created, stats.alerted), (2, 2));

    let paid_until: String = sqlx::query_scalar(
        "select to_char(premium_paid_until at time zone 'utc', 'YYYY-MM-DD')
         from characters where id = $1",
    )
    .bind(DONOR)
    .fetch_one(&pool)
    .await
    .expect("paid until");
    // One embed each and no content, so nobody is pinged; the reason is
    // trimmed and its mention parsed by nothing.
    assert_eq!(
        *captured.lock().expect("captured lock"),
        vec![
            json!({
                "embeds": [{
                    "title": "Donation received",
                    "description": "**Generous Donor** sent 150,000,000 ISK",
                    "color": 2_278_750,
                    "fields": [
                        { "name": "Premium", "value": format!("1 month, until {paid_until}") },
                    ],
                    "timestamp": "2026-08-01T12:00:00Z",
                }],
                "allowed_mentions": { "parse": [] },
            }),
            json!({
                "embeds": [{
                    "title": "Donation received",
                    "description": format!("**Character {STRANGER}** sent 40,000,000 ISK"),
                    "color": 2_278_750,
                    "fields": [
                        { "name": "Reason", "value": "thanks @everyone" },
                        { "name": "Premium", "value": "40,000,000 ISK on the balance" },
                    ],
                    "timestamp": "2026-08-02T09:30:00Z",
                }],
                "allowed_mentions": { "parse": [] },
            }),
        ]
    );

    // A re-run has nothing new to say.
    let stats = sync_wallet_donations(&pool, &esi, &sso, SERVICE, Some(&webhook))
        .await
        .expect("re-run");
    assert_eq!((stats.created, stats.alerted), (0, 0));
    assert_eq!(captured.lock().expect("captured lock").len(), 2);
}

#[tokio::test]
async fn a_failing_webhook_costs_the_message_not_the_donation() {
    let (pool, _db) = setup().await;
    let esi_url = start_mock(mock_esi()).await;
    let esi = EsiClient::new(&esi_url);
    let sso = sso_stub(&esi_url);
    let captured: Captured = Arc::new(Mutex::new(Vec::new()));
    let base = start_mock(mock_webhook(captured.clone())).await;

    let stats = sync_wallet_donations(&pool, &esi, &sso, SERVICE, Some(&format!("{base}/broken")))
        .await
        .expect("sync");
    assert_eq!((stats.created, stats.alerted), (2, 0));
    let (rows, total): (i64, f64) = sqlx::query_as(
        "select (select count(*) from donations where journal_id = any($1)),
                (select premium_paid_total from characters where id = $2)",
    )
    .bind(&JOURNAL_IDS[..])
    .bind(DONOR)
    .fetch_one(&pool)
    .await
    .expect("state");
    assert_eq!((rows, total), (2, 150_000_000.0));
}

#[tokio::test]
async fn an_ad_free_donor_buys_months_at_the_ad_free_price() {
    let (pool, _db) = setup().await;
    sqlx::query(
        "update users set premium_ad_free = true
         where id = (select user_id from characters where id = $1)",
    )
    .bind(DONOR)
    .execute(&pool)
    .await
    .expect("ad-free plan");
    let esi_url = start_mock(mock_esi()).await;
    let esi = EsiClient::new(&esi_url);
    let sso = sso_stub(&esi_url);
    sync_wallet_donations(&pool, &esi, &sso, SERVICE, None)
        .await
        .expect("sync");

    // 150M is half an ad-free month: nothing bought, all of it held.
    let (until, rest): (Option<String>, f64) = sqlx::query_as(
        "select premium_paid_until::text, premium_payment_rest from characters where id = $1",
    )
    .bind(DONOR)
    .fetch_one(&pool)
    .await
    .expect("donor premium");
    assert_eq!(until, None);
    assert_eq!(rest, 150_000_000.0);
    let body: String = sqlx::query_scalar(
        "select o.body from notification_outbox o
         join users u on u.id = o.user_id
         where u.name = 'Donation Tester'",
    )
    .fetch_one(&pool)
    .await
    .expect("outbox row");
    assert!(
        body.contains(
            "Another 150,000,000 ISK and your next month starts.\n\n\
             Our ad-free premium plans:\n\
             - Monthly: 300,000,000 ISK\n\
             - Yearly: 3,000,000,000 ISK (save 2 months!)\n\n"
        ),
        "body: {body}"
    );
}

/// The expiry sweep's cast: lapsed with a user, still live, and lapsed
/// without a user.
const EXPIRED_OWNED: i64 = 91_100_005;
const STILL_LIVE: i64 = 91_100_006;
const EXPIRED_ORPHAN: i64 = 91_100_007;

#[tokio::test]
async fn expired_premium_is_cleared_and_announced_only_for_owned_characters() {
    let (pool, _db) = crate::common::db::fresh().await;

    // Leftover lapsed characters from other suites would inflate the
    // sweep counts; neutralize them so the assertions stay exact.
    sqlx::query("update characters set premium_paid_until = null where premium_paid_until < now()")
        .execute(&pool)
        .await
        .expect("neutralize stale premium");
    sqlx::query("delete from users where name = 'Expiry Tester'")
        .execute(&pool)
        .await
        .expect("clean user");
    let user_id: i64 =
        sqlx::query_scalar("insert into users (name) values ('Expiry Tester') returning id")
            .fetch_one(&pool)
            .await
            .expect("user");
    sqlx::query("delete from notification_outbox where user_id = $1")
        .bind(user_id)
        .execute(&pool)
        .await
        .expect("clean outbox");

    for (id, name, owner, until) in [
        (
            EXPIRED_OWNED,
            "Lapsed Member",
            Some(user_id),
            "now() - interval '1 hour'",
        ),
        (
            STILL_LIVE,
            "Live Member",
            Some(user_id),
            "now() + interval '1 day'",
        ),
        (
            EXPIRED_ORPHAN,
            "Ownerless",
            None,
            "now() - interval '1 hour'",
        ),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "insert into characters (id, name, user_id, premium_paid_until)
             values ($1, $2, $3, {until})
             on conflict (id) do update
             set name = excluded.name, user_id = excluded.user_id,
                 premium_paid_until = excluded.premium_paid_until",
        )))
        .bind(id)
        .bind(name)
        .bind(owner)
        .execute(&pool)
        .await
        .expect("seed character");
    }

    let costs = mutamarket::premium::PremiumCosts {
        monthly: mutamarket::premium::DEFAULT_MONTHLY_COST,
        yearly: mutamarket::premium::DEFAULT_YEARLY_COST,
    };
    let expired = mutamarket::premium::remove_expired_premium(&pool, costs)
        .await
        .expect("expiry sweep");
    assert_eq!(expired, 1);

    let states: Vec<(i64, bool)> = sqlx::query_as(
        "select id, premium_paid_until is null from characters
         where id = any($1) order by id",
    )
    .bind(vec![EXPIRED_OWNED, STILL_LIVE, EXPIRED_ORPHAN])
    .fetch_all(&pool)
    .await
    .expect("premium states");
    assert_eq!(
        states,
        vec![
            (EXPIRED_OWNED, true),
            (STILL_LIVE, false),
            // The legacy whereHas('user') quirk: nobody clears an
            // ownerless character's lapsed premium.
            (EXPIRED_ORPHAN, false),
        ],
    );

    let (kind, subject, body, payload): (String, String, String, serde_json::Value) =
        sqlx::query_as(
            "select kind, subject, body, payload from notification_outbox where user_id = $1",
        )
        .bind(user_id)
        .fetch_one(&pool)
        .await
        .expect("expiry notice");
    let origin = mutamarket::notifications::site_origin();
    let receiver = mutamarket::premium::premium_character_name();
    let ad_free_hint = format!(
        "Want MutaMarket without ads? Premium + Ad-free is 300,000,000 ISK per month or \
         3,000,000,000 ISK for a full year. Switch your plan on {origin}/premium before sending."
    );
    assert_eq!(kind, "premium-expired");
    assert_eq!(subject, "Your premium subscription has expired");
    assert_eq!(
        body,
        format!(
            "Hello Lapsed Member,\n\n\
             We just wanted to let you know that your premium account has expired. Premium \
             features like historic sales, similar sold modules and search alerts are \
             switched off for now, the rest of the site works as before.\n\n\
             If you want to renew your premium account, you can do so by sending 100,000,000 \
             ISK per month or 1,000,000,000 ISK for a full year (save 2 months!) to this \
             character.\n\n\
             {ad_free_hint}\n\n\
             Thank you for supporting us!\n\
             The MutaMarket team"
        ),
    );
    // The Discord DM carries the same call to action, naming the
    // character the ISK goes to.
    assert_eq!(
        payload,
        serde_json::json!({
            "character_id": EXPIRED_OWNED,
            "discord": {
                "content": "Hey Lapsed Member, your MutaMarket premium just ran out. Thank \
                    you for supporting us! Premium features like historic sales, similar \
                    sold modules and search alerts are switched off for now. Getting them \
                    back is one ISK transfer away:",
                "embed": {
                    "title": "Renew your premium",
                    "description": format!(
                        "If you want to renew your premium account, you can do so by sending \
                         100,000,000 ISK per month or 1,000,000,000 ISK for a full year \
                         (save 2 months!) to {receiver}.\n\n{ad_free_hint}"
                    ),
                    "url": format!("{origin}/premium"),
                    "color": 0x00F9_7316,
                }
            }
        }),
    );

    // A second sweep finds nothing new and sends nothing new.
    let expired = mutamarket::premium::remove_expired_premium(&pool, costs)
        .await
        .expect("second sweep");
    assert_eq!(expired, 0);
    let notices: i64 =
        sqlx::query_scalar("select count(*) from notification_outbox where user_id = $1")
            .bind(user_id)
            .fetch_one(&pool)
            .await
            .expect("notice count");
    assert_eq!(notices, 1);
}

#[tokio::test]
async fn a_missing_wallet_token_fails_the_run() {
    let (pool, _db) = crate::common::db::fresh().await;
    sqlx::query(
        "insert into characters (id, name) values ($1, 'Tokenless') on conflict (id) do nothing",
    )
    .bind(TOKENLESS_SERVICE)
    .execute(&pool)
    .await
    .expect("seed character");
    sqlx::query("delete from esi_tokens where character_id = $1")
        .bind(TOKENLESS_SERVICE)
        .execute(&pool)
        .await
        .expect("drop tokens");

    let esi_url = start_mock(mock_esi()).await;
    let esi = EsiClient::new(&esi_url);
    let sso = sso_stub(&esi_url);

    let error = sync_wallet_donations(&pool, &esi, &sso, TOKENLESS_SERVICE, None)
        .await
        .expect_err("no token means no run");
    assert!(matches!(error, DonationSyncError::NoToken));
}
