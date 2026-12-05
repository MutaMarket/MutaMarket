//! The fitting simulator: fits pasted as EFT text, simulated with
//! DarkFenX's refine engine (in-process, AGPL), and a solver that fills
//! a fit's damage slots with the best modules there are, abyssal ones on
//! MutaMarket included.
//!
//! [`data`] is the item catalog, [`fit`] the fit model, [`eft`] the text
//! format, [`engine`] the bridge to refine. The data both the catalog and
//! the engine read is the SDE's own JSONL export, which `sde_import`
//! leaves in [`DEFAULT_DATA_DIR`].

pub mod data;
pub mod eft;
pub mod engine;
pub mod fit;
pub mod solver;
pub mod view;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::Semaphore;

pub use data::Catalog;
pub use engine::Engine;

/// Where `sde_import` extracts the SDE files the simulator reads.
pub const DEFAULT_DATA_DIR: &str = "storage/sde/engine";
/// Where the engine caches its adapted data between starts.
pub const DEFAULT_CACHE_DIR: &str = "storage/fitting-cache";
/// The env var overriding the data directory.
pub const DATA_DIR_ENV: &str = "FITTING_DATA_DIR";
/// The env var overriding the cache directory.
pub const CACHE_DIR_ENV: &str = "FITTING_CACHE_DIR";

/// The SDE files the simulator reads: what refine's SDE handler opens,
/// which covers the catalog's. The build marker comes first.
pub const SDE_FILES: [&str; 16] = [
    "_sde.jsonl",
    "types.jsonl",
    "groups.jsonl",
    "typeLists.jsonl",
    "dogmaAttributes.jsonl",
    "dogmaEffects.jsonl",
    "typeDogma.jsonl",
    "fighterAbilities.jsonl",
    "fighterAbilitiesByType.jsonl",
    "dbuffCollections.jsonl",
    "systemWideEffects.jsonl",
    "systemDbuffEmitters.jsonl",
    "appliedProximityEffects.jsonl",
    "proximityTrap.jsonl",
    "linkWithShip.jsonl",
    "dynamicItemAttributes.jsonl",
];

/// The data directory from the environment, with the local default.
pub fn data_dir() -> PathBuf {
    std::env::var(DATA_DIR_ENV).map_or_else(|_| PathBuf::from(DEFAULT_DATA_DIR), PathBuf::from)
}

/// The cache directory from the environment, with the local default.
pub fn cache_dir() -> PathBuf {
    std::env::var(CACHE_DIR_ENV).map_or_else(|_| PathBuf::from(DEFAULT_CACHE_DIR), PathBuf::from)
}

/// The SDE build of the files in `dir`; None when there are none.
pub fn data_build(dir: &Path) -> Option<String> {
    let marker = std::fs::read_to_string(dir.join(SDE_FILES[0])).ok()?;
    marker
        .lines()
        .find_map(|line| {
            let record: serde_json::Value = serde_json::from_str(line).ok()?;
            (record["_key"] == "sde").then(|| record["buildNumber"].as_i64())?
        })
        .map(|build| build.to_string())
}

/// Extracts the files the simulator reads from the SDE's zip into `dir`.
/// The build marker goes last: a directory an interrupted run left half
/// written must not read as current.
pub fn extract_sde(zip_path: &Path, dir: &Path) -> Result<(), crate::sde::client::Error> {
    std::fs::create_dir_all(dir)?;
    let (marker, files) = SDE_FILES.split_first().expect("the simulator reads files");
    // A build marker left by an older extraction would vouch for the new
    // files while they are still being written.
    match std::fs::remove_file(dir.join(marker)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    crate::sde::client::extract_files(zip_path, files, dir)?;
    crate::sde::client::extract_files(zip_path, &[marker], dir)?;
    Ok(())
}

/// The catalog and the engine on one SDE build.
pub struct Simulator {
    pub catalog: Catalog,
    pub engine: Engine,
}

impl Simulator {
    /// Loads both from the SDE files in `data_dir`. Without a cache
    /// directory the engine adapts the data anew on every load.
    pub fn load(data_dir: &Path, cache_dir: Option<&Path>) -> Result<Self, String> {
        let catalog = Catalog::load(data_dir)?;
        let engine = Engine::load(data_dir, cache_dir, catalog.skills.clone())?;
        Ok(Self { catalog, engine })
    }
}

/// Searches the solver runs at once. Each one spreads over half the
/// machine's cores, so more than this and they only slow each other
/// down, and the rest of the API with them; further requests wait.
const SOLVES_AT_ONCE: usize = 2;

/// How long ESI's market prices are kept before they are asked for
/// again. ESI itself refreshes them about once an hour.
const MARKET_PRICES_KEPT: Duration = Duration::from_secs(60 * 60);

/// How long to wait before asking ESI again after it failed, so a
/// search does not hammer an ESI that is down.
const MARKET_PRICES_RETRY: Duration = Duration::from_secs(60);

/// ESI's market prices, with when they are due to be asked for again.
type KeptPrices = (Instant, Arc<solver::Prices>);

/// The simulator as the router holds it: loaded on first use, since the
/// SDE files may only arrive after the server started (a first
/// `sde_import` beside a running API), and shared from then on.
#[derive(Clone)]
pub struct Handle(Arc<Inner>);

struct Inner {
    /// Where to load from: the data and, to keep the engine's adapted
    /// data between starts, a cache directory. None once loaded for good.
    source: Option<(PathBuf, Option<PathBuf>)>,
    simulator: Mutex<Option<Arc<Simulator>>>,
    solves: Semaphore,
    /// What ESI says types go for; see [`Handle::market_prices`].
    prices: tokio::sync::Mutex<Option<KeptPrices>>,
}

impl Handle {
    /// The simulator on the SDE files in `data_dir`, loaded when first
    /// asked for.
    pub fn at(data_dir: PathBuf, cache_dir: Option<PathBuf>) -> Self {
        Self(Arc::new(Inner {
            source: Some((data_dir, cache_dir)),
            simulator: Mutex::new(None),
            solves: Semaphore::new(SOLVES_AT_ONCE),
            prices: tokio::sync::Mutex::new(None),
        }))
    }

    /// The simulator on the directories the environment names.
    pub fn from_env() -> Self {
        Self::at(data_dir(), Some(cache_dir()))
    }

    /// A simulator that is loaded already.
    pub fn loaded(simulator: Arc<Simulator>) -> Self {
        Self(Arc::new(Inner {
            source: None,
            simulator: Mutex::new(Some(simulator)),
            solves: Semaphore::new(SOLVES_AT_ONCE),
            prices: tokio::sync::Mutex::new(None),
        }))
    }

    /// The simulator, loaded now if it was not yet. None while there is
    /// no data to load it from; the next call tries again.
    pub async fn get(&self) -> Option<Arc<Simulator>> {
        if let Some(simulator) = self.0.simulator.lock().expect("simulator lock").clone() {
            return Some(simulator);
        }
        let inner = Arc::clone(&self.0);
        tokio::task::spawn_blocking(move || {
            let (data_dir, cache_dir) = inner.source.as_ref()?;
            let mut slot = inner.simulator.lock().expect("simulator lock");
            if slot.is_none() {
                match Simulator::load(data_dir, cache_dir.as_deref()) {
                    Ok(simulator) => {
                        tracing::info!(
                            build = %simulator.catalog.build,
                            "fitting simulator loaded"
                        );
                        *slot = Some(Arc::new(simulator));
                    }
                    Err(error) => tracing::warn!(%error, "fitting simulator not available"),
                }
            }
            slot.clone()
        })
        .await
        .ok()
        .flatten()
    }

    /// ESI's average price of every traded type, kept for an hour. The
    /// prices the solver has for whatever `market_histories` does not
    /// track, which is most plain modules and every rig. When ESI does
    /// not answer, the last prices it gave stand in, or none.
    pub async fn market_prices(&self, esi: &crate::esi::EsiClient) -> Arc<solver::Prices> {
        // Held across the request: searches that start together wait for
        // one answer instead of each asking.
        let mut kept = self.0.prices.lock().await;
        if let Some((due, prices)) = kept.as_ref()
            && Instant::now() < *due
        {
            return Arc::clone(prices);
        }
        let (keep, prices) = match esi.market_prices().await {
            Ok(rows) => {
                let prices = rows
                    .into_iter()
                    .filter_map(|row| {
                        Some((
                            data::TypeId::try_from(row.type_id).ok()?,
                            row.average_price?,
                        ))
                    })
                    .collect();
                (MARKET_PRICES_KEPT, Arc::new(prices))
            }
            Err(error) => {
                tracing::warn!(%error, "no market prices from ESI for the fitting solver");
                let last = kept.as_ref().map(|(_, prices)| Arc::clone(prices));
                (MARKET_PRICES_RETRY, last.unwrap_or_default())
            }
        };
        *kept = Some((Instant::now() + keep, Arc::clone(&prices)));
        prices
    }

    /// A turn at the solver: held for as long as a search runs.
    pub async fn solve_permit(&self) -> tokio::sync::SemaphorePermit<'_> {
        self.0
            .solves
            .acquire()
            .await
            .expect("the semaphore is never closed")
    }
}
