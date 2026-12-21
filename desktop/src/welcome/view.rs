//! Draws the welcome window: a paper page with one card that switches between starting a new
//! session and opening one. Colours repeat the review window's palette (`ui/theme.rs`) so both
//! windows read as one app; the strand colours mark the three agents in the example.

use std::path::{Path, PathBuf};

use rune::{
    Color, Cursor, Cx, El, ScrollSpec, TextEdit, TextStyle, Tx, col, el, row, text, text_input,
};

use super::form::{self, Field, Hint, Mode};
use super::{Notice, Welcome, submit};

struct Palette {
    paper: Color,
    paper_2: Color,
    card: Color,
    rule: Color,
    ink: Color,
    ink_2: Color,
    muted: Color,
    strands: [Color; 3],
    blue: Color,
    blue_bg: Color,
    pass: Color,
    pass_bg: Color,
    fail: Color,
    fail_bg: Color,
}

fn c(hex: &str) -> Color {
    rune::color::hex(hex).unwrap_or(Color::BLACK)
}

fn palette() -> Palette {
    Palette {
        paper: c("#fcf9ef"),
        paper_2: c("#f4efe0"),
        card: c("#fffdf6"),
        rule: c("#d9d4c3"),
        ink: c("#181915"),
        ink_2: c("#4a4a40"),
        muted: c("#6b6a5e"),
        strands: [c("#e74627"), c("#f5b711"), c("#164bda")],
        blue: c("#164bda"),
        blue_bg: c("#e5ecfb"),
        pass: c("#2f7a3e"),
        pass_bg: c("#e6f1e2"),
        fail: c("#c03218"),
        fail_bg: c("#fbe6df"),
    }
}

const DISPLAY: TextStyle = TextStyle::new(24.0, 700.0);
const EYEBROW: TextStyle = TextStyle::new(11.0, 680.0);
const BODY: TextStyle = TextStyle::new(13.5, 420.0);
const SMALL: TextStyle = TextStyle::new(12.0, 450.0);
const LABEL: TextStyle = TextStyle::new(12.5, 620.0);
const BUTTON: TextStyle = TextStyle::new(13.5, 640.0);

fn mono(size: f32) -> TextStyle {
    TextStyle::new(size, 450.0).mono()
}

pub fn view(s: &Welcome, _cx: &mut Cx<Welcome>) -> El {
    let p = palette();
    let mut page = col()
        .key("page")
        .w_full()
        .max_w(600.0)
        .self_center()
        .px(28.0)
        .pt(32.0)
        .pb(28.0)
        .gap(20.0)
        .child(header(&p))
        .child(tabs(s, &p))
        .child(card(s, &p));
    if let Some(n) = &s.notice {
        page = page.child(notice(n, &p));
    }
    if !s.recent.is_empty() {
        page = page.child(recent(s, &p));
    }
    let page = page.child(footer(&p));
    col().key("root").w_full().h_full().fill(p.paper).child(
        col()
            .key("scroll")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(page),
    )
}

/// Three strands, braided: the mark from the site in miniature.
fn mark(p: &Palette) -> El {
    let strand = |i: usize, w: f32| {
        el().key(format!("strand-{i}"))
            .w(w)
            .h(4.0)
            .radius(2.0)
            .fill(p.strands[i])
    };
    col()
        .key("mark")
        .gap(3.0)
        .child(strand(0, 34.0))
        .child(strand(1, 26.0))
        .child(strand(2, 30.0))
}

fn header(p: &Palette) -> El {
    col()
        .key("header")
        .w_full()
        .gap(10.0)
        .child(row().key("brand").gap(12.0).center_y().child(mark(p)).child(text("LITZE").font(EYEBROW).color(p.muted)))
        .child(text("Run agents side by side, then take what works.").font(DISPLAY).color(p.ink).w_full().wrap())
        .child(
            text("Each agent works in its own copy of your project. You review their changes here and apply only the ones you choose. Your project stays as it is until then.")
                .font(BODY)
                .color(p.ink_2)
                .w_full()
                .wrap(),
        )
}

fn tabs(s: &Welcome, p: &Palette) -> El {
    let tab = |mode: Mode, title: &str, keys: &str| {
        let on = s.mode == mode;
        el().key(if mode == Mode::Create {
            "tab-create"
        } else {
            "tab-open"
        })
        .grow(1.0)
        .h(36.0)
        .radius(8.0)
        .center()
        .fill(if on { p.card } else { p.paper_2 })
        .border(1.0, if on { p.rule } else { p.paper_2 })
        .hover(p.ink.alpha(0.04))
        .cursor(Cursor::Pointer)
        .label(format!("{title} ({keys})"))
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(
                    text(title.to_owned())
                        .font(LABEL)
                        .color(if on { p.ink } else { p.muted }),
                )
                .child(
                    text(keys.to_owned())
                        .font(mono(11.0))
                        .color(p.muted.alpha(0.8)),
                ),
        )
        .on_press(move |s: &mut Welcome, tx: &mut Tx| s.set_mode(mode, tx))
    };
    let primary = if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl+"
    };
    row()
        .key("tabs")
        .w_full()
        .gap(4.0)
        .padding(4.0)
        .radius(11.0)
        .fill(p.paper_2)
        .child(tab(Mode::Create, "New session", &format!("{primary}N")))
        .child(tab(Mode::Open, "Open session", &format!("{primary}O")))
}

fn card(s: &Welcome, p: &Palette) -> El {
    let body = match s.mode {
        Mode::Create => col()
            .key("create")
            .w_full()
            .gap(18.0)
            .child(field(
                s,
                p,
                Field::Repo,
                "Git project",
                "~/code/shop",
                &s.repo,
                "The top folder of the project, where .git is.",
                |s| &mut s.repo,
                Welcome::repo_changed,
                true,
            ))
            .child(field(
                s,
                p,
                Field::Session,
                "Session folder",
                "~/code/shop-litze",
                &s.session,
                "A new folder next to the project. Litze keeps the agents’ copies here.",
                |s| &mut s.session,
                Welcome::session_changed,
                false,
            ))
            .child(agents(s, p)),
        Mode::Open => col().key("open").w_full().gap(18.0).child(field(
            s,
            p,
            Field::Open,
            "Session folder",
            "~/code/shop-litze",
            &s.open,
            "A folder made by New session or litze start.",
            |s| &mut s.open,
            Welcome::open_changed,
            true,
        )),
    };
    col()
        .key("card")
        .w_full()
        .padding(24.0)
        .gap(20.0)
        .radius(14.0)
        .fill(p.card)
        .border(1.0, p.rule)
        .shadow(1.0, 6.0, p.ink.alpha(0.05))
        .child(body)
        .child(actions(s, p))
}

#[allow(clippy::too_many_arguments)]
fn field(
    s: &Welcome,
    p: &Palette,
    which: Field,
    title: &str,
    example: &str,
    edit: &TextEdit,
    help: &str,
    access: for<'a> fn(&'a mut Welcome) -> &'a mut TextEdit,
    changed: fn(&mut Welcome),
    first: bool,
) -> El {
    let problem = s.problem.as_ref().filter(|q| q.field == which);
    let border = if problem.is_some() { p.fail } else { p.rule };
    let mut input = text_input(edit, mono(13.5))
        .key(which.key())
        .single_line()
        .label(title.to_owned())
        .placeholder(example.to_owned(), p.muted.alpha(0.7))
        .color(p.ink)
        .caret(p.blue, p.blue_bg)
        .w_full()
        .h(40.0)
        .px(12.0)
        .py(10.0)
        .radius(8.0)
        .fill(c("#ffffff"))
        .border(1.0, border)
        .focus_ring(2.0, 1.0, p.blue.alpha(0.55))
        .disabled(s.busy.is_some())
        .on_edit(access)
        .on_input_change(move |s: &mut Welcome, _tx: &mut Tx| changed(s))
        .on_submit(|s: &mut Welcome, tx: &mut Tx| submit(s, tx));
    if first {
        input = input.autofocus();
    }
    col()
        .key(format!("{}-group", which.key()))
        .w_full()
        .gap(6.0)
        .child(text(title.to_owned()).font(LABEL).color(p.ink))
        .child(input)
        .child(under(
            p,
            problem.map(|q| q.text.as_str()),
            s.hint(which),
            help,
        ))
}

/// The line under a field: an error from submitting wins, then what the disk shows, then help.
fn under(p: &Palette, problem: Option<&str>, hint: Option<&Hint>, help: &str) -> El {
    let (mark, words, color) = match (problem, hint) {
        (Some(why), _) => ("!", why.to_owned(), p.fail),
        (None, Some(Hint::Bad(why))) => ("●", why.clone(), p.fail),
        (None, Some(Hint::Good(why))) => ("✓", why.clone(), p.pass),
        (None, None) => ("", help.to_owned(), p.muted),
    };
    let mut line = row().key("under").w_full().gap(6.0);
    if !mark.is_empty() {
        line = line.child(text(mark).font(SMALL).color(color));
    }
    line.child(
        text(words)
            .font(SMALL)
            .color(if problem.is_some() || mark.is_empty() {
                color
            } else {
                p.ink_2
            })
            .grow(1.0)
            .shrink()
            .wrap(),
    )
}

fn agents(s: &Welcome, p: &Palette) -> El {
    let problem = s.problem.as_ref().filter(|q| q.field == Field::Agents);
    let border = if problem.is_some() { p.fail } else { p.rule };
    let input = text_input(&s.agents, mono(13.5))
        .key(Field::Agents.key())
        .single_line()
        .label("Agents")
        .placeholder(form::SUGGESTED_AGENTS, p.muted.alpha(0.7))
        .color(p.ink)
        .caret(p.blue, p.blue_bg)
        .w_full()
        .h(40.0)
        .px(12.0)
        .py(10.0)
        .radius(8.0)
        .fill(c("#ffffff"))
        .border(1.0, border)
        .focus_ring(2.0, 1.0, p.blue.alpha(0.55))
        .disabled(s.busy.is_some())
        .on_edit(|s: &mut Welcome| &mut s.agents)
        .on_input_change(|s: &mut Welcome, _tx: &mut Tx| s.agents_changed())
        .on_submit(|s: &mut Welcome, tx: &mut Tx| submit(s, tx));
    let names = s.agent_names();
    let mut chips = row().key("chips").w_full().gap(6.0).center_y();
    for (i, name) in names.iter().enumerate().take(8) {
        let strand = p.strands[i % 3];
        chips = chips.child(
            row()
                .key(format!("chip-{i}"))
                .h(24.0)
                .px(9.0)
                .gap(6.0)
                .center_y()
                .radius(12.0)
                .fill(p.paper_2)
                .child(el().w(7.0).h(7.0).radius(3.5).fill(strand))
                .child(text(name.clone()).font(mono(12.0)).color(p.ink)),
        );
    }
    if names.len() > 8 {
        chips = chips.child(
            text(format!("+{}", names.len() - 8))
                .font(SMALL)
                .color(p.muted),
        );
    }
    let help = match names.len() {
        0 => "Name the agents, separated by spaces. Each gets its own copy.".to_owned(),
        1 => "One agent, one copy of the project. Add names separated by spaces.".to_owned(),
        n => format!("{n} agents, each with its own copy of the project."),
    };
    let mut group = col()
        .key("agents-group")
        .w_full()
        .gap(6.0)
        .child(text("Agents").font(LABEL).color(p.ink))
        .child(input);
    if !names.is_empty() {
        group = group.child(chips);
    }
    group.child(under(p, problem.map(|q| q.text.as_str()), None, &help))
}

fn actions(s: &Welcome, p: &Palette) -> El {
    let busy = s.busy.is_some();
    let (idle, doing) = match s.mode {
        Mode::Create => ("Create session", "Creating session…"),
        Mode::Open => ("Open session", "Opening session…"),
    };
    let label = if busy { doing } else { idle };
    let button = el()
        .key("go")
        .h(40.0)
        .px(20.0)
        .radius(8.0)
        .center()
        .fill(if busy { p.ink_2 } else { p.ink })
        .hover(p.paper.alpha(0.08))
        .cursor(if busy {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .focus_ring(2.0, 2.0, p.blue.alpha(0.55))
        .disabled(busy)
        .label(label)
        .child(text(label).font(BUTTON).color(p.paper))
        .on_press(|s: &mut Welcome, tx: &mut Tx| submit(s, tx));
    let note = match (busy, s.mode) {
        (true, Mode::Create) => "Copying the project for each agent. Large projects take a moment.",
        (true, Mode::Open) => "Checking the session.",
        (false, Mode::Create) => "Press Enter in any field. Only the session folder is created.",
        (false, Mode::Open) => "Press Enter to open. Nothing is changed.",
    };
    row()
        .key("actions")
        .w_full()
        .gap(16.0)
        .center_y()
        .child(button)
        .child(
            text(note)
                .font(SMALL)
                .color(p.muted)
                .grow(1.0)
                .shrink()
                .wrap(),
        )
}

fn notice(n: &Notice, p: &Palette) -> El {
    let (fg, bg, mark) = if n.ok {
        (p.pass, p.pass_bg, "✓")
    } else {
        (p.fail, p.fail_bg, "!")
    };
    row()
        .key("notice")
        .w_full()
        .padding(14.0)
        .gap(10.0)
        .radius(10.0)
        .fill(bg)
        .border(1.0, fg.alpha(0.25))
        .child(text(mark).font(LABEL).color(fg))
        .child(
            text(n.text.clone())
                .font(BODY)
                .color(p.ink)
                .grow(1.0)
                .shrink()
                .wrap()
                .selectable(true),
        )
}

fn recent(s: &Welcome, p: &Palette) -> El {
    let busy = s.busy.is_some();
    let mut list = col()
        .key("recent-list")
        .w_full()
        .radius(10.0)
        .border(1.0, p.rule)
        .fill(p.card);
    for (i, path) in s.recent.iter().enumerate() {
        if i > 0 {
            list = list.child(el().key(format!("rule-{i}")).w_full().h(1.0).fill(p.rule));
        }
        list = list.child(recent_row(i, path, s.home.as_deref(), busy, p));
    }
    col()
        .key("recent")
        .w_full()
        .gap(10.0)
        .child(text("RECENT SESSIONS").font(EYEBROW).color(p.muted))
        .child(list)
}

fn recent_row(i: usize, path: &Path, home: Option<&Path>, busy: bool, p: &Palette) -> El {
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let place = path
        .parent()
        .map(|d| form::tilde(d, home))
        .unwrap_or_default();
    let open_path: PathBuf = path.to_path_buf();
    let forget_path: PathBuf = path.to_path_buf();
    let open = row()
        .key("open")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(10.0)
        .center_y()
        .cursor(if busy {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .disabled(busy)
        .label(format!("Open {}", path.display()))
        .child(el().w(6.0).h(6.0).radius(3.0).fill(p.strands[i % 3]))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(text(name).font(LABEL).color(p.ink).truncate())
                .child(text(place).font(mono(11.5)).color(p.muted).truncate()),
        )
        .on_press(move |s: &mut Welcome| s.open_recent(&open_path));
    let forget = el()
        .key("forget")
        .h(28.0)
        .px(10.0)
        .radius(6.0)
        .center()
        .hover(p.ink.alpha(0.06))
        .cursor(Cursor::Pointer)
        .label(format!("Forget {}", path.display()))
        .child(text("Forget").font(SMALL).color(p.muted))
        .on_press(move |s: &mut Welcome| s.forget(&forget_path));
    row()
        .key(format!("recent-{i}"))
        .w_full()
        .px(14.0)
        .py(10.0)
        .gap(10.0)
        .center_y()
        .hover(p.ink.alpha(0.03))
        .child(open)
        .child(forget)
}

fn footer(p: &Palette) -> El {
    col()
        .key("footer")
        .w_full()
        .gap(8.0)
        .padding(16.0)
        .radius(10.0)
        .fill(p.blue_bg.alpha(0.55))
        .child(text("EXAMPLE").font(EYEBROW).color(p.blue))
        .child(
            text("Project ~/code/shop, session ~/code/shop-litze, agents api ui shortcuts. Each agent then works in its own folder: ~/code/shop-litze/api, /ui and /shortcuts. Start your agents there.")
                .font(SMALL)
                .color(p.ink_2)
                .w_full()
                .wrap(),
        )
}
