//! Rescoring of stored rolls.
//!
//! Fractions and bars are written during module ingest, so a change to the
//! math or to a mutaplasmid's roll range only reaches modules that happen
//! to be ingested again. This scores what is already stored, without ESI:
//! everything depends only on the rolled values and the module's
//! mutaplasmid and source type, all of which are in the database.
//!
//! Virtual attributes are never rolled, so one that a mutaplasmid gained
//! since the ingest is added with the source type's value.

use sqlx::{PgPool, Row};

use crate::mutation::reference::{ContextCache, ReferenceData};
use crate::mutation::{AttributeMutationResult, DogmaAttribute, average_fraction, calculate};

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
    /// Modules with at least one score that differs or roll that is added.
    pub changed_modules: usize,
    /// Rolls whose scores differ.
    pub changed_rolls: usize,
    /// Virtual rolls that were not stored yet.
    pub added_rolls: usize,
    /// Modules whose mutaplasmid and source type do not go together.
    pub skipped: usize,
}

/// Virtual rolls to add.
#[derive(Default)]
struct Added {
    types: Vec<i64>,
    values: Vec<f64>,
    base_values: Vec<f64>,
    rolls: Rolls,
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

impl Rolls {
    fn push(&mut self, module: i64, result: &AttributeMutationResult) {
        self.modules.push(module);
        self.attributes.push(result.attribute_id);
        self.fractions.push(result.fraction);
        self.fractions_type.push(result.fraction_type);
        self.fractions_absolute.push(result.fraction_absolute);
        self.bars.push(result.bar.as_int() as i16);
    }
}

fn differs(a: f64, b: f64) -> bool {
    (a - b).abs() > SAME_SCORE
}

/// Rescores every module whose mutaplasmid's name contains `mutaplasmid`
/// (all of them when empty), and writes what differs or is missing unless
/// `dry_run`.
pub async fn rescore(
    pool: &PgPool,
    reference: &ReferenceData,
    mutaplasmid: &str,
    dry_run: bool,
) -> sqlx::Result<Rescored> {
    let mut contexts = ContextCache::new(reference);
    let rows = sqlx::query(
        "select ma.module_id, ma.attribute_id, ma.value, ma.fraction, ma.fraction_type,
                ma.fraction_absolute, ma.bar, m.type_id, m.mutaplasmid_id,
                m.source_type_id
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
    let mut added = Added::default();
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
        let mut values: Vec<DogmaAttribute> = module
            .iter()
            .map(|row| DogmaAttribute {
                attribute_id: row.get("attribute_id"),
                value: row.get("value"),
            })
            .collect();
        let missing: Vec<DogmaAttribute> = context
            .mutaplasmid_attributes
            .iter()
            .filter(|attribute| {
                attribute.is_virtual
                    && values
                        .iter()
                        .all(|value| value.attribute_id != attribute.attribute_id)
            })
            .map(|attribute| DogmaAttribute {
                attribute_id: attribute.attribute_id,
                value: context.source_value(attribute.attribute_id).unwrap_or(0.0),
            })
            .collect();
        values.extend(&missing);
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
                rolls.push(id, result);
            }
        }
        let rescored = rolls.modules.len() > before;
        if rescored {
            averages.0.push(id);
            averages.1.push(average_fraction(&results));
        }
        for result in results.iter().filter(|result| {
            missing
                .iter()
                .any(|value| value.attribute_id == result.attribute_id)
        }) {
            added.types.push(module[0].get("type_id"));
            added.values.push(result.value);
            added.base_values.push(result.base_value);
            added.rolls.push(id, result);
        }
        outcome.changed_modules += usize::from(rescored || !missing.is_empty());
    }
    outcome.changed_rolls = rolls.modules.len();
    outcome.added_rolls = added.rolls.modules.len();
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
    for start in (0..added.rolls.modules.len()).step_by(WRITE_BATCH) {
        let batch = start..(start + WRITE_BATCH).min(added.rolls.modules.len());
        // A module ingested in the meantime already has its row.
        sqlx::query(
            "insert into mutated_attributes
             (module_id, attribute_id, type_id, value, base_value, fraction, fraction_type,
              fraction_absolute, bar, is_virtual)
             select *, true
             from unnest($1::bigint[], $2::bigint[], $3::bigint[], $4::float8[], $5::float8[],
                         $6::float8[], $7::float8[], $8::float8[], $9::smallint[])
             on conflict (module_id, attribute_id) do nothing",
        )
        .bind(&added.rolls.modules[batch.clone()])
        .bind(&added.rolls.attributes[batch.clone()])
        .bind(&added.types[batch.clone()])
        .bind(&added.values[batch.clone()])
        .bind(&added.base_values[batch.clone()])
        .bind(&added.rolls.fractions[batch.clone()])
        .bind(&added.rolls.fractions_type[batch.clone()])
        .bind(&added.rolls.fractions_absolute[batch.clone()])
        .bind(&added.rolls.bars[batch])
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
