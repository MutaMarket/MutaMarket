//! Rescoring stored rolls after a mutaplasmid's range was corrected, on a
//! siege module whose duration range CCP publishes back to front.

use mutamarket::modules::ingest::{DogmaItem, process_module};
use mutamarket::modules::rescore::{Rescored, rescore};
use mutamarket::mutation::DogmaAttribute;
use mutamarket::mutation::reference::ReferenceData;
use mutamarket::sde::enrich::apply_ccp_corrections;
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
