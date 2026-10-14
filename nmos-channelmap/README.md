# nmos-channelmap

NMOS IS-08 (Audio Channel Mapping) v1.0 for MXL functions: one implementation of the API, its
validation and a persisted map, over a function's own inputs and outputs. It follows the contract
proposal C-AUD-* (mxl-orchestrator `PROPOSAL-2026-10-12-AUDIO-CHANNEL-MAPPING.md`).

## Use

A function implements `Device`:

| Method | Returns / does |
|---|---|
| `inputs()` | Its inputs: a parent (one of its receivers, for post-RX; or a source), the channel labels, reordering / block size. |
| `outputs()` | Its outputs: a pool its processing reads (`source_id: None`, post-RX) or one of its own sources (pre-TX); its channels; the inputs that may feed it (`None`: any). |
| `apply(map)` | Makes a validated, complete map live, at its next period boundary, never mid-period. An error refuses the activation. |
| `current()` *(optional)* | The map, when the function owns it (its own state file, another control surface). It is then always the truth, and the crate keeps no file. |

Then:

```rust
let map = nmos_channelmap::ChannelMap::new(Arc::new(MyDevice { .. }), Some("/config/is08.json".into()));
let app = app.merge(map.clone().router());                         // /x-nmos/channelmapping/v1.0/...
if let Some(c) = map.control("http://10.0.0.7:9090") { /* push into the IS-04 device.controls */ }
map.set("pool", 3, Some(("input-1".into(), 0)))?;                // the function's own UI
```

## What the crate does

- **The API:**
  - every resource answers with and without its trailing slash;
  - `io`, inputs and outputs with their parts, and `map/active` (also per output);
  - `map/activations`: immediate, and scheduled relative or absolute (TAI), listed and
    cancellable.
- **Validation:** a whole action is checked before anything changes: the output, the output
  channel, the input, whether the input may feed that output, the input channel.
- **Persistence** (when the crate keeps the map):
  - an atomic write (temporary file, fsync, rename);
  - restored and applied at start, refitted to the outputs as they are now;
  - an unreadable file is set aside as `.corrupt`.
- **Discovery:** `control()` gives the `cm-ctrl/v1.0` entry only while there are outputs. An
  advertised IS-08 with nothing to map is a C-AUD-3 failure.

## Users

- mxl-audiomixer (`engine/src/nmos/is08.rs`): the input grid onto the app input grid; the mixer owns
  the map.

Planned: the intercom monitoring service and listen gateway, the intercom mixer (a view of the
core's configuration), mxl-audio-meter, the 2110 bridge's map code.

`cargo test -p nmos-channelmap` (8 tests).
