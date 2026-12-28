//! Rescoring stored rolls after a mutaplasmid's range was corrected, on a
//! siege module whose duration range CCP publishes back to front, and adding
//! the drone damage that heat sinks and stabilizers were stored without.

use mutamarket::modules::ingest::{DogmaItem, process_module};
use mutamarket::modules::rescore::{Rescored, rescore};
use mutamarket::mutation::DogmaAttribute;
use mutamarket::mutation::reference::{ReferenceData, ReferenceTables, TypeAttributeRow};
use mutamarket::sde::enrich::{add_virtual_attributes, apply_ccp_corrections};
use mutamarket::sde::statistics::{compute_abyssal_statistics, compute_statistics};
use sqlx::PgPool;

use crate::common::db;

const MODULE: i64 = 1057069530170;
const ABYSSAL_SIEGE_MODULE: i64 = 56313;
const SIEGE_MODULE_II: i64 = 4292;
const GLORIFIED_UNSTABLE: i64 = 85671;
const DURATION: i64 = 2346;

fn estimator_stub() -> mutamarket::estimator::Estimator {
    mutamarket::estimator::Estimator::new()
}

fn corrected() -> ReferenceData {
    let mut tables = db::reference_tables();
    apply_ccp_corrections(&mut tables);
    tables.statistics = compute_statistics(&tables);
    tables.abyssal_statistics = compute_abyssal_statistics(&tables);
    ReferenceData::from_tables(tables)
}

async fn ingest(pool: &PgPool, reference: &ReferenceData, id: i64, duration: f64) {
    let item = DogmaItem {
        created_by: 1,
        source_type_id: SIEGE_MODULE_II,
        mutator_type_id: GLORIFIED_UNSTABLE,
        dogma_attributes: vec![DogmaAttribute {
            attribute_id: DURATION,
            value: duration,
        }],
    };
    process_module(
        pool,
        reference,
        &estimator_stub(),
        ABYSSAL_SIEGE_MODULE,
        id,
        &item,
    )
    .await
    .expect("process module");
}

async fn duration(pool: &PgPool, id: i64) -> (f64, f64, f64, i16, f64) {
    sqlx::query_as(
        "select ma.fraction, ma.fraction_type, ma.fraction_absolute, ma.bar, m.average_fraction
         from mutated_attributes ma join modules m on m.id = ma.module_id
         where ma.module_id = $1 and ma.attribute_id = $2",
    )
    .bind(id)
    .bind(DURATION)
    .fetch_one(pool)
    .await
    .expect("the duration roll")
}

#[test]
fn every_siege_mutaplasmid_has_its_duration_range_the_right_way_round() {
    let mut tables = db::reference_tables();
    apply_ccp_corrections(&mut tables);
    let ranges: Vec<_> = tables
        .mutaplasmid_attributes
        .iter()
        .filter(|row| row.attribute_id == DURATION)
        .collect();
    assert_eq!(ranges.len(), 6);
    for row in ranges {
        assert!(row.value_min < 1.0 && row.value_max > 1.0, "{row:?}");
        assert_eq!(row.high_is_good, Some(false), "{row:?}");
    }

    // Turned around once, it stays that way.
    let once = format!("{:?}", tables.mutaplasmid_attributes);
    apply_ccp_corrections(&mut tables);
    assert_eq!(format!("{:?}", tables.mutaplasmid_attributes), once);
}

#[tokio::test]
async fn stored_rolls_are_scored_again() {
    let (pool, _db) = db::fresh().await;
    let base = -50.0;
    let (worse, better) = (MODULE, MODULE + 1);
    let published = db::reference_data();
    ingest(&pool, &published, worse, base * 0.91425).await;
    ingest(&pool, &published, better, base * 1.05).await;
    assert_eq!(duration(&pool, worse).await.0, 0.0);
    assert_eq!(duration(&pool, better).await.0, 0.0);
    let before = duration(&pool, worse).await;

    let corrected = corrected();
    let expected = |changed_modules, changed_rolls| Rescored {
        modules: 2,
        changed_modules,
        changed_rolls,
        added_rolls: 0,
        skipped: 0,
    };
    let dry = rescore(&pool, &corrected, "Siege", true).await.unwrap();
    assert_eq!(dry, expected(2, 2));
    assert_eq!(
        duration(&pool, worse).await,
        before,
        "a dry run writes nothing"
    );
    assert_eq!(
        rescore(&pool, &corrected, "Gyrostabilizer", false)
            .await
            .unwrap(),
        Rescored::default(),
    );

    assert_eq!(
        rescore(&pool, &corrected, "Siege", false).await.unwrap(),
        expected(2, 2),
    );
    // 8.575% off a range of 12.5% either way, and 5% up it.
    let scored = [duration(&pool, worse).await, duration(&pool, better).await];
    assert_eq!((scored[0].0, scored[0].1), (-0.686, -0.686));
    assert_eq!((scored[1].0, scored[1].1), (0.4, 0.4));

    // The same as ingesting them with the corrected range.
    ingest(&pool, &corrected, worse, base * 0.91425).await;
    ingest(&pool, &corrected, better, base * 1.05).await;
    assert_eq!(
        [duration(&pool, worse).await, duration(&pool, better).await],
        scored,
    );
    assert_eq!(
        rescore(&pool, &corrected, "", false).await.unwrap(),
        expected(0, 0),
    );
}

const ABYSSAL_STABILIZER: i64 = 49722;
const UNSTABLE_STABILIZER: i64 = 49725;
/// Federation Navy 'Khryseos' Magnetic Field Stabilizer, +15% drone damage.
const KHRYSEOS: i64 = 94020;
/// Federation Navy Magnetic Field Stabilizer, without any.
const NAVY_STABILIZER: i64 = 15895;
const DAMAGE: i64 = 64;
const DRONE_DAMAGE: i64 = 1255;

/// The fixtures predate the Khryseos, so its attributes are added here.
fn with_khryseos() -> ReferenceTables {
    let mut tables = db::reference_tables();
    let next = tables
        .type_attributes
        .iter()
        .map(|row| row.id)
        .max()
        .unwrap()
        + 1;
    let known: Vec<i64> = tables
        .type_attributes
        .iter()
        .filter(|row| row.type_id == KHRYSEOS)
        .map(|row| row.attribute_id)
        .collect();
    tables.type_attributes.extend(
        [(DAMAGE, 1.1), (DRONE_DAMAGE, 15.0)]
            .into_iter()
            .zip(next..)
            .filter(|((attribute_id, _), _)| !known.contains(attribute_id))
            .map(|((attribute_id, value), id)| TypeAttributeRow {
                id,
                type_id: KHRYSEOS,
                attribute_id,
                value: Some(value),
            }),
    );
    tables
}

/// The module's stored rolls without the row ids, by attribute.
async fn rolls(pool: &PgPool, id: i64) -> Vec<(i64, i64, f64, f64, f64, f64, f64, i16, bool)> {
    sqlx::query_as(
        "select attribute_id, type_id, value, base_value, fraction, fraction_type,
                fraction_absolute, bar, is_virtual
         from mutated_attributes where module_id = $1 order by attribute_id",
    )
    .bind(id)
    .fetch_all(pool)
    .await
    .expect("the rolls")
}

#[tokio::test]
async fn drone_damage_is_added_to_stored_stabilizers() {
    let (pool, _db) = db::fresh().await;
    let before = ReferenceData::from_tables(with_khryseos());
    let mut tables = with_khryseos();
    add_virtual_attributes(&mut tables);
    let after = ReferenceData::from_tables(tables);

    let (boosting, plain) = (MODULE, MODULE + 1);
    let store = async |reference: &ReferenceData| {
        for (id, source, drones) in [
            (boosting, KHRYSEOS, Some(15.0)),
            (plain, NAVY_STABILIZER, None),
        ] {
            let mut dogma_attributes = vec![DogmaAttribute {
                attribute_id: DAMAGE,
                value: 1.11,
            }];
            dogma_attributes.extend(drones.map(|value| DogmaAttribute {
                attribute_id: DRONE_DAMAGE,
                value,
            }));
            let item = DogmaItem {
                created_by: 1,
                source_type_id: source,
                mutator_type_id: UNSTABLE_STABILIZER,
                dogma_attributes,
            };
            process_module(
                &pool,
                reference,
                &estimator_stub(),
                ABYSSAL_STABILIZER,
                id,
                &item,
            )
            .await
            .expect("process module");
        }
    };
    let average = async |id: i64| -> f64 {
        sqlx::query_scalar("select average_fraction from modules where id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("the average")
    };
    store(&before).await;
    let stored = [rolls(&pool, boosting).await, rolls(&pool, plain).await];
    assert!(stored.iter().flatten().all(|roll| roll.0 != DRONE_DAMAGE));
    let averages = [average(boosting).await, average(plain).await];

    let expected = Rescored {
        modules: 2,
        changed_modules: 2,
        changed_rolls: 0,
        added_rolls: 2,
        skipped: 0,
    };
    let dry = rescore(&pool, &after, "Magnetic Field", true)
        .await
        .unwrap();
    assert_eq!(dry, expected);
    assert_eq!(rolls(&pool, boosting).await, stored[0]);

    let written = rescore(&pool, &after, "Magnetic Field", false)
        .await
        .unwrap();
    assert_eq!(written, expected);
    let added = [rolls(&pool, boosting).await, rolls(&pool, plain).await];
    for (rolls, bonus) in added.iter().zip([15.0, 0.0]) {
        let roll = rolls.iter().find(|roll| roll.0 == DRONE_DAMAGE).unwrap();
        assert_eq!((roll.1, roll.2, roll.3), (ABYSSAL_STABILIZER, bonus, bonus));
        assert!(roll.8, "it is virtual");
    }
    // It is no roll, so it leaves the average alone.
    assert_eq!([average(boosting).await, average(plain).await], averages);

    // The same as ingesting them now.
    store(&after).await;
    assert_eq!(
        [rolls(&pool, boosting).await, rolls(&pool, plain).await],
        added,
    );
    assert_eq!(
        rescore(&pool, &after, "", false).await.unwrap(),
        Rescored {
            modules: 2,
            ..Rescored::default()
        },
    );
}
