//! Behavior tests for contracts ESI still calls outstanding after their
//! expiry: the status the personal contracts page serves for them, and
//! which archived contracts the sweep marks failed.
//!
//! Needs the local database: `docker compose up -d postgres`.

use axum::http::StatusCode;
use mutamarket::auth::session::create_session;
use mutamarket::contracts::expiry::resolve_unsold;
use sqlx::PgPool;

const REGION: i64 = 10_000_002;
const SELLER: i64 = 990_012_900;
const CONTRACT_BASE: i64 = 990_012_500;

/// One character contract. Times are hours relative to now.
struct Case {
    name: &'static str,
    contract_type: &'static str,
    raw_status: &'static str,
    issued: i32,
    expires: Option<i32>,
    /// When ESI last listed the contract.
    listed: i32,
    /// When the items were fetched; equal to `listed` when the item fetch
    /// was the last write.
    items_synced: Option<i32>,
    archived: Option<&'static str>,
    /// The status on the page.
    shown: &'static str,
    /// The archive status after the sweep.
    swept: Option<&'static str>,
}

const DAY: i32 = 24;

/// An item exchange issued 92 days ago that expired 64 days ago, last
/// listed two days after its expiry; the cases vary it.
const UNSOLD: Case = Case {
    name: "unsold",
    contract_type: "item_exchange",
    raw_status: "outstanding",
    issued: -92 * DAY,
    expires: Some(-64 * DAY),
    listed: -62 * DAY,
    items_synced: Some(-91 * DAY),
    archived: Some("unknown"),
    shown: "failed",
    swept: Some("failed"),
};

/// The same contract, but the feed was last read before the expiry.
const UNSEEN: Case = Case {
    name: "unseen after expiry",
    listed: -70 * DAY,
    shown: "unknown",
    swept: Some("unknown"),
    ..UNSOLD
};

/// An auction that ran out a day ago and is still in the feed.
const AUCTION: Case = Case {
    name: "auction awaiting its claim",
    contract_type: "auction",
    issued: -8 * DAY,
    expires: Some(-DAY),
    listed: -2,
    items_synced: Some(-7 * DAY),
    shown: "outstanding",
    swept: Some("unknown"),
    ..UNSOLD
};

const CASES: [Case; 15] = [
    UNSOLD,
    Case {
        name: "unsold, already failed",
        archived: Some("failed"),
        ..UNSOLD
    },
    Case {
        name: "unsold, never archived",
        archived: None,
        swept: None,
        ..UNSOLD
    },
    Case {
        name: "unsold, items never fetched",
        items_synced: None,
        ..UNSOLD
    },
    // The sweep only ever resolves `unknown`.
    Case {
        name: "unsold, archived as completed",
        archived: Some("completed"),
        swept: Some("completed"),
        ..UNSOLD
    },
    UNSEEN,
    Case {
        name: "unseen after expiry, archived as completed",
        archived: Some("completed"),
        shown: "completed",
        swept: Some("completed"),
        ..UNSEEN
    },
    Case {
        name: "unseen after expiry, never archived",
        archived: None,
        swept: None,
        ..UNSEEN
    },
    // The item fetch touched the row after the expiry, the feed did not.
    Case {
        name: "only the items fetched after expiry",
        items_synced: Some(-62 * DAY),
        shown: "unknown",
        swept: Some("unknown"),
        ..UNSOLD
    },
    // Listed within the margin: ESI may have answered from its cache.
    Case {
        name: "listed at the expiry",
        listed: -64 * DAY,
        shown: "unknown",
        swept: Some("unknown"),
        ..UNSOLD
    },
    AUCTION,
    Case {
        name: "auction dropped from the feed",
        issued: -40 * DAY,
        expires: Some(-26 * DAY),
        listed: -11 * DAY,
        items_synced: Some(-39 * DAY),
        shown: "unknown",
        ..AUCTION
    },
    Case {
        name: "still running",
        issued: -2 * DAY,
        expires: Some(12 * DAY),
        listed: -1,
        items_synced: Some(-2 * DAY),
        archived: None,
        shown: "outstanding",
        swept: None,
        ..UNSOLD
    },
    Case {
        name: "no expiry known",
        expires: None,
        shown: "outstanding",
        swept: Some("unknown"),
        ..UNSOLD
    },
    // A final status from ESI stands, whatever the archive says.
    Case {
        name: "finished",
        raw_status: "finished",
        shown: "completed",
        swept: Some("unknown"),
        ..UNSOLD
    },
];

/// Seeds the cases under consecutive ids; returns the seller's session.
async fn seed(pool: &PgPool) -> String {
    let user_id: i64 =
        sqlx::query_scalar("insert into users (name) values ('Expiry Seller') returning id")
            .fetch_one(pool)
            .await
            .expect("seed user");
    sqlx::query("insert into characters (id, name, user_id) values ($1, 'Expiry Seller', $2)")
        .bind(SELLER)
        .bind(user_id)
        .execute(pool)
        .await
        .expect("seed character");
    sqlx::query("insert into regions (id, name) values ($1, 'The Forge') on conflict do nothing")
        .bind(REGION)
        .execute(pool)
        .await
        .expect("seed region");

    for (id, case) in (CONTRACT_BASE..).zip(&CASES) {
        sqlx::query(
            "insert into character_contracts
                 (id, issuer_id, type, availability, status, date_issued, date_expired,
                  updated_at, items_synced_at, abyssal_modules_count)
             values ($1, $2, $3, 'public', $4,
                     now() + make_interval(hours => $5), now() + make_interval(hours => $6),
                     now() + make_interval(hours => $7), now() + make_interval(hours => $8), 1)",
        )
        .bind(id)
        .bind(SELLER)
        .bind(case.contract_type)
        .bind(case.raw_status)
        .bind(case.issued)
        .bind(case.expires)
        .bind(case.listed)
        .bind(case.items_synced)
        .execute(pool)
        .await
        .expect("seed character contract");
        if let Some(status) = case.archived {
            sqlx::query(
                "insert into historic_contracts
                     (id, status, region_id, issuer_id, type, date_issued, date_expired,
                      abyssal_modules_count)
                 select id, $2, $3, issuer_id, type, date_issued, date_expired, 1
                 from character_contracts where id = $1",
            )
            .bind(id)
            .bind(status)
            .bind(REGION)
            .execute(pool)
            .await
            .expect("seed archived contract");
        }
    }

    create_session(pool, user_id, Some(SELLER))
        .await
        .expect("session")
}

#[tokio::test]
async fn the_page_resolves_expired_outstanding_contracts() {
    let (pool, _db) = crate::common::db::fresh().await;
    let session = seed(&pool).await;
    let app = mutamarket::server::test_router(pool.clone()).await;

    let response = crate::common::http::request(
        "GET",
        "/api/personal/contracts?date_start=2020-01-01&date_end=2100-01-01",
    )
    .session(Some(&session))
    .send(&app)
    .await;
    assert_eq!(response.status, StatusCode::OK);

    // Character contracts are the rows carrying an availability.
    let body = response.json();
    let shown: Vec<(i64, &str)> = body["contracts"]
        .as_array()
        .expect("contracts array")
        .iter()
        .filter(|contract| contract.get("is_private").is_some())
        .map(|contract| {
            (
                contract["id"].as_i64().expect("id"),
                contract["status"].as_str().expect("status"),
            )
        })
        .collect();
    assert_eq!(shown.len(), CASES.len());
    for ((id, case), shown) in (CONTRACT_BASE..).zip(&CASES).zip(shown) {
        assert_eq!(shown, (id, case.shown), "{}", case.name);
    }
}

#[tokio::test]
async fn the_sweep_fails_only_unknown_contracts_proven_unsold() {
    let (pool, _db) = crate::common::db::fresh().await;
    seed(&pool).await;

    assert_eq!(resolve_unsold(&pool).await.expect("sweep runs"), 2);

    for (id, case) in (CONTRACT_BASE..).zip(&CASES) {
        let status: Option<String> =
            sqlx::query_scalar("select status from historic_contracts where id = $1")
                .bind(id)
                .fetch_optional(&pool)
                .await
                .expect("read archive");
        assert_eq!(status.as_deref(), case.swept, "{}", case.name);
    }

    // Idempotent: the same data proves nothing new.
    assert_eq!(resolve_unsold(&pool).await.expect("sweep runs"), 0);
}
