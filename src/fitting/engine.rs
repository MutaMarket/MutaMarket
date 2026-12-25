//! The bridge to refine, DarkFenX's fitting engine. Every calculation
//! builds a fresh solar system from the [`Fit`], flown alone in space by
//! a pilot with every skill at five, so nothing of one request is left
//! for the next.

use std::path::Path;

use rc::{
    AddMode, AttrId, EveAttrId, ItemTypeId, MinionState, ModuleRack, PValue, SkillLevel, SolOwned,
    Src,
    err::OptDmgError,
    opt::{OptDmgCandidateMutated, OptDmgCandidateUnlimited, OptDmgStatOptions},
    stats::{
        StatCritOptions, StatCtlAffectors, StatDmgEntry, StatDmgItemKinds, StatResource,
        StatSlotOrdered, StatSlotUnordered, StatTimeOptions, StatTimeOptionsBurst,
    },
};

use super::data::{Slot, TypeId};
use super::fit::{Fit, Module, ModuleState, Mutation};

/// Type id of the character item. EVE uses this one for everyone.
const CHARACTER: i32 = 1373;

/// Highest level a skill trains to.
const MAX_SKILL_LEVEL: i32 = 5;

/// The name the engine's adapted data is cached under.
const CACHE_ALIAS: &str = "tq";

/// Leeway for float noise when comparing what a fit uses with what it
/// has.
const RESOURCE_TOLERANCE: f64 = 1e-6;

/// How many slots of a kind are used, and how many the hull has.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Slots {
    pub used: u32,
    pub total: Option<u32>,
}

/// How much of a fitting resource is used, and how much there is.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Resource {
    pub used: f64,
    pub output: Option<f64>,
}

impl Resource {
    /// Whether more is used than there is.
    pub fn is_over(&self) -> bool {
        self.output
            .is_some_and(|out| self.used > out + RESOURCE_TOLERANCE)
    }
}

/// The numbers the simulator shows for a fit.
#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub high: Slots,
    pub mid: Slots,
    pub low: Slots,
    pub rig: Slots,
    pub subsystem: Slots,
    pub turret: Slots,
    pub launcher: Slots,
    pub drones_launched: Slots,
    pub cpu: Resource,
    pub powergrid: Resource,
    pub calibration: Resource,
    pub drone_bandwidth: Resource,
    pub drone_bay: Resource,
    /// Weapons and drones together, fully spooled.
    pub dps: f64,
    pub weapon_dps: f64,
    pub drone_dps: f64,
    pub volley: f64,
    /// Effective hit points against uniform damage, all layers.
    pub ehp: Option<f64>,
    /// Modules the engine refused, e.g. one the hull has no position
    /// for.
    pub problems: Vec<String>,
}

/// What a damage search scores a fit by.
#[derive(Debug, Clone, Copy, Default)]
pub struct DamageProbe {
    pub cpu: Resource,
    pub powergrid: Resource,
    pub calibration: Resource,
    /// Weapons and drones together, fully spooled.
    pub dps: f64,
}

impl DamageProbe {
    /// Whether CPU, powergrid and calibration are within what the search
    /// may use.
    pub fn fits(&self) -> bool {
        [&self.cpu, &self.powergrid, &self.calibration]
            .into_iter()
            .all(|r| !r.is_over())
    }
}

/// A fit built once to try damage modules on: modules go into its free
/// rack positions and rigs into its free rig slots, one set at a time,
/// in a transaction that leaves the bench as it was. Each search thread
/// takes a copy of its own.
#[derive(Clone)]
pub struct DamageBench {
    sol: SolOwned,
    fit_id: rc::FitId,
}

/// The best set for a bench's fit within a budget.
#[derive(Debug, Clone)]
pub struct BestSet {
    /// Market modules and rigs, one entry for each fitted.
    pub market: Vec<TypeId>,
    /// Abyssal modules, as indices into the ones offered.
    pub abyssals: Vec<usize>,
}

/// There are more combinations than refine goes through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TooMany;

pub struct Engine {
    src: Src,
    /// Every skill, flown at five.
    skills: Vec<TypeId>,
}

impl Engine {
    /// Loads refine's data from the SDE's JSONL files in `data_dir`. The
    /// adapted data is cached in `cache_dir` when there is one, so only
    /// the first start after an SDE update pays for converting it.
    pub fn load(
        data_dir: &Path,
        cache_dir: Option<&Path>,
        skills: Vec<TypeId>,
    ) -> Result<Self, String> {
        let edh = redh::SdeFsEdh::new(data_dir).into();
        let adc = cache_dir.map(|dir| radc::PostcardZfsAdc::new(dir, CACHE_ALIAS).into());
        let src = Src::new(&edh, adc.as_ref())
            .map_err(|error| format!("loading engine data: {error}"))?;
        Ok(Self { src, skills })
    }

    /// `fit` in a fresh solar system, with the modules the engine
    /// refused. None without a ship.
    fn build(&self, fit: &Fit) -> Option<(SolOwned, rc::FitId, Vec<String>)> {
        let mut sol = SolOwned::new(&self.src);
        let mut f = sol.add_fit();
        f.set_character(ItemTypeId::from_i32(CHARACTER));
        for &skill in &self.skills {
            let _ = f.add_skill(
                ItemTypeId::from_i32(skill),
                SkillLevel::from_i32_clamped(MAX_SKILL_LEVEL),
            );
        }
        f.set_ship(ItemTypeId::from_i32(fit.ship?), None, None);
        let mut problems = Vec::new();
        // Subsystems first: a strategic cruiser's racks come from them.
        for &subsystem in &fit.subsystems {
            f.add_subsystem(ItemTypeId::from_i32(subsystem));
        }
        for (rack, modules) in [
            (ModuleRack::High, &fit.high),
            (ModuleRack::Mid, &fit.mid),
            (ModuleRack::Low, &fit.low),
        ] {
            for (i, module) in modules.iter().enumerate() {
                let Some(module) = module else { continue };
                if let Err(error) = add_module(&mut f, rack, at(i), module) {
                    problems.push(format!("module {}: {error}", module.type_id));
                }
            }
        }
        for rig in fit.rigs.iter().flatten() {
            if let Err(error) = f.add_rig(AddMode::Equip, ItemTypeId::from_i32(*rig)) {
                problems.push(format!("rig {rig}: {error}"));
            }
        }
        for stack in &fit.drones {
            for i in 0..stack.count {
                let state = if i < stack.active {
                    MinionState::Engaging
                } else {
                    MinionState::InBay
                };
                f.add_drone(ItemTypeId::from_i32(stack.type_id), state, None, None);
            }
        }
        for &implant in &fit.implants {
            f.add_implant(ItemTypeId::from_i32(implant));
        }
        for &booster in &fit.boosters {
            f.add_booster(ItemTypeId::from_i32(booster));
        }
        let fit_id = f.get_fit_id();
        Some((sol, fit_id, problems))
    }

    /// The fit's numbers. All zero without a ship.
    pub fn stats(&self, fit: &Fit) -> Stats {
        let Some((mut sol, fit_id, problems)) = self.build(fit) else {
            return Stats::default();
        };
        let mut stats = Stats {
            problems,
            ..Stats::default()
        };
        let Ok(mut f) = sol.get_fit(&fit_id) else {
            return stats;
        };
        let mut s = f.stats();
        stats.high = rack_slots(s.get_stat_high_slots());
        stats.mid = rack_slots(s.get_stat_mid_slots());
        stats.low = rack_slots(s.get_stat_low_slots());
        stats.rig = rack_slots(s.get_stat_rig_slots());
        stats.subsystem = slots(s.get_stat_subsystem_slots());
        stats.turret = slots(s.get_stat_turret_slots());
        stats.launcher = slots(s.get_stat_launcher_slots());
        stats.drones_launched = slots(s.get_stat_launched_drones());
        stats.cpu = resource(s.get_stat_cpu());
        stats.powergrid = resource(s.get_stat_powergrid());
        stats.calibration = resource(s.get_stat_calibration());
        stats.drone_bandwidth = resource(s.get_stat_drone_bandwidth(StatCtlAffectors::Unmodified));
        stats.drone_bay = resource(s.get_stat_drone_bay());
        let all = s.get_stat_dmg(
            StatDmgItemKinds::default(),
            fully_spooled(),
            StatCritOptions::default(),
        );
        stats.dps = total(&all.dps);
        stats.volley = total(&all.volley);
        // Sentries are static minions; they count as drones too.
        let minions = StatDmgItemKinds::new(false)
            .with_minion_mobile(true)
            .with_minion_static(true);
        let drones = s.get_stat_dmg(minions, fully_spooled(), StatCritOptions::default());
        stats.drone_dps = total(&drones.dps);
        stats.weapon_dps = stats.dps - stats.drone_dps;
        stats.ehp = s.get_stat_ehp(None).ok().map(|ehp| {
            [ehp.shield, ehp.armor, ehp.hull]
                .into_iter()
                .flatten()
                .map(|layer| layer.buffer.into_f64())
                .sum()
        });
        stats
    }

    /// `fit` built to try damage modules on. None without a ship.
    pub fn damage_bench(&self, fit: &Fit) -> Option<DamageBench> {
        let (sol, fit_id, _) = self.build(fit)?;
        Some(DamageBench { sol, fit_id })
    }
}

impl DamageBench {
    /// The probe of the fit with `modules` put on at their rack
    /// positions and `rigs` fitted. The bench is left as it was.
    pub fn probe(&mut self, modules: &[(Slot, usize, &Module)], rigs: &[TypeId]) -> DamageProbe {
        let mut tx = self.sol.begin_tx();
        let Ok(mut f) = tx.get_fit(&self.fit_id) else {
            return DamageProbe::default();
        };
        for &(slot, i, module) in modules {
            let Some(rack) = rack(slot) else { continue };
            let _ = add_module(&mut f, rack, at(i), module);
        }
        for &rig in rigs {
            let _ = f.add_rig(AddMode::Equip, ItemTypeId::from_i32(rig));
        }
        let mut s = f.stats();
        let damage = s.get_stat_dmg(
            StatDmgItemKinds::default(),
            fully_spooled(),
            StatCritOptions::default(),
        );
        DamageProbe {
            cpu: resource(s.get_stat_cpu()),
            powergrid: resource(s.get_stat_powergrid()),
            calibration: resource(s.get_stat_calibration()),
            dps: total(&damage.dps),
        }
    }
}

impl DamageBench {
    /// The set of market items and abyssal modules, with their prices, that gives the fit the
    /// most damage within `budget`, fitted into its free low and rig slots. The market has as
    /// many of each as it takes, of an abyssal module there is one. None when nothing can be
    /// fitted, not even with every slot left empty.
    pub fn best(
        &mut self,
        market: &[(TypeId, f64)],
        abyssals: &[(&Module, f64)],
        budget: f64,
        threads: usize,
    ) -> Result<Option<BestSet>, TooMany> {
        let market: Vec<_> = market
            .iter()
            .map(|&(type_id, price)| OptDmgCandidateUnlimited {
                type_id: ItemTypeId::from_i32(type_id),
                price: PValue::from_f64_clamped(price),
            })
            .collect();
        // Unmutated modules have no place here; none are offered. The positions of the
        // others are kept, since the answer names them by theirs.
        let (offered, mutated): (Vec<usize>, Vec<_>) = abyssals
            .iter()
            .enumerate()
            .filter_map(|(i, &(module, price))| {
                let mutation = module.mutation.as_ref()?;
                Some((i, self.mutated(mutation, price)))
            })
            .unzip();
        let options = OptDmgStatOptions::new().with_time_options(fully_spooled());
        let Ok(mut fit) = self.sol.get_fit(&self.fit_id) else {
            return Ok(None);
        };
        let budget = PValue::from_f64_clamped(budget);
        let plan = match fit.plan_opt_dmg(&market, &mutated, budget, &options) {
            Ok(plan) => plan,
            Err(error) => return unsolved(&error),
        };
        let search = plan.make_search();
        if threads < 2 || plan.is_small() {
            fit.run_opt_dmg(&search);
        } else {
            let sol = &self.sol;
            std::thread::scope(|scope| {
                for _ in 0..threads {
                    scope.spawn(|| {
                        if let Ok(mut fit) = sol.clone().get_fit(&self.fit_id) {
                            fit.run_opt_dmg(&search);
                        }
                    });
                }
            });
        }
        match search.into_result() {
            Ok(best) => Ok(Some(BestSet {
                market: best
                    .unlimited_type_ids
                    .iter()
                    .map(|id| id.into_i32())
                    .collect(),
                abyssals: best.mutated_indexes.iter().map(|&i| offered[i]).collect(),
            })),
            Err(error) => unsolved(&error),
        }
    }

    /// A module as refine's optimizer takes it, its rolled values as shares of their ranges.
    fn mutated(&self, mutation: &Mutation, price: f64) -> OptDmgCandidateMutated {
        let base = ItemTypeId::from_i32(mutation.base);
        let mutator = ItemTypeId::from_i32(mutation.mutaplasmid);
        let src = self.sol.get_src();
        OptDmgCandidateMutated {
            base_type_id: base,
            mutator_type_id: mutator,
            rolls: mutation
                .attrs
                .iter()
                .filter_map(|(&attr, &value)| {
                    let attr = AttrId::Eve(EveAttrId::from_i32(attr));
                    let value = rc::Value::from_f64_clamped(value);
                    let roll = src.get_mutated_attr_roll(base, mutator, attr, value)?;
                    Some((attr, roll))
                })
                .collect(),
            price: PValue::from_f64_clamped(price),
        }
    }
}

/// What it means that refine has no best set.
fn unsolved(error: &OptDmgError) -> Result<Option<BestSet>, TooMany> {
    match error {
        OptDmgError::FitFailsValidation => Ok(None),
        OptDmgError::TooManyCombinations | OptDmgError::TooManyTypes => Err(TooMany),
    }
}

/// Damage with spooling weapons at full spool, as a fight settles.
fn fully_spooled() -> StatTimeOptions {
    StatTimeOptions::Burst(StatTimeOptionsBurst {
        spool: Some(rc::Spool::SpoolScale(rc::UnitInterval::from_f64_clamped(
            1.0,
        ))),
    })
}

/// The four damage types together. Breacher pods are left out: how much
/// of theirs lands depends on the target's hit points.
fn total(damage: &StatDmgEntry) -> f64 {
    damage.em.into_f64()
        + damage.thermal.into_f64()
        + damage.kinetic.into_f64()
        + damage.explosive.into_f64()
}

fn slots(s: StatSlotUnordered) -> Slots {
    Slots {
        used: s.used.into_u32(),
        total: s.total.map(rc::Count::into_u32),
    }
}

/// Slots with positions: a gap before the last fitted item counts as used.
fn rack_slots(s: StatSlotOrdered) -> Slots {
    Slots {
        used: s.used_max.into_u32(),
        total: s.total.map(rc::Count::into_u32),
    }
}

fn resource(r: StatResource) -> Resource {
    Resource {
        used: r.used.into_f64(),
        output: r.output.map(rc::Value::into_f64),
    }
}

/// The rack a module of this slot goes in; None for rigs and subsystems.
fn rack(slot: Slot) -> Option<ModuleRack> {
    match slot {
        Slot::High => Some(ModuleRack::High),
        Slot::Mid => Some(ModuleRack::Mid),
        Slot::Low => Some(ModuleRack::Low),
        Slot::Rig | Slot::Subsystem => None,
    }
}

/// The rack position a module goes to.
fn at(position: usize) -> AddMode {
    AddMode::Replace(rc::OrderedPos::from_usize_clamped(position))
}

/// Adds a module at a rack position: the base item, mutated, with its
/// charge.
fn add_module<'a>(
    f: &'a mut rc::Fit<'_>,
    rack: ModuleRack,
    mode: AddMode,
    m: &Module,
) -> Result<rc::Module<'a>, rc::err::ModuleAddError> {
    let state = match m.state {
        ModuleState::Offline => rc::ModuleState::Offline,
        ModuleState::Online => rc::ModuleState::Online,
        ModuleState::Active => rc::ModuleState::Active,
    };
    let mut module = f.add_module(rack, mode, ItemTypeId::from_i32(m.base_type()), state)?;
    if let Some(mutation) = &m.mutation
        && let Ok(applied) = module.mutate(ItemTypeId::from_i32(mutation.mutaplasmid))
    {
        roll(applied, mutation);
    }
    if let Some(charge) = m.charge {
        module.set_charge_type_id(ItemTypeId::from_i32(charge));
    }
    Ok(module)
}

/// Sets a fresh mutation's attributes to the rolled values.
fn roll(applied: rc::Mutation<'_>, mutation: &Mutation) {
    let rc::Mutation::Effective(mut effective) = applied else {
        return;
    };
    for (&attr, &value) in &mutation.attrs {
        if let Ok(mut full) = effective.get_full_mattr(AttrId::Eve(EveAttrId::from_i32(attr))) {
            let _ = full.set_value(Some(rc::Value::from_f64_clamped(value)));
        }
    }
}
