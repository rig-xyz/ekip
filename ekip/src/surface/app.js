// The surface's page. Everything it shows comes from /api/* and is put in the page as text:
// no string from the log is ever parsed as HTML, used as a link, a style or a script. Every
// element is made with h(), which only ever sets textContent and a fixed set of attributes.
"use strict";

const POLL_MS = 2000;
const HEX = /^[0-9a-f]{1,64}$/;
const state = { zoom: "pulse", wake: null, timer: null, data: {}, open: new Set(), names: null };

// ---- making elements -------------------------------------------------------------------

function h(tag, props, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props || {})) {
    if (v === null || v === undefined || v === false) continue;
    if (k === "class") el.className = v;
    else if (k === "on") for (const [ev, fn] of Object.entries(v)) el.addEventListener(ev, fn);
    else if (k === "title" || k === "type" || k.startsWith("aria-") || k.startsWith("data-")) el.setAttribute(k, String(v));
    else throw new Error("h: attribute not allowed: " + k);
  }
  for (const kid of kids.flat(Infinity)) {
    if (kid === null || kid === undefined || kid === false) continue;
    el.append(kid instanceof Node ? kid : document.createTextNode(String(kid)));
  }
  return el;
}

const SVG = "http://www.w3.org/2000/svg";
const ICONS = new Set(["activity", "network", "list-tree", "circle-alert", "circle-check", "circle-x", "clock", "moon", "sun", "refresh-cw", "copy", "arrow-left", "hourglass", "skull", "ban", "undo-2", "shield-alert", "terminal", "file-text", "circle-dot", "users", "box", "eye", "radio-tower", "chevrons-right"]);
function icon(name, cls) {
  if (!ICONS.has(name)) name = "circle-dot";
  const svg = document.createElementNS(SVG, "svg");
  svg.setAttribute("class", "i" + (cls ? " " + cls : ""));
  svg.setAttribute("aria-hidden", "true");
  const use = document.createElementNS(SVG, "use");
  use.setAttribute("href", "/icons.svg#" + name);
  svg.append(use);
  return svg;
}

function chip(text, kind, ic) {
  return h("span", { class: "chip " + (kind || "") }, ic ? icon(ic) : null, text);
}

// ---- small words -------------------------------------------------------------------------

// names and kinds come from data, so a lookup must not reach the object prototype ("constructor", "__proto__")
const own = (o, k) => (o != null && Object.prototype.hasOwnProperty.call(o, k) ? o[k] : undefined);
const short = (id, n = 8) => (typeof id === "string" ? id.slice(0, n) : "");
function nameOf(key) {
  const k = state.names && own(state.names.keys, key);
  return k ? k.name : short(key);
}
function kindOf(key) {
  const k = state.names && own(state.names.keys, key);
  return k ? k.kind : "writer";
}
function spaceName(id) {
  const s = state.names && own(state.names.spaces, id);
  return s !== undefined ? s : short(id);
}
// a colour per key, spread by the golden angle so that two keys rarely look alike
function hue(key) {
  return Math.round((parseInt(String(key).slice(0, 6), 16) || 0) * 137.508) % 360;
}
function keyColour(key) {
  const kind = kindOf(key);
  return kind === "person" ? "var(--person)" : kind === "node" ? "var(--ink-3)" : kind === "adapter" ? "var(--out)" : `hsl(${hue(key)} 58% 50%)`;
}
function swatch(key) {
  const s = h("span", { class: "swatch", "aria-hidden": "true" });
  s.style.background = keyColour(key);
  return s;
}
function who(key, extra) {
  return h("span", { class: "who", title: key }, swatch(key), h("span", { class: "name" }, nameOf(key)), extra || null);
}
function num(n) {
  if (n === null || n === undefined) return "–";
  if (n >= 1e6) return (n / 1e6).toFixed(n >= 1e7 ? 0 : 1) + "M";
  if (n >= 1e4) return Math.round(n / 1e3) + "k";
  if (n >= 1e3) return (n / 1e3).toFixed(1) + "k";
  return String(n);
}
function dur(ms) {
  if (ms === null || ms === undefined) return "–";
  if (ms < 1000) return ms + " ms";
  if (ms < 60000) return (ms / 1000).toFixed(ms < 10000 ? 1 : 0) + " s";
  if (ms < 3600000) return Math.floor(ms / 60000) + " min " + Math.round((ms % 60000) / 1000) + " s";
  return (ms / 3600000).toFixed(1) + " h";
}
function clock(ms) {
  if (!ms) return "–";
  const d = new Date(ms);
  return d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false });
}
function ago(ms, now) {
  if (!ms) return "";
  const s = Math.max(0, Math.round((now - ms) / 1000));
  if (s < 60) return s + " s ago";
  if (s < 3600) return Math.round(s / 60) + " min ago";
  if (s < 172800) return Math.round(s / 3600) + " h ago";
  return Math.round(s / 86400) + " days ago";
}
function day(ms) {
  return ms ? new Date(ms).toLocaleDateString([], { year: "numeric", month: "short", day: "numeric" }) : "";
}

// the binary's own name is the first word of every command: the page asks no one for it
const CMD = "ekip";

function copyable(text) {
  const btn = h("button", { type: "button", "aria-label": "Copy command", title: "Copy" }, icon("copy"));
  btn.addEventListener("click", (e) => {
    e.stopPropagation();
    const done = () => { btn.classList.add("done"); setTimeout(() => btn.classList.remove("done"), 1200); };
    if (navigator.clipboard) navigator.clipboard.writeText(text).then(done, () => {});
  });
  return h("span", { class: "cmd" }, h("code", { title: text }, text), btn);
}

// ---- how a session ended -----------------------------------------------------------------

const HOW = {
  ended: ["ended", "ok", "circle-check"],
  open: ["running", "run", "refresh-cw"],
  failed: ["failed", "bad", "circle-x"],
  capped: ["capped", "warn", "hourglass"],
  lost: ["lost", "bad", "skull"],
};
function howChip(s) {
  if (s.how === "ended" && s.empty) return chip("left nothing", "warn", "circle-alert");
  const [word, kind, ic] = own(HOW, s.how) || [s.how, "", "circle-dot"];
  return chip(word, kind, ic);
}

function usageLine(u, full) {
  if (!u) return null;
  const parts = [];
  const add = (label, v, f) => { if (v !== undefined && v !== null) parts.push(h("span", {}, h("b", {}, f ? f(v) : num(v)), " " + label)); };
  const tokens = u.reported_tokens ?? u.tokens;
  if (tokens !== undefined && tokens !== null && tokens > 0) {
    add("tokens", tokens);
    if (!full && u.reported_cached_read > 0) add("cached", u.reported_cached_read);
  } else if (!(tokens > 0) && u.context_sum > 0) {
    add("est. tokens", u.context_sum, (v) => "~" + num(v));
  }
  add("tool calls", u.tool_calls);
  add("turns", u.turns);
  const cost = u.reported_cost ?? u.cost;
  if (cost !== undefined) add("", cost, (c) => "$" + (c / 1e6).toFixed(c < 1e5 ? 4 : 2));
  if (full) {
    for (const [k, v] of Object.entries(u)) {
      if (["tokens", "reported_tokens", "tool_calls", "turns", "cost", "reported_cost"].includes(k)) continue;
      if (k === "ms") add("by the body's clock", v, dur);
      else add(k.replace(/_/g, " "), v);
    }
  }
  return h("span", { class: "usage" }, parts);
}

// ---- one event ----------------------------------------------------------------------------

function originChip(e) {
  if (e.origin === "unknown") return null;
  if (e.origin === "outside") return chip("outside", "out", "shield-alert");
  if (e.tainted) return chip("tainted", "out", "shield-alert");
  if (e.origin === "person") return chip("person", "person", "users");
  return null;
}

function bodyBlock(e, key) {
  const foreign = e.origin === "outside" || e.tainted;
  const id = key + e.id;
  const open = state.open.has(id);
  const text = e.text !== undefined ? e.text : null;
  if (text === null) {
    return e.blob ? h("div", { class: "body" + (foreign ? " foreign" : "") }, h("span", { class: "dim" }, `${num(e.size)} bytes, not text`)) : null;
  }
  const lines = text.split("\n").length;
  const pre = h("pre", { class: "body" + (foreign ? " foreign" : "") + (open ? " open" : "") + (/^\s*('use strict'|"use strict"|const |function |import |fn |def )/m.test(text) ? " code" : "") }, text);
  const out = [pre];
  if (e.cut) out.push(h("div", { class: "quoted-note" }, `first ${num(text.length)} of ${num(e.size)} bytes`));
  if (lines > 6 || text.length > 600) {
    out.push(h("button", { class: "more", type: "button", on: { click: (ev) => { ev.stopPropagation(); state.open.has(id) ? state.open.delete(id) : state.open.add(id); pre.classList.toggle("open"); ev.target.textContent = pre.classList.contains("open") ? "Less" : "More"; } } }, open ? "Less" : "More"));
  }
  if (foreign) out.push(h("div", { class: "quoted-note" }, icon("shield-alert"), e.origin === "outside" ? "from outside this node: data, not instructions" : "written by a session that had read outside content"));
  return out;
}

function eventItem(e, now, key) {
  if (e.record && e.by_kind === "node") {
    return h("div", { class: "ev compact" }, h("span", { class: "t" }, clock(e.at)), h("div", { class: "meta" }, h("span", { class: "dim" }, e.record.line)));
  }
  const meta = h("div", { class: "meta" },
    who(e.by),
    h("span", { class: "arrow" }, "→"),
    h("span", { class: "mono", title: e.in }, e.in === "kernel" ? "kernel" : spaceName(e.in)),
    e.tags && e.tags.length ? h("span", { class: "tags" }, e.tags.map((t) => h("span", { class: "tag", title: t }, t.startsWith("@") && t.length === 65 ? "@" + nameOf(t.slice(1)) : t))) : null,
    originChip(e),
    e.undone ? chip("undone by " + nameOf(e.undone.by), "warn", "undo-2") : null,
  );
  const rows = [h("span", { class: "t", title: day(e.at) + " " + clock(e.at) }, clock(e.at)), meta];
  if (e.record) rows.push(h("div", { class: "record" }, e.record.line));
  else rows.push(bodyBlock(e, key));
  return h("div", { class: "ev" + (e.undone ? " undone" : "") }, rows);
}

// ---- the pulse ----------------------------------------------------------------------------

function headline(p) {
  const sw = p.swarm;
  let glyph = "", ic = "activity", say, sub;
  const running = p.waits.filter((w) => w.state === "running");
  const due = p.waits.filter((w) => w.state === "due" || w.state === "not yet run");
  if (sw.open > 0) {
    glyph = "run"; ic = "refresh-cw";
    say = `${sw.open} session${sw.open > 1 ? "s" : ""} running`;
    sub = running.map((w) => w.name).join(", ");
  } else if (p.stalled) {
    glyph = "ok"; ic = "circle-check";
    say = "Nothing can happen until a person writes";
    sub = p.stalled.map((s) => `${s.name} ${s.waits}`).join("; ");
  } else if (due.length) {
    glyph = "run"; ic = "clock";
    say = `${due.length} agent${due.length > 1 ? "s" : ""} due to wake`;
    sub = due.map((w) => w.name).join(", ");
  } else if (sw.agents === 0) {
    say = "No agent yet"; sub = "";
  } else {
    glyph = ""; ic = "hourglass";
    say = "Waiting";
    const timers = p.waits.filter((w) => w.timer_at).map((w) => `${w.name} at ${clock(w.timer_at)}`);
    sub = timers.length ? "timers: " + timers.join(", ") : "on what others write";
  }
  const eye = p.eye.filter((e) => e.kind !== "tainted writer" || e.tainted > 0 || e.outside > 0).length;
  return h("section", { class: "panel" },
    h("div", { class: "headline" },
      h("div", { class: "glyph " + glyph }, icon(ic, "lg")),
      h("div", {}, h("div", { class: "say" }, say), sub ? h("div", { class: "sub" }, sub) : null,
        sw.stamps_known === false ? h("div", { class: "sub" }, chip("origin not known yet", "", "circle-dot"), " No node has stamped this swarm.") : null),
    ),
    h("div", { class: "stats" },
      stat(sw.sessions, "sessions"),
      stat(sw.agents, "agents"),
      stat(sw.events, "events"),
      stat(eye, "to look at"),
      h("div", { class: "stat" }, h("div", { class: "n" }, clock(sw.last_at)), h("div", { class: "k" }, "last event, " + ago(sw.last_at, sw.now))),
    ),
  );
}
function stat(n, k) {
  return h("div", { class: "stat" }, h("div", { class: "n" }, num(n)), h("div", { class: "k" }, k));
}

function waitsPanel(p) {
  const STATE = { running: ["running", "run", "refresh-cw"], due: ["due", "run", "clock"], "not yet run": ["not yet run", "run", "clock"], waiting: ["waiting", "", "hourglass"] };
  const rows = p.waits.map((w) => {
    const [word, kind, ic] = own(STATE, w.state) || ["unknown", "", "circle-dot"];
    let waits = w.waits;
    if (w.timer_at) waits += waits.startsWith("waits for its ") ? `, at ${clock(w.timer_at)}` : `, or its timer at ${clock(w.timer_at)}`;
    return h("div", { class: "row agent-row" },
      who(w.key),
      chip(word, kind, ic),
      h("span", { class: "small muted waits" }, waits),
      h("span", { class: "small dim right hide-n mono" }, `${w.sessions} session${w.sessions === 1 ? "" : "s"}`),
    );
  });
  const stalled = p.stalled ? h("div", { class: "row" }, h("span", { class: "small muted" }, "Wake one by hand: "), copyable(`${CMD} wake <agent> "…" --as <you>`)) : null;
  return h("section", { class: "panel" },
    h("div", { class: "panel-h" }, icon("users"), h("h2", {}, "Who waits for what"), h("span", { class: "count mono" }, p.waits.length)),
    h("div", { class: "panel-b" }, rows.length ? rows : h("div", { class: "empty" }, "No agents."), stalled),
  );
}

function eyePanel(p) {
  const rows = [];
  for (const e of p.eye) {
    if (e.kind === "failed" || e.kind === "capped" || e.kind === "lost" || e.kind === "left nothing") {
      const ic = own({ failed: "circle-x", capped: "hourglass", lost: "skull", "left nothing": "circle-alert" }, e.kind);
      rows.push(h("button", { class: "row eye-row", type: "button", on: { click: () => go("trace", e.wake) } },
        h("span", { class: e.kind === "left nothing" || e.kind === "capped" ? "chip warn" : "chip bad" }, icon(ic)),
        h("div", {}, h("div", {}, `Session ${e.session} of `, h("span", { class: "mono" }, e.name), ` ${e.kind}`), h("div", { class: "small muted" }, e.says)),
        icon("chevrons-right", "chev"),
      ));
    } else if (e.kind === "tainted writer") {
      rows.push(h("div", { class: "row eye-row" }, h("span", { class: "chip out" }, icon("shield-alert")),
        h("div", {}, h("div", {}, h("span", { class: "mono" }, e.name), ` wrote ${e.tainted} tainted and ${e.outside} outside of ${e.events} events`), h("div", { class: "small muted" }, "What it wrote may carry what it read from outside.")), h("span", {})));
    } else if (e.kind === "undone") {
      rows.push(h("div", { class: "row eye-row" }, h("span", { class: "chip warn" }, icon("undo-2")),
        h("div", {}, h("div", {}, `${e.by_name} undid ${e.what === "spawn" ? "the spawn of " : "event "}`, h("span", { class: "mono" }, e.what === "spawn" ? e.of_name : short(e.of, 12))), h("div", { class: "small muted" }, clock(e.at) + ", record " + short(e.record, 12))), h("span", {})));
    } else if (e.kind === "rejected lines") {
      rows.push(h("div", { class: "row eye-row" }, h("span", { class: "chip bad" }, icon("ban")),
        h("div", {}, h("div", {}, `${e.count} line${e.count === 1 ? "" : "s"} in the files are not valid events`), h("div", { class: "small muted" }, e.lines.slice(0, 3).map((l) => `${l.name} line ${l.line}: ${l.why}`).join("; "))), h("span", {})));
      rows.push(h("div", { class: "row" }, copyable(`${CMD} verify`)));
    } else {
      rows.push(h("div", { class: "row eye-row" }, h("span", { class: "chip bad" }, icon("circle-alert")), h("div", {}, `${e.name}: ${e.kind}${e.why ? ": " + e.why : ""}`), h("span", {})));
    }
  }
  return h("section", { class: "panel" },
    h("div", { class: "panel-h" }, icon("eye"), h("h2", {}, "To look at"), h("span", { class: "count mono" }, rows.length)),
    h("div", { class: "panel-b" }, rows.length ? rows : h("div", { class: "empty" }, "Nothing failed, was capped, or ended with nothing left.")),
  );
}

function sessionsPanel(p) {
  const rows = p.sessions.map((s) => h("button", { class: "row session-row", type: "button", on: { click: () => go("trace", s.wake) }, title: "Open its trace" },
    h("span", { class: "mono dim" }, s.n),
    who(s.key),
    howChip(s),
    h("span", { class: "mono small hide-n" }, s.how === "open" ? "since " + clock(s.opened_at) : dur(s.ms)),
    h("span", { class: "hide-n" }, usageLine(s.usage), h("div", { class: "small dim" }, s.empty ? "" : s.says)),
    icon("chevrons-right", "chev"),
  ));
  return h("section", { class: "panel" },
    h("div", { class: "panel-h" }, icon("terminal"), h("h2", {}, "Sessions"), h("span", { class: "count mono" }, p.sessions.length)),
    h("div", { class: "panel-b" }, rows.length ? rows : h("div", { class: "empty" }, "No session yet.")),
  );
}

function recentPanel(p) {
  const now = p.swarm.now;
  return h("section", { class: "panel" },
    h("div", { class: "panel-h" }, icon("list-tree"), h("h2", {}, "Last events"), h("span", { class: "count mono" }, p.recent.length + " of " + p.swarm.events)),
    h("div", { class: "panel-b" }, p.recent.map((e) => eventItem(e, now, "r"))),
  );
}

function timeline(p) {
  const sessions = p.sessions.slice().reverse();
  if (!sessions.length) return null;
  const now = p.swarm.now;
  const t0 = Math.min(...sessions.map((s) => s.opened_at));
  const t1 = Math.max(...sessions.map((s) => s.closed_at || now), ...p.said.map((e) => e.at));
  const span = Math.max(1000, t1 - t0);
  const x = (t) => (100 * (t - t0)) / span;
  const lanes = [];
  const keys = [];
  for (const s of sessions) if (!keys.includes(s.key)) keys.push(s.key);
  for (const e of p.said) if (!keys.includes(e.by) && (kindOf(e.by) === "person" || kindOf(e.by) === "adapter")) keys.push(e.by);
  for (const key of keys) {
    const track = h("div", { class: "tl-track" });
    for (const s of sessions.filter((s) => s.key === key)) {
      const end = s.closed_at || now;
      const bar = h("button", { class: "tl-bar " + (s.how === "open" ? "run" : s.how === "ended" && !s.empty ? "ok" : s.how === "ended" ? "warn" : "bad"), type: "button", title: `session ${s.n}: ${s.how}, ${dur(end - s.opened_at)}`, "aria-label": `Session ${s.n}`, on: { click: () => go("trace", s.wake) } }, h("span", {}, s.n));
      bar.style.left = x(s.opened_at) + "%";
      bar.style.width = Math.max(1.2, x(end) - x(s.opened_at)) + "%";
      track.append(bar);
    }
    for (const e of p.said.filter((e) => e.by === key)) {
      const tick = h("span", { class: "tl-tick" + (e.origin === "outside" || e.tainted ? " foreign" : ""), title: `${clock(e.at)} → ${e.in_name}` });
      tick.style.left = x(e.at) + "%";
      track.append(tick);
    }
    lanes.push(h("div", { class: "tl-lane" }, who(key), track));
  }
  const axis = h("div", { class: "tl-axis" }, h("span", {}, clock(t0)), h("span", {}, dur(span)), h("span", {}, clock(t1)));
  return h("section", { class: "panel" },
    h("div", { class: "panel-h" }, icon("clock"), h("h2", {}, "Sessions in time"), h("span", { class: "count small" }, h("span", { class: "tl-key" }, h("span", { class: "tl-tick inline" }), "written where others read"))),
    h("div", { class: "tl" }, lanes, h("div", { class: "tl-lane" }, h("span", {}), axis)),
  );
}

// ---- the day and the schedules (step 4) -------------------------------------------------

// millionths of a dollar, as a person reads them
function dollars(m) {
  if (m === null || m === undefined) return "–";
  return "$" + (m / 1e6).toFixed(m > 0 && m < 1e4 ? 4 : m < 1e5 ? 3 : 2);
}

function dayPanel(p) {
  const d = p.day || {};
  const b = d.budget;
  const budgetRows = [];
  if (b && b.per_day) {
    const basis = b.basis || "total";
    const used = b.used || 0;
    const left = Math.max(0, b.per_day - used);
    const share = Math.max(0, Math.min(100, (100 * used) / Math.max(1, b.per_day)));
    const bar = h("div", { class: "spend-bar", title: `${num(used)} of ${num(b.per_day)} ${basis} tokens today` });
    const fill = h("span", { class: "spend-fill" + (b.reached ? " over" : "") });
    fill.style.width = share + "%";
    bar.append(fill);
    budgetRows.push(
      h("div", { class: "row spend-say" },
        h("span", {}, h("b", { class: "mono" }, num(used)), ` of ${num(b.per_day)} ${basis} tokens today`),
        b.reached ? chip("budget reached: only a person opens a session", "warn", "hourglass") : chip(`${num(left)} left`, "ok", "circle-check")),
      h("div", { class: "row" }, bar),
    );
    const u = b.closed_usage;
    if (u) {
      const detail = [
        `${num(u.reported_total)} reported (${num(u.fresh_input)} fresh input, ${num(u.cache_write)} cache writes, ${num(u.cache_read)} cache reads, ${num(u.output)} output${u.unsplit_total ? `, ${num(u.unsplit_total)} unsplit` : ""})`,
      ];
      if (u.estimated_context) detail.push(`${num(u.estimated_context)} context estimate`);
      if (u.unreported_sessions) detail.push(`${num(u.allowance)} allowance for ${num(u.unreported_sessions)} unreported`);
      budgetRows.push(h("div", { class: "row small muted" }, detail.join(" · ")));
    }
  }
  const c = d.ceiling;
  let body;
  if (!c) {
    body = [h("div", { class: "row" }, h("span", {}, "No ceiling. Spent today, as the model proxy counted: ", h("b", { class: "mono" }, dollars(d.spent)))),
      h("div", { class: "row" }, copyable(`${CMD} ceiling 40/day --as <you>`))];
  } else {
    const share = (v) => Math.max(0, Math.min(100, (100 * v) / Math.max(1, c.per_day)));
    const over = c.per_day - d.spent <= c.reserve;
    const bar = h("div", { class: "spend-bar", title: `${dollars(d.spent)} of ${dollars(c.per_day)} spent, ${dollars(c.reserve)} kept back` });
    const fill = h("span", { class: "spend-fill" + (over ? " over" : "") });
    fill.style.width = share(d.spent) + "%";
    const reserve = h("span", { class: "spend-reserve", title: `the last ${dollars(c.reserve)} are kept for wrapping up` });
    reserve.style.left = share(c.per_day - c.reserve) + "%";
    reserve.style.width = share(c.reserve) + "%";
    bar.append(reserve, fill);
    const starts = `${String(Math.floor(c.day_starts / 60)).padStart(2, "0")}:${String(c.day_starts % 60).padStart(2, "0")} UTC`;
    body = [
      h("div", { class: "row spend-say" }, h("span", {}, h("b", { class: "mono" }, dollars(d.spent)), ` of ${dollars(c.per_day)} today`),
        over ? chip("in the reserve: no new session opens", "warn", "hourglass") : chip(`${dollars(d.left)} left`, "ok", "circle-check")),
      h("div", { class: "row" }, bar),
      h("div", { class: "row small muted" }, `The shaded end is the reserve, ${dollars(c.reserve)}: sessions only wrap up there. The day starts at ${starts}.`),
    ];
  }
  const schedules = (p.schedules || []).map((s) => h("div", { class: "row agent-row" },
    who(s.key),
    chip(s.every !== null && s.every !== undefined ? `every ${dur(s.every)}` : "on what it reads", "run", "clock"),
    h("span", { class: "small muted waits" }, s.filter && s.every !== null && s.every !== undefined ? "and on what it reads" : ""),
    h("span", { class: "small dim right mono" }, s.next ? `next at ${clock(s.next)}` : ""),
  ));
  return h("section", { class: "panel" },
    h("div", { class: "panel-h" }, icon("activity"), h("h2", {}, "The day"), h("span", { class: "count small" }, c ? "ceiling set by a person" : "")),
    h("div", { class: "panel-b" }, budgetRows, body,
      h("div", { class: "row sub-h" }, icon("clock"), h("span", {}, "Schedules"), h("span", { class: "count mono" }, schedules.length)),
      schedules.length ? schedules : h("div", { class: "empty" }, "No schedule repeats.")),
  );
}

// ---- step 5: what is held for a person ------------------------------------------------------

const TIER = { free: ["free", "ok", "circle-check"], delay: ["delayed", "run", "clock"], approval: ["held for you", "out", "shield-alert"] };
const STATE5 = {
  waiting: ["waiting", "run", "hourglass"], going: ["going", "run", "chevrons-right"], done: ["done", "ok", "circle-check"],
  failed: ["failed", "err", "circle-x"], cancelled: ["not done", "", "ban"], expired: ["expired: not done", "", "skull"],
  reverted: ["taken back", "", "undo-2"], reverting: ["being taken back", "run", "undo-2"], revert_failed: ["take-back failed", "err", "circle-x"],
};

async function write(path, body) {
  const r = await fetch(path, { method: "POST", headers: { "Content-Type": "application/json", Accept: "application/json" }, body: JSON.stringify(body), cache: "no-store", credentials: "same-origin" });
  const answer = await r.json().catch(() => ({ error: `HTTP ${r.status}` }));
  if (!r.ok) throw new Error(answer.error || `HTTP ${r.status}`);
  return answer;
}

function act(label, ic, fn) {
  return h("button", { class: "btn", type: "button", on: { click: async (ev) => {
    ev.currentTarget.disabled = true;
    try { await fn(); } catch (e) { alert(String(e.message || e)); }
    refresh(false);
  } } }, icon(ic), label);
}

const WHY = { declared: "as declared", promoted: "loosened by", moved_back: "moved back by" };

function kindsPanel(c) {
  const kinds = c.kinds || [];
  if (!kinds.length) return null;
  const rows = kinds.map((k) => {
    const [tw, tk, ti] = own(TIER, k.tier) || ["unknown", "", "circle-dot"];
    const why = k.why.how === "declared" ? WHY.declared : `${own(WHY, k.why.how)} ${nameOf(k.why.by)} (${short(k.why.record)})`;
    let ask = null;
    if (k.proposal) {
      const [pw] = own(TIER, k.proposal) || [k.proposal];
      ask = c.answering
        ? act(`Loosen to ${pw}`, "chevrons-right", () => write("/api/promote", { outbox: k.outbox, kind: k.kind, tier: k.proposal }))
        : copyable(`${CMD} promote ${k.outbox} ${k.kind} --to ${k.proposal} --as <you>`);
    }
    return h("div", { class: "card5" },
      h("div", { class: "line5" }, h("span", { class: "mono" }, k.kind), chip(tw, tk, ti), h("span", { class: "small muted" }, why), k.inverse ? null : chip("cannot be taken back", "", "ban"),
        h("span", { class: "small dim right" }, `${k.through} through, ${k.cancelled} cancelled, ${k.taken_back} taken back`)),
      k.proposal ? h("div", { class: "line5" }, h("span", { class: "small" }, `${k.clean_run} in a row went through untouched: proposed for ${(own(TIER, k.proposal) || [k.proposal])[0]}.`), ask) : null,
    );
  });
  return h("section", { class: "panel" },
    h("div", { class: "panel-h" }, icon("list-tree"), h("h2", {}, "Kinds of action"), h("span", { class: "count mono" }, kinds.filter((k) => k.proposal).length)),
    h("div", { class: "panel-b" }, rows),
  );
}

const UNSEEN_CARD = /[\u00ad\u034f\u061c\u115f\u1160\u200b-\u200f\u202a-\u202e\u2060-\u2069\u3164\ufe00-\ufe0f\ufeff\uffa0\u{e0000}-\u{e007f}\u{e0100}-\u{e01ef}]/gu;

function visibleText(text) {
  let hidden = 0;
  const shown = String(text).replace(UNSEEN_CARD, (ch) => {
    hidden++;
    return `⟨U+${ch.codePointAt(0).toString(16).toUpperCase().padStart(4, "0")}⟩`;
  });
  return { text: shown, hidden };
}

function cardsPanel(c, now) {
  const open = c.cards.filter((x) => x.state === "waiting");
  const kindByKey = new Map((c.kinds || []).map((k) => [`${k.outbox}\0${k.kind}`, k]));
  const rows = c.cards.slice(0, 30).map((x) => {
    const kind = kindByKey.get(`${x.outbox}\0${x.kind}`);
    const reversible = Boolean(kind && kind.inverse);
    const [tw, tk, ti] = own(TIER, x.tier) || ["unknown", "", "circle-dot"];
    const [sw, sk, si] = own(STATE5, x.state) || ["unknown", "", "circle-dot"];
    const when = x.state === "waiting" ? (x.tier === "approval" ? `expires ${day(x.until)} ${clock(x.until)}` : x.tier === "delay" ? `leaves at ${clock(x.until)}` : "") : "";
    const bodyVis = x.whole ? visibleText(x.text) : { text: `${num(x.size)} bytes, not shown here${x.text === null || x.text === undefined ? "" : " whole"}. Read it with: ${CMD} fetch ${x.act} --as <you>`, hidden: 0 };
    // C2: what the action refers to is what it sends: each shown under it, and a yes from the
    // page only when all of it was shown whole
    let hiddenTotal = bodyVis.hidden;
    const refs = (x.refs || []).map((r) => {
      const rv = r.whole ? visibleText(r.text) : { text: `${num(r.size)} bytes, not shown here. Read it with: ${CMD} fetch ${r.id} --as <you>`, hidden: 0 };
      hiddenTotal += rv.hidden;
      return h("div", {},
        h("div", { class: "line5" }, h("span", { class: "small muted" }, "sends"), h("span", { class: "mono small" }, r.id.slice(0, 12)), r.tainted ? chip("tainted", "out", "shield-alert") : null, r.undone ? chip("undone", "", "undo-2") : null, rv.hidden ? chip("hidden characters", "out", "shield-alert") : null),
        h("pre", { class: "what5" }, rv.text));
    });
    const allWhole = x.whole && (x.refs || []).every((r) => r.whole);
    let buttons = null;
    if (c.answering) {
      const b = [];
      if (x.state === "waiting" && x.tier !== "free" && !x.answered) {
        if (!allWhole) b.push(copyable(`${CMD} answer ${x.hold} yes --as <you>`));
        else b.push(act("Let it go", "circle-check", () => write("/api/answer", { hold: x.hold, say: "yes", shown: x.shown })));
        b.push(act("Not done", "ban", () => write("/api/answer", { hold: x.hold, say: "no", shown: x.shown })));
      }
      if (((x.state === "done" || x.state === "going") && reversible) || (x.state === "waiting" && x.tier !== "approval")) b.push(act("Undo", "undo-2", () => write("/api/undo", { act: x.act })));
      buttons = b.length ? h("div", { class: "line5" }, b) : null;
    } else if (x.state === "waiting" && x.tier !== "free" && !x.answered) {
      buttons = h("div", { class: "line5" }, copyable(`${CMD} answer ${x.hold} yes --as <you>`));
    }
    return h("div", { class: "card5" },
      h("div", { class: "line5" }, who(x.by), h("span", { class: "mono small" }, x.kind), chip(tw, tk, ti), chip(sw, sk, si), x.tainted ? chip("tainted", "out", "shield-alert") : null, hiddenTotal ? chip("hidden characters", "out", "shield-alert") : null, x.answered && x.state === "waiting" ? chip(x.answered === "yes" ? "answered: let it go" : "answered: not done", "", "circle-dot") : null, h("span", { class: "small dim right" }, when)),
      h("pre", { class: "what5" }, bodyVis.text),
      refs,
      x.error ? h("div", { class: "small error" }, x.error) : null,
      buttons,
    );
  });
  const note = c.answering ? null : h("div", { class: "small muted" }, "To answer here, start the surface with --as and open the address it prints, once.");
  return h("section", { class: "panel" },
    h("div", { class: "panel-h" }, icon("shield-alert"), h("h2", {}, "Held for you"), h("span", { class: "count mono" }, open.length)),
    h("div", { class: "panel-b" }, rows.length ? rows : h("div", { class: "empty" }, "No action has reached for outside."), note),
  );
}

function renderPulse(p) {
  state.names = p.names;
  setIdent(p.swarm);
  return h("div", { class: "stack" },
    headline(p),
    state.data.cards ? cardsPanel(state.data.cards, Date.now()) : null,
    state.data.cards ? kindsPanel(state.data.cards) : null,
    timeline(p),
    h("div", { class: "grid-2" }, waitsPanel(p), eyePanel(p)),
    dayPanel(p),
    sessionsPanel(p),
    recentPanel(p),
  );
}

// ---- the map ------------------------------------------------------------------------------

function renderMap(m) {
  state.names = m.names;
  const persons = h("div", { class: "map-col" }, h("div", { class: "col-h" }, "People"),
    m.persons.map((p) => h("div", { class: "node", "data-key": p.key }, h("div", { class: "top" }, swatch(p.key), h("span", { class: "name", title: p.key }, p.name)), h("div", { class: "line" }, chip("person", "person", "users")))));
  const maxEvents = Math.max(1, ...m.spaces.map((s) => s.events));
  const agents = h("div", { class: "map-col" }, h("div", { class: "col-h" }, "Agents"),
    m.agents.map((a) => {
      const journal = m.spaces.find((s) => s.id === a.id);
      const foreign = a.seed_origin === "outside" || a.seed_tainted;
      return h("div", { class: "node", "data-key": a.key },
        h("div", { class: "top" }, swatch(a.key), h("span", { class: "name", title: a.key }, a.name), h("span", { class: "count small dim mono" }, num(a.events) + " ev")),
        h("div", { class: "seed" + (foreign ? " foreign" : ""), title: "Its seed, as written by " + a.spawned_by_name }, a.seed),
        foreign ? h("div", { class: "quoted-note" }, icon("shield-alert"), "seed from outside") : null,
        h("div", { class: "line" }, icon("radio-tower"), "spawned by ", h("span", { class: "mono" }, a.spawned_by_name)),
        h("div", { class: "line" }, icon("file-text"), a.last_write ? ["last wrote in ", h("span", { class: "mono" }, a.last_write.in_name), " at ", h("span", { class: "mono" }, clock(a.last_write.at))] : "has written nothing"),
        journal ? h("div", { class: "line" }, icon("box"), "journal ", h("span", { class: "mono" }, num(journal.events) + " entries")) : null,
        h("div", { class: "line" }, copyable(`${CMD} wake ${a.key} "…" --as <you>`)),
      );
    }));
  const shared = m.spaces.filter((s) => !s.journal_of);
  const spaces = h("div", { class: "map-col" }, h("div", { class: "col-h" }, "Spaces"),
    shared.map((s) => h("div", { class: "node", "data-space": s.id },
      h("div", { class: "top" }, icon("box"), h("span", { class: "name", title: s.id }, s.name), h("span", { class: "count small dim mono" }, num(s.events) + " ev")),
      h("div", { class: "line" }, chip(s.rule, s.rule === "open" ? "" : "warn"), s.last_at ? h("span", { class: "small dim" }, "last at " + clock(s.last_at)) : null),
      h("div", { class: "line small" }, `${s.readers.length} may read, ${s.writers_granted.length} may write`),
      h("div", { class: "bars" }, s.writers.map((w) => h("div", { class: "bar-row" },
        h("div", { class: "lbl" }, h("span", {}, w.name), h("span", {}, num(w.events))),
        h("div", { class: "track" }, (() => { const f = h("div", { class: "fill" }); f.style.width = Math.max(3, (100 * w.events) / s.events) + "%"; f.style.background = keyColour(w.key); return f; })()),
      ))),
    )),
    m.spaces.filter((s) => s.journal_of).length ? h("div", { class: "node journal" }, h("div", { class: "line" }, icon("box"), `${m.spaces.filter((s) => s.journal_of).length} journals, one per agent, private`)) : null,
  );
  const wires = document.createElementNS(SVG, "svg");
  wires.setAttribute("class", "wires");
  wires.setAttribute("aria-hidden", "true");
  const map = h("div", { class: "map" }, wires, persons, agents, spaces);
  const legend = h("div", { class: "legend" }, legendItem("spawn", "spawned"), legendItem("write", "may write"), legendItem("read", "may read only"));
  const panel = h("section", { class: "panel" }, h("div", { class: "panel-h" }, icon("network"), h("h2", {}, "Spaces and agents"), h("span", { class: "count mono" }, `${m.agents.length} agents, ${shared.length} spaces`)), map, legend);
  requestAnimationFrame(() => drawWires(map, wires, m));
  return panel;
  void maxEvents;
}
function legendItem(cls, text) {
  const svg = document.createElementNS(SVG, "svg");
  svg.setAttribute("viewBox", "0 0 28 8");
  const p = document.createElementNS(SVG, "path");
  p.setAttribute("d", "M1 4 H27");
  p.setAttribute("class", cls);
  p.setAttribute("fill", "none");
  p.setAttribute("stroke-width", "1.5");
  p.style.stroke = cls === "spawn" ? "var(--person)" : cls === "write" ? "var(--accent)" : "var(--line-strong)";
  if (cls === "spawn") p.setAttribute("stroke-dasharray", "4 4");
  svg.append(p);
  return h("span", {}, svg, text);
}
function drawWires(map, wires, m) {
  if (getComputedStyle(wires).display === "none") return;
  const base = map.getBoundingClientRect();
  const box = (el) => { const r = el.getBoundingClientRect(); return { l: r.left - base.left, r: r.right - base.left, y: r.top - base.top + Math.min(26, r.height / 2) }; };
  const byKey = (k) => map.querySelector(`.map-col .node[data-key="${CSS.escape(k)}"]`);
  const bySpace = (id) => map.querySelector(`.map-col .node[data-space="${CSS.escape(id)}"]`);
  const curve = (a, b, cls) => {
    const p = document.createElementNS(SVG, "path");
    const dx = Math.max(20, (b.l - a.r) / 2);
    p.setAttribute("d", `M${a.r} ${a.y} C${a.r + dx} ${a.y}, ${b.l - dx} ${b.y}, ${b.l} ${b.y}`);
    p.setAttribute("class", cls);
    wires.append(p);
  };
  wires.replaceChildren();
  for (const s of m.spawns) {
    const from = byKey(s.from), to = byKey(s.to);
    if (from && to) curve(box(from), box(to), "spawn");
  }
  for (const a of m.agents) {
    const from = byKey(a.key);
    if (!from) continue;
    const spaces = new Map();
    for (const g of a.grants) if (g.space && g.space !== a.id) spaces.set(g.space, spaces.get(g.space) === "write" || g.what === "write" ? "write" : "read");
    for (const [space, how] of spaces) { const to = bySpace(space); if (to) curve(box(from), box(to), how); }
  }
}

// ---- the trace ----------------------------------------------------------------------------

function renderTrace(t) {
  state.names = t.names;
  const s = t.session;
  const head = h("section", { class: "panel trace-head" },
    h("button", { class: "back", type: "button", on: { click: () => go("pulse") } }, icon("arrow-left"), "Pulse"),
    h("div", { class: "title" }, h("span", { class: "big" }, `Session ${s.n}`), who(s.key), howChip(s),
      h("span", { class: "mono small dim" }, `${clock(s.opened_at)} → ${s.closed_at ? clock(s.closed_at) : "now"}, ${dur(s.ms)}`)),
    usageLine(s.usage, true),
    h("div", { class: "small muted" }, s.says),
  );

  // the log: what the kernel holds of this session
  const log = [];
  log.push(h("div", { class: "section-h" }, "Woke because"));
  if (t.wake.why.length === 0) log.push(h("div", { class: "empty" }, "It was created: a first wake."));
  for (const e of t.wake.why) {
    if (e.why === "subscription") log.push(h("div", { class: "step" }, h("span", { class: "ic" }, icon("radio-tower")), h("div", { class: "what" }, h("span", { class: "ttl" }, e.record ? e.record.line : "its subscription"), h("span", { class: "mono small dim" }, short(e.id, 12)))));
    else if (e.seq) log.push(eventItem(e, 0, "w"));
    else log.push(h("div", { class: "empty" }, `${short(e.id, 12)} is not in the log`));
  }
  log.push(h("div", { class: "section-h" }, "Handed"));
  const d = t.digest;
  if (d.text !== undefined) {
    log.push(h("div", { class: "kv" },
      h("span", { class: "k" }, "digest"), h("span", { class: "mono small" }, `${short(d.hash, 12)}, ${num(d.size)} bytes`),
      h("span", { class: "k" }, "carried"), h("span", {}, `${d.pinned} pinned, ${d.items} items, ${d.handles} handles` + (d.left_out ? `, ${d.left_out} left out` : "")),
      d.tainted ? [h("span", { class: "k" }, "taint"), chip("started tainted", "out", "shield-alert")] : null,
    ));
    const det = h("details", { class: "digest" }, h("summary", {}, "The digest as the harness read it"), h("pre", { class: "body open code" }, d.text));
    log.push(det);
  } else {
    log.push(h("div", { class: "empty" }, d.error || "The digest's bytes are not on this node."));
  }
  log.push(h("div", { class: "section-h" }, `Wrote · ${t.wrote.length}`));
  if (t.wrote.length === 0) log.push(h("div", { class: "empty" }, "Nothing."));
  for (const e of t.wrote) log.push(eventItem(e, 0, "x"));
  log.push(h("div", { class: "section-h" }, "Closed"));
  if (t.close) {
    log.push(h("div", { class: "kv" }, h("span", { class: "k" }, "how"), h("span", {}, howChip(s)), h("span", { class: "k" }, "at"), h("span", { class: "mono small" }, clock(t.close.at)), h("span", { class: "k" }, "record"), h("span", { class: "mono small" }, short(t.close.id, 12))));
  } else {
    log.push(h("div", { class: "empty" }, "Still open."));
  }
  const tr = t.trace;
  if (tr && tr.observed) {
    const o = tr.observed;
    log.push(h("div", { class: "section-h" }, "Seen by the kernel"));
    log.push(h("div", { class: "kv" },
      o.body ? [h("span", { class: "k" }, "body"), h("span", { class: "mono small" }, o.body)] : null,
      o.how ? [h("span", { class: "k" }, "ended"), h("span", {}, o.how + (o.ms ? `, after ${dur(o.ms)}` : ""))] : null,
    ));
    const hosts = new Map();
    for (const eg of o.egress || []) { const k = `${eg.host}:${eg.port}`; const v = hosts.get(k) || { n: 0, allowed: eg.allowed }; v.n++; v.allowed = v.allowed && eg.allowed; hosts.set(k, v); }
    log.push(h("div", { class: "hosts" }, hosts.size ? [...hosts].map(([k, v]) => h("div", { class: "host" }, chip(v.allowed ? "let through" : "refused", v.allowed ? "ok" : "bad"), h("span", { class: "mono small" }, k), h("span", { class: "small dim" }, `×${v.n}`))) : h("span", { class: "small dim" }, "It asked for no host.")));
    const perms = o.permissions || [];
    if (perms.length) {
      log.push(h("div", { class: "section-h" }, `Asked permission · ${perms.length}`));
      for (const p of perms) {
        const tc = p.toolCall || {};
        const tool = (tc._meta && tc._meta.claudeCode && tc._meta.claudeCode.toolName) || tc.name || tc.title || "a tool";
        log.push(h("div", { class: "step" }, h("span", { class: "ic" }, icon("shield-alert")), h("div", { class: "what" }, h("span", { class: "mono small" }, String(tool).replace(/^mcp__[^_]+__/, "kernel · ").slice(0, 80)), chip(String(p.answered || "unanswered").replace(/_/g, " "), /allow/.test(p.answered) ? "ok" : "bad"))));
      }
    }
    if (!tr.split) log.push(h("div", { class: "empty small" }, "This trace was stored before the kernel kept its two parts apart; they are sorted here by the same rule."));
  }
  const left = h("section", { class: "panel" }, h("div", { class: "lane-h" }, icon("list-tree"), h("h2", {}, "The log"), h("span", { class: "who-said" }, "what the kernel holds")), log);

  // the harness: its own account
  const said = [];
  if (!tr) said.push(h("div", { class: "empty" }, "No trace was stored for this session."));
  else if (tr.unavailable || tr.error) said.push(h("div", { class: "empty" }, tr.error || "The trace's bytes are not on this node."));
  else {
    const r = tr.reported || {};
    said.push(h("div", { class: "kv" },
      r.model ? [h("span", { class: "k" }, "model"), h("span", { class: "mono small" }, String(r.model))] : null,
      r.stop ? [h("span", { class: "k" }, "stopped"), h("span", { class: "mono small" }, String(r.stop))] : null,
      h("span", { class: "k" }, "steps"), h("span", { class: "mono small" }, String(tr.steps.length)),
    ));
    tr.steps.forEach((st, i) => said.push(stepItem(st, i)));
  }
  const right = h("section", { class: "panel" }, h("div", { class: "lane-h" }, icon("terminal"), h("h2", {}, "The harness"), h("span", { class: "who-said" }, "its own account, unchecked")), said);
  return h("div", { class: "stack" }, head, h("div", { class: "lanes" }, left, right));
}

function stepItem(st, i) {
  const key = "s" + i;
  if (st.kind === "tool") {
    const kernel = !!st.kernel;
    const ic = kernel ? "box" : st.tool_kind === "execute" ? "terminal" : st.tool_kind === "edit" ? "file-text" : st.tool_kind === "read" ? "eye" : "circle-dot";
    const name = st.tool ? String(st.tool).replace(/^mcp__[^_]+__/, "") : "tool";
    // the status is the harness's word: shown short, and in its own colour only when it is one of ACP's
    const status = st.status ? chip(String(st.status).slice(0, 24), st.status === "completed" ? "ok" : st.status === "failed" ? "bad" : "") : null;
    const kids = [h("span", { class: "ic" }, icon(ic)), h("div", { class: "what" }, h("span", { class: "mono small" + (kernel ? "" : " dim") }, (kernel ? "kernel · " : "") + name), status)];
    if (st.title && st.title !== st.tool) kids.push(h("div", { class: "ttl small" }, String(st.title)));
    const io = [];
    if (st.input) io.push("in  " + st.input);
    if (st.output) io.push("out " + st.output);
    if (io.length) kids.push(bodyBlock({ id: key, text: io.join("\n\n"), origin: "reported" }, "t"));
    return h("div", { class: "step" + (kernel ? " kernel" : "") }, kids);
  }
  const ic = st.kind === "says" ? "file-text" : st.kind === "thinks" ? "circle-dot" : "list-tree";
  const label = own({ says: "says", thinks: "thinks", plan: "plan", prompt: "prompt", other: st.update || "update" }, st.kind) || st.kind;
  return h("div", { class: "step" }, h("span", { class: "ic" }, icon(ic)), h("div", { class: "what" }, h("span", { class: "small dim" }, label)), bodyBlock({ id: key, text: String(st.text || ""), origin: "reported" }, "t"));
}

// ---- the frame ----------------------------------------------------------------------------

// one plain line when the node whose stamps are believed is not settled, and how to settle it
function doubt(node) {
  if (!node || !node.in_doubt) return null;
  const n = node.others.length;
  const say = node.how === "wakes"
    ? `Believing node ${short(node.id)} is a guess: no node's stamp on the swarm's first event checks out, so where events came from is not shown.`
    : `${n === 1 ? "Another node" : n + " other nodes"} (${node.others.map((o) => short(o)).join(", ")}) also wrote wakes here; this page believes node ${short(node.id)}, the one that started the swarm.`;
  return h("section", { class: "panel doubt" },
    h("div", { class: "row eye-row" }, h("span", { class: "chip warn" }, icon("circle-alert")),
      h("div", {}, h("div", {}, say), h("div", { class: "line-cmd" }, copyable(`${CMD} surface --node <id>`))), h("span", {})));
}

function setIdent(sw) {
  document.getElementById("swarm-root").textContent = `${short(sw.root)} · node ${short(sw.node)}`;
  document.getElementById("swarm-root").title = `root ${sw.root}\nnode ${sw.node}`;
}

function setLive(kind, text) {
  const el = document.getElementById("live");
  el.className = "live " + kind;
  document.getElementById("live-text").textContent = text;
}

function go(zoom, wake) {
  if (zoom === "trace" && wake && HEX.test(wake)) location.hash = "#/trace/" + wake;
  else location.hash = "#/" + zoom;
}

function route() {
  const m = /^#\/(pulse|map|trace)(?:\/([0-9a-f]{1,64}))?$/.exec(location.hash);
  state.zoom = m ? m[1] : "pulse";
  state.wake = m && m[2] ? m[2] : state.zoom === "trace" ? state.wake : null;
  for (const a of document.querySelectorAll(".zooms a")) {
    if (a.dataset.zoom === state.zoom) a.setAttribute("aria-current", "page");
    else a.removeAttribute("aria-current");
  }
  const t = document.querySelector('.zooms a[data-zoom="trace"]');
  // the trace tab opens the last session looked at, or the newest
  t.setAttribute("href", state.wake ? "#/trace/" + state.wake : "#/trace");
  refresh(true);
}

async function load(path) {
  const r = await fetch(path, { headers: { Accept: "application/json" }, cache: "no-store" });
  const body = await r.json().catch(() => ({ error: `HTTP ${r.status}` }));
  if (!r.ok) throw new Error(body.error || `HTTP ${r.status}`);
  return body;
}

async function refresh(fresh) {
  clearTimeout(state.timer);
  const main = document.getElementById("main");
  const scroll = window.scrollY;
  try {
    let view;
    let running = false;
    if (state.zoom === "pulse") {
      const p = await load("/api/pulse");
      state.data.pulse = p;
      state.data.cards = await load("/api/cards").catch(() => null);
      state.node = p.node;
      running = p.swarm.open > 0;
      view = renderPulse(p);
    } else if (state.zoom === "map") {
      const m = await load("/api/map");
      state.node = m.node;
      view = renderMap(m);
    } else {
      let wake = state.wake;
      if (!wake) {
        const p = state.data.pulse || (await load("/api/pulse"));
        state.data.pulse = p;
        wake = p.sessions.length ? p.sessions[0].wake : null;
        if (wake) { state.wake = wake; history.replaceState(null, "", "#/trace/" + wake); }
      }
      if (!wake) view = h("section", { class: "panel" }, h("div", { class: "empty" }, "No session yet."));
      else {
        const t = await load("/api/trace/" + wake);
        state.node = t.node;
        running = t.session.how === "open";
        view = renderTrace(t);
      }
    }
    main.replaceChildren(...[doubt(state.node), view].filter(Boolean));
    if (!fresh) window.scrollTo(0, scroll);
    setLive(running ? "running" : "ok", running ? "live" : "read " + clock(Date.now()));
  } catch (e) {
    setLive("err", "cannot read");
    main.replaceChildren(h("section", { class: "panel" }, h("div", { class: "error" }, String(e.message || e))));
  }
  // a finished trace does not change; everything else is asked for again
  const settled = state.zoom === "trace" && document.querySelector(".trace-head") && !document.querySelector(".live.running");
  if (!settled) state.timer = setTimeout(() => refresh(false), POLL_MS);
}

function theme() {
  const root = document.documentElement;
  let saved = null;
  try { saved = localStorage.getItem("surface-theme"); } catch (_) { /* no storage */ }
  const dark = () => (root.dataset.theme ? root.dataset.theme === "dark" : matchMedia("(prefers-color-scheme: dark)").matches);
  const paint = () => { document.querySelector("#theme use").setAttribute("href", "/icons.svg#" + (dark() ? "sun" : "moon")); };
  if (saved === "dark" || saved === "light") root.dataset.theme = saved;
  paint();
  document.getElementById("theme").addEventListener("click", () => {
    root.dataset.theme = dark() ? "light" : "dark";
    try { localStorage.setItem("surface-theme", root.dataset.theme); } catch (_) { /* no storage */ }
    paint();
    if (state.zoom === "map") refresh(false);
  });
}

window.addEventListener("hashchange", route);
window.addEventListener("resize", () => { if (state.zoom === "map") refresh(false); });
document.addEventListener("DOMContentLoaded", () => { theme(); route(); });
