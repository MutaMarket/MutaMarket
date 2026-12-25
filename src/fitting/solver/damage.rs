//! The damage section: fills the low slots with damage modules and the rig slots with damage
//! rigs for the weapons and drones the fit has. The rest of the fit stays as it is.
//!
//! What to try is worked out here: the market's modules and, besides those, abyssal ones
//! ([`Listing`]), the ones for sale on contracts right now and those the user owns, each one
//! module with its own rolls and its own price. Which set of them is the best is refine's
//! damage optimizer to say, which answers with the best there is or not at all.
//!
//! Finding what to try is ported from EFA's fitting wizard.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use super::{Budget, Change, Prices, SearchTiers, Setup};
use crate::fitting::{
    data::{Catalog, Slot, TypeId},
    engine::{BestSet, DamageBench, DamageProbe, Engine, Resource, TooMany},
    fit::{Fit, Module, Mutation},
};

/// The damage modules, by their T1 names. All go in low slots.
const FAMILIES: [&str; 7] = [
    "Heat Sink I",
    "Gyrostabilizer I",
    "Magnetic Field Stabilizer I",
    "Ballistic Control System I",
    "Drone Damage Amplifier I",
    "Entropic Radiation Sink I",
    "Vorton Tuning System I",
];

/// The damage rigs, by their T1 names without the size. Which of them do anything for the fit
/// is found by trying them.
const RIGS: [&str; 9] = [
    "Energy Burst Aerator I",
    "Energy Collision Accelerator I",
    "Hybrid Burst Aerator I",
    "Hybrid Collision Accelerator I",
    "Projectile Burst Aerator I",
    "Projectile Collision Accelerator I",
    "Warhead Calefaction Catalyst I",
    "Bay Loading Accelerator I",
    "Sentry Damage Augmentor I",
];

/// The rack damage modules go in.
const SLOT: Slot = Slot::Low;

/// The budget each further set is searched with, as a share of what the last one cost. Eight
/// sets then reach down to about a twentieth of the best one's price.
const CHEAPER: f64 = 2.0 / 3.0;

/// How long to go on looking for cheaper sets. The best set takes the time it takes.
const CHEAPER_TIME: Duration = Duration::from_secs(5);

/// Threads a search spreads over: half of what the machine has, since
/// the API serves everything else beside it.
fn threads() -> usize {
    (std::thread::available_parallelism().map_or(2, std::num::NonZero::get) / 2).max(1)
}

/// What the user picks on the damage section, remembered for the next fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Choices {
    /// Which variations of each module the search tries.
    pub search_tiers: SearchTiers,
    pub budget: Budget,
    /// Take off the fitted damage modules and search their slots too, rather than only the
    /// free ones.
    pub refit: bool,
    /// Try the abyssal modules the search is given: the ones for sale
    /// on contracts, the user's own, or both.
    pub abyssals: bool,
}

impl Default for Choices {
    fn default() -> Self {
        Self {
            // Every kind: the most damage is asked for, and the budget is what holds it back.
            search_tiers: SearchTiers::everything(),
            budget: Budget::default(),
            refit: true,
            abyssals: false,
        }
    }
}

/// One abyssal module the search may fit besides the market's: for sale
/// on a contract, or the user's own.
#[derive(Debug, Clone, PartialEq)]
pub struct Listing {
    /// The game's id of the item.
    pub item_id: i64,
    pub base: TypeId,
    pub mutaplasmid: TypeId,
    /// Rolled values by attribute id.
    pub attrs: Vec<(i32, f64)>,
    /// The contract it is for sale on; None for one the user owns.
    pub contract: Option<i64>,
    /// What it costs to fit, in ISK: what the contract asks, nothing
    /// for an owned one.
    pub price: f64,
}

impl Listing {
    /// The module as it would be fitted. None when the catalog does not
    /// know the mutaplasmid or what it takes.
    pub fn module(&self, catalog: &Catalog) -> Option<Module> {
        let (abyssal, mutation) = Mutation::with_values(
            catalog,
            self.base,
            self.mutaplasmid,
            self.attrs.iter().copied(),
        )?;
        let mut module = Module::new(catalog, abyssal);
        module.mutation = Some(mutation);
        module.item_id = Some(self.item_id);
        Some(module)
    }
}

/// Which abyssal module a candidate is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Offer {
    pub item_id: i64,
    /// The contract it is for sale on; None for one the user owns.
    pub contract: Option<i64>,
}

/// A module the search can fit.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub module: Module,
    /// The market's price, or what the contract asks.
    pub price: Option<f64>,
    /// Which abyssal module it is; there is one of each of those.
    pub offer: Option<Offer>,
}

/// A rig the search can fit.
#[derive(Debug, Clone)]
pub struct RigCandidate {
    pub type_id: TypeId,
    pub price: Option<f64>,
}

/// One search, with everything it needs, so it can run off the async runtime.
#[derive(Debug, Clone)]
pub struct Problem {
    /// The fit without the damage modules being redone.
    pub fit: Fit,
    /// Free low slots, once the fitted damage modules are off.
    pub positions: Vec<usize>,
    /// Free rig positions, the same way.
    pub rig_positions: Vec<usize>,
    /// The fitted damage modules and rigs the search takes off.
    pub removed: Vec<(Slot, usize)>,
    pub candidates: Vec<Candidate>,
    pub rigs: Vec<RigCandidate>,
    /// The most the modules may cost together, in ISK.
    pub max_total: Option<f64>,
}

impl Problem {
    pub fn is_empty(&self) -> bool {
        self.candidates.is_empty() && self.rigs.is_empty()
    }

    /// Every market type the search may try, for fetching their prices first.
    pub fn types(&self) -> HashSet<TypeId> {
        self.candidates
            .iter()
            .filter(|c| c.offer.is_none())
            .map(|c| c.module.type_id)
            .chain(self.rigs.iter().map(|r| r.type_id))
            .collect()
    }

    /// What to spend at most: the budget, or without one more than any set can cost.
    fn budget(&self) -> f64 {
        self.max_total.unwrap_or_else(|| {
            let dearest = self
                .candidates
                .iter()
                .map(|c| c.price)
                .chain(self.rigs.iter().map(|r| r.price))
                .flatten()
                .fold(0.0, f64::max);
            dearest * (self.positions.len() + self.rig_positions.len()) as f64
        })
    }
}

/// What damage modules have to work with on the fit.
#[derive(Debug, Clone)]
pub struct Room {
    /// The fit with the damage modules being redone taken off.
    pub fit: Fit,
    pub removed: Vec<(Slot, usize)>,
    pub positions: Vec<usize>,
    pub rig_positions: Vec<usize>,
}

/// A fit's damage and fitting room.
#[derive(Debug, Clone, Copy, Default)]
pub struct Numbers {
    pub dps: f64,
    pub cpu: Resource,
    pub powergrid: Resource,
    pub calibration: Resource,
}

impl Numbers {
    pub fn of(probe: &DamageProbe) -> Self {
        Self {
            dps: probe.dps,
            cpu: probe.cpu,
            powergrid: probe.powergrid,
            calibration: probe.calibration,
        }
    }

    /// The numbers of `fit` as it is.
    pub fn now(engine: &Engine, fit: &Fit) -> Self {
        engine
            .damage_bench(fit)
            .map_or_else(Self::default, |mut bench| Self::of(&bench.probe(&[], &[])))
    }
}

/// A set of damage modules and rigs the search found, with its numbers.
#[derive(Debug, Clone)]
pub struct Outcome {
    /// Indices into the problem's candidates, one per module.
    pub picks: Vec<usize>,
    /// Indices into the problem's rigs, one per rig.
    pub rigs: Vec<usize>,
    pub numbers: Numbers,
    /// What the modules cost, as far as their prices are known.
    pub price: f64,
    /// Whether every module had a price.
    pub priced: bool,
}

impl Outcome {
    /// The set refine answered with, put on the bench for its numbers.
    fn of(bench: &mut DamageBench, problem: &Problem, set: &BestSet) -> Self {
        let mut picks = Vec::new();
        let mut rigs = Vec::new();
        for &id in &set.market {
            let module = |c: &Candidate| c.offer.is_none() && c.module.type_id == id;
            if let Some(pick) = problem.candidates.iter().position(module) {
                picks.push(pick);
            } else if let Some(rig) = problem.rigs.iter().position(|r| r.type_id == id) {
                rigs.push(rig);
            }
        }
        let abyssals = problem.candidates.iter().enumerate();
        let abyssals: Vec<usize> = abyssals
            .filter(|(_, c)| c.offer.is_some())
            .map(|(i, _)| i)
            .collect();
        picks.extend(set.abyssals.iter().map(|&i| abyssals[i]));

        let prices: Vec<Option<f64>> = picks
            .iter()
            .map(|&c| problem.candidates[c].price)
            .chain(rigs.iter().map(|&r| problem.rigs[r].price))
            .collect();
        let placed: Vec<(Slot, usize, &Module)> = picks
            .iter()
            .zip(&problem.positions)
            .map(|(&c, &at)| (SLOT, at, &problem.candidates[c].module))
            .collect();
        let rig_types: Vec<TypeId> = rigs.iter().map(|&r| problem.rigs[r].type_id).collect();
        Self {
            numbers: Numbers::of(&bench.probe(&placed, &rig_types)),
            price: prices.iter().flatten().sum(),
            priced: prices.iter().all(Option::is_some),
            picks,
            rigs,
        }
    }

    /// What fitting this set does to the fit the problem was made from.
    pub fn change(&self, problem: &Problem, catalog: &Catalog) -> Change {
        let modules = self
            .picks
            .iter()
            .zip(&problem.positions)
            .map(|(&c, &at)| (SLOT, at, problem.candidates[c].module.clone()));
        let rigs = self
            .rigs
            .iter()
            .zip(&problem.rig_positions)
            .map(|(&r, &at)| (Slot::Rig, at, Module::new(catalog, problem.rigs[r].type_id)));
        Change {
            removed: problem.removed.clone(),
            placements: modules.chain(rigs).collect(),
        }
    }
}

impl Setup<'_> {
    /// The damage modules' T1 types the catalog has.
    fn damage_families(&self) -> Vec<TypeId> {
        FAMILIES.iter().filter_map(|name| self.base(name)).collect()
    }

    /// The damage rigs' T1 types for this hull's size.
    fn damage_rigs(&self) -> Vec<TypeId> {
        let size = self.facts.size.label();
        RIGS.iter()
            .filter_map(|name| self.base(&format!("{size} {name}")))
            .collect()
    }

    /// The T1 damage module a fitted module is a variation of, abyssal ones by what they were
    /// made from.
    fn damage_family(&self, module: &Module, families: &[TypeId]) -> Option<TypeId> {
        let id = module.mutation.as_ref().map_or(module.type_id, |m| m.base);
        families
            .iter()
            .copied()
            .find(|&f| f == id || self.catalog.variations_of(f).contains(&id))
    }

    /// The room damage modules have on `fit`: the fit with the fitted ones taken off when they
    /// are being redone, and the low slots that leaves free.
    pub fn damage_room(&self, fit: &Fit, choices: &Choices) -> Room {
        let families = self.damage_families();
        let rig_families = self.damage_rigs();
        let mut next = fit.clone();
        let mut removed = Vec::new();
        if choices.refit {
            for (i, at) in next.rigs.iter_mut().enumerate() {
                if at.is_some_and(|rig| {
                    rig_families
                        .iter()
                        .any(|&f| f == rig || self.catalog.variations_of(f).contains(&rig))
                }) {
                    *at = None;
                    removed.push((Slot::Rig, i));
                }
            }
            for (i, at) in next.rack_mut(SLOT).iter_mut().enumerate() {
                if at
                    .as_ref()
                    .is_some_and(|m| self.damage_family(m, &families).is_some())
                {
                    *at = None;
                    removed.push((SLOT, i));
                }
            }
        }
        let positions = (0..self.facts.total(SLOT))
            .filter(|&i| next.rack(SLOT).get(i).is_none_or(Option::is_none))
            .collect();
        let rig_positions = (0..self.facts.total(Slot::Rig))
            .filter(|&i| next.rigs.get(i).is_none_or(Option::is_none))
            .collect();
        Room {
            fit: next,
            removed,
            positions,
            rig_positions,
        }
    }

    /// The damage modules that raise the damage of this fit, every variation tried: a faction
    /// one may boost drones even when the usual weapon upgrade does nothing here.
    fn useful_bases(&self, bench: &mut DamageBench, room: &Room) -> HashSet<TypeId> {
        let Some(&at) = room.positions.first() else {
            return HashSet::new();
        };
        let bare = bench.probe(&[], &[]).dps;
        self.damage_families()
            .into_iter()
            .flat_map(|family| self.catalog.variations_of(family))
            .copied()
            .filter(|&id| {
                let module = Module::new(self.catalog, id);
                raises(bench.probe(&[(SLOT, at, &module)], &[]).dps, bare)
            })
            .collect()
    }

    /// The kinds of damage rig that raise the damage of this fit, by T1 type.
    fn useful_rigs(&self, bench: &mut DamageBench, room: &Room) -> Vec<TypeId> {
        if room.rig_positions.is_empty() {
            return Vec::new();
        }
        let bare = bench.probe(&[], &[]).dps;
        self.damage_rigs()
            .into_iter()
            .filter(|&rig| raises(bench.probe(&[], &[rig]).dps, bare))
            .collect()
    }

    /// Look up offers by the source type, since several variants (some with drone
    /// damage and some without) can mutate into the very same abyssal type.
    pub(crate) fn damage_abyssal_bases(
        &self,
        engine: &Engine,
        fit: &Fit,
        choices: &Choices,
    ) -> Vec<TypeId> {
        let room = self.damage_room(fit, choices);
        let Some(mut bench) = engine.damage_bench(&room.fit) else {
            return Vec::new();
        };
        let mut bases: Vec<_> = self
            .useful_bases(&mut bench, &room)
            .into_iter()
            .filter(|&id| !self.catalog.mutaplasmids.for_base(id).is_empty())
            .collect();
        bases.sort_unstable();
        bases
    }

    /// The search for the choices on `fit`, with the abyssal modules `listings` offers. Its
    /// candidates are empty when no damage module does anything for the fit.
    pub fn damage_problem(
        &self,
        engine: &Engine,
        fit: &Fit,
        choices: &Choices,
        prices: &Prices,
        listings: &[Listing],
    ) -> Problem {
        let room = self.damage_room(fit, choices);
        let mut problem = Problem {
            fit: room.fit.clone(),
            positions: room.positions.clone(),
            rig_positions: room.rig_positions.clone(),
            removed: room.removed.clone(),
            candidates: Vec::new(),
            rigs: Vec::new(),
            max_total: choices.budget.total.map(|t| t as f64),
        };
        let Some(mut bench) = engine.damage_bench(&room.fit) else {
            return problem;
        };
        let max_total = problem.max_total;
        let within = |price: Option<f64>| {
            choices.budget.allows(price)
                && price.is_none_or(|p| max_total.is_none_or(|max| p <= max))
        };
        for family in self.useful_rigs(&mut bench, &room) {
            for type_id in self.search_variations(family, true, choices.search_tiers) {
                let price = prices.get(&type_id).copied();
                if within(price) {
                    problem.rigs.push(RigCandidate { type_id, price });
                }
            }
        }
        let bases = self.useful_bases(&mut bench, &room);
        for family in self.damage_families() {
            for id in self.search_variations(family, false, choices.search_tiers) {
                let price = prices.get(&id).copied();
                if bases.contains(&id) && within(price) {
                    problem.candidates.push(Candidate {
                        module: Module::new(self.catalog, id),
                        price,
                        offer: None,
                    });
                }
            }
        }
        if choices.abyssals {
            // An owned module left on the fit cannot occupy a second slot.
            let mut seen: HashSet<_> = room
                .fit
                .rack(SLOT)
                .iter()
                .flatten()
                .filter_map(|m| m.item_id)
                .collect();
            for listing in listings {
                if within(Some(listing.price))
                    && bases.contains(&listing.base)
                    && let Some(module) = listing.module(self.catalog)
                    && seen.insert(listing.item_id)
                {
                    problem.candidates.push(Candidate {
                        module,
                        price: Some(listing.price),
                        offer: Some(Offer {
                            item_id: listing.item_id,
                            contract: listing.contract,
                        }),
                    });
                }
            }
        }
        problem
    }
}

/// Whether a number went up by more than rounding.
fn raises(with: f64, bare: f64) -> bool {
    with > bare * (1.0 + 1e-9) + 1e-9
}

/// The best set for the problem, then cheaper ones, at most `keep` in all: each is the best
/// there is at its price. Empty when nothing that fits raises the damage.
pub fn optimise(engine: &Engine, problem: &Problem, keep: usize) -> Result<Vec<Outcome>, TooMany> {
    let Some(mut bench) = engine.damage_bench(&problem.fit) else {
        return Ok(Vec::new());
    };
    let bare = bench.probe(&[], &[]).dps;
    // What has no price counts as free. That only comes up without a budget: with one, such
    // modules are not candidates.
    let free = |price: Option<f64>| price.unwrap_or_default();
    let (abyssals, modules): (Vec<_>, Vec<_>) =
        problem.candidates.iter().partition(|c| c.offer.is_some());
    let market: Vec<(TypeId, f64)> = modules
        .iter()
        .map(|c| (c.module.type_id, free(c.price)))
        .chain(problem.rigs.iter().map(|r| (r.type_id, free(r.price))))
        .collect();
    let abyssals: Vec<(&Module, f64)> = abyssals
        .iter()
        .map(|c| (&c.module, free(c.price)))
        .collect();

    let started = Instant::now();
    let mut found: Vec<Outcome> = Vec::new();
    let mut budget = problem.budget();
    while found.len() < keep {
        let set = match bench.best(&market, &abyssals, budget, threads()) {
            Ok(set) => set,
            // The best set is an answer without the cheaper ones.
            Err(_) if !found.is_empty() => break,
            Err(error) => return Err(error),
        };
        let Some(set) = set else { break };
        let outcome = Outcome::of(&mut bench, problem, &set);
        if !raises(outcome.numbers.dps, bare) {
            break;
        }
        budget = outcome.price * CHEAPER;
        found.push(outcome);
        if budget <= 0.0 || started.elapsed() > CHEAPER_TIME {
            break;
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fitting::{
        Simulator,
        data::attr,
        eft,
        solver::{Facts, SearchGroup},
    };
    use std::path::Path;

    /// A Vargur with two free low slots and a free rig, and as many shield boosters as given
    /// to use up its CPU.
    fn hungry_fit(boosters: usize) -> String {
        let boosters = "Pith X-Type X-Large Shield Booster\n".repeat(boosters);
        format!(
            "[Vargur, Hungry]
Gyrostabilizer II
Gyrostabilizer II
Tracking Enhancer II
Damage Control II

{boosters}Tracking Computer II
Tracking Computer II

800mm Repeating Cannon II, Hail L

Large Projectile Burst Aerator I
"
        )
    }

    /// Every set for the problem's free slots that fits, as its damage and price: up to one
    /// thing per slot, market items as often as wanted and each abyssal module once.
    fn every_set(sim: &Simulator, problem: &Problem) -> Vec<(f64, f64)> {
        /// The ways to fill `slots` slots from `repeats.len()` things, by index.
        fn fillings(repeats: &[bool], slots: usize) -> Vec<Vec<usize>> {
            let mut all = vec![Vec::new()];
            let mut last = all.clone();
            for _ in 0..slots {
                last = last
                    .iter()
                    .flat_map(|set: &Vec<usize>| {
                        let from = set
                            .last()
                            .map_or(0, |&i| if repeats[i] { i } else { i + 1 });
                        (from..repeats.len()).map(move |i| [&set[..], &[i]].concat())
                    })
                    .collect();
                all.extend(last.iter().cloned());
            }
            all
        }
        let mut bench = sim.engine.damage_bench(&problem.fit).unwrap();
        let once: Vec<bool> = problem
            .candidates
            .iter()
            .map(|c| c.offer.is_none())
            .collect();
        let rigs = fillings(&vec![true; problem.rigs.len()], problem.rig_positions.len());
        let mut sets = Vec::new();
        for picks in fillings(&once, problem.positions.len()) {
            let placed: Vec<_> = picks
                .iter()
                .zip(&problem.positions)
                .map(|(&c, &at)| (SLOT, at, &problem.candidates[c].module))
                .collect();
            for rigs in &rigs {
                let types: Vec<_> = rigs.iter().map(|&r| problem.rigs[r].type_id).collect();
                let probe = bench.probe(&placed, &types);
                if probe.fits() {
                    let modules = picks.iter().map(|&c| problem.candidates[c].price);
                    let price = modules
                        .chain(rigs.iter().map(|&r| problem.rigs[r].price))
                        .flatten()
                        .sum();
                    sets.push((probe.dps, price));
                }
            }
        }
        sets
    }

    /// Solves with each budget and compares every set found with trying them all. Everything
    /// needs a price, since a budget leaves out what has none.
    fn check(sim: &Simulator, eft: &str, prices: &Prices, listings: &[Listing], totals: &[u64]) {
        let fit = eft::parse(&sim.catalog, eft).unwrap().fit;
        let facts = Facts::gather(&sim.engine, &sim.catalog, &fit).unwrap();
        let setup = Setup::new(&sim.catalog, &facts);
        let choices = |total| Choices {
            refit: false,
            abyssals: true,
            search_tiers: SearchTiers::of(&[SearchGroup::T2]),
            budget: Budget { total, each: None },
        };
        let problem =
            |total| setup.damage_problem(&sim.engine, &fit, &choices(total), prices, listings);
        let all = problem(None);
        assert!(all.candidates.iter().all(|c| c.price.is_some()));
        assert!(all.rigs.iter().all(|r| r.price.is_some()));
        let sets = every_set(sim, &all);
        for total in totals.iter().copied().map(Some).chain([None]) {
            let found = optimise(&sim.engine, &problem(total), 8).unwrap();
            assert!(!found.is_empty(), "{total:?}");
            let mut ceiling = total.map_or(f64::INFINITY, |t| t as f64);
            for outcome in &found {
                let (dps, price) = (outcome.numbers.dps, outcome.price);
                assert!(price <= ceiling, "{total:?} {outcome:?}");
                let best = sets
                    .iter()
                    .filter(|set| set.1 <= ceiling)
                    .map(|set| set.0)
                    .fold(0.0, f64::max);
                assert!(
                    (dps - best).abs() < best * 1e-9,
                    "{total:?} {best} {outcome:?}"
                );
                // Nothing does as much for less.
                let cheapest = sets
                    .iter()
                    .filter(|set| set.0 >= best * (1.0 - 1e-12))
                    .map(|set| set.1)
                    .fold(f64::INFINITY, f64::min);
                assert_eq!(price, cheapest, "{total:?} {outcome:?}");
                ceiling = price * CHEAPER;
            }
        }
    }

    #[test]
    fn the_sets_are_the_best_there_are_for_guns_and_drones() {
        // Gyrostabilizers and drone damage amplifiers share the three free low slots, and
        // both rig slots are free.
        let sim = Simulator::load(Path::new("tests/fixtures/fitting/sde"), None).unwrap();
        let id = |name| sim.catalog.find(name).unwrap().id;
        let (gyro, amplifier) = (id("Gyrostabilizer II"), id("Drone Damage Amplifier II"));
        let damage = sim.catalog.attr_by_name("damageMultiplier").unwrap();
        let speed = sim.catalog.attr_by_name("speedMultiplier").unwrap();
        // Stronger rolls cost more, and the two families' prices interleave, so which family
        // a slot goes to depends on the budget.
        let listings: Vec<_> = (0..7)
            .flat_map(|i| {
                [
                    Listing {
                        item_id: i64::from(2 * i + 1),
                        base: gyro,
                        mutaplasmid: id("Unstable Gyrostabilizer Mutaplasmid"),
                        attrs: vec![
                            (attr::CPU, 24.0 + f64::from(i % 3) * 4.0),
                            (damage, 1.101 + f64::from(i) * 0.003),
                            (speed, 0.893 - f64::from(i % 4) * 0.004),
                        ],
                        contract: Some(i64::from(2 * i + 1)),
                        price: f64::from(3 * i + 2),
                    },
                    Listing {
                        item_id: i64::from(2 * i + 2),
                        base: amplifier,
                        mutaplasmid: id("Radical Drone Damage Amplifier Mutaplasmid"),
                        attrs: vec![
                            (attr::CPU, 26.0 + f64::from(i % 4) * 3.0),
                            (attr::DRONE_DAMAGE_BONUS, 18.0 + f64::from(i) * 0.9),
                        ],
                        contract: Some(i64::from(2 * i + 2)),
                        price: f64::from(2 * i + 1),
                    },
                ]
            })
            .collect();
        check(
            &sim,
            "[Vargur, Split]
Tracking Enhancer II
Tracking Enhancer II
Damage Control II

800mm Repeating Cannon II, Hail L

Hobgoblin II x5
",
            &Prices::from([
                (gyro, 5.0),
                (amplifier, 4.0),
                (id("Large Projectile Burst Aerator I"), 2.0),
                (id("Large Projectile Collision Accelerator I"), 3.0),
            ]),
            &listings,
            &[40, 21, 12, 6],
        );
    }

    #[test]
    fn the_sets_are_the_best_there_are_when_cpu_is_short() {
        // The fit leaves room for some pairs of rolls only, and its own two gyrostabilizers
        // stack with what goes on.
        let sim = Simulator::load(Path::new("tests/fixtures/fitting/sde"), None).unwrap();
        let id = |name| sim.catalog.find(name).unwrap().id;
        let gyro = id("Gyrostabilizer II");
        let damage = sim.catalog.attr_by_name("damageMultiplier").unwrap();
        let speed = sim.catalog.attr_by_name("speedMultiplier").unwrap();
        // Stronger rolls cost more, and the rate of fire comes at the price of CPU.
        let listings: Vec<_> = (0..24)
            .map(|i| Listing {
                item_id: i64::from(i + 1),
                base: gyro,
                mutaplasmid: id("Unstable Gyrostabilizer Mutaplasmid"),
                attrs: vec![
                    (attr::CPU, 24.0 + f64::from(i % 6) * 3.0),
                    (damage, 1.101 + f64::from(i) * 0.0008),
                    (speed, 0.893 - f64::from(i % 11) * 0.002),
                ],
                contract: Some(i64::from(i + 1)),
                price: f64::from(i + 1),
            })
            .collect();
        let eft = hungry_fit(2);
        let fit = eft::parse(&sim.catalog, &eft).unwrap().fit;
        let cpu = Numbers::now(&sim.engine, &fit).cpu;
        let free = cpu.output.unwrap() - cpu.used;
        assert!((48.0..78.0).contains(&free), "{free} CPU free");
        check(
            &sim,
            &eft,
            &Prices::from([
                (gyro, 5.0),
                (id("Large Projectile Burst Aerator I"), 2.0),
                (id("Large Projectile Collision Accelerator I"), 3.0),
            ]),
            &listings,
            &[32, 26, 5, 3],
        );
    }

    #[test]
    fn what_cannot_be_fitted_is_no_set() {
        // The fit is over its CPU before anything goes on.
        let sim = Simulator::load(Path::new("tests/fixtures/fitting/sde"), None).unwrap();
        let fit = eft::parse(&sim.catalog, &hungry_fit(3)).unwrap().fit;
        assert!(Numbers::now(&sim.engine, &fit).cpu.is_over());
        let facts = Facts::gather(&sim.engine, &sim.catalog, &fit).unwrap();
        let choices = Choices {
            refit: false,
            ..Choices::default()
        };
        let problem = Setup::new(&sim.catalog, &facts).damage_problem(
            &sim.engine,
            &fit,
            &choices,
            &Prices::new(),
            &[],
        );
        assert!(!problem.is_empty());
        assert!(optimise(&sim.engine, &problem, 8).unwrap().is_empty());
    }
}
