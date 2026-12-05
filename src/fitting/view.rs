//! The simulator's JSON: a fit as the frontend holds it, and the numbers
//! of one. A fit goes out with names beside every id and comes back in
//! the same shape, the names ignored, so the page can edit what it was
//! given and send it again.

use serde::{Deserialize, Serialize};

use super::data::{Catalog, Kind, Slot, TypeId};
use super::engine::{Resource, Slots, Stats};
use super::fit::{DroneStack, Fit, MAX_EXTRA, MAX_RACK, Module, ModuleState, Mutation, extra_line};

/// The most stacks of drones a fit is read with.
const MAX_DRONE_STACKS: usize = 16;

/// The most implants and boosters a fit is read with: a character has
/// ten implant slots and four booster slots.
const MAX_IMPLANTS: usize = 10;
const MAX_BOOSTERS: usize = 4;

/// The longest fit name kept.
const MAX_NAME_LENGTH: usize = 100;

/// A type by id, with its name on the way out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TypeRef {
    pub id: TypeId,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StateView {
    Offline,
    Online,
    Active,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AttributeView {
    pub id: i32,
    pub value: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MutationView {
    pub base: TypeRef,
    pub mutaplasmid: TypeRef,
    pub attributes: Vec<AttributeView>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModuleView {
    /// The fitted type: the abyssal one for a mutated module.
    #[serde(rename = "type")]
    pub kind: TypeRef,
    #[serde(default)]
    pub charge: Option<TypeRef>,
    /// Left out, a module is as active as it can be.
    #[serde(default)]
    pub state: Option<StateView>,
    #[serde(default)]
    pub mutation: Option<MutationView>,
    /// The MutaMarket module this is, when it is one.
    #[serde(default)]
    pub module_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DroneView {
    #[serde(rename = "type")]
    pub kind: TypeRef,
    pub count: u32,
    #[serde(default)]
    pub active: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FitView {
    #[serde(default)]
    pub name: String,
    pub ship: TypeRef,
    #[serde(default)]
    pub high: Vec<Option<ModuleView>>,
    #[serde(default)]
    pub mid: Vec<Option<ModuleView>>,
    #[serde(default)]
    pub low: Vec<Option<ModuleView>>,
    #[serde(default)]
    pub rigs: Vec<Option<TypeRef>>,
    #[serde(default)]
    pub subsystems: Vec<TypeRef>,
    #[serde(default)]
    pub drones: Vec<DroneView>,
    #[serde(default)]
    pub implants: Vec<TypeRef>,
    #[serde(default)]
    pub boosters: Vec<TypeRef>,
    /// Lines carried along without being simulated: cargo, and items
    /// the simulator does not know.
    #[serde(default)]
    pub extra: Vec<String>,
}

/// Why a fit sent by the page is not one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FitError {
    /// The ship is no ship the catalog knows.
    UnknownShip,
    /// A type that does not go where the fit has it, by id.
    Misplaced(TypeId),
    /// More positions on a rack, or more entries in a list, than any
    /// fit has.
    TooLarge,
}

fn named(catalog: &Catalog, id: TypeId) -> TypeRef {
    TypeRef {
        id,
        name: catalog.get(id).map_or_else(String::new, |t| t.name.clone()),
    }
}

impl FitView {
    /// The fit with names, its racks filled up with empty positions to
    /// the hull's `sizes` (high, mid, low, rig).
    pub fn of(fit: &Fit, catalog: &Catalog, sizes: [usize; 4]) -> Option<Self> {
        let rack = |modules: &[Option<Module>], size: usize| {
            (0..modules.len().max(size))
                .map(|i| {
                    modules
                        .get(i)
                        .and_then(Option::as_ref)
                        .map(|m| module_view(catalog, m))
                })
                .collect()
        };
        Some(Self {
            name: fit.name.clone(),
            ship: named(catalog, fit.ship?),
            high: rack(&fit.high, sizes[0]),
            mid: rack(&fit.mid, sizes[1]),
            low: rack(&fit.low, sizes[2]),
            rigs: (0..fit.rigs.len().max(sizes[3]))
                .map(|i| {
                    fit.rigs
                        .get(i)
                        .copied()
                        .flatten()
                        .map(|rig| named(catalog, rig))
                })
                .collect(),
            subsystems: fit.subsystems.iter().map(|&s| named(catalog, s)).collect(),
            drones: fit
                .drones
                .iter()
                .map(|stack| DroneView {
                    kind: named(catalog, stack.type_id),
                    count: stack.count,
                    active: stack.active,
                })
                .collect(),
            implants: fit.implants.iter().map(|&i| named(catalog, i)).collect(),
            boosters: fit.boosters.iter().map(|&b| named(catalog, b)).collect(),
            extra: fit.extra.clone(),
        })
    }

    /// The fit this describes, every type checked against the catalog.
    pub fn into_fit(self, catalog: &Catalog) -> Result<Fit, FitError> {
        let kind = |id: TypeId| catalog.get(id).map(|t| t.kind);
        if kind(self.ship.id) != Some(Kind::Ship) {
            return Err(FitError::UnknownShip);
        }
        if [self.high.len(), self.mid.len(), self.low.len()]
            .into_iter()
            .chain([self.rigs.len(), self.subsystems.len()])
            .any(|len| len > MAX_RACK)
            || self.drones.len() > MAX_DRONE_STACKS
            || self.implants.len() > MAX_IMPLANTS
            || self.boosters.len() > MAX_BOOSTERS
            || self.extra.len() > MAX_EXTRA
        {
            return Err(FitError::TooLarge);
        }
        let rack = |modules: Vec<Option<ModuleView>>, slot: Slot| {
            modules
                .into_iter()
                .map(|module| module.map(|m| module_of(catalog, m, slot)).transpose())
                .collect::<Result<Vec<_>, _>>()
        };
        let of_kind = |refs: Vec<TypeRef>, wanted: Kind| {
            refs.into_iter()
                .map(|r| {
                    (kind(r.id) == Some(wanted))
                        .then_some(r.id)
                        .ok_or(FitError::Misplaced(r.id))
                })
                .collect::<Result<Vec<_>, _>>()
        };
        Ok(Fit {
            name: self.name.chars().take(MAX_NAME_LENGTH).collect(),
            ship: Some(self.ship.id),
            high: rack(self.high, Slot::High)?,
            mid: rack(self.mid, Slot::Mid)?,
            low: rack(self.low, Slot::Low)?,
            rigs: self
                .rigs
                .into_iter()
                .map(|rig| {
                    rig.map(|r| {
                        (kind(r.id) == Some(Kind::Module(Slot::Rig)))
                            .then_some(r.id)
                            .ok_or(FitError::Misplaced(r.id))
                    })
                    .transpose()
                })
                .collect::<Result<_, _>>()?,
            subsystems: of_kind(self.subsystems, Kind::Module(Slot::Subsystem))?,
            drones: self
                .drones
                .into_iter()
                .map(|stack| {
                    (kind(stack.kind.id) == Some(Kind::Drone))
                        .then(|| DroneStack::new(stack.kind.id, stack.count, stack.active))
                        .ok_or(FitError::Misplaced(stack.kind.id))
                })
                .collect::<Result<_, _>>()?,
            implants: of_kind(self.implants, Kind::Implant)?,
            boosters: of_kind(self.boosters, Kind::Booster)?,
            // What would not read back as a carried line is dropped.
            extra: self
                .extra
                .iter()
                .map(String::as_str)
                .filter_map(extra_line)
                .collect(),
        })
    }
}

fn module_view(catalog: &Catalog, module: &Module) -> ModuleView {
    ModuleView {
        kind: named(catalog, module.type_id),
        charge: module.charge.map(|charge| named(catalog, charge)),
        state: Some(match module.state {
            ModuleState::Offline => StateView::Offline,
            ModuleState::Online => StateView::Online,
            ModuleState::Active => StateView::Active,
        }),
        mutation: module.mutation.as_ref().map(|mutation| MutationView {
            base: named(catalog, mutation.base),
            mutaplasmid: named(catalog, mutation.mutaplasmid),
            attributes: mutation
                .attrs
                .iter()
                .map(|(&id, &value)| AttributeView { id, value })
                .collect(),
        }),
        module_id: module.item_id,
    }
}

/// The module a view describes, for a rack of `slot`. A mutated one is
/// built from its base and its mutaplasmid, whatever type the view
/// names; an unmutated one has to be a module of that rack.
fn module_of(catalog: &Catalog, view: ModuleView, slot: Slot) -> Result<Module, FitError> {
    let (type_id, mutation) = match view.mutation {
        Some(mutation) => {
            let (result, mutation) = Mutation::with_values(
                catalog,
                mutation.base.id,
                mutation.mutaplasmid.id,
                mutation
                    .attributes
                    .iter()
                    .filter(|a| a.value.is_finite())
                    .map(|a| (a.id, a.value)),
            )
            .ok_or(FitError::Misplaced(mutation.base.id))?;
            (result, Some((mutation.base, mutation)))
        }
        None => (view.kind.id, None),
    };
    // An abyssal type carries no slot of its own in the SDE; its base
    // says where it goes.
    let placed = mutation.as_ref().map_or(type_id, |&(base, _)| base);
    if catalog.get(placed).map(|t| t.kind) != Some(Kind::Module(slot)) {
        return Err(FitError::Misplaced(placed));
    }
    let charge = match view.charge {
        Some(charge) => Some(
            catalog
                .get(charge.id)
                .filter(|t| t.kind == Kind::Charge)
                .map(|t| t.id)
                .ok_or(FitError::Misplaced(charge.id))?,
        ),
        None => None,
    };
    let mut module = Module::new(catalog, placed);
    module.type_id = type_id;
    module.charge = charge;
    module.mutation = mutation.map(|(_, mutation)| mutation);
    module.item_id = view.module_id.filter(|_| module.mutation.is_some());
    module.state = match view.state {
        Some(StateView::Offline) => ModuleState::Offline,
        Some(StateView::Online) => ModuleState::Online,
        // No more active than the module can be.
        Some(StateView::Active) | None => module.state,
    };
    Ok(module)
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct SlotsView {
    pub used: u32,
    pub total: Option<u32>,
}

impl From<Slots> for SlotsView {
    fn from(slots: Slots) -> Self {
        Self {
            used: slots.used,
            total: slots.total,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ResourceView {
    pub used: f64,
    pub output: Option<f64>,
}

impl From<Resource> for ResourceView {
    fn from(resource: Resource) -> Self {
        Self {
            used: resource.used,
            output: resource.output,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SlotStatsView {
    pub high: SlotsView,
    pub mid: SlotsView,
    pub low: SlotsView,
    pub rig: SlotsView,
    pub subsystem: SlotsView,
    pub turret: SlotsView,
    pub launcher: SlotsView,
    pub drones: SlotsView,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResourceStatsView {
    pub cpu: ResourceView,
    pub powergrid: ResourceView,
    pub calibration: ResourceView,
    pub drone_bandwidth: ResourceView,
    pub drone_bay: ResourceView,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DamageView {
    pub dps: f64,
    pub weapon_dps: f64,
    pub drone_dps: f64,
    pub volley: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StatsView {
    pub slots: SlotStatsView,
    pub resources: ResourceStatsView,
    pub damage: DamageView,
    pub ehp: Option<f64>,
    /// Modules the engine refused, in its own words.
    pub problems: Vec<String>,
}

impl From<Stats> for StatsView {
    fn from(stats: Stats) -> Self {
        Self {
            slots: SlotStatsView {
                high: stats.high.into(),
                mid: stats.mid.into(),
                low: stats.low.into(),
                rig: stats.rig.into(),
                subsystem: stats.subsystem.into(),
                turret: stats.turret.into(),
                launcher: stats.launcher.into(),
                drones: stats.drones_launched.into(),
            },
            resources: ResourceStatsView {
                cpu: stats.cpu.into(),
                powergrid: stats.powergrid.into(),
                calibration: stats.calibration.into(),
                drone_bandwidth: stats.drone_bandwidth.into(),
                drone_bay: stats.drone_bay.into(),
            },
            damage: DamageView {
                dps: stats.dps,
                weapon_dps: stats.weapon_dps,
                drone_dps: stats.drone_dps,
                volley: stats.volley,
            },
            ehp: stats.ehp,
            problems: stats.problems,
        }
    }
}

/// The hull's rack sizes as the views and the exporter take them: high,
/// mid, low, rig.
pub fn rack_sizes(stats: &Stats) -> [usize; 4] {
    [stats.high, stats.mid, stats.low, stats.rig].map(|slots| slots.total.unwrap_or(0) as usize)
}
