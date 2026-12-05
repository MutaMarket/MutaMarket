//! The fitting simulator on the suites' SDE fixture
//! (`tests/fixtures/fitting/sde`, see `trim_sde.py` beside it): loaded
//! once per test binary and shared, like the reference data.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use axum::Router;
use mutamarket::fitting::{Handle, Simulator};
use sqlx::PgPool;

/// Where the fixture's SDE files are.
pub fn sde_dir() -> PathBuf {
    PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/fitting/sde"
    ))
}

/// The simulator on the fixture. Without a cache directory, so a run
/// leaves nothing behind.
pub fn simulator() -> Arc<Simulator> {
    static SIMULATOR: OnceLock<Arc<Simulator>> = OnceLock::new();
    Arc::clone(SIMULATOR.get_or_init(|| {
        Arc::new(Simulator::load(&sde_dir(), None).expect("the fixture SDE loads"))
    }))
}

/// Where no ESI answers: the discard port. The solver then has no
/// prices beyond the database's.
const NO_ESI: &str = "http://127.0.0.1:9";

/// The real router on the test's database, with the fixture simulator
/// and no ESI.
pub async fn router(pool: PgPool) -> Router {
    router_on(pool, NO_ESI).await
}

/// The session of a pilot with premium, which the simulator's endpoints
/// ask for; [`router`] seeds it.
pub const PREMIUM_SESSION: &str = "fitting-premium-session";

/// The premium pilot's character.
const PREMIUM_PILOT: i64 = 2_117_000_009;

async fn seed_premium(pool: &PgPool) {
    let user: i64 =
        sqlx::query_scalar("insert into users (name) values ('Premium Pilot') returning id")
            .fetch_one(pool)
            .await
            .expect("seed premium user");
    sqlx::query(
        "insert into characters (id, name, user_id, premium_paid_until)
         values ($1, 'Premium Pilot', $2, now() + interval '30 days')",
    )
    .bind(PREMIUM_PILOT)
    .bind(user)
    .execute(pool)
    .await
    .expect("seed premium pilot");
    sqlx::query(
        "insert into sessions (token, user_id, active_character_id, expires_at)
         values ($1, $2, $3, now() + interval '1 day')",
    )
    // Sessions are stored by their token's hash.
    .bind(mutamarket::auth::session::token_hash(PREMIUM_SESSION))
    .bind(user)
    .bind(PREMIUM_PILOT)
    .execute(pool)
    .await
    .expect("seed premium session");
}

/// [`router`] with the ESI at `esi_url`, a mock server of the test's.
pub async fn router_on(pool: PgPool, esi_url: &str) -> Router {
    seed_premium(&pool).await;
    mutamarket::server::test_router_with(
        pool,
        mutamarket::esi::EsiClient::new(esi_url),
        Handle::loaded(simulator()),
    )
    .await
}
