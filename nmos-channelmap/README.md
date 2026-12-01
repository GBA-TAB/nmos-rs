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
| `capacity(output)` *(optional)* | An elastic output's capacity: it may be mapped past its current width up to that many channels, and `apply` grows it (the 2110 bridge's send streams). |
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

## The descriptor block

`ChannelMap::descriptor()` returns the `channelMapping` block the contract asks for in a function's
descriptor (`C-AUD-7`):

```json
{"side": "post-rx", "inputs": 2, "outputs": 1, "slots": 16, "api": "/x-nmos/channelmapping/v1.0/"}
```

It is derived from the device as it is now. The side is read from the outputs: no source is
post-RX, a source is pre-TX, and a mix of the two is both. A function puts it in its descriptor
part: `json!({ "channelMapping": map.descriptor(), ... })`.

## The mapped reader (not in this repo)

It needs libmxl, so it did not move to nmos-rs with this crate (the `reader` feature is gone here).
It stays with the MXL fork (GBA-TAB/mxl), to become the crate `nmos-channelmap-reader` there.

The read side of a post-RX map: `MappedReader::new(&picks)`, one `(flow, channel)` or none
per channel the function processes.
- **One read per distinct flow, per block.** All flows are read at the same index, so the channels
  stay aligned (one MXL clock per domain).
- **Silence, never an error,** for:
  - an unmapped channel;
  - a channel its flow lacks (C-AUD-5);
  - an absent flow, opened again each second.
- **A writer restart is followed.** A re-created flow (`FlowInvalid`, or a head still for 2 s) is
  opened again.
- **The timing stays the function's.** `poll()` gives the slowest open head. `read()` and
  `read_blocking()` read the block up to the index the function chooses.

Users: mxl-audio-meter (mapped slots), the Intercom WebRTC gateway (monitor legs). The intercom mixer
and the audiomixer keep their own adaptive readers for now; they are the candidates for the next
step.

## Users

- mxl-audiomixer (`engine/src/nmos/is08.rs`): the input grid onto the app input grid; the mixer owns
  the map.
- Intercom listen gateway (`listen_is08.rs`): listeners' ears; intercom-monitor (`monitor_is08.rs`):
  station monitors' channels.
- mxl-audio-meter (`nmos/is08.rs`): what each slot meters.
- mxl-2110-bridge (`srt-2110-gateway`, pre-TX): its send streams, elastic (`capacity`).

`cargo test -p nmos-channelmap`. The reader's test against a tmpfs domain went with the reader.
