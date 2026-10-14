# xy-matrix

The XY model as code: one matrix schema for every place where someone decides what goes where.
That covers the facility router, a pod's channel maps and mixes, the intercom, a remote listener,
and a Mac at home. The design is Intercom `docs/xy-model.md`; this crate is its step 2.

The crate keeps no state and does no I/O. A node does three things itself:
- it holds its matrices;
- it serves the protocol on its own WebSocket;
- it makes an applied change live through its own engine.

## What it gives

| Item | What it is |
|---|---|
| `Matrix`, `Row`, `Column`, `Point`, `Edge`, `Rules` | The wire form (JSON). An empty or default field is left out. `gain_db` is a number, `null` (unity) or `"-inf"` (muted but kept). |
| `Matrix::apply(&Set, &Actor, Context)` | A change, applied whole or not at all. The result is `Applied(Delta)`, `Warn { path, confirm_token }` or `Refused(Refusal)`. |
| `Matrix::recall(&Salvo, ...)` | A salvo's points, applied as one change. Each point's provenance names the salvo. |
| `upsert_row` / `remove_row`, `upsert_column` / `remove_column` | Changes to the node's own definition, each as a `Delta`. |
| `Matrix::apply_delta` | The subscriber's side. A missing version returns a `Gap`: ask for a new snapshot. |
| `Matrix::window(&View)`, `Matrix::delta_for` | The part of a matrix a grid shows, and the deltas cut to that part. |
| `Graph` | The audio graph. `add_matrix` adds a matrix's part; `link` joins the levels; `cycle_with(from, to)` gives the path a new edge would close. |
| `ClientMsg`, `NodeMsg`, `Reply` | The protocol's messages, tagged by `type`. |
| `Placement`, `Phase` | Where a pod's matrix runs: its media function (the identity that survives a repod), pod, node, MXL domain, and its lifecycle (`running`, `pending`, `moving`, `suspended`, `gone`). `Matrix::set_placement` is the cluster's side and returns a `Delta`. |
| `Budget`, `Matrix::load` | What the pod may spend on its points (its CPU, from the pod definition), with each kind of point's price; `load` gives `(cost, capacity)`. |
| `Matrix::ns` | How the matrix's ids are qualified in the facility graph: its media function, never its pod name or host. |
| `affinity`, `move_impact` | The cluster's questions: which functions exchange how much audio (what to co-locate), and what moving one to another MXL domain breaks or joins. |

## How a `set` is checked

The checks run in this order. The first one that fails refuses the whole set, and the matrix does
not change.

1. **`if_version`:** it must match the matrix's version (`version`).
2. **The actor's level:** it must be the matrix's scope or a level above it (`level`). A level
   below sends a request instead.
3. **The pod's phase:** a deleted pod takes nothing (`gone`). A pod that is not running (pending,
   moving, suspended) takes only the facility's changes, staged as `pending` until the pod is
   back (`unavailable` for anyone else).
4. **Each point:**
   - its row and column must exist (`unknown`);
   - a fixed column or a fixed point is never changed over the protocol (`fixed`);
   - a locked point changes only for its owner's level or a level above it (`locked`); the
     owner's level is `facility:`, `pod:` or `user:`, and `role:`, `key:` and `auto` work at the
     matrix's own level;
   - a protected row is never switched off or muted (`rule:no_mute`);
   - a row and a column with the same `owner` never meet when `exclude_self` is on
     (`rule:exclude_self`, mix-minus);
   - a gain must stay at or above the floor (`rule:min_gain_db`) and within the owner's range
     (`rule:gain_range`); an admin may go beyond the range;
   - map channel pairs must fit the row's and the column's channel counts (`channels`);
   - a `map` point (post-RX, shared memory) must stay within one MXL domain (`domain`): the row's
     own domain, else the matrix's. A `select` may cross domains (a receiver with a network leg).
5. **What a point displaces.**
   - `select` and `map` columns take one row each.
   - A `sum` column clears the other rows when an exclusive row is on (either way round).
   - A `sum` column keeps one row per `exclusive_in_column` pattern.
   - A displaced point is checked like a changed one: its lock, `fixed`, `no_mute`.
6. **`max_points`** per column (`rule:max_points`).
7. **The budget** (`rule:budget`): the points' cost must stay within the pod's capacity. A change
   that lowers the cost always passes, so a pod whose budget was lowered can be brought back
   under it.
8. **Loops.** The check builds a graph from three sources: the context's graph (the rest of the
   facility, qualified by `ns`), the internal edges that are tapped, and the existing points. It
   then adds the set's new points one at a time.
   - A point that closes a cycle gives a `Warn` with the path and a token.
   - Sending the same set again with that token applies it, and the point is marked `loop`.
   - The token is tied to the same change at the same version.
   - With `loop_policy: refuse`, the set is refused with `loop` and the path.

An applied change gives the matrix exactly one new version. A set that changes nothing returns an
empty delta and keeps the version.

## Use

```rust
let out = matrix.apply(&set, &Actor::new("facility:router", Scope::Facility), Context { graph: Some(&facility_graph), ns: Some("caspar-listen") });
let reply = NodeMsg::Reply(Reply::new(&set.id, &out));
if let Outcome::Applied(d) = &out { if !d.is_empty() { engine.make_live(&matrix); broadcast(NodeMsg::Delta(d.clone())); } }
```

## Tests

`cargo test -p xy-matrix` covers:
- select, sum and map columns;
- the exclusive rules, `exclude_self`, locks and levels, `fixed`, gains, `no_mute`, `max_points`;
- loops: the Mac case of the doc, with a tapped and an untapped return, a refusing matrix, and a
  set that closes a loop within itself;
- salvos, deltas and gaps, `if_version`, windows;
- the doc's JSON example, which reads in and writes back unchanged;
- pods: staged changes while a pod moves and their activation on the new host, `gone`, domains,
  the budget, the namespace by media function, `affinity` and `move_impact` on a caspar-like
  set of pods;
- the protocol's messages.

## The web component

`web/xy-matrix.js`, also available as `xy_matrix::WEB_COMPONENT`, is `<xy-matrix>`: the grid for
pages without a framework. A node serves it next to its socket (the listen gateway: `/xy/xy-matrix.js`
and the page `/xy`), so a page always gets the version that speaks its protocol.

```html
<xy-matrix src="ws://host/api/v1/xy?who=me" me="facility:me" meters></xy-matrix>
<script src="xy/xy-matrix.js"></script>
```

Without `src`, it sends through the page: it emits `xy-send` events, and the page passes the
node's messages back with `el.receive(msg)`.

**What it does**, following the doc's frontend section:
- **Cells** show their state: on; a gain bar on `sum` columns (none at 0 dB); muted (×); a pulse
  while momentary; pending (dashed); locked (amber, padlock); set by someone else (a dot in the
  owner's colour); covered by a rule (`exclude_self`, an exclusive row: dimmed); a loop or a refusal
  (red).
- **Headers** show each row's signal dot and level meters (`meters`).
- **Mouse:** a click toggles (in lock mode it locks or unlocks). A drag paints one row onto a range
  of columns; Shift-drag paints a diagonal.
- **Keyboard:** arrows move, Space toggles, `+` and `-` change the gain, Enter emits `xy-open`
  with the child matrix.
- **Filter:** by name or id, and "active only".
- **Lists:** a header opens its list beside the grid: what feeds this destination, or where this
  source goes, with each point's owner and provenance.
- **Replies:** a loop warning offers "Apply anyway" (it sends the confirm token). A refusal names
  its reason.
- **Version gaps:** a missing version subscribes again.

**Scale:** the grid is drawn on a canvas, only the visible part, from points indexed by row. Below
6 px a cell, blocks are drawn with how many points they hold. Measured in headless Chromium,
4096 × 4096 with 50 000 points: 2.7 ms the slowest frame while scrolling, 2.6 ms zoomed out.

**Not yet:**
- folding groups (a stereo pair as one row);
- server-side windows: a view subscription needs the total counts, which the protocol does not
  carry yet.
