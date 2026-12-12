//! Donation ingestion from the service character's wallet, ported from
//! the legacy `GetWalletJournalCommand` → `GetWalletJournalJob` →
//! `CreateDonationAction` chain: fetch the ESI wallet journal, keep the
//! incoming `player_donation` entries, record each once (keyed by the
//! journal entry id), and on first sight credit premium through the
//! ported `PremiumService` and queue the confirmation mail.
//!
//! The legacy wrapped creation in `DB::transaction`; each donation here
//! runs in its own Postgres transaction, so a crash can never leave a
//! recorded donation without its premium credit. Like legacy, only a
//! donation created by this run credits premium (`wasRecentlyCreated`),
//! so re-runs never double-credit.

use sqlx::PgPool;

use crate::auth::scopes;
use crate::auth::sso::SsoClient;
use crate::auth::tokens::{self, TokenError};
use crate::esi::{EsiClient, EsiError, EsiWalletJournalEntry};
use crate::notifications::format_isk;
use crate::premium::{self, PremiumCosts, PremiumUpdate};
use crate::promotions::{self, Promotion};

/// The wallet-journal ref type of incoming ISK gifts, the legacy
/// `TransactionType::PlayerDonation`.
pub const PLAYER_DONATION_REF_TYPE: &str = "player_donation";

/// Outbox kind of the confirmation mail.
pub const DONATION_RECEIVED_KIND: &str = "donation-received";

/// The legacy `DonationReceivedNotification::getSubject`.
pub const DONATION_RECEIVED_SUBJECT: &str = "Donation Received - Thank You!";

#[derive(Debug, Default, Clone, Copy)]
pub struct WalletSyncStats {
    /// Journal entries fetched across all pages.
    pub entries: usize,
    /// Incoming player donations among them.
    pub donations: usize,
    /// Donations recorded (and premium-credited) by this run.
    pub created: usize,
    /// Of those, how many the admin Discord channel was told about.
    pub alerted: usize,
}

#[derive(Debug)]
pub enum DonationSyncError {
    /// The service character holds no token with the wallet scope.
    NoToken,
    Token(TokenError),
    Esi(EsiError),
    Db(sqlx::Error),
    /// A player donation without a sender id would have crashed the
    /// legacy job on the not-null `character_id` column the same way.
    MissingSender(i64),
}

impl std::fmt::Display for DonationSyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DonationSyncError::NoToken => write!(f, "no token with the wallet scope"),
            DonationSyncError::Token(error) => write!(f, "token: {error}"),
            DonationSyncError::Esi(error) => write!(f, "wallet journal fetch failed: {error:?}"),
            DonationSyncError::Db(error) => write!(f, "database error: {error}"),
            DonationSyncError::MissingSender(journal_id) => {
                write!(f, "journal entry {journal_id} has no first_party_id")
            }
        }
    }
}

impl std::error::Error for DonationSyncError {}

impl From<TokenError> for DonationSyncError {
    fn from(error: TokenError) -> Self {
        DonationSyncError::Token(error)
    }
}

impl From<sqlx::Error> for DonationSyncError {
    fn from(error: sqlx::Error) -> Self {
        DonationSyncError::Db(error)
    }
}

/// The whole legacy job for one run: fetch every journal page as the
/// service character and feed the incoming donations through
/// [`create_donation`].
pub async fn sync_wallet_donations(
    pool: &PgPool,
    esi: &EsiClient,
    sso: &SsoClient,
    character_id: i64,
    alert_webhook: Option<&str>,
) -> Result<WalletSyncStats, DonationSyncError> {
    let costs = PremiumCosts::from_env();
    let token = tokens::valid_access_token(pool, sso, character_id, scopes::READ_WALLET)
        .await?
        .ok_or(DonationSyncError::NoToken)?;

    let mut entries: Vec<EsiWalletJournalEntry> = Vec::new();
    let mut page = 1;
    loop {
        let (mut batch, pages) = match esi
            .wallet_journal(&token.access_token, character_id, page)
            .await
        {
            Ok(result) => result,
            Err(error) => {
                // ESI rejecting the token deletes it, like the
                // legacy connector.
                if matches!(error, EsiError::Forbidden(_)) {
                    tokens::delete_token(pool, token.token_id).await?;
                }
                return Err(DonationSyncError::Esi(error));
            }
        };
        entries.append(&mut batch);
        if page >= pages {
            break;
        }
        page += 1;
    }

    let mut stats = WalletSyncStats {
        entries: entries.len(),
        ..Default::default()
    };
    // The legacy filter: incoming player donations only (a null amount
    // is not `> 0` in PHP either).
    let donations: Vec<&EsiWalletJournalEntry> = entries
        .iter()
        .filter(|entry| {
            entry.ref_type == PLAYER_DONATION_REF_TYPE
                && entry.amount.is_some_and(|amount| amount > 0.0)
        })
        .collect();
    stats.donations = donations.len();

    // Already-stored journal entries skip the per-entry firstOrCreate
    // transaction, so the minutely 30-day rescan costs one select in
    // steady state (like the mails pre-filter). A skipped entry is
    // exactly the existing-row early return of `create_donation`.
    let journal_ids: Vec<i64> = donations.iter().map(|entry| entry.id).collect();
    let known_ids: Vec<i64> =
        sqlx::query_scalar("select journal_id from donations where journal_id = any($1)")
            .bind(&journal_ids)
            .fetch_all(pool)
            .await?;

    for entry in donations {
        if known_ids.contains(&entry.id) {
            continue;
        }
        let Some(alert) = record_donation(pool, entry, costs).await? else {
            continue;
        };
        stats.created += 1;
        // The donation is recorded either way: a webhook that fails
        // costs the message, not the premium.
        if let Some(webhook) = alert_webhook {
            match post_donation_alert(webhook, &alert).await {
                Ok(()) => stats.alerted += 1,
                Err(error) => {
                    tracing::warn!(journal_id = entry.id, %error, "donation alert not posted");
                }
            }
        }
    }

    Ok(stats)
}

/// The legacy `CreateDonationAction`: character stubs, firstOrCreate by
/// journal id, and on first creation the premium credit, the
/// confirmation flag and the queued mail — atomically.
///
/// Returns whether the donation was created by this call.
pub async fn create_donation(
    pool: &PgPool,
    entry: &EsiWalletJournalEntry,
    costs: PremiumCosts,
) -> Result<bool, DonationSyncError> {
    Ok(record_donation(pool, entry, costs).await?.is_some())
}

/// [`create_donation`], answering a donation it created with what the
/// admin channel is told about it.
async fn record_donation(
    pool: &PgPool,
    entry: &EsiWalletJournalEntry,
    costs: PremiumCosts,
) -> Result<Option<DonationAlert>, DonationSyncError> {
    let donor_id = entry
        .first_party_id
        .ok_or(DonationSyncError::MissingSender(entry.id))?;
    let amount = entry.amount.unwrap_or(0.0);

    let mut tx = pool.begin().await?;

    // The legacy `Character::insertByIds([first, second])` stubs.
    let mut party_ids: Vec<i64> = [entry.first_party_id, entry.second_party_id]
        .into_iter()
        .flatten()
        .collect();
    party_ids.sort_unstable();
    party_ids.dedup();
    sqlx::query("insert into characters (id) select unnest($1::bigint[]) on conflict do nothing")
        .bind(&party_ids)
        .execute(tx.as_mut())
        .await?;

    // firstOrCreate by journal_id: an existing entry ends the story, and
    // only a row created right now credits premium (`wasRecentlyCreated`).
    let existing: Option<i64> =
        sqlx::query_scalar("select id from donations where journal_id = $1")
            .bind(entry.id)
            .fetch_optional(tx.as_mut())
            .await?;
    if existing.is_some() {
        tx.commit().await?;
        return Ok(None);
    }

    let donation_id: i64 = sqlx::query_scalar(
        "insert into donations (journal_id, character_id, amount, date)
         values ($1, $2, $3, $4::timestamptz) returning id",
    )
    .bind(entry.id)
    .bind(donor_id)
    .bind(amount)
    .bind(&entry.date)
    .fetch_one(tx.as_mut())
    .await?;

    // A promotion code in the reason spends the donation on whole days
    // for that module; what is left, or all of it when the code buys
    // nothing, is premium as usual.
    let promotion = match entry
        .reason
        .as_deref()
        .and_then(promotions::module_from_reason)
    {
        Some(module_id) => promotions::promote(tx.as_mut(), module_id, donation_id, amount).await?,
        None => None,
    };
    let premium_amount = amount - promotion.map_or(0.0, |promotion| promotion.cost);
    let premium = if promotion.is_none() || premium_amount > 0.0 {
        Some(premium::add_premium_to_character(tx.as_mut(), donor_id, premium_amount, costs).await?)
    } else {
        None
    };

    sqlx::query("update donations set confirmation_sent = true, updated_at = now() where id = $1")
        .bind(donation_id)
        .execute(tx.as_mut())
        .await?;

    // The legacy `$donation->character->user?->notify(...)`: only donors
    // with an account get the mail.
    let (donor_name, donor_user_id): (String, Option<i64>) =
        sqlx::query_as("select name, user_id from characters where id = $1")
            .bind(donor_id)
            .fetch_one(tx.as_mut())
            .await?;
    if let Some(user_id) = donor_user_id {
        let content = MailContent {
            premium: premium.as_ref().map(|(update, _)| update),
            ad_free: premium.as_ref().is_some_and(|(_, ad_free)| *ad_free),
            promotion,
        };
        let (subject, body) = donation_received_mail(&donor_name, amount, content, costs);
        crate::notifications::queue_on(
            tx.as_mut(),
            user_id,
            DONATION_RECEIVED_KIND,
            &subject,
            &body,
            serde_json::json!({
                "donation_id": donation_id,
                "journal_id": entry.id,
                "discord": donation_received_discord(
                    &donor_name,
                    amount,
                    content,
                    costs,
                    &crate::notifications::site_origin(),
                ),
            }),
        )
        .await?;
    }

    tx.commit().await?;
    Ok(Some(DonationAlert {
        donor_id,
        donor_name,
        amount,
        reason: entry.reason.clone(),
        date: entry.date.clone(),
        promotion,
        premium: premium.map(|(update, _)| update),
    }))
}

/// The alert embed's sidebar color (Tailwind green-500): good news,
/// next to the red of the missing-scopes alert.
const DONATION_ALERT_COLOR: u32 = 0x22C55E;

/// The most of a donation's reason the alert quotes, in characters:
/// what a Discord embed field holds.
const ALERT_REASON_MAX: usize = 1024;

/// Absolute origin for the alert's module link, like the admin-scope
/// alert's.
const SITE_ORIGIN: &str = "https://mutamarket.com";

/// What the admin Discord channel is told about a new donation.
#[derive(Debug, Clone)]
pub struct DonationAlert {
    pub donor_id: i64,
    /// Empty for a donor ESI has not named yet (a fresh stub).
    pub donor_name: String,
    pub amount: f64,
    pub reason: Option<String>,
    /// The journal entry's date, ISO 8601.
    pub date: String,
    pub promotion: Option<Promotion>,
    pub premium: Option<premium::PremiumUpdate>,
}

/// The webhook message for a donation: one embed and no `content`, so
/// it informs without pinging anyone, whatever the reason says.
pub fn donation_alert_body(alert: &DonationAlert) -> serde_json::Value {
    let donor = if alert.donor_name.is_empty() {
        format!("Character {}", alert.donor_id)
    } else {
        alert.donor_name.clone()
    };
    let mut fields = Vec::new();
    if let Some(reason) = alert
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
    {
        let reason: String = reason.chars().take(ALERT_REASON_MAX).collect();
        fields.push(serde_json::json!({ "name": "Reason", "value": reason }));
    }
    if let Some(promotion) = alert.promotion {
        let day_word = if promotion.days == 1 { "day" } else { "days" };
        fields.push(serde_json::json!({
            "name": "Promotion",
            "value": format!(
                "[Module {id}]({SITE_ORIGIN}/modules/{id}) for {} {day_word}, until {}",
                promotion.days,
                premium::format_ymd(promotion.until),
                id = promotion.module_id,
            ),
        }));
    }
    if let Some(update) = &alert.premium {
        let value = match update.paid_until {
            Some(paid_until) => {
                let month_word = if update.months_paid == 1 {
                    "month"
                } else {
                    "months"
                };
                format!(
                    "{} {month_word}, until {}",
                    update.months_paid,
                    premium::format_ymd(paid_until),
                )
            }
            None => format!("{} ISK on the balance", format_isk(update.rest_amount)),
        };
        fields.push(serde_json::json!({ "name": "Premium", "value": value }));
    }
    serde_json::json!({
        "embeds": [{
            "title": "Donation received",
            "description": format!("**{donor}** sent {} ISK", format_isk(alert.amount)),
            "color": DONATION_ALERT_COLOR,
            "fields": fields,
            "timestamp": alert.date,
        }],
        "allowed_mentions": { "parse": [] },
    })
}

async fn post_donation_alert(
    webhook_url: &str,
    alert: &DonationAlert,
) -> Result<(), reqwest::Error> {
    reqwest::Client::new()
        .post(webhook_url)
        .json(&donation_alert_body(alert))
        .send()
        .await?
        .error_for_status()?;
    Ok(())
}

/// Latest-donations floor: only gifts over 10M ISK make the recent
/// activity list (the legacy `getLatestDonations` where-amount).
pub const LATEST_MIN_AMOUNT: f64 = 10_000_000.0;

/// Rows in the latest-donations list.
pub const LATEST_LIMIT: i64 = 5;

/// Rows in the all-time and 14-day top-donor lists.
pub const TOP_DONORS_LIMIT: i64 = 10;

/// The rolling window of the recent top-donor list, in days.
pub const RECENT_WINDOW_DAYS: i32 = 14;

/// The base-query filter of the legacy shared `Donations` middleware:
/// admin donations are hidden, ownerless characters pass.
const NON_ADMIN_FILTER: &str = "(c.user_id is null
    or exists (select 1 from users u where u.id = c.user_id and not u.is_admin))";

/// The `{latest, highest, recent}` lists of the legacy shared
/// `donations` prop, serialized with the exact `DonationResource` key
/// sets (aggregated rows carry no `date` unless selected, like
/// `whenHas`). The legacy 300-second cache is deliberately not ported:
/// three small indexed queries per sidebar load are fine for Postgres.
pub async fn donation_lists(pool: &PgPool) -> sqlx::Result<serde_json::Value> {
    type LatestRow = (
        i64,
        f64,
        String,
        i64,
        i64,
        String,
        Option<String>,
        bool,
        Option<i64>,
    );
    let latest: Vec<LatestRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select d.id, d.amount, d.date::text,
                (select count(*) from donations d2 where d2.character_id = d.character_id),
                c.id, c.name, c.description,
                (c.premium_paid_until is not null and c.premium_paid_until > now()),
                c.corporation_id
         from donations d
         join characters c on c.id = d.character_id
         where d.amount > $1 and {NON_ADMIN_FILTER}
         order by d.date desc
         limit $2",
    )))
    .bind(LATEST_MIN_AMOUNT)
    .bind(LATEST_LIMIT)
    .fetch_all(pool)
    .await?;

    type TopRow = (
        i64,
        f64,
        Option<String>,
        i64,
        i64,
        String,
        Option<String>,
        bool,
        Option<i64>,
    );
    let highest: Vec<TopRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select max(d.id), sum(d.amount)::double precision, null::text, count(*),
                c.id, c.name, c.description,
                (c.premium_paid_until is not null and c.premium_paid_until > now()),
                c.corporation_id
         from donations d
         join characters c on c.id = d.character_id
         where {NON_ADMIN_FILTER}
         group by c.id
         order by sum(d.amount) desc
         limit $1",
    )))
    .bind(TOP_DONORS_LIMIT)
    .fetch_all(pool)
    .await?;
    let recent: Vec<TopRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select max(d.id), sum(d.amount)::double precision, max(d.date)::text, count(*),
                c.id, c.name, c.description,
                (c.premium_paid_until is not null and c.premium_paid_until > now()),
                c.corporation_id
         from donations d
         join characters c on c.id = d.character_id
         where {NON_ADMIN_FILTER} and d.date >= now() - make_interval(days => $2)
         group by c.id
         order by sum(d.amount) desc
         limit $1",
    )))
    .bind(TOP_DONORS_LIMIT)
    .bind(RECENT_WINDOW_DAYS)
    .fetch_all(pool)
    .await?;

    let character_json = |id: i64,
                          name: &str,
                          description: &Option<String>,
                          has_premium: bool,
                          corporation_id: Option<i64>| {
        serde_json::json!({
            "id": id,
            "slug": crate::modules::view::module_slug(name, id),
            "name": name,
            "description": description,
            "has_premium": has_premium,
            "corporation_id": corporation_id,
        })
    };

    let latest: Vec<serde_json::Value> = latest
        .iter()
        .map(
            |(id, amount, date, count, cid, name, description, premium, corporation)| {
                serde_json::json!({
                    "id": id,
                    "amount": amount,
                    "date": date,
                    "character": character_json(*cid, name, description, *premium, *corporation),
                    "donation_count": count,
                })
            },
        )
        .collect();
    let top_json = |rows: &[TopRow]| -> Vec<serde_json::Value> {
        rows.iter()
            .map(|(id, amount, date, count, cid, name, description, premium, corporation)| {
                let mut entry = serde_json::json!({
                    "id": id,
                    "amount": amount,
                    "character": character_json(*cid, name, description, *premium, *corporation),
                    "donation_count": count,
                });
                // The recent list selects MAX(date); the all-time list
                // does not, so `whenHas` drops the key there.
                if let Some(date) = date {
                    entry["date"] = serde_json::json!(date);
                }
                entry
            })
            .collect()
    };

    Ok(serde_json::json!({
        "latest": latest,
        "highest": top_json(&highest),
        "recent": top_json(&recent),
    }))
}

/// One donation in an account's own history, as the settings page
/// lists it.
#[derive(Debug, sqlx::FromRow)]
pub struct AccountDonation {
    pub id: i64,
    pub amount: f64,
    pub date: String,
    pub character_id: i64,
    pub character_name: String,
}

/// Every donation sent by a character that now belongs to the account,
/// newest first. A rewrite addition (legacy only confirmed by mail).
/// Ownership is the character's current account, so donations made
/// before the character was added count too.
pub async fn account_donations(pool: &PgPool, user_id: i64) -> sqlx::Result<Vec<AccountDonation>> {
    sqlx::query_as(
        "select d.id, d.amount,
                to_char(d.date at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as date,
                c.id as character_id, c.name as character_name
         from donations d
         join characters c on c.id = d.character_id
         where c.user_id = $1
         order by d.date desc, d.id desc",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await
}

/// What a donation bought, for the confirmation mail.
#[derive(Debug, Clone, Copy)]
pub struct MailContent<'a> {
    /// The premium credit, absent when a promotion took the whole
    /// donation.
    pub premium: Option<&'a PremiumUpdate>,
    /// Whether the donor is on the ad-free plan.
    pub ad_free: bool,
    pub promotion: Option<Promotion>,
}

/// The `mails/donation_received` blade template, reworded to read
/// warmer than legacy's: the thanks, then what the ISK did (see
/// [`donation_summary`]).
pub fn donation_received_mail(
    character_name: &str,
    amount: f64,
    content: MailContent<'_>,
    costs: PremiumCosts,
) -> (String, String) {
    let body = format!(
        "Hello {character_name},\n\n\
         Thank you for your donation of {} ISK, it means a lot to us!\n\n\
         {}\n\n\
         Fly safe!\n\
         The MutaMarket team",
        format_isk(amount),
        donation_summary(amount, content, costs),
    );
    (DONATION_RECEIVED_SUBJECT.to_owned(), body)
}

/// The confirmation as a Discord DM: the thanks as the content line and
/// what the ISK did in the embed, which links the promoted module or
/// else the premium page.
pub fn donation_received_discord(
    character_name: &str,
    amount: f64,
    content: MailContent<'_>,
    costs: PremiumCosts,
    origin: &str,
) -> serde_json::Value {
    let url = match content.promotion {
        Some(promotion) => format!("{origin}/modules/{}", promotion.module_id),
        None => format!("{origin}/premium"),
    };
    serde_json::json!({
        "content": format!(
            "Hey {character_name}, thank you for your donation of {} ISK, it means a lot to us!",
            format_isk(amount),
        ),
        "embed": {
            "title": "Donation received",
            "description": donation_summary(amount, content, costs),
            "url": url,
            "color": crate::notifications::DISCORD_EMBED_COLOR,
        }
    })
}

/// What a donation did, the part mail and Discord share: a bought
/// promotion first, then the premium it extended or the balance it was
/// saved to. The plan list quotes the donor's plan, so an ad-free
/// character sees the ad-free prices.
fn donation_summary(amount: f64, content: MailContent<'_>, costs: PremiumCosts) -> String {
    let ad_free = content.ad_free;
    let plans = if ad_free {
        "ad-free premium plans"
    } else {
        "premium plans"
    };
    let costs = costs.for_plan(ad_free);
    let premium_text = content.premium.map(|update| match update.paid_until {
        // The extended branch (`didExtendPremium`).
        Some(paid_until) => {
            let months = update.months_paid;
            let month_word = if months == 1 { "month" } else { "months" };
            let mut text = format!(
                "Your premium is extended by {months} {month_word} and now runs until {}. \
                 Enjoy!",
                premium::format_ymd(paid_until),
            );
            if update.rest_amount > 0.0 {
                text.push_str(&format!(
                    "\n\nThe {} ISK left over stay on your account and count toward your \
                     next month.",
                    format_isk(update.rest_amount),
                ));
            }
            text
        }
        None => format!(
            "That is not a full month of premium yet, so it went to your account balance, \
             which is now {} ISK. Another {} ISK and your next month starts.\n\n\
             Our {plans}:\n\
             - Monthly: {} ISK\n\
             - Yearly: {} ISK (save 2 months!)",
            format_isk(update.rest_amount),
            format_isk(update.amount_needed_for_next_month),
            format_isk(costs.monthly),
            format_isk(costs.yearly),
        ),
    });
    let promotion_text = content.promotion.map(|promotion| {
        let day_word = if promotion.days == 1 { "day" } else { "days" };
        let mut text = format!(
            "Your donation promotes module {} for {} {day_word}, until {}. \
             It leads the module browser wherever it matches the search.",
            promotion.module_id,
            promotion.days,
            premium::format_ymd(promotion.until),
        );
        if content.premium.is_some() {
            text.push_str(&format!(
                " The {} ISK above its price went to premium.",
                format_isk(amount - promotion.cost),
            ));
        }
        text
    });
    [promotion_text, premium_text]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::premium::{DEFAULT_MONTHLY_COST, DEFAULT_YEARLY_COST};

    const COSTS: PremiumCosts = PremiumCosts {
        monthly: DEFAULT_MONTHLY_COST,
        yearly: DEFAULT_YEARLY_COST,
    };

    #[test]
    fn a_promoting_donation_is_announced_with_its_module() {
        // 2026-12-01 and 2026-12-03, in epoch seconds.
        const DEC_1: i64 = 1_796_083_200;
        let body = donation_alert_body(&DonationAlert {
            donor_id: 90_000_001,
            donor_name: "Seller".to_owned(),
            amount: 60_000_000.0,
            reason: Some("promote 1047593018621".to_owned()),
            date: "2026-12-01T10:00:00Z".to_owned(),
            promotion: Some(Promotion {
                module_id: 1_047_593_018_621,
                days: 2,
                cost: 50_000_000.0,
                until: DEC_1 + 2 * 86_400,
            }),
            premium: Some(PremiumUpdate {
                months_paid: 0,
                rest_amount: 10_000_000.0,
                amount_needed_for_next_month: 90_000_000.0,
                paid_until: None,
            }),
        });
        assert_eq!(
            body,
            serde_json::json!({
                "embeds": [{
                    "title": "Donation received",
                    "description": "**Seller** sent 60,000,000 ISK",
                    "color": 2_278_750,
                    "fields": [
                        { "name": "Reason", "value": "promote 1047593018621" },
                        {
                            "name": "Promotion",
                            "value": "[Module 1047593018621](https://mutamarket.com/modules/1047593018621) for 2 days, until 2026-12-03",
                        },
                        { "name": "Premium", "value": "10,000,000 ISK on the balance" },
                    ],
                    "timestamp": "2026-12-01T10:00:00Z",
                }],
                "allowed_mentions": { "parse": [] },
            })
        );

        // A promotion that used the donation up says nothing of premium,
        // and a reason of blanks is no reason.
        let body = donation_alert_body(&DonationAlert {
            donor_id: 90_000_001,
            donor_name: "Seller".to_owned(),
            amount: 25_000_000.0,
            reason: Some("  ".to_owned()),
            date: "2026-12-01T10:00:00Z".to_owned(),
            promotion: Some(Promotion {
                module_id: 7,
                days: 1,
                cost: 25_000_000.0,
                until: DEC_1,
            }),
            premium: None,
        });
        assert_eq!(
            body["embeds"][0]["fields"],
            serde_json::json!([{
                "name": "Promotion",
                "value": "[Module 7](https://mutamarket.com/modules/7) for 1 day, until 2026-12-01",
            }])
        );
    }

    fn plain(update: &PremiumUpdate, ad_free: bool) -> MailContent<'_> {
        MailContent {
            premium: Some(update),
            ad_free,
            promotion: None,
        }
    }

    /// Three days for module 42, ending 2026-09-28 00:00:00 UTC.
    const PROMOTION: Promotion = Promotion {
        module_id: 42,
        days: 3,
        cost: 75_000_000.0,
        until: 1_790_553_600,
    };

    #[test]
    fn a_promotion_paid_exactly_gets_only_its_paragraph() {
        let content = MailContent {
            premium: None,
            ad_free: false,
            promotion: Some(PROMOTION),
        };
        let (_, body) = donation_received_mail("Donor", 75_000_000.0, content, COSTS);
        assert_eq!(
            body,
            "Hello Donor,\n\n\
             Thank you for your donation of 75,000,000 ISK, it means a lot to us!\n\n\
             Your donation promotes module 42 for 3 days, until 2026-09-28. \
             It leads the module browser wherever it matches the search.\n\n\
             Fly safe!\n\
             The MutaMarket team",
        );
    }

    #[test]
    fn the_rest_of_a_promotion_reads_as_premium() {
        let update = PremiumUpdate {
            months_paid: 0,
            rest_amount: 10_000_000.0,
            amount_needed_for_next_month: 90_000_000.0,
            paid_until: None,
        };
        let content = MailContent {
            premium: Some(&update),
            ad_free: false,
            promotion: Some(Promotion {
                days: 1,
                cost: 25_000_000.0,
                ..PROMOTION
            }),
        };
        let (_, body) = donation_received_mail("Donor", 35_000_000.0, content, COSTS);
        assert!(
            body.contains(
                "Your donation promotes module 42 for 1 day, until 2026-09-28. \
                 It leads the module browser wherever it matches the search. \
                 The 10,000,000 ISK above its price went to premium.\n\n"
            ),
            "body: {body}"
        );
    }

    #[test]
    fn the_extended_mail_reports_months_and_held_rest() {
        let update = PremiumUpdate {
            months_paid: 1,
            rest_amount: 50_000_000.0,
            amount_needed_for_next_month: 0.0,
            // 2026-09-28 00:00:00 UTC.
            paid_until: Some(1_790_553_600),
        };
        let (subject, body) =
            donation_received_mail("Donor", 150_000_000.0, plain(&update, false), COSTS);
        assert_eq!(subject, "Donation Received - Thank You!");
        assert_eq!(
            body,
            "Hello Donor,\n\n\
             Thank you for your donation of 150,000,000 ISK, it means a lot to us!\n\n\
             Your premium is extended by 1 month and now runs until 2026-09-28. Enjoy!\n\n\
             The 50,000,000 ISK left over stay on your account and count toward your next \
             month.\n\n\
             Fly safe!\n\
             The MutaMarket team",
        );
    }

    #[test]
    fn the_saved_up_mail_lists_the_plans_and_missing_amount() {
        let update = PremiumUpdate {
            months_paid: 0,
            rest_amount: 40_000_000.0,
            amount_needed_for_next_month: 60_000_000.0,
            paid_until: None,
        };
        let (_, body) = donation_received_mail("Donor", 40_000_000.0, plain(&update, false), COSTS);
        assert_eq!(
            body,
            "Hello Donor,\n\n\
             Thank you for your donation of 40,000,000 ISK, it means a lot to us!\n\n\
             That is not a full month of premium yet, so it went to your account balance, \
             which is now 40,000,000 ISK. Another 60,000,000 ISK and your next month \
             starts.\n\n\
             Our premium plans:\n\
             - Monthly: 100,000,000 ISK\n\
             - Yearly: 1,000,000,000 ISK (save 2 months!)\n\n\
             Fly safe!\n\
             The MutaMarket team",
        );
    }

    #[test]
    fn an_ad_free_donor_is_quoted_the_ad_free_prices() {
        let update = PremiumUpdate {
            months_paid: 0,
            rest_amount: 40_000_000.0,
            amount_needed_for_next_month: 260_000_000.0,
            paid_until: None,
        };
        let (_, body) = donation_received_mail("Donor", 40_000_000.0, plain(&update, true), COSTS);
        assert_eq!(
            body,
            "Hello Donor,\n\n\
             Thank you for your donation of 40,000,000 ISK, it means a lot to us!\n\n\
             That is not a full month of premium yet, so it went to your account balance, \
             which is now 40,000,000 ISK. Another 260,000,000 ISK and your next month \
             starts.\n\n\
             Our ad-free premium plans:\n\
             - Monthly: 300,000,000 ISK\n\
             - Yearly: 3,000,000,000 ISK (save 2 months!)\n\n\
             Fly safe!\n\
             The MutaMarket team",
        );
    }

    #[test]
    fn the_discord_message_thanks_and_links_what_the_isk_did() {
        const ORIGIN: &str = "https://mutamarket.test";
        let update = PremiumUpdate {
            months_paid: 1,
            rest_amount: 0.0,
            amount_needed_for_next_month: 0.0,
            paid_until: Some(1_790_553_600),
        };
        assert_eq!(
            donation_received_discord("Donor", 100_000_000.0, plain(&update, false), COSTS, ORIGIN),
            serde_json::json!({
                "content": "Hey Donor, thank you for your donation of 100,000,000 ISK, it means \
                    a lot to us!",
                "embed": {
                    "title": "Donation received",
                    "description": "Your premium is extended by 1 month and now runs until \
                        2026-09-28. Enjoy!",
                    "url": "https://mutamarket.test/premium",
                    "color": 0x00F9_7316,
                }
            }),
        );

        let promoting = MailContent {
            premium: None,
            ad_free: false,
            promotion: Some(PROMOTION),
        };
        assert_eq!(
            donation_received_discord("Donor", 75_000_000.0, promoting, COSTS, ORIGIN)["embed"],
            serde_json::json!({
                "title": "Donation received",
                "description": "Your donation promotes module 42 for 3 days, until 2026-09-28. \
                    It leads the module browser wherever it matches the search.",
                "url": "https://mutamarket.test/modules/42",
                "color": 0x00F9_7316,
            }),
        );
    }

    #[test]
    fn plural_months_read_naturally() {
        let update = PremiumUpdate {
            months_paid: 12,
            rest_amount: 0.0,
            amount_needed_for_next_month: 0.0,
            paid_until: Some(1_790_553_600),
        };
        let (_, body) =
            donation_received_mail("Donor", 1_000_000_000.0, plain(&update, false), COSTS);
        assert!(body.contains("by 12 months and now runs until 2026-09-28."));
        assert!(
            !body.contains("left over"),
            "no rest line when nothing is held"
        );
    }
}
