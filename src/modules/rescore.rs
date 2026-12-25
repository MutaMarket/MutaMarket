//! Rescoring of stored rolls.
//!
//! Fractions and bars are written during module ingest, so a change to the
//! math or to a mutaplasmid's roll range only reaches modules that happen
//! to be ingested again. This scores what is already stored, without ESI:
//! everything depends only on the rolled values and the module's
//! mutaplasmid and source type, all of which are in the database.

use sqlx::{PgPool, Row};

use crate::mutation::reference::{ContextCache, ReferenceData};
use crate::mutation::{DogmaAttribute, average_fraction, calculate};

/// Scores closer than this are the same: imported legacy rows carry fewer
/// digits than we compute. It is the tolerance the math is held to.
const SAME_SCORE: f64 = 1e-9;

/// Changed rolls written per statement.
const WRITE_BATCH: usize = 5_000;

/// What a rescore looked at and what it changed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Rescored {
    /// Modules looked at.
    pub modules: usize,
    /// Modules with at least one score that differs.
    pub changed_modules: usize,
    /// Rolls whose scores differ.
    pub changed_rolls: usize,
    /// Modules whose mutaplasmid and source type do not go together.
    pub skipped: usize,
}

#[derive(Default)]
struct Rolls {
    modules: Vec<i64>,
    attributes: Vec<i64>,
    fractions: Vec<f64>,
    fractions_type: Vec<f64>,
    fractions_absolute: Vec<f64>,
    bars: Vec<i16>,
}

fn differs(a: f64, b: f64) -> bool {
    (a - b).abs() > SAME_SCORE
}

/// Rescores every module whose mutaplasmid's name contains `mutaplasmid`
/// (all of them when empty), and writes what differs unless `dry_run`.
pub async fn rescore(
    pool: &PgPool,
    reference: &ReferenceData,
    mutaplasmid: &str,
    dry_run: bool,
) -> sqlx::Result<Rescored> {
    let mut contexts = ContextCache::new(reference);
    let rows = sqlx::query(
        "select ma.module_id, ma.attribute_id, ma.value, ma.fraction, ma.fraction_type,
                ma.fraction_absolute, ma.bar, m.mutaplasmid_id, m.source_type_id
         from mutated_attributes ma
         join modules m on m.id = ma.module_id
         join mutaplasmids mp on mp.id = m.mutaplasmid_id
         where strpos(mp.name, $1) > 0 or $1 = ''
         order by ma.module_id, ma.attribute_id",
    )
    .bind(mutaplasmid)
    .fetch_all(pool)
    .await?;

    let mut outcome = Rescored::default();
    let mut rolls = Rolls::default();
    let mut averages: (Vec<i64>, Vec<Option<f64>>) = Default::default();

    for module in rows.chunk_by(|a, b| a.get::<i64, _>("module_id") == b.get::<i64, _>("module_id"))
    {
        let id: i64 = module[0].get("module_id");
        outcome.modules += 1;
        let Some(context) = contexts.context(
            module[0].get("mutaplasmid_id"),
            module[0].get("source_type_id"),
        ) else {
            outcome.skipped += 1;
            continue;
        };
        let values: Vec<DogmaAttribute> = module
            .iter()
            .map(|row| DogmaAttribute {
                attribute_id: row.get("attribute_id"),
                value: row.get("value"),
            })
            .collect();
        let results = calculate(context, &values);

        let before = rolls.modules.len();
        for row in module {
            let attribute_id: i64 = row.get("attribute_id");
            let Some(result) = results.iter().find(|r| r.attribute_id == attribute_id) else {
                continue;
            };
            let bar = result.bar.as_int() as i16;
            if differs(row.get("fraction"), result.fraction)
                || differs(row.get("fraction_type"), result.fraction_type)
                || differs(row.get("fraction_absolute"), result.fraction_absolute)
                || row.get::<i16, _>("bar") != bar
            {
                rolls.modules.push(id);
                rolls.attributes.push(attribute_id);
                rolls.fractions.push(result.fraction);
                rolls.fractions_type.push(result.fraction_type);
                rolls.fractions_absolute.push(result.fraction_absolute);
                rolls.bars.push(bar);
            }
        }
        if rolls.modules.len() > before {
            averages.0.push(id);
            averages.1.push(average_fraction(&results));
        }
    }
    outcome.changed_modules = averages.0.len();
    outcome.changed_rolls = rolls.modules.len();
    if dry_run {
        return Ok(outcome);
    }

    let mut tx = pool.begin().await?;
    for start in (0..rolls.modules.len()).step_by(WRITE_BATCH) {
        let batch = start..(start + WRITE_BATCH).min(rolls.modules.len());
        sqlx::query(
            "update mutated_attributes ma
             set fraction = new.fraction, fraction_type = new.fraction_type,
                 fraction_absolute = new.fraction_absolute, bar = new.bar
             from unnest($1::bigint[], $2::bigint[], $3::float8[], $4::float8[], $5::float8[],
                         $6::smallint[])
                  as new(module_id, attribute_id, fraction, fraction_type, fraction_absolute, bar)
             where ma.module_id = new.module_id and ma.attribute_id = new.attribute_id",
        )
        .bind(&rolls.modules[batch.clone()])
        .bind(&rolls.attributes[batch.clone()])
        .bind(&rolls.fractions[batch.clone()])
        .bind(&rolls.fractions_type[batch.clone()])
        .bind(&rolls.fractions_absolute[batch.clone()])
        .bind(&rolls.bars[batch])
        .execute(&mut *tx)
        .await?;
    }
    for (ids, values) in averages
        .0
        .chunks(WRITE_BATCH)
        .zip(averages.1.chunks(WRITE_BATCH))
    {
        sqlx::query(
            "update modules m set average_fraction = new.average
             from unnest($1::bigint[], $2::float8[]) as new(id, average)
             where m.id = new.id",
        )
        .bind(ids)
        .bind(values)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(outcome)
}
