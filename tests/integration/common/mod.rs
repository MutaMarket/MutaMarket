//! Shared helpers around the legacy characterization fixtures: 445 real
//! modules with their exact expected outputs. Any `ReferenceData` — however
//! it was loaded — must reproduce them.

// Not every suite uses every helper.
#![allow(dead_code)]

pub mod db;
pub mod fitting;
pub mod http;

use std::fs::File;

/// Holds the environment for one test. The tests that change process env
/// vars live in their own binary (`tests/integration_env`), so the parallel
/// suites never read the environment while it is being written; inside
/// that binary each test holds this for its whole run.
pub async fn lock_env() -> tokio::sync::MutexGuard<'static, ()> {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    LOCK.lock().await
}

/// Restores an env var's original state on drop, so a test's change does
/// not leak into the next one.
pub struct EnvGuard {
    key: &'static str,
    previous: Option<String>,
}

impl EnvGuard {
    /// Captures the var's current value without changing it; the test
    /// mutates it freely afterwards and drop restores the original.
    ///
    /// SAFETY contract: only for tests holding [`lock_env`], so no other
    /// thread reads the environment concurrently.
    pub fn capture(key: &'static str) -> Self {
        Self {
            key,
            previous: std::env::var(key).ok(),
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        unsafe {
            match &self.previous {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

use mutamarket::mutation::calculator::{DogmaAttribute, average_fraction, calculate};
use mutamarket::mutation::reference::{ContextCache, ReferenceData};
use serde::Deserialize;

#[derive(Deserialize)]
pub struct Fixture {
    pub type_id: i64,
    pub modules: Vec<ModuleFixture>,
}

#[derive(Deserialize)]
pub struct ModuleFixture {
    pub module_id: i64,
    pub source_type_id: i64,
    pub mutaplasmid_id: i64,
    pub creator_id: i64,
    pub input_attributes: Vec<InputAttribute>,
    pub expected: Expected,
}

#[derive(Deserialize)]
pub struct InputAttribute {
    pub attribute_id: i64,
    pub value: f64,
}

#[derive(Deserialize)]
pub struct Expected {
    pub average_fraction: f64,
    pub attributes: Vec<ExpectedAttribute>,
}

#[derive(Deserialize)]
pub struct ExpectedAttribute {
    pub attribute_id: i64,
    pub value: f64,
    pub base_value: f64,
    pub fraction: f64,
    pub fraction_type: f64,
    pub fraction_absolute: f64,
    pub bar: i64,
    pub is_derived: bool,
    pub is_virtual: bool,
}

/// All module-parsing fixtures, sorted by file name.
pub fn load_module_fixtures() -> Vec<Fixture> {
    let mut paths: Vec<_> = std::fs::read_dir("tests/fixtures/module_parsing")
        .expect("fixture directory")
        .map(|entry| entry.expect("fixture entry").path())
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "no module parsing fixtures found");

    paths
        .iter()
        .map(|path| {
            serde_json::from_reader(File::open(path).expect("fixture file")).expect("fixture JSON")
        })
        .collect()
}

pub fn fixture_dogma(module: &ModuleFixture) -> Vec<DogmaAttribute> {
    module
        .input_attributes
        .iter()
        .map(|attribute| DogmaAttribute {
            attribute_id: attribute.attribute_id,
            value: attribute.value,
        })
        .collect()
}

/// Same tolerance as the legacy characterization test.
pub fn matches(expected: f64, actual: f64) -> bool {
    (expected - actual).abs() <= f64::max(1e-9, expected.abs() * 1e-9)
}

/// Rolls the fixtures snapshot as unbarred that we deliberately score.
///
/// The snapshots are legacy exports and stay untouched. Legacy filed
/// `Exigent` and `Radical` with the weak mutaplasmid grades, so a
/// best-possible roll on either earned nothing; they are the only grades
/// their module families have, so they earn gold and brown here like any
/// other top grade. See `WEAK_MUTATORS` in `src/mutation/bars.rs`.
///
/// (module id, attribute id, the bar we score it).
pub const BAR_DIVERGENCES: [(i64, i64, i64); 2] = [
    // Light Mutated Drone, worst-possible roll on an Exigent mutaplasmid.
    (1_044_577_885_030, 160, -1),
    // Mutated Drone Damage Amplifier, best-possible on a Radical.
    (1_051_525_237_694, 50, 1),
];

pub fn assert_reference_matches_fixtures(reference: &ReferenceData) {
    let fixtures = load_module_fixtures();

    let mut failures = Vec::new();
    let mut modules_checked = 0usize;
    let mut contexts = ContextCache::new(reference);

    for fixture in &fixtures {
        for module in &fixture.modules {
            modules_checked += 1;
            let context = format!("module {} (type {})", module.module_id, fixture.type_id);

            let Some(mutation_context) =
                contexts.context(module.mutaplasmid_id, module.source_type_id)
            else {
                failures.push(format!("{context}: no mutation context"));
                continue;
            };

            let dogma: Vec<DogmaAttribute> = module
                .input_attributes
                .iter()
                .map(|attribute| DogmaAttribute {
                    attribute_id: attribute.attribute_id,
                    value: attribute.value,
                })
                .collect();

            let results = calculate(mutation_context, &dogma);

            if results.len() != module.expected.attributes.len() {
                failures.push(format!(
                    "{context}: expected {} attributes, got {}",
                    module.expected.attributes.len(),
                    results.len(),
                ));
            }

            for expected in &module.expected.attributes {
                let attribute_context = format!("{context}, attribute {}", expected.attribute_id);

                let Some(result) = results
                    .iter()
                    .find(|result| result.attribute_id == expected.attribute_id)
                else {
                    failures.push(format!("{attribute_context}: missing result"));
                    continue;
                };

                let checks: [(&str, f64, f64); 5] = [
                    ("value", expected.value, result.value),
                    ("base_value", expected.base_value, result.base_value),
                    ("fraction", expected.fraction, result.fraction),
                    (
                        "fraction_type",
                        expected.fraction_type,
                        result.fraction_type,
                    ),
                    (
                        "fraction_absolute",
                        expected.fraction_absolute,
                        result.fraction_absolute,
                    ),
                ];

                for (field, expected_value, actual_value) in checks {
                    if !matches(expected_value, actual_value) {
                        failures.push(format!(
                            "{attribute_context}, {field}: expected {expected_value}, got {actual_value}"
                        ));
                    }
                }

                // The fixtures stay pure legacy exports, so the two rolls
                // we deliberately score differently are named here rather
                // than edited into the snapshots.
                let expected_bar = BAR_DIVERGENCES
                    .iter()
                    .find(|(module_id, attribute_id, _)| {
                        *module_id == module.module_id && *attribute_id == expected.attribute_id
                    })
                    .map(|(_, _, bar)| *bar);

                match expected_bar {
                    Some(bar) => {
                        if expected.bar == bar {
                            failures.push(format!(
                                "{attribute_context}: listed as a bar divergence but the legacy \
                                 snapshot already says {bar}; drop the entry",
                            ));
                        } else if result.bar.as_int() != bar {
                            failures.push(format!(
                                "{attribute_context}, bar: expected the documented divergence {bar}, got {}",
                                result.bar.as_int(),
                            ));
                        }
                    }
                    None if expected.bar != result.bar.as_int() => {
                        failures.push(format!(
                            "{attribute_context}, bar: expected {}, got {}",
                            expected.bar,
                            result.bar.as_int(),
                        ));
                    }
                    None => {}
                }
                if expected.is_derived != result.is_derived {
                    failures.push(format!("{attribute_context}: is_derived mismatch"));
                }
                if expected.is_virtual != result.is_virtual {
                    failures.push(format!("{attribute_context}: is_virtual mismatch"));
                }
            }

            let actual_average = average_fraction(&results);
            if !actual_average
                .is_some_and(|actual| matches(module.expected.average_fraction, actual))
            {
                failures.push(format!(
                    "{context}, average_fraction: expected {}, got {actual_average:?}",
                    module.expected.average_fraction,
                ));
            }
        }
    }

    assert!(
        failures.is_empty(),
        "{} of {modules_checked} modules diverge from the legacy snapshots (showing up to 40):\n{}",
        failures.len(),
        failures
            .iter()
            .take(40)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n"),
    );

    // The committed legacy fixture set contains exactly 445 modules; anything
    // else means the fixtures were not fully loaded (or were regenerated
    // without updating this expectation).
    assert_eq!(modules_checked, 445);
}

/// Links a module to a live public contract, creating the region, issuer
/// stub and contract row on the way — the minimum for-sale state the
/// legacy browse visibility requires.
#[allow(clippy::too_many_arguments)]
pub async fn attach_contract(
    pool: &sqlx::PgPool,
    module_id: i64,
    contract_id: i64,
    contract_type: &str,
    unified_price: f64,
    abyssal_count: i32,
    non_abyssal_count: i32,
    plex_count: i32,
) {
    sqlx::query(
        "insert into regions (id, name) values (10000002, 'The Forge') on conflict (id) do nothing",
    )
    .execute(pool)
    .await
    .expect("seed region");

    sqlx::query(
        "insert into characters (id, name) values (90999999, '') on conflict (id) do nothing",
    )
    .execute(pool)
    .await
    .expect("seed issuer");

    sqlx::query(
        "insert into contracts
         (id, region_id, issuer_id, type, unified_price, price, abyssal_modules_count,
          non_abyssal_modules_count, plex_count, date_issued, date_expired)
         values ($1, 10000002, 90999999, $2, $3, $3, $4, $5, $6, now(), now() + interval '7 days')
         on conflict (id) do update set
             type = excluded.type,
             unified_price = excluded.unified_price,
             price = excluded.price,
             abyssal_modules_count = excluded.abyssal_modules_count,
             non_abyssal_modules_count = excluded.non_abyssal_modules_count,
             plex_count = excluded.plex_count",
    )
    .bind(contract_id)
    .bind(contract_type)
    .bind(unified_price)
    .bind(abyssal_count)
    .bind(non_abyssal_count)
    .bind(plex_count)
    .execute(pool)
    .await
    .expect("seed contract");

    sqlx::query("update modules set latest_contract_id = $1 where id = $2")
        .bind(contract_id)
        .bind(module_id)
        .execute(pool)
        .await
        .expect("link module contract");
}

/// The key set of one module card under the legacy `withDefaultRelations`
/// loadout, which every module-listing endpoint emits: the base resource
/// for guests, plus the viewer's `asset` and `note` keys (present, null
/// when the viewer owns or annotated nothing) once signed in. `extra`
/// names the endpoint-specific keys on top (`training_module`,
/// `collection_note`).
/// The stub seller character owning the public assets seeded by
/// [`publish_asset`].
pub const PUBLIC_SELLER_CHARACTER_ID: i64 = 90999998;

/// Lists a module as a MutaMarket sell listing without a contract: a
/// published (public) asset row of a stub seller, the other for-sale
/// state the legacy `whereHasPublicAssets` branch matches. Unlinks any
/// contract another suite may have attached.
pub async fn publish_asset(pool: &sqlx::PgPool, module_id: i64, type_id: i64) {
    sqlx::query(
        "insert into characters (id, name) values ($1, 'Public Seller') on conflict (id) do nothing",
    )
    .bind(PUBLIC_SELLER_CHARACTER_ID)
    .execute(pool)
    .await
    .expect("seed seller");

    sqlx::query("update modules set latest_contract_id = null where id = $1")
        .bind(module_id)
        .execute(pool)
        .await
        .expect("unlink module contract");

    let asset_id: i64 = sqlx::query_scalar(
        "insert into assets
         (character_id, item_id, type_id, location_flag, location_type, quantity, is_abyssal)
         values ($1, $2, $3, 'Hangar', 'station', 1, true)
         on conflict (character_id, item_id) do update set type_id = excluded.type_id
         returning id",
    )
    .bind(PUBLIC_SELLER_CHARACTER_ID)
    .bind(module_id)
    .bind(type_id)
    .fetch_one(pool)
    .await
    .expect("seed asset");

    sqlx::query(
        "insert into public_assets (character_id, asset_id, module_id) values ($1, $2, $3)
         on conflict (character_id, asset_id) do update set module_id = excluded.module_id",
    )
    .bind(PUBLIC_SELLER_CHARACTER_ID)
    .bind(asset_id)
    .bind(module_id)
    .execute(pool)
    .await
    .expect("publish asset");
}

pub fn assert_default_module_keys(module: &serde_json::Value, signed_in: bool, extra: &[&str]) {
    let mut expected = vec![
        "average_fraction",
        "contract",
        "creator",
        "estimated_value",
        "estimated_value_updated_at",
        "id",
        "mutaplasmid",
        "mutated_attributes",
        "public_asset",
        "slug",
        "source_type",
        "type",
    ];
    if signed_in {
        expected.extend(["asset", "note"]);
    }
    expected.extend_from_slice(extra);
    expected.sort_unstable();

    let mut keys: Vec<&str> = module
        .as_object()
        .expect("module object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys, expected,
        "module key set diverges from the legacy withDefaultRelations loadout"
    );
}
