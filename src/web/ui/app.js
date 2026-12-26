import DOMPurify from "./purify.js";

// Keep template escaping at interpolation sites as well. Insert a sanitized
// fragment directly so the browser never reparses serialized markup.
function renderFragment(target, markup) {
  target.replaceChildren(
    DOMPurify.sanitize(markup, {
      RETURN_DOM_FRAGMENT: true,
      USE_PROFILES: { html: true, svg: true },
      FORBID_TAGS: ["style", "image", "use", "a", "img"],
      FORBID_ATTR: [
        "style",
        "href",
        "xlink:href",
        "src",
        "action",
        "formaction",
      ],
    }),
  );
}

import { batchUI } from "./batch.js";
import { projectPage } from "./project.js";
import { icons } from "./icons.js";
const $ = (s) => document.querySelector(s);
const main = $("main");
const esc = (x) =>
  String(x ?? "")
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
const icon = (name) =>
  `<svg viewBox="0 0 24 24" aria-hidden="true">${icons[name]}</svg>`;
let token =
  new URLSearchParams(location.hash.slice(1)).get("token") ||
  sessionStorage.memoryToken;
history.replaceState({ index: 0 }, "", location.pathname);
let current = { view: "Overview" },
  index = 0,
  controller,
  targets = [];
const routes = [current];
const nav = {
  Overview: "LayoutDashboard",

  Projects: "Folder",
  Sessions: "MessagesSquare",
  Files: "Files",
  Context: "Layers",
  Activity: "Activity",
  Intelligence: "ShieldCheck",
  Tools: "Settings2",
  MCP: "Waypoints",
  Skills: "BookOpen",
  Plugins: "Box",
  System: "Database",
};
const parent = {
  Review: "Intelligence",
  Batch: "Intelligence",
  Session: "Sessions",
  Handoff: "Sessions",
  File: "Files",
  Project: "Projects",
  Packet: "Context",
};
const age = (date) => {
  if (date == null) return "Never";
  const mins = Math.floor((Date.now() - date) / 60000);
  return mins < 0
    ? new Date(date).toLocaleString()
    : mins < 1
      ? "Just now"
      : mins < 60
        ? mins + "m ago"
        : mins < 1440
          ? Math.floor(mins / 60) + "h ago"
          : Math.floor(mins / 1440) + "d ago";
};
const when = (t) =>
  `<time title="${t == null ? "" : new Date(t).toLocaleString()}">${age(t)}</time>`;
const count = (n, label) =>
  n.toLocaleString() + " " + label + (n === 1 ? "" : "s");
const empty = (text = "No matching records") => `<p class="empty">${text}</p>`;
const link = (view, params, html, cls = "") =>
  `<button class="${cls}" data-to="${targets.push({ view, ...params }) - 1}">${html}</button>`;
const ident = (s) => ({ tool: s.tool, id: s.external_id ?? s.session_id });
const tool = (x) => (x === "claude-code" ? "Claude Code" : esc(x));
const heading = (text, actions = "") =>
  `<div class="heading"><h1>${esc(text)}</h1>${actions}</div>`;
function panel(title, body, view, params = {}) {
  return `<section class="panel"><div class="sectionTitle"><h2>${title}</h2>${view ? link(view, params, "View all " + icon("ArrowRight"), "more") : ""}</div>${body || empty()}</section>`;
}
const stamp = (s) => s.ended_at ?? s.started_at ?? s.ingested_at;
const sessionLink = (s) =>
  s
    ? link("Session", ident(s), esc(s.title || s.external_id), "subject")
    : "No visible session";
const projectLink = (p) =>
  link("Project", { key: p.identity_key }, esc(p.name), "repo");
function sessions(list) {
  let day = "";
  return list
    .map((s) => {
      const date = new Date(stamp(s)).toLocaleDateString("en-US", {
        month: "short",
        day: "numeric",
        year: "numeric",
      });
      const group =
        day === date ? "" : `<div class="day">${icon("History")}${date}</div>`;
      day = date;
      return (
        group +
        `<div class="commit">
 <div class="grow">${sessionLink(s)}
 <small>${s.project_key ? link("Project", { key: s.project_key }, esc(s.project_name), "more") : "Unassigned"} <span>${tool(s.tool)}</span> ${when(stamp(s))}</small></div>
 <span class="num">${icon("Files")}${s.file_count}</span>
 <span class="num">${icon("MessageSquare")}${s.message_count}</span>
 ${link("Session", ident(s), esc(s.external_id.slice(0, 7)), "hash")}</div>`
      );
    })
    .join("");
}
function projectList(ps, context = false, compact = false) {
  return `<input class="find" placeholder="Find a project…" aria-label="Find a project">
 <div>${
   ps
     .map(
       (
         p,
         i,
       ) => `<div class="project" data-name="${esc(p.name)}"><div class="line">${projectMark(i)}${context ? link("Packet", { key: p.identity_key }, esc(p.name), "repo") : projectLink(p)}<span class="badge">${p.session_count}</span></div>
 ${compact ? "" : `<small>${sessionLink(p.latest_session)} ${when(p.latest_activity)}</small>`}</div>`,
     )
     .join("") || empty()
 }<p hidden>No matching projects</p></div>`;
}
function calendar(days) {
  const ms = 86400000,
    today = Math.floor(Date.now() / ms);
  const start = today - 52 * 7 - new Date(today * ms).getUTCDay();
  const map = new Map(days.map((d) => [d.day / ms, d.sessions]));
  const levels = [0, 1, 2, 3, 4];
  let total = 0,
    cells = "",
    months = "",
    month;
  for (let day = start; day <= today; day++) {
    const date = new Date(day * ms),
      n = map.get(day) || 0;
    total += n;
    if ((day - start) % 7 === 0) {
      const label = date.toLocaleDateString("en-US", {
        month: "short",
        timeZone: "UTC",
      });
      months += `<span>${month !== label && today - day >= 14 && day > start ? label : ""}</span>`;
      month = label;
    }
    cells += `<i class="l${Math.min(n, 4)}" title="${date.toISOString().slice(0, 10)} · ${count(n, "session")}"></i>`;
  }
  return `<div class="sectionTitle"><h2>${count(total, "session")} in the last year</h2>${current.view === "Overview" ? link("Activity", {}, "Activity " + icon("ArrowRight"), "more") : "UTC"}</div>
 <section class="calendar"><div class="scroll"><div class="graph"><div class="months">${months}</div><div class="week">Mon<br>Wed<br>Fri</div><div class="cells">${cells}</div></div></div>
 <small class="legend">Less ${levels.map((l) => `<i class="l${l}"></i>`).join("")} More</small></section>`;
}
const categories = {
  Tools: [
    "Agent tools",
    "Settings2",
    "Detection uses memoryd registry paths. A matching directory can remain after an uninstall. Sync requires both an enabled entry and an ingestion adapter.",
  ],
  MCP: [
    "MCP servers",
    "Waypoints",
    "Server names from client configuration and plugin manifests. Connection status is not checked.",
  ],
  Skills: [
    "Skills",
    "BookOpen",
    "Unique skill names from local SKILL.md files. Cached bundles may include skills outside your current agent session.",
  ],
  Plugins: [
    "Plugins",
    "Box",
    "Plugin identifiers from settings, cached packages and local scripts. A cached package may be inactive.",
  ],
};
function totalFor(data, view) {
  const rows = data[view.toLowerCase()];
  return view === "Tools" ? rows.filter((t) => t.detected).length : rows.length;
}
function environment(data) {
  return `<div class="env"><h2>Agent environment</h2>
 ${Object.entries(categories)
   .map(([key, [name, symbol]]) =>
     link(
       key,
       {},
       `${icon(symbol)}<span class="grow">${name}</span><b>${totalFor(data, key)}</b>${icon("ChevronRight")}`,
       "shortcut",
     ),
   )
   .join("")}
 <small>Local discovery includes cached packages.</small></div>`;
}
function projectMark(i) {
  const marks = [
    "Layers",
    "Box",
    "Waypoints",
    "BookOpen",
    "FileCode",
    "Folder",
  ];
  const n = i < 0 ? 5 : i % marks.length;
  return `<span class="mark m${n}">${icon(marks[n])}</span>`;
}
let activityDays = [];
function overview(d, ps, days, inventory) {
  activityDays = days;
  const head = (label, view, n = "") =>
    `<div class="sectionTitle"><h2>${label} ${n !== "" ? `<span class="badge">${n}</span>` : ""}</h2>${link(view, {}, "View all " + icon("ArrowRight"), "more")}</div>`;
  const projects = ps
    .slice(0, 5)
    .map((p, i) =>
      link(
        "Project",
        { key: p.identity_key },
        `${projectMark(i)}<span class="grow">${esc(p.name)}</span><span class="pcount">${p.session_count.toLocaleString()}</span>${icon("ChevronRight")}`,
        "repo",
      ),
    )
    .join("");
  const rows = d.latest_sessions
    .map(
      (
        s,
      ) => `<div class="sessionRow">${projectMark(ps.findIndex((p) => p.identity_key === s.project_key))}
 <div class="grow">${sessionLink(s)}
 <small>${s.project_key ? link("Project", { key: s.project_key }, esc(s.project_name), "origin") : "Unassigned"}<i></i>${tool(s.tool)}</small></div>
 <span class="num" title="Messages">${icon("MessageSquare")}${s.message_count}</span>
 ${when(stamp(s))}${icon("ChevronRight")}</div>`,
    )
    .join("");
  return `<div class="heading"><h1>Overview</h1><small>${icon("RefreshCw")} Last sync ${when(d.last_sync_at)}</small></div>
 ${d.withheld.length ? link("System", {}, d.withheld.length + " withheld · Review reasons", "more") : ""}
 <div class="desk">
 <section class="trends"><div class="sectionTitle"><h2>Memory activity</h2><select aria-label="Activity period" id="period">${[30, 60, 90].map((n) => `<option value="${n}">Last ${n} days</option>`).join("")}</select></div><div id="trends"></div></section>
 <section class="projectShelf">${head("Projects", "Projects", ps.length)}<div class="shelfList">${projects || empty("No assigned projects")}</div>
 ${link("Sessions", {}, icon("History") + count(d.counts.sessions, "session") + " in total", "shelfTotal")}</section>
 <section class="feed">${head("Recent sessions", "Sessions")}${rows}</section>
 <div class="utilities"><section>${environment(inventory)}</section>
 <section class="storage"><h2>Memory store</h2>${[
   ["Messages", "MessageSquare", "Search"],
   ["Sources", "Database", "System"],
 ]
   .map(([name, key, view]) =>
     link(
       view,
       {},
       icon(key) +
         `<span class="grow">${name}</span><b>${d.counts[name.toLowerCase()].toLocaleString()}</b>`,
       "shortcut",
     ),
   )
   .join("")}</section></div>
 </div>`;
}

function mountTrends() {
  const root = $("#trends"),
    period = $("#period"),
    ms = 86400000;
  const lookup = new Map(activityDays.map((d) => [d.day, d]));
  const date = (t) =>
    new Date(t).toLocaleDateString("en-US", {
      month: "short",
      day: "numeric",
      timeZone: "UTC",
    });
  let metric = "sessions";
  function draw() {
    const n = Number(period.value),
      today = Math.floor(Date.now() / ms) * ms;
    const dates = Array.from({ length: n }, (_, i) => today - (n - 1 - i) * ms);
    const total = (key, times) =>
      times.reduce((a, t) => a + (lookup.get(t)?.[key] || 0), 0);
    const series = dates.map((t) =>
      total(
        metric,
        Array.from({ length: 7 }, (_, i) => t - i * ms),
      ),
    );
    const step = Math.max(1, Math.ceil(Math.max(...series) / 4));
    const x = (i) => (i * 1000) / (n - 1),
      y = (i) => 160 - (series[i] * 40) / step;
    let curve = `M0 ${y(0)}`;
    for (let i = 1; i < n; i++) {
      const mid = (x(i - 1) + x(i)) / 2;
      curve += ` C${mid} ${y(i - 1)} ${mid} ${y(i)} ${x(i)} ${y(i)}`;
    }
    const area = curve + " V160 H0Z";
    renderFragment(
      root,
      `<div class="metrics">${["sessions", "messages"].map((k) => `<button data-metric="${k}" aria-pressed="${k === metric}"><span>${k === "sessions" ? "Sessions" : "Messages"}</span><b>${total(k, dates).toLocaleString()}</b></button>`).join("")}<div>Active days<b>${dates.filter((t) => lookup.get(t)?.sessions).length}</b></div></div>
 <div class="plot"><div class="axis">${[4, 3, 2, 1, 0].map((k) => `<span>${step * k}</span>`).join("")}</div>
 <div class="canvas"><svg viewBox="0 0 1000 160" preserveAspectRatio="none" aria-hidden="true">
 <defs><linearGradient id="wash" x2="0" y2="1"><stop stop-color="#9274ff" stop-opacity=".55"/><stop offset="1" stop-color="#8960ff" stop-opacity=".035"/></linearGradient>
 <pattern id="stripes" width="7" height="160" patternUnits="userSpaceOnUse"><path d="M0 0V160" stroke="#beaaff" opacity=".23" stroke-width="2"/></pattern></defs>
 ${[0, 40, 80, 120, 160].map((v) => `<path d="M0 ${v}H1000" stroke="#383841" stroke-dasharray="5 6"/>`).join("")}
 <path d="${area}" fill="url(#wash)"/><path d="${area}" fill="url(#stripes)"/><path d="${curve}" vector-effect="non-scaling-stroke" stroke-width="2.6" stroke="#ad95ff"/>
 </svg><i class="cursor"></i><output hidden></output>
 <input type="range" aria-label="Seven-day ${metric} ending on date" min="0" max="${n - 1}" value="${n - 1}"></div></div>
 <div class="dates">${Array.from({ length: 7 }, (_, i) => `<span>${date(dates[Math.round((i * (n - 1)) / 6)])}</span>`).join("")}</div>
 <div class="chartLabel">Rolling 7-day ${metric.slice(0, -1)} count · UTC</div>`,
    );
    const range = root.querySelector("input"),
      pointer = root.querySelector(".cursor"),
      tip = root.querySelector("output");
    function show(i, visible = true) {
      pointer.style.left = x(i) / 10 + "%";
      pointer.style.top = y(i) / 1.6 + "%";
      tip.textContent =
        date(dates[i]) + " · " + count(series[i], metric.slice(0, -1));
      range.setAttribute("aria-valuetext", tip.textContent);
      tip.hidden = !visible;
      tip.style.left = "clamp(78px," + x(i) / 10 + "%,100% - 78px)";
    }
    range.onpointermove = (e) => {
      range.value = Math.round(((n - 1) * e.offsetX) / range.clientWidth);
      show(+range.value);
    };
    range.oninput = range.onfocus = () => show(+range.value);
    range.onpointerleave = range.onblur = () => {
      range.value = n - 1;
      show(n - 1, false);
    };
    show(n - 1, false);
  }
  root.onclick = (e) => {
    const b = e.target.closest("[data-metric]");
    if (b) {
      metric = b.dataset.metric;
      draw();
      root.querySelector("[aria-pressed=true]").focus({ preventScroll: true });
    }
  };
  period.onchange = draw;
  draw();
}

function protocol(tools, executable) {
  return `<section class="protocol"><div class="headrow">${icon("Waypoints")} One Memory <code>memoryd serve</code><span class="badge">stdio</span></div>
 <article>Connect your MCP client to <code>memoryd serve</code> and call <code>inventory</code> to discover this machine’s local integrations.
 <details><summary>Client configuration</summary><p>Uses the default memoryd store. Example sessions stay in the demo.</p><pre id="payload">${esc(JSON.stringify({ mcpServers: { memoryd: { command: executable || "memoryd", args: ["serve"] } } }, null, 2))}</pre><button id="copy" class="action">Copy configuration</button></details></article>
 ${tools
   .map(
     (t) =>
       `<details><summary>${esc(t.name)}</summary><p>${esc(t.description)}</p>${Object.entries(
         t.inputSchema.properties,
       )
         .map(
           ([k, v]) =>
             `<p><code>${esc(k)}</code> ${esc(v.type)} ${esc(v.description || v.enum?.join(" / "))}</p>`,
         )
         .join("")}</details>`,
   )
   .join("")}</section>`;
}
function catalog(data, view) {
  const [label, symbol, description] = categories[view];
  const entries = data[view.toLowerCase()];
  const groups = new Set();
  const rows = entries
    .map((entry) => {
      const sources = entry.sources || [
        entry.detected ? "Detected" : "No path match",
        entry.enabled ? "Registry enabled" : "Registry disabled",
        entry.adapter ? "Adapter available" : "No adapter",
        entry.format,
      ];
      const groupList = entry.sources
        ? sources.map((s) => s.split(" · ")[0])
        : sources.slice(0, 3);
      for (const g of groupList) groups.add(g);
      const cached = sources.every((s) => s.includes("cached"));
      const state = entry.sources
        ? cached
          ? "Cache only"
          : "Local"
        : entry.detected
          ? "Detected"
          : "Unmatched";
      return `<div class="item" data-groups="${esc(JSON.stringify(groupList))}" data-state="${state}">
 ${icon(symbol)}<div class="grow"><b>${esc(entry.name)}</b>${sources.map((s) => `<small>${esc(s)}</small>`).join("")}</div><span class="state ${cached || state === "Unmatched" ? "muted" : ""}">${state}</span></div>`;
    })
    .join("");
  return (
    heading(
      label,
      '<button class="action" id="retry">' +
        icon("RefreshCw") +
        " Rescan</button>",
    ) +
    `<p>${description}</p>${data.warnings.map((w) => `<p>${esc(w)}</p>`).join("")}
 <div class="catalog ${view === "MCP" ? "withProtocol" : ""}"><div><div class="controls">
 <input type="search" id="lookup" aria-label="Filter inventory" placeholder="Find by name or source…">
 <select id="origin" aria-label="Filter by source"><option value="">${view === "Tools" ? "All statuses" : "All clients"}</option>${Array.from(
   groups,
 )
   .sort()
   .map((g) => `<option>${esc(g)}</option>`)
   .join("")}</select>
 ${view === "Tools" ? "" : '<select id="scope" aria-label="Filter cache"><option value="">All entries</option><option>Local</option><option>Cache only</option></select>'}</div>
 <section class="items"><div class="headrow"><span id="found" aria-live="polite">${entries.length} results</span></div>${rows}<p class="empty" id="noItems" ${entries.length ? "hidden" : ""}>No matching entries</p></section></div>
 ${view === "MCP" ? protocol(data.memoryd_tools, data.executable) : ""}</div>`
  );
}
document.addEventListener("input", (e) => {
  if (!e.target.matches("#lookup,#origin,#scope")) return;
  const query = $("#lookup").value.toLowerCase().trim(),
    origin = $("#origin").value,
    scope = $("#scope")?.value;
  let count = 0;
  for (const row of document.querySelectorAll(".item")) {
    row.hidden =
      !row.textContent.toLowerCase().includes(query) ||
      (!!origin && !JSON.parse(row.dataset.groups).includes(origin)) ||
      (!!scope && row.dataset.state !== scope);
    if (!row.hidden) count++;
  }
  $("#found").textContent = count + (count === 1 ? " result" : " results");
  $("#noItems").hidden = !!count;
});

const reveal = (key, path, label) =>
  `<button class="reveal" data-path="${esc(path)}" data-key="${esc(key)}" title="Open containing folder in file manager">${icon("FileCode")}${esc(label)}</button>`;
function files(list, project = "") {
  const groups = new Map();
  for (const file of list) {
    if (!groups.has(file.path))
      groups.set(file.path, { path: file.path, actions: [] });
    groups.get(file.path).actions.push(...(file.actions || [file.action]));
  }
  list = [...groups.values()];
  return list
    .map(
      (
        f,
      ) => `<div class="row">${project ? reveal(project, f.path, f.path) : link("File", { path: f.path, project }, esc(f.path), "subject")}
 <small>${esc(f.actions?.join(", ") || f.action)}</small>${link("File", { path: f.path, project }, "History", "more")}</div>`,
    )
    .join("");
}
const repository = projectPage({
  esc,
  icon,
  link,
  ident,
  sessionLink,
  projectLink,
  stamp,
  when,
  count,
  tool,
  empty,
  heading,
  api,
  reveal,
});
function toolMessage(m) {
  let input;
  try {
    input = JSON.parse(m.content);
  } catch {}
  const path = input?.file_path || input?.notebook_path;
  const action =
    {
      Read: "Read file",
      Edit: "Requested edit",
      Write: "Requested write",
      MultiEdit: "Requested edits",
      Bash: "Shell command",
      Grep: "Search",
      Glob: "Find files",
    }[m.tool_name] ||
    m.tool_name ||
    "Tool";
  const changes = (Array.isArray(input?.edits) ? input.edits : [input])
    .map((edit) =>
      typeof edit?.old_string === "string" &&
      typeof edit.new_string === "string"
        ? `<pre class="removed">− ${esc(edit.old_string)}</pre><pre class="added">+ ${esc(edit.new_string)}</pre>`
        : "",
    )
    .join("");
  return `<details class="tool" ${changes ? "open" : ""}><summary>${esc(action)} <code>${esc(path || input?.command || input?.pattern)}</code></summary>${changes}
 <details><summary>Recorded input</summary><pre>${esc(m.content)}</pre></details></details>`;
}
function transcript(d, seq) {
  const s = d.detail.session;
  const messages = d.messages
    .map((m) => {
      const hit = m.seq === seq;
      const html =
        m.kind === "tool_call"
          ? toolMessage(m)
          : m.kind === "tool_result" || m.role === "tool"
            ? `<details class="tool"><summary>Tool output · ${esc(m.tool_name)}</summary><pre>${esc(m.content)}</pre></details>`
            : `<section class="comment"><div class="headrow"><b>${m.role === "assistant" ? tool(s.tool) : m.role === "user" ? "You" : esc(m.role)}</b>${when(m.created_at)}</div><div class="reply">${esc(
                m.content,
              )
                .split("```")
                .map((x, i) =>
                  i % 2
                    ? "<pre>" + x + "</pre>"
                    : x
                        .replace(/`([^`\n]+)`/g, "<code>$1</code>")
                        .replace(/\*\*([^*\n]+)\*\*/g, "<b>$1</b>"),
                )
                .join("")}</div></section>`;
      return `<div class="${hit ? "match" : ""}">${html}</div>`;
    })
    .join("");
  return `<div class="repoLayout transcript"><div><h2>Conversation</h2>${messages || empty()}${pager(d.total_messages, d.messages.length)}</div><aside><h2>File activity</h2>${files(d.detail.files, s.project_key) || empty("No file activity recorded")}<p>Edits show requested changes from recorded tool calls.</p>
 ${d.detail.subagents.length ? panel("Subagents", sessions(d.detail.subagents)) : ""}
 <details><summary>Session details</summary><p>${esc(s.cwd)}<br>${esc(d.detail.locator)}<br>${esc(d.detail.quality)} · ${d.detail.undone_count} undone</p></details></aside></div>`;
}

async function api(path, params = {}) {
  const r = await fetch("/api/" + path + "?" + new URLSearchParams(params), {
    headers: { "X-Memoryd-Token": token },
    signal: controller.signal,
    cache: "no-store",
  });
  if (r.status === 401) {
    token = null;
    sessionStorage.removeItem("memoryToken");
    throw Error("Session expired. Use the token from the current server.");
  }
  const data = await r.json();
  if (!r.ok) throw Error(data.error || "Request failed");
  sessionStorage.memoryToken = token;
  return data;
}
function handoff(s) {
  return link("Handoff", ident(s), icon("ArrowRight") + " Handoff", "primary");
}
function pager(total, n) {
  const offset = current.offset || 0;
  if (!offset && total <= n) return "";
  const page = (start, title) =>
    link(
      current.view,
      { ...current, offset: start, seq: undefined },
      title,
      "action",
    );
  return `<div class="controls">${offset ? page(Math.max(0, offset - 25), "Previous") : ""}${offset + 1}–${offset + n} of ${total}${n && offset + n < total ? page(offset + n, "Next") : ""}</div>`;
}
function searchForm() {
  const check = (name, label) =>
    `<label><input type="checkbox" name="${name}" value="true" ${current[name] ? "checked" : ""}>${label}</label>`;
  return `<form class="controls" id="filter"><input type="search" name="q" aria-label="Query" placeholder="Search messages…" value="${esc(current.q)}" required>${check("include_tools", "Tool messages")}${check("include_undone", "Undone messages")}${check("include_system", "System messages")}<button class="primary">Search</button></form>`;
}
function filters(ps, tools) {
  const option = (k, label, v) =>
    `<option value="${esc(k)}" ${v === k ? "selected" : ""}>${esc(label)}</option>`;
  return `<form class="controls" id="filter"><input type="search" name="q" aria-label="Filter" placeholder="Filter ${current.view.toLowerCase()}…" value="${esc(current.q)}">
    <select aria-label="Project" name="project"><option value="">All projects</option>${ps.map((p) => option(p.identity_key, p.name, current.project)).join("")}</select>
    ${tools ? `<select aria-label="Tool" name="tool"><option value="">All tools</option>${tools.map((t) => option(t.id, t.name, current.tool)).join("")}</select>` : ""}
    <button class="primary">Apply</button></form>`;
}
const modeLabels = {
  off: "Off",
  local: "Local only",
  review: "Review with Kilo",
};
function briefView(brief) {
  if (!brief) return "";
  const list = (key, label) =>
    Array.isArray(brief[key]) && brief[key].length
      ? `<h3>${label}</h3><ul>${brief[key].map((t) => `<li>${esc(t)}</li>`).join("")}</ul>`
      : "";
  return `<section class="brief"><div class="headrow">${icon("BookOpen")} Session brief <span class="badge">${brief.model === "local-extract" ? "Local extract" : esc(brief.model)}</span></div>
 <article><div class="reply">${esc(brief.summary)}</div>${list("decisions", "Decisions")}${list("open_tasks", "Open tasks")}<small>${when(brief.created_at)} · Verify against the conversation</small></article></section>`;
}
const batches = batchUI({
  renderFragment,
  api,
  heading,
  esc,
  icon,
  link,
  when,
  postMemory,
});
const batchLink = (key) =>
  link("Batch", { key }, icon("Layers") + "Batch summaries", "action");
async function intelligence() {
  const { projects, modes = [] } = await api("projects");
  const modeFor = (p) =>
    modes.find((m) => m.key === p.identity_key)?.mode || "off";
  if (!current.key)
    return (
      heading("Intelligence", batchLink()) +
      `<p>Choose how each project builds session briefs. New projects start with processing off.</p>
 <section class="policy"><div class="headrow">${icon("ShieldCheck")} Project permissions</div>${projects.map((p) => link("Intelligence", { key: p.identity_key }, `${icon("Folder")}<b class="grow">${esc(p.name)}</b><span class="badge">${modeLabels[modeFor(p)]}</span>${icon("ChevronRight")}`, "row")).join("") || empty("Sync a project to configure its memory.")}</section>
 <p>Automatic processing stays on this computer. Kilo requires a separate review and confirmation for each request.</p>`
    );
  const p = projects.find((p) => p.identity_key === current.key);
  if (!p) throw Error("Project no longer available");
  const mode = modeFor(p);
  const descriptions = {
    off: "Stop processing and hide stored briefs. Existing briefs stay in the local database.",
    local:
      "Extract the first goal and latest reply locally. New and changed sessions refresh during sync.",
    review:
      "Keep local extracts and enable optional AI summaries. Nothing is sent until you approve an individual request.",
  };
  let history = "";
  if (mode !== "off") {
    const d = await api("sessions", {
      project: current.key,
      offset: current.offset || 0,
      limit: 25,
      briefs: true,
    });
    history = `<div class="sectionTitle"><h2>Session briefs</h2>${link("Packet", { key: current.key }, "Project context " + icon("ArrowRight"), "more")}</div>
 <section>${
   d.sessions
     .map(
       (s) => `<div class="record"><div class="grow">${sessionLink(s)}
 <small>${s.brief?.model === "local-extract" ? "Local extract" : esc(s.brief?.model || "No eligible text")} ${when(stamp(s))}</small>
 ${s.brief ? `<details><summary>Read brief</summary>${briefView(s.brief)}</details>` : ""}</div>
 ${mode === "review" ? link("Review", { ...ident(s), key: current.key }, "Preview request", "action") : ""}</div>`,
     )
     .join("") || empty()
 }</section>${pager(d.total, d.sessions.length)}`;
  }
  return (
    heading("Intelligence", projectLink(p)) +
    `<section class="policy">
 <div class="headrow">${icon("ShieldCheck")} ${esc(p.name)}<span class="badge">${modeLabels[mode]}</span></div>
 <form id="policy">${Object.entries(modeLabels)
   .map(
     ([value, name]) =>
       `<label><input type="radio" name="mode" value="${value}" ${value === mode ? "checked" : ""}><span><b>${name}</b><small>${descriptions[value]}</small></span></label>`,
   )
   .join("")}
 <div class="warning">Kilo Free providers may retain requests and use them for model improvement. Keep sensitive projects local.</div>
 <div class="line"><button class="primary" disabled>Save setting</button><small role="status"></small></div></form></section>${mode === "review" ? batchLink(current.key) : ""}${history}`
  );
}
async function review() {
  const {
    detail: { session: s },
  } = await api("session", { tool: current.tool, id: current.id, limit: 1 });
  return (
    heading("Review a Kilo request") +
    `<p>${esc(s.project_name)} / ${esc(s.title || s.external_id)}</p>
 <section class="policy"><div class="headrow">${icon("LockKeyhole")} Local preview</div>
 <div class="reviewBody"><p>Choose excerpts to mask locally. Paths, email addresses, common credentials and fenced code are filtered. Names, private ideas and other sensitive text can still remain.</p>
 <div class="controls"><select aria-label="Excerpts" id="scopeChoice"><option value="goal">First user goal only</option><option value="reply">Latest reply only</option><option value="both">Goal and reply</option></select>
 <button id="preview" class="action">Build preview</button></div>
 <div id="reviewOutput"></div><small id="sendState" role="status"></small></div></section>`
  );
}
async function postMemory(path, params) {
  const response = await fetch(
    "/api/intelligence/" + path + "?" + new URLSearchParams(params),
    {
      method: "POST",
      headers: { "X-Memoryd-Token": token },
      cache: "no-store",
    },
  );
  const data = await response.json();
  if (!response.ok) throw Error(data.error || "Unable to update memory");
  return data;
}
document.addEventListener("change", (e) => {
  if (e.target.closest("#policy")) $("#policy button").disabled = false;
  if (e.target.id === "scopeChoice") $("#reviewOutput").replaceChildren();
  if (e.target.id === "consent") $("#sendOnce").disabled = !e.target.checked;
});
async function saveMode(form) {
  const button = form.querySelector("button"),
    status = form.querySelector("[role=status]"),
    page = current;
  button.disabled = true;
  status.textContent = "Updating local memory…";
  try {
    await postMemory("settings", {
      project: page.key,
      mode: form.elements.mode.value,
    });
    if (page === current) {
      current.offset = 0;
      await render();
      const saved = $("#policy [role=status]");
      if (saved) saved.textContent = "Saved";
    }
  } catch (e) {
    button.disabled = false;
    status.textContent = e.message;
  }
}
async function handleReview(button) {
  const page = current,
    output = $("#reviewOutput"),
    status = $("#sendState"),
    select = $("#scopeChoice"),
    preview = $("#preview");
  const args = {
    project: page.key,
    id: page.id,
    tool: page.tool,
    scope: select.value,
  };
  const sending = button.id === "sendOnce";
  if (sending && !$("#consent")?.checked) return;
  select.disabled = true;
  preview.disabled = true;
  button.disabled = true;
  status.textContent = sending
    ? "Sending approved request once…"
    : "Masking locally…";
  output.replaceChildren();
  try {
    if (sending) {
      await postMemory("send", {
        ...args,
        approval: button.dataset.receipt,
        confirm: "send-once",
      });
      if (page === current)
        navigate({ view: "Session", tool: page.tool, id: page.id });
    } else {
      const result = await postMemory("preview", args);
      if (page !== current) return;
      renderFragment(
        output,
        `<h2>Exact request body</h2><small></small><pre></pre>
 <div class="warning">Kilo and its providers can read this text and see your IP address. Free providers may log or reuse it. Sending replaces this session’s brief if the response is valid.</div>
 <label><input type="checkbox" id="consent">I reviewed this request and confirm it contains no sensitive information.</label>
 <div class="controls"><button class="primary" id="sendOnce" disabled>Send once to Kilo</button><button class="action" id="cancelPreview">Discard preview</button></div>`,
      );
      output.querySelector("small").textContent = "POST " + result.url;
      output.querySelector("pre").textContent = result.body;
      output.querySelector("#sendOnce").dataset.receipt = result.approval;
      status.textContent = "Nothing sent. Preview expires in five minutes.";
    }
  } catch (e) {
    status.textContent =
      e.message + " Build a new preview before trying again.";
  } finally {
    select.disabled = false;
    preview.disabled = false;
  }
}

async function content() {
  const {
    view,
    key,
    tool: t = "",
    id,
    project = "",
    path,
    q = "",
    offset = 0,
    seq,
    include_tools = "",
    include_undone = "",
    include_system = "",
  } = current;
  const sid = { tool: t, id };
  const title = heading(view);
  if (Object.hasOwn(categories, view))
    return catalog(await api("inventory"), view);
  switch (view) {
    case "Batch":
      return batches.page(current);
    case "Intelligence":
      return intelligence();
    case "Review":
      return review();
    case "Overview": {
      const [d, ps, a, inventory] = await Promise.all([
        api("overview"),
        api("projects"),
        api("activity"),
        api("inventory"),
      ]);
      if (!d.initialized || !d.counts.sessions)
        return (
          heading("One Memory") +
          `<div class="dashboard"><section class="start"><h2>${d.initialized ? "No sessions indexed" : "Set up local memory"}</h2><p>Review your privacy exclusions before syncing. Sync reads supported session histories and stores a redacted copy on this computer.</p><pre>${d.initialized ? "" : "memoryd init\n"}memoryd sync</pre><p>If you changed the configuration, restart memoryd web.</p><button id="retry" class="action">${icon("RefreshCw")} Refresh memory</button></section><aside>${environment(inventory)}</aside></div>`
        );
      return overview(d, ps.projects, a.days, inventory);
    }
    case "Context":
    case "Projects":
      return (
        heading(
          view === "Context" ? "Choose a project for context" : "Projects",
        ) + projectList((await api("projects")).projects, view === "Context")
      );
    case "Project":
      return repository(key, current.dir || "");
    case "Sessions":
    case "Files": {
      const isSession = view === "Sessions";
      const [d, ps, sys] = await Promise.all([
        api(view.toLowerCase(), { project, tool: t, q, offset, limit: 25 }),
        api("projects"),
        isSession ? api("system") : null,
      ]);
      return (
        title +
        filters(ps.projects, sys?.tools) +
        panel(
          count(d.total, isSession ? "session" : "file"),
          isSession ? sessions(d.sessions) : files(d.files, project),
        ) +
        pager(d.total, (d.sessions || d.files).length)
      );
    }
    case "Session": {
      const d = await api("session", { ...sid, offset, limit: 25 });
      const s = d.detail.session;
      return (
        heading(s.title || id, handoff(s)) +
        '<div class="sessionMeta">' +
        (s.project_key
          ? link("Project", { key: s.project_key }, esc(s.project_name), "more")
          : "") +
        (s.project_key
          ? link(
              "Intelligence",
              { key: s.project_key },
              icon("ShieldCheck") + "Project intelligence",
              "more",
            )
          : "") +
        "</div>" +
        briefView(d.brief) +
        transcript(d, seq)
      );
    }
    case "File": {
      const d = await api("file", { path, project });
      return (
        heading(path) +
        panel(
          "File history",
          d.timeline
            .map((s) =>
              link(
                "Session",
                ident(s),
                `<span class="grow"><b>${esc(s.title || s.external_id)}</b><small>${esc(s.project_name)} · ${esc(s.action)}</small></span>${when(s.timestamp)}`,
                "row",
              ),
            )
            .join(""),
        )
      );
    }
    case "Packet":
    case "Handoff": {
      const packet = view === "Packet";
      const d = packet
        ? (await api("context", { project: key })).packet
        : (await api("handoff", sid)).handoff;
      return (
        heading(
          packet ? "Context packet" : "Session handoff",
          '<button class="primary" id="copy">' +
            icon("Copy") +
            " Copy text</button>",
        ) +
        panel(
          esc(d.title || d.project_name || id),
          `<article><pre id="payload">${esc(packet ? d.packet_text : d.handoff_text)}</pre></article>`,
        ) +
        (packet
          ? panel(
              "Evidence",
              d.items
                .map((m) =>
                  link(
                    "Session",
                    {
                      ...ident(m),
                      seq: m.seq,
                      offset: Math.floor(m.seq / 25) * 25,
                    },
                    esc(m.label) + " · #" + m.seq + " " + icon("ArrowRight"),
                    "row",
                  ),
                )
                .join(""),
            )
          : "")
      );
    }
    case "Search": {
      if (!q)
        return (
          title +
          searchForm() +
          empty(
            "Enter words or parts of a code identifier. Every word must match.",
          )
        );
      const d = await api("search", {
        q,
        include_tools,
        include_undone,
        include_system,
        limit: 100,
      });
      return (
        title +
        searchForm() +
        panel(
          d.total.toLocaleString() +
            (d.total === 1 ? " match" : " matches") +
            (d.total > 100 ? " · Top 100" : ""),
          d.hits
            .map((m) =>
              link(
                "Session",
                {
                  ...ident(m),
                  offset: Math.floor(m.seq / 25) * 25,
                  seq: m.seq,
                },
                `<span><small>${tool(m.tool)} · ${esc(m.role)} · #${m.seq}</small><pre>${esc(m.excerpt)}</pre></span>`,
                "row",
              ),
            )
            .join(""),
        )
      );
    }
    case "Activity": {
      const { days } = await api("activity");
      return (
        title +
        calendar(days) +
        panel(
          "Session activity · UTC",
          days
            .map(
              (d) =>
                `<article>${new Date(d.day).toISOString().slice(0, 10)} · ${count(d.sessions, "session")} · ${count(d.messages, "message")}</article>`,
            )
            .join(""),
        )
      );
    }
    case "System": {
      const d = await api("system");
      const rows = (entries) =>
        entries
          .map(
            ([k, v]) =>
              `<article><small>${esc(k)}</small>${esc(v ?? "—")}</article>`,
          )
          .join("");
      return (
        title +
        panel(
          "Storage",
          rows([
            ["SQLite", d.database],
            [
              "Size",
              d.database_size == null
                ? "Not initialized"
                : d.database_size.toLocaleString() + " bytes",
            ],
            ["Schema", d.schema_version],
            ["Generation", d.generation],
            ["Store tool output", d.store_tool_output],
            ["Subagents", d.counts.subagents],
            [
              "Last sync",
              d.last_sync_at
                ? new Date(d.last_sync_at).toLocaleString()
                : "Never",
            ],
          ]),
        ) +
        panel("Sources", rows(Object.entries(d.sources))) +
        panel(
          "Withheld sessions",
          rows(
            d.withheld.map((w) => [
              w.tool + " · " + w.external_id,
              w.category + " · " + w.reason,
            ]),
          ) || empty("None withheld"),
        ) +
        panel(
          "Redactions",
          rows(d.redaction_totals.map((r) => [r.category, r.hits])) ||
            empty("No redactions recorded"),
        ) +
        panel(
          "Tool registry",
          rows(
            d.tools.map((t) => [
              t.name,
              t.format + " · " + (t.enabled ? "Enabled" : "Disabled"),
            ]),
          ),
        )
      );
    }
  }
}

function chrome() {
  const active = parent[current.view] || current.view;
  document.title = current.view + " · One Memory";
  const groups = { Overview: "Workspace", Tools: "Integrations" };
  renderFragment(
    $("#nav"),
    Object.entries(nav)
      .map(
        ([view, key]) =>
          (groups[view] ? "<h3>" + groups[view] + "</h3>" : "") +
          link(
            view,
            {},
            icon(key) +
              ({ MCP: "MCP servers", Tools: "Agent tools" }[view] || view),
            active === view ? "active" : "",
          ),
      )
      .join("") + '<span class="status" role="status"></span>',
  );
  $("#nav .active")?.setAttribute("aria-current", "page");
  $("#brand button").dataset.to = targets.push({ view: "Overview" }) - 1;
  renderFragment(
    $("#crumb"),
    '<button id="collapse" aria-controls="nav" title="Toggle sidebar" aria-label="Toggle sidebar">' +
      icon("PanelLeft") +
      "</button>" +
      "<span>Workspace</span>" +
      icon("ChevronRight") +
      "<b>" +
      active +
      "</b>",
  );
}
async function render() {
  controller?.abort();
  controller = new AbortController();
  const { signal } = controller;
  targets = [];
  chrome();
  const status = $(".status");
  status.textContent = "Loading…";
  renderFragment(main, empty("Reading memory…"));
  main.setAttribute("aria-busy", "true");
  const back =
    index > 0 &&
    (!Object.hasOwn(nav, current.view) || Object.keys(current).length > 1);
  try {
    if (!token)
      throw Error(
        "Open the private link printed by memoryd web, or paste the token after #token= below.",
      );
    const html = await content();
    if (signal.aborted) return;
    renderFragment(
      main,
      (back
        ? '<button class="back" id="back">' +
          icon("ArrowLeft") +
          " Back</button>"
        : "") + html,
    );
    if ($("#trends")) mountTrends();
    batches.mount($("#batch"));
    renderFragment(status, "<em></em> Local database");
    const scroll = $(".scroll");
    if (scroll) scroll.scrollLeft = scroll.scrollWidth;
    main.focus({ preventScroll: true });
    window.scrollTo(0, 0);
    $(".match")?.scrollIntoView({ block: "center" });
  } catch (error) {
    if (signal.aborted) return;
    status.textContent = "Unavailable";
    renderFragment(
      main,
      "<div class='heading'><h1></h1></div><p></p>" +
        (token
          ? '<button class="action" id="retry">Retry</button>'
          : '<form id="auth" class="controls"><input type="password" aria-label="Session token" required autocomplete="off"><button class="primary">Connect</button></form>') +
        (back ? '<button id="back">Back</button>' : ""),
    );
    main.querySelector("h1").textContent = token
      ? "Unable to load memory"
      : "Connect to memoryd";
    main.querySelector("p").textContent = error.message;
  } finally {
    if (!signal.aborted) main.removeAttribute("aria-busy");
  }
}
function navigate(next) {
  document.body.classList.remove("open");
  routes.splice(++index, routes.length, next);
  history.pushState({ index }, "", location.pathname);
  current = next;
  render();
}
window.addEventListener("popstate", (e) => {
  index = routes[e.state?.index] ? e.state.index : 0;
  current = routes[index];
  render();
});
document.addEventListener("input", (e) => {
  if (!e.target.matches(".find")) return;
  const list = e.target.nextElementSibling;
  for (const item of list.querySelectorAll(".project"))
    item.hidden = !item.dataset.name
      .toLowerCase()
      .includes(e.target.value.toLowerCase());
  list.lastElementChild.hidden = !!list.querySelector(".project:not([hidden])");
});
let timer;
async function openFolder(b) {
  b.disabled = true;
  const output = $("#notice");
  clearTimeout(timer);
  output.hidden = false;
  output.textContent = "Opening folder…";
  try {
    const r = await fetch(
      "/api/reveal?" +
        new URLSearchParams({ project: b.dataset.key, path: b.dataset.path }),
      { method: "POST", headers: { "X-Memoryd-Token": token } },
    );
    const data = await r.json();
    output.textContent = data.opened
      ? "Folder opened"
      : data.error || "Folder unavailable";
  } catch {
    output.textContent = "Could not reach memoryd";
  } finally {
    b.disabled = false;
    timer = setTimeout(() => (output.hidden = true), 4500);
  }
}
document.addEventListener("click", async (e) => {
  if (!e.target.closest("#nav,#menu")) document.body.classList.remove("open");
  const b = e.target.closest("button");
  if (!b) return;
  if (b.id === "preview" || b.id === "sendOnce") {
    await handleReview(b);
    return;
  }
  if (b.id === "cancelPreview") {
    $("#reviewOutput").replaceChildren();
    $("#sendState").textContent = "Discarded. Nothing sent.";
    return;
  }
  if (b.dataset.to) navigate(targets[b.dataset.to]);
  if (b.id === "menu") document.body.classList.toggle("open");
  if (b.id === "collapse") document.body.classList.toggle("collapsed");
  if (b.id === "back") {
    history.back();
  }
  if (["retry", "refresh"].includes(b.id)) render();
  if (b.matches(".reveal")) openFolder(b);
  if (b.id === "copy") {
    try {
      await navigator.clipboard.writeText($("#payload").textContent);
      b.textContent = "Copied";
    } catch {
      b.textContent = "Select and copy manually";
    }
  }
});
document.addEventListener("submit", (e) => {
  e.preventDefault();
  const form = e.target;
  if (form.id === "policy") {
    saveMode(form);
    return;
  }
  if (form.id === "auth") {
    token = form.querySelector("input").value.trim();
    render();
    return;
  }
  navigate({
    view: form.id === "global" ? "Search" : current.view,
    ...Object.fromEntries(new FormData(form)),
  });
  if (form.id === "global") form.reset();
});
document.addEventListener("keydown", (e) => {
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
    e.preventDefault();
    $("#global input").focus();
    return;
  }
  if (e.key === "Escape") document.body.classList.remove("open");
  if (
    e.target.matches("input,textarea,select,[contenteditable]") ||
    e.altKey ||
    e.ctrlKey ||
    e.metaKey
  )
    return;
  if (e.key === "/") {
    e.preventDefault();
    $("#global input").focus();
  }
});
renderFragment($("#menu"), icon("Menu"));
renderFragment($("#refresh"), icon("RefreshCw"));
$("#global").prepend(
  DOMPurify.sanitize(icon("Search"), { RETURN_DOM_FRAGMENT: true }),
);
render();
