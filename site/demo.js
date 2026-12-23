// Browser simulation of a Litze agent session. Nothing here runs Litze or reads files.
(function () {
  "use strict";

  const $ = (id) => document.getElementById(id);
  const SESSION = "../search";
  const REVIEW = "first";
  const ICON = { repo: "../design-system", source: "icons/search.svg", dest: "assets/search.svg" };
  const AGENTS = [
    {
      name: "api",
      files: ["src/search.rs", "src/main.rs"],
      cls: "c-api",
      start: 2,
      drafts: ["Adds search(query) over file names", "Matches results regardless of case", "Lists prefix matches first"],
    },
    {
      name: "ui",
      files: ["src/panel.rs", "src/main.rs"],
      cls: "c-ui",
      start: 1,
      drafts: ["Adds the results panel", "Highlights the matched text", "Shows an empty state"],
    },
    {
      name: "shortcuts",
      files: ["src/keys.rs"],
      cls: "c-keys",
      start: 1,
      drafts: ["Changes the hint from Ctrl+F to Ctrl+K", "Closes the panel on Esc", "Moves through hits with arrow keys"],
    },
  ];
  const INITIAL = ["api", "ui"];
  // The line in src/main.rs that api and ui both edit, as in examples/agents.rs.
  const LINE = { path: "src/main.rs", number: 5, head: "const VIEW: panel::View = panel::View { ", tail: " };" };
  const START_MESSAGE = "Choose agents or borrow an icon to update the command.";

  let state;
  function fresh() {
    const draft = {};
    AGENTS.forEach((a) => (draft[a.name] = a.start));
    return { picked: new Set(INITIAL), draft: draft, borrow: false, clash: false, frozen: null, message: START_MESSAGE };
  }

  const esc = (s) =>
    String(s).replace(/[&<>"]/g, (ch) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[ch]);
  const code = (s) => "<code>" + esc(s) + "</code>";
  const byName = (name) => AGENTS.find((a) => a.name === name);
  function join(list) {
    if (list.length < 2) return list.join("");
    return list.slice(0, -1).join(", ") + " and " + list[list.length - 1];
  }

  // The review that is frozen, or the one litze try would freeze right now.
  function selection() {
    if (state.frozen) return state.frozen;
    return {
      agents: AGENTS.filter((a) => state.picked.has(a.name)).map((a) => ({ name: a.name, draft: state.draft[a.name] })),
      borrow: state.borrow,
      clash: state.clash,
    };
  }
  const frozenDraft = (name) => {
    const hit = state.frozen && state.frozen.agents.find((x) => x.name === name);
    return hit ? hit.draft : 0;
  };

  function tryCommand(sel, wrap) {
    const names = sel.agents.map((x) => x.name);
    let cmd = "litze try " + SESSION + " " + REVIEW + (names.length ? " " + names.join(" ") : " <agent>");
    if (sel.borrow) cmd += (wrap ? " \\\n  " : " ") + "--from " + ICON.repo + " " + ICON.source + " " + ICON.dest;
    return cmd;
  }
  function selectionText(sel) {
    const parts = sel.agents.map((x) => x.name + " draft " + x.draft);
    if (sel.borrow) parts.push(ICON.dest + " from " + ICON.repo);
    return join(parts);
  }
  // Each path the selection changes, with the agents that change it.
  function fileOwners(sel) {
    const owners = new Map();
    sel.agents.forEach((x) =>
      byName(x.name).files.forEach((file) => {
        if (!owners.has(file)) owners.set(file, []);
        owners.get(file).push(x);
      })
    );
    return owners;
  }
  function reviewedFiles(sel) {
    const files = Array.from(fileOwners(sel).keys());
    if (sel.borrow) files.push(ICON.dest);
    return files;
  }
  const plural = (n, word) => n + " " + word + (n === 1 ? "" : "s");

  // What the shared line holds for this selection. api sets limit: 2, ui sets
  // icon: true and, with the conflict switch on, limit: 3 as well.
  function shared(sel) {
    const names = sel.agents.map((x) => x.name);
    const api = names.includes("api");
    const ui = names.includes("ui");
    return {
      api: api,
      ui: ui,
      conflict: api && ui && sel.clash,
      limit: api ? { value: "2", who: "api" } : ui && sel.clash ? { value: "3", who: "ui" } : { value: "0", who: null },
      icon: ui ? { value: "true", who: "ui" } : { value: "false", who: null },
    };
  }
  function token(field, part, clash) {
    const text = esc(field + ": " + part.value);
    if (!part.who) return '<span class="tok">' + text + "</span>";
    return '<mark class="tok ' + byName(part.who).cls + (clash ? " clash" : "") + '">' + text + "</mark>";
  }
  function lineHtml(limit, icon, clash) {
    return "<code>" + esc(LINE.head) + token("limit", limit, clash) + ", " + token("icon", icon, false) + esc(LINE.tail) + "</code>";
  }
  function conflictText() {
    return (
      "the selected work conflicts, so no review was created. Litze never picks a side:\n" +
      "  edit/edit on " + LINE.path + ": api, ui\n" +
      "    line 5 of the starting version: api has line 5, ui has line 5"
    );
  }

  function render() {
    const sel = selection();
    const frozen = Boolean(state.frozen);

    document.querySelectorAll("[data-agent]").forEach((li) => {
      const a = byName(li.dataset.agent);
      const n = state.draft[a.name];
      const kept = frozenDraft(a.name);
      const pick = li.querySelector(".pick");
      pick.setAttribute("aria-pressed", String(frozen ? kept > 0 : state.picked.has(a.name)));
      pick.disabled = frozen;
      li.classList.toggle("is-picked", frozen ? kept > 0 : state.picked.has(a.name));
      li.querySelectorAll(".pips i").forEach((pip, i) => {
        pip.className = (i < n ? "on" : "") + (i + 1 === kept ? " kept" : "");
      });
      let text = "Draft " + n + " of " + a.drafts.length + " · " + a.drafts[n - 1];
      if (kept && n > kept) text += " · first holds draft " + kept;
      li.querySelector(".draft-text").textContent = text;
      const next = li.querySelector(".advance");
      const last = n >= a.drafts.length;
      next.disabled = last;
      next.textContent = last ? "Latest draft" : "Next draft";
      next.setAttribute("aria-label", last ? a.name + " is on its latest draft" : "Move " + a.name + " to draft " + (n + 1));
    });

    const borrow = $("borrow");
    borrow.setAttribute("aria-pressed", String(sel.borrow));
    borrow.disabled = frozen;

    const clash = $("clash");
    clash.setAttribute("aria-pressed", String(sel.clash));
    clash.disabled = frozen;

    const line = shared(sel);
    const freeze = $("freeze");
    freeze.disabled = frozen || sel.agents.length === 0 || line.conflict;
    freeze.textContent = frozen ? "Saved review “first”" : "Save review “first”";

    $("lock-note").textContent = frozen
      ? "The review stays on the versions you picked. Give the next review a new name."
      : sel.agents.length === 0
        ? "Pick at least one agent to make a review."
        : line.conflict
          ? "Saving is blocked. Leave out api or ui, or drop ui’s limit change."
          : "Pause writes in the selected directories during capture.";

    const badge = $("state");
    badge.textContent = frozen ? "frozen" : line.conflict ? "conflict" : "not frozen";
    badge.classList.toggle("is-frozen", frozen);
    badge.classList.toggle("is-clash", line.conflict);

    $("cmd-label").textContent = frozen ? "Frozen with" : "Preview · run from your project’s Git root";
    $("try-cmd").innerHTML = code(tryCommand(sel, true));
    const out = $("try-out");
    out.hidden = !line.conflict;
    out.textContent = line.conflict ? conflictText() : "";

    const owners = fileOwners(sel);
    $("in-title").textContent = frozen ? "In first" : "Would enter first";
    $("in-count").textContent = "· " + plural(reviewedFiles(sel).length, "file");
    const inRows = Array.from(owners, ([file, by]) => {
      if (by.length === 1) {
        const a = byName(by[0].name);
        let what = a.name + ", draft " + by[0].draft;
        if (file === LINE.path) what += ", " + (a.name === "api" ? "limit: 2" : sel.clash ? "limit: 3, icon: true" : "icon: true");
        return '<li class="' + a.cls + '">' + code(file) + "<span>" + esc(what) + "</span></li>";
      }
      return line.conflict
        ? '<li class="c-both is-clash">' + code(file) + "<span>conflict: api and ui both set limit</span></li>"
        : '<li class="c-both">' + code(file) + "<span>api and ui, one line</span></li>";
    });
    if (sel.borrow) {
      inRows.push(
        '<li class="c-borrow">' + code(ICON.dest) + "<span>" + esc(ICON.source + " at HEAD of " + ICON.repo) + "</span></li>"
      );
    }
    $("in-list").innerHTML = inRows.length ? inRows.join("") : '<li class="empty"><span>No agent picked yet.</span></li>';

    const outRows = [];
    AGENTS.forEach((a) => {
      const n = state.draft[a.name];
      const kept = frozen ? frozenDraft(a.name) : state.picked.has(a.name) ? n : 0;
      const paths = a.files.map(code).join(" ");
      if (!kept) {
        outRows.push('<li class="' + a.cls + '"><span class="paths">' + paths + "</span><span>" + esc(a.name + ", draft " + n + ", not picked") + "</span></li>");
      } else if (n > kept) {
        // Newer drafts change the search and the panel. The shared line stays as it was.
        outRows.push(
          '<li class="' + a.cls + '">' + code(a.files[0]) + "<span>" + esc(a.name + ", draft " + n + " in " + SESSION + "/" + a.name) + "</span></li>"
        );
      }
    });
    $("out-list").innerHTML = outRows.length
      ? outRows.join("")
      : '<li class="empty"><span>Nothing. Every agent’s current draft is picked.</span></li>';

    renderShared(sel, line, frozen);

    $("after").hidden = !frozen;
    if (frozen) {
      $("apply-text").textContent =
        "Applies the saved changes to " + join(reviewedFiles(sel)) +
        ". Keep the original commit and affected files unchanged until you apply. You decide what to stage.";
    }

    $("explain").textContent = state.message;

    const lines = [
      "litze start " + SESSION + " " + AGENTS.map((a) => a.name).join(" "),
      "# Let agents edit their directories. Pause selected writers.",
      "litze status " + SESSION,
      tryCommand(sel, true),
      "litze diff " + SESSION + " " + REVIEW,
      "# Run the app in " + SESSION + "/reviews/" + REVIEW + " before applying.",
      "# litze apply " + SESSION + " " + REVIEW,
    ];
    if (line.conflict) lines.splice(4, 3, "# Litze stops here. Resolve the conflicting limits and retry.");
    $("copy").disabled = !sel.agents.length;
    $("commands").innerHTML = code(sel.agents.length ? lines.join("\n") : "Pick at least one agent to see the commands.");
  }

  function renderShared(sel, line, frozen) {
    const rows = $("line-rows");
    const origins = [];
    if (line.conflict) {
      rows.innerHTML =
        '<p class="line-row c-api"><span class="who">api</span>' + lineHtml(line.limit, { value: "false", who: null }, true) + "</p>" +
        '<p class="line-row c-ui"><span class="who">ui</span>' + lineHtml({ value: "3", who: "ui" }, line.icon, true) + "</p>";
      origins.push('<li class="is-clash">' + code("limit") + "<span>api sets 2, ui sets 3. Litze does not pick one.</span></li>");
      origins.push('<li class="c-ui">' + code("icon: true") + "<span>from ui</span></li>");
    } else {
      rows.innerHTML = '<p class="line-row">' + lineHtml(line.limit, line.icon, false) + "</p>";
      [["limit", line.limit], ["icon", line.icon]].forEach(([field, part]) => {
        origins.push(
          '<li class="' + (part.who ? byName(part.who).cls : "c-base") + '">' + code(field + ": " + part.value) +
            "<span>" + (part.who ? "from " + part.who : "unchanged from the original commit") + "</span></li>"
        );
      });
    }
    $("origins").innerHTML = origins.join("");

    let note;
    if (line.conflict) {
      note = "The API draft sets the limit to 2 and the UI draft sets it to 3. Litze stops before saving the review. Drop one change or agree on a value.";
    } else if (line.api && line.ui) {
      note = "The two agents changed different values, so Litze keeps both. If both agents make the same edit, Litze keeps it once.";
    } else if (line.api || line.ui) {
      note = "Only " + (line.api ? "api" : "ui") + " is picked, so the line takes its edit and keeps the other value from the original commit.";
    } else {
      note = "No picked agent changes this line. It stays as in the original commit.";
    }
    if (frozen && (line.api || line.ui)) note = "first holds this line. Later edits in the agent directories do not change it.";
    $("shared-note").textContent = note;
    $("resolve").hidden = !line.conflict || frozen;
    $("shared").classList.toggle("is-clash", line.conflict);
  }

  function previewMessage() {
    const sel = selection();
    if (!sel.agents.length) return "No agent picked. litze try needs at least one.";
    const line = shared(sel);
    let text = "first would take " + selectionText(sel) + ".";
    if (line.conflict) {
      text += " api and ui both change limit on line " + LINE.number + " of " + LINE.path + ", so litze try would report a conflict and save nothing.";
    } else if (line.api && line.ui) {
      text += " Line " + LINE.number + " of " + LINE.path + " gets limit: 2 from api and icon: true from ui.";
    }
    return text;
  }

  document.querySelectorAll("[data-agent]").forEach((li) => {
    const name = li.dataset.agent;
    li.querySelector(".pick").addEventListener("click", () => {
      if (state.frozen) return;
      if (state.picked.has(name)) state.picked.delete(name);
      else state.picked.add(name);
      state.message = previewMessage();
      render();
    });
    li.querySelector(".advance").addEventListener("click", () => {
      const a = byName(name);
      if (state.draft[name] >= a.drafts.length) return;
      state.draft[name] += 1;
      const n = state.draft[name];
      const kept = frozenDraft(name);
      if (kept) {
        state.message =
          name + " moved to draft " + n + " in " + SESSION + "/" + name + ". first still holds draft " + kept +
          ". Run litze status ../search to see which agents have changed since that review. " +
          "Use a new review name to try draft " + n + ".";
      } else if (state.frozen) {
        state.message = name + " moved to draft " + n + ". It is not in first, so the review does not change.";
      } else if (state.picked.has(name)) {
        state.message = name + " moved to draft " + n + ". Nothing is frozen yet, so first would take draft " + n + ".";
      } else {
        state.message = name + " moved to draft " + n + ". It is not picked, so it stays private.";
      }
      render();
    });
  });

  $("borrow").addEventListener("click", () => {
    if (state.frozen) return;
    state.borrow = !state.borrow;
    state.message = state.borrow
      ? "first would also get " + ICON.dest + ", copied from " + ICON.source + " at HEAD of " + ICON.repo +
        ". Litze saves that commit and path, so the review no longer needs the other repository."
      : previewMessage();
    render();
  });

  $("clash").addEventListener("click", () => {
    if (state.frozen) return;
    state.clash = !state.clash;
    const line = shared(selection());
    state.message = state.clash
      ? "ui now also sets limit: 3 in its own copy." +
        (line.conflict
          ? " api sets limit: 2 in the same place, so litze try would stop with an edit/edit conflict on " + LINE.path + ". Saving is blocked."
          : " Pick api and ui together to see the conflict.")
      : "ui no longer changes the limit. " + previewMessage();
    render();
  });

  $("resolve").addEventListener("click", () => {
    if (state.frozen || !state.clash) return;
    state.clash = false;
    state.message =
      "ui dropped its limit change and keeps icon: true. The line combines again: limit: 2 from api, icon: true from ui. You can save first.";
    render();
    $("explain").focus({ preventScroll: true });
  });

  $("freeze").addEventListener("click", () => {
    const sel = selection();
    if (state.frozen || sel.agents.length === 0 || shared(sel).conflict) return;
    state.frozen = { agents: sel.agents.map((x) => ({ name: x.name, draft: x.draft })), borrow: sel.borrow, clash: sel.clash };
    const left = AGENTS.filter((a) => !state.picked.has(a.name)).map((a) => a.name);
    state.message =
      "Froze first with " + selectionText(sel) + ". Litze copied those files once, so agents only pause for that moment." +
      (shared(sel).api && shared(sel).ui
        ? " Line " + LINE.number + " of " + LINE.path + " holds limit: 2 from api and icon: true from ui."
        : "") +
      (left.length ? " " + join(left) + " never stopped, and that work stays in " + SESSION + "." : "") +
      " Try Next draft on an agent to see what the review keeps.";
    render();
    $("explain").focus({ preventScroll: true });
  });

  $("reset").addEventListener("click", () => {
    state = fresh();
    state.message = "Back to the start. api and ui are picked, ui leaves the limit alone and nothing is frozen.";
    render();
  });

  const copy = $("copy");
  copy.hidden = false;
  let restore;
  copy.addEventListener("click", async () => {
    clearTimeout(restore);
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
      try {
        copied = document.execCommand("copy");
      } catch {}
    }
    copy.textContent = copied ? "Copied" : "Copy selection";
    $("copy-status").textContent = copy.textContent;
    restore = setTimeout(() => {
      copy.textContent = "Copy";
      $("copy-status").textContent = "";
    }, 1800);
  });

  $("explain").tabIndex = -1;
  state = fresh();
  render();
})();
