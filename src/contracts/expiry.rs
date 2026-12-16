//! What became of a character contract ESI still calls `outstanding`
//! after its expiry. ESI never reports the expiry: an unsold contract
//! stays `outstanding` until the feed drops it, about thirty days after
//! it was issued, so the last status we stored never turns final. The
//! legacy showed these as outstanding forever; resolving them is a
//! deliberate divergence.
//!
//! The raw status stays stored as ESI sent it. A later sync that does
//! bring a final status therefore still wins.

use std::sync::LazyLock;

use sqlx::PgPool;

/// How long past its expiry a contract must still be listed as
/// outstanding to count as unsold. Covers ESI serving a cached answer
/// from before a last-minute acceptance.
const EXPIRY_MARGIN: &str = "interval '1 hour'";

/// How long after issue ESI keeps a contract in the character feed.
/// Production rows stop being refreshed 29.8 days after issue.
const ESI_RETENTION: &str = "interval '30 days'";

/// Whether the `character_contracts` row `cc` is an item exchange ESI
/// listed as outstanding after it expired, which proves it unsold: of
/// 456'052 finished exchanges in production (2026-12-16) none completed
/// after its expiry. Auctions are excluded, theirs always complete after
/// expiry, when the winner claims.
///
/// `updated_at` is when ESI last listed the contract, except right after
/// the one-time item fetch, which writes the same instant to both columns
/// and says nothing about the status.
static PROVEN_UNSOLD: LazyLock<String> = LazyLock::new(|| {
    format!(
        "(cc.type = 'item_exchange'
          and cc.status = 'outstanding'
          and cc.updated_at > cc.date_expired + {EXPIRY_MARGIN}
          and (cc.items_synced_at is null or cc.updated_at > cc.items_synced_at))"
    )
});

/// The raw status to show for the `character_contracts` row `cc`, given
/// its left-joined archive row `hc`. Only an expired `outstanding` is
/// touched: proven unsold reads `failed`, a type that can still complete
/// after expiry stays outstanding while ESI lists it, and for the rest
/// the archive knows best, or nobody does.
pub static CURRENT_STATUS: LazyLock<String> = LazyLock::new(|| {
    let proven_unsold = &*PROVEN_UNSOLD;
    format!(
        "case
             when cc.status <> 'outstanding'
                  or cc.date_expired is null
                  or cc.date_expired > now() then cc.status
             when {proven_unsold} then 'failed'
             when cc.type <> 'item_exchange'
                  and cc.date_issued > now() - {ESI_RETENTION} then cc.status
             else coalesce(hc.status, 'unknown')
         end"
    )
});

/// Flips archived contracts from `unknown` to `failed` where the issuer's
/// own feed proves them unsold, and returns how many. Every other status
/// is left alone, like in the relist inference.
///
/// A sweep rather than a step of the character sync: the sync may see
/// the expired contract before the region sweep has archived it.
pub async fn resolve_unsold(pool: &PgPool) -> sqlx::Result<u64> {
    let proven_unsold = &*PROVEN_UNSOLD;
    let result = sqlx::query(sqlx::AssertSqlSafe(format!(
        "update historic_contracts hc
         set status = 'failed', updated_at = now()
         from character_contracts cc
         where cc.id = hc.id and hc.status = 'unknown' and {proven_unsold}"
    )))
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}
