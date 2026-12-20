// Replays checked-in Litze CLI output (demo-data.js). Nothing here runs Litze.
(function () {
  "use strict";
  const data = window.LITZE_DEMO;
  if (!data) return;

  const $ = (id) => document.getElementById(id);
  const names = data.changes.map((c) => c.name);
  const short = { "agent-a": "a", "agent-b": "b", "agent-docs": "docs" };
  const keyOf = (list) => names.filter((n) => list.includes(n)).join("+");
  const minimal = data.diagnose.minimal_failing.map(keyOf);
  const largest = data.diagnose.largest_passing.map(keyOf);
  const records = new Map(data.diagnose.records.map((r) => [keyOf(r.changes), r]));
  const selected = new Set(names);
  const toggles = Array.from(document.querySelectorAll("[data-change]"));

  // The deadline check reads `key = <integer>` lines; mirror that to draw the meter.
  function tree(list) {
    const files = Object.assign({}, data.base);
    data.changes.forEach((c) => {
      if (list.includes(c.name)) files[c.path] = c.content;
    });
    return files;
  }
  function read(text, key) {
    const m = new RegExp("^" + key + "\\s*=\\s*(\\d+)", "m").exec(text || "");
    return m ? Number(m[1]) : 0;
  }

  const code = (s) => "<code>" + s + "</code>";
  const esc = (s) =>
    String(s).replace(/[&<>"]/g, (ch) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[ch]);

  function render() {
    const list = names.filter((n) => selected.has(n));
    const key = list.join("+");
    const files = tree(list);
    const attempts = read(files["config/retry.toml"], "attempts");
    const timeout = read(files["config/http.toml"], "timeout_secs");
    const total = attempts * timeout;
    const record = records.get(key);
    const run = data.verify[key];
    const pass = (run ? run.status : record.status) === "pass";

    toggles.forEach((b) => b.setAttribute("aria-pressed", String(selected.has(b.dataset.change))));
    $("sel-label").textContent = list.length ? list.join(" + ") : "base only";

    const compact = $("compact-result");
    compact.className = "hint " + (pass ? "pass" : "fail");
    compact.textContent = (pass ? "Pass" : "Fail") + " · " + total + " s / 6 s";

    const verdict = $("verdict");
    verdict.className = "verdict " + (pass ? "pass" : "fail");
    verdict.querySelector(".mark").textContent = pass ? "✓" : "✕";
    $("verdict-text").textContent =
      pass ? "Passes the deadline" : "Fails the deadline";

    $("meter-fill").style.setProperty("--v", String(total));
    $("sum").innerHTML =
      "<b>" + attempts + "</b> attempts × <b>" + timeout + "</b> s = <b>" + total + " s</b> worst case" +
      (pass ? "" : ", " + (total - 6) + " s over");

    const paths = run ? run.paths : [];
    $("files").innerHTML = paths.length
      ? "Edits " + paths.map((p) => code(esc(p))).join(", ") + ". No conflicts."
      : "No edits. This is the base everyone started from.";

    const label = document.querySelector(".cli-label");
    if (run) {
      label.textContent = "litze verify --json · " + (run.accepted ? "accepted" : "rejected");
      $("cli-out").innerHTML = code(
        esc(
          '"status": "' + run.status + '",\n' +
            '"checks": [{ "name": "deadline", "status": "' + run.status + '",\n' +
            '  "detail": ' + JSON.stringify(run.detail) + " }]"
        )
      );
    } else {
      // The CLI rejects an empty selection, so the base result comes from diagnose.
      label.textContent = "litze diagnose --budget 8 --json · records";
      $("cli-out").innerHTML = code(
        esc('{ "changes": [], "status": "' + record.status + '", "reason": ' +
          JSON.stringify(record.reason) + " }")
      );
    }

    document.querySelectorAll(".cell").forEach((c) => c.setAttribute("aria-pressed", String(c.dataset.key === key)));
  }

  function buildLattice() {
    const host = $("lattice");
    host.textContent = "";
    for (let size = 0; size <= names.length; size++) {
      const row = document.createElement("div");
      row.className = "rank";
      data.diagnose.records
        .filter((r) => r.changes.length === size)
        .forEach((r) => {
          const key = keyOf(r.changes);
          const b = document.createElement("button");
          b.type = "button";
          b.className = "cell " + r.status;
          b.dataset.key = key;
          const tags = [];
          if (minimal.includes(key)) tags.push(["bad", "offending pair"]);
          if (largest.includes(key)) tags.push(["good", "largest passing"]);
          const chips = r.changes.length
            ? r.changes.map((n) => '<span class="chip k-' + short[n] + '">' + short[n] + "</span>").join("")
            : '<span class="chip k-base">base</span>';
          b.innerHTML =
            '<span class="chips">' + chips + "</span>" +
            '<span class="cell-status"><span aria-hidden="true">' + (r.status === "pass" ? "✓" : "✕") + "</span> " + r.status + "</span>" +
            '<span class="cell-order">tried #' + (r.order + 1) + "</span>" +
            tags.map((t) => '<span class="tag t-' + t[0] + '">' + t[1] + "</span>").join("");
          b.setAttribute(
            "aria-label",
            (r.changes.length ? r.changes.join(" + ") : "base only") + ": " + r.status +
              (r.reason ? ", " + r.reason.replace(/^deadline: /, "") : "") +
              (tags.length ? ", " + tags.map((t) => t[1]).join(", ") : "") +
              ". Tried " + (r.order + 1) + " of " + data.diagnose.evaluated + "."
          );
          b.addEventListener("click", () => {
            selected.clear();
            r.changes.forEach((n) => selected.add(n));
            render();
          });
          row.appendChild(b);
        });
      host.appendChild(row);
    }
    const d = data.diagnose;
    $("search-note").textContent =
      d.evaluated + " of " + d.budget + " selections tested · " + d.checks_run + " checks run · " +
      (d.complete ? "search complete" : "search incomplete") + " · " + d.untested + " untested · litze " + data.litze;
  }

  toggles.forEach((b) =>
    b.addEventListener("click", () => {
      const n = b.dataset.change;
      if (selected.has(n)) selected.delete(n);
      else selected.add(n);
      render();
    })
  );

  const copy = $("copy");
  copy.hidden = false;
  let reset;
  copy.addEventListener("click", async () => {
    clearTimeout(reset);
    $("copy-status").textContent = "";
    let copied = false;
    try {
      await navigator.clipboard.writeText($("commands").textContent);
      copied = true;
    } catch {
      const range = document.createRange();
      range.selectNodeContents($("commands"));
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      try { copied = document.execCommand("copy"); } catch {}
    }
    copy.textContent = copied ? "Copied" : "Copy selection";
    $("copy-status").textContent = copy.textContent;
    reset = setTimeout(() => {
      copy.textContent = "Copy";
      $("copy-status").textContent = "";
    }, 1800);
  });

  buildLattice();
  render();
})();
