//! The item catalog of the fitting simulator: what every ship, module,
//! charge, drone and skill is, read from the same SDE files the engine
//! adapts (`types.jsonl`, `groups.jsonl`, `typeDogma.jsonl`,
//! `dogmaEffects.jsonl`, `dogmaAttributes.jsonl`,
//! `dynamicItemAttributes.jsonl`), so the names the parser resolves and
//! the numbers the engine computes always come from one SDE build.
//!
//! The reference tables in Postgres hold only what the marketplace needs
//! (abyssal types and their sources); a fit names any ship and any
//! module, so the catalog reads the files instead of widening the import.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use serde::Deserialize;
use serde::de::DeserializeOwned;

/// A type id as the engine takes it.
pub type TypeId = i32;

/// The SDE categories a fit is made of.
pub mod category {
    pub const SHIP: i32 = 6;
    pub const MODULE: i32 = 7;
    pub const CHARGE: i32 = 8;
    pub const SKILL: i32 = 16;
    pub const DRONE: i32 = 18;
    /// Implants and boosters.
    pub const IMPLANT: i32 = 20;
    pub const SUBSYSTEM: i32 = 32;
}

/// The group of the implant category that holds the boosters.
const GROUP_BOOSTER: i32 = 303;

/// The dogma effects that say which rack a module goes in.
mod effect {
    pub const LOW: i32 = 11;
    pub const HIGH: i32 = 12;
    pub const MID: i32 = 13;
    pub const RIG: i32 = 2663;
    pub const SUBSYSTEM: i32 = 3772;
    /// Every fittable module has it, and the data files it under the
    /// active effects, so it says nothing about a module being active.
    pub const ONLINE: i32 = 16;
}

/// The effect categories of a module that cycles: active, and targeted.
const ACTIVE_EFFECT_CATEGORIES: [i32; 2] = [1, 2];

/// The dogma attributes the catalog reads off a type itself.
pub mod attr {
    /// Powergrid a module needs.
    pub const POWER: i32 = 30;
    /// CPU a module needs.
    pub const CPU: i32 = 50;
    /// Drone Damage Amplifiers and some faction weapon upgrades also boost drones.
    pub const DRONE_DAMAGE_BONUS: i32 = 1255;
    /// The charge size a module takes, or a charge is.
    pub const CHARGE_SIZE: i32 = 128;
    /// The charge groups a module takes, one attribute per group.
    pub const CHARGE_GROUPS: [i32; 5] = [604, 605, 606, 609, 610];
    /// What a charge hits for, one attribute per damage type: EM,
    /// explosive, kinetic and thermal.
    pub const CHARGE_DAMAGE: [i32; 4] = [114, 116, 117, 118];
    /// The rig size of a rig, or of the rigs a hull takes.
    pub const RIG_SIZE: i32 = 1547;
}

/// The racks of a ship.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Slot {
    High,
    Mid,
    Low,
    Rig,
    Subsystem,
}

/// What a type is to a fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Ship,
    Module(Slot),
    Charge,
    Drone,
    Implant,
    Booster,
    Skill,
    Mutaplasmid,
    /// In one of the categories above without being any of those: a
    /// module no rack takes, like a tactical destroyer's mode.
    Other,
}

/// One type of the catalog.
#[derive(Debug, Clone)]
pub struct ItemType {
    pub id: TypeId,
    pub name: String,
    pub group_id: i32,
    pub category_id: i32,
    pub market_group: Option<i32>,
    pub published: bool,
    pub kind: Kind,
    /// Whether the module cycles, so it is fitted active rather than
    /// only online.
    pub activatable: bool,
    pub charge_groups: Vec<i32>,
    pub charge_size: Option<f64>,
    /// The T1 type this one is a variation of, if any.
    pub variation_parent: Option<TypeId>,
    pub meta_group: Option<i32>,
    pub meta_level: i32,
    /// Packaged volume where there is one, in m³.
    pub volume: f64,
    /// What the item holds, in m³: charges for a module.
    pub capacity: f64,
}

impl ItemType {
    /// Whether this charge goes into `module`.
    pub fn fits_in(&self, module: &ItemType) -> bool {
        self.kind == Kind::Charge
            && module.charge_groups.contains(&self.group_id)
            && match module.charge_size {
                Some(size) => self.charge_size == Some(size),
                None => true,
            }
    }
}

/// How far a mutaplasmid moves an attribute, as multipliers of the
/// unmutated value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Range {
    pub min: f64,
    pub max: f64,
}

/// One mutaplasmid.
#[derive(Debug, Clone)]
pub struct Mutaplasmid {
    pub id: TypeId,
    /// Each type it takes, with the abyssal type that comes out.
    pub results: HashMap<TypeId, TypeId>,
    /// The range of every attribute it rolls, by attribute id.
    pub ranges: Vec<(i32, Range)>,
}

/// Every mutaplasmid, and which of them take a type.
#[derive(Debug, Default)]
pub struct Mutaplasmids {
    by_type: HashMap<TypeId, Mutaplasmid>,
    for_base: HashMap<TypeId, Vec<TypeId>>,
}

impl Mutaplasmids {
    pub fn get(&self, id: TypeId) -> Option<&Mutaplasmid> {
        self.by_type.get(&id)
    }

    /// The mutaplasmids that take `base`, by id.
    pub fn for_base(&self, base: TypeId) -> &[TypeId] {
        self.for_base.get(&base).map_or(&[], Vec::as_slice)
    }

    /// The abyssal type a mutaplasmid turns `base` into.
    pub fn result(&self, muta: TypeId, base: TypeId) -> Option<TypeId> {
        self.get(muta)?.results.get(&base).copied()
    }
}

/// Everything the simulator knows about items.
#[derive(Debug, Default)]
pub struct Catalog {
    /// The SDE build the files are of.
    pub build: String,
    pub types: HashMap<TypeId, ItemType>,
    /// Lower-case name to type; a published type wins a shared name.
    by_name: HashMap<String, TypeId>,
    /// Published variations by their T1 parent, the parent included,
    /// by meta level.
    variations: HashMap<TypeId, Vec<TypeId>>,
    /// Unmodified dogma attributes by type.
    attrs: HashMap<TypeId, Vec<(i32, f64)>>,
    /// Which way every dogma attribute is better.
    high_is_good: HashMap<i32, bool>,
    /// The internal name of every dogma attribute, like `damageMultiplier`,
    /// which the mutation blocks of a pasted fit go by.
    attr_names: HashMap<i32, String>,
    /// Every published skill, for the all-skills-at-five pilot.
    pub skills: Vec<TypeId>,
    pub mutaplasmids: Mutaplasmids,
}

#[derive(Deserialize)]
struct Localized {
    en: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawType {
    #[serde(rename = "_key")]
    id: TypeId,
    name: Localized,
    #[serde(rename = "groupID")]
    group_id: i32,
    #[serde(default)]
    published: bool,
    #[serde(rename = "marketGroupID")]
    market_group_id: Option<i32>,
    #[serde(rename = "metaGroupID")]
    meta_group_id: Option<i32>,
    meta_level: Option<i32>,
    #[serde(rename = "variationParentTypeID")]
    variation_parent_type_id: Option<TypeId>,
    volume: Option<f64>,
    packaged_volume: Option<f64>,
    capacity: Option<f64>,
}

#[derive(Deserialize)]
struct RawGroup {
    #[serde(rename = "_key")]
    id: i32,
    #[serde(rename = "categoryID")]
    category_id: i32,
}

#[derive(Deserialize)]
struct RawEffect {
    #[serde(rename = "_key")]
    id: i32,
    #[serde(rename = "effectCategoryID", default)]
    category_id: i32,
}

#[derive(Deserialize)]
struct RawAttribute {
    #[serde(rename = "_key")]
    id: i32,
    #[serde(default)]
    name: String,
    #[serde(rename = "highIsGood", default)]
    high_is_good: bool,
}

#[derive(Deserialize)]
struct RawDogma {
    #[serde(rename = "_key")]
    id: TypeId,
    #[serde(rename = "dogmaAttributes", default)]
    attributes: Vec<RawDogmaAttribute>,
    #[serde(rename = "dogmaEffects", default)]
    effects: Vec<RawDogmaEffect>,
}

#[derive(Deserialize)]
struct RawDogmaAttribute {
    #[serde(rename = "attributeID")]
    id: i32,
    value: f64,
}

#[derive(Deserialize)]
struct RawDogmaEffect {
    #[serde(rename = "effectID")]
    id: i32,
}

#[derive(Deserialize)]
struct RawMutaplasmid {
    #[serde(rename = "_key")]
    id: TypeId,
    #[serde(rename = "attributeIDs", default)]
    attributes: Vec<RawRange>,
    #[serde(rename = "inputOutputMapping", default)]
    mapping: Vec<RawMapping>,
}

#[derive(Deserialize)]
struct RawRange {
    #[serde(rename = "_key")]
    id: i32,
    min: f64,
    max: f64,
}

#[derive(Deserialize)]
struct RawMapping {
    #[serde(rename = "applicableTypes", default)]
    applicable: Vec<TypeId>,
    #[serde(rename = "resultingType")]
    result: TypeId,
}

#[derive(Deserialize)]
struct RawBuild {
    #[serde(rename = "_key")]
    key: String,
    #[serde(rename = "buildNumber")]
    build: i64,
}

/// Every record of one JSONL file.
fn read<T: DeserializeOwned>(dir: &Path, file: &str) -> Result<Vec<T>, String> {
    let path = dir.join(file);
    let reader =
        BufReader::new(File::open(&path).map_err(|error| format!("{}: {error}", path.display()))?);
    let mut records = Vec::new();
    for (number, line) in reader.lines().enumerate() {
        let line = line.map_err(|error| format!("{}: {error}", path.display()))?;
        if line.trim().is_empty() {
            continue;
        }
        records.push(
            serde_json::from_str(&line)
                .map_err(|error| format!("{} line {}: {error}", path.display(), number + 1))?,
        );
    }
    Ok(records)
}

impl Catalog {
    /// Reads the catalog from a directory holding the SDE's JSONL files.
    pub fn load(dir: &Path) -> Result<Self, String> {
        let build = read::<RawBuild>(dir, "_sde.jsonl")?
            .into_iter()
            .find(|record| record.key == "sde")
            .map(|record| record.build.to_string())
            .ok_or("_sde.jsonl names no build")?;
        let categories: HashMap<i32, i32> = read::<RawGroup>(dir, "groups.jsonl")?
            .into_iter()
            .map(|group| (group.id, group.category_id))
            .collect();
        let effect_categories: HashMap<i32, i32> = read::<RawEffect>(dir, "dogmaEffects.jsonl")?
            .into_iter()
            .map(|effect| (effect.id, effect.category_id))
            .collect();
        let attributes = read::<RawAttribute>(dir, "dogmaAttributes.jsonl")?;
        let high_is_good = attributes
            .iter()
            .map(|attribute| (attribute.id, attribute.high_is_good))
            .collect();
        let attr_names = attributes
            .into_iter()
            .map(|attribute| (attribute.id, attribute.name))
            .collect();
        let mutaplasmids = mutaplasmids(read(dir, "dynamicItemAttributes.jsonl")?);
        let dogma: HashMap<TypeId, RawDogma> = read::<RawDogma>(dir, "typeDogma.jsonl")?
            .into_iter()
            .map(|record| (record.id, record))
            .collect();

        let mut catalog = Self {
            build,
            high_is_good,
            attr_names,
            mutaplasmids,
            ..Self::default()
        };
        for raw in read::<RawType>(dir, "types.jsonl")? {
            let Some(&category_id) = categories.get(&raw.group_id) else {
                continue;
            };
            let mutaplasmid = catalog.mutaplasmids.get(raw.id).is_some();
            if !mutaplasmid
                && !matches!(
                    category_id,
                    category::SHIP
                        | category::MODULE
                        | category::CHARGE
                        | category::SKILL
                        | category::DRONE
                        | category::IMPLANT
                        | category::SUBSYSTEM
                )
            {
                continue;
            }
            let dogma = dogma.get(&raw.id);
            let has_effect =
                |wanted: i32| dogma.is_some_and(|d| d.effects.iter().any(|e| e.id == wanted));
            let attr = |wanted: i32| {
                dogma.and_then(|d| {
                    d.attributes
                        .iter()
                        .find(|a| a.id == wanted)
                        .map(|a| a.value)
                })
            };
            let kind = match category_id {
                _ if mutaplasmid => Kind::Mutaplasmid,
                category::SHIP => Kind::Ship,
                category::IMPLANT if raw.group_id == GROUP_BOOSTER => Kind::Booster,
                category::IMPLANT => Kind::Implant,
                category::CHARGE => Kind::Charge,
                category::DRONE => Kind::Drone,
                category::SKILL => Kind::Skill,
                category::SUBSYSTEM => Kind::Module(Slot::Subsystem),
                _ if has_effect(effect::HIGH) => Kind::Module(Slot::High),
                _ if has_effect(effect::MID) => Kind::Module(Slot::Mid),
                _ if has_effect(effect::LOW) => Kind::Module(Slot::Low),
                _ if has_effect(effect::RIG) => Kind::Module(Slot::Rig),
                _ if has_effect(effect::SUBSYSTEM) => Kind::Module(Slot::Subsystem),
                _ => Kind::Other,
            };
            if kind == Kind::Skill && raw.published {
                catalog.skills.push(raw.id);
            }
            let activatable = dogma.is_some_and(|d| {
                d.effects
                    .iter()
                    .filter(|e| e.id != effect::ONLINE)
                    .filter_map(|e| effect_categories.get(&e.id))
                    .any(|category| ACTIVE_EFFECT_CATEGORIES.contains(category))
            });
            let charge_groups = attr::CHARGE_GROUPS
                .iter()
                .filter_map(|&a| attr(a))
                .filter(|&group| group > 0.0)
                .map(|group| group as i32)
                .collect();
            if let Some(dogma) = dogma {
                catalog.attrs.insert(
                    raw.id,
                    dogma.attributes.iter().map(|a| (a.id, a.value)).collect(),
                );
            }
            let key = raw.name.en.trim().to_lowercase();
            let taken = catalog
                .by_name
                .get(&key)
                .and_then(|id| catalog.types.get(id))
                .is_some_and(|other| other.published);
            if !taken {
                catalog.by_name.insert(key, raw.id);
            }
            catalog.types.insert(
                raw.id,
                ItemType {
                    id: raw.id,
                    name: raw.name.en,
                    group_id: raw.group_id,
                    category_id,
                    market_group: raw.market_group_id,
                    published: raw.published,
                    kind,
                    activatable,
                    charge_groups,
                    charge_size: attr(attr::CHARGE_SIZE),
                    variation_parent: raw.variation_parent_type_id,
                    meta_group: raw.meta_group_id,
                    meta_level: raw.meta_level.unwrap_or(0),
                    volume: raw.packaged_volume.or(raw.volume).unwrap_or(0.0),
                    capacity: raw.capacity.unwrap_or(0.0),
                },
            );
        }
        catalog.skills.sort_unstable();
        catalog.variations = variations(&catalog.types);
        Ok(catalog)
    }

    pub fn get(&self, id: TypeId) -> Option<&ItemType> {
        self.types.get(&id)
    }

    /// A type by its English name, whatever the case.
    pub fn find(&self, name: &str) -> Option<&ItemType> {
        self.by_name
            .get(&name.trim().to_lowercase())
            .and_then(|id| self.types.get(id))
    }

    /// The type's published variations, itself included, by meta level.
    /// Empty when it has none.
    pub fn variations_of(&self, id: TypeId) -> &[TypeId] {
        let Some(item) = self.get(id) else {
            return &[];
        };
        let parent = item.variation_parent.unwrap_or(id);
        self.variations.get(&parent).map_or(&[], Vec::as_slice)
    }

    /// The charge on the market that goes into `module` and hits the
    /// hardest, by the damage it is listed with; the lower id of equals.
    /// None for a module that takes no charge that does damage.
    pub fn hardest_charge(&self, module: TypeId) -> Option<TypeId> {
        let module = self.get(module)?;
        if module.charge_groups.is_empty() {
            return None;
        }
        let damage = |id: TypeId| -> f64 {
            attr::CHARGE_DAMAGE
                .iter()
                .filter_map(|&a| self.attr(id, a))
                .sum()
        };
        self.types
            .values()
            .filter(|t| t.published && t.market_group.is_some() && t.fits_in(module))
            .map(|t| (t.id, damage(t.id)))
            .filter(|&(_, hit)| hit > 0.0)
            .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.cmp(&a.0)))
            .map(|(id, _)| id)
    }

    /// A type's unmodified attribute.
    pub fn attr(&self, id: TypeId, attr: i32) -> Option<f64> {
        self.attrs
            .get(&id)?
            .iter()
            .find(|&&(a, _)| a == attr)
            .map(|&(_, value)| value)
    }

    /// A dogma attribute's internal name.
    pub fn attr_name(&self, attr: i32) -> Option<&str> {
        self.attr_names.get(&attr).map(String::as_str)
    }

    /// The dogma attribute with this internal name, whatever the case.
    pub fn attr_by_name(&self, name: &str) -> Option<i32> {
        self.attr_names
            .iter()
            .find(|(_, known)| known.eq_ignore_ascii_case(name))
            .map(|(&id, _)| id)
    }

    /// Whether more of an attribute is better; true for one the data
    /// does not know.
    pub fn high_is_good(&self, attr: i32) -> bool {
        self.high_is_good.get(&attr).copied().unwrap_or(true)
    }
}

/// Published variations by parent, the parent among them, by meta level
/// and then name.
fn variations(types: &HashMap<TypeId, ItemType>) -> HashMap<TypeId, Vec<TypeId>> {
    let mut variations: HashMap<TypeId, Vec<TypeId>> = HashMap::new();
    for item in types.values().filter(|item| item.published) {
        if let Some(parent) = item.variation_parent {
            variations.entry(parent).or_default().push(item.id);
        }
    }
    for (parent, members) in &mut variations {
        if types.get(parent).is_some_and(|p| p.published) && !members.contains(parent) {
            members.push(*parent);
        }
        members.sort_by(|a, b| {
            let (a, b) = (&types[a], &types[b]);
            a.meta_level
                .cmp(&b.meta_level)
                .then_with(|| a.name.cmp(&b.name))
        });
    }
    variations
}

fn mutaplasmids(raw: Vec<RawMutaplasmid>) -> Mutaplasmids {
    let mut mutaplasmids = Mutaplasmids::default();
    for record in raw {
        let mut results = HashMap::new();
        for mapping in record.mapping {
            for base in mapping.applicable {
                results.insert(base, mapping.result);
                mutaplasmids
                    .for_base
                    .entry(base)
                    .or_default()
                    .push(record.id);
            }
        }
        mutaplasmids.by_type.insert(
            record.id,
            Mutaplasmid {
                id: record.id,
                results,
                ranges: record
                    .attributes
                    .into_iter()
                    .map(|range| {
                        (
                            range.id,
                            Range {
                                min: range.min,
                                max: range.max,
                            },
                        )
                    })
                    .collect(),
            },
        );
    }
    for takers in mutaplasmids.for_base.values_mut() {
        takers.sort_unstable();
        takers.dedup();
    }
    mutaplasmids
}
