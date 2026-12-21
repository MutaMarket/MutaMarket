//! The fit as the simulator holds it: a hull, its racks by position, rigs,
//! subsystems and drones. The engine builds its own state from this for
//! every calculation.

use std::collections::BTreeMap;

use super::data::{Catalog, Slot, TypeId};

/// The most lines a fit carries along unsimulated: a hauler's cargo list
/// fits, a pasted novel does not.
pub const MAX_EXTRA: usize = 100;

/// The longest such a line is, in bytes. The longest item names are
/// well under half of it.
pub const MAX_EXTRA_LINE: usize = 200;

/// A line a fit carries along, as it is kept: one line, trimmed. None
/// for what is empty, too long, or would read as something else in EFT
/// text (a header, an empty slot, a mutation block).
pub fn extra_line(line: &str) -> Option<String> {
    let line = line.trim();
    let plain = !line.is_empty()
        && line.len() <= MAX_EXTRA_LINE
        && !line.starts_with('[')
        && !line.chars().any(char::is_control);
    plain.then(|| line.to_owned())
}

/// The most drones one stack holds. The engine adds every drone as an
/// item of its own, so a pasted "x4000000000" must not reach it.
pub const MAX_DRONES: u32 = 1_000;

/// Drones a character has in space at once, before skills or hull
/// bonuses change it.
pub const MAX_LAUNCHED: u32 = 5;

/// The most positions a rack holds: no hull has more than eight slots
/// in one, and a request must not make the engine place thousands.
pub const MAX_RACK: usize = 8;

/// Ordered from off to most active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ModuleState {
    Offline,
    Online,
    Active,
}

/// What a mutaplasmid made of an item: its type is then the abyssal one,
/// and the base type and the rolled values live here.
#[derive(Debug, Clone, PartialEq)]
pub struct Mutation {
    /// The item that was mutated, e.g. Gyrostabilizer II.
    pub base: TypeId,
    pub mutaplasmid: TypeId,
    /// Rolled values by attribute id, as absolute values.
    pub attrs: BTreeMap<i32, f64>,
}

impl Mutation {
    /// `base` mutated by `mutaplasmid` with these rolled values, and the
    /// abyssal type it becomes. Values out of the mutaplasmid's range are
    /// pulled back in, attributes it does not roll are dropped, and the
    /// ones not named stay unmutated. None when the mutaplasmid does not
    /// take the type.
    pub fn with_values(
        catalog: &Catalog,
        base: TypeId,
        mutaplasmid: TypeId,
        values: impl IntoIterator<Item = (i32, f64)>,
    ) -> Option<(TypeId, Self)> {
        let mutas = &catalog.mutaplasmids;
        let result = mutas.result(mutaplasmid, base)?;
        let ranges = &mutas.get(mutaplasmid)?.ranges;
        let mut attrs: BTreeMap<i32, f64> = ranges
            .iter()
            .filter_map(|&(attr, _)| Some((attr, catalog.attr(base, attr)?)))
            .collect();
        for (attr, value) in values {
            let Some(&(_, range)) = ranges.iter().find(|&&(a, _)| a == attr) else {
                continue;
            };
            let unmutated = catalog.attr(base, attr).unwrap_or(0.0);
            // With a negative base the minimum multiplier gives the
            // larger value.
            let (a, b) = (unmutated * range.min, unmutated * range.max);
            attrs.insert(attr, value.clamp(a.min(b), a.max(b)));
        }
        Some((
            result,
            Self {
                base,
                mutaplasmid,
                attrs,
            },
        ))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Module {
    pub type_id: TypeId,
    pub state: ModuleState,
    pub charge: Option<TypeId>,
    pub mutation: Option<Mutation>,
    /// The game's id of the item, for an abyssal module MutaMarket
    /// knows: the module's page is under it.
    pub item_id: Option<i64>,
}

impl Module {
    /// A module as it is fitted: active if it can be, online otherwise.
    pub fn new(catalog: &Catalog, type_id: TypeId) -> Self {
        let activatable = catalog.get(type_id).is_some_and(|t| t.activatable);
        Self {
            type_id,
            state: if activatable {
                ModuleState::Active
            } else {
                ModuleState::Online
            },
            charge: None,
            mutation: None,
            item_id: None,
        }
    }

    /// The type before any mutation, which is what the market sells.
    pub fn base_type(&self) -> TypeId {
        self.mutation.as_ref().map_or(self.type_id, |m| m.base)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DroneStack {
    pub type_id: TypeId,
    pub count: u32,
    /// How many of the stack are in space.
    pub active: u32,
}

impl DroneStack {
    /// A stack of `count` drones, at most [`MAX_DRONES`], `active` of
    /// them launched.
    pub fn new(type_id: TypeId, count: u32, active: u32) -> Self {
        let count = count.min(MAX_DRONES);
        Self {
            type_id,
            count,
            active: active.min(count),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Fit {
    pub name: String,
    pub ship: Option<TypeId>,
    /// Racks by position; None is an empty slot.
    pub high: Vec<Option<Module>>,
    pub mid: Vec<Option<Module>>,
    pub low: Vec<Option<Module>>,
    pub rigs: Vec<Option<TypeId>>,
    pub subsystems: Vec<TypeId>,
    pub drones: Vec<DroneStack>,
    pub implants: Vec<TypeId>,
    pub boosters: Vec<TypeId>,
    /// Lines of the fit's text that are carried along without being
    /// simulated: what sits in the cargo hold, and items the catalog
    /// does not know. They come back out with the fit's text, so a copy
    /// loses nothing the paste had.
    pub extra: Vec<String>,
}

impl Fit {
    /// The modules of a rack. Rigs and subsystems are not modules; they
    /// read as the low rack.
    pub fn rack(&self, slot: Slot) -> &Vec<Option<Module>> {
        match slot {
            Slot::High => &self.high,
            Slot::Mid => &self.mid,
            Slot::Low | Slot::Rig | Slot::Subsystem => &self.low,
        }
    }

    pub fn rack_mut(&mut self, slot: Slot) -> &mut Vec<Option<Module>> {
        match slot {
            Slot::High => &mut self.high,
            Slot::Mid => &mut self.mid,
            Slot::Low | Slot::Rig | Slot::Subsystem => &mut self.low,
        }
    }

    /// Adds drones onto the stack of their type, or as a new stack when
    /// there is none. A fit lists a type once: pyfa writes every abyssal
    /// drone on a line of its own, and the page tells the stacks apart
    /// by their type.
    pub fn add_drones(&mut self, type_id: TypeId, count: u32, active: u32) {
        match self.drones.iter_mut().find(|s| s.type_id == type_id) {
            Some(stack) => {
                *stack = DroneStack::new(
                    type_id,
                    stack.count.saturating_add(count),
                    stack.active.saturating_add(active),
                );
            }
            None => self.drones.push(DroneStack::new(type_id, count, active)),
        }
    }

    /// Takes every drone out of space, so none of them does damage.
    pub fn recall_drones(&mut self) {
        for stack in &mut self.drones {
            stack.active = 0;
        }
    }

    /// Launches drones in the order they are listed, up to what can be
    /// in space.
    pub fn launch_drones(&mut self) {
        let mut room = MAX_LAUNCHED;
        for stack in &mut self.drones {
            stack.active = stack.count.min(room);
            room -= stack.active;
        }
    }
}
