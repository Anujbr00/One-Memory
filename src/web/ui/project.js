// Group only explicit statements. An absent decision is not inferred from a suggestion.
function collectEvidence(rows) {
  const decisions = new Map(),
    steps = new Map();
  let progress;
  for (const row of rows) {
    const generated = row.brief && row.brief.model !== "local-extract";
    const source = { ...row, generated };
    if (generated) {
      for (const text of row.brief.decisions || [])
        if (!decisions.has(text)) decisions.set(text, source);
      for (const text of row.brief.open_tasks || [])
        if (!steps.has(text)) steps.set(text, source);
    }
    const other = [];
    let fenced = false;
    for (const line of row.reply.split("\n")) {
      if (/^\s*(\x60{3}|~~~)/.test(line)) {
        fenced = !fenced;
        continue;
      }
      if (fenced) continue;
      const plain = line
        .replace(/^\s*[-*#]+\s*/, "")
        .replaceAll("**", "")
        .trim();
      const match = plain.match(
        /^(decision|decided|next step|next steps|next|todo|open task)\s*[:,—-]\s*(.+)$/i,
      );
      if (match) {
        const list = /^dec/i.test(match[1]) ? decisions : steps;
        if (!list.has(match[2]))
          list.set(match[2], { ...row, generated: false });
      } else if (line.trim()) other.push(line.trim());
    }
    const text = generated ? row.brief.summary : other.join("\n");
    if (text && !progress) progress = { text, source };
  }
  return { progress, decisions, steps };
}

export function projectPage(ui) {
  const {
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
  } = ui;
  const inline = (text) =>
    esc(text)
      .replace(/`([^`\n]+)`/g, "<code>$1</code>")
      .replace(/\*\*([^*\n]+)\*\*/g, "<strong>$1</strong>");
  function tree(p, all, dir) {
    const key = p.identity_key,
      rows = new Map();
    const roots = p.paths.map((r) => r.replace(/\/$/, "") + "/");
    for (const f of all) {
      const relative = f.path.slice(
        roots.find((r) => f.path.startsWith(r))?.length || 0,
      );
      if (!relative.startsWith(dir)) continue;
      const tail = relative.slice(dir.length),
        sep = tail.indexOf("/");
      const name = sep < 0 ? tail : tail.slice(0, sep + 1);
      if (!rows.has(name)) rows.set(name, { f, name, folder: sep >= 0 });
    }
    const parts = dir.split("/").filter(Boolean);
    const crumbs = [
      projectLink(p),
      ...parts.map((part, i) =>
        link(
          "Project",
          { key, dir: parts.slice(0, i + 1).join("/") + "/" },
          esc(part),
          "more",
        ),
      ),
    ].join(" / ");
    return `<div class="line crumbs">${dir ? crumbs : icon("FolderOpen") + " Recorded files"}</div><section class="tree">
 <div class="headrow">${icon("History")}${sessionLink(p.latest_session)}${link("Sessions", { project: key }, count(p.session_count, "session"), "more")}</div>
 ${
   dir
     ? link(
         "Project",
         {
           key,
           dir: parts
             .slice(0, -1)
             .map((x) => x + "/")
             .join(""),
         },
         "..",
         "row",
       )
     : ""
 }
 ${
   Array.from(rows.values())
     .sort((a, b) => b.folder - a.folder || a.name.localeCompare(b.name))
     .map(
       ({ f, name, folder }) => `<div class="entry">
 ${folder ? link("Project", { key, dir: dir + name }, icon("Folder") + esc(name.slice(0, -1) || "/"), "dir") : reveal(key, f.path, name)}
 ${sessionLink(f.latest_session)}${when(f.latest_at)}${folder ? "<span></span>" : link("File", { project: key, path: f.path }, icon("History") + '<span class="sr">File history</span>', "more")}</div>`,
     )
     .join("") || empty("No recorded files here")
 }</section>`;
  }
  function brief(rows) {
    const { progress, decisions, steps } = collectEvidence(rows);
    const citation = (row) =>
      link(
        "Session",
        row.generated
          ? ident(row)
          : {
              ...ident(row),
              offset: Math.floor(row.seq / 25) * 25,
              seq: row.seq,
            },
        (row.generated ? "AI brief" : "Source") + icon("ArrowRight"),
        "citation",
      );
    function block(title, list, fallback) {
      const entries = Array.from(list).slice(0, 5);
      return `<h3>${title}</h3>${entries.length ? `<ul>${entries.map(([text, row]) => `<li>${inline(text)} ${citation(row)}</li>`).join("")}</ul>` : `<p class="missing">${fallback}</p>`}`;
    }
    return `<section class="readme"><div class="headrow">${icon("BookOpen")} Project brief</div>
  <div class="prose"><h2>Current progress</h2>
  ${progress ? `<p>${inline(progress.text.length > 700 ? progress.text.slice(0, 700) + "…" : progress.text)} ${citation(progress.source)}</p>` : '<p class="missing">No recent agent reply to show.</p>'}
  ${block("Decisions", decisions, "No explicit decisions in recent sessions.")}
  ${block("Next steps", steps, "No next steps recorded in recent sessions.")}
  </div></section>`;
  }
  function sidebar(p, ss, fileCount) {
    const project = p.identity_key;
    return `<aside class="projectInfo"><h2>About</h2>
     <p>${esc(p.git_remote || p.paths.join(", ") || p.name)}</p>
     ${link("Files", { project }, icon("Files") + count(fileCount, "recorded file"), "fact")}
     ${link("Sessions", { project }, icon("History") + count(p.session_count, "session"), "fact")}
     ${p.tools.length ? `<div class="fact">${icon("Box")}${p.tools.map(tool).join(", ")}</div>` : ""}
     ${link("Intelligence", { key: project }, icon("ShieldCheck") + "Project intelligence", "fact")}
     <div class="sectionTitle"><h2>Recent sessions</h2>${link("Sessions", { project }, "View all", "more")}</div>
     ${
       ss
         .slice(0, 5)
         .map(
           (s) =>
             `<div class="sideSession">${sessionLink(s)}<small>${tool(s.tool)} ${when(stamp(s))}</small></div>`,
         )
         .join("") || empty("No visible sessions")
     }
   </aside>`;
  }
  return async function repository(key, dir) {
    const {
      project: p,
      sessions,
      files,
      evidence,
    } = await api("project", { key });
    if (!p) throw Error("Project unavailable. Refresh the projects list.");
    if (files.length === 200) {
      let page;
      do {
        page = await api("files", {
          project: key,
          offset: files.length,
          limit: 500,
        });
        files.push(...page.files);
      } while (page.files.length && files.length < page.total);
    }
    return (
      heading(
        p.name,
        link("Packet", { key }, icon("Layers") + "Context packet", "primary"),
      ) +
      `<div class="repoLayout projectLayout"><div>${tree(p, files, dir)}${brief(evidence)}</div>${sidebar(p, sessions, files.length)}</div>`
    );
  };
}
