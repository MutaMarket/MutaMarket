//! The solver: works one concern of a fit and leaves the rest of it
//! alone. There is one section so far, [`damage`], which fills the low
//! slots and the rig slots with the damage modules that give the most.
//!
//! A section turns its choices into a [`Change`]: modules it takes off
//! and modules it puts on, by rack position.
//!
//! Items are found by their T1 name and tried through their variations,
//! so a new meta item or a renamed faction one is picked up without a
//! list of type ids.

pub mod damage;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use super::data::{Catalog, ItemType, Slot, TypeId, attr};
use super::engine::Engine;
use super::fit::{Fit, Module};

pub use super::engine::{Limit, Limits};

/// Meta groups, as the market's buttons name them.
mod meta {
    pub const TECH1: i32 = 1;
    pub const TECH2: i32 = 2;
    pub const STORYLINE: i32 = 3;
    pub const FACTION: i32 = 4;
    pub const OFFICER: i32 = 5;
    pub const DEADSPACE: i32 = 6;
}

/// What the market asks for a type, in ISK, by type id.
pub type Prices = HashMap<TypeId, f64>;

/// How big a hull is, read from its rig size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HullSize {
    Small,
    Medium,
    Large,
    Capital,
}

impl HullSize {
    fn from_rig_size(size: f64) -> Self {
        match size.round() as i32 {
            ..=1 => Self::Small,
            2 => Self::Medium,
            3 => Self::Large,
            _ => Self::Capital,
        }
    }

    /// The word a rig's name starts with.
    pub fn label(self) -> &'static str {
        match self {
            Self::Small => "Small",
            Self::Medium => "Medium",
            Self::Large => "Large",
            Self::Capital => "Capital",
        }
    }
}

/// What a search may spend, in whole ISK; None is no limit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Budget {
    /// The most any one module or rig may cost.
    pub each: Option<u64>,
    /// The most everything the search adds may cost.
    pub total: Option<u64>,
}

impl Budget {
    fn is_set(self) -> bool {
        self.each.is_some() || self.total.is_some()
    }

    /// Whether an item at this price may go in: within the per-module
    /// budget, and priced at all when there is a budget, since what the
    /// market has no price for could cost anything.
    pub fn allows(self, price: Option<f64>) -> bool {
        match price {
            Some(price) => self.each.is_none_or(|max| price <= max as f64),
            None => !self.is_set(),
        }
    }
}

/// A group of variations a search can try.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SearchGroup {
    T1,
    /// Meta and compact variations of the T1 item.
    Meta,
    T2,
    Faction,
    Storyline,
    Deadspace,
    Officer,
    /// T2 rigs; T1 rigs are always tried.
    T2Rigs,
}

impl SearchGroup {
    pub const ALL: [Self; 8] = [
        Self::T1,
        Self::Meta,
        Self::T2,
        Self::Faction,
        Self::Storyline,
        Self::Deadspace,
        Self::Officer,
        Self::T2Rigs,
    ];

    /// The game's meta group for module groups; None for T1, Meta and
    /// rigs, which are found by other means.
    fn meta_group(self) -> Option<i32> {
        match self {
            Self::T2 => Some(meta::TECH2),
            Self::Faction => Some(meta::FACTION),
            Self::Storyline => Some(meta::STORYLINE),
            Self::Deadspace => Some(meta::DEADSPACE),
            Self::Officer => Some(meta::OFFICER),
            Self::T1 | Self::Meta | Self::T2Rigs => None,
        }
    }

    /// Whether the group holds this variation.
    fn covers(self, t: &ItemType) -> bool {
        match self {
            Self::T1 => t.variation_parent.is_none(),
            Self::Meta => t.meta_group == Some(meta::TECH1) && t.variation_parent.is_some(),
            Self::T2Rigs => false,
            _ => t.meta_group.is_some() && t.meta_group == self.meta_group(),
        }
    }
}

/// Which groups of variations a search tries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchTiers(u16);

impl Default for SearchTiers {
    /// Every kind: the most damage is asked for, and the budget is what
    /// holds it back.
    fn default() -> Self {
        Self::everything()
    }
}

impl SearchTiers {
    pub fn of(groups: &[SearchGroup]) -> Self {
        let mut tiers = Self(0);
        for &g in groups {
            tiers.0 |= Self::bit(g);
        }
        tiers
    }

    fn bit(group: SearchGroup) -> u16 {
        1 << SearchGroup::ALL
            .iter()
            .position(|&g| g == group)
            .unwrap_or(0)
    }

    pub fn has(self, group: SearchGroup) -> bool {
        self.0 & Self::bit(group) != 0
    }

    /// Every group, for searches that should leave nothing out.
    pub fn everything() -> Self {
        Self::of(&SearchGroup::ALL)
    }
}

/// What the hull offers, read from the engine.
#[derive(Debug, Clone)]
pub struct Facts {
    pub ship: TypeId,
    pub size: HullSize,
    /// Slots in each rack, high, mid, low and rig.
    totals: HashMap<Slot, usize>,
}

impl Facts {
    /// None without a ship.
    pub fn gather(engine: &Engine, catalog: &Catalog, fit: &Fit) -> Option<Self> {
        let ship = fit.ship?;
        // The bare hull: slots without what is fitted now. Subsystems
        // stay, a strategic cruiser's racks come from them.
        let hull = Fit {
            ship: Some(ship),
            subsystems: fit.subsystems.clone(),
            ..Fit::default()
        };
        let stats = engine.stats(&hull);
        let size = catalog
            .attr(ship, attr::RIG_SIZE)
            .map_or(HullSize::Medium, HullSize::from_rig_size);
        let totals = [
            (Slot::High, stats.high),
            (Slot::Mid, stats.mid),
            (Slot::Low, stats.low),
            (Slot::Rig, stats.rig),
        ]
        .into_iter()
        .map(|(slot, slots)| (slot, slots.total.unwrap_or(0) as usize))
        .collect();
        Some(Self { ship, size, totals })
    }

    pub fn total(&self, slot: Slot) -> usize {
        self.totals.get(&slot).copied().unwrap_or(0)
    }
}

/// How many of the strongest variations of each faction, deadspace or
/// officer group a search tries per module.
const STRONGEST_PER_GROUP: usize = 3;

/// A module going on at a rack position.
pub type Placement = (Slot, usize, Module);

/// What a section does to the fit: the positions it empties, then the
/// modules it puts on.
#[derive(Debug, Clone, Default)]
pub struct Change {
    pub removed: Vec<(Slot, usize)>,
    pub placements: Vec<Placement>,
}

/// What the sections work with: the item data and the hull's facts.
pub struct Setup<'a> {
    catalog: &'a Catalog,
    pub facts: &'a Facts,
}

impl<'a> Setup<'a> {
    pub fn new(catalog: &'a Catalog, facts: &'a Facts) -> Self {
        Self { catalog, facts }
    }

    /// A published T1 item by name.
    fn base(&self, name: &str) -> Option<TypeId> {
        self.catalog
            .find(name)
            .filter(|t| t.published && t.market_group.is_some())
            .map(|t| t.id)
    }

    /// Published market variations of `base`, itself included.
    fn variations(&self, base: TypeId) -> Vec<&'a ItemType> {
        self.catalog
            .variations_of(base)
            .iter()
            .filter_map(|&v| self.catalog.get(v))
            .filter(|t| t.published && t.market_group.is_some())
            .collect()
    }

    /// The usual variation of `base`: its first T2, else its best meta
    /// one, else itself.
    fn usual(&self, base: TypeId) -> TypeId {
        let variations = self.variations(base);
        let t2 = variations
            .iter()
            .filter(|t| t.meta_group == Some(meta::TECH2))
            .min_by_key(|t| (t.meta_level, t.id));
        let meta = || {
            variations
                .iter()
                .filter(|t| t.meta_group == Some(meta::TECH1) && t.id != base)
                .max_by_key(|t| (t.meta_level, -t.id))
        };
        t2.or_else(meta).map_or(base, |t| t.id)
    }

    /// The variations of `base` a search tries: one or a few per group
    /// the tiers switch on, each only once. A module none of those
    /// groups has comes at its usual variation, so switching on only
    /// Officer does not leave a kind of module out.
    fn search_variations(&self, base: TypeId, rig: bool, tiers: SearchTiers) -> Vec<TypeId> {
        let mut found: Vec<TypeId> = Vec::new();
        let mut add = |id: TypeId| {
            if !found.contains(&id) {
                found.push(id);
            }
        };
        if rig {
            add(base);
            if tiers.has(SearchGroup::T2Rigs) {
                add(self.usual(base));
            }
            return found;
        }
        let variations = self.variations(base);
        // The strongest few of a group: its weakest member is rarely the
        // one worth fitting.
        for group in SearchGroup::ALL.into_iter().filter(|&g| tiers.has(g)) {
            let mut members: Vec<&ItemType> = variations
                .iter()
                .copied()
                .filter(|t| group.covers(t) && (group != SearchGroup::T1 || t.id == base))
                .collect();
            members.sort_by(|a, b| b.meta_level.cmp(&a.meta_level).then(a.id.cmp(&b.id)));
            for t in members.into_iter().take(STRONGEST_PER_GROUP) {
                add(t.id);
            }
        }
        if found.is_empty() {
            found.push(self.usual(base));
        }
        found
    }

    /// A type's base attribute, zero when it has none.
    fn attr(&self, id: TypeId, attr: i32) -> f64 {
        self.catalog.attr(id, attr).unwrap_or(0.0)
    }
}

/// How far a search is, and when it has to stop: it can be called off,
/// which leaves nothing, or run out of time, which leaves the best it
/// found so far, unproven.
#[derive(Debug, Default)]
pub struct Progress {
    done: AtomicUsize,
    total: AtomicUsize,
    cancel: AtomicBool,
    /// When the search runs out of time.
    deadline: Option<Instant>,
}

impl Progress {
    /// A search that stops looking at `deadline`.
    pub fn until(deadline: Instant) -> Self {
        Self {
            deadline: Some(deadline),
            ..Self::default()
        }
    }

    /// Roughly how much of the search is done, 0 to 1.
    pub fn fraction(&self) -> f32 {
        let total = self.total.load(Ordering::Relaxed).max(1);
        (self.done.load(Ordering::Relaxed) as f32 / total as f32).min(1.0)
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Whether the search has to stop: called off, or out of time.
    pub fn stopped(&self) -> bool {
        self.cancelled() || self.deadline.is_some_and(|at| Instant::now() >= at)
    }
}

/// Makes the change on `fit`.
pub fn apply(fit: &mut Fit, change: &Change) {
    for &(slot, i) in &change.removed {
        if slot == Slot::Rig {
            if let Some(at) = fit.rigs.get_mut(i) {
                *at = None;
            }
        } else if let Some(at) = fit.rack_mut(slot).get_mut(i) {
            *at = None;
        }
    }
    for placement in &change.placements {
        place(fit, placement);
    }
}

/// Puts one module on at its position.
pub fn place(fit: &mut Fit, (slot, i, module): &Placement) {
    if *slot == Slot::Rig {
        if fit.rigs.len() <= *i {
            fit.rigs.resize(i + 1, None);
        }
        fit.rigs[*i] = Some(module.type_id);
    } else {
        let rack = fit.rack_mut(*slot);
        if rack.len() <= *i {
            rack.resize_with(i + 1, || None);
        }
        rack[*i] = Some(module.clone());
    }
}
