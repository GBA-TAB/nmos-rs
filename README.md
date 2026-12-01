# nmos-rs

Three pure-Rust NMOS crates. None of them needs libmxl.

| Crate | What it is |
|---|---|
| `nmos-ncp` | The device side of NMOS IS-12 (NMOS Control Protocol) with MS-05-02 and the BCP-008 monitors: an app's receivers and senders report their health, with per-channel audio presence. The vendored class and datatype files are in `nmos-ncp/spec/`. |
| `nmos-channelmap` | NMOS IS-08 (Audio Channel Mapping): the API, validation, scheduled activations and a persisted map, over a function's own inputs and outputs. |
| `xy-matrix` | The XY model: one matrix schema for routing, mixing, intercom and monitoring. `nmos-ncp` depends on it. |

## Where they came from

They were `rust/nmos-ncp`, `rust/nmos-channelmap` and `rust/xy-matrix` in GBA-TAB/mxl, extracted with
their history at commit a63b9b8. The source is unchanged, with one exception: nmos-channelmap's
`reader` feature (the mapped MXL reader) needs libmxl, so it stayed with the MXL fork.

## Using them

Use a git dependency with `rev =`. Take all three crates from the same rev, through the root
`[workspace.dependencies]`: with two revs, nmos-ncp's xy-matrix and a direct xy-matrix dependency
become two different types.

```toml
[workspace.dependencies]
nmos-ncp = { git = "https://github.com/GBA-TAB/nmos-rs", rev = "<sha>" }
nmos-channelmap = { git = "https://github.com/GBA-TAB/nmos-rs", rev = "<sha>" }
xy-matrix = { git = "https://github.com/GBA-TAB/nmos-rs", rev = "<sha>" }
```

A member crate then has `nmos-ncp.workspace = true`.

## Editing across repos

To build a consumer against a local checkout of nmos-rs, put a patch in the consumer's
`.cargo/config.toml`. It's local only: never commit it.

```toml
[patch."https://github.com/GBA-TAB/nmos-rs"]
nmos-ncp = { path = "../nmos-rs/nmos-ncp" }
nmos-channelmap = { path = "../nmos-rs/nmos-channelmap" }
xy-matrix = { path = "../nmos-rs/xy-matrix" }
```

## Licence

Apache-2.0, see `LICENSE.txt`.
