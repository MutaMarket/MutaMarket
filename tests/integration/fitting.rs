//! Behavior tests for the fitting simulator (`/api/fitting/*`), driven
//! through the real router on the SDE fixture in
//! `tests/fixtures/fitting/sde`: the EFT parser and exporter, the
//! engine's numbers for a pinned fit, the type search, and the damage
//! solver with the market's modules, abyssal modules on contracts and
//! the signed-in user's own.
//!
//! The engine's numbers are characterization values: what refine at the
//! pinned revision computes for the fixture's SDE build. They move when
//! either is bumped, and only then.
//!
//! Needs the local database: `docker compose up -d postgres`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::http::StatusCode;
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::common::fitting::{PREMIUM_SESSION, router, simulator};
use crate::common::http::request;
use mutamarket::fitting::data::{Kind, Slot};
use mutamarket::fitting::eft::{self, ParseError};

/// A Vargur with two of its six low slots and one of its two rig slots
/// free, everything on it in the fixture.
const VARGUR: &str = "[Vargur, Fixture]
Gyrostabilizer II
Gyrostabilizer II
Tracking Enhancer II
Damage Control II
[Empty Low slot]

Large Micro Jump Drive
Tracking Computer II, Optimal Range Script
Sensor Booster II

800mm Repeating Cannon II, Hail L
800mm Repeating Cannon II, Hail L
800mm Repeating Cannon II, Hail L
800mm Repeating Cannon II, Hail L
Bastion Module I

Large Projectile Burst Aerator I
[Empty Rig slot]

Hobgoblin II x5
";

/// The Vargur as the exporter writes it back: racks filled up to the
/// hull's slots.
const VARGUR_EXPORTED: &str = "[Vargur, Fixture]
Gyrostabilizer II
Gyrostabilizer II
Tracking Enhancer II
Damage Control II
[Empty Low slot]
[Empty Low slot]

Large Micro Jump Drive
Tracking Computer II, Optimal Range Script
Sensor Booster II
[Empty Med slot]
[Empty Med slot]
[Empty Med slot]

800mm Repeating Cannon II, Hail L
800mm Repeating Cannon II, Hail L
800mm Repeating Cannon II, Hail L
800mm Repeating Cannon II, Hail L
Bastion Module I
[Empty High slot]
[Empty High slot]

Large Projectile Burst Aerator I
[Empty Rig slot]


Hobgoblin II x5
";

const VARGUR_TYPE: i64 = 28665;
const GYROSTABILIZER_II: i64 = 519;
const TOBIAS_GYROSTABILIZER: i64 = 14542;
const SHAQIL_GYROSTABILIZER: i64 = 15447;
const ABYSSAL_GYROSTABILIZER: i64 = 49730;
const UNSTABLE_GYROSTABILIZER_MUTAPLASMID: i64 = 49733;
const BURST_AERATOR_I: i64 = 26046;
const BURST_AERATOR_II: i64 = 26430;
const COLLISION_ACCELERATOR_I: i64 = 26048;
const DAMAGE_CONTROL_II: i64 = 2048;
const WARRIOR_II: i64 = 2488;

/// Meta groups: an abyssal module's is its base type's.
const TECH_II: i64 = 2;
const OFFICER: i64 = 5;

/// The dogma attributes a gyrostabilizer's mutaplasmid rolls.
const CPU: i64 = 50;
const DAMAGE_MULTIPLIER: i64 = 64;
const SPEED_MULTIPLIER: i64 = 204;

/// The best an Unstable mutaplasmid rolls on a Gyrostabilizer II: 2%
/// more damage on its 1.1, 2.5% off its 0.895 rate of fire multiplier,
/// 20% off its 30 CPU.
const BEST_ROLL: [(i64, f64); 3] = [
    (CPU, 24.0),
    (DAMAGE_MULTIPLIER, 1.122),
    (SPEED_MULTIPLIER, 0.872_625),
];

const REGION: i64 = 10_000_002;
const SELLER: i64 = 2_117_000_001;
const PILOT: i64 = 2_117_000_002;
const CONTRACT: i64 = 217_000_001;
const BUNDLE_CONTRACT: i64 = 217_000_002;
const LISTED_MODULE: i64 = 1_047_000_000_001;
const BUNDLED_MODULE: i64 = 1_047_000_000_002;
const OWNED_MODULE: i64 = 1_047_000_000_003;
const LISTED_PRICE: f64 = 750_000_000.0;
const SESSION: &str = "fitting-pilot-session";

/// How far a number of the engine's may be off its pinned value, as a
/// share of it.
const TOLERANCE: f64 = 1e-9;

#[track_caller]
fn assert_close(actual: &Value, expected: f64) {
    let actual = actual.as_f64().expect("a number");
    assert!(
        (actual - expected).abs() <= expected.abs() * TOLERANCE,
        "{actual} is not {expected}"
    );
}

/// An object's keys, sorted.
#[track_caller]
fn keys(value: &Value) -> Vec<&str> {
    let mut keys: Vec<&str> = value
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    keys
}

async fn post(app: &Router, path: &str, body: Value) -> (StatusCode, Value) {
    let response = request("POST", path)
        .session(Some(PREMIUM_SESSION))
        .json(Some(body))
        .send(app)
        .await;
    (response.status, response.json())
}

async fn simulate(app: &Router, text: &str) -> Value {
    let (status, body) = post(app, "/api/fitting/fit", json!({ "eft": text })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// The type ids of an outcome's picks, in order.
fn pick_types(picks: &Value) -> Vec<i64> {
    picks
        .as_array()
        .expect("picks")
        .iter()
        .map(|pick| pick["type"]["id"].as_i64().expect("a type id"))
        .collect()
}

/// An abyssal gyrostabilizer made from a Gyrostabilizer II with the best
/// roll there is.
async fn seed_module(pool: &PgPool, id: i64) {
    sqlx::query(
        "insert into modules (id, type_id, source_type_id, mutaplasmid_id)
         values ($1, $2, $3, $4)",
    )
    .bind(id)
    .bind(ABYSSAL_GYROSTABILIZER)
    .bind(GYROSTABILIZER_II)
    .bind(UNSTABLE_GYROSTABILIZER_MUTAPLASMID)
    .execute(pool)
    .await
    .expect("seed module");
    for (attribute, value) in BEST_ROLL {
        sqlx::query(
            "insert into mutated_attributes
                 (module_id, attribute_id, type_id, value, base_value,
                  fraction, fraction_type, fraction_absolute)
             values ($1, $2, $3, $4, $4, 1, 1, 1)",
        )
        .bind(id)
        .bind(attribute)
        .bind(ABYSSAL_GYROSTABILIZER)
        .bind(value)
        .execute(pool)
        .await
        .expect("seed mutated attribute");
    }
}

/// Puts a module up on an item-exchange contract with `others` other
/// items beside it.
async fn seed_contract(pool: &PgPool, contract: i64, module: i64, price: f64, others: i32) {
    sqlx::query("insert into regions (id, name) values ($1, 'The Forge') on conflict do nothing")
        .bind(REGION)
        .execute(pool)
        .await
        .expect("seed region");
    sqlx::query(
        "insert into characters (id, name) values ($1, 'Fitting Seller') on conflict do nothing",
    )
    .bind(SELLER)
    .execute(pool)
    .await
    .expect("seed seller");
    sqlx::query(
        "insert into contracts
             (id, region_id, issuer_id, type, price, unified_price,
              abyssal_modules_count, non_abyssal_modules_count)
         values ($1, $2, $3, 'item_exchange', $4, $4, 1, $5)",
    )
    .bind(contract)
    .bind(REGION)
    .bind(SELLER)
    .bind(price)
    .bind(others)
    .execute(pool)
    .await
    .expect("seed contract");
    sqlx::query(
        "update modules set latest_contract_id = $1, latest_contract_price = $2 where id = $3",
    )
    .bind(contract)
    .bind(price)
    .bind(module)
    .execute(pool)
    .await
    .expect("link contract");
}

/// A signed-in pilot holding `module` in a hangar.
async fn seed_owner(pool: &PgPool, module: i64, flag: &str) {
    let user: i64 =
        sqlx::query_scalar("insert into users (name) values ('Fitting Pilot') returning id")
            .fetch_one(pool)
            .await
            .expect("seed user");
    sqlx::query(
        "insert into characters (id, name, user_id, premium_paid_until)
         values ($1, 'Fitting Pilot', $2, now() + interval '30 days')",
    )
    .bind(PILOT)
    .bind(user)
    .execute(pool)
    .await
    .expect("seed pilot");
    sqlx::query(
        "insert into sessions (token, user_id, active_character_id, expires_at)
         values ($1, $2, $3, now() + interval '1 day')",
    )
    // Sessions are stored by their token's hash.
    .bind(mutamarket::auth::session::token_hash(SESSION))
    .bind(user)
    .bind(PILOT)
    .execute(pool)
    .await
    .expect("seed session");
    sqlx::query(
        "insert into assets (character_id, item_id, type_id, location_id,
                             is_abyssal, location_type, location_flag, quantity)
         values ($1, $2, $3, 60003760, true, 'station', $4, 1)",
    )
    .bind(PILOT)
    .bind(module)
    .bind(ABYSSAL_GYROSTABILIZER)
    .bind(flag)
    .execute(pool)
    .await
    .expect("seed asset");
}

#[test]
fn the_catalog_says_what_an_item_is() {
    let simulator = simulator();
    let catalog = &simulator.catalog;

    let vargur = catalog.find("  vargur ").expect("found whatever the case");
    assert_eq!(i64::from(vargur.id), VARGUR_TYPE);
    assert_eq!(vargur.kind, Kind::Ship);

    let gyro = catalog.find("Gyrostabilizer II").expect("gyrostabilizer");
    assert_eq!(gyro.kind, Kind::Module(Slot::Low));
    assert!(!gyro.activatable, "a passive module is fitted online");
    let cannon = catalog.find("800mm Repeating Cannon II").expect("cannon");
    assert_eq!(cannon.kind, Kind::Module(Slot::High));
    assert!(cannon.activatable);
    let hail = catalog.find("Hail L").expect("hail");
    assert_eq!(hail.kind, Kind::Charge);
    assert!(hail.fits_in(cannon));
    assert!(!catalog.find("Hail S").expect("small hail").fits_in(cannon));
    assert_eq!(
        catalog
            .find("Large Projectile Burst Aerator I")
            .map(|t| t.kind),
        Some(Kind::Module(Slot::Rig))
    );
    assert_eq!(
        catalog.find("Hobgoblin II").map(|t| t.kind),
        Some(Kind::Drone)
    );
    assert_eq!(
        catalog
            .find("Unstable Gyrostabilizer Mutaplasmid")
            .map(|t| t.kind),
        Some(Kind::Mutaplasmid)
    );
    assert!(catalog.find("Garmur").is_none(), "not in the fixture");

    // A type's variations hang off its T1 parent, by meta level and name.
    let names: Vec<&str> = catalog
        .variations_of(gyro.id)
        .iter()
        .map(|&id| catalog.get(id).expect("a variation").name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "Gyrostabilizer I",
            "Counterbalanced Compact Gyrostabilizer",
            "Gyrostabilizer II",
            "'Basic' Gyrostabilizer",
            "'Kindred' Gyrostabilizer",
            "Vadari's Custom Gyrostabilizer",
            "Domination Gyrostabilizer",
            "Republic Fleet Gyrostabilizer",
            "Mizuro's Modified Gyrostabilizer",
            "Hakim's Modified Gyrostabilizer",
            "Shaqil's Modified Gyrostabilizer",
            "Gotan's Modified Gyrostabilizer",
            "Tobias' Modified Gyrostabilizer",
        ]
    );

    assert_eq!(catalog.attr(gyro.id, DAMAGE_MULTIPLIER as i32), Some(1.1));
    assert_eq!(
        catalog.attr_name(DAMAGE_MULTIPLIER as i32),
        Some("damageMultiplier")
    );
    assert_eq!(
        catalog.attr_by_name("DAMAGEmultiplier"),
        Some(DAMAGE_MULTIPLIER as i32)
    );
    assert!(catalog.high_is_good(DAMAGE_MULTIPLIER as i32));
    assert!(!catalog.high_is_good(CPU as i32));
    assert_eq!(
        catalog.mutaplasmids.result(
            UNSTABLE_GYROSTABILIZER_MUTAPLASMID as i32,
            GYROSTABILIZER_II as i32
        ),
        Some(ABYSSAL_GYROSTABILIZER as i32)
    );
}

#[test]
fn eft_text_that_is_no_fit_says_why() {
    let simulator = simulator();
    let catalog = &simulator.catalog;
    assert_eq!(eft::parse(catalog, " \n\n"), Err(ParseError::Empty));
    assert_eq!(
        eft::parse(catalog, "Gyrostabilizer II"),
        Err(ParseError::NoHeader)
    );
    assert_eq!(
        eft::parse(catalog, "[Garmur, Kite]"),
        Err(ParseError::UnknownShip("Garmur".to_owned()))
    );
    // A module is no ship.
    assert_eq!(
        eft::parse(catalog, "[Gyrostabilizer II, x]"),
        Err(ParseError::UnknownShip("Gyrostabilizer II".to_owned()))
    );
}

#[tokio::test]
async fn a_pasted_fit_comes_back_with_its_numbers() {
    let (pool, _db) = crate::common::db::fresh().await;
    let app = router(pool).await;
    let body = simulate(&app, VARGUR).await;

    assert_eq!(keys(&body), ["eft", "fit", "stats", "unknown"]);
    assert_eq!(body["eft"], VARGUR_EXPORTED);
    assert_eq!(body["unknown"], json!([]));

    let fit = &body["fit"];
    assert_eq!(
        keys(fit),
        [
            "boosters",
            "drones",
            "extra",
            "high",
            "implants",
            "low",
            "mid",
            "name",
            "rigs",
            "ship",
            "subsystems"
        ]
    );
    assert_eq!(fit["name"], "Fixture");
    assert_eq!(fit["ship"], json!({ "id": VARGUR_TYPE, "name": "Vargur" }));
    let cannon = json!({
        "type": { "id": 2929, "name": "800mm Repeating Cannon II" },
        "charge": { "id": 12779, "name": "Hail L" },
        "state": "active",
        "mutation": null,
        "module_id": null,
    });
    let plain = |id: i64, name: &str, state: &str| {
        json!({
            "type": { "id": id, "name": name },
            "charge": null,
            "state": state,
            "mutation": null,
            "module_id": null,
        })
    };
    // Racks are filled up to the hull's seven, six and six slots.
    assert_eq!(
        fit["high"],
        json!([
            cannon,
            cannon,
            cannon,
            cannon,
            plain(33400, "Bastion Module I", "active"),
            null,
            null
        ])
    );
    assert_eq!(
        fit["mid"],
        json!([
            plain(4383, "Large Micro Jump Drive", "active"),
            {
                "type": { "id": 1978, "name": "Tracking Computer II" },
                "charge": { "id": 28999, "name": "Optimal Range Script" },
                "state": "active",
                "mutation": null,
                "module_id": null,
            },
            plain(1952, "Sensor Booster II", "active"),
            null,
            null,
            null
        ])
    );
    assert_eq!(
        fit["low"],
        json!([
            plain(GYROSTABILIZER_II, "Gyrostabilizer II", "online"),
            plain(GYROSTABILIZER_II, "Gyrostabilizer II", "online"),
            plain(1999, "Tracking Enhancer II", "online"),
            plain(DAMAGE_CONTROL_II, "Damage Control II", "online"),
            null,
            null
        ])
    );
    assert_eq!(
        fit["rigs"],
        json!([{ "id": BURST_AERATOR_I, "name": "Large Projectile Burst Aerator I" }, null])
    );
    assert_eq!(fit["subsystems"], json!([]));
    assert_eq!(
        fit["drones"],
        json!([{ "type": { "id": 2456, "name": "Hobgoblin II" }, "count": 5, "active": 5 }])
    );
    assert_eq!(fit["implants"], json!([]));
    assert_eq!(fit["boosters"], json!([]));
    assert_eq!(fit["extra"], json!([]));

    let stats = &body["stats"];
    assert_eq!(
        keys(stats),
        ["damage", "ehp", "problems", "resources", "slots"]
    );
    assert_eq!(
        stats["slots"],
        json!({
            "high": { "used": 5, "total": 7 },
            "mid": { "used": 3, "total": 6 },
            "low": { "used": 4, "total": 6 },
            "rig": { "used": 1, "total": 2 },
            "subsystem": { "used": 0, "total": 0 },
            "turret": { "used": 4, "total": 4 },
            "launcher": { "used": 0, "total": 0 },
            "drones": { "used": 5, "total": 5 },
        })
    );
    assert_eq!(
        stats["resources"],
        json!({
            "cpu": { "used": 340.5, "output": 750.0 },
            "powergrid": { "used": 9222.0, "output": 16125.0 },
            "calibration": { "used": 200.0, "output": 400.0 },
            "drone_bandwidth": { "used": 25.0, "output": 50.0 },
            "drone_bay": { "used": 25.0, "output": 75.0 },
        })
    );
    assert_eq!(
        keys(&stats["damage"]),
        ["dps", "drone_dps", "volley", "weapon_dps"]
    );
    assert_close(&stats["damage"]["dps"], 2_326.628_811_569_781);
    assert_close(&stats["damage"]["weapon_dps"], 2_226.138_861_569_781);
    assert_close(&stats["damage"]["drone_dps"], 100.489_95);
    assert_close(&stats["damage"]["volley"], 5_242.055_825_471_531);
    assert_close(&stats["ehp"], 78_969.934_924_133_82);
    assert_eq!(stats["problems"], json!([]));
}

/// A Vargur as the game copies it with empty guns.
const VARGUR_UNLOADED: &str = "[Vargur, Unloaded]
Gyrostabilizer II

Tracking Computer II

800mm Repeating Cannon II
800mm Repeating Cannon II, Republic Fleet EMP L
800mm Repeating Cannon II
";

#[tokio::test]
async fn guns_pasted_empty_are_loaded_with_what_hits_hardest() {
    let (pool, _db) = crate::common::db::fresh().await;
    let app = router(pool).await;
    let body = simulate(&app, VARGUR_UNLOADED).await;
    let charge = |rack: &str, at: usize| body["fit"][rack][at]["charge"]["name"].clone();

    // Hail hits harder than the fleet's EMP. A gun pasted loaded keeps
    // what it has, and a script is no ammunition.
    assert_eq!(charge("high", 0), json!("Hail L"));
    assert_eq!(charge("high", 1), json!("Republic Fleet EMP L"));
    assert_eq!(charge("high", 2), json!("Hail L"));
    assert_eq!(body["fit"]["mid"][0]["charge"], Value::Null);
    assert!(body["stats"]["damage"]["dps"].as_f64().expect("dps") > 0.0);
    let text = body["eft"].as_str().expect("eft");
    assert_eq!(
        text.matches("800mm Repeating Cannon II, Hail L\n").count(),
        2
    );

    // So the solver has damage to raise.
    let (status, solved) = post(&app, "/api/fitting/solve", json!({ "fit": body["fit"] })).await;
    assert_eq!(status, StatusCode::OK, "{solved}");
    assert!(
        !solved["outcomes"].as_array().expect("outcomes").is_empty(),
        "{solved}"
    );

    // What the page sends back is taken as it is: a gun unloaded there
    // stays unloaded.
    let mut fit = body["fit"].clone();
    fit["high"][0]["charge"] = Value::Null;
    let (status, edited) = post(&app, "/api/fitting/fit", json!({ "fit": fit })).await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    assert_eq!(edited["fit"]["high"][0]["charge"], Value::Null);
}

/// Drones as pyfa writes abyssal ones: a line each, with a plain stack
/// of another type between them.
const VARGUR_DRONE_LINES: &str = "[Vargur, Drones]

Hobgoblin II x1
Warrior II x3
Hobgoblin II x1
Hobgoblin II x2
";

#[tokio::test]
async fn drones_of_one_type_make_one_stack() {
    let (pool, _db) = crate::common::db::fresh().await;
    let app = router(pool).await;
    let hobgoblins = |count: u32, active: u32| json!({ "type": { "id": 2456, "name": "Hobgoblin II" }, "count": count, "active": active });
    let warriors = |count: u32, active: u32| json!({ "type": { "id": WARRIOR_II, "name": "Warrior II" }, "count": count, "active": active });

    // The page tells the stacks apart by their type, so a type listed
    // on several lines comes back as one stack, where it first stood.
    let pasted = simulate(&app, VARGUR_DRONE_LINES).await;
    assert_eq!(
        pasted["fit"]["drones"],
        json!([hobgoblins(4, 4), warriors(3, 1)])
    );
    assert!(
        pasted["eft"]
            .as_str()
            .expect("eft")
            .contains("\n\nHobgoblin II x4\nWarrior II x3\n")
    );

    // The same for a fit sent as it is: counts and launched drones add up.
    let mut fit = pasted["fit"].clone();
    fit["drones"] = json!([hobgoblins(2, 1), warriors(3, 0), hobgoblins(3, 2)]);
    let (status, body) = post(&app, "/api/fitting/fit", json!({ "fit": fit })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["fit"]["drones"],
        json!([hobgoblins(5, 3), warriors(3, 0)])
    );
}

#[tokio::test]
async fn the_fit_the_page_sends_back_reads_the_same() {
    let (pool, _db) = crate::common::db::fresh().await;
    let app = router(pool).await;
    let pasted = simulate(&app, VARGUR).await;

    let (status, body) = post(&app, "/api/fitting/fit", json!({ "fit": pasted["fit"] })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, pasted);

    // An edit: the damage control comes off, and with it its hit points.
    let mut fit = pasted["fit"].clone();
    fit["low"][3] = Value::Null;
    let (status, body) = post(&app, "/api/fitting/fit", json!({ "fit": fit })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["stats"]["slots"]["low"],
        json!({ "used": 3, "total": 6 })
    );
    assert_eq!(body["fit"]["low"][3], Value::Null);
    assert!(body["stats"]["ehp"].as_f64() < pasted["stats"]["ehp"].as_f64());
    assert_eq!(body["stats"]["damage"], pasted["stats"]["damage"]);

    // Ids are all the page has to send: names and states are filled in.
    let (status, body) = post(
        &app,
        "/api/fitting/fit",
        json!({ "fit": {
            "ship": { "id": VARGUR_TYPE },
            "low": [{ "type": { "id": GYROSTABILIZER_II } }],
        } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["fit"]["name"], "");
    assert_eq!(
        body["fit"]["low"][0],
        json!({
            "type": { "id": GYROSTABILIZER_II, "name": "Gyrostabilizer II" },
            "charge": null,
            "state": "online",
            "mutation": null,
            "module_id": null,
        })
    );
    assert_eq!(body["fit"]["low"].as_array().map(Vec::len), Some(6));
    assert_eq!(
        body["eft"].as_str().and_then(|eft| eft.lines().next()),
        Some("[Vargur, MutaMarket]")
    );
}

#[tokio::test]
async fn a_pasted_fit_keeps_its_abyssal_modules() {
    let (pool, _db) = crate::common::db::fresh().await;
    let app = router(pool).await;
    let text = "[Vargur, Rolled]
Gyrostabilizer II [1]
Gyrostabilizer II /OFFLINE
Nanofiber Internal Structure II

Hail L x2000
Hobgoblin II x7

[1] Gyrostabilizer II
  Unstable Gyrostabilizer Mutaplasmid
  damageMultiplier 1.2, speedMultiplier 0.88, madeUp 3
";
    let body = simulate(&app, text).await;

    // Not in the fixture's catalog; the cargo line is no fitted item.
    // Neither is simulated, both are carried along and written back.
    assert_eq!(body["unknown"], json!(["Nanofiber Internal Structure II"]));
    assert_eq!(
        body["fit"]["extra"],
        json!(["Nanofiber Internal Structure II", "Hail L x2000"])
    );
    // The roll is pulled back into the mutaplasmid's range (2% on 1.1),
    // and what the block does not name stays unmutated.
    assert_eq!(
        body["fit"]["low"][0],
        json!({
            "type": { "id": ABYSSAL_GYROSTABILIZER, "name": "Abyssal Gyrostabilizer" },
            "charge": null,
            "state": "online",
            "mutation": {
                "base": { "id": GYROSTABILIZER_II, "name": "Gyrostabilizer II" },
                "mutaplasmid": {
                    "id": UNSTABLE_GYROSTABILIZER_MUTAPLASMID,
                    "name": "Unstable Gyrostabilizer Mutaplasmid"
                },
                "attributes": [
                    { "id": CPU, "value": 30.0 },
                    { "id": DAMAGE_MULTIPLIER, "value": 1.122 },
                    { "id": SPEED_MULTIPLIER, "value": 0.88 },
                ],
            },
            "module_id": null,
        })
    );
    assert_eq!(body["fit"]["low"][1]["state"], "offline");
    assert_eq!(
        body["fit"]["drones"],
        json!([{ "type": { "id": 2456, "name": "Hobgoblin II" }, "count": 7, "active": 5 }])
    );
    let eft = body["eft"].as_str().expect("eft");
    assert!(eft.starts_with(
        "[Vargur, Rolled]\nGyrostabilizer II [1]\nGyrostabilizer II /offline\n[Empty Low slot]\n"
    ));
    assert!(eft.ends_with(
        "Hobgoblin II x7\n\n\nNanofiber Internal Structure II\nHail L x2000\n\n\n\
         [1] Gyrostabilizer II\n  Unstable Gyrostabilizer Mutaplasmid\n  \
         cpu 30, damageMultiplier 1.122, speedMultiplier 0.88\n"
    ));

    // What the page sends back keeps the lines, short of ones that would
    // read as something else in the text.
    let mut edited = body["fit"].clone();
    edited["extra"] = json!(["Hail L x2000", " [Vargur, Other] ", "", "two\nlines"]);
    let (_, sent) = post(&app, "/api/fitting/fit", json!({ "fit": edited })).await;
    assert_eq!(sent["fit"]["extra"], json!(["Hail L x2000"]));
    let mut crowded = body["fit"].clone();
    crowded["extra"] = json!(vec!["Hail L x1"; 101]);
    let (status, refused) = post(&app, "/api/fitting/fit", json!({ "fit": crowded })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        refused,
        json!({ "message": "The fit holds more than a ship can." })
    );

    // The exported text reads back as the same fit.
    let again = simulate(&app, eft).await;
    assert_eq!(again["fit"], body["fit"]);
    assert_eq!(again["stats"], body["stats"]);
}

#[tokio::test]
async fn what_is_no_fit_is_refused_with_its_reason() {
    let (pool, _db) = crate::common::db::fresh().await;
    let app = router(pool).await;
    let refused = |body: Value, message: &'static str| {
        let app = app.clone();
        async move {
            let (status, body) = post(&app, "/api/fitting/fit", body).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{message}");
            assert_eq!(body, json!({ "message": message }));
        }
    };
    refused(json!({}), "Paste a fit to simulate.").await;
    refused(json!({ "eft": "\n \n" }), "Paste a fit to simulate.").await;
    refused(
        json!({ "eft": "Gyrostabilizer II" }),
        "A fit starts with a [Ship, Name] line.",
    )
    .await;
    refused(
        json!({ "eft": "[Garmur, Kite]" }),
        "That is no ship the simulator knows.",
    )
    .await;
    refused(
        json!({ "eft": format!("[Vargur, x]\n{}", "Gyrostabilizer II\n".repeat(2000)) }),
        "That is too long to be a fit.",
    )
    .await;
    refused(
        json!({ "fit": { "ship": { "id": GYROSTABILIZER_II } } }),
        "That is no ship the simulator knows.",
    )
    .await;
    // A low slot module in a high slot, a module as a rig, a charge that
    // is none.
    for fit in [
        json!({ "ship": { "id": VARGUR_TYPE }, "high": [{ "type": { "id": GYROSTABILIZER_II } }] }),
        json!({ "ship": { "id": VARGUR_TYPE }, "rigs": [{ "id": GYROSTABILIZER_II }] }),
        json!({ "ship": { "id": VARGUR_TYPE }, "low": [{
            "type": { "id": GYROSTABILIZER_II }, "charge": { "id": GYROSTABILIZER_II } }] }),
        json!({ "ship": { "id": VARGUR_TYPE }, "drones": [{
            "type": { "id": GYROSTABILIZER_II }, "count": 5 }] }),
    ] {
        refused(
            json!({ "fit": fit }),
            "The fit holds an item that does not go where it is.",
        )
        .await;
    }
    refused(
        json!({ "fit": { "ship": { "id": VARGUR_TYPE }, "low": vec![Value::Null; 9] } }),
        "The fit holds more than a ship can.",
    )
    .await;
}

#[tokio::test]
async fn a_type_search_finds_what_a_slot_takes() {
    let (pool, _db) = crate::common::db::fresh().await;
    let app = router(pool).await;
    let search = |query: &'static str| {
        let app = app.clone();
        async move {
            let response = request("GET", &format!("/api/fitting/types?{query}"))
                .session(Some(PREMIUM_SESSION))
                .send(&app)
                .await;
            (response.status, response.json())
        }
    };

    // Names starting with the text first, then the ones holding it.
    let (status, body) = search("kind=low&q=GYRO").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(keys(&body), ["data"]);
    assert_eq!(
        body["data"],
        json!([
            { "id": 520, "name": "Gyrostabilizer I" },
            { "id": GYROSTABILIZER_II, "name": "Gyrostabilizer II" },
            { "id": 518, "name": "'Basic' Gyrostabilizer" },
            { "id": 21486, "name": "'Kindred' Gyrostabilizer" },
            { "id": 5933, "name": "Counterbalanced Compact Gyrostabilizer" },
            { "id": 13939, "name": "Domination Gyrostabilizer" },
            { "id": 14540, "name": "Gotan's Modified Gyrostabilizer" },
            { "id": 14538, "name": "Hakim's Modified Gyrostabilizer" },
            { "id": 14536, "name": "Mizuro's Modified Gyrostabilizer" },
            { "id": 15806, "name": "Republic Fleet Gyrostabilizer" },
            { "id": SHAQIL_GYROSTABILIZER, "name": "Shaqil's Modified Gyrostabilizer" },
            { "id": TOBIAS_GYROSTABILIZER, "name": "Tobias' Modified Gyrostabilizer" },
            { "id": 44112, "name": "Vadari's Custom Gyrostabilizer" },
        ])
    );
    // A gyrostabilizer is no high slot module.
    assert_eq!(search("kind=high&q=gyro").await.1, json!({ "data": [] }));
    assert_eq!(
        search("kind=drone&q=hob").await.1,
        json!({ "data": [{ "id": 2456, "name": "Hobgoblin II" }] })
    );
    // One letter is no search, and neither is nothing.
    assert_eq!(search("kind=low&q=g").await.1, json!({ "data": [] }));
    assert_eq!(search("kind=low").await.1, json!({ "data": [] }));
    // No more than thirty come back.
    let (_, body) = search("kind=rig&q=er").await;
    assert_eq!(body["data"].as_array().map(Vec::len), Some(30));
    assert_eq!(search("kind=cargo&q=gyro").await.0, StatusCode::BAD_REQUEST);
    // Hulls are not searched: a fit starts from pasted text.
    assert_eq!(search("kind=ship&q=var").await.0, StatusCode::BAD_REQUEST);
    assert_eq!(search("q=gyro").await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_solver_fills_the_damage_slots_from_the_market() {
    let (pool, _db) = crate::common::db::fresh().await;
    let app = router(pool).await;
    let fit = simulate(&app, VARGUR).await["fit"].clone();

    let (status, body) = post(&app, "/api/fitting/solve", json!({ "fit": fit })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        keys(&body),
        ["abyssals_seen", "before", "candidates", "outcomes"]
    );
    assert_eq!(keys(&body["before"]), ["dps"]);
    assert_close(&body["before"]["dps"], 2_326.628_811_569_781);
    // Gyrostabilizers and, for the Hobgoblins, drone damage amplifiers,
    // including six faction weapon upgrades that also boost drones, plus the two
    // projectile rigs at T1 and T2.
    assert_eq!(body["candidates"], 34);
    assert_eq!(body["abyssals_seen"], 0);

    let outcomes = body["outcomes"].as_array().expect("outcomes");
    // Nothing has a price here, so there are no cheaper sets to show.
    assert_eq!(outcomes.len(), 1);
    let best = &outcomes[0];
    assert_eq!(
        keys(best),
        [
            "calibration",
            "cpu",
            "dps",
            "eft",
            "fit",
            "modules",
            "powergrid",
            "price",
            "priced",
            "rigs"
        ]
    );
    // The two fitted gyrostabilizers come off and all four free low
    // slots are searched; a second rig does not fit the calibration.
    assert_eq!(
        pick_types(&best["modules"]),
        [
            TOBIAS_GYROSTABILIZER,
            TOBIAS_GYROSTABILIZER,
            SHAQIL_GYROSTABILIZER,
            SHAQIL_GYROSTABILIZER
        ]
    );
    assert_eq!(pick_types(&best["rigs"]), [BURST_AERATOR_II]);
    assert_eq!(best["rigs"][0]["meta_group_id"], TECH_II);
    assert_eq!(
        best["modules"][0],
        json!({
            "type": { "id": TOBIAS_GYROSTABILIZER, "name": "Tobias' Modified Gyrostabilizer" },
            "price": null,
            "module_id": null,
            "contract_id": null,
            "owned": false,
            "meta_group_id": OFFICER,
        })
    );
    assert_close(&best["dps"], 3_127.043_430_038_925);
    assert_eq!(best["cpu"], json!({ "used": 392.5, "output": 750.0 }));
    assert_eq!(
        best["powergrid"],
        json!({ "used": 9224.0, "output": 16125.0 })
    );
    assert_eq!(
        best["calibration"],
        json!({ "used": 300.0, "output": 400.0 })
    );
    // The fixture has no market prices.
    assert_eq!(best["price"], 0.0);
    assert_eq!(best["priced"], false);
    // The set goes into the freed positions; the rest of the fit stays.
    let low = pick_types(&json!(
        best["fit"]["low"]
            .as_array()
            .expect("low")
            .iter()
            .map(|m| json!({ "type": m["type"] }))
            .collect::<Vec<_>>()
    ));
    assert_eq!(
        low,
        [
            TOBIAS_GYROSTABILIZER,
            TOBIAS_GYROSTABILIZER,
            1999,
            DAMAGE_CONTROL_II,
            SHAQIL_GYROSTABILIZER,
            SHAQIL_GYROSTABILIZER
        ]
    );
    assert_eq!(
        best["fit"]["rigs"],
        json!([{ "id": BURST_AERATOR_II, "name": "Large Projectile Burst Aerator II" }, null])
    );
    assert_eq!(best["fit"]["high"], fit["high"]);
    assert!(best["eft"].as_str().is_some_and(|eft| {
        eft.starts_with("[Vargur, Fixture]\nTobias' Modified Gyrostabilizer\n")
    }));
    // The fit with the set on has its damage.
    let (_, fitted) = post(&app, "/api/fitting/fit", json!({ "fit": best["fit"] })).await;
    assert_close(&fitted["stats"]["damage"]["dps"], 3_127.043_430_038_925);
}

#[tokio::test]
async fn the_solver_keeps_to_the_tiers_and_slots_it_is_given() {
    let (pool, _db) = crate::common::db::fresh().await;
    let app = router(pool).await;
    let fit = simulate(&app, VARGUR).await["fit"].clone();

    // T2 modules only: T1 rigs are always tried, T2 rigs are a tier.
    let (_, body) = post(
        &app,
        "/api/fitting/solve",
        json!({ "fit": fit, "tiers": ["t2"] }),
    )
    .await;
    // The Gyrostabilizer II, the Drone Damage Amplifier II for the
    // Hobgoblins, and the two projectile rigs.
    assert_eq!(body["candidates"], 4);
    let best = &body["outcomes"][0];
    assert_eq!(pick_types(&best["modules"]), [GYROSTABILIZER_II; 4]);
    assert_eq!(
        pick_types(&best["rigs"]),
        [BURST_AERATOR_I, COLLISION_ACCELERATOR_I]
    );

    // Without the refit only the two free low slots and the free rig
    // slot are searched.
    let (_, body) = post(
        &app,
        "/api/fitting/solve",
        json!({ "fit": fit, "tiers": ["t2"], "refit": false }),
    )
    .await;
    let best = &body["outcomes"][0];
    assert_eq!(pick_types(&best["modules"]), [GYROSTABILIZER_II; 2]);
    assert_eq!(best["fit"]["rigs"][0]["id"], BURST_AERATOR_I);
    assert_eq!(best["fit"]["low"][0], fit["low"][0]);

    // A ship with nothing that deals damage has nothing to search.
    let (status, body) = post(
        &app,
        "/api/fitting/solve",
        json!({ "fit": { "ship": { "id": VARGUR_TYPE } } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["outcomes"], json!([]));
    assert_eq!(body["candidates"], 0);
    assert_eq!(body["before"], json!({ "dps": 0.0 }));

    let (status, body) = post(
        &app,
        "/api/fitting/solve",
        json!({ "fit": { "ship": { "id": GYROSTABILIZER_II } } }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body,
        json!({ "message": "That is no ship the simulator knows." })
    );
}

#[tokio::test]
async fn the_solver_can_leave_the_drones_out() {
    let (pool, _db) = crate::common::db::fresh().await;
    let app = router(pool).await;
    let pasted = simulate(&app, VARGUR).await;
    let fit = pasted["fit"].clone();
    let damage = &pasted["stats"]["damage"];
    assert!(damage["drone_dps"].as_f64() > Some(0.0));
    let solve = |drones: Option<bool>| {
        let mut body = json!({ "fit": fit, "tiers": ["t2"] });
        if let Some(drones) = drones {
            body["drones"] = json!(drones);
        }
        let app = app.clone();
        async move { post(&app, "/api/fitting/solve", body).await.1 }
    };

    // Counted unless asked otherwise: the Drone Damage Amplifier II is
    // tried beside the Gyrostabilizer II and the two projectile rigs.
    for counted in [solve(None).await, solve(Some(true)).await] {
        assert_eq!(counted["candidates"], 4);
        assert_eq!(counted["before"]["dps"], damage["dps"]);
    }

    // Left out, the search is for the guns alone: nothing is tried for
    // the Hobgoblins and the numbers are the weapons', while the fit
    // that comes back still has its drones in space.
    let alone = solve(Some(false)).await;
    assert_eq!(alone["candidates"], 3);
    assert_eq!(alone["before"]["dps"], damage["weapon_dps"]);
    let best = &alone["outcomes"][0];
    assert_eq!(pick_types(&best["modules"]), [GYROSTABILIZER_II; 4]);
    assert_eq!(best["fit"]["drones"], fit["drones"]);
    assert_eq!(
        fit["drones"],
        json!([{ "type": { "id": 2456, "name": "Hobgoblin II" }, "count": 5, "active": 5 }])
    );
    assert!(
        best["eft"]
            .as_str()
            .expect("eft")
            .contains("\nHobgoblin II x5\n")
    );
    // The set's damage is the guns' with the set on.
    let (_, fitted) = post(&app, "/api/fitting/fit", json!({ "fit": best["fit"] })).await;
    assert_close(
        &best["dps"],
        fitted["stats"]["damage"]["weapon_dps"]
            .as_f64()
            .expect("weapon dps"),
    );
    assert!(fitted["stats"]["damage"]["drone_dps"].as_f64() > Some(0.0));
}

#[tokio::test]
async fn one_strong_rig_can_beat_two_weaker_ones() {
    let (pool, _db) = crate::common::db::fresh().await;
    let app = router(pool).await;
    let fit = simulate(&app, VARGUR).await["fit"].clone();

    // One T2 rig uses up the calibration a second rig needs, and does
    // more than two T1 rigs all the same: a slot stays empty.
    let (_, body) = post(
        &app,
        "/api/fitting/solve",
        json!({ "fit": fit, "tiers": ["t2", "t2_rigs"] }),
    )
    .await;
    let best = &body["outcomes"][0];
    assert_eq!(pick_types(&best["rigs"]), [BURST_AERATOR_II]);
    assert_eq!(best["fit"]["rigs"][1], Value::Null);
}

#[tokio::test]
async fn the_only_affordable_officer_can_be_below_the_top_three_meta_levels() {
    const MIZURO: i64 = 14536;
    let (pool, _db) = crate::common::db::fresh().await;
    sqlx::query("insert into regions (id, name) values ($1, 'The Forge')")
        .bind(REGION)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "insert into market_histories
            (type_id, region_id, date, average, highest, lowest, order_count, volume)
         values ($1, $2, current_date, 100, 100, 100, 1, 1)",
    )
    .bind(MIZURO)
    .bind(REGION)
    .execute(&pool)
    .await
    .unwrap();
    let app = router(pool).await;
    let fit = simulate(&app, VARGUR).await["fit"].clone();
    let (status, body) = post(
        &app,
        "/api/fitting/solve",
        json!({"fit": fit, "tiers": ["officer"], "budget": {"total": 400}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["candidates"], 1);
    assert_eq!(pick_types(&body["outcomes"][0]["modules"]), [MIZURO; 4]);
    assert_eq!(body["outcomes"][0]["price"], 400.0);
}

#[tokio::test]
async fn a_winning_roll_beyond_the_first_ten_thousand_contracts_is_included() {
    const CHEAPER: i64 = 10_000;
    let (pool, _db) = crate::common::db::fresh().await;
    seed_module(&pool, LISTED_MODULE).await;
    seed_contract(&pool, CONTRACT, LISTED_MODULE, LISTED_PRICE, 0).await;
    // Identical inexpensive rolls occupy a whole attribute batch. Only the last,
    // most expensive contract has the damage bonus from BEST_ROLL.
    sqlx::query(
        "insert into contracts
             (id, region_id, issuer_id, type, price, unified_price,
              abyssal_modules_count, non_abyssal_modules_count)
         select $1::bigint + i, $2, $3, 'item_exchange', 1, 1, 1, 0
         from generate_series(1, $4::bigint) i",
    )
    .bind(CONTRACT)
    .bind(REGION)
    .bind(SELLER)
    .bind(CHEAPER)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into modules (id, type_id, source_type_id, mutaplasmid_id, latest_contract_id)
         select $1::bigint + i, $2, $3, $4, $5::bigint + i from generate_series(1, $6::bigint) i",
    )
    .bind(LISTED_MODULE)
    .bind(ABYSSAL_GYROSTABILIZER)
    .bind(GYROSTABILIZER_II)
    .bind(UNSTABLE_GYROSTABILIZER_MUTAPLASMID)
    .bind(CONTRACT)
    .bind(CHEAPER)
    .execute(&pool)
    .await
    .unwrap();
    let app = router(pool).await;
    let fit = simulate(&app, VARGUR).await["fit"].clone();
    let (status, body) = post(
        &app,
        "/api/fitting/solve",
        json!({
            "fit": fit,
            "abyssals": {"contracts": true},
            "budget": {"each": LISTED_PRICE as u64}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["abyssals_seen"], CHEAPER + 1);
    // The market modules have no price, so the budget leaves them out.
    assert_eq!(body["candidates"], 0);
    let winner = &body["outcomes"][0];
    assert_eq!(winner["price"], LISTED_PRICE + 3.0);
    assert_eq!(winner["modules"][3]["module_id"], LISTED_MODULE);

    // A lower total than the per-item cap excludes the expensive roll before
    // loading attributes, but the count includes it.
    let (status, body) = post(
        &app,
        "/api/fitting/solve",
        json!({
            "fit": fit,
            "abyssals": {"contracts": true},
            "budget": {"each": LISTED_PRICE as u64, "total": 4}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["abyssals_seen"], CHEAPER + 1);
    assert_eq!(body["candidates"], 0);
    assert_eq!(body["outcomes"][0]["price"], 4.0);
}

#[tokio::test]
async fn more_modules_than_the_solver_takes_are_an_error() {
    /// More than the 65,000 refine's optimizer goes through.
    const OFFERS: i64 = 65_001;
    let (pool, _db) = crate::common::db::fresh().await;
    seed_module(&pool, LISTED_MODULE).await;
    seed_contract(&pool, CONTRACT, LISTED_MODULE, LISTED_PRICE, 0).await;
    sqlx::query(
        "insert into contracts
             (id, region_id, issuer_id, type, price, unified_price,
              abyssal_modules_count, non_abyssal_modules_count)
         select $1::bigint + i, $2, $3, 'item_exchange', 1, 1, 1, 0
         from generate_series(1, $4::bigint) i",
    )
    .bind(CONTRACT)
    .bind(REGION)
    .bind(SELLER)
    .bind(OFFERS)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into modules (id, type_id, source_type_id, mutaplasmid_id, latest_contract_id)
         select $1::bigint + i, $2, $3, $4, $5::bigint + i from generate_series(1, $6::bigint) i",
    )
    .bind(LISTED_MODULE)
    .bind(ABYSSAL_GYROSTABILIZER)
    .bind(GYROSTABILIZER_II)
    .bind(UNSTABLE_GYROSTABILIZER_MUTAPLASMID)
    .bind(CONTRACT)
    .bind(OFFERS)
    .execute(&pool)
    .await
    .unwrap();
    // Without statistics on the new rows the planner joins them the slow way.
    sqlx::query("analyze modules, contracts")
        .execute(&pool)
        .await
        .unwrap();
    let app = router(pool).await;
    let fit = simulate(&app, VARGUR).await["fit"].clone();
    let (status, body) = post(
        &app,
        "/api/fitting/solve",
        json!({ "fit": fit, "abyssals": { "contracts": true } }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body,
        json!({
            "message": "There are too many combinations to try. \
                        Lower the budget or try fewer modules."
        })
    );
}

#[tokio::test]
async fn the_solver_fits_abyssal_modules_off_contracts() {
    let (pool, _db) = crate::common::db::fresh().await;
    seed_module(&pool, LISTED_MODULE).await;
    seed_contract(&pool, CONTRACT, LISTED_MODULE, LISTED_PRICE, 0).await;
    // As good, but one of several items on its contract: what the
    // contract asks is not what the module costs.
    seed_module(&pool, BUNDLED_MODULE).await;
    seed_contract(&pool, BUNDLE_CONTRACT, BUNDLED_MODULE, 1.0, 2).await;
    let app = router(pool).await;
    let fit = simulate(&app, VARGUR).await["fit"].clone();
    let solve = |extra: Value| {
        let (app, mut body) = (app.clone(), json!({ "fit": fit, "tiers": ["t2"] }));
        async move {
            body.as_object_mut()
                .expect("an object")
                .extend(extra.as_object().expect("an object").clone());
            post(&app, "/api/fitting/solve", body).await.1
        }
    };

    // Not asked for, abyssal modules are not looked at.
    let body = solve(json!({})).await;
    assert_eq!(body["abyssals_seen"], 0);
    assert_eq!(
        pick_types(&body["outcomes"][0]["modules"]),
        [GYROSTABILIZER_II; 4]
    );

    let body = solve(json!({ "abyssals": { "contracts": true } })).await;
    assert_eq!(body["abyssals_seen"], 1);
    assert_eq!(body["candidates"], 4);
    let best = &body["outcomes"][0];
    // There is one of the abyssal module; Gyrostabilizer IIs fill the
    // other slots.
    assert_eq!(
        pick_types(&best["modules"]),
        [
            GYROSTABILIZER_II,
            GYROSTABILIZER_II,
            GYROSTABILIZER_II,
            ABYSSAL_GYROSTABILIZER
        ]
    );
    assert_eq!(
        best["modules"][3],
        json!({
            "type": { "id": ABYSSAL_GYROSTABILIZER, "name": "Abyssal Gyrostabilizer" },
            "price": LISTED_PRICE,
            "module_id": LISTED_MODULE,
            "contract_id": CONTRACT,
            "owned": false,
            "meta_group_id": TECH_II,
        })
    );
    assert_eq!(best["price"], LISTED_PRICE);
    assert_eq!(best["priced"], false, "the market modules have no price");
    let fitted = best["fit"]["low"]
        .as_array()
        .expect("low")
        .iter()
        .find(|module| module["module_id"] == LISTED_MODULE)
        .expect("the abyssal module is on the fit");
    assert_eq!(
        fitted["mutation"],
        json!({
            "base": { "id": GYROSTABILIZER_II, "name": "Gyrostabilizer II" },
            "mutaplasmid": {
                "id": UNSTABLE_GYROSTABILIZER_MUTAPLASMID,
                "name": "Unstable Gyrostabilizer Mutaplasmid"
            },
            "attributes": [
                { "id": CPU, "value": 24.0 },
                { "id": DAMAGE_MULTIPLIER, "value": 1.122 },
                { "id": SPEED_MULTIPLIER, "value": 0.872_625 },
            ],
        })
    );
    assert!(best["eft"].as_str().is_some_and(|eft| eft.ends_with(
        "[1] Gyrostabilizer II\n  Unstable Gyrostabilizer Mutaplasmid\n  \
         cpu 24, damageMultiplier 1.122, speedMultiplier 0.872625\n"
    )));
    // It does more than the four Gyrostabilizer IIs alone.
    let plain = solve(json!({})).await;
    assert!(best["dps"].as_f64() > plain["outcomes"][0]["dps"].as_f64());

    // Make another slot free, leaving the listed item in place. It cannot be reused.
    let mut again = best["fit"].clone();
    again["low"][0] = Value::Null;
    let reused = solve(json!({
        "fit": again, "refit": false, "abyssals": { "contracts": true }
    }))
    .await;
    assert_eq!(
        pick_types(&reused["outcomes"][0]["modules"]),
        [GYROSTABILIZER_II]
    );

    // Told to leave the module out, say because its contract is gone,
    // the search does.
    let body = solve(json!({
        "abyssals": { "contracts": true, "ignored": [LISTED_MODULE] },
    }))
    .await;
    assert_eq!(body["abyssals_seen"], 0);
    assert_eq!(
        pick_types(&body["outcomes"][0]["modules"]),
        [GYROSTABILIZER_II; 4]
    );

    // A budget the contract is over leaves the module out, and with a
    // budget what has no price is left out too: nothing remains.
    let body = solve(json!({
        "abyssals": { "contracts": true },
        "budget": { "each": 700_000_000_u64 },
    }))
    .await;
    assert_eq!(body["abyssals_seen"], 1);
    assert_eq!(body["candidates"], 0);
    assert_eq!(body["outcomes"], json!([]));
}

#[tokio::test]
async fn the_solver_fits_the_modules_a_pilot_owns() {
    let (pool, _db) = crate::common::db::fresh().await;
    seed_module(&pool, OWNED_MODULE).await;
    seed_owner(&pool, OWNED_MODULE, "Hangar").await;
    let app = router(pool).await;
    let fit = simulate(&app, VARGUR).await["fit"].clone();
    let solve = |session: Option<&'static str>| {
        let (app, fit) = (app.clone(), fit.clone());
        async move {
            request("POST", "/api/fitting/solve")
                .session(session)
                .json(Some(json!({
                    "fit": fit,
                    "tiers": ["t2"],
                    "abyssals": { "owned": true },
                })))
                .send(&app)
                .await
                .json()
        }
    };

    let body = solve(Some(SESSION)).await;
    assert_eq!(body["abyssals_seen"], 1);
    let best = &body["outcomes"][0];
    assert_eq!(
        best["modules"][3],
        json!({
            "type": { "id": ABYSSAL_GYROSTABILIZER, "name": "Abyssal Gyrostabilizer" },
            "price": 0.0,
            "module_id": OWNED_MODULE,
            "contract_id": null,
            "owned": true,
            "meta_group_id": TECH_II,
        })
    );
    assert_eq!(best["price"], 0.0);

    // Another pilot owns none of it.
    let body = solve(Some(PREMIUM_SESSION)).await;
    assert_eq!(body["abyssals_seen"], 0);
    assert_eq!(
        pick_types(&body["outcomes"][0]["modules"]),
        [GYROSTABILIZER_II; 4]
    );
}

#[tokio::test]
async fn what_the_database_has_no_price_for_costs_what_esi_says() {
    /// ESI's average prices for the T2 gyrostabilizer and the two T1
    /// projectile rigs.
    const GYROSTABILIZER_PRICE: f64 = 1_500_000.0;
    const AERATOR_PRICE: f64 = 9_000_000.0;
    const ACCELERATOR_PRICE: f64 = 7_000_000.0;
    /// What Jita's history says the gyrostabilizer goes for: it wins.
    const JITA_PRICE: f64 = 1_250_000.0;

    let asked = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&asked);
    let esi = axum::Router::new().route(
        "/latest/markets/prices/",
        axum::routing::get(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            async move {
                axum::Json(json!([
                    { "type_id": GYROSTABILIZER_II, "average_price": GYROSTABILIZER_PRICE,
                      "adjusted_price": 1.0 },
                    { "type_id": BURST_AERATOR_I, "average_price": AERATOR_PRICE },
                    { "type_id": COLLISION_ACCELERATOR_I, "average_price": ACCELERATOR_PRICE },
                    // Listed, but it did not trade.
                    { "type_id": BURST_AERATOR_II, "adjusted_price": 1.0 },
                ]))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock ESI");
    let esi_url = format!("http://{}", listener.local_addr().expect("mock address"));
    tokio::spawn(async move { axum::serve(listener, esi).await.expect("serve mock ESI") });

    let (pool, _db) = crate::common::db::fresh().await;
    let app = crate::common::fitting::router_on(pool.clone(), &esi_url).await;
    let fit = simulate(&app, VARGUR).await["fit"].clone();
    // A budget: what has no price stays out, so the rigs only come with
    // ESI's prices.
    let request = json!({
        "fit": fit,
        "tiers": ["t2"],
        "budget": { "each": 10_000_000_u64 },
    });

    let (status, body) = post(&app, "/api/fitting/solve", request.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let best = &body["outcomes"][0];
    assert_eq!(pick_types(&best["modules"]), [GYROSTABILIZER_II; 4]);
    assert_eq!(
        pick_types(&best["rigs"]),
        [BURST_AERATOR_I, COLLISION_ACCELERATOR_I]
    );
    assert_eq!(best["modules"][0]["price"], GYROSTABILIZER_PRICE);
    assert_eq!(best["rigs"][0]["price"], AERATOR_PRICE);
    assert_eq!(best["rigs"][1]["price"], ACCELERATOR_PRICE);
    assert_eq!(
        best["price"],
        4.0 * GYROSTABILIZER_PRICE + AERATOR_PRICE + ACCELERATOR_PRICE
    );
    assert_eq!(best["priced"], true);
    // With prices there are cheaper sets too, each for at most two thirds
    // of the one before it.
    let sets: Vec<(f64, f64)> = body["outcomes"]
        .as_array()
        .expect("outcomes")
        .iter()
        .map(|o| (o["price"].as_f64().unwrap(), o["dps"].as_f64().unwrap()))
        .collect();
    assert!(sets.len() > 2, "{sets:?}");
    assert!(
        sets.windows(2)
            .all(|pair| pair[1].0 <= pair[0].0 * 2.0 / 3.0 && pair[1].1 < pair[0].1),
        "{sets:?}"
    );

    // Jita's own history goes first where there is one, and ESI is not
    // asked a second time within the hour.
    sqlx::query("insert into regions (id, name) values ($1, 'The Forge')")
        .bind(REGION)
        .execute(&pool)
        .await
        .expect("seed region");
    sqlx::query(
        "insert into market_histories
             (type_id, region_id, date, average, highest, lowest, order_count, volume)
         values ($1, $2, current_date, $3, $3, $3, 1, 1)",
    )
    .bind(GYROSTABILIZER_II)
    .bind(REGION)
    .bind(JITA_PRICE)
    .execute(&pool)
    .await
    .expect("seed market history");
    let (_, body) = post(&app, "/api/fitting/solve", request).await;
    let best = &body["outcomes"][0];
    assert_eq!(best["modules"][0]["price"], JITA_PRICE);
    assert_eq!(best["rigs"][0]["price"], AERATOR_PRICE);
    assert_eq!(asked.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn own_modules_can_cost_their_estimate() {
    /// What the estimator says the owned module is worth.
    const ESTIMATE: f64 = 2_400_000_000.0;

    let (pool, _db) = crate::common::db::fresh().await;
    seed_module(&pool, OWNED_MODULE).await;
    seed_owner(&pool, OWNED_MODULE, "Hangar").await;
    sqlx::query("update modules set estimated_value = $1 where id = $2")
        .bind(ESTIMATE)
        .bind(OWNED_MODULE)
        .execute(&pool)
        .await
        .expect("seed estimate");
    // The pilot's own contract must neither count twice nor reappear at its
    // cheaper contract price when the estimate is above the budget.
    seed_contract(&pool, CONTRACT, OWNED_MODULE, LISTED_PRICE, 0).await;
    let app = router(pool).await;
    let fit = simulate(&app, VARGUR).await["fit"].clone();
    let solve = |budget: Value| {
        let (app, fit) = (app.clone(), fit.clone());
        async move {
            request("POST", "/api/fitting/solve")
                .session(Some(SESSION))
                .json(Some(json!({
                    "fit": fit,
                    "tiers": ["t2"],
                    "abyssals": { "owned": true, "owned_at_estimate": true, "contracts": true },
                    "budget": budget,
                })))
                .send(&app)
                .await
                .json()
        }
    };

    let body = solve(json!({})).await;
    assert_eq!(body["abyssals_seen"], 1);
    let best = &body["outcomes"][0];
    assert_eq!(
        best["modules"][3],
        json!({
            "type": { "id": ABYSSAL_GYROSTABILIZER, "name": "Abyssal Gyrostabilizer" },
            "price": ESTIMATE,
            "module_id": OWNED_MODULE,
            "contract_id": null,
            "owned": true,
            "meta_group_id": TECH_II,
        })
    );
    assert_eq!(best["price"], ESTIMATE);

    // Priced, the module is held to the budget like one bought.
    let body = solve(json!({ "each": 2_000_000_000_u64, "total": 3_000_000_000_u64 })).await;
    assert_eq!(body["abyssals_seen"], 1);
    assert_eq!(body["candidates"], 0);
}

#[tokio::test]
async fn own_modules_that_are_not_at_hand_are_asked_for() {
    for (flag, option) in [
        ("LoSlot3", "owned_fitted"),
        ("RigSlot0", "owned_fitted"),
        ("AssetSafety", "owned_asset_safety"),
    ] {
        let (pool, _db) = crate::common::db::fresh().await;
        seed_module(&pool, OWNED_MODULE).await;
        seed_owner(&pool, OWNED_MODULE, flag).await;
        let app = router(pool).await;
        let fit = simulate(&app, VARGUR).await["fit"].clone();
        let seen = |abyssals: Value| {
            let (app, fit) = (app.clone(), fit.clone());
            async move {
                request("POST", "/api/fitting/solve")
                    .session(Some(SESSION))
                    .json(Some(
                        json!({ "fit": fit, "tiers": ["t2"], "abyssals": abyssals }),
                    ))
                    .send(&app)
                    .await
                    .json()["abyssals_seen"]
                    .clone()
            }
        };

        // Fitted to another ship or in asset safety, a module is left
        // out until the pilot says it counts.
        assert_eq!(seen(json!({ "owned": true })).await, 0, "{flag}");
        assert_eq!(
            seen(json!({ "owned": true, option: true })).await,
            1,
            "{flag}"
        );
        // And an ignored one stays out either way.
        assert_eq!(
            seen(json!({ "owned": true, option: true, "ignored": [OWNED_MODULE] })).await,
            0,
            "{flag}"
        );
    }
}

#[tokio::test]
async fn the_solver_is_a_premium_feature() {
    let (pool, _db) = crate::common::db::fresh().await;
    let user: i64 =
        sqlx::query_scalar("insert into users (name) values ('Plain Pilot') returning id")
            .fetch_one(&pool)
            .await
            .expect("seed user");
    sqlx::query(
        "insert into sessions (token, user_id, expires_at)
         values ($1, $2, now() + interval '1 day')",
    )
    .bind(mutamarket::auth::session::token_hash(
        "fitting-plain-session",
    ))
    .bind(user)
    .execute(&pool)
    .await
    .expect("seed session");
    let app = router(pool).await;

    // Simulating a fit and searching for items is open to everyone.
    let pasted = request("POST", "/api/fitting/fit")
        .json(Some(json!({ "eft": VARGUR })))
        .send(&app)
        .await;
    assert_eq!(pasted.status, StatusCode::OK);
    let fit = pasted.json()["fit"].clone();
    let found = request("GET", "/api/fitting/types?kind=low&q=gyro")
        .send(&app)
        .await;
    assert_eq!(found.status, StatusCode::OK);

    // The solver is not, and says so before it reads the request: the
    // second body here is no fit.
    for body in [json!({ "fit": fit }), json!({ "nonsense": true })] {
        let ask = |session: Option<&'static str>| {
            let (app, body) = (app.clone(), body.clone());
            async move {
                let response = request("POST", "/api/fitting/solve")
                    .session(session)
                    .json(Some(body))
                    .send(&app)
                    .await;
                (response.status, response.text())
            }
        };
        assert_eq!(
            ask(None).await,
            (
                StatusCode::UNAUTHORIZED,
                json!({ "message": "Unauthenticated." }).to_string()
            )
        );
        assert_eq!(
            ask(Some("fitting-plain-session")).await,
            (
                StatusCode::FORBIDDEN,
                json!({ "message": "Premium required." }).to_string()
            )
        );
    }
    let (status, body) = post(&app, "/api/fitting/solve", json!({ "fit": fit })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[test]
fn the_sde_files_are_extracted_with_their_build_marker() {
    use std::io::Write;

    let root = std::env::temp_dir().join(format!("mutamarket-fitting-{}", std::process::id()));
    std::fs::create_dir_all(&root).expect("scratch directory");
    let zip_path = root.join("sde.zip");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&zip_path).expect("zip file"));
    for name in mutamarket::fitting::SDE_FILES {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .expect("zip entry");
        let line = if name == "_sde.jsonl" {
            r#"{"_key": "sde", "buildNumber": 4242}"#
        } else {
            "{}"
        };
        writeln!(zip, "{line}").expect("zip content");
    }
    zip.finish().expect("zip written");

    let dir = root.join("engine");
    assert_eq!(mutamarket::fitting::data_build(&dir), None);
    mutamarket::fitting::extract_sde(&zip_path, &dir).expect("extracted");
    assert_eq!(
        mutamarket::fitting::data_build(&dir),
        Some("4242".to_owned())
    );
    let mut extracted: Vec<String> = std::fs::read_dir(&dir)
        .expect("extracted directory")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    extracted.sort_unstable();
    let mut wanted = mutamarket::fitting::SDE_FILES.map(str::to_owned);
    wanted.sort_unstable();
    assert_eq!(extracted, wanted);

    // The fixture is a directory like the one extracted here.
    assert_eq!(
        mutamarket::fitting::data_build(&crate::common::fitting::sde_dir()),
        Some(simulator().catalog.build.clone())
    );
    std::fs::remove_dir_all(&root).expect("scratch directory removed");
}
