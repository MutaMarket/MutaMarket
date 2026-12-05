#!/usr/bin/env python3
"""Regenerates tests/fixtures/fitting/sde: the SDE files the fitting
simulator reads, cut down to the ships and modules the suites fit.

Usage: trim_sde.py <dir with the extracted SDE JSONL files>
(`cargo run --bin sde_import` leaves them in storage/sde/engine).

Types and their dogma are kept for the items named below, every
variation of the damage modules and rigs the solver knows, what
mutaplasmids make of those, and every skill, with the groups and the
dogma effects those use. The other files stay whole but lose their prose
and translations, which nothing reads.
"""

import json
import sys
from pathlib import Path

OUT = Path(__file__).parent / "sde"

SHIP = 6
SKILL = 16

# What the suites' fits are made of, besides the solver's own modules.
NAMED = [
    "Vargur",
    "Rifter",
    "Vexor Navy Issue",
    "800mm Repeating Cannon II",
    "200mm AutoCannon II",
    "Bastion Module I",
    "Tracking Enhancer II",
    "Damage Control II",
    "Large Micro Jump Drive",
    "Tracking Computer II",
    "Sensor Booster II",
    "Pith X-Type X-Large Shield Booster",
    "Small Tractor Beam II",
    "Large Capacitor Control Circuit I",
    "1MN Afterburner II",
    "Medium Armor Repairer II",
    "Hail L",
    "Republic Fleet EMP L",
    "Hail S",
    "Optimal Range Script",
    "Hobgoblin II",
    "Warrior II",
    "Hammerhead II",
    "Ogre II",
    "Inherent Implants 'Squire' Power Grid Management EG-603",
    "Agency 'Pyrolancea' DB5 Dose II",
]

# The solver's module families and rigs (src/fitting/solver/damage.rs).
FAMILIES = [
    "Heat Sink I",
    "Gyrostabilizer I",
    "Magnetic Field Stabilizer I",
    "Ballistic Control System I",
    "Drone Damage Amplifier I",
    "Entropic Radiation Sink I",
    "Vorton Tuning System I",
]
RIGS = [
    "Energy Burst Aerator I",
    "Energy Collision Accelerator I",
    "Hybrid Burst Aerator I",
    "Hybrid Collision Accelerator I",
    "Projectile Burst Aerator I",
    "Projectile Collision Accelerator I",
    "Warhead Calefaction Catalyst I",
    "Bay Loading Accelerator I",
    "Sentry Damage Augmentor I",
]
SIZES = ["Small", "Medium", "Large"]

# Prose and presentation nothing reads.
DROPPED = {
    "description",
    "displayName",
    "tooltipDescriptionID",
    "tooltipTitleID",
    "iconID",
    "graphicID",
    "soundID",
    "guid",
    "sfxName",
}


def strip(value):
    if isinstance(value, dict):
        if "en" in value and all(isinstance(v, str) for v in value.values()):
            return {"en": value["en"]}
        return {k: strip(v) for k, v in value.items() if k not in DROPPED}
    if isinstance(value, list):
        return [strip(v) for v in value]
    return value


def records(path):
    with open(path, encoding="utf-8") as lines:
        return [json.loads(line) for line in lines if line.strip()]


def write(name, rows):
    with open(OUT / name, "w", encoding="utf-8") as out:
        for row in rows:
            out.write(json.dumps(row, ensure_ascii=False, separators=(",", ":")))
            out.write("\n")
    print(f"{name}: {len(rows)} records")


def main():
    src = Path(sys.argv[1])
    OUT.mkdir(exist_ok=True)

    groups = records(src / "groups.jsonl")
    category = {g["_key"]: g["categoryID"] for g in groups}
    types = records(src / "types.jsonl")
    by_name = {}
    for t in types:
        if t.get("published") or t["name"]["en"] not in by_name:
            by_name[t["name"]["en"]] = t
    mutaplasmids = records(src / "dynamicItemAttributes.jsonl")

    wanted = set()
    for name in NAMED:
        wanted.add(by_name[name]["_key"])
    parents = {by_name[name]["_key"] for name in FAMILIES}
    parents |= {by_name[f"{size} {rig}"]["_key"] for size in SIZES for rig in RIGS}
    for t in types:
        if not t.get("published"):
            continue
        if t["_key"] in parents or t.get("variationParentTypeID") in parents:
            wanted.add(t["_key"])
        if category.get(t["groupID"]) == SKILL:
            wanted.add(t["_key"])

    kept_mutaplasmids = []
    for m in mutaplasmids:
        mapping = [
            io
            for io in m["inputOutputMapping"]
            if any(base in wanted for base in io["applicableTypes"])
        ]
        if not mapping:
            continue
        for io in mapping:
            io["applicableTypes"] = [b for b in io["applicableTypes"] if b in wanted]
        m["inputOutputMapping"] = mapping
        kept_mutaplasmids.append(m)
    # The mutaplasmid's own type (its name) and the abyssal type it makes.
    for m in kept_mutaplasmids:
        wanted.add(m["_key"])
        wanted |= {io["resultingType"] for io in m["inputOutputMapping"]}

    # The character item every fit is flown by.
    wanted.add(1373)

    kept_types = [strip(t) for t in types if t["_key"] in wanted]
    dogma = [d for d in records(src / "typeDogma.jsonl") if d["_key"] in wanted]
    used_groups = {t["groupID"] for t in kept_types}
    used_effects = {e["effectID"] for d in dogma for e in d.get("dogmaEffects", [])}

    write("_sde.jsonl", records(src / "_sde.jsonl"))
    write("types.jsonl", kept_types)
    write("typeDogma.jsonl", dogma)
    write("dynamicItemAttributes.jsonl", kept_mutaplasmids)
    write("groups.jsonl", [strip(g) for g in groups if g["_key"] in used_groups])
    write(
        "dogmaEffects.jsonl",
        [
            strip(e)
            for e in records(src / "dogmaEffects.jsonl")
            if e["_key"] in used_effects
        ],
    )
    for name in [
        "typeLists.jsonl",
        "dogmaAttributes.jsonl",
        "fighterAbilities.jsonl",
        "fighterAbilitiesByType.jsonl",
        "dbuffCollections.jsonl",
        "systemWideEffects.jsonl",
        "systemDbuffEmitters.jsonl",
        "appliedProximityEffects.jsonl",
        "proximityTrap.jsonl",
        "linkWithShip.jsonl",
    ]:
        write(name, [strip(r) for r in records(src / name)])


if __name__ == "__main__":
    main()
