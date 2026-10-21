// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

// <xy-matrix>: one XY matrix as a grid (Intercom docs/xy-model.md, "The frontend"), no framework,
// no build step. The same schema and messages as the crate (xy_matrix::WEB_COMPONENT serves this
// file); the node answers every set, nothing here checks a rule beyond showing it.
//
//   <xy-matrix src="ws://host/api/v1/xy?who=me" meters></xy-matrix>   its own WebSocket
//   <xy-matrix></xy-matrix> + el.receive(msg) / 'xy-send' events          the page's transport
//
// Colours: the page may set --xy-bg, --xy-fg, --xy-line, --xy-head, --xy-on, --xy-lock, --xy-loop,
// --xy-pending, --xy-dim on the element (they win over the component's own light / dark defaults),
// and --xy-matrix (swap badges and the outline of a header whose channels a map moved).
//
// Decorations (channel identity, Intercom docs/xy-model.md): a page may hand
// `decorate({rows: {id: d}, columns: {id: d}})` (or a `{type: "decorations", ...}` message), where d
// is `{name?, badge?, outline?, presence?, title?}`: a name drawn instead of the label (the origin
// name), a badge in the matrix colour ("3→1"), an outline in it, the presence mark ("present" |
// "silent" | "partial" | "fault"; absent: the row's `active` dot) and a tooltip. A header click
// dispatches `xy-head` {side: "r" | "c", id}; a listener that calls preventDefault() keeps the
// component's own side list closed (the page shows its own, a trace). `highlight(side, id)` brings
// one row or column into view and outlines its header.
// Attributes: src, matrix (id to subscribe, default the node's), meters, lock-mode, me (this
// client's owner string: points set by anyone else get the owner's dot), cell (px, default 22).
// Properties: matrix (the copy), lockMode, receive(msg), set(points), cellRect(row, col).
// Events: xy-send {detail: msg} (without src), xy-change, xy-reply {detail: reply}, xy-open
// {detail: {row, col, child}} (Enter on a cell).
//
// Drawn on a canvas: only the visible part, so 4096 x 4096 scrolls; below 6 px a cell, blocks
// show how many points they hold.

const CSS = `
:host { display: block; position: relative; font: 12px system-ui, sans-serif; color: var(--xy-fg, #c9d1d9);
  --xy-bg: #0d1117; --xy-line: #30363d; --xy-on: #3fb950; --xy-lock: #d29922; --xy-loop: #f85149;
  --xy-pending: #58a6ff; --xy-dim: #484f58; --xy-head: #161b22; --xy-matrix: #0ea5e9; }
@media (prefers-color-scheme: light) { :host { --xy-fg: #1f2328; --xy-bg: #ffffff; --xy-line: #d0d7de;
  --xy-head: #f6f8fa; --xy-dim: #afb8c1; --xy-on: #1a7f37; } }
.bar { display: flex; gap: 8px; align-items: center; flex-wrap: wrap; padding: 4px 0 6px; }
.bar input[type=search] { min-width: 12rem; padding: 3px 6px; background: var(--xy-bg); color: inherit;
  border: 1px solid var(--xy-line); border-radius: 4px; }
.bar label { display: flex; gap: 4px; align-items: center; }
.bar button { background: var(--xy-head); color: inherit; border: 1px solid var(--xy-line); border-radius: 4px;
  padding: 2px 8px; cursor: pointer; }
.status { opacity: .7; margin-left: auto; }
.main { display: flex; gap: 8px; }
.scroll { position: relative; overflow: auto; flex: 1; height: var(--xy-height, 70vh); outline: none;
  border: 1px solid var(--xy-line); border-radius: 6px; background: var(--xy-bg); }
.scroll:focus-visible { border-color: var(--xy-pending); }
canvas { position: sticky; top: 0; left: 0; display: block; }
.spacer { position: absolute; top: 0; left: 0; width: 1px; height: 1px; pointer-events: none; }
.side { width: 18rem; max-height: var(--xy-height, 70vh); overflow: auto; border: 1px solid var(--xy-line);
  border-radius: 6px; padding: 6px 8px; }
.side h4 { margin: 0 0 6px; font-size: 13px; }
.side li { margin: 0 0 6px; list-style: none; }
.side ul { margin: 0; padding: 0; }
.side small { opacity: .7; display: block; }
.msg { padding: 4px 8px; margin-bottom: 6px; border-radius: 4px; border: 1px solid var(--xy-loop); }
.msg.warn { border-color: var(--xy-lock); }
.msg button { margin-left: 8px; }
.tip { position: absolute; pointer-events: none; background: var(--xy-head); border: 1px solid var(--xy-line);
  border-radius: 4px; padding: 4px 6px; max-width: 24rem; z-index: 2; white-space: pre-line; }
.hidden { display: none; }
`;

const ROW_HEAD = 220, COL_HEAD = 130, METER = 4;

function hue(s) {
  let h = 0;
  for (const ch of s) h = (h * 31 + ch.charCodeAt(0)) >>> 0;
  return `hsl(${h % 360} 70% 55%)`;
}

const key = (r, c) => r + '\u0000' + c;
const matches = (pattern, id) => pattern.endsWith('*') ? id.startsWith(pattern.slice(0, -1)) : pattern === id;

class XyMatrix extends HTMLElement {
  static get observedAttributes() { return ['src', 'matrix', 'lock-mode', 'cell']; }

  constructor() {
    super();
    const root = this.attachShadow({ mode: 'open' });
    root.innerHTML = `<style>${CSS}</style>
      <div class="bar">
        <input type="search" placeholder="Filter rows and columns" part="filter">
        <label><input type="checkbox" class="active"> active only</label>
        <label title="a click locks or unlocks instead of switching"><input type="checkbox" class="lock"> 🔒 lock mode</label>
        <button class="zoomout" title="zoom out">−</button><button class="zoomin" title="zoom in">+</button>
        <span class="status"></span>
      </div>
      <div class="msg hidden"></div>
      <div class="main">
        <div class="scroll" tabindex="0"><div class="spacer"></div><canvas></canvas><div class="tip hidden"></div></div>
        <div class="side hidden"></div>
      </div>`;
    this.$ = (s) => root.querySelector(s);
    this.m = null;              // the copy
    this.index = new Map();     // row\0col -> point
    this.pending = new Set();   // row\0col with a set sent
    this.waiting = new Map();   // set id -> points
    this.levels = { rows: {}, columns: {} };
    this.deco = { rows: {}, columns: {} };
    this.vr = []; this.vc = []; // visible rows / columns (after the filter)
    this.cursor = { r: 0, c: 0 };
    this.drag = null;
    this.cellPx = 22;
    this.lastDrawMs = 0;
    this.ws = null;
    this.seq = 0;
    this.$('input[type=search]').addEventListener('input', () => this.refilter());
    this.$('.active').addEventListener('change', () => this.refilter());
    this.$('.lock').addEventListener('change', (e) => { this.lockMode = e.target.checked; });
    this.$('.zoomin').addEventListener('click', () => this.zoom(1.25));
    this.$('.zoomout').addEventListener('click', () => this.zoom(0.8));
    const sc = this.$('.scroll');
    sc.addEventListener('scroll', () => this.draw());
    sc.addEventListener('wheel', (e) => { if (e.ctrlKey) { e.preventDefault(); this.zoom(e.deltaY < 0 ? 1.1 : 0.9); } }, { passive: false });
    sc.addEventListener('mousedown', (e) => this.down(e));
    sc.addEventListener('mousemove', (e) => this.move(e));
    sc.addEventListener('mouseleave', () => this.$('.tip').classList.add('hidden'));
    window.addEventListener('mouseup', (e) => this.up(e));
    sc.addEventListener('keydown', (e) => this.key(e));
    new ResizeObserver(() => this.layout()).observe(sc);
    matchMedia('(prefers-color-scheme: light)').addEventListener('change', () => { this.C = null; this.draw(); });
  }

  connectedCallback() { if (this.getAttribute('src')) this.connect(this.getAttribute('src')); }
  disconnectedCallback() { this.closing = true; this.ws?.close(); }

  attributeChangedCallback(name, _, v) {
    if (name === 'src' && this.isConnected && v) this.connect(v);
    // another matrix on the same socket: subscribe to it (its snapshot replaces the grid)
    if (name === 'matrix' && _ !== v && this.ws && this.ws.readyState === 1) this.subscribe();
    if (name === 'matrix' && _ !== v && !this.ws && this.m) this.subscribe();
    if (name === 'lock-mode') this.lockMode = v !== null;
    if (name === 'cell' && v) { this.cellPx = Math.max(2, +v || 22); this.layout(); }
  }

  get lockMode() { return this.$('.lock').checked; }
  set lockMode(on) { this.$('.lock').checked = !!on; }
  get matrix() { return this.m; }
  set matrix(m) { this.snapshot(m); }

  // ---- transport ----
  connect(url) {
    this.closing = false;
    this.ws?.close();
    const ws = new WebSocket(url);
    this.ws = ws;
    this.status('connecting …');
    ws.onopen = () => { this.status('connected'); this.subscribe(); };
    ws.onmessage = (e) => { try { this.receive(JSON.parse(e.data)); } catch (err) { console.warn('xy-matrix', err); } };
    ws.onclose = () => {
      if (this.ws !== ws) return;
      for (const pts of this.waiting.values()) for (const p of pts) this.pending.delete(key(p.row, p.col));
      this.waiting.clear();
      this.status('disconnected: showing the last state');
      if (!this.closing) setTimeout(() => this.ws === ws && this.connect(url), 3000);
    };
  }

  send(msg) {
    if (this.ws) { if (this.ws.readyState === 1) this.ws.send(JSON.stringify(msg)); }
    else this.dispatchEvent(new CustomEvent('xy-send', { detail: msg }));
  }

  subscribe() { this.send({ type: 'subscribe', matrix: this.getAttribute('matrix') || '', meters: this.hasAttribute('meters') }); }

  /** A message from the node (its own socket, or the page's transport). */
  receive(msg) {
    switch (msg.type) {
      case 'snapshot': this.snapshot(msg); break;
      case 'delta': if (!this.applyDelta(msg)) this.subscribe(); break;
      case 'reply': this.reply(msg); break;
      case 'meters': this.levels = { rows: msg.rows || {}, columns: msg.columns || {} }; this.draw(); break;
      case 'decorations': this.decorate(msg); break;
    }
  }

  snapshot(m) {
    this.$('.tip').classList.add('hidden');
    m = { ...m };
    delete m.type;
    for (const f of ['rows', 'columns', 'points']) m[f] = m[f] || [];
    this.m = m;
    this.reindex();
    this.refilter();
    this.changed();
  }

  /** The crate's apply_delta: false on a missing version (the copy is unchanged). */
  applyDelta(d) {
    const m = this.m;
    if (!m) return false;
    const empty = !['rows', 'columns', 'points', 'removed', 'removed_rows', 'removed_columns'].some((f) => d[f]?.length) && !d.placement;
    if (empty && d.version === m.version) return true;
    if (d.version !== m.version + 1) return false;
    const upsert = (list, items, same) => { for (const x of items || []) { const i = list.findIndex((y) => same(x, y)); if (i >= 0) list[i] = x; else list.push(x); } };
    upsert(m.rows, d.rows, (a, b) => a.id === b.id);
    upsert(m.columns, d.columns, (a, b) => a.id === b.id);
    const goneR = new Set(d.removed_rows || []), goneC = new Set(d.removed_columns || []);
    const gone = new Set((d.removed || []).map((p) => key(p.row, p.col)));
    m.rows = m.rows.filter((r) => !goneR.has(r.id));
    m.columns = m.columns.filter((c) => !goneC.has(c.id));
    m.points = m.points.filter((p) => !goneR.has(p.row) && !goneC.has(p.col) && !gone.has(key(p.row, p.col)));
    upsert(m.points, d.points, (a, b) => a.row === b.row && a.col === b.col);
    if (d.placement) m.placement = d.placement;
    m.version = d.version;
    this.reindex();
    if (d.rows?.length || d.columns?.length || goneR.size || goneC.size) this.refilter(); else this.draw();
    this.changed();
    return true;
  }

  reply(r) {
    const pts = this.waiting.get(r.id) || [];
    this.waiting.delete(r.id);
    for (const p of pts) this.pending.delete(key(p.row, p.col));
    this.dispatchEvent(new CustomEvent('xy-reply', { detail: r }));
    if (r.warn) this.message(`This closes a loop: ${(r.path || []).join(' → ')}.`, 'warn', () => this.set(pts, r.confirm_token));
    else if (!r.ok) this.message(`Refused: ${r.refused}${r.at ? ` (${this.label('r', r.at.row)} → ${this.label('c', r.at.col)})` : ''}`);
    this.draw();
  }

  /** Sends a set (the reply clears the cells' pending state). */
  set(points, confirm) {
    if (!this.m || !points.length) return;
    const id = 'xy' + (++this.seq);
    this.waiting.set(id, points);
    for (const p of points) this.pending.add(key(p.row, p.col));
    const msg = { type: 'set', id, matrix: this.m.matrix, points };
    if (confirm) msg.confirm = confirm;
    this.send(msg);
    this.$('.msg').classList.add('hidden');
    this.draw();
  }

  // ---- model helpers ----
  reindex() {
    this.index = new Map(this.m.points.map((p) => [key(p.row, p.col), p]));
    // a frame visits only the visible rows' points
    this.byRow = new Map();
    for (const p of this.m.points) { const l = this.byRow.get(p.row); if (l) l.push(p); else this.byRow.set(p.row, [p]); }
    // the columns where an exclusive row is on (the others in them are covered)
    const excl = (this.m.rules || {}).exclusive_rows || [];
    this.exclCols = new Set(excl.length ? this.m.points.filter((p) => p.on && excl.some((e) => matches(e, p.row))).map((p) => p.col) : []);
    this.rowById = new Map(this.m.rows.map((r) => [r.id, r]));
    this.colById = new Map(this.m.columns.map((c) => [c.id, c]));
  }

  label(side, id) {
    const d = (side === 'r' ? this.deco.rows : this.deco.columns)[id];
    return d?.name || (side === 'r' ? this.rowById : this.colById)?.get(id)?.label || id;
  }

  /** Brings a row ('r') or column ('c') into view and outlines its header (a page's drill-down
   *  into this matrix from elsewhere); null clears it. */
  highlight(side, id) {
    this.hl = side && id ? { side, id } : null;
    if (this.hl) {
      const sc = this.$('.scroll'), c = this.cellPx;
      const i = (side === 'r' ? this.vr : this.vc).findIndex((x) => x.id === id);
      if (i >= 0 && side === 'r') sc.scrollTop = Math.max(0, i * c - (sc.clientHeight - COL_HEAD) / 2);
      if (i >= 0 && side === 'c') sc.scrollLeft = Math.max(0, i * c - (sc.clientWidth - ROW_HEAD) / 2);
    }
    this.draw();
  }

  /** Names, badges, outlines, presence and tooltips per row and column (see the header). */
  decorate(d) {
    this.deco = { rows: (d && d.rows) || {}, columns: (d && d.columns) || {} };
    this.draw();
  }

  refilter() {
    if (!this.m) return;
    const q = this.$('input[type=search]').value.trim().toLowerCase();
    const activeOnly = this.$('.active').checked;
    const hit = (x) => !q || (x.label || '').toLowerCase().includes(q) || x.id.toLowerCase().includes(q);
    let rows = this.m.rows.filter((r) => !activeOnly || r.active);
    let cols = this.m.columns;
    // a filter that names rows only keeps every column, and the other way round
    const rh = rows.filter(hit), ch = cols.filter(hit);
    if (q && rh.length) rows = rh;
    if (q && ch.length) cols = ch;
    if (q && !rh.length && !ch.length) { rows = []; cols = []; }
    this.vr = rows;
    this.vc = cols;
    this.rowPos = new Map(rows.map((r, i) => [r.id, i]));
    this.colPos = new Map(cols.map((c, i) => [c.id, i]));
    this.cursor.r = Math.min(this.cursor.r, Math.max(0, rows.length - 1));
    this.cursor.c = Math.min(this.cursor.c, Math.max(0, cols.length - 1));
    this.layout();
  }

  changed() {
    const m = this.m;
    const pl = m.placement ? ` · ${m.placement.function}${m.placement.phase && m.placement.phase !== 'running' ? ' · ' + m.placement.phase : ''}` : '';
    this.status(`${m.matrix} v${m.version}${pl} · ${m.rows.length} × ${m.columns.length}, ${m.points.length} on`);
    if (this.sideFor) {
      const { side, id } = this.sideFor;
      if ((side === 'r' ? this.rowById : this.colById).has(id)) this.side(side, id);
      else { this.$('.side').classList.add('hidden'); this.sideFor = null; this.layout(); }
    }
    this.dispatchEvent(new CustomEvent('xy-change'));
  }

  status(t) { this.$('.status').textContent = t; }

  message(text, kind, action) {
    const el = this.$('.msg');
    el.className = 'msg' + (kind === 'warn' ? ' warn' : '');
    el.replaceChildren(document.createTextNode(text));
    if (action) { const b = document.createElement('button'); b.textContent = 'Apply anyway'; b.onclick = action; el.append(b); }
    const x = document.createElement('button'); x.textContent = 'dismiss'; x.onclick = () => el.classList.add('hidden'); el.append(x);
  }

  // ---- geometry ----
  zoom(f) { this.cellPx = Math.max(2, Math.min(48, this.cellPx * f)); this.layout(); }

  layout() {
    const sc = this.$('.scroll'), cv = this.$('canvas'), sp = this.$('.spacer');
    const c = this.cellPx;
    sp.style.width = ROW_HEAD + this.vc.length * c + 'px';
    sp.style.height = COL_HEAD + this.vr.length * c + 'px';
    const dpr = window.devicePixelRatio || 1;
    const w = sc.clientWidth, h = sc.clientHeight;
    cv.style.width = w + 'px'; cv.style.height = h + 'px';
    cv.style.marginBottom = -h + 'px';
    cv.width = Math.round(w * dpr); cv.height = Math.round(h * dpr);
    this.dpr = dpr;
    this.draw();
  }

  /** The cell under a point of the scroller's viewport, or a header. */
  hit(x, y) {
    const sc = this.$('.scroll'), c = this.cellPx;
    const gx = x + sc.scrollLeft - ROW_HEAD, gy = y + sc.scrollTop - COL_HEAD;
    if (x < ROW_HEAD && y >= COL_HEAD) { const r = Math.floor(gy / c); return r < this.vr.length ? { head: 'r', r } : null; }
    if (y < COL_HEAD && x >= ROW_HEAD) { const ci = Math.floor(gx / c); return ci < this.vc.length ? { head: 'c', c: ci } : null; }
    if (x < ROW_HEAD || y < COL_HEAD) return null;
    const r = Math.floor(gy / c), ci = Math.floor(gx / c);
    return r < this.vr.length && ci < this.vc.length ? { r, c: ci } : null;
  }

  /** A cell's rectangle in page coordinates (tests, a page's own overlays). */
  cellRect(row, col) {
    const r = this.rowPos.get(row), ci = this.colPos.get(col);
    if (r === undefined || ci === undefined) return null;
    const sc = this.$('.scroll'), b = sc.getBoundingClientRect(), c = this.cellPx;
    return { x: b.left + ROW_HEAD + ci * c - sc.scrollLeft, y: b.top + COL_HEAD + r * c - sc.scrollTop, w: c, h: c };
  }

  // ---- drawing ----
  draw() {
    if (this.raf) return;
    this.raf = requestAnimationFrame(() => { this.raf = 0; this.paint(); });
  }

  paint() {
    const t0 = performance.now();
    const cv = this.$('canvas'), sc = this.$('.scroll');
    const g = cv.getContext('2d');
    const C = this.colors();
    const dpr = this.dpr || 1, W = cv.width / dpr, H = cv.height / dpr, c = this.cellPx;
    g.setTransform(dpr, 0, 0, dpr, 0, 0);
    g.fillStyle = C.bg; g.fillRect(0, 0, W, H);
    if (!this.m) { g.fillStyle = C.fg; g.fillText('no matrix yet', 10, 20); return; }
    const sx = sc.scrollLeft, sy = sc.scrollTop;
    const r0 = Math.max(0, Math.floor(sy / c)), r1 = Math.min(this.vr.length, Math.ceil((sy + H - COL_HEAD) / c));
    const c0 = Math.max(0, Math.floor(sx / c)), c1 = Math.min(this.vc.length, Math.ceil((sx + W - ROW_HEAD) / c));
    const X = (ci) => ROW_HEAD + ci * c - sx, Y = (r) => COL_HEAD + r * c - sy;
    const rules = this.m.rules || {};
    const me = this.getAttribute('me');
    let anim = false;

    g.save();
    g.beginPath(); g.rect(ROW_HEAD, COL_HEAD, W - ROW_HEAD, H - COL_HEAD); g.clip();
    const agg = c < 6;
    if (!agg) {
      // grid lines, and the cells a rule covers
      g.strokeStyle = C.line; g.lineWidth = 1; g.beginPath();
      for (let r = r0; r <= r1; r++) { g.moveTo(ROW_HEAD, Y(r) + .5); g.lineTo(X(c1), Y(r) + .5); }
      for (let ci = c0; ci <= c1; ci++) { g.moveTo(X(ci) + .5, COL_HEAD); g.lineTo(X(ci) + .5, Y(r1)); }
      g.stroke();
      const excl = (rules.exclusive_rows || []);
      if (rules.exclude_self || this.exclCols.size) for (let ci = c0; ci < c1; ci++) {
        const cc = this.vc[ci];
        const exclOn = this.exclCols.has(cc.id);
        for (let r = r0; r < r1; r++) {
          const rr = this.vr[r];
          const self = rules.exclude_self && rr.owner && rr.owner === cc.owner;
          const covered = exclOn && !excl.some((e) => matches(e, rr.id)) && !this.index.has(key(rr.id, cc.id));
          if (self || covered) {
            g.fillStyle = C.dim; g.globalAlpha = self ? .35 : .2;
            g.fillRect(X(ci) + 1, Y(r) + 1, c - 1, c - 1); g.globalAlpha = 1;
          }
        }
      }
    }
    // points, from the point list (cheap at any size)
    const k = agg ? Math.ceil(6 / c) : 1;
    const blocks = agg ? new Map() : null;
    const range = rules.gain_range || [-60, 12];
    for (let rv = r0; rv < r1; rv++) for (const p of this.byRow.get(this.vr[rv].id) || []) {
      if (!p.on) continue;
      const r = this.rowPos.get(p.row), ci = this.colPos.get(p.col);
      if (r === undefined || ci === undefined || r < r0 || r >= r1 || ci < c0 || ci >= c1) continue;
      if (agg) { const bk = Math.floor(r / k) + ',' + Math.floor(ci / k); blocks.set(bk, (blocks.get(bk) || 0) + 1); continue; }
      const x = X(ci), y = Y(r);
      const momentary = p.mode === 'momentary';
      if (momentary) { anim = true; g.globalAlpha = .55 + .45 * Math.sin(performance.now() / 180); }
      const muted = p.gain_db === '-inf';
      g.fillStyle = C.on; g.globalAlpha *= muted ? .3 : .85;
      g.fillRect(x + 2, y + 2, c - 3, c - 3);
      g.globalAlpha = 1;
      const kind = this.colById.get(p.col)?.kind;
      if (kind === 'sum' && typeof p.gain_db === 'number' && p.gain_db !== 0) {
        const f = Math.max(0, Math.min(1, (p.gain_db - range[0]) / (range[1] - range[0])));
        g.fillStyle = C.fg; g.globalAlpha = .6; g.fillRect(x + c - 5, y + 2 + (1 - f) * (c - 4), 3, f * (c - 4)); g.globalAlpha = 1;
      }
      if (muted && c >= 12) { g.fillStyle = C.fg; g.fillText('×', x + c / 2 - 3, y + c / 2 + 4); }
      if (me && p.owner !== me && c >= 10) { g.fillStyle = hue(p.owner); g.beginPath(); g.arc(x + 6, y + 6, 2.5, 0, 7); g.fill(); }
      const outline = p.state === 'loop' || (p.state || '').startsWith('refused') ? C.loop : p.locked ? C.lock : null;
      if (outline) { g.strokeStyle = outline; g.lineWidth = 2; g.strokeRect(x + 2, y + 2, c - 3, c - 3); }
      if (p.locked && c >= 14) { g.font = `${Math.min(12, c - 6)}px system-ui`; g.fillText('🔒', x + c - 13, y + c - 3); g.font = '12px system-ui'; }
    }
    if (agg) {
      for (const [bk, n] of blocks) {
        const [br, bc] = bk.split(',').map(Number);
        g.fillStyle = C.on; g.globalAlpha = Math.min(1, .25 + n / (k * k));
        g.fillRect(X(bc * k), Y(br * k), k * c, k * c);
      }
      g.globalAlpha = 1;
    }
    // pending, the drag, the cursor
    g.setLineDash([3, 3]); g.strokeStyle = C.pend; g.lineWidth = 2;
    for (const pk of this.pending) {
      const [rid, cid] = pk.split('\u0000');
      const r = this.rowPos.get(rid), ci = this.colPos.get(cid);
      if (r !== undefined && ci !== undefined) g.strokeRect(X(ci) + 3, Y(r) + 3, c - 5, c - 5);
    }
    g.setLineDash([]);
    for (const [r, ci] of this.dragCells()) { g.fillStyle = C.pend; g.globalAlpha = .35; g.fillRect(X(ci) + 1, Y(r) + 1, c - 1, c - 1); g.globalAlpha = 1; }
    if (this.focused) { g.strokeStyle = C.pend; g.lineWidth = 2; g.strokeRect(X(this.cursor.c) + 1, Y(this.cursor.r) + 1, c - 1, c - 1); }
    g.restore();

    // headers
    g.fillStyle = C.head; g.fillRect(0, 0, W, COL_HEAD); g.fillRect(0, 0, ROW_HEAD, H);
    g.fillStyle = C.fg; g.textBaseline = 'middle';
    g.save(); g.beginPath(); g.rect(0, COL_HEAD, ROW_HEAD, H - COL_HEAD); g.clip();
    if (c >= 9) for (let r = r0; r < r1; r++) {
      const rr = this.vr[r], y = Y(r) + c / 2, d = this.deco.rows[rr.id];
      const mark = this.presence(d, rr, C);
      if (mark) { g.fillStyle = mark; g.beginPath(); g.arc(9, y, 3, 0, 7); g.fill(); }
      let room = ROW_HEAD - 30;
      if (d?.badge) {
        const bw = g.measureText(d.badge).width;
        g.fillStyle = C.matrix; g.fillText(d.badge, ROW_HEAD - METER - 6 - bw, y);
        room -= bw + 6;
      }
      g.fillStyle = C.fg; g.fillText(this.fit(g, (d?.name || rr.label) + (rr.detail ? '  ' + rr.detail : ''), room), 18, y);
      if (d?.outline) { g.strokeStyle = C.matrix; g.lineWidth = 1; g.strokeRect(1.5, Y(r) + 1.5, ROW_HEAD - 3, c - 3); }
      if (this.hl?.side === 'r' && this.hl.id === rr.id) { g.strokeStyle = C.pend; g.lineWidth = 2; g.strokeRect(1, Y(r) + 1, ROW_HEAD - 2, c - 2); g.lineWidth = 1; }
      const lv = this.levels.rows[rr.id];
      if (lv !== undefined) { g.fillStyle = C.on; g.fillRect(ROW_HEAD - METER - 2, Y(r) + c - (c - 2) * this.meter(lv) - 1, METER, (c - 2) * this.meter(lv)); }
    }
    g.restore();
    g.save(); g.beginPath(); g.rect(ROW_HEAD, 0, W - ROW_HEAD, COL_HEAD); g.clip();
    if (c >= 9) for (let ci = c0; ci < c1; ci++) {
      const cc = this.vc[ci], d = this.deco.columns[cc.id];
      g.save(); g.translate(X(ci) + c / 2, COL_HEAD - 6); g.rotate(-Math.PI / 2);
      let room = COL_HEAD - 14, x0 = 0;
      const mark = this.presence(d, cc, C);
      if (mark) { g.fillStyle = mark; g.beginPath(); g.arc(3, 0, 3, 0, 7); g.fill(); x0 = 10; room -= 10; }
      if (d?.badge) {
        const bw = g.measureText(d.badge).width;
        g.fillStyle = C.matrix; g.fillText(d.badge, COL_HEAD - 10 - bw, 0);
        room -= bw + 6;
      }
      g.fillStyle = C.fg; g.fillText(this.fit(g, (d?.name || cc.label) + (cc.detail ? '  ' + cc.detail : ''), room), x0, 0);
      g.restore();
      if (d?.outline) { g.strokeStyle = C.matrix; g.lineWidth = 1; g.strokeRect(X(ci) + 1.5, 1.5, c - 3, COL_HEAD - 3); }
      if (this.hl?.side === 'c' && this.hl.id === cc.id) { g.strokeStyle = C.pend; g.lineWidth = 2; g.strokeRect(X(ci) + 1, 1, c - 2, COL_HEAD - 2); g.lineWidth = 1; }
      const lv = this.levels.columns[cc.id];
      if (lv !== undefined) { g.fillStyle = C.on; g.fillRect(X(ci) + 1, COL_HEAD - METER - 1, (c - 2) * this.meter(lv), METER); }
    }
    g.restore();
    g.strokeStyle = C.line; g.beginPath(); g.moveTo(ROW_HEAD + .5, 0); g.lineTo(ROW_HEAD + .5, H); g.moveTo(0, COL_HEAD + .5); g.lineTo(W, COL_HEAD + .5); g.stroke();
    this.lastDrawMs = performance.now() - t0;
    if (anim) this.draw();
  }

  /** The theme's colours, read once (again when the scheme changes). */
  colors() {
    if (this.C) return this.C;
    const cs = getComputedStyle(this);
    const col = (v) => cs.getPropertyValue(v).trim();
    this.C = { bg: col('--xy-bg'), line: col('--xy-line'), on: col('--xy-on'), lock: col('--xy-lock'), loop: col('--xy-loop'),
      pend: col('--xy-pending'), dim: col('--xy-dim'), head: col('--xy-head'), matrix: col('--xy-matrix'), fg: cs.color };
    return this.C;
  }

  /** A header's mark: the decoration's presence (the system tab's colours), else the row's own
   *  `active` dot; null: no mark (not connected, no monitor). */
  presence(d, x, C) {
    switch (d?.presence) {
      case 'present': return '#22c55e';
      case 'silent': return C.dim;
      case 'partial': return '#f59e0b';
      case 'fault': return '#dc3545';
      case 'none': return null;
      default: return x.active !== undefined ? (x.active ? C.on : C.dim) : (d ? null : C.dim);
    }
  }

  meter(db) { return Math.max(0, Math.min(1, (db + 60) / 60)); }

  fit(g, s, w) {
    if (g.measureText(s).width <= w) return s;
    while (s.length > 1 && g.measureText(s + '…').width > w) s = s.slice(0, -1);
    return s + '…';
  }

  // ---- interaction ----
  local(e) { const b = this.$('.scroll').getBoundingClientRect(); return [e.clientX - b.left, e.clientY - b.top]; }

  down(e) {
    if (e.button !== 0) return;
    const h = this.hit(...this.local(e));
    if (!h) return;
    if (h.head) {
      const id = h.head === 'r' ? this.vr[h.r].id : this.vc[h.c].id;
      const ev = new CustomEvent('xy-head', { detail: { side: h.head, id }, cancelable: true });
      if (this.dispatchEvent(ev)) this.side(h.head, id);
      return;
    }
    e.preventDefault();
    this.$('.scroll').focus();
    this.cursor = { r: h.r, c: h.c };
    this.drag = { from: h, to: h, diagonal: e.shiftKey };
    this.draw();
  }

  move(e) {
    const [x, y] = this.local(e);
    const h = this.hit(x, y);
    if (this.drag && h && !h.head) { this.drag.to = h; this.draw(); }
    const tip = this.$('.tip');
    const place = () => {
      tip.style.left = Math.min(x + 14, this.$('.scroll').clientWidth - 200) + this.$('.scroll').scrollLeft + 'px';
      tip.style.top = y + 14 + this.$('.scroll').scrollTop + 'px';
      tip.classList.remove('hidden');
    };
    if (h && h.head && !this.drag) {
      const id = h.head === 'r' ? this.vr[h.r].id : this.vc[h.c].id;
      const d = (h.head === 'r' ? this.deco.rows : this.deco.columns)[id];
      if (!d?.title) { tip.classList.add('hidden'); return; }
      tip.textContent = d.title;
      place();
      return;
    }
    if (!h || h.head || this.drag) { tip.classList.add('hidden'); return; }
    const rr = this.vr[h.r], cc = this.vc[h.c], p = this.index.get(key(rr.id, cc.id));
    let t = `${this.label('r', rr.id)} → ${this.label('c', cc.id)}`;
    if (p) t += `\n${p.owner}${p.locked ? ', locked' : ''}${p.provenance ? ': ' + p.provenance : ''}${p.state ? ' [' + p.state + ']' : ''}${typeof p.gain_db === 'number' ? '\n' + p.gain_db + ' dB' : p.gain_db === '-inf' ? '\nmuted' : ''}`;
    if ((this.m.rules || {}).exclude_self && rr.owner && rr.owner === cc.owner) t += '\nown signal';
    tip.textContent = t;
    tip.style.left = Math.min(x + 14, this.$('.scroll').clientWidth - 200) + this.$('.scroll').scrollLeft + 'px';
    tip.style.top = y + 14 + this.$('.scroll').scrollTop + 'px';
    tip.classList.remove('hidden');
  }

  /** The cells a drag covers: one row onto a range of columns, or with Shift a diagonal. */
  dragCells() {
    const d = this.drag;
    if (!d) return [];
    const { from, to } = d;
    const n = Math.abs(to.c - from.c), dir = Math.sign(to.c - from.c) || 1;
    const out = [];
    for (let i = 0; i <= n; i++) {
      const r = d.diagonal ? from.r + i * (Math.sign(to.r - from.r) || 1) : from.r;
      if (r >= 0 && r < this.vr.length) out.push([r, from.c + i * dir]);
    }
    return out;
  }

  up() {
    const d = this.drag;
    if (!d) return;
    const cells = this.dragCells();
    this.drag = null;
    if (cells.length === 1) this.toggle(cells[0][0], cells[0][1]);
    else this.set(cells.map(([r, ci]) => this.lockMode
      ? { row: this.vr[r].id, col: this.vc[ci].id, on: true, locked: true }
      : { row: this.vr[r].id, col: this.vc[ci].id, on: true }));
    this.draw();
  }

  toggle(r, ci) {
    const rr = this.vr[r], cc = this.vc[ci];
    if (!rr || !cc) return;
    const p = this.index.get(key(rr.id, cc.id));
    if (this.lockMode) this.set([{ row: rr.id, col: cc.id, on: true, locked: !(p && p.locked) }]);
    else this.set([{ row: rr.id, col: cc.id, on: !(p && p.on) }]);
  }

  key(e) {
    if (!this.vr.length || !this.vc.length) return;
    const cur = this.cursor;
    const moves = { ArrowUp: [-1, 0], ArrowDown: [1, 0], ArrowLeft: [0, -1], ArrowRight: [0, 1] };
    if (moves[e.key]) {
      e.preventDefault();
      cur.r = Math.max(0, Math.min(this.vr.length - 1, cur.r + moves[e.key][0]));
      cur.c = Math.max(0, Math.min(this.vc.length - 1, cur.c + moves[e.key][1]));
      this.reveal();
    } else if (e.key === ' ') { e.preventDefault(); this.toggle(cur.r, cur.c); }
    else if (e.key === '+' || e.key === '-') {
      const rr = this.vr[cur.r], cc = this.vc[cur.c], p = this.index.get(key(rr.id, cc.id));
      if (cc.kind !== 'sum' || !p || !p.on) return;
      const g = typeof p.gain_db === 'number' ? p.gain_db : p.gain_db === '-inf' ? -60 : 0;
      this.set([{ row: rr.id, col: cc.id, on: true, gain_db: g + (e.key === '+' ? 1 : -1) }]);
    } else if (e.key === 'Enter') {
      const rr = this.vr[cur.r], cc = this.vc[cur.c];
      this.dispatchEvent(new CustomEvent('xy-open', { detail: { row: rr.id, col: cc.id, child: cc.child || rr.child || null } }));
    } else return;
    this.focused = true;
    this.draw();
  }

  reveal() {
    const sc = this.$('.scroll'), c = this.cellPx;
    const x = this.cursor.c * c, y = this.cursor.r * c;
    const w = sc.clientWidth - ROW_HEAD, h = sc.clientHeight - COL_HEAD;
    if (x < sc.scrollLeft) sc.scrollLeft = x; else if (x + c > sc.scrollLeft + w) sc.scrollLeft = x + c - w;
    if (y < sc.scrollTop) sc.scrollTop = y; else if (y + c > sc.scrollTop + h) sc.scrollTop = y + c - h;
  }

  /** "What feeds this destination" / "where does this source go": one column or row as a list. */
  side(which, id) {
    const el = this.$('.side');
    this.sideFor = { side: which, id };
    const pts = this.m.points.filter((p) => (which === 'r' ? p.row : p.col) === id && p.on);
    const h = document.createElement('h4');
    h.textContent = which === 'c' ? `What feeds ${this.label('c', id)}` : `Where ${this.label('r', id)} goes`;
    const ul = document.createElement('ul');
    for (const p of pts) {
      const li = document.createElement('li');
      li.textContent = (which === 'c' ? this.label('r', p.row) : this.label('c', p.col)) + (p.locked ? ' 🔒' : '') + (typeof p.gain_db === 'number' ? ` · ${p.gain_db} dB` : p.gain_db === '-inf' ? ' · muted' : '');
      const s = document.createElement('small');
      s.textContent = `${p.owner}${p.provenance ? ': ' + p.provenance : ''}${p.state ? ' [' + p.state + ']' : ''}`;
      li.append(s);
      ul.append(li);
    }
    if (!pts.length) { const li = document.createElement('li'); li.textContent = 'nothing'; ul.append(li); }
    const close = document.createElement('button');
    close.textContent = 'close'; close.onclick = () => { el.classList.add('hidden'); this.sideFor = null; this.layout(); };
    el.replaceChildren(h, ul, close);
    const was = el.classList.contains('hidden');
    el.classList.remove('hidden');
    if (was) this.layout();
  }
}

if (!customElements.get('xy-matrix')) customElements.define('xy-matrix', XyMatrix);
