// TwinGym console. Everything shown comes from /_twin/* descriptors and state;
// nothing here knows about any particular service.
"use strict";

const TOKEN_KEY = "twingym.adminToken";
const CHAOS_PRESET = { seed: 7, rate_limit_prob: 0.25, latency_ms: 300 };
const LOG_LIMIT = 200;
const POLL_MS = 2000;

const $ = (id) => document.getElementById(id);

const ui = {
  services: [],
  service: null,
  resource: null,
  state: null,
  invariants: {},
  log: [],
  lastStateJson: "",
  busy: false,
};

// ---------- DOM helpers (textContent only; data never becomes markup) ----------

function h(tag, props, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props || {})) {
    if (v == null || v === false) continue;
    if (k === "class") el.className = v;
    else if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else el.setAttribute(k, v === true ? "" : v);
  }
  for (const c of children.flat()) {
    if (c == null || c === false) continue;
    el.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  return el;
}

function toast(message, kind) {
  const el = $("toast");
  el.textContent = message;
  el.className = "toast" + (kind ? " " + kind : "");
  el.hidden = false;
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => (el.hidden = true), 2600);
}

// ---------- API ----------

class Unauthorized extends Error {}

async function api(method, path, body) {
  const headers = {};
  const token = localStorage.getItem(TOKEN_KEY);
  if (token) headers["X-TwinGym-Admin-Token"] = token;
  if (body !== undefined) headers["Content-Type"] = "application/json";
  const res = await fetch("/_twin" + path, {
    method,
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (res.status === 401) {
    askToken();
    throw new Unauthorized("Admin token required");
  }
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(data.error || `${res.status} ${res.statusText}`);
  return data;
}

function askToken() {
  const dialog = $("token-dialog");
  if (dialog.open) return;
  localStorage.removeItem(TOKEN_KEY);
  $("token").value = "";
  dialog.showModal();
}

$("token-dialog").addEventListener("close", () => {
  const value = $("token").value.trim();
  if (!value) return;
  localStorage.setItem(TOKEN_KEY, value);
  boot();
});

// ---------- Loading ----------

async function boot() {
  try {
    const { services } = await api("GET", "/services");
    ui.services = services;
    const wanted = decodeURIComponent(location.hash.slice(1));
    const pick = services.find((s) => s.name === wanted) || services[0];
    if (pick) selectService(pick.name, true);
    renderServices();
  } catch (e) {
    if (!(e instanceof Unauthorized)) toast(e.message, "bad");
  }
}

function descriptor() {
  return ui.services.find((s) => s.name === ui.service);
}

function selectService(name, quiet) {
  ui.service = name;
  ui.resource = null;
  ui.state = null;
  ui.lastStateJson = "";
  ui.log = [];
  history.replaceState(null, "", "#" + encodeURIComponent(name));
  closeDrawer();
  renderServices();
  renderLog();
  refresh(quiet);
}

async function refresh(quiet) {
  if (!ui.service) return;
  const service = ui.service;
  try {
    const q = "?service=" + encodeURIComponent(service);
    // Re-read every entry we show to prove our history still matches the server's.
    const shown = ui.log;
    const after = shown.length ? shown[0].seq - 1 : 0;
    const [state, log, inv] = await Promise.all([
      api("GET", "/state" + q),
      api("GET", "/log" + q + "&after=" + after),
      api("POST", "/invariants/check", {}),
    ]);
    if (service !== ui.service) return;
    ui.invariants = inv.invariants || {};
    const json = JSON.stringify(state);
    if (json !== ui.lastStateJson) {
      ui.lastStateJson = json;
      ui.state = state;
      renderState();
    }
    renderServices();
    // A concurrent refresh already merged the log.
    if (ui.log !== shown) return;
    let entries = log.entries;
    if (shown.length) {
      if (JSON.stringify(entries.slice(0, shown.length)) === JSON.stringify(shown)) {
        entries = entries.slice(shown.length);
      } else {
        // A reset, rewind or import replaced history (seqs may be reused): reload it.
        entries = (await api("GET", "/log" + q + "&after=0")).entries;
        if (service !== ui.service || ui.log !== shown) return;
        ui.log = [];
        renderLog();
      }
    }
    if (entries.length) {
      ui.log = ui.log.concat(entries).slice(-LOG_LIMIT);
      renderLog();
    }
  } catch (e) {
    if (!quiet && !(e instanceof Unauthorized)) toast(e.message, "bad");
  }
}

async function act(label, fn) {
  if (ui.busy) return;
  ui.busy = true;
  document.body.classList.add("busy");
  try {
    await fn();
    ui.lastStateJson = "";
    await refresh();
    toast(label);
  } catch (e) {
    if (!(e instanceof Unauthorized)) toast(e.message, "bad");
    ui.lastStateJson = "";
  } finally {
    ui.busy = false;
    document.body.classList.remove("busy");
  }
}

// ---------- Rendering ----------

function failing(results) {
  return (results || []).filter((r) => !r.passed).length;
}

function renderServices() {
  const nav = $("services");
  nav.replaceChildren(
    ...ui.services.map((s) => {
      const results = ui.invariants[s.name];
      const dot =
        results && results.length
          ? h("span", { class: "dot " + (failing(results) ? "bad" : "good") })
          : null;
      return h(
        "button",
        {
          class: "tab" + (s.name === ui.service ? " active" : ""),
          "aria-current": s.name === ui.service ? "page" : null,
          onclick: () => s.name !== ui.service && selectService(s.name),
        },
        s.label || s.name,
        dot
      );
    })
  );
}

function renderState() {
  const st = ui.state;
  const desc = descriptor();
  if (!st || !desc) return;

  $("clock").textContent = formatTime(st.clock, true);
  $("clock").dateTime = new Date(st.clock * 1000).toISOString();

  const cfg = (st.chaos && st.chaos.config) || {};
  $("chaos").checked = chaosActive(cfg);

  $("rewind").disabled = !st.snapshots.length;

  const results = st.invariants || [];
  const badge = $("invariants");
  badge.hidden = !results.length;
  if (results.length) {
    const bad = failing(results);
    badge.className = "badge " + (bad ? "bad" : "good");
    badge.textContent = bad ? `${bad} failing` : `${results.length} passing`;
  }

  const tables = desc.resources;
  if (!ui.resource || !tables.some((r) => r.table === ui.resource)) {
    ui.resource = tables.length ? tables[0].table : null;
  }
  $("resources").replaceChildren(
    ...tables.map((r) =>
      h(
        "button",
        {
          class: "tab" + (r.table === ui.resource ? " active" : ""),
          onclick: () => {
            ui.resource = r.table;
            renderState();
          },
        },
        r.label,
        h("span", { class: "count" }, (st.resources[r.table] || []).length)
      )
    )
  );
  renderRows();
}

function renderRows() {
  const table = $("rows");
  const spec = descriptor().resources.find((r) => r.table === ui.resource);
  const rows = (spec && ui.state.resources[spec.table]) || [];
  if (!spec || !rows.length) {
    table.replaceChildren(
      h("tbody", {}, h("tr", {}, h("td", { class: "empty" }, spec ? `No ${spec.label.toLowerCase()}` : "No resources")))
    );
    return;
  }
  const cols = columns(rows);
  table.replaceChildren(
    h("thead", {}, h("tr", {}, cols.map((c) => h("th", {}, c)))),
    h(
      "tbody",
      {},
      rows
        .slice()
        .reverse()
        .map((row) =>
          h(
            "tr",
            {
              tabindex: "0",
              onclick: () => openJson(row.id || spec.label, row),
              onkeydown: (e) => e.key === "Enter" && openJson(row.id || spec.label, row),
            },
            cols.map((c) => h("td", { class: c === "id" ? "mono" : null }, cell(row[c])))
          )
        )
    )
  );
}

// Up to five scalar columns: id first, then fields that differ between rows.
function columns(rows) {
  const sample = rows.slice(0, 50);
  const values = new Map();
  for (const row of sample) {
    for (const [k, v] of Object.entries(row)) {
      if (v !== null && typeof v === "object") continue;
      if (!values.has(k)) values.set(k, new Set());
      values.get(k).add(v);
    }
  }
  const rank = (k) => (k === "id" ? 0 : sample.length > 1 && values.get(k).size === 1 ? 2 : 1);
  return [...values.keys()].sort((a, b) => rank(a) - rank(b)).slice(0, 5);
}

function cell(v) {
  if (v === null || v === undefined || v === "") return "–";
  if (typeof v === "boolean") return v ? "yes" : "no";
  return String(v);
}

function renderLog() {
  const list = $("log");
  if (!ui.log.length) {
    list.replaceChildren(h("li", { class: "empty" }, "No requests yet"));
    return;
  }
  list.replaceChildren(
    ...ui.log
      .slice()
      .reverse()
      .map((e) =>
        h(
          "li",
          {
            tabindex: "0",
            class: "status-" + String(e.status)[0] + (e.fault ? " fault" : ""),
            onclick: () => openJson(`${e.method} ${e.path}`, e),
            onkeydown: (ev) => ev.key === "Enter" && openJson(`${e.method} ${e.path}`, e),
          },
          h("span", { class: "method" }, e.method),
          h("span", { class: "path", title: e.path }, e.path),
          h("span", { class: "status" }, e.status),
          h("time", {}, formatTime(e.timestamp))
        )
      )
  );
}

function formatTime(secs, withDate) {
  const iso = new Date(secs * 1000).toISOString();
  return withDate ? iso.slice(0, 16).replace("T", " ") + " UTC" : iso.slice(11, 19);
}

function chaosActive(cfg) {
  return (
    cfg.rate_limit_prob > 0 ||
    cfg.latency_ms > 0 ||
    cfg.webhook_delay_secs > 0 ||
    cfg.duplicate_webhooks === true ||
    Object.keys(cfg.fail_after_commit || {}).length > 0 ||
    Object.keys(cfg.fail_after_commit_once || {}).length > 0
  );
}

// ---------- Drawer ----------

function openDrawer(title, ...content) {
  $("drawer-title").textContent = title;
  $("drawer-body").replaceChildren(...content);
  $("drawer").hidden = false;
}

function closeDrawer() {
  $("drawer").hidden = true;
}

function openJson(title, value) {
  openDrawer(String(title), h("pre", {}, JSON.stringify(value, null, 2)));
}

function openInvariants() {
  const results = (ui.state && ui.state.invariants) || [];
  openDrawer(
    "Invariants",
    h(
      "ul",
      { class: "checks" },
      results.map((r) =>
        h(
          "li",
          { class: r.passed ? "good" : "bad" },
          h("strong", {}, r.name),
          h("span", {}, r.description),
          r.passed ? null : h("pre", {}, JSON.stringify(r.offending_rows, null, 2))
        )
      )
    )
  );
}

$("drawer-close").addEventListener("click", closeDrawer);
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape") {
    closeDrawer();
    closeMenus();
  }
});

// ---------- Menus ----------

function closeMenus() {
  for (const m of document.querySelectorAll(".popover")) m.hidden = true;
}

function openMenu(menu, items) {
  const wasOpen = !menu.hidden;
  closeMenus();
  if (wasOpen) return;
  menu.replaceChildren(
    ...items.map(([label, fn]) =>
      h("button", { role: "menuitem", onclick: () => (closeMenus(), fn()) }, label)
    )
  );
  menu.hidden = false;
}

document.addEventListener("click", (e) => {
  if (!e.target.closest(".menu")) closeMenus();
});

// ---------- Actions ----------

$("seed").addEventListener("click", () => {
  const desc = descriptor();
  if (!desc) return;
  openMenu(
    $("seed-menu"),
    desc.fixtures.map((f) => [
      f,
      () => act(`Seeded ${f}`, () => api("POST", "/seed", { service: desc.name, fixture: f })),
    ])
  );
});

$("reset").addEventListener("click", () => {
  const desc = descriptor();
  if (!desc) return;
  openMenu($("reset-menu"), [
    ["Empty", () => act("Reset", () => api("POST", "/reset", {}))],
    ...desc.fixtures.map((f) => [
      f,
      () => act(`Seeded ${f}`, () => api("POST", "/reset", { service: desc.name, fixture: f })),
    ]),
  ]);
});

$("snapshot").addEventListener("click", () =>
  act("Snapshot saved", () => api("POST", "/snapshot"))
);

$("rewind").addEventListener("click", () => {
  const snaps = (ui.state && ui.state.snapshots) || [];
  openMenu(
    $("rewind-menu"),
    snaps
      .slice()
      .reverse()
      .map((id) => [id, () => act(`Rewound to ${id}`, () => api("POST", "/restore", { snapshot_id: id }))])
  );
});

for (const btn of document.querySelectorAll("[data-advance]")) {
  btn.addEventListener("click", () =>
    act(`Clock ${btn.textContent}`, () =>
      api("POST", "/clock/advance", { seconds: Number(btn.dataset.advance) })
    )
  );
}

$("chaos").addEventListener("change", (e) => {
  const on = e.target.checked;
  const body = on ? { service: ui.service, ...CHAOS_PRESET } : { service: ui.service };
  act(on ? "Chaos on" : "Chaos off", () => api("POST", "/chaos", body));
});

$("invariants").addEventListener("click", openInvariants);

// ---------- Start ----------

boot();
setInterval(() => {
  if (!document.hidden && !ui.busy && !$("token-dialog").open) refresh(true);
}, POLL_MS);
