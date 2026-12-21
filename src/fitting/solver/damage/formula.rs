//! The stacking formula: a fast way through every set, and with the engine's own account of
//! what the candidates do behind it, the proof that the best set is the best.
//!
//! A damage module's attributes each go into a chain of bonuses with the game's stacking
//! penalty, and the fit's damage is a constant plus a few terms, each a constant times the
//! product of its chains: one term for the weapons a kind of module is for, and one for the
//! drones, whose chain the drone damage amplifiers share with the weapon upgrades that carry
//! a drone bonus. That is cheap to work out, so every set can be gone through in the time the
//! engine scores a few thousand.
//!
//! The formula is not taken on trust. For each choice of rigs the engine scores a spread of
//! sets first, the constants are fitted to those, and the formula is only used when it then
//! gives the engine's number for every one of them. That alone says nothing certain about
//! the sets not sampled, so the search it guides is then a way to a better set and no more.
//!
//! It is a proof when the engine also bears out what the formula takes each candidate to do.
//! The engine reports every change it makes to an attribute and what is behind it, and for
//! every candidate that report has to be the formula's chains and nothing else: the same
//! items and attributes changed as by the others in its chain, by scaling, with the strength
//! the candidate's attribute has, in the stacking chain, and with the bonuses the formula
//! has there from fitted modules and rigs as the only others in it. Then the engine works
//! out the damage of any set from the same bonuses in the same chains as the formula, and
//! what is left to the samples is the engine's arithmetic, which does not depend on the
//! modules: how a chain is penalised, and how damage follows from a weapon's attributes.
//! A change through an attribute the samples show not to move the damage on this fit, such
//! as a missile bonus on a hull without launchers, is left to them as well.
//!
//! The walk then has to finish, and the engine scores every set within [`NEAR`] of the best
//! by the formula, so that rounding cannot pick the winner and the cheapest of equals wins.
//!
//! It covers modules whose bonuses all help. Anything else is left to the engine's own
//! proof.

use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use std::time::{Duration, Instant};

use std::collections::{HashMap, HashSet};

use super::{Numbers, Outcome, Problem, SLOT, State, evaluate, rig_sets, threads};
use crate::fitting::{
    data::{Slot, TypeId, attr},
    engine::{AttrKey, DamageBench, ItemKey, Modification, Resource, Scaling},
    fit::Module,
    solver::Progress,
};

/// A single allowance across all rig choices. Leave at least half the remaining
/// time for the engine when the stages have already used most of the deadline. Going
/// through every set takes seconds only on a tight budget with guns and drones, where the
/// engine's own proof does not get through in the time there is anyway.
const FORMULA_TIME: Duration = Duration::from_secs(6);

fn deadline(now: Instant, overall: Option<Instant>) -> Instant {
    let allowance = overall.map_or(FORMULA_TIME, |end| {
        FORMULA_TIME.min(end.saturating_duration_since(now) / 2)
    });
    now + allowance
}

/// Sets a walk goes through between two looks at the clock. Reading it for every set
/// costs about as much as working the set out.
const CLOCK_INTERVAL: u32 = 1 << 12;

/// How far the formula may be off the engine's number, as a share of it, to be used.
const TOLERANCE: f64 = 1e-9;

/// Sets the engine scores to fit the formula's constants and check it: so many of each kind
/// of module alone, and so many for each term with the kinds mixed.
const SAMPLES: usize = 48;

/// Attributes of one kind that move its weapons' damage at most: damage, rate of fire, and
/// one more. Every chain's power is found by trying, so more would multiply the tries.
const MAX_ATTRS: usize = 3;

/// The smallest pivot, as a share of the largest entry, at which the constants still follow
/// from the samples.
const SINGULAR: f64 = 1e-12;

/// Sets a walk that proves nothing leaves for the engine, the best last: should the engine
/// turn the best down, the next is there.
const KEPT: usize = 8;

/// How close to the best by the formula a set has to be, as a share of the damage, for the
/// engine to score it too: several times what the formula may be off by, so that no set the
/// engine would put first is passed over.
const NEAR: f64 = 8.0 * TOLERANCE;

/// Sets that close to the best a thread remembers at most. With more than these the formula
/// cannot tell the candidates apart, and the proof is left to the engine.
const NEAR_KEPT: usize = 4096;

/// How far past the budget, as a share of it, and past CPU or powergrid, as a share of what
/// the ship gives plus one, a set may be for the walk to go through it still. The engine has
/// the last word on what fits, and its sums round differently, so the walk must not turn
/// down a set the engine would take.
const BUDGET_LEEWAY: f64 = 1e-9;
const FITTING_LEEWAY: f64 = 1e-5;

/// How far a strength the engine reports may be off the candidate's own, as a share of it.
const SAME: f64 = 1e-9;

/// Bonuses in one chain at most; the penalty leaves nothing of those past the first few.
const CHAIN: usize = 24;

/// The stacking penalty on the bonus at `rank`, the strongest at 0.
fn penalty(rank: usize) -> f64 {
    let x = rank as f64 / 2.67;
    (-x * x).exp()
}

/// How strong a bonus is: how far its multiplier is from 1.
fn strength(value: f64) -> f64 {
    (value - 1.0).abs()
}

/// The product of a chain whose bonuses are already in order, the strongest first, with `more`
/// bonuses, in order too, merged in.
fn chain_sorted(penalties: &[f64; CHAIN], values: &[f64], more: &[f64]) -> f64 {
    let (mut i, mut j, mut product) = (0, 0, 1.0);
    for penalty in penalties {
        let value = match (values.get(i), more.get(j)) {
            (Some(&a), Some(&b)) if strength(a) >= strength(b) => {
                i += 1;
                a
            }
            (_, Some(&b)) => {
                j += 1;
                b
            }
            (Some(&a), None) => {
                i += 1;
                a
            }
            (None, None) => break,
        };
        product *= 1.0 + (value - 1.0) * penalty;
    }
    product
}

/// A chain's product: the bonuses, as multipliers, the strongest penalised the least.
fn chain(values: &[f64]) -> f64 {
    let mut sorted = [1.0; CHAIN];
    let n = values.len().min(CHAIN);
    sorted[..n].copy_from_slice(&values[..n]);
    sorted[..n].sort_unstable_by(|a, b| (b - 1.0).abs().total_cmp(&(a - 1.0).abs()));
    sorted[..n]
        .iter()
        .enumerate()
        .map(|(rank, v)| 1.0 + (v - 1.0) * penalty(rank))
        .product()
}

/// An attribute's value as the multiplier it is: 1.1 as it stands, 20 as a percentage.
fn multiplier(value: f64) -> f64 {
    if (0.2..5.0).contains(&value) {
        value
    } else {
        1.0 + value / 100.0
    }
}

/// The base and each column's scale that bring `base + scale * x` closest to `ys` over the
/// samples, each of which is a row of `xs`. None when the samples do not settle them.
fn least_squares(xs: &[Vec<f64>], ys: &[f64]) -> Option<(f64, Vec<f64>)> {
    let columns = xs.first()?.len();
    let count = xs.len() as f64;
    let mean_y = ys.iter().sum::<f64>() / count;
    let means: Vec<f64> = (0..columns)
        .map(|c| xs.iter().map(|x| x[c]).sum::<f64>() / count)
        .collect();
    // The normal equations about the means, with the right-hand side as a last column.
    let mut rows: Vec<Vec<f64>> = (0..columns)
        .map(|a| {
            let mut row: Vec<f64> = (0..columns)
                .map(|b| {
                    xs.iter()
                        .map(|x| (x[a] - means[a]) * (x[b] - means[b]))
                        .sum()
                })
                .collect();
            row.push(
                xs.iter()
                    .zip(ys)
                    .map(|(x, y)| (x[a] - means[a]) * (y - mean_y))
                    .sum(),
            );
            row
        })
        .collect();
    let largest = rows
        .iter()
        .flat_map(|row| &row[..columns])
        .fold(0.0, |most: f64, v| most.max(v.abs()));
    for at in 0..columns {
        let pivot =
            (at..columns).max_by(|&a, &b| rows[a][at].abs().total_cmp(&rows[b][at].abs()))?;
        if rows[pivot][at].abs() <= SINGULAR * largest {
            return None;
        }
        rows.swap(at, pivot);
        for other in 0..columns {
            if other != at {
                let factor = rows[other][at] / rows[at][at];
                for c in at..=columns {
                    rows[other][c] -= factor * rows[at][c];
                }
            }
        }
    }
    let scales: Vec<f64> = (0..columns)
        .map(|c| rows[c][columns] / rows[c][c])
        .collect();
    let base = mean_y - scales.iter().zip(&means).map(|(s, m)| s * m).sum::<f64>();
    Some((base, scales))
}

/// A candidate as the formula sees it.
struct Item {
    candidate: usize,
    /// The kind of module it is, as a place among the candidates' kinds.
    family: usize,
    /// Its multiplier in each chain, 1 in those it has no bonus in.
    values: Vec<f64>,
    price: f64,
    cpu: f64,
    power: f64,
    /// An abyssal module, of which there is one.
    unique: bool,
}

/// The formula for one choice of rigs: the damage is `base` plus, for each term, its scale
/// times a product, that of each of its chains to its power: 1 for a chain that multiplies
/// the damage, -1 for one that divides it and 0 for one that does not touch it.
struct Model<'a> {
    problem: &'a Problem,
    items: Vec<Item>,
    /// The bonuses each chain has before any candidate: fitted modules of the kind and rigs.
    ambient: Vec<Vec<f64>>,
    /// Each chain's kind of module, None for the drones' chain, and its attribute.
    chains: Vec<(Option<usize>, i32)>,
    powers: Vec<i32>,
    /// The term each chain belongs to, as a place in `scales`.
    terms: Vec<usize>,
    base: f64,
    scales: Vec<f64>,
    /// Whether every candidate's bonuses go into one term only, so that a slot given to one
    /// term is taken from the others.
    apart: bool,
    depth: usize,
    /// What the candidates may cost and use together.
    budget: f64,
    cpu: f64,
    power: f64,
    /// For each chain and each place in `items`: the strongest bonuses from there on, as many
    /// as there are slots.
    tops: Vec<Vec<Vec<f64>>>,
    /// For each chain: the places in `items`, the strongest bonus in that chain first.
    by_strength: Vec<Vec<usize>>,
    penalties: [f64; CHAIN],
    best: AtomicU64,
    /// How far under the best a set is still kept and its branch still gone through.
    near: f64,
    /// The largest damage among the samples.
    largest: f64,
    /// Set by a walk with more sets near the best than it can remember.
    crowded: AtomicBool,
    deadline: Instant,
    /// Set by the first walk to see the deadline pass, so the others need no clock.
    expired: AtomicBool,
    progress: &'a Progress,
}

/// A set as the search walks it.
#[derive(Default)]
struct Walk {
    picks: Vec<usize>,
    /// Each chain's bonuses, the ambient ones among them, the strongest first.
    chains: Vec<Vec<f64>>,
    /// Where in its chain each pick's bonus went, to take it out again.
    spots: Vec<Vec<usize>>,
    /// Room to work a bound out in, kept from set to set.
    scratch: Vec<f64>,
    shared: Vec<f64>,
    sharing: Vec<f64>,
    cheapest: Vec<f64>,
    price: f64,
    cpu: f64,
    power: f64,
    /// Sets gone through since the clock was last read.
    ticks: u32,
    /// The best sets seen, as (damage past the base, places in `items`), the best last.
    kept: Vec<(f64, Vec<usize>)>,
}

/// What the formula came to.
#[derive(Debug, Default)]
pub(super) struct Found {
    /// A set better than the one it was given, scored by the engine.
    pub better: Option<Outcome>,
    /// Whether the best set is now known to be the best; see the module's notes.
    pub proven: bool,
}

/// A set better than `incumbent`, borne out by the engine, and whether the best is proven.
/// Neither when the formula does not describe the problem or its time ran out first.
pub(super) fn search(
    bench: &DamageBench,
    problem: &Problem,
    progress: &Progress,
    incumbent: Option<&Outcome>,
) -> Found {
    let mut better = None;
    let proven = attempt(bench, problem, progress, incumbent, &mut better).unwrap_or(false);
    Found { better, proven }
}

/// What each candidate does to the fit, as the engine reports it. A candidate of a type seen
/// before is only looked for on the items the first of its type changed: what a module acts
/// on comes with its type, its rolls only set how strongly.
fn influences(
    bench: &mut DamageBench,
    problem: &Problem,
    stopped: &dyn Fn() -> bool,
) -> Option<Vec<Vec<Modification>>> {
    let position = *problem.positions.first()?;
    let mut reach: HashMap<TypeId, HashSet<ItemKey>> = HashMap::new();
    let mut all = Vec::with_capacity(problem.candidates.len());
    for candidate in &problem.candidates {
        if stopped() {
            return None;
        }
        let kind = candidate.module.type_id;
        let found = bench.influence(SLOT, position, &candidate.module, reach.get(&kind));
        reach
            .entry(kind)
            .or_insert_with(|| found.iter().map(|m| m.item).collect());
        all.push(found);
    }
    Some(all)
}

/// Whether two numbers are the same but for rounding.
fn same(a: f64, b: f64) -> bool {
    (a - b).abs() <= SAME * a.abs().max(b.abs())
}

/// The search behind [`search`]: puts a better set in `best` and says whether the best is
/// proven.
fn attempt(
    bench: &DamageBench,
    problem: &Problem,
    progress: &Progress,
    incumbent: Option<&Outcome>,
    best: &mut Option<Outcome>,
) -> Option<bool> {
    let deadline = deadline(Instant::now(), progress.deadline);
    let candidates = &problem.candidates;
    let depth = problem.module_depth();
    let mut families: Vec<TypeId> = Vec::new();
    for candidate in candidates {
        if !families.contains(&candidate.family) {
            families.push(candidate.family);
        }
    }
    if depth == 0 || families.is_empty() {
        return None;
    }
    let value = |values: &[(i32, f64)], a: i32| {
        values
            .iter()
            .find(|v| v.0 == a && v.1 != 0.0)
            .map(|v| multiplier(v.1))
    };
    // Every chain: an attribute of one kind of module, which works on that kind's weapons,
    // or the drone bonus, which is one chain whatever kind of module it is on. With it the
    // term the chain is part of.
    let mut chains: Vec<(Option<usize>, i32)> = Vec::new();
    let mut terms: Vec<usize> = Vec::new();
    let mut count = 0;
    for (kind, &family) in families.iter().enumerate() {
        let of_kind = || candidates.iter().filter(move |c| c.family == family);
        let attrs: Vec<i32> = of_kind()
            .next()?
            .values
            .iter()
            .map(|v| v.0)
            .filter(|&a| a != attr::CPU && a != attr::POWER && a != attr::DRONE_DAMAGE_BONUS)
            // Secondary bonuses can be absent on all variants in the selected tiers.
            .filter(|&a| of_kind().any(|c| c.values.iter().any(|v| v.0 == a && v.1 != 0.0)))
            .collect();
        if attrs.len() > MAX_ATTRS {
            return None;
        }
        if !attrs.is_empty() {
            chains.extend(attrs.iter().map(|&a| (Some(kind), a)));
            terms.extend(attrs.iter().map(|_| count));
            count += 1;
        }
    }
    let drones = |c: &super::Candidate| value(&c.values, attr::DRONE_DAMAGE_BONUS);
    if candidates.iter().any(|c| drones(c).is_some()) {
        chains.push((None, attr::DRONE_DAMAGE_BONUS));
        terms.push(count);
        count += 1;
    }
    if chains.is_empty() {
        return None;
    }
    let items = |order: &dyn Fn(&Item) -> f64| -> Option<Vec<Item>> {
        let mut items: Vec<Item> = (0..candidates.len())
            .map(|c| {
                let candidate = &candidates[c];
                let family = families.iter().position(|&f| f == candidate.family)?;
                Some(Item {
                    candidate: c,
                    family,
                    values: chains
                        .iter()
                        .map(|&(kind, a)| match kind {
                            Some(kind) if kind == family => value(&candidate.values, a),
                            Some(_) => Some(1.0),
                            // Some faction variants add a drone bonus that their ordinary
                            // counterparts do not have.
                            None => Some(drones(candidate).unwrap_or(1.0)),
                        })
                        .collect::<Option<_>>()?,
                    price: candidate.price.unwrap_or(0.0),
                    cpu: candidate.cpu,
                    power: candidate.power,
                    unique: candidate.offer.is_some(),
                })
            })
            .collect::<Option<_>>()?;
        items.sort_by(|a, b| order(b).total_cmp(&order(a)));
        Some(items)
    };
    let fitted: Vec<Vec<f64>> = chains
        .iter()
        .map(|&(kind, a)| {
            problem
                .ambient
                .iter()
                .filter(|m| kind.is_none_or(|k| m.family.is_none_or(|f| f == families[k])))
                .filter_map(|m| value(&m.values, a))
                .collect()
        })
        .collect();

    let stopped = || progress.cancelled() || Instant::now() >= deadline;
    let mut bench = bench.clone();
    let mut proven = true;
    let mut reports: Option<Vec<Vec<Modification>>> = None;
    for rigs in rig_sets(problem) {
        if stopped() {
            return Some(false);
        }
        let rig_types: Vec<TypeId> = rigs.iter().map(|&r| problem.rigs[r].type_id).collect();
        let bare = bench.probe(&[], &rig_types);
        let rig_price: f64 = rigs.iter().filter_map(|&r| problem.rigs[r].price).sum();
        let left = problem
            .max_total
            .map_or(f64::INFINITY, |max| max - rig_price);
        // Rigs that do not fit, or cost too much, take no modules either.
        if bare.calibration.is_over() || left < 0.0 {
            continue;
        }
        let mut ambient = fitted.clone();
        for (chain, &(_, a)) in ambient.iter_mut().zip(&chains) {
            chain.extend(
                rigs.iter()
                    .filter_map(|&r| value(&problem.rigs[r].values, a)),
            );
        }
        let room = |r: Resource| {
            r.output.map_or(f64::INFINITY, |o| {
                o - r.used + FITTING_LEEWAY * (1.0 + o.abs())
            })
        };
        let mut model = Model {
            problem,
            items: items(&|i| problem.candidates[i.candidate].alone)?,
            ambient,
            chains: chains.clone(),
            powers: vec![0; chains.len()],
            terms: terms.clone(),
            base: 0.0,
            scales: vec![1.0; count],
            apart: false,
            depth,
            budget: left + BUDGET_LEEWAY * left.abs(),
            cpu: room(bare.cpu),
            power: room(bare.powergrid),
            tops: Vec::new(),
            by_strength: Vec::new(),
            penalties: std::array::from_fn(penalty),
            best: AtomicU64::new(0),
            near: 0.0,
            largest: 0.0,
            crowded: AtomicBool::new(false),
            deadline,
            expired: AtomicBool::new(false),
            progress,
        };
        if model.calibrate(&mut bench, &rig_types).is_none() {
            // Keep any improvement already verified with earlier rig choices.
            return Some(false);
        }
        if proven {
            if reports.is_none() {
                reports = influences(&mut bench, problem, &stopped);
            }
            proven = reports
                .as_ref()
                .is_some_and(|reports| model.borne_out(reports, &bench.stacked(&rig_types)));
        }
        // Nothing with these rigs beats the best so far unless it gets past this.
        let score = best.as_ref().or(incumbent).map_or(0.0, |o| o.score);
        let floor = score - model.base;
        model.near = NEAR * model.largest.max(score);
        model.best = AtomicU64::new(floor.max(0.0).to_bits());
        model.tops = model.suffix_tops();
        model.by_strength = (0..chains.len())
            .map(|k| {
                let mut places: Vec<usize> = (0..model.items.len()).collect();
                places.sort_by(|&a, &b| {
                    strength(model.items[b].values[k])
                        .total_cmp(&strength(model.items[a].values[k]))
                });
                places
            })
            .collect();
        let (kept, whole) = model.search();
        proven &= whole;
        // The engine has the last word on what the formula found: on the best of them
        // when this is a way to a better set only, on all of them for the proof.
        for (damage, picks) in kept.into_iter().rev() {
            let state = State {
                picks: picks.iter().map(|&p| model.items[p].candidate).collect(),
                rigs: rigs.clone(),
            };
            let Ok(outcome) = evaluate(&mut bench, problem, &state, false) else {
                // The walk took a set for one that fits and may have left others out for
                // it.
                proven = false;
                continue;
            };
            // The formula has to hold for the sets it found best, sampled or not.
            if (outcome.score - (model.base + damage)).abs() > model.near {
                proven = false;
            }
            if best
                .as_ref()
                .or(incumbent)
                .is_none_or(|old| outcome.best_first(old).is_lt())
            {
                *best = Some(outcome);
            }
            if !proven {
                break;
            }
        }
    }
    Some(proven)
}

/// The changes to one attribute of one item, with how they scale it.
type Target = (ItemKey, AttrKey, Scaling);

/// What the formula takes the candidates' bonuses to do.
struct Claims<'a> {
    /// Each chain's kind of module, None for the drones' chain, and its attribute.
    chains: &'a [(Option<usize>, i32)],
    powers: &'a [i32],
    /// The bonuses each chain has before any candidate.
    ambient: &'a [Vec<f64>],
}

/// Whether the engine's account of what the candidates do is the formula's: see the
/// module's notes. `items` are the candidates, `reports` has what each candidate changes on the fit, `stacked` every
/// change in a stacking chain on the fit with this choice of rigs and no candidate.
fn borne_out(
    claims: &Claims<'_>,
    items: &[Item],
    reports: &[Vec<Modification>],
    stacked: &[Modification],
) -> bool {
    // What each chain's bonuses change, the same for every candidate with one.
    let mut targets: Vec<Option<HashSet<Target>>> = vec![None; claims.chains.len()];
    for item in items {
        let Some(report) = reports.get(item.candidate) else {
            return false;
        };
        // The chain a change through one of the candidate's attributes belongs to.
        let chain_of = |source: AttrKey| {
            claims.chains.iter().position(|&(kind, a)| {
                AttrKey::Game(a) == source && kind.is_none_or(|kind| kind == item.family)
            })
        };
        let mut found: Vec<HashSet<Target>> = vec![HashSet::new(); claims.chains.len()];
        for change in report {
            let &[Some(source)] = &change.sources[..] else {
                return false;
            };
            let Some(k) = chain_of(source) else {
                return false;
            };
            if claims.powers[k] == 0 {
                continue;
            }
            let (Some(scaling), Some(multiplier)) = (change.scaling, change.multiplier()) else {
                return false;
            };
            if !change.stacked || change.weakened || !same(multiplier, item.values[k]) {
                return false;
            }
            found[k].insert((change.item, change.attr, scaling));
        }
        for (k, found) in found.into_iter().enumerate() {
            if claims.powers[k] == 0 || strength(item.values[k]) == 0.0 {
                continue;
            }
            if found.is_empty() {
                return false;
            }
            match &targets[k] {
                Some(others) if *others != found => return false,
                Some(_) => {}
                None => targets[k] = Some(found),
            }
        }
    }
    // No attribute is in two chains, which the engine would penalise as one.
    let mut taken: HashSet<(ItemKey, AttrKey)> = HashSet::new();
    for target in targets.iter().flatten().flatten() {
        if !taken.insert((target.0, target.1)) {
            return false;
        }
    }
    // The others in each chain are the bonuses the formula has there.
    for (k, targets) in targets.iter().enumerate() {
        let mut ours: Vec<f64> = claims.ambient[k]
            .iter()
            .copied()
            .filter(|&v| strength(v) > 0.0)
            .collect();
        ours.sort_by(f64::total_cmp);
        for &(item, attr, _) in targets.iter().flatten() {
            let mut theirs = Vec::new();
            for change in stacked.iter().filter(|c| c.item == item && c.attr == attr) {
                match change.multiplier() {
                    Some(_) if change.weakened => return false,
                    Some(v) if strength(v) > 0.0 => theirs.push(v),
                    Some(_) => {}
                    None => return false,
                }
            }
            theirs.sort_by(f64::total_cmp);
            if theirs.len() != ours.len() || !theirs.iter().zip(&ours).all(|(&a, &b)| same(a, b)) {
                return false;
            }
        }
    }
    true
}

impl Model<'_> {
    /// Whether the engine bears the formula out with this choice of rigs; see [`borne_out`].
    fn borne_out(&self, reports: &[Vec<Modification>], stacked: &[Modification]) -> bool {
        let claims = Claims {
            chains: &self.chains,
            powers: &self.powers,
            ambient: &self.ambient,
        };
        borne_out(&claims, &self.items, reports, stacked)
    }

    /// The damage past the base for a set's bonuses, which already hold the ambient ones.
    fn damage(&self, chains: &[Vec<f64>]) -> f64 {
        let mut products = vec![1.0; self.scales.len()];
        for ((values, &power), &term) in chains.iter().zip(&self.powers).zip(&self.terms) {
            products[term] *= chain(values).powi(power);
        }
        products.iter().zip(&self.scales).map(|(p, s)| p * s).sum()
    }

    /// The engine's numbers for a spread of `count` sets of the candidates at `members`, each
    /// with its chains' bonuses. None when CPU and powergrid do not add up, or time ran out.
    fn sample(
        &self,
        bench: &mut DamageBench,
        rigs: &[TypeId],
        members: &[usize],
        count: usize,
    ) -> Option<Vec<(Vec<Vec<f64>>, f64)>> {
        let problem = self.problem;
        let n = members.len();
        let empty = bench.probe(&[], rigs);
        // Sets of every size, picked evenly through the candidates with a stride that visits
        // them all, the empty set and the strongest ones among them.
        let mut samples: Vec<Vec<usize>> = vec![Vec::new()];
        let mut at = 0usize;
        while samples.len() < count {
            let size = 1 + samples.len() % self.depth;
            let mut set: Vec<usize> = Vec::new();
            for _ in 0..size {
                at = (at + 7919) % n.max(1);
                let place = members[at];
                if !(self.items[place].unique && set.contains(&place)) {
                    set.push(place);
                }
            }
            samples.push(set);
        }
        samples.push(members[..n.min(self.depth)].to_vec());
        let mut seen: Vec<(Vec<Vec<f64>>, f64)> = Vec::new();
        for set in &samples {
            if self.stopped() {
                return None;
            }
            let placed: Vec<(Slot, usize, &Module)> = set
                .iter()
                .zip(&problem.positions)
                .map(|(&i, &p)| (SLOT, p, &problem.candidates[self.items[i].candidate].module))
                .collect();
            let probe = bench.probe(&placed, rigs);
            let size = placed.len();
            let sum =
                |f: fn(&Item) -> f64| set[..size].iter().map(|&i| f(&self.items[i])).sum::<f64>();
            let close =
                |model: f64, engine: f64| (model - engine).abs() <= 1e-6 * (1.0 + engine.abs());
            if !close(empty.cpu.used + sum(|i| i.cpu), probe.cpu.used)
                || !close(
                    empty.powergrid.used + sum(|i| i.power),
                    probe.powergrid.used,
                )
            {
                return None;
            }
            let mut chains = self.ambient.clone();
            for &i in &set[..size] {
                for (chain, &v) in chains.iter_mut().zip(&self.items[i].values) {
                    chain.push(v);
                }
            }
            seen.push((chains, Numbers::of(&probe).value(problem.goal)));
        }
        Some(seen)
    }

    /// The powers, base and scales with which the formula gives the engine's number for
    /// every sample: `powers` as they are, but for the chains in `open`, which are tried at
    /// -1, 0 and 1. The fewest chains that explain the samples win, so that one which does
    /// nothing is not taken in for a share of the rounding. None when nothing explains them.
    fn fit(
        &self,
        seen: &[(Vec<Vec<f64>>, f64)],
        open: &[usize],
        powers: &[i32],
    ) -> Option<(Vec<i32>, f64, Vec<f64>)> {
        let largest = seen.iter().map(|s| s.1.abs()).fold(0.0, f64::max);
        let ys: Vec<f64> = seen.iter().map(|s| s.1).collect();
        // Each sample's chains, worked out once.
        let worked: Vec<Vec<f64>> = seen
            .iter()
            .map(|s| s.0.iter().map(|values| chain(values)).collect())
            .collect();
        let mut tries: Vec<Vec<i32>> = vec![powers.to_vec()];
        for &k in open {
            tries = tries
                .into_iter()
                .flat_map(|t| {
                    [-1, 0, 1].map(|p| {
                        let mut next = t.clone();
                        next[k] = p;
                        next
                    })
                })
                .collect();
        }
        // The best try so far by (chains in use, how far off), and what it found.
        let mut rank: Option<(usize, f64)> = None;
        let mut fitted = None;
        for powers in tries {
            // A term none of whose chains touch the damage has a product of 1 throughout,
            // which the base already covers.
            let used: Vec<usize> = (0..self.scales.len())
                .filter(|&term| {
                    powers
                        .iter()
                        .zip(&self.terms)
                        .any(|(&p, &t)| t == term && p != 0)
                })
                .collect();
            if used.is_empty() {
                continue;
            }
            let xs: Vec<Vec<f64>> = worked
                .iter()
                .map(|chains| {
                    used.iter()
                        .map(|&term| {
                            chains
                                .iter()
                                .zip(&powers)
                                .zip(&self.terms)
                                .filter(|&(_, &t)| t == term)
                                .map(|((c, &p), _)| c.powi(p))
                                .product()
                        })
                        .collect()
                })
                .collect();
            let Some((base, found)) = least_squares(&xs, &ys) else {
                continue;
            };
            let off = xs
                .iter()
                .zip(&ys)
                .map(|(x, y)| {
                    let model: f64 = x.iter().zip(&found).map(|(x, s)| x * s).sum();
                    (base + model - y).abs()
                })
                .fold(0.0, f64::max);
            let chains = powers.iter().filter(|&&p| p != 0).count();
            if off <= TOLERANCE * largest
                && found.iter().all(|&s| s > 0.0)
                && rank.is_none_or(|best| (chains, off) < best)
            {
                let mut scales = vec![0.0; self.scales.len()];
                for (&term, &scale) in used.iter().zip(&found) {
                    scales[term] = scale;
                }
                rank = Some((chains, off));
                fitted = Some((powers, base, scales));
            }
        }
        fitted
    }

    /// Fit the powers and constants to the engine's numbers for a spread of sets, and check
    /// that the formula then gives every one of them, and that CPU and powergrid add up. None
    /// when it does not.
    ///
    /// With several kinds of module among the candidates each kind's chains are worked out
    /// on sets of that kind alone, which keeps the tries few, and the whole formula is then
    /// held against sets that mix the kinds.
    fn calibrate(&mut self, bench: &mut DamageBench, rigs: &[TypeId]) -> Option<()> {
        let n = self.items.len();
        if n == 0 {
            return None;
        }
        let all: Vec<usize> = (0..n).collect();
        let kinds = self.items.iter().map(|i| i.family).max()? + 1;
        let mut powers = vec![0; self.powers.len()];
        let mut open: Vec<usize> = (0..powers.len()).collect();
        if kinds > 1 {
            for kind in 0..kinds {
                let members: Vec<usize> = all
                    .iter()
                    .copied()
                    .filter(|&i| self.items[i].family == kind)
                    .collect();
                // The chains this kind has a bonus in.
                let own: Vec<usize> = open
                    .iter()
                    .copied()
                    .filter(|&k| {
                        members
                            .iter()
                            .any(|&i| strength(self.items[i].values[k]) > 0.0)
                    })
                    .collect();
                let seen = self.sample(bench, rigs, &members, SAMPLES)?;
                let (found, _, _) = self.fit(&seen, &own, &vec![0; powers.len()])?;
                for k in own {
                    // The drones' chain is on several kinds, which have to agree on it.
                    if found[k] != 0 && powers[k] != 0 && powers[k] != found[k] {
                        return None;
                    }
                    if found[k] != 0 {
                        powers[k] = found[k];
                    }
                }
            }
            open.clear();
        }
        let terms = self.scales.len();
        let seen = self.sample(bench, rigs, &all, SAMPLES * terms)?;
        let (powers, base, scales) = self.fit(&seen, &open, &powers)?;
        self.largest = seen.iter().map(|s| s.1.abs()).fold(0.0, f64::max);
        // A bonus has to help for the search's bound to hold: more than 1 in a chain that
        // multiplies the damage, less in one that divides it.
        for (k, &power) in powers.iter().enumerate() {
            let helps = |v: f64| match power {
                1 => v >= 1.0,
                -1 => v <= 1.0,
                _ => true,
            };
            let all = self.items.iter().map(|i| i.values[k]);
            if !all.chain(self.ambient[k].iter().copied()).all(helps) {
                return None;
            }
        }
        self.powers = powers;
        self.base = base;
        self.scales = scales;
        self.apart = self.items.iter().all(|item| {
            let mut fed = item
                .values
                .iter()
                .zip(&self.powers)
                .zip(&self.terms)
                .filter(|&((&v, &power), _)| power != 0 && strength(v) > 0.0)
                .map(|(_, &term)| term);
            fed.next().is_none_or(|first| fed.all(|term| term == first))
        });
        // The strongest by the formula first, so the bound falls off fast.
        let solo: Vec<f64> = self
            .items
            .iter()
            .map(|item| {
                let mut chains = self.ambient.clone();
                for (chain, &v) in chains.iter_mut().zip(&item.values) {
                    chain.push(v);
                }
                self.damage(&chains)
            })
            .collect();
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by(|&a, &b| solo[b].total_cmp(&solo[a]));
        let mut items: Vec<Option<Item>> = std::mem::take(&mut self.items)
            .into_iter()
            .map(Some)
            .collect();
        self.items = order.into_iter().filter_map(|i| items[i].take()).collect();
        Some(())
    }

    /// For each chain and place: the strongest bonuses of the candidates from that place on.
    fn suffix_tops(&self) -> Vec<Vec<Vec<f64>>> {
        (0..self.powers.len())
            .map(|k| {
                let mut top: Vec<f64> = Vec::new();
                let mut tops = vec![Vec::new(); self.items.len() + 1];
                for (p, item) in self.items.iter().enumerate().rev() {
                    let copies = if item.unique { 1 } else { self.depth };
                    for _ in 0..copies {
                        top.push(item.values[k]);
                    }
                    top.sort_unstable_by(|a, b| (b - 1.0).abs().total_cmp(&(a - 1.0).abs()));
                    top.truncate(self.depth);
                    tops[p].clone_from(&top);
                }
                tops
            })
            .collect()
    }

    fn best(&self) -> f64 {
        f64::from_bits(self.best.load(Ordering::Relaxed))
    }

    /// Whether the search was called off or a walk saw the deadline pass. Reads no clock.
    fn halted(&self) -> bool {
        self.progress.cancelled() || self.expired.load(Ordering::Relaxed)
    }

    /// Whether the search is over, by the clock.
    fn stopped(&self) -> bool {
        if self.halted() {
            return true;
        }
        let late = Instant::now() >= self.deadline;
        if late {
            self.expired.store(true, Ordering::Relaxed);
        }
        late
    }

    /// The same for the walk's inner loop, which reads the clock only now and then.
    fn stopped_at(&self, walk: &mut Walk) -> bool {
        walk.ticks += 1;
        if walk.ticks >= CLOCK_INTERVAL {
            walk.ticks = 0;
            return self.stopped();
        }
        self.halted()
    }

    /// Go through every set, spread over a few threads; the best few by the formula.
    fn search(&self) -> (Vec<(f64, Vec<usize>)>, bool) {
        // A worker takes a first pick and visits its whole subtree. Splitting at pairs
        // materialised O(n²) tasks even when the first bound ruled them all out.
        let n = self.items.len();
        let progress = self.progress;
        progress.done.store(0, Ordering::Relaxed);
        progress.total.store(n.max(1), Ordering::Relaxed);
        let next = std::sync::atomic::AtomicUsize::new(0);
        let kept: Mutex<Vec<(f64, Vec<usize>)>> = Mutex::new(Vec::new());
        let threads = threads().min(n);
        std::thread::scope(|scope| {
            for _ in 0..threads {
                let (next, kept) = (&next, &kept);
                scope.spawn(move || {
                    let mut chains = self.ambient.clone();
                    for chain in &mut chains {
                        chain.sort_by(|a, b| strength(*b).total_cmp(&strength(*a)));
                    }
                    let mut walk = Walk {
                        spots: vec![Vec::new(); chains.len()],
                        chains,
                        ..Walk::default()
                    };
                    loop {
                        let a = next.fetch_add(1, Ordering::Relaxed);
                        if a >= n || self.stopped() {
                            break;
                        }
                        if self.push(&mut walk, a) {
                            self.visit(&mut walk, a);
                            self.pop(&mut walk);
                        }
                        progress.done.fetch_add(1, Ordering::Relaxed);
                    }
                    if let Ok(mut kept) = kept.lock() {
                        kept.extend(walk.kept);
                    }
                });
            }
        });
        let mut kept = kept.into_inner().unwrap_or_default();
        kept.sort_by(|a, b| a.0.total_cmp(&b.0));
        let whole = !self.halted() && !self.crowded.load(Ordering::Relaxed);
        if whole {
            // Every set the engine could put first.
            let from = kept.partition_point(|k| k.0 < self.best() - self.near);
            let near = kept.split_off(from);
            if near.len() <= NEAR_KEPT {
                return (near, true);
            }
            kept = near;
        }
        let from = kept.len().saturating_sub(KEPT);
        (kept.split_off(from), false)
    }

    /// Add the candidate at `place` to the set; false, and nothing added, when the set would
    /// then cost or use too much.
    fn push(&self, walk: &mut Walk, place: usize) -> bool {
        let item = &self.items[place];
        if walk.price + item.price > self.budget
            || walk.cpu + item.cpu > self.cpu
            || walk.power + item.power > self.power
        {
            return false;
        }
        walk.picks.push(place);
        walk.price += item.price;
        walk.cpu += item.cpu;
        walk.power += item.power;
        for ((chain, spots), &v) in walk
            .chains
            .iter_mut()
            .zip(&mut walk.spots)
            .zip(&item.values)
        {
            let at = chain.partition_point(|&other| strength(other) >= strength(v));
            chain.insert(at, v);
            spots.push(at);
        }
        true
    }

    fn pop(&self, walk: &mut Walk) {
        if let Some(place) = walk.picks.pop() {
            let item = &self.items[place];
            walk.price -= item.price;
            walk.cpu -= item.cpu;
            walk.power -= item.power;
            for (chain, spots) in walk.chains.iter_mut().zip(&mut walk.spots) {
                if let Some(at) = spots.pop() {
                    chain.remove(at);
                }
            }
        }
    }

    /// The product of one term's chains for the walk's set with `more` bonuses, the strongest
    /// first, on top: `more` holds `each` for the first chain, then `each` for the next, and
    /// no more than `most` of a chain's are used.
    fn product_with(
        &self,
        walk: &Walk,
        term: usize,
        more: &[f64],
        each: usize,
        most: usize,
    ) -> f64 {
        let mut product = 1.0;
        for (k, (values, &power)) in walk.chains.iter().zip(&self.powers).enumerate() {
            if power == 0 || self.terms[k] != term {
                continue;
            }
            let extra = more.get(k * each..(k + 1) * each).unwrap_or(&[]);
            // Unused room in `more` is marked with 1, which is no bonus and sorts last.
            let used = extra
                .iter()
                .take(most)
                .take_while(|&&v| strength(v) > 0.0)
                .count();
            let chain = chain_sorted(&self.penalties, values, &extra[..used]);
            if power > 0 {
                product *= chain;
            } else {
                product /= chain;
            }
        }
        product
    }

    /// The damage past the base for the walk's set.
    fn damage_of(&self, walk: &Walk) -> f64 {
        self.scales
            .iter()
            .enumerate()
            .map(|(term, scale)| scale * self.product_with(walk, term, &[], 0, 0))
            .sum()
    }

    /// The most damage past the base the walk's set can come to with `each` more modules,
    /// given the strongest bonuses there are for each chain in `more`. Where a module's
    /// bonuses go into one term only, the slots are shared out among the terms, and each
    /// term gets the strongest bonuses for its share only: the best way of sharing them is
    /// the bound. Otherwise every term gets them all.
    fn bound(&self, walk: &mut Walk, more: &[f64], each: usize) -> f64 {
        if let [scale] = self.scales[..] {
            return scale * self.product_with(walk, 0, more, each, each);
        }
        if !self.apart {
            return self
                .scales
                .iter()
                .enumerate()
                .map(|(term, scale)| scale * self.product_with(walk, term, more, each, each))
                .sum();
        }
        // `shared[n]` is the most the terms so far come to with n of the slots.
        let mut shared = std::mem::take(&mut walk.shared);
        let mut sharing = std::mem::take(&mut walk.sharing);
        shared.clear();
        shared.resize(each + 1, f64::NEG_INFINITY);
        shared[0] = 0.0;
        for (term, scale) in self.scales.iter().enumerate() {
            sharing.clear();
            sharing.resize(each + 1, f64::NEG_INFINITY);
            for own in 0..=each {
                let part = scale * self.product_with(walk, term, more, each, own);
                for before in 0..=each - own {
                    let total = shared[before] + part;
                    if total > sharing[before + own] {
                        sharing[before + own] = total;
                    }
                }
            }
            std::mem::swap(&mut shared, &mut sharing);
        }
        let bound = shared.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        walk.shared = shared;
        walk.sharing = sharing;
        bound
    }

    /// Work out the set and keep it when it is the best so far or near it.
    fn score(&self, walk: &mut Walk) {
        let damage = self.damage_of(walk);
        if damage < self.best() - self.near {
            return;
        }
        self.best.fetch_max(damage.to_bits(), Ordering::Relaxed);
        walk.kept.push((damage, walk.picks.clone()));
        if walk.kept.len() > 2 * NEAR_KEPT {
            let least = self.best() - self.near;
            walk.kept.retain(|k| k.0 >= least);
            if walk.kept.len() > NEAR_KEPT {
                self.crowded.store(true, Ordering::Relaxed);
                walk.kept.sort_by(|a, b| a.0.total_cmp(&b.0));
                let from = walk.kept.len() - NEAR_KEPT;
                walk.kept.drain(..from);
            }
        }
    }

    /// Score the set and every set that grows out of it by candidates from `last` on, unless
    /// none of those can beat the best: not even with the strongest bonuses still to come in
    /// every chain at once, nor, on a budget, with the strongest the money left could buy.
    fn visit(&self, walk: &mut Walk, last: usize) {
        self.score(walk);
        let left = self.depth - walk.picks.len();
        if left == 0 || self.stopped_at(walk) {
            return;
        }
        let from = if self.items[last].unique {
            last + 1
        } else {
            last
        };
        let mut more = std::mem::take(&mut walk.scratch);
        more.clear();
        for tops in &self.tops {
            let top = &tops[from];
            more.extend((0..left).map(|i| top.get(i).copied().unwrap_or(1.0)));
        }
        let mut bound = self.bound(walk, &more, left);
        if bound >= self.best() - self.near && self.budget.is_finite() {
            more.clear();
            let money = self.budget - walk.price;
            for k in 0..self.tops.len() {
                self.affordable(walk, k, from, left, money, &mut more);
            }
            bound = self.bound(walk, &more, left);
        }
        walk.scratch = more;
        if bound < self.best() - self.near {
            return;
        }
        for place in from..self.items.len() {
            if self.halted() {
                break;
            }
            if self.push(walk, place) {
                self.visit(walk, place);
                self.pop(walk);
            }
        }
    }

    /// For chain `k`, the bonus no set that `money` buys can beat at each of `slots` ranks,
    /// from the candidates at `from` on, added to `out` with 1 where there is none. At rank n
    /// it is the first bonus down the chain by which n of the candidates seen cost no more
    /// than the money together: the best the money buys, then the best that two can both be,
    /// and so on.
    fn affordable(
        &self,
        walk: &mut Walk,
        k: usize,
        from: usize,
        slots: usize,
        money: f64,
        out: &mut Vec<f64>,
    ) {
        let cheapest = &mut walk.cheapest;
        cheapest.clear();
        let mut found = 0;
        for &place in &self.by_strength[k] {
            let item = &self.items[place];
            if place < from || item.price > money {
                continue;
            }
            let copies = if item.unique { 1 } else { slots };
            for _ in 0..copies {
                let at = cheapest.partition_point(|&p| p <= item.price);
                if at >= slots {
                    break;
                }
                cheapest.insert(at, item.price);
                cheapest.truncate(slots);
            }
            while found < slots
                && cheapest.len() > found
                && cheapest[..=found].iter().sum::<f64>() <= money
            {
                out.push(item.values[k]);
                found += 1;
            }
            if found == slots {
                break;
            }
        }
        out.extend(std::iter::repeat_n(1.0, slots - found));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_formula_deadline_preserves_time_for_verification() {
        let start = Instant::now();
        assert_eq!(deadline(start, None), start + FORMULA_TIME);
        assert_eq!(
            deadline(start, Some(start + Duration::from_secs(20))),
            start + FORMULA_TIME
        );
        assert_eq!(
            deadline(start, Some(start + Duration::from_secs(1))),
            start + Duration::from_millis(500)
        );
        assert_eq!(deadline(start, Some(start)), start);
    }

    #[test]
    fn a_chain_penalises_all_but_the_strongest_bonus() {
        assert!((chain(&[1.1]) - 1.1).abs() < 1e-12);
        // The stronger bonus in full whichever comes first, the weaker at 86.9%.
        let two = 1.2 * (1.0 + 0.1 * penalty(1));
        assert!((chain(&[1.1, 1.2]) - two).abs() < 1e-12);
        assert!((chain(&[1.2, 1.1]) - two).abs() < 1e-12);
        assert!((penalty(1) - 0.869_119_980_800_397_4).abs() < 1e-12);
        // Bonuses that shorten a cycle, the same way.
        let fast = 0.85 * (1.0 - 0.1 * penalty(1));
        assert!((chain(&[0.9, 0.85]) - fast).abs() < 1e-12);
        assert!((chain(&[]) - 1.0).abs() < 1e-12);
    }

    /// A change in a stacking chain to an item's attribute, through `source` of the
    /// candidate asked about, or by something else on the fit without one.
    fn change(
        item: u32,
        attr: i32,
        scaling: Scaling,
        strength: f64,
        source: Option<i32>,
    ) -> Modification {
        Modification {
            item: ItemKey::numbered(item),
            attr: AttrKey::Game(attr),
            scaling: Some(scaling),
            strength,
            stacked: true,
            weakened: false,
            sources: source.map(|a| Some(AttrKey::Game(a))).into_iter().collect(),
        }
    }

    fn candidate(candidate: usize, family: usize, values: &[f64]) -> Item {
        Item {
            candidate,
            family,
            values: values.to_vec(),
            price: 0.0,
            cpu: 0.0,
            power: 0.0,
            unique: true,
        }
    }

    /// Damage, cycle time and the drone bonus as the game numbers them.
    const DAMAGE: i32 = 64;
    const SPEED: i32 = 204;
    const CYCLE: i32 = 51;
    const DRONES: i32 = attr::DRONE_DAMAGE_BONUS;

    /// Two weapon upgrades for the gun, item 1, and an amplifier for the drones, items 2 and
    /// 3, with one upgrade fitted already: what the engine reports of each, and the changes in
    /// stacking chains without them.
    fn reported() -> (Vec<Item>, Vec<Vec<Modification>>, Vec<Modification>) {
        let items = vec![
            candidate(0, 0, &[1.1, 0.9, 1.0]),
            candidate(1, 0, &[1.12, 0.92, 1.0]),
            candidate(2, 1, &[1.0, 1.0, 1.2]),
        ];
        let reports = vec![
            vec![
                change(1, DAMAGE, Scaling::Multiply, 1.1, Some(DAMAGE)),
                change(1, CYCLE, Scaling::Multiply, 0.9, Some(SPEED)),
            ],
            vec![
                change(1, DAMAGE, Scaling::Multiply, 1.12, Some(DAMAGE)),
                change(1, CYCLE, Scaling::Multiply, 0.92, Some(SPEED)),
            ],
            vec![
                change(2, DAMAGE, Scaling::Percent, 20.0, Some(DRONES)),
                change(3, DAMAGE, Scaling::Percent, 20.0, Some(DRONES)),
            ],
        ];
        let stacked = vec![
            change(1, DAMAGE, Scaling::Multiply, 1.05, None),
            change(1, CYCLE, Scaling::Multiply, 0.95, None),
            // A chain no candidate is in.
            change(9, 20, Scaling::Percent, -30.0, None),
        ];
        (items, reports, stacked)
    }

    /// Whether the report bears out a formula with the gun's two chains and the drones'.
    fn holds(
        powers: &[i32],
        (items, reports, stacked): &(Vec<Item>, Vec<Vec<Modification>>, Vec<Modification>),
    ) -> bool {
        let claims = Claims {
            chains: &[(Some(0), DAMAGE), (Some(0), SPEED), (None, DRONES)],
            powers,
            ambient: &[vec![1.05], vec![0.95], vec![]],
        };
        borne_out(&claims, items, reports, stacked)
    }

    #[test]
    fn the_engine_bears_out_chains_it_reports_alike() {
        assert!(holds(&[1, -1, 1], &reported()));
    }

    /// A change to the reports of the candidates and to the chains without them.
    type Spoil = dyn Fn(&mut Vec<Vec<Modification>>, &mut Vec<Modification>);

    #[test]
    fn a_report_that_is_not_the_formula_proves_nothing() {
        let powers = [1, -1, 1];
        let broken = |spoil: &Spoil| {
            let mut all = reported();
            spoil(&mut all.1, &mut all.2);
            holds(&powers, &all)
        };
        // One upgrade acts on something the other does not.
        assert!(!broken(
            &|reports, _| reports[1][0].item = ItemKey::numbered(7)
        ));
        assert!(!broken(&|reports, _| {
            reports[1].push(change(7, DAMAGE, Scaling::Multiply, 1.12, Some(DAMAGE)));
        }));
        // The engine has another strength than the candidate's attribute.
        assert!(!broken(&|reports, _| reports[1][0].strength = 1.13));
        // Outside the stacking chain, weakened, or not by scaling.
        assert!(!broken(&|reports, _| reports[0][0].stacked = false));
        assert!(!broken(&|reports, _| reports[0][0].weakened = true));
        assert!(!broken(&|reports, _| reports[0][0].scaling = None));
        // A bonus the engine does nothing with.
        assert!(!broken(&|reports, _| {
            reports[0].remove(1);
        }));
        // A change through an attribute the formula has no chain for, or through none.
        assert!(!broken(&|reports, _| {
            reports[0].push(change(1, 30, Scaling::Multiply, 1.5, Some(999)));
        }));
        assert!(!broken(&|reports, _| reports[0][0].sources = vec![None]));
        // The amplifier's chain reaches the gun's damage, which the upgrades' chain is on.
        assert!(!broken(&|reports, _| {
            reports[2].push(change(1, DAMAGE, Scaling::Percent, 20.0, Some(DRONES)));
        }));
        // Something else in a chain that the formula does not have there, or the reverse.
        assert!(!broken(&|_, stacked| {
            stacked.push(change(2, DAMAGE, Scaling::Percent, 10.0, None));
        }));
        assert!(!broken(&|_, stacked| {
            stacked.remove(0);
        }));
        assert!(!broken(&|_, stacked| stacked[0].strength = 1.06));
    }

    #[test]
    fn a_chain_the_samples_rule_out_needs_no_bearing_out() {
        // The cycle time does not move the damage here: whatever the engine does with that
        // bonus is beside the point, and so is what else is in its chain.
        let mut all = reported();
        all.1[0][1].strength = 0.5;
        all.1[1].remove(1);
        all.2.remove(1);
        assert!(holds(&[1, 0, 1], &all));
        assert!(!holds(&[1, -1, 1], &all));
    }

    #[test]
    fn least_squares_find_a_base_and_a_scale_for_each_column() {
        // 100 + 2000 * x + 300 * y, as the guns and the drones of a fit would come out.
        let xs: Vec<Vec<f64>> = (0..12)
            .map(|i| vec![1.0 + f64::from(i % 4) * 0.21, 1.0 + f64::from(i % 3) * 0.17])
            .collect();
        let ys: Vec<f64> = xs
            .iter()
            .map(|x| 100.0 + 2000.0 * x[0] + 300.0 * x[1])
            .collect();
        let (base, scales) = least_squares(&xs, &ys).unwrap();
        assert!((base - 100.0).abs() < 1e-9);
        assert!((scales[0] - 2000.0).abs() < 1e-9);
        assert!((scales[1] - 300.0).abs() < 1e-9);
        // Two columns that move together settle nothing.
        let same: Vec<Vec<f64>> = xs.iter().map(|x| vec![x[0], x[0]]).collect();
        assert_eq!(least_squares(&same, &ys), None);
        // Nor does a column that does not move.
        let still: Vec<Vec<f64>> = xs.iter().map(|_| vec![1.5]).collect();
        assert_eq!(least_squares(&still, &ys), None);
    }

    #[test]
    fn values_read_as_multipliers() {
        assert!((multiplier(1.1) - 1.1).abs() < 1e-12);
        assert!((multiplier(0.9) - 0.9).abs() < 1e-12);
        assert!((multiplier(20.0) - 1.2).abs() < 1e-12);
    }
}
