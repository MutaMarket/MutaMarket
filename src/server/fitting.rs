//! The fitting simulator's endpoints. New with the SvelteKit frontend,
//! the legacy application had no counterpart.
//!
//! - `POST /api/fitting/fit` reads a fit, pasted as EFT text or sent
//!   back by the page after an edit, and answers it with its numbers.
//! - `GET /api/fitting/types` finds the items a slot takes, by name.
//! - `POST /api/fitting/solve` fills the fit's damage slots with the
//!   best modules there are: the market's, the abyssal ones for sale on
//!   contracts, and the signed-in user's own.
//!
//! Simulating a fit is open to everyone. The solver is a premium
//! feature, guarded like the historic sales: a JSON 401 for guests, a
//! 403 without premium, both before the request's body is looked at.
//!
//! The fit lives in the page; the server keeps nothing between requests.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use super::AppState;
use super::api::{database_error, error};
use crate::fitting::data::{Kind, Slot, TypeId};
use crate::fitting::eft::{self, ParseError};
use crate::fitting::engine::{Limit, Limits};
use crate::fitting::fit::Fit;
use crate::fitting::solver::damage::{self, Choices, Goal, Listing, Numbers};
use crate::fitting::solver::{self, Budget, Facts, Prices, Progress, SearchGroup, SearchTiers};
use crate::fitting::view::{FitError, FitView, ResourceView, StatsView, TypeRef, rack_sizes};
use crate::fitting::{Catalog, Simulator};

/// The longest EFT text read: a full fit with its mutation blocks stays
/// far below it.
const MAX_EFT_BYTES: usize = 32 * 1024;

/// Types a search answers with.
const TYPE_SEARCH_LIMIT: usize = 30;

/// The shortest text a type search looks for: one letter matches most
/// of the catalog.
const TYPE_SEARCH_MIN_LENGTH: usize = 2;

/// How long a search may look before it answers with the best set it
/// has. The stages and the proof share this deadline.
const SOLVE_TIME: Duration = Duration::from_secs(20);

/// Sets a search answers with.
const SOLVE_OUTCOMES: usize = 8;

/// Fetch rolled attributes in batches to bound the size of each query. A price-ordered
/// cutoff would silently lose expensive winners before the solver sees them.
const ATTRIBUTE_BATCH: usize = 10_000;

/// How many modules a search can be told to leave out. More than anyone
/// dismisses by hand, and it keeps the query's array small.
const MAX_IGNORED: usize = 500;

/// How ESI flags an asset fitted to a ship: `HiSlot0`, `MedSlot3`,
/// `LoSlot7`, `RigSlot1`, `SubSystemSlot2`.
const FITTED_FLAG_PATTERN: &str = "%Slot_";

/// How ESI flags an asset in asset safety.
const ASSET_SAFETY_FLAG: &str = "AssetSafety";

const NOT_AVAILABLE: &str = "The fitting simulator is not available.";
const NOTHING_PASTED: &str = "Paste a fit to simulate.";
const TOO_LONG: &str = "That is too long to be a fit.";
const NO_HEADER: &str = "A fit starts with a [Ship, Name] line.";
const UNKNOWN_SHIP: &str = "That is no ship the simulator knows.";
const MISPLACED: &str = "The fit holds an item that does not go where it is.";
const TOO_LARGE: &str = "The fit holds more than a ship can.";

/// The simulator, or the 503 that says there is none: the SDE files it
/// reads are not there yet.
async fn simulator(state: &AppState) -> Result<Arc<Simulator>, Response> {
    state
        .fitting
        .get()
        .await
        .ok_or_else(|| error(StatusCode::SERVICE_UNAVAILABLE, NOT_AVAILABLE))
}

fn unprocessable(message: &str) -> Response {
    error(StatusCode::UNPROCESSABLE_ENTITY, message)
}

fn fit_error(error: &FitError) -> Response {
    unprocessable(match error {
        FitError::UnknownShip => UNKNOWN_SHIP,
        FitError::Misplaced(_) => MISPLACED,
        FitError::TooLarge => TOO_LARGE,
    })
}

#[derive(Deserialize)]
pub struct FitRequest {
    /// A fit as EFT text. Wins over `fit` when both are sent.
    eft: Option<String>,
    fit: Option<FitView>,
}

#[derive(Serialize)]
struct FitResponse {
    fit: FitView,
    stats: StatsView,
    /// The fit as EFT text, for copying it out.
    eft: String,
    /// Names in the pasted text nothing goes by.
    unknown: Vec<String>,
}

/// `POST /api/fitting/fit`
pub async fn fit(State(state): State<AppState>, Json(request): Json<FitRequest>) -> Response {
    let simulator = match simulator(&state).await {
        Ok(simulator) => simulator,
        Err(response) => return response,
    };
    let (fit, unknown) = match (request.eft, request.fit) {
        (Some(text), _) => {
            if text.len() > MAX_EFT_BYTES {
                return unprocessable(TOO_LONG);
            }
            match eft::parse(&simulator.catalog, &text) {
                Ok(parsed) => (parsed.fit, parsed.unknown),
                Err(ParseError::Empty) => return unprocessable(NOTHING_PASTED),
                Err(ParseError::NoHeader) => return unprocessable(NO_HEADER),
                Err(ParseError::UnknownShip(_)) => return unprocessable(UNKNOWN_SHIP),
            }
        }
        (None, Some(view)) => match view.into_fit(&simulator.catalog) {
            Ok(fit) => (fit, Vec::new()),
            Err(error) => return fit_error(&error),
        },
        (None, None) => return unprocessable(NOTHING_PASTED),
    };

    let response = tokio::task::spawn_blocking(move || {
        let stats = simulator.engine.stats(&fit);
        let sizes = rack_sizes(&stats);
        FitView::of(&fit, &simulator.catalog, sizes).map(|view| FitResponse {
            fit: view,
            eft: eft::export(&fit, &simulator.catalog, sizes),
            stats: stats.into(),
            unknown,
        })
    })
    .await;
    match response {
        Ok(Some(response)) => Json(response).into_response(),
        _ => error(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error."),
    }
}

/// What a type search looks among: what goes on a hull. Hulls are not
/// among them, a fit always starts from pasted text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchKind {
    High,
    Mid,
    Low,
    Rig,
    Subsystem,
    Drone,
    Charge,
}

impl SearchKind {
    fn matches(self, kind: Kind) -> bool {
        kind == match self {
            Self::High => Kind::Module(Slot::High),
            Self::Mid => Kind::Module(Slot::Mid),
            Self::Low => Kind::Module(Slot::Low),
            Self::Rig => Kind::Module(Slot::Rig),
            Self::Subsystem => Kind::Module(Slot::Subsystem),
            Self::Drone => Kind::Drone,
            Self::Charge => Kind::Charge,
        }
    }
}

#[derive(Deserialize)]
pub struct TypesQuery {
    #[serde(default)]
    q: String,
    kind: SearchKind,
}

#[derive(Serialize)]
struct TypesResponse {
    data: Vec<TypeRef>,
}

/// The published market types of a kind whose name holds `query`: the
/// ones starting with it first, then by name.
fn search_types(catalog: &Catalog, kind: SearchKind, query: &str) -> Vec<TypeRef> {
    let query = query.trim().to_lowercase();
    if query.chars().count() < TYPE_SEARCH_MIN_LENGTH {
        return Vec::new();
    }
    let mut found: Vec<(bool, &str, TypeId)> = catalog
        .types
        .values()
        .filter(|t| t.published && t.market_group.is_some() && kind.matches(t.kind))
        .filter_map(|t| {
            let name = t.name.to_lowercase();
            name.contains(&query)
                .then(|| (!name.starts_with(&query), t.name.as_str(), t.id))
        })
        .collect();
    found.sort_unstable();
    found
        .into_iter()
        .take(TYPE_SEARCH_LIMIT)
        .map(|(_, name, id)| TypeRef {
            id,
            name: name.to_owned(),
        })
        .collect()
}

/// `GET /api/fitting/types?kind=low&q=gyro`
pub async fn types(State(state): State<AppState>, Query(query): Query<TypesQuery>) -> Response {
    match simulator(&state).await {
        Ok(simulator) => Json(TypesResponse {
            data: search_types(&simulator.catalog, query.kind, &query.q),
        })
        .into_response(),
        Err(response) => response,
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GoalRequest {
    #[default]
    Dps,
    Volley,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TierRequest {
    T1,
    Meta,
    T2,
    Faction,
    Storyline,
    Deadspace,
    Officer,
    T2Rigs,
}

impl From<TierRequest> for SearchGroup {
    fn from(tier: TierRequest) -> Self {
        match tier {
            TierRequest::T1 => Self::T1,
            TierRequest::Meta => Self::Meta,
            TierRequest::T2 => Self::T2,
            TierRequest::Faction => Self::Faction,
            TierRequest::Storyline => Self::Storyline,
            TierRequest::Deadspace => Self::Deadspace,
            TierRequest::Officer => Self::Officer,
            TierRequest::T2Rigs => Self::T2Rigs,
        }
    }
}

/// Which abyssal modules a search tries besides the market's modules.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AbyssalsRequest {
    /// The ones for sale on contracts.
    contracts: bool,
    /// The signed-in user's own; nothing for a guest.
    owned: bool,
    /// Own modules fitted to a ship count too. Left out by default: one
    /// has to come off another fit first.
    owned_fitted: bool,
    /// Own modules in asset safety count too. Left out by default: they
    /// cannot be fitted until they are collected.
    owned_asset_safety: bool,
    /// Own modules cost their estimated value instead of nothing, so a
    /// budget holds them back like anything bought. One without an
    /// estimate stays free.
    owned_at_estimate: bool,
    /// Modules to leave out by item id, such as ones whose contract is
    /// gone. Only the first [`MAX_IGNORED`] count.
    ignored: Vec<i64>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(default)]
pub struct BudgetRequest {
    each: Option<u64>,
    total: Option<u64>,
}

/// A fitting resource's limit: `"ship"`, `"ignored"`, or the amount the
/// whole fit may use.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LimitRequest {
    #[default]
    Ship,
    Ignored,
    #[serde(untagged)]
    Fixed(u32),
}

impl From<LimitRequest> for Limit {
    fn from(limit: LimitRequest) -> Self {
        match limit {
            LimitRequest::Ship => Self::Ship,
            LimitRequest::Ignored => Self::Ignored,
            LimitRequest::Fixed(most) => Self::Fixed(most),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(default)]
pub struct LimitsRequest {
    cpu: LimitRequest,
    powergrid: LimitRequest,
}

fn refit_default() -> bool {
    true
}

fn drones_default() -> bool {
    true
}

#[derive(Deserialize)]
pub struct SolveRequest {
    fit: FitView,
    #[serde(default)]
    goal: GoalRequest,
    /// The kinds of market module to try; left out, all of them.
    tiers: Option<Vec<TierRequest>>,
    #[serde(default)]
    abyssals: AbyssalsRequest,
    #[serde(default)]
    budget: BudgetRequest,
    /// Take the fitted damage modules off and search their slots too.
    #[serde(default = "refit_default")]
    refit: bool,
    #[serde(default)]
    limits: LimitsRequest,
    /// Count the damage of the drones in space. Without it the search
    /// is for the weapons alone: the drones stay on the fit, but
    /// neither they nor what only helps them are part of its numbers.
    #[serde(default = "drones_default")]
    drones: bool,
}

impl SolveRequest {
    fn choices(&self) -> Choices {
        Choices {
            goal: match self.goal {
                GoalRequest::Dps => Goal::Dps,
                GoalRequest::Volley => Goal::Volley,
            },
            search_tiers: self
                .tiers
                .as_ref()
                .map_or_else(SearchTiers::everything, |tiers| {
                    let groups: Vec<SearchGroup> = tiers.iter().map(|&t| t.into()).collect();
                    SearchTiers::of(&groups)
                }),
            budget: Budget {
                each: self.budget.each,
                total: self.budget.total,
            },
            refit: self.refit,
            abyssals: self.abyssals.contracts || self.abyssals.owned,
            limits: Limits {
                cpu: self.limits.cpu.into(),
                powergrid: self.limits.powergrid.into(),
            },
        }
    }
}

#[derive(Serialize)]
struct NumbersView {
    dps: f64,
    volley: f64,
}

#[derive(Serialize)]
struct PickView {
    #[serde(rename = "type")]
    kind: TypeRef,
    /// What it costs, when that is known: nothing for an owned module,
    /// or its estimated value when the search was asked to count that.
    price: Option<f64>,
    /// The MutaMarket module an abyssal pick is.
    module_id: Option<i64>,
    /// The contract it is for sale on.
    contract_id: Option<i64>,
    /// Whether it is the user's own.
    owned: bool,
    /// The type's meta group (Tech II, faction, ...), which colors its
    /// card like the market's.
    meta_group_id: Option<i32>,
}

#[derive(Serialize)]
struct OutcomeView {
    dps: f64,
    volley: f64,
    cpu: ResourceView,
    powergrid: ResourceView,
    calibration: ResourceView,
    /// What the set costs, as far as its prices are known.
    price: f64,
    /// Whether every pick had a price.
    priced: bool,
    modules: Vec<PickView>,
    rigs: Vec<PickView>,
    /// The fit with the set on.
    fit: FitView,
    eft: String,
}

#[derive(Serialize)]
struct RejectedView {
    cpu: usize,
    powergrid: usize,
    calibration: usize,
    budget: usize,
}

#[derive(Serialize)]
struct SolveResponse {
    /// The fit's damage as it was sent.
    before: NumbersView,
    /// The sets found, best first. Empty when no damage module does
    /// anything for the fit or there is no slot to put one in.
    outcomes: Vec<OutcomeView>,
    /// Whether the first set is proven the best there is.
    proven: bool,
    /// Sets left out, by what they ran out of.
    rejected: RejectedView,
    /// Market modules, abyssal modules and rigs the search tried.
    candidates: usize,
    /// Abyssal modules the search was given before any were sorted out.
    abyssals_seen: usize,
}

/// What the first pass over a fit says the search needs from the
/// database.
struct Wanted {
    facts: Facts,
    /// The market types it may try, for their prices.
    market: Vec<i64>,
    /// The base types of useful abyssal modules.
    bases: Vec<i64>,
}

/// `POST /api/fitting/solve`
pub async fn solve(
    State(state): State<AppState>,
    headers: HeaderMap,
    request: Result<Json<SolveRequest>, JsonRejection>,
) -> Response {
    if let Err(response) = super::api::require_premium(&state, &headers).await {
        return response;
    }
    let Json(request) = match request {
        Ok(request) => request,
        Err(rejection) => return rejection.into_response(),
    };
    let simulator = match simulator(&state).await {
        Ok(simulator) => simulator,
        Err(response) => return response,
    };
    let choices = request.choices();
    let sources = request.abyssals.clone();
    let drones = request.drones;
    let fit = match request.fit.into_fit(&simulator.catalog) {
        Ok(fit) => Arc::new(fit),
        Err(error) => return fit_error(&error),
    };
    // What the search works on: the fit, its drones recalled when their
    // damage is not to count.
    let searched = if drones {
        Arc::clone(&fit)
    } else {
        let mut recalled = Fit::clone(&fit);
        recalled.recall_drones();
        Arc::new(recalled)
    };
    let viewer = if sources.owned {
        match super::support::viewer(&state.pool, &headers).await {
            Ok(viewer) => viewer,
            Err(error) => return database_error(error),
        }
    } else {
        None
    };

    // One search at a time per permit: they are what loads the machine.
    let _permit = state.fitting.solve_permit().await;

    let wanted = {
        let (simulator, fit) = (Arc::clone(&simulator), Arc::clone(&searched));
        tokio::task::spawn_blocking(move || wanted(&simulator, &fit, &choices)).await
    };
    let Ok(Some(wanted)) = wanted else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error.");
    };

    let mut prices = match market_prices(&state.pool, &wanted.market).await {
        Ok(prices) => prices,
        Err(error) => return database_error(error),
    };
    // Jita's daily average where we track it; ESI's average across New
    // Eden for the rest, so rigs and plain modules have a price too.
    if wanted
        .market
        .iter()
        .any(|&id| TypeId::try_from(id).is_ok_and(|id| !prices.contains_key(&id)))
    {
        let fallback = state.fitting.market_prices(&state.esi).await;
        for &id in &wanted.market {
            if let Ok(id) = TypeId::try_from(id)
                && let Some(&price) = fallback.get(&id)
            {
                prices.entry(id).or_insert(price);
            }
        }
    }
    let listings =
        match listings(&state.pool, &wanted.bases, &sources, viewer, choices.budget).await {
            Ok(listings) => listings,
            Err(error) => return database_error(error),
        };

    let facts = wanted.facts;
    let response = tokio::task::spawn_blocking(move || {
        search(
            &simulator, &searched, &fit, &facts, &choices, &prices, &listings,
        )
    })
    .await;
    match response {
        Ok(Some(response)) => Json(response).into_response(),
        _ => error(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error."),
    }
}

/// The first pass: the hull's facts, and which market and abyssal types
/// the search would try, whatever they cost.
fn wanted(simulator: &Simulator, fit: &Fit, choices: &Choices) -> Option<Wanted> {
    let facts = Facts::gather(&simulator.engine, &simulator.catalog, fit)?;
    let setup = solver::Setup::new(&simulator.catalog, &facts);
    let unbounded = Choices {
        budget: Budget::default(),
        abyssals: false,
        ..*choices
    };
    let market = setup
        .damage_problem(&simulator.engine, fit, &unbounded, &Prices::new(), &[])
        .types()
        .into_iter()
        .map(i64::from)
        .collect();
    let bases = if choices.abyssals {
        setup
            .damage_abyssal_bases(&simulator.engine, fit, choices)
            .into_iter()
            .map(i64::from)
            .collect()
    } else {
        Vec::new()
    };
    Some(Wanted {
        facts,
        market,
        bases,
    })
}

/// The search itself, and its answer. `fit` is what is searched and
/// `sent` the fit as it came, which is the same unless the drones were
/// recalled for the search: the sets go back on the fit with its drones
/// as they were.
fn search(
    simulator: &Simulator,
    fit: &Fit,
    sent: &Fit,
    facts: &Facts,
    choices: &Choices,
    prices: &Prices,
    listings: &Listings,
) -> Option<SolveResponse> {
    let catalog = &simulator.catalog;
    let setup = solver::Setup::new(catalog, facts);
    let problem = setup.damage_problem(&simulator.engine, fit, choices, prices, &listings.items);
    let before = Numbers::now(&simulator.engine, fit);
    let found = if problem.is_empty() {
        damage::Found::default()
    } else {
        let progress = Progress::until(Instant::now() + SOLVE_TIME);
        damage::optimise(&simulator.engine, &problem, &progress, SOLVE_OUTCOMES)
    };
    let sizes = [Slot::High, Slot::Mid, Slot::Low, Slot::Rig].map(|slot| facts.total(slot));
    let meta_group = |id: TypeId| catalog.get(id).and_then(|t| t.meta_group);
    let named = |id: TypeId| TypeRef {
        id,
        name: catalog.get(id).map_or_else(String::new, |t| t.name.clone()),
    };
    let outcomes = found
        .outcomes
        .iter()
        .map(|outcome| {
            let mut fitted = problem.fit.clone();
            solver::apply(&mut fitted, &outcome.change(&problem, catalog));
            fitted.drones.clone_from(&sent.drones);
            Some(OutcomeView {
                dps: outcome.numbers.dps,
                volley: outcome.numbers.volley,
                cpu: outcome.numbers.cpu.into(),
                powergrid: outcome.numbers.powergrid.into(),
                calibration: outcome.numbers.calibration.into(),
                price: outcome.price,
                priced: outcome.priced,
                modules: outcome
                    .picks
                    .iter()
                    .map(|&pick| {
                        let candidate = &problem.candidates[pick];
                        PickView {
                            kind: named(candidate.module.type_id),
                            price: candidate.price,
                            module_id: candidate.offer.map(|offer| offer.item_id),
                            contract_id: candidate.offer.and_then(|offer| offer.contract),
                            owned: candidate.offer.is_some_and(|o| o.contract.is_none()),
                            meta_group_id: meta_group(candidate.module.base_type()),
                        }
                    })
                    .collect(),
                rigs: outcome
                    .rigs
                    .iter()
                    .map(|&rig| PickView {
                        kind: named(problem.rigs[rig].type_id),
                        price: problem.rigs[rig].price,
                        module_id: None,
                        contract_id: None,
                        owned: false,
                        meta_group_id: meta_group(problem.rigs[rig].type_id),
                    })
                    .collect(),
                eft: eft::export(&fitted, catalog, sizes),
                fit: FitView::of(&fitted, catalog, sizes)?,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(SolveResponse {
        before: NumbersView {
            dps: before.dps,
            volley: before.volley,
        },
        outcomes,
        proven: found.proven,
        rejected: RejectedView {
            cpu: found.rejected.cpu,
            powergrid: found.rejected.powergrid,
            calibration: found.rejected.calibration,
            budget: found.rejected.budget,
        },
        candidates: problem.candidates.len() + problem.rigs.len(),
        abyssals_seen: listings.seen,
    })
}

/// The newest market average of each type that has one.
async fn market_prices(pool: &PgPool, type_ids: &[i64]) -> sqlx::Result<Prices> {
    let rows: Vec<(i64, f64)> = sqlx::query_as(
        "select distinct on (type_id) type_id, average from market_histories
         where type_id = any($1) order by type_id, date desc",
    )
    .bind(type_ids)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(type_id, average)| Some((TypeId::try_from(type_id).ok()?, average)))
        .collect())
}

/// Keep the count before budget filtering, even if no offer is affordable.
#[derive(Default)]
struct Listings {
    seen: usize,
    items: Vec<Listing>,
}

/// The outer join supplies a count with no item when every offer was filtered.
#[derive(sqlx::FromRow)]
struct OfferRow {
    seen: i64,
    id: Option<i64>,
    base: Option<i64>,
    mutaplasmid: Option<i64>,
    contract: Option<i64>,
    price: Option<f64>,
}

/// Count distinct eligible items before applying the budget. The user's own copy
/// takes precedence over a contract for the same item, even if its estimate is
/// above the budget. Only affordable items need their rolled attributes fetched.
async fn listings(
    pool: &PgPool,
    bases: &[i64],
    sources: &AbyssalsRequest,
    viewer: Option<i64>,
    budget: Budget,
) -> sqlx::Result<Listings> {
    if bases.is_empty() {
        return Ok(Listings::default());
    }
    let ignored = &sources.ignored[..sources.ignored.len().min(MAX_IGNORED)];
    let ceiling = budget
        .each
        .into_iter()
        .chain(budget.total)
        .min()
        .map(|n| n as f64);
    let rows = sqlx::query_as::<_, OfferRow>(
        "with owned as (
            select distinct m.id, m.source_type_id as base, m.mutaplasmid_id as mutaplasmid,
                   null::bigint as contract, case when $8 then m.estimated_value end as price
            from modules m
            join assets a on a.item_id = m.id
            join characters ch on ch.id = a.character_id
            where ch.user_id = $1 and m.source_type_id = any($2)
              and m.mutaplasmid_id is not null and m.id <> all($3)
              and ($4 or a.location_flag not like $5)
              and ($6 or a.location_flag <> $7)
         ), offers as (
            select * from owned
            union all
            select m.id, m.source_type_id, m.mutaplasmid_id, c.id, m.latest_contract_price
            from modules m
            join contracts c on c.id = m.latest_contract_id
            where $9 and m.source_type_id = any($2)
              and m.mutaplasmid_id is not null and m.latest_contract_price > 0
              and c.type = 'item_exchange'
              and c.abyssal_modules_count = 1 and c.non_abyssal_modules_count = 0
              and c.plex_count = 0 and not c.asking_for_items
              and m.id <> all($3)
              and not exists (select 1 from owned where owned.id = m.id)
         )
         select totals.seen, o.*
         from (select count(*) as seen from offers) totals
         left join offers o on $10::double precision is null or coalesce(o.price, 0) <= $10
         order by o.contract is not null, case when o.contract is not null then o.price end, o.id",
    )
    .bind(viewer.filter(|_| sources.owned))
    .bind(bases)
    .bind(ignored)
    .bind(sources.owned_fitted)
    .bind(FITTED_FLAG_PATTERN)
    .bind(sources.owned_asset_safety)
    .bind(ASSET_SAFETY_FLAG)
    .bind(sources.owned_at_estimate)
    .bind(sources.contracts)
    .bind(ceiling)
    .fetch_all(pool)
    .await?;
    let seen = rows.first().map_or(0, |row| row.seen as usize);
    let ids: Vec<_> = rows.iter().filter_map(|row| row.id).collect();
    let mut attrs: HashMap<i64, Vec<(i32, f64)>> = HashMap::new();
    for batch in ids.chunks(ATTRIBUTE_BATCH) {
        let rolled: Vec<(i64, i64, f64)> = sqlx::query_as(
            "select module_id, attribute_id, value from mutated_attributes
             where module_id = any($1) and not is_virtual
             order by module_id, attribute_id",
        )
        .bind(batch)
        .fetch_all(pool)
        .await?;
        for (module_id, attribute_id, value) in rolled {
            if let Ok(attribute_id) = i32::try_from(attribute_id) {
                attrs
                    .entry(module_id)
                    .or_default()
                    .push((attribute_id, value));
            }
        }
    }
    let items = rows
        .into_iter()
        .filter_map(|row| {
            let item_id = row.id?;
            Some(Listing {
                item_id,
                base: TypeId::try_from(row.base?).ok()?,
                mutaplasmid: TypeId::try_from(row.mutaplasmid?).ok()?,
                attrs: attrs.remove(&item_id).unwrap_or_default(),
                contract: row.contract,
                price: row.price.unwrap_or(0.0),
            })
        })
        .collect();
    Ok(Listings { seen, items })
}
