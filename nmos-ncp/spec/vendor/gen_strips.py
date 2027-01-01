#!/usr/bin/env python3
"""Generates Mordor Audio's submixer classes: MaStrip (1.2.0.6), MaSubmixer (1.2.0.7), MaListenOutput (1.2.0.8),
MaSubmixerMeters (1.2.0.9: the strips' meters, one object per submixer), MaStripChain (1.2.0.10: a strip's processing
chain, ifc's CHAIN-OBJECT-IS12.md, 2026-12-30) and their datatypes (design: ~/DEV/staged/fc8x STRIPS-IS12.md and SUBMIXER-GENERIC.md, e4 2026-12-29; ids reserved
in mxl-orchestrator proposal-models). Run from this directory; the JSON files are what the class manager serves
(spec_files.rs). A dB range is a property's `constraints` (NcParameterConstraintsNumber); a device may narrow it per
object in runtimePropertyConstraints (1p8)."""
import json

def num(minimum=None, maximum=None, step=None):
    return {"defaultValue": None, "minimum": minimum, "maximum": maximum, "step": step}

def prop(level, index, name, type_name, desc, ro=True, nullable=False, seq=False, constraints=None):
    return {"description": desc, "id": {"level": level, "index": index}, "name": name, "typeName": type_name,
            "isReadOnly": ro, "isNullable": nullable, "isSequence": seq, "isDeprecated": False, "constraints": constraints}

def field(name, type_name, desc, nullable=False, seq=False):
    return {"description": desc, "name": name, "typeName": type_name, "isNullable": nullable, "isSequence": seq, "constraints": None}

def struct(name, desc, fields, parent=None):
    return {"description": desc, "name": name, "type": 2, "fields": fields, "parentType": parent, "constraints": None}

def enum(name, desc, items):
    return {"description": desc, "name": name, "type": 3, "items": [{"description": d, "name": n, "value": v} for v, (n, d) in enumerate(items)], "constraints": None}

datatypes = [
    enum("MaStripKind", "What a strip is in its submixer", [
        ("Channel", "An input channel (a track)"), ("Master", "A master: a controllable output strip"),
        ("Bus", "A summing bus (no fader of its own)"), ("Aux", "An aux send master"),
        ("Group", "A group bus (sound runs through it)"), ("Return", "An effects or external return"),
        ("Vca", "A VCA: a fader and mute for its member strips, no sound of its own (channels 0)")]),
    struct("MaStripSource", "What is patched into one channel of a strip", [
        field("channel", "NcUint16", "The strip's channel, from 0"),
        field("source", "NcString", "The patch bay's wire name of the source channel (input:in-01#0), null when nothing is patched", nullable=True),
        field("senderId", "NcString", "The IS-04 sender the source receives, when known", nullable=True),
        field("senderChannel", "NcUint16", "The channel of that sender, from 0", nullable=True),
        field("label", "NcString", "The source's own label in the device", nullable=True),
    ]),
    struct("MaCategoryTag", "One category tag of a strip: the device's own tags (a category layer and a tag in it)", [
        field("layer", "NcString", "The category layer (Function, User group, ...)"),
        field("tag", "NcString", "The tag in that layer (Commentary, Music, ...)"),
    ]),
    struct("MaSubmixerSection", "A section a submixer offers, and which object or matrix provides it", [
        field("name", "NcString", "inputs, strips, sends, masters, cue, monitor, meters, chains or vcas"),
        field("provider", "NcString", "strips (MaStrip objects in a block), chains (MaStripChain objects in a block), matrix (an MaMatrix) or object (one worker: MaListenOutput, MaSubmixerMeters)"),
        field("role", "NcString", "The provider's role path from the root, its roles joined with '/' (m0/strips, m0-sends)"),
    ]),
    struct("MaStripPeak", "One strip's meter in its submixer's MaSubmixerMeters", [
        field("role", "NcString", "The strip's role path within the submixer's block, its roles joined with '/' (strips/ch-3)"),
        field("peakDb", "NcInt16", "Post-fader peak of its loudest channel since the last report, whole dBFS (-128 = silence)"),
    ]),
    struct("MaChainStage", "One step of a strip's processing chain, in processing order", [
        field("id", "NcUint32", "The step's id: stable while the step exists, also when it moves; numbered again at every start of the mixer"),
        field("kind", "NcString", "filter, eq, dynamics, phase, delay or autotune"),
        field("params", "NcString", "Its settings: a JSON object, the fields of its kind and model (the mixer's PARAMETERS.md)"),
    ]),
    struct("MaChainStageWanted", "One step of a wanted chain (SetChain): id keeps a step (with params, changes those fields), kind without id adds one; a step not named is removed", [
        field("id", "NcUint32", "A step that is there", nullable=True),
        field("kind", "NcString", "A new step's kind (with an id: must be the step's)", nullable=True),
        field("params", "NcString", "The fields to set: a JSON object, at most 4 kB", nullable=True),
    ]),
    struct("MaMethodResultChainRevision", "The chain's revision after the change", [
        field("value", "NcString", "The new revision"),
    ], parent="NcMethodResult"),
]

def param(name, type_name, desc, nullable=False, seq=False):
    return {"description": desc, "name": name, "typeName": type_name, "isNullable": nullable, "isSequence": seq, "constraints": None}

def method(level, index, name, result, desc, params):
    return {"description": desc, "id": {"level": level, "index": index}, "name": name, "resultDatatype": result, "parameters": params, "isDeprecated": False}

GAIN = num(-128.0, 12.0, 0.1)

strip = {
    "description": "Mordor Audio: one strip of a submixer (a channel, a master, a bus or a VCA) as a control surface sees it: its fader, mute and cue (its meter is in the submixer's MaSubmixerMeters, role <submixer>/meters). A property not in controls reads null and refuses a Set (PropertyReadOnly). The device's mixer is the truth: a Set moves the strip through the mixer's own control path, and every client sees the result. A VCA (kind Vca) is a fader and mute for its member strips: 0 channels, no sources, no entry in the meters' peaks",
    "classId": [1, 2, 0, 6], "name": "MaStrip", "fixedRole": None,
    "properties": [
        prop(3, 1, "kind", "MaStripKind", "Channel, master, bus or VCA"),
        prop(3, 2, "position", "NcUint16", "Its place among the strips of the same kind, in the mixer's own order (from 0)"),
        prop(3, 3, "channels", "NcUint16", "Its audio channels; 0 exactly for a VCA (it carries no sound: no sources, no entry in the meters' peaks)"),
        prop(3, 4, "label", "NcString", "The mixer's label for it (also its userLabel)"),
        prop(3, 5, "source", "NcString", "What is patched into it: the patch bay's wire names of its channels, comma separated, empty where nothing is", nullable=True),
        prop(3, 6, "gainDb", "NcFloat32", "The fader, dB (-128 = off). Reads the level it is going to (during a timed fade: the level now), to 0.1 dB", ro=False, nullable=True, constraints=GAIN),
        prop(3, 7, "faderLaw", "NcString", "A taper hint for a fader drawn on a screen (mxl-console: travel 0/.0625/.125/.25/.375/.5/.75/1 = -128/-60/-45/-30/-20/-10/0/+12 dB)", nullable=True),
        prop(3, 8, "mute", "NcBoolean", "Muted", ro=False, nullable=True),
        prop(3, 9, "cue", "NcBoolean", "Explicitly cued on the submixer's cue bus (a solo also cues, but is not this)", ro=False, nullable=True),
        prop(3, 10, "cuePfl", "NcBoolean", "Channels: true = cued before the fader (PFL), false = after it (AFL); kept for the next cue while not cued. Null where the strip has one cue point", ro=False, nullable=True),
        prop(3, 11, "solo", "NcBoolean", "Soloed (channels)", nullable=True),
        prop(3, 12, "controls", "NcString", "Which of gainDb, mute, cue, cuePfl, solo this strip has", seq=True),
        prop(3, 13, "sources", "MaStripSource", "What is patched into each of its channels; empty for a VCA", seq=True),
        prop(3, 14, "tags", "MaCategoryTag", "Its category tags, the mixer's own (a bank by category selects on them)", seq=True),
        prop(3, 15, "vcas", "NcString", "The VCAs it belongs to, their role paths within the submixer's block (strips/vca-0)", seq=True),
        prop(3, 16, "vcaGainDb", "NcFloat32", "The plain sum of its VCAs' faders, dB, not limited at the top (two at +12 = +24); -128 = one is off, or the sum is that low; a mute does not change it; null = in no VCA", nullable=True),
        prop(3, 17, "vcaMuted", "NcBoolean", "The mute of at least one of its VCAs is on (a VCA at off does not set it); null = in no VCA", nullable=True),
    ],
    "methods": [
        method(3, 1, "SetVcas", "NcMethodResult", "Sets the VCAs it belongs to, the whole list in one command, all or nothing. Refused when its list is no longer fromVcas (compared when the change is applied); a VCA named twice in vcas or fromVcas is invalid. Only channels and masters take it: a bus or a VCA answers invalid. A refusal's errorMessage is a fixed code, a colon and a sentence to show (stale: ..., vca-muted: ..., vca-off, vca-moving, fader-moving, over-limit, invalid; from the router locked-own and locked-other; on the GPU host also gain-loop and no-room). The answer comes when the change is applied or refused", [
            param("vcas", "NcString", "The VCAs it is to belong to, their role paths (strips/vca-0), in any order", seq=True),
            param("fromVcas", "NcString", "The list the change was made from, in any order: refused (stale) when the strip's list is no longer this one", seq=True),
            param("keepLevel", "NcBoolean", "true (keep the level): its own fader takes the difference at once, so nothing is heard; refused when a VCA joined or left is muted, off or moving, its own fader is moving, or it would need more than +12 dB. false (keep the fader): its own fader stays and the level changes over a ramp")]),
    ],
    "events": [],
}

submixer = {
    "description": "Mordor Audio: what one submixer offers (its sections and where they are) and its cue settings. Found with FindMembersByClassId; a section that is not listed does not exist",
    "classId": [1, 2, 0, 7], "name": "MaSubmixer", "fixedRole": None,
    "properties": [
        prop(3, 1, "interfaceVersion", "NcUint16", "The version of this interface (1)"),
        prop(3, 2, "submixerId", "NcString", "The submixer's id in its device"),
        prop(3, 3, "label", "NcString", "The submixer's label"),
        prop(3, 4, "sections", "MaSubmixerSection", "Its sections", seq=True),
        prop(3, 5, "cueExclusive", "NcBoolean", "A new cue replaces the others (else they sum)", ro=False, nullable=True),
        prop(3, 6, "cueSoloPfl", "NcBoolean", "A solo cues before the fader (else after it)", ro=False, nullable=True),
    ],
    "methods": [],
    "events": [],
}

listen = {
    "description": "Mordor Audio: a submixer's listen (monitor) output: level, dim, cut, mono and whether a cue takes it. Its source select is the submixer's monitor matrix. Not a BCP-008 monitor",
    "classId": [1, 2, 0, 8], "name": "MaListenOutput", "fixedRole": None,
    "properties": [
        prop(3, 1, "levelDb", "NcFloat32", "Its level, dB", ro=False, constraints=num(-60.0, 12.0, 0.1)),
        prop(3, 2, "dim", "NcBoolean", "Dimmed", ro=False),
        prop(3, 3, "dimDb", "NcFloat32", "How far a dim lowers it, dB", ro=False, constraints=num(-60.0, 0.0, 0.1)),
        prop(3, 4, "cut", "NcBoolean", "Cut (silent)", ro=False),
        prop(3, 5, "mono", "NcBoolean", "Summed to mono", ro=False),
        prop(3, 6, "cueInterrupt", "NcBoolean", "A cue takes the output while anything is cued", ro=False),
    ],
    "methods": [],
    "events": [],
}

meters = {
    "description": "Mordor Audio: the meters of one submixer's strips in one object (a controller subscribes to it alone for meters, and to the strips for their controls: no meter traffic on a strip). Its peaks change at most rateHz times a second, and only when a value changed. The submixer lists it as its meters section",
    "classId": [1, 2, 0, 9], "name": "MaSubmixerMeters", "fixedRole": None,
    "properties": [
        prop(3, 1, "peaks", "MaStripPeak", "Each strip's peak since the last report, in the strips' order (channels, masters, buses); a strip that came or went shows at the next report", seq=True),
        prop(3, 2, "rateHz", "NcUint16", "Reports per second at most (the device's setting)"),
    ],
    "methods": [],
    "events": [],
}

REVISION = param("revision", "NcString", "Refused (Conflict) when the chain is no longer at this revision; null: the last change wins", nullable=True)

chain = {
    "description": "Mordor Audio: the processing chain of one strip (a channel or a master; a bus has none), its own object beside the strip (a bank of faders receives no chain data). Role <submixer>/chains/<the strip's role>. A command is checked whole and changes nothing when refused (ParameterError naming the step and the field, Conflict for an old revision, Locked, or BadOid when the strip is gone)",
    "classId": [1, 2, 0, 10], "name": "MaStripChain", "fixedRole": None,
    "properties": [
        prop(3, 1, "strip", "NcString", "The strip's role path within the submixer's block (strips/ch-3)"),
        prop(3, 2, "revision", "NcString", "Changes with every change of the chain, and at every start of the mixer"),
        prop(3, 3, "stages", "MaChainStage", "The chain in processing order", seq=True),
        prop(3, 4, "maxStages", "NcUint16", "The most steps a command may leave in the chain (the engine's own limit is 16)"),
        prop(3, 5, "kinds", "NcString", "The step kinds a command may add", seq=True),
        prop(3, 6, "models", "NcString", "The sound models a command may choose, kind/model (dynamics/glue); empty: clean only", seq=True),
        prop(3, 7, "maxDynamicBands", "NcUint16", "Dynamic EQ bands allowed over the whole chain"),
        prop(3, 8, "maxEqBands", "NcUint16", "Bands allowed per EQ step"),
    ],
    "methods": [
        method(3, 1, "SetChain", "MaMethodResultChainRevision", "The whole chain in one command (add, remove, reorder, paste, A/B, undo): the wanted steps in processing order", [
            param("stages", "MaChainStageWanted", "The wanted steps, in processing order", seq=True), REVISION]),
        method(3, 2, "SetStage", "MaMethodResultChainRevision", "Changes the given fields of one step (a knob being turned)", [
            param("id", "NcUint32", "The step"), param("params", "NcString", "The fields to set: a JSON object, at most 4 kB"), REVISION]),
    ],
    "events": [],
}

for cls in (strip, submixer, listen, meters, chain):
    with open(f"classes/{'.'.join(map(str, cls['classId']))}.json", "w") as f:
        json.dump(cls, f, indent=2); f.write("\n")
for d in datatypes:
    with open(f"datatypes/{d['name']}.json", "w") as f:
        json.dump(d, f, indent=2); f.write("\n")
print(5, "classes,", len(datatypes), "datatypes")
