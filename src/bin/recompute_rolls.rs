//! Rescore of stored rolls, for after a change to the roll math, the bar
//! rules or a correction to a mutaplasmid's range (see
//! `src/modules/rescore.rs`). Run it after the reference data is reseeded.
//!
//! Usage:
//!   `cargo run --bin recompute_rolls`             every module
//!   `cargo run --bin recompute_rolls Siege`       mutaplasmids with this in their name
//!   `cargo run --bin recompute_rolls --dry-run`   report without writing

use mutamarket::db;
use mutamarket::modules::rescore::rescore;
use mutamarket::mutation::reference::ReferenceData;

#[tokio::main]
async fn main() -> Result<(), sqlx::Error> {
    dotenvy::dotenv().ok();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let dry_run = args.iter().any(|arg| arg == "--dry-run");
    let mutaplasmid = args
        .iter()
        .find(|arg| !arg.starts_with("--"))
        .map_or("", String::as_str);

    let pool = db::connect().await?;
    let reference = ReferenceData::from_tables(db::reference::load_reference(&pool).await?);
    let outcome = rescore(&pool, &reference, mutaplasmid, dry_run).await?;
    println!(
        "{} rolls on {} of {} modules change ({} skipped: no mutation context)",
        outcome.changed_rolls, outcome.changed_modules, outcome.modules, outcome.skipped,
    );
    println!(
        "{}",
        if dry_run {
            "dry run: nothing written"
        } else {
            "written"
        }
    );
    Ok(())
}
