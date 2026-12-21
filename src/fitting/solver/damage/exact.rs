//! The proof that the best set is the best. The staged search grows only the most promising
//! sets, so it can miss one; this goes through every set there is, and each is either scored
//! or ruled out by a bound the engine works out, so nothing better is left unseen.
//!
//! Fix the rigs first. For each family and damage attribute, bound each remaining rank
//! independently by the best bonus the budget could buy. Combine those bonuses on one
//! hypothetical roll where possible. Otherwise fit the individual sources together, even
//! past the slot limit. This uses the monotonicity of damage modules: improving a bonus
//! or adding another never decreases damage. A bound for a suffix rules out every choice
//! of the next module in that suffix, not just one subtree.
//!
//! A fit with guns and drones has two families after the same slots. Fitting the best of
//! both at once bounds too loosely to rule much out, so when that bound holds, each way of
//! sharing the slots out among the families is bounded on its own: a set takes some slots
//! from each, and is no better than the best ranks of each family for its share.
//!
//! Most abyssal modules cannot be in the best set: one that others beat in everything that
//! counts is never needed. What counts is damage, price (also to break ties), and CPU and
//! powergrid when the fit is short of them. So the proof first
//! leaves CPU and powergrid out, which leaves few modules to go through; when no set that is
//! over on them beats the best one that fits, they did not matter and the proof stands. Only
//! otherwise does it go again with them counted.

use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use super::{
    Candidate, Numbers, Outcome, Problem, SLOT, State, evaluate, replacements, rig_sets, threads,
};
use crate::fitting::{
    data::{TypeId, attr},
    engine::{DamageBench, Resource},
    fit::Module,
    solver::Progress,
};

/// Sets and bounds the engine works out before the proof is given up, which leaves the best
/// set found unproven.
const MAX_PROBES: usize = 3_000_000;

/// Ways of sharing the slots out among the families a bound goes through at most. A hull
/// with weapons and drones has two families and so one way more than it has slots; past this
/// the bound that fits every family at once has to do.
const MAX_SPLITS: usize = 64;

/// Keep borderline branches when engine rounding or subtraction of spent ISK could
/// otherwise underestimate what remains possible.
const ROUNDING: f64 = 1e-9;

/// The candidate indices of one family in descending order for each damage attribute.
struct Family {
    chains: Vec<(i32, Vec<usize>)>,
}

/// Damage modules do not change the CPU or powergrid costs of other items. Use each
/// module's measured cost on this fit and the engine's *current* usage (including rig
/// drawbacks) to rule out unaffordable additions before probing them.
#[derive(Clone, Copy)]
struct Room {
    isk: f64,
    cpu: Resource,
    power: Resource,
}

impl Room {
    fn allows(&self, candidate: &Candidate) -> bool {
        let fits = |mut resource: Resource, cost: f64| {
            resource.used += cost - ROUNDING * resource.used.abs();
            !resource.is_over()
        };
        candidate.price.unwrap_or(0.0) <= self.isk
            && fits(self.cpu, candidate.cpu)
            && fits(self.power, candidate.power)
    }
}

struct Proof<'a> {
    problem: &'a Problem,
    /// Whether CPU and powergrid count; see the module's notes.
    fitting: bool,
    depth: usize,
    /// Candidate indices, the strongest alone first.
    order: Vec<usize>,
    /// Where each candidate is in `order`.
    place: Vec<usize>,
    /// Preferred unique modules for each candidate, if it survived dominance filtering.
    better: Vec<Option<Vec<usize>>>,
    /// For each attribute of each kind that moves the damage: its candidates, the best in that
    /// attribute first.
    families: Vec<Family>,
    /// Candidates of kinds whose attributes are not known, which a bound takes whole.
    loose: Vec<usize>,
    /// Where modules past the slots go on the bench.
    spare: usize,
    best: Mutex<Option<Outcome>>,
    probes: AtomicUsize,
    gave_up: AtomicBool,
    /// With CPU and powergrid left out: a set that is over on them beat the best that fits,
    /// so they do matter and this pass proves nothing.
    blocked: AtomicBool,
    progress: &'a Progress,
}

fn is_fitting(attribute: i32) -> bool {
    attribute == attr::CPU || attribute == attr::POWER
}

/// A set better than `incumbent` when there is one, and whether the best is proven: false when
/// the proof was called off or ran past [`MAX_PROBES`].
pub(super) fn prove(
    bench: &DamageBench,
    problem: &Problem,
    progress: &Progress,
    incumbent: Option<&Outcome>,
) -> (Option<Outcome>, bool) {
    let mut better = None;
    for fitting in [false, true] {
        let start = better.as_ref().or(incumbent);
        let proof = Proof::new(problem, progress, start, fitting);
        proof.run(bench);
        let stopped = proof.gave_up.load(Ordering::Relaxed) || progress.stopped();
        let blocked = proof.blocked.load(Ordering::Relaxed);
        if let Some(found) = proof.best.into_inner().expect("damage proof")
            && start.is_none_or(|old| found.best_first(old).is_lt())
        {
            better = Some(found);
        }
        if stopped {
            return (better, false);
        }
        if !blocked {
            break;
        }
    }
    (better, true)
}

impl<'a> Proof<'a> {
    /// Without `fitting`, CPU and powergrid neither count against a module nor rule a set out.
    fn new(
        problem: &'a Problem,
        progress: &'a Progress,
        incumbent: Option<&Outcome>,
        fitting: bool,
    ) -> Self {
        let candidates = &problem.candidates;
        let depth = problem.module_depth();
        let better = replacements(candidates, depth, fitting);
        let mut order: Vec<usize> = (0..candidates.len())
            .filter(|&c| better[c].is_some())
            .collect();
        order.sort_by(|&a, &b| candidates[b].alone.total_cmp(&candidates[a].alone));
        let mut place = vec![usize::MAX; candidates.len()];
        for (at, &c) in order.iter().enumerate() {
            place[c] = at;
        }
        let mut families: Vec<TypeId> = order.iter().map(|&c| candidates[c].family).collect();
        families.sort_unstable();
        families.dedup();
        let mut groups = Vec::new();
        let mut loose = Vec::new();
        for family in families {
            let members: Vec<usize> = order
                .iter()
                .copied()
                .filter(|&c| candidates[c].family == family)
                .collect();
            let attrs: Vec<i32> = candidates[members[0]]
                .merits
                .iter()
                .map(|&(a, _)| a)
                .filter(|&a| !is_fitting(a))
                .collect();
            if attrs.is_empty() {
                loose.extend(members);
                continue;
            }
            let mut chains = Vec::new();
            for a in attrs {
                let merit = |c: usize| {
                    candidates[c]
                        .merits
                        .iter()
                        .find(|m| m.0 == a)
                        .map_or(f64::NEG_INFINITY, |m| m.1)
                };
                let mut chain = members.clone();
                chain.sort_by(|&x, &y| merit(y).total_cmp(&merit(x)));
                chains.push((a, chain));
            }
            groups.push(Family { chains });
        }
        Self {
            problem,
            fitting,
            depth,
            order,
            place,
            better,
            families: groups,
            loose,
            spare: problem
                .fit
                .rack(SLOT)
                .len()
                .max(problem.positions.iter().max().map_or(0, |&p| p + 1)),
            best: Mutex::new(incumbent.cloned()),
            probes: AtomicUsize::new(0),
            gave_up: AtomicBool::new(false),
            blocked: AtomicBool::new(false),
            progress,
        }
    }

    /// One task covers a fixed rig set and a first pick. No pair list is built.
    fn run(&self, bench: &DamageBench) {
        let mut roots = Vec::new();
        let mut probe = bench.clone();
        for rigs in rig_sets(self.problem) {
            if self.stopped() {
                return;
            }
            let state = State {
                picks: Vec::new(),
                rigs,
            };
            let room = if state.rigs.is_empty() {
                self.room(0.0, Numbers::of(&probe.probe(&[], &[])))
            } else if let Some(room) = self.score(&mut probe, &state) {
                room
            } else {
                continue;
            };
            if self.depth > 0 && self.can_improve(&mut probe, &state, 0, room) {
                roots.push((state, room));
            }
        }
        if roots.is_empty() || self.order.is_empty() {
            return;
        }
        let workers = threads().min(self.order.len());
        let choices = self.order.len();
        let total = roots.len() * choices;
        self.progress.done.store(0, Ordering::Relaxed);
        self.progress.total.store(total, Ordering::Relaxed);
        let next = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                let mut bench = bench.clone();
                let (roots, next) = (&roots, &next);
                scope.spawn(move || {
                    while !self.stopped() {
                        let task = next.fetch_add(1, Ordering::Relaxed);
                        if task >= total {
                            break;
                        }
                        let (root, room) = &roots[task / choices];
                        let from = task % choices;
                        // Workers claim first picks in order. At powers of two test
                        // the whole remaining suffix for this rig set. A failed bound
                        // lets every worker jump to the next rig set. Already claimed
                        // work may finish, and a late worker must never rewind next.
                        if from.is_power_of_two()
                            && !self.can_improve(&mut bench, root, from, *room)
                        {
                            let end = task - from + choices;
                            let old = next.fetch_max(end, Ordering::Relaxed);
                            self.progress
                                .done
                                .fetch_add(end.saturating_sub(old), Ordering::Relaxed);
                        } else {
                            self.extend(&mut bench, &mut root.clone(), *room, from..from + 1);
                        }
                        self.progress.done.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
        });
    }

    fn stopped(&self) -> bool {
        self.gave_up.load(Ordering::Relaxed)
            || self.blocked.load(Ordering::Relaxed)
            || self.progress.stopped()
    }

    /// Count one use of the engine, giving up past the limit.
    fn probed(&self) {
        if self.probes.fetch_add(1, Ordering::Relaxed) >= MAX_PROBES {
            self.gave_up.store(true, Ordering::Relaxed);
        }
    }

    fn room(&self, spent: f64, numbers: Numbers) -> Room {
        let limit = |r| if self.fitting { r } else { Resource::default() };
        Room {
            isk: self
                .problem
                .max_total
                .map_or(f64::INFINITY, |max| max - spent + ROUNDING * max.abs()),
            cpu: limit(numbers.cpu),
            power: limit(numbers.powergrid),
        }
    }

    /// Score even partial sets: the slots left may be unaffordable. Failure rules out
    /// descendants since adding a damage module cannot lower costs.
    fn score(&self, bench: &mut DamageBench, state: &State) -> Option<Room> {
        self.probed();
        let outcome = evaluate(bench, self.problem, state, !self.fitting).ok()?;
        let room = self.room(outcome.price, outcome.numbers);
        let mut best = self.best.lock().expect("damage proof");
        if best.as_ref().is_none_or(|b| outcome.best_first(b).is_lt()) {
            if outcome.numbers.cpu.is_over() || outcome.numbers.powergrid.is_over() {
                self.blocked.store(true, Ordering::Relaxed);
            } else {
                *best = Some(outcome);
            }
        }
        Some(room)
    }

    /// If a preferred substitute was passed over, replacing c by it yields a set at
    /// least as good. That branch is considered separately. This rule also tightens
    /// the bound by excluding substitutes that can no longer be picked.
    fn available(&self, state: &State, c: usize, from: usize) -> bool {
        self.place[c] >= from
            && self.better[c].as_ref().is_some_and(|better| {
                better
                    .iter()
                    .all(|&b| self.place[b] >= from || state.picks.contains(&b))
            })
    }

    fn extend(
        &self,
        bench: &mut DamageBench,
        state: &mut State,
        room: Room,
        range: std::ops::Range<usize>,
    ) {
        let left = self.depth - state.picks.len();
        let mut offset = 0usize;
        for p in range {
            if self.stopped() {
                break;
            }
            let c = self.order[p];
            if !room.allows(&self.problem.candidates[c]) || !self.available(state, c, p) {
                continue;
            }
            // Recheck the whole remaining suffix at exponentially spaced positions.
            // Strong candidates come first, so later suffixes often fail the bound.
            // The common root bound was checked once before dispatching first picks.
            if !state.picks.is_empty()
                && (offset == 0 || offset.is_power_of_two())
                && !self.can_improve(bench, state, p, room)
            {
                break;
            }
            offset += 1;
            state.picks.push(c);
            if let Some(remaining) = self.score(bench, state)
                && left > 1
            {
                // Market types repeat. Each abyssal item can occur only once.
                let from = p + usize::from(self.problem.candidates[c].offer.is_some());
                self.extend(bench, state, remaining, from..self.order.len());
            }
            state.picks.pop();
        }
    }

    fn can_improve(&self, bench: &mut DamageBench, state: &State, from: usize, room: Room) -> bool {
        let slots = self.depth - state.picks.len();
        let problem = self.problem;
        let candidates = &problem.candidates;
        let copies = |c: usize| {
            if !room.allows(&candidates[c]) || !self.available(state, c, from) {
                0
            } else if candidates[c].offer.is_none() {
                slots
            } else {
                1
            }
        };
        // For each family, what goes on the bench at each rank: one optimistic module, or
        // the sources themselves where their rolls cannot be combined.
        let mut ranked: Vec<Vec<Vec<Module>>> = Vec::new();
        for family in &self.families {
            let tops: Vec<_> = family
                .chains
                .iter()
                .map(|(_, chain)| {
                    let items = chain.iter().map(|&c| Item {
                        candidate: c,
                        price: candidates[c].price.unwrap_or(0.0),
                        copies: copies(c),
                    });
                    ranks(items, slots, room.isk)
                })
                .collect();
            let mut by_rank = Vec::new();
            for rank in 0..slots {
                let sources: Vec<_> = family
                    .chains
                    .iter()
                    .zip(&tops)
                    .filter_map(|((a, _), top)| top.get(rank).map(|&c| (*a, c)))
                    .collect();
                if sources.is_empty() {
                    break;
                }
                by_rank.push(match combined(candidates, &sources) {
                    Some(module) => vec![module],
                    None => sources
                        .iter()
                        .map(|&(_, c)| candidates[c].module.clone())
                        .collect(),
                });
            }
            if !by_rank.is_empty() {
                ranked.push(by_rank);
            }
        }
        let mut loose = Vec::new();
        for &c in &self.loose {
            loose.extend(std::iter::repeat_n(candidates[c].module.clone(), copies(c)));
        }
        let rigs: Vec<_> = state
            .rigs
            .iter()
            .map(|&r| problem.rigs[r].type_id)
            .collect();
        // Whether the picks with `taken[f]` ranks of each family could still beat the best.
        let mut beats = |taken: &[usize]| {
            self.probed();
            let extra = ranked
                .iter()
                .zip(taken)
                .flat_map(|(by_rank, &n)| by_rank[..n].iter().flatten())
                .chain(&loose);
            let placed: Vec<_> = state
                .picks
                .iter()
                .zip(&problem.positions)
                .map(|(&c, &at)| (SLOT, at, &candidates[c].module))
                .chain(extra.enumerate().map(|(i, m)| (SLOT, self.spare + i, m)))
                .collect();
            let bound = Numbers::of(&bench.probe(&placed, &rigs)).value(problem.goal);
            self.best
                .lock()
                .expect("damage proof")
                .as_ref()
                .is_none_or(|b| bound + ROUNDING * b.score.abs() >= b.score)
        };
        // Every family at every rank at once, past the slot limit: the cheapest bound, and
        // the only one a single family needs.
        let all: Vec<usize> = ranked.iter().map(Vec::len).collect();
        if !beats(&all) {
            return false;
        }
        if ranked.len() < 2 || !loose.is_empty() {
            return true;
        }
        // Several families share the slots. A set takes some of them from each, so it is
        // bounded by the best ranks of each family for its share; when no way of sharing
        // the slots out can win, none of the sets can.
        let total = slots.min(all.iter().sum());
        let mut splits = Vec::new();
        shares(&all, total, &mut Vec::new(), &mut splits);
        if splits.len() > MAX_SPLITS {
            return true;
        }
        splits.iter().any(|taken| beats(taken))
    }
}

/// Every way to share `left` slots out among families that have `most[f]` ranks each.
fn shares(most: &[usize], left: usize, taken: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
    let Some((&first, rest)) = most.split_first() else {
        if left == 0 {
            out.push(taken.clone());
        }
        return;
    };
    let later: usize = rest.iter().sum();
    for n in left.saturating_sub(later)..=first.min(left) {
        taken.push(n);
        shares(rest, left - n, taken, out);
        taken.pop();
    }
}

/// A single optimistic module is much tighter than stacking every attribute's winner.
/// Only transfer rolls between identical bases and mutaplasmids, so the engine cannot
/// clamp a transferred value to a narrower range. Never fit this module as an answer.
fn combined(candidates: &[Candidate], sources: &[(i32, usize)]) -> Option<Module> {
    let &(_, first) = sources.first()?;
    let mut module = candidates[first].module.clone();
    for &(attr, c) in sources {
        if c != first {
            let target = module.mutation.as_mut()?;
            let source = candidates[c].module.mutation.as_ref()?;
            if (source.base, source.mutaplasmid) != (target.base, target.mutaplasmid) {
                return None;
            }
            target.attrs.insert(attr, *source.attrs.get(&attr)?);
        }
    }
    Some(module)
}

/// A candidate in one attribute's chain.
struct Item {
    candidate: usize,
    price: f64,
    /// How many of it a set can still take; none leaves it out.
    copies: usize,
}

/// For an attribute's candidates, the best in it first: the candidate at each of `slots`
/// ranks that no set within `budget` can beat at that rank. The best module the budget buys
/// comes first, then the best that two can both be for the budget, and so on: at rank n it is
/// the first candidate down the chain by which n of those seen cost no more than the budget
/// together.
fn ranks(items: impl Iterator<Item = Item>, slots: usize, budget: f64) -> Vec<usize> {
    let mut found = Vec::with_capacity(slots);
    // The cheapest seen so far, cheapest first, as many as there are slots.
    let mut cheapest: Vec<f64> = Vec::with_capacity(slots + 1);
    for item in items {
        for _ in 0..item.copies.min(slots) {
            let at = cheapest.partition_point(|&p| p <= item.price);
            if at >= slots {
                break;
            }
            cheapest.insert(at, item.price);
            cheapest.truncate(slots);
        }
        while found.len() < slots
            && cheapest.len() > found.len()
            && cheapest[..=found.len()].iter().sum::<f64>() <= budget
        {
            found.push(item.candidate);
        }
        if found.len() == slots {
            break;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(candidate: usize, price: f64, copies: usize) -> Item {
        Item {
            candidate,
            price,
            copies,
        }
    }

    #[test]
    fn shares_give_every_slot_to_a_family() {
        let split = |most: &[usize], slots| {
            let mut out = Vec::new();
            shares(most, slots, &mut Vec::new(), &mut out);
            out
        };
        // Two families with ranks to spare: one way more than there are slots.
        assert_eq!(
            split(&[3, 3], 3),
            vec![vec![0, 3], vec![1, 2], vec![2, 1], vec![3, 0]]
        );
        // A family short of ranks takes no more than it has.
        assert_eq!(split(&[1, 3], 3), vec![vec![0, 3], vec![1, 2]]);
        assert_eq!(split(&[2, 1], 3), vec![vec![2, 1]]);
        assert_eq!(
            split(&[1, 1, 2], 2),
            vec![vec![0, 0, 2], vec![0, 1, 1], vec![1, 0, 1], vec![1, 1, 0]]
        );
        assert_eq!(split(&[4], 2), vec![vec![2]]);
    }

    #[test]
    fn ranks_take_the_best_the_budget_buys() {
        // Best first: an abyssal at 900, one at 400, the market module at 10 as often as
        // wanted, and a weaker abyssal at 5.
        let chain = || {
            [
                item(0, 900.0, 1),
                item(1, 400.0, 1),
                item(2, 10.0, 3),
                item(3, 5.0, 1),
            ]
            .into_iter()
        };
        // No budget: down the chain, the market module as often as it takes.
        assert_eq!(ranks(chain(), 3, f64::INFINITY), [0, 1, 2]);
        assert_eq!(ranks(chain(), 4, f64::INFINITY), [0, 1, 2, 2]);
        // 1000 buys the best alone, but not the two best together at 1300, so the second rank
        // is the market module.
        assert_eq!(ranks(chain(), 3, 1000.0), [0, 2, 2]);
        assert_eq!(ranks(chain(), 3, 1300.0), [0, 1, 2]);
        // 500 does not buy the best.
        assert_eq!(ranks(chain(), 3, 500.0), [1, 2, 2]);
        // What a set already has is left out.
        let used = [item(0, 900.0, 0), item(1, 400.0, 1), item(2, 10.0, 0)];
        assert_eq!(ranks(used.into_iter(), 2, f64::INFINITY), [1]);
        assert_eq!(ranks(chain(), 2, 1.0), Vec::<usize>::new());
    }
}
