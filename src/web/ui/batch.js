export function batchUI({
  renderFragment,
  api,
  heading,
  esc,
  icon,
  link,
  when,
  postMemory,
}) {
  async function page(state) {
    const offset = state.offset || 0;
    const {
      sessions = [],
      revision,
      total,
    } = await api("batch", { offset, project: state.key || "" });
    const move = (n, label) =>
      link("Batch", { key: state.key, offset: n }, label, "action");
    return (
      heading(
        "Batch summaries",
        link(
          "Intelligence",
          {},
          icon("ShieldCheck") + " Permissions",
          "action",
        ),
      ) +
      `<p>Only sessions with a local extract and Kilo review enabled appear here. Each selected session gets its own brief. A batch uses one request.</p>
  <section class="policy" id="batch" data-revision="${revision}"><div class="headrow">${icon("Layers")} ${total} awaiting review <span class="badge">Up to 100 per request</span></div>
   ${
     sessions.length
       ? `<fieldset><div class="controls">Select newest ${[10, 25, 50, 100]
           .filter((n) => n < sessions.length)
           .map((n) => `<button data-first="${n}" class="action">${n}</button>`)
           .join("")}
   <button data-first="${sessions.length}" class="action">All ${sessions.length}</button><button data-first="0" class="more">Clear</button><span class="spacer"></span><b id="chosen">0 selected</b></div>
   <div class="queue">${sessions.map((s, i) => `<label><input type="checkbox" name="batch" value="${esc(s.ref)}"><span class="grow"><b>${esc(s.title || "Untitled session")}</b><small>${esc(s.project)} · ${esc(s.tool)}</small></span>${when(s.timestamp)}</label>`).join("")}</div>
   <div class="controls">${offset ? move(Math.max(0, offset - 100), "Previous") : ""}${offset + 1}–${offset + sessions.length} of ${total}${offset + sessions.length < total ? move(offset + 100, "Next") : ""}
   <span class="spacer"></span><select id="batchScope" aria-label="Excerpts"><option value="both">Goal and latest reply</option><option value="goal">Goal only</option><option value="reply">Latest reply only</option></select>
   <button id="buildBatch" class="primary" disabled>Preview batch</button></div></fieldset>`
       : `<p class="empty">No pending sessions on this page. Enable Review with Kilo in project permissions to add eligible sessions.</p>${offset ? move(0, "First page") : ""}`
   }
   <div id="batchState" role="status"></div><div id="batchOutput"></div></section>`
    );
  }
  function mount(root) {
    if (!root?.querySelector("fieldset")) return;
    const get = (s) => root.querySelector(s),
      inputs = [...root.querySelectorAll("[name=batch]")],
      output = get("#batchOutput"),
      status = get("#batchState");
    let receipt;
    function reset() {
      receipt = null;
      output.replaceChildren();
      status.textContent = "";
      const n = inputs.filter((i) => i.checked).length;
      get("#chosen").textContent = n + " selected";
      get("#buildBatch").disabled = !n;
    }
    get("fieldset").onchange = reset;
    for (const button of root.querySelectorAll("[data-first]"))
      button.onclick = () => {
        inputs.forEach(
          (el, i) => (el.checked = i < Number(button.dataset.first)),
        );
        reset();
      };
    async function processBatch(send) {
      if (send && (!receipt || !get("#acceptBatch")?.checked)) return;
      const selected = inputs.filter((i) => i.checked);
      const params = {
        batch: selected.map((i) => i.value).join(","),
        revision: root.dataset.revision,
        scope: get("#batchScope").value,
      };
      get("fieldset").disabled = true;
      status.textContent = send
        ? "Sending one approved request. This can take a few minutes…"
        : "Preparing masked excerpts locally…";
      output.replaceChildren();
      try {
        if (send) {
          const result = await postMemory("send", {
            ...params,
            approval: receipt,
            confirm: "send-once",
          });
          get("fieldset").remove();
          status.textContent = `Saved ${result.count} of ${result.total} briefs. ${result.total - result.count} remaining. No automatic retries.`;
          renderFragment(
            output,
            '<button id="retry" class="action">Reload pending sessions</button>',
          );
          return;
        }
        const result = await postMemory("preview", params);
        receipt = result.approval;
        const payload = JSON.parse(result.body);
        const rows = payload.messages[1].content
          .split("\n")
          .map((line) => JSON.parse(line));
        status.textContent = `${rows.length} sessions · 1 request · ${result.bytes.toLocaleString()} bytes · ${result.shortened} shortened for this batch`;
        renderFragment(
          output,
          `<h2>Review masked excerpts</h2><p>Project and session titles below are local labels. Only the codes and excerpts are included in the prompt. Check every excerpt for private information.</p>
       <div class="sampleList">${rows.map(([code, goal, reply], i) => `<article><code>${esc(code)}</code> ${esc(selected[i].parentNode.querySelector("b").textContent)} <small>${esc(selected[i].parentNode.querySelector("small").textContent)}</small>${goal ? `<p><b>Goal</b> ${esc(goal)}</p>` : ""}${reply ? `<p><b>Reply</b> ${esc(reply)}</p>` : ""}</article>`).join("")}</div>
       <details><summary>Exact request body · ${esc(result.url)}</summary><pre>${esc(result.body)}</pre></details>
       <div class="warning">Kilo Free providers may log or reuse these excerpts. The model sees all selected sessions together. Keep sensitive projects local. Large responses may be cut short.</div>
       <label><input id="acceptBatch" type="checkbox">I reviewed every excerpt and approve this single request. Approval expires in five minutes.</label>
       <div class="controls"><button class="primary" id="sendBatch" disabled>Send ${rows.length} to Kilo once</button><button class="action" id="discardBatch">Discard preview</button></div>`,
        );
        get("#acceptBatch").onchange = (e) =>
          (get("#sendBatch").disabled = !e.target.checked);
        get("#discardBatch").onclick = reset;
        get("#sendBatch").onclick = () => processBatch(true);
      } catch (error) {
        status.textContent =
          error.message + " Refresh the queue or preview a smaller selection.";
      } finally {
        if (get("fieldset")) get("fieldset").disabled = false;
      }
    }
    get("#buildBatch").onclick = () => processBatch(false);
  }
  return { page, mount };
}
