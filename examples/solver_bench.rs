//! Times the damage solver on fits written out as JSON:
//! `solver_bench <sde dir> <runs> <scenario.json>...`, one line of JSON for each.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use mutamarket::fitting::{
    Simulator,
    data::TypeId,
    fit::{Fit, Module, ModuleState, Mutation},
    solver::{
        Budget, Facts, Prices, Setup,
        damage::{self, Choices, Listing, Numbers},
    },
};
use serde_json::Value;

/// Sets the API asks for.
const OUTCOMES: usize = 8;

pub fn id(value: &Value) -> TypeId {
    value.as_i64().expect("an id") as TypeId
}

pub fn attrs(value: &Value) -> Vec<(i32, f64)> {
    let pairs = value.as_array().expect("attributes");
    pairs
        .iter()
        .map(|p| (id(&p[0]), p[1].as_f64().expect("a value")))
        .collect()
}

pub fn read_fit(sim: &Simulator, scenario: &Value) -> Fit {
    let list = |key: &str| scenario[key].as_array().expect("a list").iter();
    let mut fit = Fit {
        ship: Some(id(&scenario["ship"])),
        rigs: list("rigs").map(|r| Some(id(r))).collect(),
        implants: list("implants").map(id).collect(),
        boosters: list("boosters").map(id).collect(),
        ..Fit::default()
    };
    for m in list("modules") {
        let mut module = Module::new(&sim.catalog, id(&m["type"]));
        module.state = match m["state"].as_str() {
            Some("active") => ModuleState::Active,
            _ => ModuleState::Online,
        };
        module.charge = m["charge"].as_i64().map(|c| c as TypeId);
        if m["muta"].is_object() {
            let (abyssal, mutation) = Mutation::with_values(
                &sim.catalog,
                module.type_id,
                id(&m["muta"]["id"]),
                attrs(&m["muta"]["attrs"]),
            )
            .expect("a mutation");
            module.type_id = abyssal;
            module.mutation = Some(mutation);
        }
        let rack = match m["rack"].as_str() {
            Some("high") => &mut fit.high,
            Some("mid") => &mut fit.mid,
            _ => &mut fit.low,
        };
        let at = m["pos"].as_u64().map_or_else(
            || rack.iter().position(Option::is_none).unwrap_or(rack.len()),
            |p| p as usize,
        );
        if rack.len() <= at {
            rack.resize(at + 1, None);
        }
        rack[at] = Some(module);
    }
    for d in list("drones") {
        fit.add_drones(id(&d["type"]), 1, u32::from(d["active"] == true));
    }
    fit
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, sde, runs, scenarios @ ..] = &args[..] else {
        panic!("usage: solver_bench <sde dir> <runs> <scenario.json>...");
    };
    let runs: usize = runs.parse().expect("a number of runs");
    let sim = Simulator::load(Path::new(sde), None).expect("the SDE");
    for path in scenarios {
        let text = std::fs::read_to_string(path).expect("a scenario");
        let scenario: Value = serde_json::from_str(&text).expect("JSON");
        let fit = read_fit(&sim, &scenario);
        let prices: Prices = scenario["market"]
            .as_array()
            .expect("a market")
            .iter()
            .map(|m| (id(&m[0]), m[1].as_f64().expect("a price")))
            .collect();
        let listings: Vec<Listing> = scenario["abyssals"]
            .as_array()
            .expect("abyssals")
            .iter()
            .map(|m| Listing {
                item_id: m["id"].as_i64().expect("an item"),
                base: id(&m["base"]),
                mutaplasmid: id(&m["muta"]),
                attrs: attrs(&m["attrs"]),
                contract: Some(1),
                price: m["price"].as_f64().expect("a price"),
            })
            .collect();
        let choices = Choices {
            budget: Budget {
                each: None,
                total: Some(scenario["budget"].as_f64().expect("a budget") as u64),
            },
            refit: false,
            abyssals: true,
            ..Choices::default()
        };
        let mut times = Vec::new();
        let mut result = None;
        for _ in 0..runs {
            let start = Instant::now();
            let facts = Facts::gather(&sim.engine, &sim.catalog, &fit).expect("a ship");
            let setup = Setup::new(&sim.catalog, &facts);
            let problem = setup.damage_problem(&sim.engine, &fit, &choices, &prices, &listings);
            let ready = start.elapsed();
            let found = damage::optimise(&sim.engine, &problem, OUTCOMES);
            times.push((start.elapsed(), ready));
            result = Some((problem, found));
        }
        times.sort();
        let (problem, found) = result.expect("a run");
        let best = found.as_ref().ok().and_then(|sets| sets.first());
        let mut picks: Vec<String> = best
            .map(|o| {
                let modules = o.picks.iter().map(|&c| {
                    let c = &problem.candidates[c];
                    c.offer.map_or_else(
                        || c.module.type_id.to_string(),
                        |offer| format!("#{}", offer.item_id),
                    )
                });
                let rigs = o.rigs.iter().map(|&r| problem.rigs[r].type_id.to_string());
                modules.chain(rigs).collect()
            })
            .unwrap_or_default();
        picks.sort();
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        let (median, ready) = times[times.len() / 2];
        println!(
            "{}",
            serde_json::json!({
                "solver": "ours",
                "name": scenario["name"],
                "ms": ms(median),
                "min": ms(times[0].0),
                "ready": ms(ready),
                "before": Numbers::now(&sim.engine, &fit).dps,
                "dps": best.map(|o| o.numbers.dps),
                "price": best.map(|o| o.price),
                "answered": found.is_ok(),
                "sets": found.as_ref().map_or(0, Vec::len),
                "over": found.iter().flatten().any(|o| o.numbers.cpu.is_over() || o.numbers.powergrid.is_over()),
                "candidates": problem.candidates.len(),
                "rigs": problem.rigs.len(),
                "picks": picks,
            })
        );
    }
}
