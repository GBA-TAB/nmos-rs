#!/usr/bin/env python3
"""Generates the house extension of the BCP-008 monitors for a leg on a foreign clock (W-983, rule E4 of
~/DEV/staged/foreign-clock/EDGE-RULE.md, HOUSE-SIGNALLING v1 "Foreign clock at the edge", 2027-01-01):

- the datatypes MaForeignClockState (enum) and MaForeignClock (struct: state, ppm, drops, repeats);
- the property foreignClock, 5p7, in the audio monitors MaAudioReceiverMonitor / MaAudioSenderMonitor
  (1.2.2.1.0.1 / 1.2.2.2.0.1; their 5p1-5p6 are kept as they are);
- the monitors MaStreamReceiverMonitor / MaStreamSenderMonitor (1.2.2.1.0.2 / 1.2.2.2.0.2): a stream that
  isn't audio (video, data, any RTP), with foreignClock at the same id, 5p7 (5p1-5p6 unused), so a
  controller reads one id on every Ma monitor.

Run from this directory; the JSON files are what the class manager serves (spec_files.rs)."""
import json

def prop(level, index, name, type_name, desc, ro=True, nullable=False, seq=False):
    return {"description": desc, "id": {"level": level, "index": index}, "name": name, "typeName": type_name,
            "isReadOnly": ro, "isNullable": nullable, "isSequence": seq, "isDeprecated": False, "constraints": None}

def field(name, type_name, desc, nullable=False):
    return {"name": name, "typeName": type_name, "isNullable": nullable, "isSequence": False, "description": desc, "constraints": None}

def write(path, value):
    with open(path, "w") as f:
        f.write(json.dumps(value, indent=2) + "\n")

STATE = {
    "description": "How an edge follows a source on another clock than the plant's (W-983 E4)",
    "name": "MaForeignClockState",
    "type": 3,
    "items": [
        {"description": "Tracking the source: its drift corrected (resampler or frame sync), no slip in the last 10 s", "name": "Following", "value": 0},
        {"description": "No source to follow (no input, or buffering after a dry spell): the correction is held", "name": "Holding", "value": 1},
        {"description": "A drop or repeat in the last 10 s, or the correction (fill) out of range: the monitor is degraded with the reason \"foreign clock slip\"", "name": "Slipping", "value": 2},
    ],
    "constraints": None,
}

FOREIGN_CLOCK = {
    "description": "The follow state of an edge that takes a source on another clock into the plant (W-983 E4; the monitor's synchronization stays NotUsed for the source side)",
    "name": "MaForeignClock",
    "type": 2,
    "constraints": None,
    "parentType": None,
    "fields": [
        field("state", "MaForeignClockState", "following, holding or slipping"),
        field("ppm", "NcFloat64", "The source's clock against the plant's, ppm (positive: the source runs fast); null while not known yet", nullable=True),
        field("drops", "NcUint64", "Slips that dropped source time (a backlog or an overflow dropped, a re-anchor forward), since the edge started"),
        field("repeats", "NcUint64", "Slips that repeated or inserted time (a re-anchor backward, a frame repeated), since the edge started"),
    ],
}

PROP = prop(5, 7, "foreignClock", "MaForeignClock",
            "W-983 E4: how this leg's edge follows a source on a foreign clock (house extension, MS-05-02 modelled); "
            "null when the leg has no foreign clock (a plant-locked source, or no edge here). Notified on a change",
            nullable=True)

def with_prop(path):
    c = json.load(open(path))
    c["properties"] = [p for p in c["properties"] if p["name"] != PROP["name"]] + [PROP]
    write(path, c)

STREAM = [
    ([1, 2, 2, 1, 0, 2], "MaStreamReceiverMonitor", "A receiver monitor (BCP-008-01) for a stream that isn't audio (video, data, any RTP), with the house extensions: foreignClock"),
    ([1, 2, 2, 2, 0, 2], "MaStreamSenderMonitor", "A sender monitor (BCP-008-02) for a stream that isn't audio (video, data, any RTP), with the house extensions: foreignClock"),
]

if __name__ == "__main__":
    write("datatypes/MaForeignClockState.json", STATE)
    write("datatypes/MaForeignClock.json", FOREIGN_CLOCK)
    for path in ["classes/1.2.2.1.0.1.json", "classes/1.2.2.2.0.1.json"]:
        with_prop(path)
    for class_id, name, desc in STREAM:
        write("classes/" + ".".join(map(str, class_id)) + ".json",
              {"description": desc, "classId": class_id, "name": name, "fixedRole": None, "properties": [PROP], "methods": [], "events": []})
