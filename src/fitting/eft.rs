//! Fits as text in the EFT format the game, pyfa and every other tool
//! copy and paste, with pyfa's mutation blocks for abyssal modules:
//!
//! ```text
//! [Vargur, Name]
//! Gyrostabilizer II [1]
//! [Empty Low slot]
//!
//! 800mm Repeating Cannon II, Hail L
//!
//! Hobgoblin II x5
//!
//! [1] Gyrostabilizer II
//!   Unstable Gyrostabilizer Mutaplasmid
//!   damageMultiplier 1.12, speedMultiplier 0.89
//! ```

use std::collections::HashMap;
use std::fmt::Write;

use super::data::{Catalog, Kind, Slot, TypeId};
use super::fit::{DroneStack, Fit, MAX_EXTRA, MAX_RACK, Module, ModuleState, Mutation, extra_line};

/// pyfa writes "/offline", the game "/OFFLINE"; either reads.
const OFFLINE: &str = "/OFFLINE";

/// The most lines a pasted fit is read to: a real one has a few dozen.
const MAX_LINES: usize = 500;

/// A fit read from text, with the names nothing in the catalog goes by.
#[derive(Debug, Clone, PartialEq)]
pub struct Parsed {
    pub fit: Fit,
    pub unknown: Vec<String>,
}

/// Why a text is no fit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// Nothing but blank lines.
    Empty,
    /// The first line is not "[Ship, Name]".
    NoHeader,
    /// The header names something that is no ship.
    UnknownShip(String),
}

/// A mutation block: the base item, the mutaplasmid, and its rolls.
struct Block {
    base: TypeId,
    mutaplasmid: Option<TypeId>,
    attrs: Vec<(i32, f64)>,
}

impl Block {
    fn mutation(&self, catalog: &Catalog) -> Option<(TypeId, Mutation)> {
        Mutation::with_values(
            catalog,
            self.base,
            self.mutaplasmid?,
            self.attrs.iter().copied(),
        )
    }
}

/// "[1] Gyrostabilizer II" -> (1, "Gyrostabilizer II"); None for a fit's
/// header and for an empty slot's stub.
fn block_header(line: &str) -> Option<(u32, &str)> {
    let (reference, tail) = line.strip_prefix('[')?.split_once(']')?;
    Some((reference.parse().ok()?, tail.trim()))
}

/// An item line's " [n]" pointer to its mutation block, split off.
fn split_reference(line: &str) -> (&str, Option<u32>) {
    let trimmed = line.trim_end();
    if let Some(open) = trimmed.strip_suffix(']').and_then(|l| l.rfind('['))
        && let Ok(reference) = trimmed[open + 1..trimmed.len() - 1].parse()
    {
        return (trimmed[..open].trim_end(), Some(reference));
    }
    (line, None)
}

/// "Hobgoblin II x5" -> ("Hobgoblin II", Some(5)).
fn split_count(line: &str) -> (&str, Option<u32>) {
    if let Some((name, count)) = line.rsplit_once(" x")
        && !count.is_empty()
        && count.bytes().all(|b| b.is_ascii_digit())
    {
        // More digits than a u32 holds is still a count, a huge one.
        return (name.trim_end(), Some(count.parse().unwrap_or(u32::MAX)));
    }
    (line, None)
}

/// "damageMultiplier 1.12, cpu 22" as (attribute, value) pairs; anything
/// that is no known attribute with a number is skipped.
fn parse_attrs(catalog: &Catalog, line: &str) -> Vec<(i32, f64)> {
    line.split(',')
        .filter_map(|pair| {
            let (name, value) = pair.trim().rsplit_once(' ')?;
            let value: f64 = value.trim().parse().ok()?;
            value
                .is_finite()
                .then(|| Some((catalog.attr_by_name(name.trim())?, value)))?
        })
        .collect()
}

/// Takes the mutation blocks out of `lines` and returns them by their
/// number.
fn take_blocks(catalog: &Catalog, lines: &mut Vec<String>) -> HashMap<u32, Block> {
    let mut blocks: Vec<(u32, Vec<String>)> = Vec::new();
    let mut current: Option<usize> = None;
    let mut kept = Vec::with_capacity(lines.len());
    for line in lines.drain(..) {
        if let Some((reference, tail)) = block_header(&line) {
            blocks.push((reference, vec![tail.to_owned()]));
            current = Some(blocks.len() - 1);
        } else if line.is_empty() {
            current = None;
            kept.push(line);
        } else if let Some(at) = current {
            blocks[at].1.push(line);
        } else {
            kept.push(line);
        }
    }
    *lines = kept;
    blocks
        .into_iter()
        .filter_map(|(reference, block)| {
            let base = catalog.find(block.first()?)?.id;
            let mutaplasmid = block
                .get(1)
                .and_then(|name| catalog.find(name))
                .filter(|t| t.kind == Kind::Mutaplasmid)
                .map(|t| t.id);
            let attrs = match (mutaplasmid, block.get(2)) {
                (Some(_), Some(line)) => parse_attrs(catalog, line),
                _ => Vec::new(),
            };
            Some((
                reference,
                Block {
                    base,
                    mutaplasmid,
                    attrs,
                },
            ))
        })
        .collect()
}

/// Reads an EFT block. Lines are placed by what the item is rather than
/// which section it sits in, so slightly mangled pastes still come
/// through. What a fit carries without it being fitted (cargo, spare
/// charges) and what the catalog does not know is not simulated but
/// kept in [`Fit::extra`], so the text written back still has it.
pub fn parse(catalog: &Catalog, text: &str) -> Result<Parsed, ParseError> {
    let mut all: Vec<String> = text
        .lines()
        .take(MAX_LINES)
        .map(|l| l.trim().to_owned())
        .collect();
    let blocks = take_blocks(catalog, &mut all);
    let mut lines = all.iter().map(String::as_str).skip_while(|l| l.is_empty());
    let header = lines.next().ok_or(ParseError::Empty)?;
    let header = header
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .ok_or(ParseError::NoHeader)?;
    let (ship_name, fit_name) = header.split_once(',').unwrap_or((header, ""));
    let ship = catalog
        .find(ship_name)
        .filter(|t| t.kind == Kind::Ship)
        .ok_or_else(|| ParseError::UnknownShip(ship_name.trim().to_owned()))?;

    let mut fit = Fit {
        name: fit_name.trim().to_owned(),
        ship: Some(ship.id),
        ..Fit::default()
    };
    let mut unknown = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some(empty) = line
            .strip_prefix("[Empty ")
            .and_then(|l| l.strip_suffix(" slot]"))
        {
            match empty {
                "High" => push(&mut fit.high, None),
                "Med" => push(&mut fit.mid, None),
                "Low" => push(&mut fit.low, None),
                "Rig" => push(&mut fit.rigs, None),
                _ => {}
            }
            continue;
        }
        let (line, reference) = split_reference(line);
        // The line as it is carried along if it is not simulated; a
        // pointer to a mutation block is dropped with the block.
        let carried = line;
        let carry = |fit: &mut Fit| {
            if fit.extra.len() < MAX_EXTRA
                && let Some(line) = extra_line(carried)
            {
                fit.extra.push(line);
            }
        };
        let block = reference.and_then(|r| blocks.get(&r));
        let (line, offline) = match line
            .len()
            .checked_sub(OFFLINE.len())
            .filter(|&at| line.is_char_boundary(at))
            .filter(|&at| line[at..].eq_ignore_ascii_case(OFFLINE))
        {
            Some(at) => (line[..at].trim(), true),
            None => (line, false),
        };
        let (name, count) = split_count(line);
        let (name, charge) = match count {
            Some(_) => (name, None),
            None => match name.split_once(", ") {
                Some((module, charge)) => (module, Some(charge)),
                None => (name, None),
            },
        };
        let Some(item) = catalog.find(name) else {
            unknown.push(name.to_owned());
            carry(&mut fit);
            continue;
        };
        match (item.kind, count) {
            (Kind::Drone, Some(n)) => fit.drones.push(DroneStack::new(item.id, n, 0)),
            // Anything else with an amount sits in the cargo hold.
            (_, Some(_)) => carry(&mut fit),
            (Kind::Module(slot @ (Slot::High | Slot::Mid | Slot::Low)), None) => {
                let charge = charge.and_then(|name| {
                    let found = catalog
                        .find(name)
                        .filter(|c| c.kind == Kind::Charge)
                        .map(|c| c.id);
                    if found.is_none() {
                        unknown.push(name.to_owned());
                    }
                    found
                });
                let mut module = Module {
                    charge,
                    ..Module::new(catalog, item.id)
                };
                if offline {
                    module.state = ModuleState::Offline;
                }
                if let Some((result, mutation)) = block.and_then(|b| b.mutation(catalog)) {
                    module.type_id = result;
                    module.mutation = Some(mutation);
                }
                push(fit.rack_mut(slot), Some(module));
            }
            (Kind::Module(Slot::Rig), None) => push(&mut fit.rigs, Some(item.id)),
            (Kind::Module(Slot::Subsystem), None) => {
                if fit.subsystems.len() < MAX_RACK {
                    fit.subsystems.push(item.id);
                }
            }
            (Kind::Implant, None) => fit.implants.push(item.id),
            (Kind::Booster, None) => fit.boosters.push(item.id),
            _ => {}
        }
    }
    load_empty_weapons(catalog, &mut fit);
    fit.launch_drones();
    Ok(Parsed { fit, unknown })
}

/// Loads the weapons pasted without a charge: the game copies a fit
/// that way when the guns are empty, and an unloaded gun does no damage,
/// which leaves a damage search nothing to raise. Each takes the charge
/// on the market that goes into it and hits hardest. Only charges that
/// do damage count, so a probe launcher or a tracking computer stays as
/// pasted.
fn load_empty_weapons(catalog: &Catalog, fit: &mut Fit) {
    let mut hardest: HashMap<TypeId, Option<TypeId>> = HashMap::new();
    for slot in [Slot::High, Slot::Mid, Slot::Low] {
        for module in fit.rack_mut(slot).iter_mut().flatten() {
            if module.charge.is_none() {
                module.charge = *hardest
                    .entry(module.type_id)
                    .or_insert_with(|| catalog.hardest_charge(module.type_id));
            }
        }
    }
}

/// One more position on a rack, unless it is full.
fn push<T>(rack: &mut Vec<Option<T>>, entry: Option<T>) {
    if rack.len() < MAX_RACK {
        rack.push(entry);
    }
}

/// A float the way it reads back the same: the shortest text that does.
fn number(value: f64) -> String {
    format!("{value}")
}

/// The fit as EFT text. `sizes` are the hull's rack sizes (high, mid,
/// low, rig), so free positions are written as empty slots.
pub fn export(fit: &Fit, catalog: &Catalog, sizes: [usize; 4]) -> String {
    let name = |id: TypeId| catalog.get(id).map_or("", |t| t.name.as_str());
    let mut out = String::new();
    let mut blocks: Vec<String> = Vec::new();
    let _ = writeln!(
        out,
        "[{}, {}]",
        fit.ship.map_or("", name),
        if fit.name.is_empty() {
            "MutaMarket"
        } else {
            &fit.name
        }
    );
    let racks = [
        (&fit.low, "Low", sizes[2]),
        (&fit.mid, "Med", sizes[1]),
        (&fit.high, "High", sizes[0]),
    ];
    for (rack, label, size) in racks {
        for i in 0..rack.len().max(size) {
            match rack.get(i).and_then(Option::as_ref) {
                None => {
                    let _ = writeln!(out, "[Empty {label} slot]");
                }
                Some(module) => {
                    out.push_str(name(module.base_type()));
                    if let Some(charge) = module.charge {
                        let _ = write!(out, ", {}", name(charge));
                    }
                    if module.state == ModuleState::Offline {
                        out.push_str(" /offline");
                    }
                    if let Some(mutation) = &module.mutation {
                        let rolls = mutation
                            .attrs
                            .iter()
                            .filter_map(|(&attr, &value)| {
                                Some(format!("{} {}", catalog.attr_name(attr)?, number(value)))
                            })
                            .collect::<Vec<_>>()
                            .join(", ");
                        blocks.push(format!(
                            "[{}] {}\n  {}\n  {}",
                            blocks.len() + 1,
                            name(mutation.base),
                            name(mutation.mutaplasmid),
                            rolls
                        ));
                        let _ = write!(out, " [{}]", blocks.len());
                    }
                    out.push('\n');
                }
            }
        }
        out.push('\n');
    }
    for i in 0..fit.rigs.len().max(sizes[3]) {
        match fit.rigs.get(i).copied().flatten() {
            None => out.push_str("[Empty Rig slot]\n"),
            Some(rig) => {
                let _ = writeln!(out, "{}", name(rig));
            }
        }
    }
    if !fit.subsystems.is_empty() {
        out.push('\n');
        for &subsystem in &fit.subsystems {
            let _ = writeln!(out, "{}", name(subsystem));
        }
    }
    if !fit.drones.is_empty() {
        out.push_str("\n\n");
        for stack in &fit.drones {
            let _ = writeln!(out, "{} x{}", name(stack.type_id), stack.count);
        }
    }
    if !fit.implants.is_empty() || !fit.boosters.is_empty() {
        out.push_str("\n\n");
        for &id in fit.implants.iter().chain(&fit.boosters) {
            let _ = writeln!(out, "{}", name(id));
        }
    }
    // Where EFT text has the cargo hold.
    if !fit.extra.is_empty() {
        out.push_str("\n\n");
        for line in &fit.extra {
            let _ = writeln!(out, "{line}");
        }
    }
    if !blocks.is_empty() {
        out.push_str("\n\n");
        out.push_str(&blocks.join("\n"));
        out.push('\n');
    }
    out
}
