//! The damage section: fills the low slots with damage modules and the rig slots with damage
//! rigs for the weapons and drones the fit has, scores each set with the engine and keeps the
//! best. The rest of the fit stays as it is.
//!
//! Besides the market's modules it can try abyssal ones ([`Listing`]): those for sale on
//! contracts right now and those the user owns, each one module with its own rolls and its own
//! price.
//!
//! It searches in stages: each stage adds one module or rig to the best few sets of the stage
//! before, and sets that do not fit the CPU, powergrid, calibration or budget are dropped.
//! If that left sets unexplored, the stacking formula goes through all of them. Where the
//! engine bears the formula out ([`formula`]) that certifies the winner; otherwise it can
//! only improve the incumbent, and a complete engine search ([`exact`]) is what certifies.
//!
//! Ported from EFA's fitting wizard, which this stays close to on purpose: a fix there is a
//! fix here.

mod exact;
mod formula;

use std::{
    collections::{HashMap, HashSet},
    ops::AddAssign,
    sync::atomic::Ordering,
};

use super::{Budget, Change, Limits, Prices, Progress, SearchTiers, Setup};
use crate::fitting::{
    data::{Catalog, Slot, TypeId, attr},
    engine::{DamageBench, DamageProbe, Engine, Resource},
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

/// Synchronizers make a module's faction part of its damage contribution. In their
/// presence compare rolls only within one base type, never across market variants.
const RIG_SYNCHRONIZER_GROUP: i32 = 5140;

/// The rack damage modules go in.
const SLOT: Slot = Slot::Low;

/// Sets kept from one stage to grow in the next.
const BEAM: usize = 20;

/// Threads a search spreads over: half of what the machine has, since
/// the API serves everything else beside it.
fn threads() -> usize {
    (std::thread::available_parallelism().map_or(2, std::num::NonZero::get) / 2).max(1)
}

/// What the damage is tuned for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Goal {
    #[default]
    Dps,
    Volley,
}

impl Goal {
    pub const ALL: [Self; 2] = [Self::Dps, Self::Volley];

    pub fn label(self) -> &'static str {
        match self {
            Self::Dps => "Max DPS",
            Self::Volley => "Max volley",
        }
    }
}

/// What the user picks on the damage section, remembered for the next fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Choices {
    pub goal: Goal,
    /// Which variations of each module the search tries.
    pub search_tiers: SearchTiers,
    pub budget: Budget,
    /// Take off the fitted damage modules and search their slots too, rather than only the
    /// free ones.
    pub refit: bool,
    /// Try the abyssal modules the search is given: the ones for sale
    /// on contracts, the user's own, or both.
    pub abyssals: bool,
    /// The CPU and powergrid the sets may use.
    pub limits: Limits,
}

impl Default for Choices {
    fn default() -> Self {
        Self {
            goal: Goal::default(),
            // Every kind: the most damage is asked for, and the budget is what holds it back.
            search_tiers: SearchTiers::everything(),
            budget: Budget::default(),
            refit: true,
            abyssals: false,
            limits: Limits::default(),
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
    /// The T1 type for comparisons, or the specific base with a synchronizer fitted.
    pub family: TypeId,
    pub module: Module,
    /// The market's price, or what the contract asks.
    pub price: Option<f64>,
    /// The contract an abyssal one is on; there is one of each of those.
    pub offer: Option<Offer>,
    /// Damage and fitting attributes as (attribute, merit), higher is better. Empty for
    /// a kind no mutaplasmid takes.
    pub merits: Vec<(i32, f64)>,
    /// Those attributes as they stand, for the kinds of module it is one of.
    pub values: Vec<(i32, f64)>,
    /// The goal's number with only this on.
    pub alone: f64,
    /// The CPU and powergrid it takes on this fit.
    pub cpu: f64,
    pub power: f64,
}

impl Candidate {
    /// What tells this candidate from the others: its type, and its item for an abyssal one.
    fn key(&self) -> (TypeId, i64) {
        (self.module.type_id, self.offer.map_or(0, |o| o.item_id))
    }
}

/// A rig the search can fit.
#[derive(Debug, Clone)]
pub struct RigCandidate {
    /// The T1 rig of its kind.
    pub family: TypeId,
    pub type_id: TypeId,
    pub price: Option<f64>,
    /// Its bonuses in the attributes damage modules roll, as they stand.
    pub values: Vec<(i32, f64)>,
}

/// A fitted module or rig the search leaves on, with its bonuses in the attributes damage
/// modules roll: they stack with what the search adds.
#[derive(Debug, Clone)]
pub struct Ambient {
    /// The kind of damage module it is; None for a rig.
    pub family: Option<TypeId>,
    pub values: Vec<(i32, f64)>,
}

/// One search, with everything it needs, so it can run off the UI thread.
#[derive(Debug, Clone)]
pub struct Problem {
    /// The fit without the damage modules being redone.
    pub fit: Fit,
    pub goal: Goal,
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
    /// What is fitted of damage modules and rigs and stays on.
    pub ambient: Vec<Ambient>,
    /// The CPU and powergrid the sets may use.
    pub limits: Limits,
}

impl Problem {
    pub fn is_empty(&self) -> bool {
        self.module_depth() + self.rig_depth() == 0
    }

    /// How many modules a set takes at most.
    fn module_depth(&self) -> usize {
        if self.candidates.is_empty() {
            0
        } else {
            self.positions.len()
        }
    }

    fn rig_depth(&self) -> usize {
        if self.rigs.is_empty() {
            0
        } else {
            self.rig_positions.len()
        }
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
    pub volley: f64,
    pub cpu: Resource,
    pub powergrid: Resource,
    pub calibration: Resource,
}

impl Numbers {
    pub fn of(probe: &DamageProbe) -> Self {
        Self {
            dps: probe.dps,
            volley: probe.volley,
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

    /// The number a goal ranks sets by.
    pub fn value(&self, goal: Goal) -> f64 {
        match goal {
            Goal::Dps => self.dps,
            Goal::Volley => self.volley,
        }
    }
}

/// A set of damage modules and rigs the search found, with its numbers.
#[derive(Debug, Clone)]
pub struct Outcome {
    /// Indices into the problem's candidates, one per module.
    pub picks: Vec<usize>,
    /// Indices into the problem's rigs, one per rig.
    pub rigs: Vec<usize>,
    pub score: f64,
    pub numbers: Numbers,
    /// What the modules cost, as far as their prices are known.
    pub price: f64,
    /// Whether every module had a price.
    pub priced: bool,
}

impl Outcome {
    fn best_first(&self, other: &Self) -> std::cmp::Ordering {
        other
            .score
            .total_cmp(&self.score)
            .then(self.price.total_cmp(&other.price))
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

    /// Whether the set has a module off a contract.
    pub fn has_abyssal(&self, problem: &Problem) -> bool {
        self.picks
            .iter()
            .any(|&c| problem.candidates[c].offer.is_some())
    }
}

/// Sets a search dropped, by what they ran out of.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rejected {
    pub cpu: usize,
    pub powergrid: usize,
    pub calibration: usize,
    pub budget: usize,
}

impl AddAssign for Rejected {
    fn add_assign(&mut self, other: Self) {
        self.cpu += other.cpu;
        self.powergrid += other.powergrid;
        self.calibration += other.calibration;
        self.budget += other.budget;
    }
}

impl Rejected {
    fn of(probe: &DamageProbe) -> Self {
        Self {
            cpu: usize::from(probe.cpu.is_over()),
            powergrid: usize::from(probe.powergrid.is_over()),
            calibration: usize::from(probe.calibration.is_over()),
            budget: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// What held the most sets back, in words.
    pub fn limit(&self) -> Option<&'static str> {
        [
            (self.cpu, "CPU"),
            (self.powergrid, "powergrid"),
            (self.calibration, "calibration"),
            (self.budget, "the budget"),
        ]
        .into_iter()
        .filter(|&(n, _)| n > 0)
        .max_by_key(|&(n, _)| n)
        .map(|(_, word)| word)
    }
}

/// What a search found, best first.
#[derive(Debug, Clone, Default)]
pub struct Found {
    pub outcomes: Vec<Outcome>,
    pub rejected: Rejected,
    /// Whether the first set is proven the best there is for the problem: every other set was
    /// scored or ruled out. False when that took too long.
    pub proven: bool,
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

    /// The damage and fitting attributes needed to compare a family, sorted.
    fn comparison_attrs(&self, family: TypeId) -> Vec<i32> {
        let mutas = &self.catalog.mutaplasmids;
        let mut attrs: Vec<i32> = self
            .catalog
            .variations_of(family)
            .iter()
            .copied()
            .chain([family])
            .flat_map(|base| mutas.for_base(base))
            .filter_map(|&m| mutas.get(m))
            .flat_map(|m| m.ranges.iter().map(|&(a, _)| a))
            .collect();
        // Fitting costs can vary between base types even when the roll leaves them alone.
        if !attrs.is_empty() {
            attrs.extend([attr::CPU, attr::POWER]);
            if self
                .catalog
                .variations_of(family)
                .iter()
                .any(|&id| self.catalog.attr(id, attr::DRONE_DAMAGE_BONUS).is_some())
            {
                attrs.push(attr::DRONE_DAMAGE_BONUS);
            }
        }
        attrs.sort_unstable();
        attrs.dedup();
        attrs
    }

    /// A module's values in `attrs`, turned so that higher is better.
    fn merits(&self, module: &Module, attrs: &[i32]) -> Vec<(i32, f64)> {
        let rolled = module.mutation.as_ref();
        let base = rolled.map_or(module.type_id, |m| m.base);
        attrs
            .iter()
            .map(|&a| {
                let value = rolled
                    .and_then(|m| m.attrs.get(&a).copied())
                    .unwrap_or_else(|| self.attr(base, a));
                let up = self.catalog.high_is_good(a);
                (a, if up { value } else { -value })
            })
            .collect()
    }

    /// A module's values in `attrs` as they stand.
    fn values(&self, module: &Module, attrs: &[i32]) -> Vec<(i32, f64)> {
        let rolled = module.mutation.as_ref();
        let base = rolled.map_or(module.type_id, |m| m.base);
        attrs
            .iter()
            .map(|&a| {
                let value = rolled
                    .and_then(|m| m.attrs.get(&a).copied())
                    .unwrap_or_else(|| self.attr(base, a));
                (a, value)
            })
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

    /// Test every base. A faction variant may boost drones even when the usual
    /// weapon upgrade does nothing on this fit.
    fn useful_bases(
        &self,
        bench: &mut DamageBench,
        room: &Room,
        goal: Goal,
    ) -> HashMap<TypeId, TypeId> {
        let Some(&at) = room.positions.first() else {
            return HashMap::new();
        };
        let bare = Numbers::of(&bench.probe(&[], &[])).value(goal);
        let mut bases = HashMap::new();
        for family in self.damage_families() {
            for &id in self.catalog.variations_of(family) {
                let module = Module::new(self.catalog, id);
                let with = Numbers::of(&bench.probe(&[(SLOT, at, &module)], &[])).value(goal);
                if raises(with, bare) {
                    bases.insert(id, family);
                }
            }
        }
        bases
    }

    /// The kinds of damage rig that raise the goal's number on this fit, by T1 type.
    fn useful_rigs(&self, bench: &mut DamageBench, room: &Room, goal: Goal) -> Vec<TypeId> {
        if room.rig_positions.is_empty() {
            return Vec::new();
        }
        let bare = Numbers::of(&bench.probe(&[], &[])).value(goal);
        self.damage_rigs()
            .into_iter()
            .filter(|&rig| raises(Numbers::of(&bench.probe(&[], &[rig])).value(goal), bare))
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
            .useful_bases(&mut bench, &room, choices.goal)
            .into_keys()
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
            goal: choices.goal,
            positions: room.positions.clone(),
            rig_positions: room.rig_positions.clone(),
            removed: room.removed.clone(),
            candidates: Vec::new(),
            rigs: Vec::new(),
            max_total: choices.budget.total.map(|t| t as f64),
            ambient: Vec::new(),
            limits: choices.limits,
        };
        let Some(mut bench) = engine
            .damage_bench(&room.fit)
            .map(|bench| bench.limited(choices.limits))
        else {
            return problem;
        };
        let max_total = problem.max_total;
        let within = |price: Option<f64>| {
            choices.budget.allows(price)
                && price.is_none_or(|p| max_total.is_none_or(|max| p <= max))
        };
        for family in self.useful_rigs(&mut bench, &room, choices.goal) {
            for type_id in self.search_variations(family, true, choices.search_tiers) {
                let price = prices.get(&type_id).copied();
                if within(price) {
                    problem.rigs.push(RigCandidate {
                        family,
                        type_id,
                        price,
                        values: Vec::new(),
                    });
                }
            }
        }
        let Some(&at) = room.positions.first() else {
            return problem;
        };
        let bases = self.useful_bases(&mut bench, &room, choices.goal);
        let families = self.damage_families();
        let synchronizer = room.fit.rigs.iter().flatten().any(|&rig| {
            self.catalog
                .get(rig)
                .is_some_and(|t| t.group_id == RIG_SYNCHRONIZER_GROUP)
        });
        let group = |base, family| if synchronizer { base } else { family };

        let attributes: HashMap<TypeId, Vec<i32>> = families
            .iter()
            .map(|&f| (f, self.comparison_attrs(f)))
            .collect();
        // What stays on and stacks with what the search adds, for the stacking model.
        let mut stacking: Vec<i32> = attributes.values().flatten().copied().collect();
        stacking.sort_unstable();
        stacking.dedup();
        let bonuses = |id: TypeId| -> Vec<(i32, f64)> {
            stacking.iter().map(|&a| (a, self.attr(id, a))).collect()
        };
        for rig in &mut problem.rigs {
            rig.values = bonuses(rig.type_id);
        }
        for module in room.fit.rack(SLOT).iter().flatten() {
            if let Some(family) = self.damage_family(module, &families) {
                problem.ambient.push(Ambient {
                    family: Some(group(module.base_type(), family)),
                    values: self.values(module, &stacking),
                });
            }
        }
        for rig in room.fit.rigs.iter().flatten() {
            problem.ambient.push(Ambient {
                family: None,
                values: bonuses(*rig),
            });
        }
        let mut candidates: Vec<Candidate> = Vec::new();
        for &family in &families {
            for id in self.search_variations(family, false, choices.search_tiers) {
                let price = prices.get(&id).copied();
                if bases.contains_key(&id) && within(price) {
                    let module = Module::new(self.catalog, id);
                    candidates.push(Candidate {
                        family: group(id, family),
                        merits: self.merits(&module, &attributes[&family]),
                        values: self.values(&module, &attributes[&family]),
                        module,
                        price,
                        offer: None,
                        alone: 0.0,
                        cpu: 0.0,
                        power: 0.0,
                    });
                }
            }
        }
        let market = candidates.len();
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
                if !within(Some(listing.price)) || seen.contains(&listing.item_id) {
                    continue;
                }
                let Some(&family) = bases.get(&listing.base) else {
                    continue;
                };
                let Some(module) = listing.module(self.catalog) else {
                    continue;
                };
                seen.insert(listing.item_id);
                candidates.push(Candidate {
                    family: group(listing.base, family),
                    merits: self.merits(&module, &attributes[&family]),
                    values: self.values(&module, &attributes[&family]),
                    alone: 0.0,
                    cpu: 0.0,
                    power: 0.0,
                    module,
                    price: Some(listing.price),
                    offer: Some(Offer {
                        item_id: listing.item_id,
                        contract: listing.contract,
                    }),
                });
            }
        }

        // Remove dominated rolls before paying for an engine transaction per item.
        // Keep the market choices for the price alternatives shown alongside the winner.
        let keep = replacements(&candidates, room.positions.len(), true);
        let bare = bench.probe(&[], &[]);
        for (i, mut c) in candidates.into_iter().enumerate() {
            if i >= market && keep[i].is_none() {
                continue;
            }
            let probe = bench.probe(&[(SLOT, at, &c.module)], &[]);
            if i >= market && bare.fits() && !probe.fits() {
                continue;
            }
            c.alone = Numbers::of(&probe).value(choices.goal);
            c.cpu = probe.cpu.used - bare.cpu.used;
            c.power = probe.powergrid.used - bare.powergrid.used;
            problem.candidates.push(c);
        }
        problem
    }
}

/// Whether a number went up by more than rounding.
fn raises(with: f64, bare: f64) -> bool {
    with > bare * (1.0 + 1e-9) + 1e-9
}

/// Keep enough copies of each trade-off to fill every slot. In lexicographic order a
/// replacement that is no dearer and no worse in any attribute comes first. Only compare
/// against survivors: a discarded replacement already has enough better copies itself.
/// With n candidates and k survivors this takes O(n log n + nk) for fixed attributes.
/// None means the candidate can be discarded. Otherwise, record its strictly preferred
/// substitutes: an optimum using this item can always be chosen to use those first.
fn replacements(candidates: &[Candidate], slots: usize, fitting: bool) -> Vec<Option<Vec<usize>>> {
    let mut keep = vec![Some(Vec::new()); candidates.len()];
    let mut groups = HashMap::new();
    for (i, c) in candidates.iter().enumerate() {
        let damage = |a| !matches!(a, attr::CPU | attr::POWER);
        // No known damage dimensions means no safe comparison (even in the relaxed pass).
        if !c.merits.iter().any(|m| damage(m.0)) {
            continue;
        }
        let (attrs, dims): (Vec<_>, Vec<_>) = c
            .merits
            .iter()
            .filter(|m| fitting || damage(m.0))
            .copied()
            .unzip();
        groups
            .entry((c.family, attrs, c.price.is_some()))
            .or_insert_with(Vec::new)
            .push((i, dims));
    }
    for group in groups.values_mut() {
        group.sort_by(|(i, a), (j, b)| {
            let (x, y) = (&candidates[*i], &candidates[*j]);
            x.price
                .unwrap_or_default()
                .total_cmp(&y.price.unwrap_or_default())
                .then_with(|| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal))
                .then(x.offer.is_some().cmp(&y.offer.is_some()))
        });
        let mut survivors: Vec<&(usize, Vec<f64>)> = Vec::new();
        for entry @ (i, dims) in group.iter() {
            let mut better = Vec::new();
            for &(j, other) in &survivors {
                if other.iter().zip(dims).all(|(a, b)| a >= b) {
                    better.push(*j);
                    if candidates[*j].offer.is_none() || better.len() >= slots {
                        keep[*i] = None;
                        break;
                    }
                }
            }
            if keep[*i].is_some() {
                keep[*i] = Some(better);
                survivors.push(entry);
            }
        }
    }
    keep
}

/// A set being tried, by candidate and rig indices.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
struct State {
    picks: Vec<usize>,
    rigs: Vec<usize>,
}

/// Every choice of rigs for the free rig slots, none included, each once.
fn rig_sets(problem: &Problem) -> Vec<Vec<usize>> {
    let mut all = vec![Vec::new()];
    let mut grow: Vec<Vec<usize>> = vec![Vec::new()];
    for _ in 0..problem.rig_depth() {
        let mut next = Vec::new();
        for set in &grow {
            for r in set.last().copied().unwrap_or(0)..problem.rigs.len() {
                let mut bigger = set.clone();
                bigger.push(r);
                next.push(bigger);
            }
        }
        all.extend(next.iter().cloned());
        grow = next;
    }
    all
}

/// The best sets for the problem, best first, at most `keep` of them. Empty when nothing fits
/// or the search was called off.
pub fn optimise(engine: &Engine, problem: &Problem, progress: &Progress, keep: usize) -> Found {
    let Some(bench) = engine
        .damage_bench(&problem.fit)
        .map(|bench| bench.limited(problem.limits))
    else {
        return Found::default();
    };
    let depth = problem.module_depth();
    let rig_depth = problem.rig_depth();
    progress.total.store(
        ((depth + rig_depth) * BEAM * (problem.candidates.len() + problem.rigs.len()) + 1).max(1),
        Ordering::Relaxed,
    );
    let cheapest = |prices: &mut dyn Iterator<Item = Option<f64>>| {
        let least = prices.flatten().fold(f64::INFINITY, f64::min);
        if least.is_finite() { least } else { 0.0 }
    };
    let cheapest_module = cheapest(&mut problem.candidates.iter().map(|c| c.price));
    let cheapest_rig = cheapest(&mut problem.rigs.iter().map(|r| r.price));
    // What filling the slots still free costs at least, so a set on a budget keeps that much
    // back rather than spending it all on its first modules.
    let reserve = |state: &State| {
        depth.saturating_sub(state.picks.len()) as f64 * cheapest_module
            + rig_depth.saturating_sub(state.rigs.len()) as f64 * cheapest_rig
    };
    // A copy of the bench for each thread, made once and used for every stage.
    let mut benches = vec![bench.clone(); threads()];
    let mut seen: HashSet<State> = HashSet::new();
    let mut all: Vec<Outcome> = Vec::new();
    let mut rejected = Rejected::default();
    let mut beam: Vec<State> = vec![State::default()];
    // Each stage adds a module or a rig, so rigs compete with modules for the budget.
    let mut exhaustive = true;
    for stage in 0..depth + rig_depth {
        // A stage's sets are all one bigger than the last stage's, so none comes up again.
        seen.clear();
        let mut next = Vec::new();
        for state in &beam {
            let mut grow = |grown: State| {
                if seen.insert(grown.clone()) {
                    next.push(grown);
                }
            };
            if state.picks.len() < depth {
                for (c, candidate) in problem.candidates.iter().enumerate() {
                    // There is one of each abyssal module.
                    if candidate.offer.is_some() && state.picks.contains(&c) {
                        continue;
                    }
                    let mut picks = state.picks.clone();
                    picks.push(c);
                    picks.sort_unstable();
                    grow(State {
                        picks,
                        rigs: state.rigs.clone(),
                    });
                }
            }
            if state.rigs.len() < rig_depth {
                for r in 0..problem.rigs.len() {
                    let mut rigs = state.rigs.clone();
                    rigs.push(r);
                    rigs.sort_unstable();
                    grow(State {
                        picks: state.picks.clone(),
                        rigs,
                    });
                }
            }
        }
        if next.is_empty() || progress.stopped() {
            break;
        }
        let (mut scored, dropped) = evaluate_all(&mut benches, problem, &next, progress);
        rejected += dropped;
        if scored.is_empty() {
            break;
        }
        // If every feasible prefix was expanded, even the last stage can be arbitrarily
        // wide: nothing grows from it. An interrupted stage is never a certificate.
        exhaustive &= stage + 1 == depth + rig_depth || scored.len() <= BEAM;
        scored.sort_by(Outcome::best_first);
        let state = |o: &Outcome| State {
            picks: o.picks.clone(),
            rigs: o.rigs.clone(),
        };
        // Sets that leave room in the budget to fill their free slots come first.
        if let Some(max) = problem.max_total {
            let (room, rest): (Vec<_>, Vec<_>) = scored
                .into_iter()
                .partition(|o| o.price + reserve(&state(o)) <= max);
            scored = room.into_iter().chain(rest).collect();
        }
        // Half the beam goes to the strongest sets and half to the ones that are the strongest
        // for their price, so the cheap sets get grown too and not only the dearest.
        let mut grown: Vec<usize> = (0..scored.len().min(BEAM / 2)).collect();
        for i in spread(&frontier(&scored), BEAM / 2)
            .into_iter()
            .chain(0..scored.len())
        {
            if grown.len() >= BEAM {
                break;
            }
            if !grown.contains(&i) {
                grown.push(i);
            }
        }
        beam = grown.into_iter().map(|i| state(&scored[i])).collect();
        // Every stage's sets stay in the running. A set that cannot grow, say one whose T2 rig
        // uses up the calibration a second rig needs, never reaches the last stage, and it
        // can still be the strongest. (EFA shows the last stage's sets only.)
        all.extend(scored);
    }
    if progress.cancelled() {
        return Found::default();
    }
    progress
        .done
        .store(progress.total.load(Ordering::Relaxed), Ordering::Relaxed);

    all.sort_by(Outcome::best_first);
    let mut proven = exhaustive && !progress.stopped();
    if !proven && !progress.stopped() {
        let formula = formula::search(&bench, problem, progress, all.first());
        if let Some(found) = formula.better {
            all.insert(0, found);
        }
        proven = formula.proven;
        if !proven && !progress.stopped() {
            let (better, done) = exact::prove(&bench, problem, progress, all.first());
            if let Some(found) = better {
                all.insert(0, found);
            }
            proven = done;
        }
    }
    if progress.cancelled() {
        return Found::default();
    }
    // Different picks can be the same set: two market modules of one type.
    let mut shown = HashSet::new();
    all.retain(|o| {
        let mut keys: Vec<_> = o
            .picks
            .iter()
            .map(|&c| problem.candidates[c].key())
            .chain(o.rigs.iter().map(|&r| (problem.rigs[r].type_id, -1)))
            .collect();
        keys.sort_unstable();
        shown.insert(keys)
    });
    // Only the sets that fill at least as many slots as the strongest one, and of those the
    // strongest at each price: the best there is, then what a little less damage saves. Any
    // room left goes to the next strongest. Smaller sets are steps on the way, not answers.
    let size = |o: &Outcome| o.picks.len() + o.rigs.len();
    let full = all.first().map_or(0, size);
    all.retain(|o| size(o) >= full);
    let mut order = spread(&frontier(&all), keep);
    for i in 0..all.len() {
        if order.len() >= keep {
            break;
        }
        if !order.contains(&i) {
            order.push(i);
        }
    }
    order.sort_unstable();
    let outcomes: Vec<Outcome> = order.into_iter().map(|i| all[i].clone()).collect();
    proven &= !outcomes.is_empty();
    Found {
        outcomes,
        rejected,
        proven,
    }
}

/// The set of these candidates and rigs, by index, scored on a bench of the problem's fit; None
/// when it does not fit the CPU, powergrid, calibration or budget.
pub fn score(
    bench: &mut DamageBench,
    problem: &Problem,
    picks: &[usize],
    rigs: &[usize],
) -> Option<Outcome> {
    let state = State {
        picks: picks.to_vec(),
        rigs: rigs.to_vec(),
    };
    evaluate(bench, problem, &state, false).ok()
}

/// The sets nothing beats on both damage and price, strongest first, as indices into `sets`,
/// which is sorted best first.
fn frontier(sets: &[Outcome]) -> Vec<usize> {
    let mut cheapest = f64::INFINITY;
    let mut found = Vec::new();
    for (i, set) in sets.iter().enumerate() {
        if set.price < cheapest {
            cheapest = set.price;
            found.push(i);
        }
    }
    found
}

/// At most `n` of `items`, evenly spread, the first and the last among them.
fn spread(items: &[usize], n: usize) -> Vec<usize> {
    if items.len() <= n || n < 2 {
        return items.iter().copied().take(n).collect();
    }
    (0..n)
        .map(|i| items[i * (items.len() - 1) / (n - 1)])
        .collect()
}

/// Score the sets, spread over a few threads; those that do not fit are left out and counted.
fn evaluate_all(
    benches: &mut [DamageBench],
    problem: &Problem,
    sets: &[State],
    progress: &Progress,
) -> (Vec<Outcome>, Rejected) {
    let chunk = sets.len().div_ceil(benches.len().max(1)).max(1);
    std::thread::scope(|scope| {
        let handles: Vec<_> = sets
            .chunks(chunk)
            .zip(benches.iter_mut())
            .map(|(chunk, bench)| {
                scope.spawn(move || {
                    let mut scored = Vec::new();
                    let mut rejected = Rejected::default();
                    for state in chunk {
                        if progress.stopped() {
                            break;
                        }
                        match evaluate(bench, problem, state, false) {
                            Ok(outcome) => scored.push(outcome),
                            Err(dropped) => rejected += dropped,
                        }
                        progress.done.fetch_add(1, Ordering::Relaxed);
                    }
                    (scored, rejected)
                })
            })
            .collect();
        let mut scored = Vec::new();
        let mut rejected = Rejected::default();
        for (chunk, dropped) in handles
            .into_iter()
            .map(|h| h.join().expect("damage worker panicked"))
        {
            scored.extend(chunk);
            rejected += dropped;
        }
        (scored, rejected)
    })
}

/// Fit the set and score it; what it ran out of when it does not fit.
/// `relaxed` lets a set that is over on CPU or powergrid through, for the proof's first pass.
fn evaluate(
    bench: &mut DamageBench,
    problem: &Problem,
    state: &State,
    relaxed: bool,
) -> Result<Outcome, Rejected> {
    // The beam, formula and proof traverse candidates in different orders. Keep the
    // slot assignment and floating-point sum identical for the same set.
    let mut picks = state.picks.clone();
    picks.sort_unstable();
    let modules: Vec<&Candidate> = picks.iter().map(|&c| &problem.candidates[c]).collect();
    let rigs: Vec<&RigCandidate> = state.rigs.iter().map(|&r| &problem.rigs[r]).collect();
    let mut priced = true;
    let price: f64 = modules
        .iter()
        .map(|c| c.price)
        .chain(rigs.iter().map(|r| r.price))
        .map(|price| {
            price.unwrap_or_else(|| {
                priced = false;
                0.0
            })
        })
        .sum();
    // The budget first: it needs no engine.
    if problem.max_total.is_some_and(|max| price > max) {
        return Err(Rejected {
            budget: 1,
            ..Rejected::default()
        });
    }
    let placed: Vec<(Slot, usize, &Module)> = modules
        .iter()
        .zip(&problem.positions)
        .map(|(c, &at)| (SLOT, at, &c.module))
        .collect();
    let rig_types: Vec<TypeId> = rigs.iter().map(|r| r.type_id).collect();
    let probe = bench.probe(&placed, &rig_types);
    let mut rejected = Rejected::of(&probe);
    if relaxed {
        rejected.cpu = 0;
        rejected.powergrid = 0;
    }
    if !rejected.is_empty() {
        return Err(rejected);
    }
    let numbers = Numbers::of(&probe);
    Ok(Outcome {
        picks,
        rigs: state.rigs.clone(),
        score: numbers.value(problem.goal),
        numbers,
        price,
        priced,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A candidate with one damage attribute and its CPU use.
    fn candidate(item: Option<i64>, damage: f64, cpu: f64, price: f64) -> Candidate {
        Candidate {
            family: 1,
            module: Module {
                type_id: if item.is_some() { 20 } else { 10 },
                state: crate::fitting::fit::ModuleState::Online,
                charge: None,
                mutation: None,
                item_id: None,
            },
            price: Some(price),
            offer: item.map(|item_id| Offer {
                item_id,
                contract: Some(1),
            }),
            merits: vec![(50, -cpu), (64, damage)],
            values: vec![(50, cpu), (64, damage)],
            alone: damage,
            cpu,
            power: 0.0,
        }
    }

    #[test]
    fn abyssals_no_set_needs_are_sorted_out() {
        let candidates = vec![
            // The market module.
            candidate(None, 100.0, 30.0, 1e6),
            // Stronger than the market one, at a price.
            candidate(Some(1), 110.0, 30.0, 5e8),
            // Weaker, hungrier and dearer than the market one.
            candidate(Some(2), 99.0, 31.0, 2e6),
            // Cheaper than the first abyssal but weaker: a trade, so it stays.
            candidate(Some(3), 105.0, 30.0, 1e8),
            // Worse than two abyssals in everything, with two slots to fill.
            candidate(Some(4), 104.0, 32.0, 6e8),
            // Strong but CPU-hungry. Fitting is checked separately.
            candidate(Some(5), 120.0, 90.0, 1e6),
        ];

        assert_eq!(
            replacements(&candidates, 2, true),
            [
                Some(vec![]),
                Some(vec![]),
                None,
                Some(vec![]),
                None,
                Some(vec![])
            ]
        );
        // With three slots the fourth could still be the third module.
        assert_eq!(replacements(&candidates, 3, true)[4], Some(vec![3, 1]));
    }

    #[test]
    fn dominance_keeps_unknown_families_and_enough_identical_copies() {
        let mut rolls: Vec<_> = (1..=4)
            .map(|id| candidate(Some(id), 1.1, 24.0, 100.0))
            .collect();
        assert_eq!(
            replacements(&rolls, 2, true),
            [Some(vec![]), Some(vec![0]), None, None]
        );
        // A repeatable market pick wins an exact tie even when it comes last.
        rolls.push(candidate(None, 1.1, 24.0, 100.0));
        assert_eq!(
            replacements(&rolls, 2, true),
            [None, None, None, None, Some(vec![])]
        );
        for c in &mut rolls {
            c.merits.clear();
        }
        for fitting in [true, false] {
            assert_eq!(
                replacements(&rolls, 2, fitting),
                vec![Some(vec![]); rolls.len()]
            );
        }
    }

    #[test]
    fn engine_proof_matches_exhaustive_search_across_two_families() {
        use crate::fitting::{
            Simulator, eft,
            solver::{Facts, Limit, SearchGroup},
        };
        use std::path::Path;

        // Guns and drones in space: gyrostabilizers and drone damage amplifiers share the
        // three free low slots.
        let sim = Simulator::load(Path::new("tests/fixtures/fitting/sde"), None).unwrap();
        let fit = eft::parse(
            &sim.catalog,
            "[Vargur, Split]
Tracking Enhancer II
Tracking Enhancer II
Damage Control II

800mm Repeating Cannon II, Hail L

Hobgoblin II x5
",
        )
        .unwrap()
        .fit;
        let facts = Facts::gather(&sim.engine, &sim.catalog, &fit).unwrap();
        let setup = Setup::new(&sim.catalog, &facts);
        let id = |name| sim.catalog.find(name).unwrap().id;
        let (gyro, amplifier) = (id("Gyrostabilizer II"), id("Drone Damage Amplifier II"));
        let prices = Prices::from([(gyro, 5.0), (amplifier, 4.0)]);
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
        let used = Numbers::now(&sim.engine, &fit).cpu.used.ceil() as u32;
        for (total, cpu) in [
            (None, Limit::Ship),
            (Some(40), Limit::Ship),
            (Some(21), Limit::Ship),
            (Some(12), Limit::Fixed(used + 85)),
            (Some(6), Limit::Ship),
        ] {
            let choices = Choices {
                refit: false,
                abyssals: true,
                search_tiers: SearchTiers::of(&[SearchGroup::T2]),
                budget: Budget { total, each: None },
                limits: Limits {
                    cpu,
                    ..Limits::default()
                },
                ..Choices::default()
            };
            let mut problem = setup.damage_problem(&sim.engine, &fit, &choices, &prices, &listings);
            // The slots are the question here, not the rigs.
            problem.rigs.clear();
            assert_eq!(problem.positions.len(), 3);
            let families: HashSet<_> = problem.candidates.iter().map(|c| c.family).collect();
            assert_eq!(families.len(), 2);

            // Independent enumeration over the raw offers: every set of up to three, the
            // market modules as often as wanted, each roll once.
            let mut bench = sim
                .engine
                .damage_bench(&fit)
                .unwrap()
                .limited(choices.limits);
            let mut items = vec![
                (Module::new(&sim.catalog, gyro), prices[&gyro], true),
                (
                    Module::new(&sim.catalog, amplifier),
                    prices[&amplifier],
                    true,
                ),
            ];
            items.extend(
                listings
                    .iter()
                    .map(|l| (l.module(&sim.catalog).unwrap(), l.price, false)),
            );
            let none = items.len();
            let mut expected = (0.0, f64::INFINITY);
            for first in 0..=none {
                for second in first..=none {
                    for third in second..=none {
                        let picks = [first, second, third];
                        let repeats = picks
                            .windows(2)
                            .any(|pair| pair[0] == pair[1] && pair[0] != none && !items[pair[0]].2);
                        if repeats || first == none {
                            continue;
                        }
                        let mut modules = Vec::new();
                        let mut cost = 0.0;
                        for (at, i) in picks.into_iter().enumerate() {
                            if let Some((m, price, _)) = items.get(i) {
                                modules.push((SLOT, problem.positions[at], m));
                                cost += price;
                            }
                        }
                        if total.is_some_and(|max| cost > max as f64) {
                            continue;
                        }
                        let probe = bench.probe(&modules, &[]);
                        let score = Numbers::of(&probe).value(Goal::Dps);
                        if probe.fits()
                            && (score > expected.0 || (score == expected.0 && cost < expected.1))
                        {
                            expected = (score, cost);
                        }
                    }
                }
            }
            assert!(expected.0 > 0.0);

            // The formula has a term for the guns and one for the drones, and finds the same
            // damage with nothing to start from.
            // The formula has a term for the guns and one for the drones; the engine bears
            // it out, so it proves the same set with nothing to start from.
            let formula = formula::search(&bench, &problem, &Progress::default(), None);
            assert!(formula.proven, "{choices:?}");
            let best = formula.better.expect("a set that fits");
            assert!(
                (best.score - expected.0).abs() < 1e-9,
                "{choices:?} {best:?} {expected:?}"
            );
            assert_eq!(best.price, expected.1, "{choices:?}");

            let (winner, proven) = exact::prove(&bench, &problem, &Progress::default(), None);
            assert!(proven);
            let found = optimise(&sim.engine, &problem, &Progress::default(), 8);
            assert!(found.proven);
            for best in [winner.as_ref().unwrap(), &found.outcomes[0]] {
                assert!(
                    (best.score - expected.0).abs() < 1e-9,
                    "{choices:?} {best:?} {expected:?}"
                );
                assert_eq!(best.price, expected.1, "{choices:?}");
            }
        }
    }

    #[test]
    fn the_engine_reports_what_a_damage_module_changes() {
        use crate::fitting::{
            Simulator, eft,
            engine::{AttrKey, Scaling},
        };
        use std::path::Path;

        let sim = Simulator::load(Path::new("tests/fixtures/fitting/sde"), None).unwrap();
        let fit = eft::parse(
            &sim.catalog,
            "[Vargur, Report]
Gyrostabilizer II
Damage Control II

800mm Repeating Cannon II, Hail L
800mm Repeating Cannon II, Hail L
",
        )
        .unwrap()
        .fit;
        let gyro = sim.catalog.find("Gyrostabilizer II").unwrap().id;
        let damage = sim.catalog.attr_by_name("damageMultiplier").unwrap();
        let speed = sim.catalog.attr_by_name("speedMultiplier").unwrap();
        let bonus = |a| sim.catalog.attr(gyro, a).unwrap();
        let mut bench = sim.engine.damage_bench(&fit).unwrap();

        // A second gyrostabilizer, in the first free low slot: both its bonuses on both
        // cannons, in their stacking chains, at the strength its attributes have.
        let free = fit.rack(SLOT).len();
        let changes = bench.influence(SLOT, free, &Module::new(&sim.catalog, gyro), None);
        let through = |a: i32| -> Vec<_> {
            changes
                .iter()
                .filter(|c| c.sources == [Some(AttrKey::Game(a))])
                .collect()
        };
        assert_eq!(changes.len(), 4);
        for a in [damage, speed] {
            let found = through(a);
            assert_eq!(found.len(), 2, "{changes:?}");
            assert_ne!(found[0].item, found[1].item);
            assert_eq!(found[0].attr, found[1].attr);
            for change in found {
                assert_eq!(change.scaling, Some(Scaling::Multiply));
                assert_eq!(change.multiplier(), Some(bonus(a)));
                assert!(change.stacked && !change.weakened);
            }
        }
        assert_eq!(through(damage)[0].attr, AttrKey::Game(damage));

        // Looked for on one cannon only, it is found there only.
        let one = HashSet::from([changes[0].item]);
        let narrowed = bench.influence(SLOT, free, &Module::new(&sim.catalog, gyro), Some(&one));
        assert_eq!(narrowed.len(), 2);
        assert!(narrowed.iter().all(|c| c.item == changes[0].item));

        // Without it, the fitted gyrostabilizer is what is in those chains.
        let stacked = bench.stacked(&[]);
        for a in [damage, speed] {
            let target = through(a)[0];
            let there: Vec<_> = stacked
                .iter()
                .filter(|c| c.item == target.item && c.attr == target.attr)
                .collect();
            assert_eq!(there.len(), 1, "{stacked:?}");
            assert_eq!(there[0].multiplier(), Some(bonus(a)));
            assert!(there[0].sources.is_empty());
        }
    }

    #[test]
    fn engine_proof_matches_exhaustive_search_without_a_beam_incumbent() {
        use crate::fitting::{
            Simulator, eft,
            solver::{Facts, Limit, SearchGroup},
        };
        use std::{path::Path, time::Instant};

        // Two free low slots and one free rig, with ambient stacking from the first two gyros.
        let sim = Simulator::load(Path::new("tests/fixtures/fitting/sde"), None).unwrap();
        let fit = eft::parse(
            &sim.catalog,
            "[Vargur, Proof]
Gyrostabilizer II
Gyrostabilizer II
Tracking Enhancer II
Damage Control II

800mm Repeating Cannon II, Hail L

Large Projectile Burst Aerator I
",
        )
        .unwrap()
        .fit;
        let facts = Facts::gather(&sim.engine, &sim.catalog, &fit).unwrap();
        let setup = Setup::new(&sim.catalog, &facts);
        let id = |name| sim.catalog.find(name).unwrap().id;
        let gyro = id("Gyrostabilizer II");
        let prices = Prices::from([
            (gyro, 5.0),
            (id("Large Projectile Burst Aerator I"), 2.0),
            (id("Large Projectile Collision Accelerator I"), 3.0),
        ]);
        let damage = sim.catalog.attr_by_name("damageMultiplier").unwrap();
        let speed = sim.catalog.attr_by_name("speedMultiplier").unwrap();
        // Stronger rolls cost more. The second half trades rate of fire against CPU.
        // Leave more distinct first picks than the beam can keep.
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
        let used = Numbers::now(&sim.engine, &fit).cpu.used.ceil() as u32;
        for (goal, total, cpu) in [
            (Goal::Dps, None, Limit::Ship),
            (Goal::Dps, Some(32), Limit::Fixed(used + 52)),
            (Goal::Volley, Some(26), Limit::Ship),
            (Goal::Volley, Some(5), Limit::Fixed(used + 24)),
            (Goal::Dps, Some(3), Limit::Fixed(used)),
        ] {
            let choices = Choices {
                goal,
                refit: false,
                abyssals: true,
                search_tiers: SearchTiers::of(&[SearchGroup::T2]),
                budget: Budget { total, each: None },
                limits: Limits {
                    cpu,
                    ..Limits::default()
                },
            };
            let problem = setup.damage_problem(&sim.engine, &fit, &choices, &prices, &listings);
            assert_eq!(
                (problem.positions.len(), problem.rig_positions.len()),
                (2, 1)
            );
            if total.is_none() {
                assert!(problem.candidates.len() > BEAM);
            }
            // Independent enumeration over the *raw* offers, including those filtered
            // during preparation. The market gyro may repeat, the rolls may not.
            let mut bench = sim
                .engine
                .damage_bench(&fit)
                .unwrap()
                .limited(choices.limits);
            let mut items = vec![(Module::new(&sim.catalog, gyro), prices[&gyro])];
            items.extend(
                listings
                    .iter()
                    .map(|l| (l.module(&sim.catalog).unwrap(), l.price)),
            );
            let mut expected = (0.0, f64::INFINITY);
            for first in 0..=items.len() {
                for second in first..=items.len() {
                    if first == second && first != 0 && first != items.len() {
                        continue;
                    }
                    let mut modules = Vec::new();
                    let mut cost = 0.0;
                    for (at, i) in [first, second].into_iter().enumerate() {
                        if let Some((m, price)) = items.get(i) {
                            modules.push((SLOT, problem.positions[at], m));
                            cost += price;
                        }
                    }
                    for rig in std::iter::once(None).chain(problem.rigs.iter().map(Some)) {
                        let price = cost + rig.and_then(|r| r.price).unwrap_or_default();
                        if total.is_some_and(|max| price > max as f64)
                            || (modules.is_empty() && rig.is_none())
                        {
                            continue;
                        }
                        let probe = bench.probe(&modules, rig.map(|r| r.type_id).as_slice());
                        let score = Numbers::of(&probe).value(goal);
                        if probe.fits()
                            && (score > expected.0 || (score == expected.0 && price < expected.1))
                        {
                            expected = (score, price);
                        }
                    }
                }
            }
            let verification = Progress::default();
            let (winner, proven) = exact::prove(&bench, &problem, &verification, None);
            assert!(proven);
            if total.is_none() {
                // Skipping a first-pick suffix must account for each task exactly once,
                // including tasks already claimed by other workers.
                let tasks = verification.total.load(Ordering::Relaxed);
                assert!(tasks > 0);
                assert_eq!(verification.done.load(Ordering::Relaxed), tasks);
            }
            let found = optimise(&sim.engine, &problem, &Progress::default(), 8);
            assert!(found.proven);
            for best in [winner.as_ref().unwrap(), &found.outcomes[0]] {
                assert!(
                    (best.score - expected.0).abs() < 1e-9,
                    "{choices:?} {best:?} {expected:?}"
                );
                assert_eq!(best.price, expected.1, "{choices:?}");
            }
            let expired = Progress::until(Instant::now());
            assert!(!optimise(&sim.engine, &problem, &expired, 8).proven);
            assert!(!exact::prove(&bench, &problem, &expired, winner.as_ref()).1);
        }

        // The extra rate of fire on the expensive roll is irrelevant to volley.
        // The proof must replace an equally strong incumbent even without a budget.
        let mut tied = [listings[0].clone(), listings[1].clone()];
        tied[1].attrs[1] = tied[0].attrs[1];
        let choices = Choices {
            goal: Goal::Volley,
            refit: false,
            abyssals: true,
            ..Choices::default()
        };
        let mut problem = setup.damage_problem(&sim.engine, &fit, &choices, &Prices::new(), &tied);
        problem.candidates.retain(|c| c.offer.is_some());
        problem.positions.truncate(1);
        problem.rigs.clear();
        let mut bench = sim.engine.damage_bench(&fit).unwrap();
        let expensive = score(&mut bench, &problem, &[1], &[]).unwrap();
        let (winner, proven) =
            exact::prove(&bench, &problem, &Progress::default(), Some(&expensive));
        assert!(proven);
        let winner = winner.unwrap();
        assert_eq!(winner.score, expensive.score);
        assert_eq!(winner.price, tied[0].price);
    }

    #[test]
    fn the_strongest_set_at_each_price() {
        let set = |score: f64, price: f64| Outcome {
            picks: Vec::new(),
            rigs: Vec::new(),
            score,
            numbers: Numbers::default(),
            price,
            priced: true,
        };
        // Best first: the second costs more than the first for less, the fourth as much as
        // the third.
        let sets = [
            set(10.0, 5.0),
            set(9.0, 6.0),
            set(8.0, 3.0),
            set(7.0, 3.0),
            set(6.0, 1.0),
        ];
        assert_eq!(frontier(&sets), [0, 2, 4]);
        assert_eq!(spread(&[0, 2, 4, 6, 8], 3), [0, 4, 8]);
        assert_eq!(spread(&[0, 2], 3), [0, 2]);
    }
}
