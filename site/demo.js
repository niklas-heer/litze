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
      file: "src/search.rs",
      cls: "c-api",
      start: 2,
      drafts: ["Adds search(query) over file names", "Matches results regardless of case", "Lists prefix matches first"],
    },
    {
      name: "ui",
      file: "src/panel.rs",
      cls: "c-ui",
      start: 1,
      drafts: ["Adds the results panel", "Highlights the matched text", "Shows an empty state"],
    },
    {
      name: "shortcuts",
      file: "src/keys.rs",
      cls: "c-keys",
      start: 1,
      drafts: ["Changes the hint from Ctrl+F to Ctrl+K", "Closes the panel on Esc", "Moves through hits with arrow keys"],
    },
  ];
  const INITIAL = ["api", "ui"];
  const START_MESSAGE = "Choose agents or borrow an icon to update the command.";

  let state;
  function fresh() {
    const draft = {};
    AGENTS.forEach((a) => (draft[a.name] = a.start));
    return { picked: new Set(INITIAL), draft: draft, borrow: false, frozen: null, message: START_MESSAGE };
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
  function reviewedFiles(sel) {
    const files = sel.agents.map((x) => byName(x.name).file);
    if (sel.borrow) files.push(ICON.dest);
    return files;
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

    const freeze = $("freeze");
    freeze.disabled = frozen || sel.agents.length === 0;
    freeze.textContent = frozen ? "Saved review “first”" : "Save review “first”";

    $("lock-note").textContent = frozen
      ? "The review stays on the versions you picked. Give the next review a new name."
      : sel.agents.length === 0
        ? "Pick at least one agent to make a review."
        : "Pause writes in the selected directories during capture.";

    const badge = $("state");
    badge.textContent = frozen ? "frozen" : "not frozen";
    badge.classList.toggle("is-frozen", frozen);

    $("cmd-label").textContent = frozen ? "Frozen with" : "Preview · run from your project’s Git root";
    $("try-cmd").innerHTML = code(tryCommand(sel, true));

    $("in-title").textContent = frozen ? "In first" : "Would enter first";
    const inRows = sel.agents.map((x) => {
      const a = byName(x.name);
      return '<li class="' + a.cls + '">' + code(a.file) + "<span>" + esc(a.name + ", draft " + x.draft) + "</span></li>";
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
      if (!kept) {
        outRows.push('<li class="' + a.cls + '">' + code(a.file) + "<span>" + esc(a.name + ", draft " + n + ", not picked") + "</span></li>");
      } else if (n > kept) {
        outRows.push(
          '<li class="' + a.cls + '">' + code(a.file) + "<span>" + esc(a.name + ", draft " + n + " in " + SESSION + "/" + a.name) + "</span></li>"
        );
      }
    });
    $("out-list").innerHTML = outRows.length
      ? outRows.join("")
      : '<li class="empty"><span>Nothing. Every agent’s current draft is picked.</span></li>';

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
    $("copy").disabled = !sel.agents.length;
    $("commands").innerHTML = code(sel.agents.length ? lines.join("\n") : "Pick at least one agent to see the commands.");
  }

  function previewMessage() {
    const sel = selection();
    return sel.agents.length
      ? "first would take " + selectionText(sel) + "."
      : "No agent picked. litze try needs at least one.";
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

  $("freeze").addEventListener("click", () => {
    const sel = selection();
    if (state.frozen || sel.agents.length === 0) return;
    state.frozen = { agents: sel.agents.map((x) => ({ name: x.name, draft: x.draft })), borrow: sel.borrow };
    const left = AGENTS.filter((a) => !state.picked.has(a.name)).map((a) => a.name);
    state.message =
      "Froze first with " + selectionText(sel) + ". Litze copied those files once, so agents only pause for that moment." +
      (left.length ? " " + join(left) + " never stopped, and that work stays in " + SESSION + "." : "") +
      " Try Next draft on an agent to see what the review keeps.";
    render();
    $("explain").focus({ preventScroll: true });
  });

  $("reset").addEventListener("click", () => {
    state = fresh();
    state.message = "Back to the start. api and ui are picked and nothing is frozen.";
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
