#!/usr/bin/env python3
"""Generates the Mordor Audio MaMatrix class and its datatypes (docs: Intercom docs/xy-model.md,
"NMOS" and "Vendor: Mordor Audio"). Run from this directory; the JSON files are what the class
manager serves (spec_files.rs)."""
import json, os

def prop(level, index, name, type_name, desc, ro=True, nullable=False, seq=False):
    return {"description": desc, "id": {"level": level, "index": index}, "name": name, "typeName": type_name,
            "isReadOnly": ro, "isNullable": nullable, "isSequence": seq, "isDeprecated": False, "constraints": None}

def field(name, type_name, desc, nullable=False, seq=False):
    return {"description": desc, "name": name, "typeName": type_name, "isNullable": nullable, "isSequence": seq, "constraints": None}

def param(name, type_name, desc, nullable=False, seq=False):
    return {"description": desc, "name": name, "typeName": type_name, "isNullable": nullable, "isSequence": seq, "constraints": None}

def struct(name, desc, fields, parent=None):
    return {"description": desc, "name": name, "type": 2, "fields": fields, "parentType": parent, "constraints": None}

def enum(name, desc, items):
    return {"description": desc, "name": name, "type": 3, "items": [{"description": d, "name": n, "value": v} for v, (n, d) in enumerate(items)], "constraints": None}

def result(name, type_name, desc, seq=False):
    return struct(name, desc, [field("value", type_name, desc, seq=seq)], "NcMethodResult")

COMMON = [
    field("channels", "NcUint32", "Audio channels it carries", nullable=True),
    field("layout", "NcString", "Its channel layout (2.0, 5.1, an ADM reference)", nullable=True),
    field("group", "NcString", "Rows or columns with the same group fold into one", nullable=True),
    field("active", "NcBoolean", "Signal present now", nullable=True),
    field("child", "NcString", "The matrix one level down (a matrixId)", nullable=True),
    field("owner", "NcString", "Whose signal it is (a panel, a guest, an endpoint): a row and a column with the same owner are the own signal (mix-minus)", nullable=True),
    field("domain", "NcString", "The MXL domain the signal lives in, when it is not the matrix's own", nullable=True),
    field("function", "NcString", "The media function that produces (a row) or consumes (a column) it, when it is not this matrix's", nullable=True),
]

datatypes = [
    enum("MaMatrixScope", "Who owns the matrix", [("Endpoint", "A device or remote endpoint"), ("Pod", "One media function (a mixer, an intercom core, a gateway)"), ("Facility", "The facility router")]),
    enum("MaMatrixColumnKind", "What a crosspoint in the column does", [
        ("Select", "Takes exactly one row: a new one replaces the previous (IS-05, a listener)"),
        ("Sum", "Adds any number of rows, each with its own gain (a mix, a bus, a send)"),
        ("Map", "One channel of a destination taking one channel of a source (IS-08, a patch)")]),
    enum("MaMatrixPointMode", "How a crosspoint stays", [
        ("Latch", "Until changed"), ("Momentary", "While held (a talk key)"),
        ("Fixed", "Part of the definition: never changed over control"), ("Follow", "Follows another crosspoint")]),
    struct("MaMatrixRow", "A source of the matrix", [
        field("id", "NcString", "Stable across restarts"),
        field("label", "NcString", "What a grid shows"),
        field("detail", "NcString", "A second line", nullable=True),
        field("kind", "NcString", "sender, flow, channel, talker, app, device, ... (the icon and the drill-down)"),
    ] + COMMON),
    struct("MaMatrixColumn", "A destination of the matrix", [
        field("id", "NcString", "Stable across restarts"),
        field("label", "NcString", "What a grid shows"),
        field("detail", "NcString", "A second line", nullable=True),
        field("columnKind", "MaMatrixColumnKind", "What a crosspoint in it does"),
        field("resource", "NcString", "receiver, track, bus, mix, send, device, ...", nullable=True),
    ] + COMMON),
    struct("MaMatrixChannelPair", "One channel of the row into one channel of the column", [
        field("source", "NcUint32", "The row's channel, from 0"),
        field("destination", "NcUint32", "The column's channel, from 0")]),
    struct("MaMatrixPoint", "A crosspoint that exists (on, or kept silent)", [
        field("row", "NcString", "The row's id"),
        field("column", "NcString", "The column's id"),
        field("on", "NcBoolean", "Always true for a listed crosspoint"),
        field("gainDb", "NcFloat64", "Its gain in a sum column; null: none (or silent)", nullable=True),
        field("silent", "NcBoolean", "Kept, at -inf dB"),
        field("channels", "MaMatrixChannelPair", "Picked channels; null: the whole row", nullable=True, seq=True),
        field("mode", "MaMatrixPointMode", "How it stays"),
        field("owner", "NcString", "Who made it (key:<panel>/<control>, role:<name>, pod:<who>, facility:<who>)"),
        field("locked", "NcBoolean", "Only its owner (or above) may change it"),
        field("provenance", "NcString", "Why it exists, in words"),
        field("state", "NcString", "ok, pending, loop, no-signal or refused:<reason>")]),
    struct("MaMatrixSetPoint", "A crosspoint to change", [
        field("row", "NcString", "The row's id"),
        field("column", "NcString", "The column's id"),
        field("on", "NcBoolean", "Make it (true) or remove it (false)"),
        field("gainDb", "NcFloat64", "The gain to set; null: as it is", nullable=True),
        field("silent", "NcBoolean", "true: kept at -inf dB; null: as gainDb says", nullable=True),
        field("channels", "MaMatrixChannelPair", "Picked channels; null: as it is", nullable=True, seq=True),
        field("mode", "MaMatrixPointMode", "null: as it is (Latch for a new crosspoint)", nullable=True),
        field("locked", "NcBoolean", "null: as it is", nullable=True)]),
    struct("MaMatrixPointRef", "A crosspoint by its row and column", [
        field("row", "NcString", "The row's id"), field("column", "NcString", "The column's id")]),
    struct("MaMatrixEdge", "A path inside the device that is not a crosspoint (for loop detection)", [
        field("from", "NcString", "A column's id"), field("to", "NcString", "A row's id"),
        field("tapped", "NcBoolean", "Carries audio (false: a dependency only)")]),
    struct("MaMatrixSetResult", "What SetPoints did", [
        field("version", "NcUint64", "The matrix's version after it"),
        field("points", "MaMatrixPoint", "The crosspoints as the device now holds them", seq=True),
        field("removed", "MaMatrixPointRef", "The crosspoints removed", seq=True),
        field("warning", "NcString", "loop: nothing was applied; send it again with confirmToken", nullable=True),
        field("path", "NcString", "The loop's path", nullable=True, seq=True),
        field("confirmToken", "NcString", "Confirms this very change", nullable=True)]),
    struct("MaMatrixPointsChangedEventData", "The crosspoints that changed, with the new version", [
        field("version", "NcUint64", "The matrix's version"),
        field("points", "MaMatrixPoint", "Made or changed", seq=True),
        field("removed", "MaMatrixPointRef", "Removed", seq=True)]),
    struct("MaMatrixMaster", "A sum column's master: its output is the sum of its crosspoints times the master gain, silent while muted", [
        field("column", "NcString", "The column's id"),
        field("gainDb", "NcFloat64", "The master gain, within rules.gain_range; at or below the range's floor the column is silent, as when muted"),
        field("mute", "NcBoolean", "Silences the column; its crosspoints and gainDb are kept")]),
    struct("MaMatrixSetMaster", "A master to change", [
        field("column", "NcString", "The column's id"),
        field("gainDb", "NcFloat64", "The gain to set; null: as it is", nullable=True),
        field("mute", "NcBoolean", "null: as it is", nullable=True)]),
    struct("MaMatrixSetMastersResult", "What SetMasters did", [
        field("version", "NcUint64", "The matrix's version after it"),
        field("masters", "MaMatrixMaster", "The masters changed, as the device now holds them", seq=True)]),
    struct("MaMatrixMastersChangedEventData", "The masters that changed, with the new version", [
        field("version", "NcUint64", "The matrix's version"),
        field("masters", "MaMatrixMaster", "Changed", seq=True)]),
    result("MaMethodResultMatrixPoints", "MaMatrixPoint", "Crosspoints", seq=True),
    result("MaMethodResultMatrixRows", "MaMatrixRow", "Rows", seq=True),
    result("MaMethodResultMatrixColumns", "MaMatrixColumn", "Columns", seq=True),
    result("MaMethodResultMatrixSet", "MaMatrixSetResult", "What SetPoints did"),
    result("MaMethodResultMatrixSetMasters", "MaMatrixSetMastersResult", "What SetMasters did"),
]

cls = {
    "description": "Mordor Audio: a crosspoint matrix (routing, mixing, intercom, monitoring) as one model - rows, columns (select, sum or map), crosspoints with owner, lock, mode and gain. Its rules (locks, rights, loops, mix-minus) are the device's: SetPoints is refused as the device's own protocol would refuse it. Intercom docs/xy-model.md",
    "classId": [1, 2, 0, 1],
    "name": "MaMatrix",
    "fixedRole": None,
    "properties": [
        prop(3, 1, "matrixId", "NcString", "The matrix's id, unique in the facility (<function>/<name>)"),
        prop(3, 2, "scope", "MaMatrixScope", "Who owns it"),
        prop(3, 3, "version", "NcUint64", "Incremented by every change"),
        prop(3, 4, "rows", "MaMatrixRow", "The sources", seq=True),
        prop(3, 5, "columns", "MaMatrixColumn", "The destinations", seq=True),
        prop(3, 6, "points", "MaMatrixPoint", "The crosspoints that exist; changed with SetPoints", seq=True),
        prop(3, 7, "edges", "MaMatrixEdge", "The device's internal paths; null: not declared", nullable=True, seq=True),
        prop(3, 8, "rules", "NcString", "The matrix's rules (exclude_self, exclusive_rows, gain_range, ...) as JSON, as the XY protocol carries them"),
        prop(3, 9, "xyEndpoint", "NcUri", "The device's XY protocol endpoint (windows over large matrices, meters, salvos)", nullable=True),
        prop(3, 10, "masters", "MaMatrixMaster", "The sum columns' masters (gain and mute on top of their crosspoints); changed with SetMasters; null: the matrix has none", nullable=True, seq=True),
    ],
    "methods": [
        {"description": "The crosspoints, optionally only those of some rows or columns", "id": {"level": 3, "index": 1}, "name": "GetPoints",
         "resultDatatype": "MaMethodResultMatrixPoints", "parameters": [
             param("rows", "NcString", "Only these rows' crosspoints; null: all", nullable=True, seq=True),
             param("columns", "NcString", "Only these columns' crosspoints; null: all", nullable=True, seq=True)], "isDeprecated": False},
        {"description": "Changes crosspoints as one change, checked whole: refused by a lock (Locked), a newer version (Conflict) or a rule (ParameterError, the rule in errorMessage); a loop is a warning to confirm", "id": {"level": 3, "index": 2}, "name": "SetPoints",
         "resultDatatype": "MaMethodResultMatrixSet", "parameters": [
             param("points", "MaMatrixSetPoint", "The crosspoints to change", seq=True),
             param("ifVersion", "NcUint64", "Refused when the matrix is no longer at this version", nullable=True),
             param("confirmToken", "NcString", "A loop warning's token: the same change, confirmed", nullable=True)], "isDeprecated": False},
        {"description": "The rows", "id": {"level": 3, "index": 3}, "name": "GetRows", "resultDatatype": "MaMethodResultMatrixRows", "parameters": [], "isDeprecated": False},
        {"description": "The columns", "id": {"level": 3, "index": 4}, "name": "GetColumns", "resultDatatype": "MaMethodResultMatrixColumns", "parameters": [], "isDeprecated": False},
        {"description": "Changes masters as one change, checked whole and refused as SetPoints is (Locked, Conflict, ParameterError for an unknown column or a rule such as gain_range, the rule in errorMessage); it increments the same version as SetPoints. Refused (MethodNotImplemented) when masters is null", "id": {"level": 3, "index": 5}, "name": "SetMasters",
         "resultDatatype": "MaMethodResultMatrixSetMasters", "parameters": [
             param("masters", "MaMatrixSetMaster", "The masters to change; the others stay as they are", seq=True),
             param("ifVersion", "NcUint64", "Refused when the matrix is no longer at this version", nullable=True)], "isDeprecated": False},
    ],
    "events": [
        {"description": "Crosspoints were made, changed or removed", "id": {"level": 3, "index": 1}, "name": "PointsChanged",
         "eventDatatype": "MaMatrixPointsChangedEventData", "isDeprecated": False},
        {"description": "Masters were changed", "id": {"level": 3, "index": 2}, "name": "MastersChanged",
         "eventDatatype": "MaMatrixMastersChangedEventData", "isDeprecated": False},
    ],
}

with open("classes/1.2.0.1.json", "w") as f:
    json.dump(cls, f, indent=2); f.write("\n")
for d in datatypes:
    with open(f"datatypes/{d['name']}.json", "w") as f:
        json.dump(d, f, indent=2); f.write("\n")
print(len(datatypes), "datatypes")
