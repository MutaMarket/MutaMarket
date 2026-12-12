//! The premium payment math, ported from the legacy
//! `App\Services\PremiumService`: a donation amount (plus the
//! character's carried-over payment rest) buys whole months, yearly
//! blocks first at a discount, and the paid-until date extends from the
//! current expiry — or restarts from now when it already lapsed.
//!
//! The month arithmetic mirrors PHP's `DateTime::modify('+n months')`
//! (Carbon `addMonths`), which *overflows* a too-long day into the next
//! month (Jan 31 + 1 month = Mar 3) instead of clamping like Postgres
//! `+ interval '1 month'` — hence the pure civil-date math here.

use sqlx::{PgConnection, PgPool};

use crate::notifications::format_isk;

/// One month of premium: the legacy `app.premium_cost` default
/// (100M ISK), env-overridable via `APP_PREMIUM_COST` like legacy.
pub const DEFAULT_MONTHLY_COST: f64 = 100_000_000.0;

/// Twelve months at a discount (two months free): the legacy
/// `app.premium_yearly_cost` default (1B ISK), env-overridable via
/// `APP_PREMIUM_YEARLY_COST`.
pub const DEFAULT_YEARLY_COST: f64 = 1_000_000_000.0;

/// The service character donations are sent to in-game, the legacy
/// `app.premium_character` config default.
pub const PREMIUM_CHARACTER_NAME: &str = "MutaMate";

/// The legacy `app.premium_character`: env-overridable via
/// `APP_PREMIUM_CHARACTER` like legacy, with the "MutaMate" default.
pub fn premium_character_name() -> String {
    std::env::var("APP_PREMIUM_CHARACTER").unwrap_or_else(|_| PREMIUM_CHARACTER_NAME.to_owned())
}

/// Months bought by one yearly block.
pub const MONTHS_PER_YEAR: i32 = 12;

/// How much more ad-free premium costs than plain premium, on both price
/// points: a month is 300M and a year 3B ISK at the defaults. It is also
/// the rate a plan switch converts the remaining time at, so switching
/// never gains or loses ISK value.
pub const AD_FREE_COST_FACTOR: f64 = 3.0;

/// How long an account stays ad-free before it may switch back to plain
/// premium. Without it, switching on for a visit and off again would make
/// ad-free nearly free (premium runs around the clock, ads only matter
/// while someone is on the site); a month is the smallest purchase, so
/// the shortest ad-free stretch costs what buying one would.
pub const AD_FREE_MIN_DAYS: i32 = 30;

/// The two price points, the legacy `app.premium_cost` /
/// `app.premium_yearly_cost` config pair.
#[derive(Debug, Clone, Copy)]
pub struct PremiumCosts {
    pub monthly: f64,
    pub yearly: f64,
}

impl PremiumCosts {
    /// The legacy env overrides (`APP_PREMIUM_COST`,
    /// `APP_PREMIUM_YEARLY_COST`) with the config defaults.
    pub fn from_env() -> Self {
        let read = |name: &str, default: f64| {
            std::env::var(name)
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(default)
        };
        Self {
            monthly: read("APP_PREMIUM_COST", DEFAULT_MONTHLY_COST),
            yearly: read("APP_PREMIUM_YEARLY_COST", DEFAULT_YEARLY_COST),
        }
    }

    /// The price points of a character's plan: plain, or ad-free at
    /// [`AD_FREE_COST_FACTOR`] times both.
    pub fn for_plan(self, ad_free: bool) -> Self {
        let factor = plan_factor(ad_free);
        Self {
            monthly: self.monthly * factor,
            yearly: self.yearly * factor,
        }
    }
}

/// The cost factor of a plan relative to plain premium.
pub fn plan_factor(ad_free: bool) -> f64 {
    if ad_free { AD_FREE_COST_FACTOR } else { 1.0 }
}

/// The legacy `PremiumPaymentResult`, plus the refreshed paid-until the
/// confirmation mail prints (`Some` exactly when months were bought).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PremiumUpdate {
    pub months_paid: i32,
    pub rest_amount: f64,
    /// Zero once a month was bought, otherwise the top-up still missing
    /// (legacy quirk: the carried rest counts toward it, so a paid rest
    /// makes this smaller than `monthly - amount`).
    pub amount_needed_for_next_month: f64,
    /// The new `premium_paid_until` (unix seconds) when months were
    /// bought; `None` leaves the stored value untouched.
    pub paid_until: Option<i64>,
}

/// The whole payment application, pure: the legacy
/// `PremiumService::addPremiumToCharacter` body without the model write.
pub fn apply_payment(
    costs: PremiumCosts,
    paid_until: Option<i64>,
    payment_rest: f64,
    amount: f64,
    now: i64,
) -> PremiumUpdate {
    let total_available = amount + payment_rest;
    let months_paid = months_paid(costs, total_available);
    let rest_amount = rest_amount(costs, total_available, months_paid);
    let amount_needed_for_next_month = if months_paid > 0 {
        0.0
    } else {
        costs.monthly - total_available
    };

    let paid_until = (months_paid > 0).then(|| {
        // Legacy: extend a live subscription from its expiry, restart a
        // lapsed (or absent) one from now.
        let base = match paid_until {
            Some(until) if until >= now => until,
            _ => now,
        };
        add_months_php(base, months_paid)
    });

    PremiumUpdate {
        months_paid,
        rest_amount,
        amount_needed_for_next_month,
        paid_until,
    }
}

/// How many months the amount covers, yearly blocks first — the legacy
/// `calculateMonthsPaid` loop.
fn months_paid(costs: PremiumCosts, mut total: f64) -> i32 {
    let mut months = 0;
    while total >= costs.monthly {
        if total >= costs.yearly {
            months += MONTHS_PER_YEAR;
            total -= costs.yearly;
        } else {
            let from_remainder = (total / costs.monthly).floor() as i32;
            months += from_remainder;
            total -= f64::from(from_remainder) * costs.monthly;
        }
    }
    months
}

/// What is left after yearly and monthly pricing — the legacy
/// `calculateRestAmount`, recomputed from the full total.
fn rest_amount(costs: PremiumCosts, mut total: f64, months_paid: i32) -> f64 {
    let mut yearly_blocks = 0;
    while total >= costs.yearly {
        yearly_blocks += 1;
        total -= costs.yearly;
    }
    let remaining_months = months_paid - yearly_blocks * MONTHS_PER_YEAR;
    total -= f64::from(remaining_months) * costs.monthly;
    total.max(0.0)
}

/// Applies a payment to the character row: the legacy service's model
/// write (`premium_paid_until` only moves when months were bought;
/// `premium_paid_total` counts the raw amount, not the rest). Months are
/// priced by the plan of the character's account; the returned flag says
/// whether that was ad-free (an ownerless character pays plain prices). Takes a connection so donation creation can run it
/// inside its transaction.
pub async fn add_premium_to_character(
    conn: &mut PgConnection,
    character_id: i64,
    amount: f64,
    costs: PremiumCosts,
) -> sqlx::Result<(PremiumUpdate, bool)> {
    let (paid_until, payment_rest, ad_free): (Option<i64>, f64, bool) = sqlx::query_as(
        "select extract(epoch from c.premium_paid_until)::bigint, c.premium_payment_rest,
                coalesce(u.premium_ad_free, false)
         from characters c left join users u on u.id = c.user_id
         where c.id = $1",
    )
    .bind(character_id)
    .fetch_one(&mut *conn)
    .await?;

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|now| now.as_secs() as i64)
        .unwrap_or(0);
    let update = apply_payment(
        costs.for_plan(ad_free),
        paid_until,
        payment_rest,
        amount,
        now,
    );

    sqlx::query(
        "update characters
         set premium_paid_until = coalesce(to_timestamp($2), premium_paid_until),
             premium_payment_rest = $3,
             premium_paid_total = premium_paid_total + $4,
             updated_at = now()
         where id = $1",
    )
    .bind(character_id)
    .bind(update.paid_until.map(|until| until as f64))
    .bind(update.rest_amount)
    .bind(amount)
    .execute(&mut *conn)
    .await?;

    Ok((update, ad_free))
}

/// `Y-m-d` of a unix timestamp, the confirmation mail's date format.
pub fn format_ymd(unix: i64) -> String {
    let (year, month, day) = civil_from_days(unix.div_euclid(SECONDS_PER_DAY));
    format!("{year:04}-{month:02}-{day:02}")
}

/// Outbox kind of the expiry notice.
pub const PREMIUM_EXPIRED_KIND: &str = "premium-expired";

/// The legacy `PremiumExpired::getSubject`.
pub const PREMIUM_EXPIRED_SUBJECT: &str = "Your premium subscription has expired";

/// Whether the account may use premium features: the legacy
/// PremiumMiddleware rule, admins pass and otherwise any of the
/// account's characters must hold active premium.
pub async fn user_has_premium(pool: &PgPool, user_id: i64) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "select is_admin or exists (select 1 from characters
                                    where user_id = users.id and premium_paid_until > now())
         from users where id = $1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map(|allowed| allowed.unwrap_or(false))
}

/// The legacy `RemoveExpiredPremiumCommand`: clear every lapsed
/// `premium_paid_until` and queue the expiry notice — but, faithfully,
/// only for characters that belong to a user; an ownerless character
/// keeps its expired timestamp (`whereHas('user')`). Legacy only
/// notified in production; here the outbox's delivery mode covers the
/// environment split, so the notice is always queued. Returns how many
/// characters expired.
pub async fn remove_expired_premium(pool: &PgPool, costs: PremiumCosts) -> sqlx::Result<i64> {
    let expired: Vec<(i64, String, i64, bool)> = sqlx::query_as(
        "select c.id, c.name, c.user_id, u.premium_ad_free from characters c
         join users u on u.id = c.user_id
         where c.premium_paid_until is not null and c.premium_paid_until < now()
         order by c.id",
    )
    .fetch_all(pool)
    .await?;

    let origin = crate::notifications::site_origin();
    let receiver = premium_character_name();
    for (character_id, name, user_id, ad_free) in &expired {
        // One transaction per character: once the timestamp is cleared
        // the sweep predicate no longer matches, so a notice queued
        // outside the transaction could be lost forever on a partial
        // failure (the pattern donations::create_donation set).
        let mut tx = pool.begin().await?;
        sqlx::query(
            "update characters set premium_paid_until = null, updated_at = now() where id = $1",
        )
        .bind(character_id)
        .execute(tx.as_mut())
        .await?;

        let (subject, body) = premium_expired_mail(name, costs, *ad_free, &origin);
        crate::notifications::queue_on(
            tx.as_mut(),
            *user_id,
            PREMIUM_EXPIRED_KIND,
            &subject,
            &body,
            serde_json::json!({
                "character_id": character_id,
                "discord": premium_expired_discord(name, costs, *ad_free, &origin, &receiver),
            }),
        )
        .await?;
        tx.commit().await?;
    }

    Ok(expired.len() as i64)
}

/// The `notifications/premium_expired` blade template, in its in-game
/// variant (the mail is sent by the service character, hence
/// "this character"). Beyond legacy it quotes the prices of the
/// account's plan and, on the plain plan, points at ad-free. Legacy also
/// promised that every feature keeps working, which stopped being true
/// once premium gated features; the mail names what is switched off.
pub fn premium_expired_mail(
    character_name: &str,
    costs: PremiumCosts,
    ad_free: bool,
    origin: &str,
) -> (String, String) {
    let body = format!(
        "Hello {character_name},\n\n\
         We just wanted to let you know that your premium account has expired. Premium \
         features like historic sales, similar sold modules and search alerts are switched \
         off for now, the rest of the site works as before.\n\n\
         {}\n\n\
         Thank you for supporting us!\n\
         The MutaMarket team",
        renewal_text(costs, ad_free, origin, "this character"),
    );
    (PREMIUM_EXPIRED_SUBJECT.to_owned(), body)
}

/// The expiry notice as a Discord DM: the legacy Discord variant of the
/// template named the service character ("MutaMate") instead of "this
/// character", since the bot is not the one receiving the ISK. The
/// content line is the mail's greeting and thanks in one breath, the
/// embed carries the renewal offer and links the premium page.
pub fn premium_expired_discord(
    character_name: &str,
    costs: PremiumCosts,
    ad_free: bool,
    origin: &str,
    receiver: &str,
) -> serde_json::Value {
    serde_json::json!({
        "content": format!(
            "Hey {character_name}, your MutaMarket premium just ran out. Thank you for \
             supporting us! Premium features like historic sales, similar sold modules and \
             search alerts are switched off for now. Getting them back is one ISK transfer \
             away:"
        ),
        "embed": {
            "title": "Renew your premium",
            "description": renewal_text(costs, ad_free, origin, receiver),
            "url": format!("{origin}/premium"),
            "color": crate::notifications::DISCORD_EMBED_COLOR,
        }
    })
}

/// The renewal call to action both channels share: what to send to
/// `receiver` for a month or a year on the account's plan. An account on
/// the plain plan also learns what ad-free costs and where to switch
/// (the plan has to be set before the ISK arrives, it prices the
/// donation); an ad-free account is quoted the ad-free prices already.
fn renewal_text(costs: PremiumCosts, ad_free: bool, origin: &str, receiver: &str) -> String {
    let plan = costs.for_plan(ad_free);
    let account = if ad_free {
        "ad-free premium account"
    } else {
        "premium account"
    };
    let mut text = format!(
        "If you want to renew your {account}, you can do so by sending {} ISK per \
         month or {} ISK for a full year (save 2 months!) to {receiver}.",
        format_isk(plan.monthly),
        format_isk(plan.yearly),
    );
    if !ad_free {
        let ad_free_plan = costs.for_plan(true);
        text.push_str(&format!(
            "\n\nWant MutaMarket without ads? Premium + Ad-free is {} ISK per month or {} ISK \
             for a full year. Switch your plan on {origin}/premium before sending.",
            format_isk(ad_free_plan.monthly),
            format_isk(ad_free_plan.yearly),
        ));
    }
    text
}

const SECONDS_PER_DAY: i64 = 86_400;

/// PHP `DateTime` month addition on a unix timestamp: keep the day and
/// time, move the month, and overflow a day past the target month's end
/// into the following month (Jan 31 + 1 month = Mar 3).
pub fn add_months_php(unix: i64, months: i32) -> i64 {
    let days = unix.div_euclid(SECONDS_PER_DAY);
    let seconds_of_day = unix.rem_euclid(SECONDS_PER_DAY);
    let (year, month, day) = civil_from_days(days);

    let total_months = year * 12 + i64::from(month) - 1 + i64::from(months);
    let mut year = total_months.div_euclid(12);
    let mut month = (total_months.rem_euclid(12) + 1) as u32;
    let mut day = day;
    // The PHP overflow: Feb 31 becomes Mar 3, not Feb 28.
    while day > days_in_month(year, month) {
        day -= days_in_month(year, month);
        month += 1;
        if month > 12 {
            month = 1;
            year += 1;
        }
    }

    days_from_civil(year, month, day) * SECONDS_PER_DAY + seconds_of_day
}

fn is_leap_year(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
    }
}

/// Days since 1970-01-01 to (year, month, day); Howard Hinnant's civil
/// calendar algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// The inverse of [`civil_from_days`].
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let month = i64::from(month);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Outbox kind of the notice a gifted character receives.
pub const PREMIUM_GIFT_KIND: &str = "premium-gift";

/// Subject of the gift notice.
pub const PREMIUM_GIFT_SUBJECT: &str = "You received premium time";

/// The most days one gift may move: a sanity cap far above any real
/// balance, so a typo cannot ask the arithmetic for centuries.
pub const MAX_GIFT_DAYS: i32 = 3660;

/// `YYYY-MM-DDTHH:MI:SSZ` of a timestamptz column, the JSON form.
pub const ISO_UTC: &str = "YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"";

/// One of the account's characters holding premium, as the premium
/// page lists them for gifting: partial days are not giftable, so the
/// balance is the whole days left.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, sqlx::FromRow)]
pub struct GiftableCharacter {
    pub id: i64,
    pub name: String,
    pub premium_paid_until: String,
    pub remaining_days: i64,
}

/// The user's characters with active premium, most time left first.
pub async fn giftable_characters(
    pool: &PgPool,
    user_id: i64,
) -> sqlx::Result<Vec<GiftableCharacter>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select id, name,
                to_char(premium_paid_until at time zone 'UTC', '{ISO_UTC}') as premium_paid_until,
                floor(extract(epoch from premium_paid_until - now()) / {SECONDS_PER_DAY})::bigint
                    as remaining_days
         from characters
         where user_id = $1 and premium_paid_until > now()
         order by premium_paid_until desc, id"
    )))
    .bind(user_id)
    .fetch_all(pool)
    .await
}

/// One of the account's characters with its premium time, as the
/// premium page lists them. `premium_paid_until` is null without live
/// premium.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, sqlx::FromRow)]
pub struct PlanCharacter {
    pub id: i64,
    pub name: String,
    pub premium_paid_until: Option<String>,
}

/// The account's plan and every character's premium time under it.
/// `locked_until` is when an ad-free account may switch back (ISO 8601
/// UTC), null when it may already.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AccountPlan {
    pub ad_free: bool,
    pub locked_until: Option<String>,
    pub characters: Vec<PlanCharacter>,
}

/// The SQL of a user's plan lock end, for a `users` row aliased `u`:
/// [`AD_FREE_MIN_DAYS`] after going ad-free, while that is still ahead
/// and some character of the account has live premium to convert back.
pub fn plan_locked_until_sql() -> String {
    format!(
        "case when u.premium_ad_free
                   and u.premium_ad_free_since + interval '{AD_FREE_MIN_DAYS} days' > now()
                   and exists (select 1 from characters lc
                               where lc.user_id = u.id and lc.premium_paid_until > now())
              then to_char((u.premium_ad_free_since + interval '{AD_FREE_MIN_DAYS} days')
                           at time zone 'UTC', '{ISO_UTC}') end"
    )
}

/// The user's plan with every character of the account, in account order.
pub async fn account_plan(conn: &mut PgConnection, user_id: i64) -> sqlx::Result<AccountPlan> {
    let (ad_free, locked_until): (bool, Option<String>) =
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "select u.premium_ad_free, {} from users u where u.id = $1",
            plan_locked_until_sql()
        )))
        .bind(user_id)
        .fetch_one(&mut *conn)
        .await?;
    let characters = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select id, name,
                case when premium_paid_until > now()
                     then to_char(premium_paid_until at time zone 'UTC', '{ISO_UTC}') end
                    as premium_paid_until
         from characters where user_id = $1 order by id"
    )))
    .bind(user_id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(AccountPlan {
        ad_free,
        locked_until,
        characters,
    })
}

/// Why a plan switch was refused.
#[derive(Debug)]
pub enum PlanError {
    /// The account went ad-free less than [`AD_FREE_MIN_DAYS`] ago.
    Locked(AccountPlan),
    Db(sqlx::Error),
}

impl PlanError {
    /// The API's exact sentence for a locked plan.
    pub const LOCKED_MESSAGE: &'static str =
        "Ad-free premium stays on for 30 days after switching to it.";
}

impl From<sqlx::Error> for PlanError {
    fn from(error: sqlx::Error) -> Self {
        PlanError::Db(error)
    }
}

/// Puts the user's account on the ad-free or the plain plan. The plan is
/// one setting for all linked characters; each one's live premium
/// converts at its ISK value: what is left shrinks to a third going
/// ad-free and triples coming back, so switching back and forth never
/// gains time. Going back is refused for [`AD_FREE_MIN_DAYS`] after going
/// ad-free, so the plan cannot be toggled on just for a visit. Without
/// live premium only the plan flips, pricing the next donation.
/// Switching to the current plan changes nothing.
pub async fn switch_plan(
    pool: &PgPool,
    user_id: i64,
    ad_free: bool,
) -> Result<AccountPlan, PlanError> {
    let mut tx = pool.begin().await?;
    let (was_ad_free, locked): (bool, bool) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select u.premium_ad_free, {} is not null from users u where u.id = $1 for update",
        plan_locked_until_sql()
    )))
    .bind(user_id)
    .fetch_one(tx.as_mut())
    .await?;
    if was_ad_free && !ad_free && locked {
        let plan = account_plan(tx.as_mut(), user_id).await?;
        return Err(PlanError::Locked(plan));
    }
    if was_ad_free != ad_free {
        sqlx::query(
            "update characters
             set premium_paid_until = now() + (premium_paid_until - now()) * $2,
                 updated_at = now()
             where user_id = $1 and premium_paid_until > now()",
        )
        .bind(user_id)
        .bind(converted_days(1.0, was_ad_free, ad_free))
        .execute(tx.as_mut())
        .await?;
        sqlx::query(
            "update users
             set premium_ad_free = $2,
                 premium_ad_free_since = case when $2 then now() end,
                 updated_at = now()
             where id = $1",
        )
        .bind(user_id)
        .bind(ad_free)
        .execute(tx.as_mut())
        .await?;
    }
    let plan = account_plan(tx.as_mut(), user_id).await?;
    tx.commit().await?;
    Ok(plan)
}

/// Why a gift was refused; `message` is the API's exact sentence.
#[derive(Debug)]
pub enum GiftError {
    InvalidDays,
    NotYours,
    NotEnoughDays,
    RecipientUnknown,
    SameCharacter,
    Db(sqlx::Error),
}

impl GiftError {
    pub fn message(&self) -> &'static str {
        match self {
            GiftError::InvalidDays => "Choose between 1 and 3660 days.",
            GiftError::NotYours => "That character is not on your account.",
            GiftError::NotEnoughDays => "That character does not have that many premium days left.",
            GiftError::RecipientUnknown => "No character by that name is known here.",
            GiftError::SameCharacter => "Pick a different character to receive the days.",
            GiftError::Db(_) => "Internal server error.",
        }
    }
}

impl From<sqlx::Error> for GiftError {
    fn from(error: sqlx::Error) -> Self {
        GiftError::Db(error)
    }
}

/// What a completed gift reports back: both balances after the move.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GiftOutcome {
    pub from: GiftableCharacter,
    pub to_character_id: i64,
    pub to_character_name: String,
    pub to_premium_paid_until: String,
    pub days: i32,
}

/// Moves `days` whole days of premium from one of the user's characters
/// to the character named `to_name` (any character known here, user or
/// not; EVE names are unique). The recipient's premium extends from its
/// current expiry, or starts now, and a notice is queued for it: to the
/// owning account, or straight to the character when nobody has claimed
/// it. Everything commits together. Between plans the time converts at
/// its ISK value like a plan switch: ten ad-free days make thirty plain
/// ones, and the other way round.
pub async fn gift_premium(
    pool: &PgPool,
    user_id: i64,
    from_character_id: i64,
    to_name: &str,
    days: i32,
) -> Result<GiftOutcome, GiftError> {
    if !(1..=MAX_GIFT_DAYS).contains(&days) {
        return Err(GiftError::InvalidDays);
    }
    let mut tx = pool.begin().await?;

    let donor: Option<(String, Option<i64>, i64, bool)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select c.name, c.user_id,
                coalesce(floor(extract(epoch from c.premium_paid_until - now()) / {SECONDS_PER_DAY}), 0)::bigint,
                coalesce(u.premium_ad_free, false)
         from characters c left join users u on u.id = c.user_id
         where c.id = $1 for update of c"
    )))
    .bind(from_character_id)
    .fetch_optional(tx.as_mut())
    .await?;
    let (from_name, remaining_days, from_ad_free) = match donor {
        Some((name, Some(owner), remaining, ad_free)) if owner == user_id => {
            (name, remaining, ad_free)
        }
        _ => return Err(GiftError::NotYours),
    };
    if remaining_days < i64::from(days) {
        return Err(GiftError::NotEnoughDays);
    }

    let recipient: Option<(i64, String, Option<i64>, bool)> = sqlx::query_as(
        "select c.id, c.name, c.user_id, coalesce(u.premium_ad_free, false)
         from characters c left join users u on u.id = c.user_id
         where lower(c.name) = lower($1) for update of c",
    )
    .bind(to_name.trim())
    .fetch_optional(tx.as_mut())
    .await?;
    let Some((to_id, to_character_name, to_user_id, to_ad_free)) = recipient else {
        return Err(GiftError::RecipientUnknown);
    };
    if to_id == from_character_id {
        return Err(GiftError::SameCharacter);
    }

    let from: GiftableCharacter = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "update characters
         set premium_paid_until = premium_paid_until - make_interval(days => $2),
             updated_at = now()
         where id = $1
         returning id, name,
                   to_char(premium_paid_until at time zone 'UTC', '{ISO_UTC}') as premium_paid_until,
                   floor(extract(epoch from premium_paid_until - now()) / {SECONDS_PER_DAY})::bigint
                       as remaining_days"
    )))
    .bind(from_character_id)
    .bind(days)
    .fetch_one(tx.as_mut())
    .await?;

    let received_days = converted_days(f64::from(days), from_ad_free, to_ad_free);
    let to_premium_paid_until: String = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "update characters
         set premium_paid_until = greatest(coalesce(premium_paid_until, now()), now())
                                  + make_interval(secs => $2 * {SECONDS_PER_DAY}),
             updated_at = now()
         where id = $1
         returning to_char(premium_paid_until at time zone 'UTC', '{ISO_UTC}')"
    )))
    .bind(to_id)
    .bind(received_days)
    .fetch_one(tx.as_mut())
    .await?;

    sqlx::query(
        "insert into premium_gifts (from_character_id, to_character_id, days) values ($1, $2, $3)",
    )
    .bind(from_character_id)
    .bind(to_id)
    .bind(days)
    .execute(tx.as_mut())
    .await?;

    let conversion = (from_ad_free != to_ad_free).then_some((received_days, to_ad_free));
    let (subject, body) = premium_gift_mail(
        &to_character_name,
        &from_name,
        days,
        conversion,
        &to_premium_paid_until,
    );
    let payload = serde_json::json!({
        "from_character_id": from_character_id,
        "to_character_id": to_id,
        "days": days,
    });
    match to_user_id {
        Some(to_user_id) => {
            crate::notifications::queue_on(
                tx.as_mut(),
                to_user_id,
                PREMIUM_GIFT_KIND,
                &subject,
                &body,
                payload,
            )
            .await?;
        }
        None => {
            crate::notifications::queue_for_character_on(
                tx.as_mut(),
                to_id,
                PREMIUM_GIFT_KIND,
                &subject,
                &body,
                payload,
            )
            .await?;
        }
    }
    tx.commit().await?;

    Ok(GiftOutcome {
        from,
        to_character_id: to_id,
        to_character_name,
        to_premium_paid_until,
        days,
    })
}

/// Days of one plan worth the same ISK on another: a third as many on
/// ad-free premium, three times as many coming off it.
pub fn converted_days(days: f64, from_ad_free: bool, to_ad_free: bool) -> f64 {
    days * plan_factor(from_ad_free) / plan_factor(to_ad_free)
}

/// A day count for a mail: whole days plainly, anything else to one
/// decimal ("3.3").
fn format_days(days: f64) -> String {
    if days.fract() == 0.0 {
        format!("{days:.0}")
    } else {
        format!("{days:.1}")
    }
}

/// The gift notice, in the voice of the expiry mail. `conversion` is set
/// when the plans differ: the days the gift made on the recipient's plan,
/// and whether that plan is ad-free.
pub fn premium_gift_mail(
    recipient_name: &str,
    donor_name: &str,
    days: i32,
    conversion: Option<(f64, bool)>,
    paid_until: &str,
) -> (String, String) {
    let until = paid_until.get(..10).unwrap_or(paid_until);
    let converted = match conversion {
        Some((received, true)) => format!(
            " Your ad-free plan costs {AD_FREE_COST_FACTOR}x as much, so they make {} days of it.",
            format_days(received)
        ),
        Some((received, false)) => format!(
            " They were ad-free days, which cost {AD_FREE_COST_FACTOR}x as much, so they make {} \
             days on your plan.",
            format_days(received)
        ),
        None => String::new(),
    };
    let body = format!(
        "Hello {recipient_name},\n\n\
         {donor_name} just sent you {days} days of MutaMarket premium.{converted} Your premium \
         now runs until {until}.\n\n\
         Log in at {} to enjoy historic sales, similar sold modules, priority listings, a gold \
         name and your own theme color.\n\n\
         Thank you for being part of MutaMarket!\n\
         The MutaMarket team",
        crate::notifications::site_origin(),
    );
    (PREMIUM_GIFT_SUBJECT.to_owned(), body)
}

#[cfg(test)]
mod tests {
    use super::*;

    const COSTS: PremiumCosts = PremiumCosts {
        monthly: DEFAULT_MONTHLY_COST,
        yearly: DEFAULT_YEARLY_COST,
    };

    const ORIGIN: &str = "https://mutamarket.test";

    #[test]
    fn the_expiry_mail_quotes_the_plain_plan_and_hints_at_ad_free() {
        let (subject, body) = premium_expired_mail("Lapsed Member", COSTS, false, ORIGIN);
        assert_eq!(subject, "Your premium subscription has expired");
        assert_eq!(
            body,
            "Hello Lapsed Member,\n\n\
             We just wanted to let you know that your premium account has expired. Premium \
             features like historic sales, similar sold modules and search alerts are \
             switched off for now, the rest of the site works as before.\n\n\
             If you want to renew your premium account, you can do so by sending 100,000,000 \
             ISK per month or 1,000,000,000 ISK for a full year (save 2 months!) to this \
             character.\n\n\
             Want MutaMarket without ads? Premium + Ad-free is 300,000,000 ISK per month or \
             3,000,000,000 ISK for a full year. Switch your plan on \
             https://mutamarket.test/premium before sending.\n\n\
             Thank you for supporting us!\n\
             The MutaMarket team",
        );
    }

    #[test]
    fn an_ad_free_account_is_quoted_the_ad_free_prices_without_the_hint() {
        let (_, body) = premium_expired_mail("Lapsed Member", COSTS, true, ORIGIN);
        assert_eq!(
            body,
            "Hello Lapsed Member,\n\n\
             We just wanted to let you know that your premium account has expired. Premium \
             features like historic sales, similar sold modules and search alerts are \
             switched off for now, the rest of the site works as before.\n\n\
             If you want to renew your ad-free premium account, you can do so by sending \
             300,000,000 ISK per month or 3,000,000,000 ISK for a full year (save 2 months!) \
             to this character.\n\n\
             Thank you for supporting us!\n\
             The MutaMarket team",
        );
    }

    #[test]
    fn the_expiry_discord_message_names_the_receiver_and_links_premium() {
        assert_eq!(
            premium_expired_discord("Lapsed Member", COSTS, false, ORIGIN, "MutaMate"),
            serde_json::json!({
                "content": "Hey Lapsed Member, your MutaMarket premium just ran out. Thank \
                    you for supporting us! Premium features like historic sales, similar \
                    sold modules and search alerts are switched off for now. Getting them \
                    back is one ISK transfer away:",
                "embed": {
                    "title": "Renew your premium",
                    "description": "If you want to renew your premium account, you can do so \
                        by sending 100,000,000 ISK per month or 1,000,000,000 ISK for a full \
                        year (save 2 months!) to MutaMate.\n\n\
                        Want MutaMarket without ads? Premium + Ad-free is 300,000,000 ISK per \
                        month or 3,000,000,000 ISK for a full year. Switch your plan on \
                        https://mutamarket.test/premium before sending.",
                    "url": "https://mutamarket.test/premium",
                    "color": 0x00F9_7316,
                }
            }),
        );
        assert_eq!(
            premium_expired_discord("Lapsed Member", COSTS, true, ORIGIN, "MutaMate")["embed"]["description"],
            "If you want to renew your ad-free premium account, you can do so by sending \
             300,000,000 ISK per month or 3,000,000,000 ISK for a full year (save 2 months!) \
             to MutaMate.",
        );
    }

    fn unix(year: i64, month: u32, day: u32, seconds_of_day: i64) -> i64 {
        days_from_civil(year, month, day) * SECONDS_PER_DAY + seconds_of_day
    }

    #[test]
    fn the_ad_free_plan_scales_the_yearly_discount_with_it() {
        // Every price triples, so the same share of the same plan buys the
        // same time: a year for ten months' price on both plans.
        let now = unix(2026, 11, 1, 0);
        let ad_free = COSTS.for_plan(true);
        for (costs, year, quarter) in [
            (COSTS, 1_000_000_000.0, 333_333_333.0),
            (ad_free, 3_000_000_000.0, 999_999_999.0),
        ] {
            let yearly = apply_payment(costs, None, 0.0, year, now);
            assert_eq!(yearly.months_paid, 12);
            assert_eq!(yearly.rest_amount, 0.0);
            assert_eq!(yearly.paid_until, Some(unix(2027, 11, 1, 0)));

            let months = apply_payment(costs, None, 0.0, quarter, now);
            assert_eq!(months.months_paid, 3);
            assert_eq!(months.paid_until, Some(unix(2027, 2, 1, 0)));
        }
        // The leftover is a third of a month on either plan.
        assert_eq!(
            apply_payment(COSTS, None, 0.0, 333_333_333.0, now).rest_amount,
            33_333_333.0
        );
        assert_eq!(
            apply_payment(ad_free, None, 0.0, 999_999_999.0, now).rest_amount,
            99_999_999.0
        );
        // A plain year's ISK on the ad-free plan buys three months, not a year.
        let plain_year = apply_payment(ad_free, None, 0.0, 1_000_000_000.0, now);
        assert_eq!(plain_year.months_paid, 3);
        assert_eq!(plain_year.rest_amount, 100_000_000.0);
    }

    #[test]
    fn civil_round_trips() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(days_from_civil(2026, 8, 28)), (2026, 8, 28));
        assert_eq!(civil_from_days(days_from_civil(2000, 2, 29)), (2000, 2, 29));
    }

    #[test]
    fn php_month_addition_overflows_short_months() {
        // Jan 31 + 1 month: Feb 31 does not exist, PHP lands on Mar 3
        // (non-leap) / Mar 2 (leap) — never on Feb 28.
        assert_eq!(
            add_months_php(unix(2026, 1, 31, 3_600), 1),
            unix(2026, 3, 3, 3_600)
        );
        assert_eq!(add_months_php(unix(2024, 1, 31, 0), 1), unix(2024, 3, 2, 0));
        // Ordinary additions keep the day, across year ends too.
        assert_eq!(
            add_months_php(unix(2026, 8, 28, 43_210), 1),
            unix(2026, 9, 28, 43_210)
        );
        assert_eq!(
            add_months_php(unix(2026, 11, 15, 0), 3),
            unix(2027, 2, 15, 0)
        );
        assert_eq!(
            add_months_php(unix(2026, 5, 31, 0), 12),
            unix(2027, 5, 31, 0)
        );
    }

    #[test]
    fn a_single_month_is_bought_exactly() {
        let now = unix(2026, 8, 28, 0);
        let update = apply_payment(COSTS, None, 0.0, DEFAULT_MONTHLY_COST, now);
        assert_eq!(update.months_paid, 1);
        assert_eq!(update.rest_amount, 0.0);
        assert_eq!(update.amount_needed_for_next_month, 0.0);
        assert_eq!(update.paid_until, Some(unix(2026, 9, 28, 0)));
    }

    #[test]
    fn rests_carry_over_between_payments() {
        let now = unix(2026, 8, 28, 0);
        // 150M: one month, 50M held back.
        let update = apply_payment(COSTS, None, 0.0, 150_000_000.0, now);
        assert_eq!(update.months_paid, 1);
        assert_eq!(update.rest_amount, 50_000_000.0);

        // A later 60M tops the 50M rest up to 110M: another month, 10M
        // rest.
        let update = apply_payment(
            COSTS,
            update.paid_until,
            update.rest_amount,
            60_000_000.0,
            now,
        );
        assert_eq!(update.months_paid, 1);
        assert_eq!(update.rest_amount, 10_000_000.0);
        assert_eq!(update.paid_until, Some(unix(2026, 10, 28, 0)));
    }

    #[test]
    fn under_a_month_only_accumulates() {
        let now = unix(2026, 8, 28, 0);
        let update = apply_payment(COSTS, None, 0.0, 40_000_000.0, now);
        assert_eq!(update.months_paid, 0);
        assert_eq!(update.rest_amount, 40_000_000.0);
        assert_eq!(update.amount_needed_for_next_month, 60_000_000.0);
        assert_eq!(update.paid_until, None);

        // The carried rest counts toward the missing amount.
        let update = apply_payment(COSTS, None, 40_000_000.0, 25_000_000.0, now);
        assert_eq!(update.months_paid, 0);
        assert_eq!(update.rest_amount, 65_000_000.0);
        assert_eq!(update.amount_needed_for_next_month, 35_000_000.0);
    }

    #[test]
    fn yearly_blocks_apply_the_discount() {
        let now = unix(2026, 8, 28, 0);
        // Exactly one year.
        let update = apply_payment(COSTS, None, 0.0, DEFAULT_YEARLY_COST, now);
        assert_eq!(update.months_paid, 12);
        assert_eq!(update.rest_amount, 0.0);
        assert_eq!(update.paid_until, Some(unix(2027, 8, 28, 0)));

        // 2.35B: two yearly blocks, three loose months, 50M rest.
        let update = apply_payment(COSTS, None, 0.0, 2_350_000_000.0, now);
        assert_eq!(update.months_paid, 27);
        assert_eq!(update.rest_amount, 50_000_000.0);
        assert_eq!(update.paid_until, Some(unix(2028, 11, 28, 0)));

        // 999,999,999.99 stays nine loose months, no discount.
        let update = apply_payment(COSTS, None, 0.0, 999_999_999.99, now);
        assert_eq!(update.months_paid, 9);
        assert!((update.rest_amount - 99_999_999.99).abs() < 1e-3);
    }

    #[test]
    fn live_premium_extends_and_lapsed_premium_restarts() {
        let now = unix(2026, 8, 28, 0);
        // Live until Sep 10: a month lands on Oct 10.
        let update = apply_payment(
            COSTS,
            Some(unix(2026, 9, 10, 0)),
            0.0,
            DEFAULT_MONTHLY_COST,
            now,
        );
        assert_eq!(update.paid_until, Some(unix(2026, 10, 10, 0)));

        // Expired in July: the month restarts from now.
        let update = apply_payment(
            COSTS,
            Some(unix(2026, 7, 1, 0)),
            0.0,
            DEFAULT_MONTHLY_COST,
            now,
        );
        assert_eq!(update.paid_until, Some(unix(2026, 9, 28, 0)));
    }
}
