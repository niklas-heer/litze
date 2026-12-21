//! Draws the window from `State`. Every control that writes is disabled with a stated
//! reason while it is not allowed; nothing here talks to the CLI directly.

use std::borrow::Cow;

use rune::{Color, Cursor, Cx, El, ScrollSpec, Tx, col, el, row, spacer, text, text_input};

use super::diff::{Kind, Line};
use super::model::{self, Write};
use super::theme::{self, BODY, DISPLAY, EYEBROW, HEADING, LABEL, SMALL, Theme, mono};
use super::{DiffView, Notice, State};
use crate::bridge::{Agent, Change, Review, Status};

/// Below this width the sidebar stacks above the review.
const NARROW: f32 = 860.0;
const ROW_H: f32 = 20.0;

#[derive(Clone, Copy, PartialEq)]
enum Btn {
    Primary,
    Quiet,
    Danger,
}

fn button(t: &Theme, key: &str, label: &str, kind: Btn, enabled: bool) -> El {
    let (fill, ink, border, hover) = match kind {
        Btn::Primary => (t.ink, t.paper, t.ink, t.ink_2),
        Btn::Danger => (t.red_ink, Color::WHITE, t.red_ink, t.fail),
        Btn::Quiet => (t.card, t.ink, t.rule, t.paper_2),
    };
    let (fill, ink, border) = if enabled {
        (fill, ink, border)
    } else {
        (t.paper_2, t.muted, t.rule)
    };
    let mut b = row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .h(30.0)
        .px(12.0)
        .center_y()
        .radius(7.0)
        .fill(fill)
        .border(1.0, border)
        .focusable(enabled)
        .disabled(!enabled)
        .child(text(label.to_owned()).font(LABEL).color(ink));
    if enabled {
        b = b.hover_fill(hover).cursor(Cursor::Pointer);
    }
    b
}

fn chip(label: impl Into<String>, ink: Color, fill: Color) -> El {
    row()
        .h(22.0)
        .px(8.0)
        .center_y()
        .radius(11.0)
        .fill(fill)
        .child(text(label.into()).font(SMALL).color(ink))
}

fn eyebrow(t: &Theme, label: &str) -> El {
    text(label.to_uppercase()).font(EYEBROW).color(t.muted)
}

fn rule(t: &Theme) -> El {
    el().h(1.0).w_full().fill(t.rule)
}

/// The three strands of the Litze mark.
fn mark(t: &Theme) -> El {
    let strand = |c: Color| el().w(22.0).h(4.0).radius(2.0).fill(c);
    col()
        .gap(3.0)
        .child(strand(t.red))
        .child(strand(t.gold))
        .child(strand(t.blue))
}

fn kind_glyph(t: &Theme, kind: &str) -> El {
    let (g, c) = match kind {
        "added" => ("A", t.pass),
        "deleted" => ("D", t.fail),
        _ => ("M", t.blue),
    };
    text(g).font(mono(11.0)).color(c).w(12.0)
}

fn change_row(t: &Theme, ch: &Change) -> El {
    row()
        .gap(6.0)
        .center_y()
        .min_w(0.0)
        .child(kind_glyph(t, &ch.kind))
        .child(
            text(ch.path.clone())
                .font(mono(11.5))
                .color(t.ink_2)
                .truncate_middle(),
        )
}

fn path_actions(t: &Theme, key: &str, path: &str) -> El {
    let copy = path.to_owned();
    let open = path.to_owned();
    row()
        .gap(6.0)
        .child(
            button(t, &format!("{key}-copy"), "Copy path", Btn::Quiet, true).on_press(
                move |s: &mut State, tx: &mut Tx| {
                    tx.copy(copy.clone());
                    s.notice = Some(Notice {
                        ok: true,
                        text: format!("Copied {copy}"),
                    });
                },
            ),
        )
        .child(
            button(t, &format!("{key}-open"), "Open folder", Btn::Quiet, true).on_press(
                move |s: &mut State, tx: &mut Tx| {
                    if let Err(e) = tx.open_path(&open) {
                        s.notice = Some(Notice {
                            ok: false,
                            text: format!("Cannot open {open}: {e:?}"),
                        });
                    }
                },
            ),
        )
}

fn header(s: &State, t: &Theme) -> El {
    let session = s.client.path().to_string_lossy().into_owned();
    let mut state_chip = match (&s.busy, &s.status_error) {
        (Some(job), _) => chip(job.doing(), t.blue, t.blue_bg),
        (None, Some(_)) => chip("Status is stale", t.fail, t.fail_bg),
        (None, None) if s.status.is_some() => chip("Scan complete", t.pass, t.pass_bg),
        _ => chip("Not loaded", t.muted, t.paper_2),
    };
    state_chip = state_chip
        .key("state")
        .role("status")
        .live_region(rune::LiveRegion::Polite);
    let commit = s.status.as_ref().map(|st| {
        let head = match &st.head {
            Some(h) if h != &st.commit => format!(
                "base {} · HEAD moved to {}",
                model::short(&st.commit),
                model::short(h)
            ),
            _ => format!("base {}", model::short(&st.commit)),
        };
        text(head).font(mono(11.5)).color(t.muted)
    });
    let refresh = button(t, "refresh", "Refresh", Btn::Quiet, s.busy.is_none())
        .help("Read the session again (Ctrl+R)")
        .on_press(|s: &mut State| s.refresh());
    let narrow = s.width < NARROW;
    let title = row()
        .gap(12.0)
        .center_y()
        .min_w(0.0)
        .shrink()
        .child(mark(t))
        .child(text("Litze").font(DISPLAY).color(t.ink))
        .child(
            text(
                s.client
                    .path()
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            )
            .help(session.clone())
            .font(mono(12.0))
            .color(t.ink_2)
            .truncate_middle()
            .selectable(true),
        );
    let mut bar = row()
        .key("header")
        .w_full()
        .px(20.0)
        .py(12.0)
        .gap(12.0)
        .center_y()
        .fill(t.card)
        .child(title);
    if !narrow {
        bar = bar.child(path_actions(t, "session", &session));
    }
    bar = bar.child(spacer());
    if let Some(c) = commit.filter(|_| !narrow) {
        bar = bar.child(c);
    }
    bar.child(state_chip).child(refresh)
}

fn banner(t: &Theme, key: &str, ink: Color, fill: Color, msg: String, action: Option<El>) -> El {
    let mut b = row()
        .key(key.to_owned())
        .w_full()
        .px(20.0)
        .py(9.0)
        .gap(12.0)
        .center_y()
        .fill(fill)
        .role("alert")
        .child(text(msg).font(BODY).color(ink).wrap().grow(1.0).min_w(0.0));
    if let Some(a) = action {
        b = b.child(a);
    }
    let _ = t;
    b
}

fn banners(s: &State, t: &Theme) -> El {
    let mut c = col().w_full();
    if let Some(st) = s.status.as_ref().filter(|st| st.pending) {
        let msg = match &st.pending_review {
            Some(r) => format!("An apply of {r} was interrupted. Check its diff, then recover it. Freezing and applying wait until then."),
            None => "An apply was interrupted. Select the review it came from, check its diff, then recover it. Freezing and applying wait until then.".into(),
        };
        c = c.child(banner(t, "pending", t.gold_ink, t.gold_bg, msg, None));
    }
    if let Some(e) = &s.status_error {
        let msg = if s.status.is_some() {
            format!("Showing the last good status. Reading the session failed: {e}")
        } else {
            format!("Cannot read the session: {e}")
        };
        c = c.child(banner(t, "status-error", t.fail, t.fail_bg, msg, None));
    }
    if let Some(n) = &s.notice {
        let (ink, fill) = if n.ok {
            (t.pass, t.pass_bg)
        } else {
            (t.fail, t.fail_bg)
        };
        let dismiss = text("Dismiss")
            .key("dismiss")
            .role("button")
            .focusable(true)
            .font(LABEL)
            .color(ink)
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut State| s.notice = None);
        c = c.child(banner(
            t,
            "notice",
            ink,
            fill,
            n.text.clone(),
            Some(dismiss),
        ));
    }
    c.child(rule(t))
}

fn agent_row(s: &State, t: &Theme, a: &Agent, overlapping: bool) -> El {
    let picked = s.picked.contains(&a.name);
    let readable = a.error.is_none();
    let name = a.name.clone();
    let check = el()
        .size(16.0, 16.0)
        .radius(4.0)
        .border(1.5, if picked { t.ink } else { t.rule })
        .fill(if picked { t.ink } else { t.card })
        .center()
        .child(if picked {
            text("✓").font(TextStyleExt::tick()).color(t.paper)
        } else {
            el()
        });
    let mut top = row()
        .gap(10.0)
        .center_y()
        .child(check)
        .child(
            text(a.name.clone())
                .font(HEADING)
                .truncate_middle()
                .min_w(0.0)
                .shrink()
                .color(if readable { t.ink } else { t.muted }),
        )
        .child(spacer());
    if overlapping {
        top = top.child(chip("overlap", t.gold_ink, t.gold_bg));
    }
    top = top.child(
        text(model::files(a.changes.len()))
            .font(SMALL)
            .color(t.muted),
    );
    let folder = s.client.path().join(&a.name).to_string_lossy().into_owned();
    let copy_folder = button(
        t,
        &format!("copy-{}", a.name),
        "Copy path",
        Btn::Quiet,
        true,
    )
    .help(folder.clone())
    .on_press(move |s: &mut State, tx: &mut Tx| {
        tx.copy(folder.clone());
        s.notice = Some(Notice {
            ok: true,
            text: format!("Copied {folder}"),
        });
    });
    top = top.child(copy_folder);
    let mut card = col()
        .key(format!("agent-{}", a.name))
        .role("checkbox")
        .label(format!("{} with {}", a.name, model::files(a.changes.len())))
        .checked(picked)
        .focusable(readable)
        .disabled(!readable)
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(6.0)
        .radius(10.0)
        .fill(if picked { t.paper_2 } else { t.card })
        .border(1.0, if picked { t.ink_2 } else { t.rule })
        .child(top);
    if readable {
        card = card
            .hover_fill(t.paper_2)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State| s.toggle_agent(&name));
    }
    if let Some(e) = &a.error {
        card = card.child(
            text(format!("Unreadable: {e}"))
                .font(SMALL)
                .color(t.fail)
                .wrap(),
        );
    } else if a.changes.is_empty() {
        card = card.child(text("No edits yet").font(SMALL).color(t.muted));
    } else {
        let shown = 4;
        for ch in a.changes.iter().take(shown) {
            card = card.child(change_row(t, ch));
        }
        if a.changes.len() > shown {
            card = card.child(
                text(format!("+ {} more", a.changes.len() - shown))
                    .font(SMALL)
                    .color(t.muted),
            );
        }
    }
    card
}

/// A tiny bold style for the checkbox tick.
struct TextStyleExt;
impl TextStyleExt {
    fn tick() -> rune::TextStyle {
        rune::TextStyle::new(11.0, 800.0)
    }
}

fn agents_section(s: &State, t: &Theme, st: &Status) -> El {
    let mut c = col().key("agents").w_full().gap(8.0).child(
        row()
            .center_y()
            .child(eyebrow(t, "Agents"))
            .child(spacer())
            .child(
                text(format!("{} selected", s.picked.len()))
                    .font(SMALL)
                    .color(t.muted),
            ),
    );
    if st.agents.is_empty() {
        c = c.child(
            text("This session has no agents.")
                .font(BODY)
                .color(t.muted),
        );
    }
    for a in &st.agents {
        c = c.child(agent_row(s, t, a, s.overlapping.contains(&a.name)));
    }
    if !st.overlaps.is_empty() {
        let mut warn = col()
            .key("overlaps")
            .role("note")
            .w_full()
            .px(12.0)
            .py(10.0)
            .gap(4.0)
            .radius(10.0)
            .fill(t.gold_bg)
            .child(
                text("Edited by more than one agent")
                    .font(LABEL)
                    .color(t.gold_ink),
            );
        const MAX_OVERLAPS: usize = 8;
        for o in st.overlaps.iter().take(MAX_OVERLAPS) {
            warn = warn.child(
                row()
                    .gap(8.0)
                    .min_w(0.0)
                    .child(
                        text(o.path.clone())
                            .font(mono(11.5))
                            .color(t.ink)
                            .truncate_middle()
                            .shrink(),
                    )
                    .child(spacer())
                    .child(text(o.agents.join(" · ")).font(SMALL).color(t.gold_ink)),
            );
        }
        if st.overlaps.len() > MAX_OVERLAPS {
            let more = st.overlaps.len() - MAX_OVERLAPS;
            warn = warn.child(
                button(
                    t,
                    "copy-overlaps",
                    &format!("+{more} more · Copy all paths"),
                    Btn::Quiet,
                    true,
                )
                .on_press(|s: &mut State, tx: &mut Tx| {
                    if let Some(st) = &s.status {
                        tx.copy(
                            st.overlaps
                                .iter()
                                .map(|o| o.path.as_str())
                                .collect::<Vec<_>>()
                                .join("\n"),
                        );
                    }
                }),
            );
        }
        c = c.child(warn);
    }
    c
}

fn entry(t: &Theme, field: &rune::TextEdit, label: &'static str) -> El {
    text_input(field, BODY)
        .key(label)
        .label(label)
        .single_line()
        .placeholder(label, t.muted)
        .color(t.ink)
        .caret(t.blue, t.blue_bg)
        .px(10.0)
        .py(7.0)
        .w_full()
        .radius(7.0)
        .fill(t.card)
        .border(1.0, t.rule)
}

fn advance_section(s: &State, t: &Theme) -> El {
    col().gap(8.0).w_full().child(eyebrow(t,"Continue on the new commit"))
    .child(text("Pause all agents. Carry their drafts to a new folder beside this session. List reviews you committed so Litze can keep later edits.").font(SMALL).color(t.ink_2).wrap())
    .child(entry(t,&s.next,"New session name").on_edit(|s:&mut State|&mut s.next))
    .child(entry(t,&s.after,"Committed reviews, separated by spaces").on_edit(|s:&mut State|&mut s.after))
    .child(button(t,"advance","Create next session",Btn::Primary,!s.blocked() && !s.next.text.trim().is_empty()).on_press(|s:&mut State|s.advance()))
}

fn freeze_section(s: &State, t: &Theme) -> El {
    let blocked = model::freeze_block(s.status.as_ref(), &s.picked, &s.name.text, s.blocked());
    let field = text_input(&s.name, BODY)
        .key("review-name")
        .label("Review name")
        .single_line()
        .placeholder("Review name, such as first", t.muted)
        .color(t.ink)
        .caret(t.blue, t.blue_bg)
        .px(10.0)
        .py(7.0)
        .grow(1.0)
        .min_w(0.0)
        .radius(7.0)
        .fill(t.card)
        .border(1.0, t.rule)
        .on_edit(|s: &mut State| &mut s.name)
        .on_submit(|s: &mut State, _: &mut Tx| s.freeze());
    let label = match s.picked.len() {
        0 => "Freeze".to_owned(),
        1 => "Freeze 1 agent".to_owned(),
        n => format!("Freeze {n} agents"),
    };
    let go = button(t, "freeze", &label, Btn::Primary, blocked.is_none())
        .on_press(|s: &mut State| s.freeze());
    let mut c = col()
        .key("freeze-form")
        .w_full()
        .gap(8.0)
        .child(eyebrow(t, "Freeze a review"))
        .child(
            text("Pause selected agents until the review appears. Then they can keep editing.")
                .font(SMALL)
                .color(t.ink_2)
                .wrap(),
        )
        .child(row().w_full().gap(8.0).center_y().child(field).child(go));
    c = c.child(
        button(
            t,
            "borrow",
            if s.borrowing {
                "Cancel import"
            } else {
                "+ File from another repo"
            },
            Btn::Quiet,
            !s.blocked(),
        )
        .on_press(|s: &mut State| s.borrowing = !s.borrowing),
    );
    if s.borrowing {
        for (i, label) in [
            "Repository path, e.g. ../design-system",
            "Source at HEAD, e.g. icons/search.svg",
            "New path, e.g. assets/search.svg",
        ]
        .into_iter()
        .enumerate()
        {
            c = c.child(entry(t, &s.from[i], label).on_edit(move |s: &mut State| &mut s.from[i]));
        }
    }
    if let Some(why) = blocked {
        c = c.child(text(why).key("freeze-why").font(SMALL).color(t.muted));
    }
    c
}

fn review_row(s: &State, t: &Theme, r: &Review) -> El {
    let on = s.selected.as_deref() == Some(r.name.as_str());
    let name = r.name.clone();
    let mut meta = row()
        .gap(6.0)
        .flex_wrap()
        .child(text(r.agents.join(" + ")).font(SMALL).color(t.ink_2));
    if !r.changed_since.is_empty() {
        meta = meta.child(chip(
            format!("{} changed since", r.changed_since.join(", ")),
            t.gold_ink,
            t.gold_bg,
        ));
    }
    if r.error.is_some() {
        meta = meta.child(chip("unreadable", t.fail, t.fail_bg));
    }
    let bar = el()
        .w(3.0)
        .h_full()
        .radius(2.0)
        .fill(if on { t.blue } else { Color::TRANSPARENT });
    row()
        .key(format!("review-{}", r.name))
        .role("button")
        .label(format!("Review {}", r.name))
        .checked(on)
        .focusable(true)
        .w_full()
        .gap(10.0)
        .py(8.0)
        .pr(10.0)
        .radius(8.0)
        .fill(if on { t.blue_bg } else { Color::TRANSPARENT })
        .hover_fill(if on { t.blue_bg } else { t.paper_2 })
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State| s.select(&name))
        .child(bar)
        .child(
            col()
                .gap(4.0)
                .grow(1.0)
                .min_w(0.0)
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(text(r.name.clone()).font(HEADING).color(t.ink))
                        .child(spacer())
                        .child(
                            text(model::files(r.changes.len()))
                                .font(SMALL)
                                .color(t.muted),
                        ),
                )
                .child(meta),
        )
}

fn reviews_section(s: &State, t: &Theme, st: &Status) -> El {
    let mut c = col()
        .key("reviews")
        .role("list")
        .label("Reviews")
        .w_full()
        .gap(4.0)
        .child(
            row()
                .center_y()
                .child(eyebrow(t, "Reviews"))
                .child(spacer())
                .child(text("Alt+↑/↓").font(SMALL).color(t.muted)),
        );
    if st.reviews.is_empty() {
        c = c.child(
            text("No reviews yet. Select agents and freeze one.")
                .font(BODY)
                .color(t.muted)
                .wrap(),
        );
    }
    for r in st.reviews.iter().rev() {
        c = c.child(review_row(s, t, r));
    }
    c
}

fn sidebar(s: &State, t: &Theme) -> El {
    let mut c = col()
        .key("sidebar-content")
        .w_full()
        .padding(20.0)
        .gap(22.0);
    match &s.status {
        Some(st) => {
            if !st.pending && st.head.as_ref().is_some_and(|v| v != &st.commit) {
                c = c.child(advance_section(s, t)).child(rule(t));
            }
            c = c
                .child(agents_section(s, t, st))
                .child(rule(t))
                .child(freeze_section(s, t))
                .child(rule(t))
                .child(reviews_section(s, t, st));
        }
        None if s.status_error.is_some() => {
            c = c.child(
                text("No session data. Check the path and the litze CLI, then refresh.")
                    .font(BODY)
                    .color(t.ink_2)
                    .wrap(),
            );
        }
        None => c = c.child(text("Reading the session…").font(BODY).color(t.muted)),
    }
    c
}

fn write_bar(s: &State, t: &Theme, st: &Status, r: &Review) -> El {
    let write = if st.pending {
        Write::Recover
    } else {
        Write::Apply
    };
    if let Some(c) = s.confirm.as_ref().filter(|c| c.review == r.name) {
        let what = match c.write {
            Write::Apply => format!(
                "Write {} from {} into {} as unstaged changes? Litze checks that the review and your checkout still match before writing.",
                model::files(r.changes.len()),
                r.name,
                st.repo
            ),
            Write::Recover => format!(
                "Finish the interrupted apply of {} in {}? Litze verifies the recorded state first.",
                r.name, st.repo
            ),
        };
        return col()
            .key("confirm")
            .role("alertdialog")
            .label(format!("Confirm {}", c.write.verb().to_lowercase()))
            .w_full()
            .padding(14.0)
            .gap(10.0)
            .radius(10.0)
            .fill(t.fail_bg)
            .border(1.0, t.red_ink)
            .child(text(what).font(BODY).color(t.ink).wrap())
            .child(
                text(format!("Review identity {}", model::short(&c.identity)))
                    .font(mono(11.0))
                    .color(t.ink_2),
            )
            .child(
                row()
                    .gap(8.0)
                    .child(spacer())
                    .child(
                        button(t, "confirm-cancel", "Cancel (Esc)", Btn::Quiet, true).on_press(
                            |s: &mut State| {
                                s.cancel();
                            },
                        ),
                    )
                    .child(
                        button(
                            t,
                            "confirm-go",
                            &format!("Confirm {}", c.write.verb().to_lowercase()),
                            Btn::Danger,
                            s.busy.is_none(),
                        )
                        .on_press(|s: &mut State| s.confirm()),
                    ),
            );
    }
    let blocked = model::write_block(Some(st), Some(r), write, s.seen(), s.blocked());
    let label = match write {
        Write::Apply => "Apply to working tree…",
        Write::Recover => "Recover interrupted apply…",
    };
    let go = button(
        t,
        "arm",
        label,
        if write == Write::Recover {
            Btn::Danger
        } else {
            Btn::Primary
        },
        blocked.is_none(),
    )
    .on_press(move |s: &mut State| s.arm(write));
    let note = blocked.unwrap_or_else(|| match write {
        Write::Apply => "Asks again before writing. Nothing is staged or committed.".into(),
        Write::Recover => "Asks again before writing.".into(),
    });
    row()
        .key("write-bar")
        .w_full()
        .gap(12.0)
        .center_y()
        .child(go)
        .child(
            text(note)
                .font(SMALL)
                .color(t.muted)
                .wrap()
                .grow(1.0)
                .min_w(0.0),
        )
}

fn diff_header(s: &State, t: &Theme) -> El {
    let mut h = row()
        .w_full()
        .gap(10.0)
        .center_y()
        .child(eyebrow(t, "Frozen diff"));
    if let DiffView::Ready { patch, .. } = &s.diff {
        h = h
            .child(
                text(format!("+{}", patch.added))
                    .font(mono(12.0))
                    .color(t.pass),
            )
            .child(
                text(format!("−{}", patch.removed))
                    .font(mono(12.0))
                    .color(t.fail),
            )
            .child(text(model::files(patch.files)).font(SMALL).color(t.muted))
            .child(spacer())
            .child(
                button(t, "copy-patch", "Copy patch", Btn::Quiet, true).on_press(
                    move |s: &mut State, tx: &mut Tx| {
                        let DiffView::Ready { raw, .. } = &s.diff else {
                            return;
                        };
                        tx.copy(raw.clone());
                        s.notice = Some(Notice {
                            ok: true,
                            text: "Copied the patch".into(),
                        });
                    },
                ),
            );
    }
    h
}

fn line_number(t: &Theme, n: Option<u32>) -> El {
    row().w(46.0).pr(8.0).justify_end().child(
        text(n.map(|n| n.to_string()).unwrap_or_default())
            .font(mono(11.0))
            .color(t.muted),
    )
}

fn diff_line(t: &Theme, line: &Line) -> El {
    let (ink, fill) = match line.kind {
        Kind::File => (t.ink, t.paper_2),
        Kind::Meta => (t.muted, Color::TRANSPARENT),
        Kind::Hunk => (t.blue, t.hunk_bg),
        Kind::Added => (t.pass, t.add_bg),
        Kind::Removed => (t.red_ink, t.del_bg),
        Kind::Context => (t.ink_2, Color::TRANSPARENT),
        Kind::Note => (t.muted, Color::TRANSPARENT),
    };
    let content = if line.kind == Kind::File {
        let path = line
            .text
            .rsplit(" b/")
            .next()
            .unwrap_or(&line.text)
            .to_owned();
        text(path)
            .font(rune::TextStyle::new(12.0, 650.0).mono())
            .color(ink)
    } else {
        let mark = match line.kind {
            Kind::Added => t.add_mark,
            _ => t.del_mark,
        };
        // Changed characters get a stronger fill and full-contrast ink on top of the line colour.
        let spans: Vec<rune::Span> = line
            .marks
            .iter()
            .map(|m| rune::Span::new(m.start, m.end).bg(mark, 0.0).color(t.ink))
            .collect();
        let body = text(line.text.clone()).font(mono(12.0)).color(ink);
        if spans.is_empty() {
            body
        } else {
            body.spans(spans)
        }
    };
    row()
        .h(ROW_H)
        .w_full()
        .center_y()
        .fill(fill)
        .child(line_number(t, line.old))
        .child(line_number(t, line.new))
        .child(content.truncate().grow(1.0).min_w(0.0))
}

fn diff_body(s: &State, t: &Theme) -> El {
    let frame = col()
        .key("diff-frame")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .radius(10.0)
        .fill(t.card)
        .border(1.0, t.rule)
        .clip_rounded(10.0);
    let message = |m: String, c: Color| {
        frame
            .clone()
            .center()
            .padding(24.0)
            .child(text(m).font(BODY).color(c).wrap())
    };
    match &s.diff {
        DiffView::None => message(
            "Select a readable review to see its frozen changes.".into(),
            t.muted,
        ),
        DiffView::Loading { review } => message(format!("Loading {review}…"), t.muted),
        DiffView::Failed { review, error } => {
            message(format!("Cannot load {review}: {error}"), t.fail)
        }
        DiffView::Ready { patch, .. } if patch.lines.is_empty() => message(
            "This review has no changes against the base.".into(),
            t.muted,
        ),
        DiffView::Ready {
            patch, identity, ..
        } => frame.child(
            col()
                .key("diff")
                .role("document")
                .label("Frozen diff")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .py(6.0)
                .scroll(ScrollSpec::default())
                .child(
                    col()
                        .key("diff-rows")
                        .w_full()
                        .growth(rune::GrowthSpec::default())
                        .virtual_rows_version(identity.clone())
                        .virtual_rows(
                            patch.lines.len(),
                            ROW_H,
                            |_: &State, i: usize| Cow::Owned(format!("l{i}")),
                            |s: &State, i: usize| {
                                let t = theme::theme();
                                match &s.diff {
                                    DiffView::Ready { patch, .. } => {
                                        patch.lines.get(i).map_or_else(el, |l| diff_line(&t, l))
                                    }
                                    _ => el(),
                                }
                            },
                        ),
                ),
        ),
    }
}

fn detail(s: &State, t: &Theme) -> El {
    let shell = col()
        .key("detail")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .padding(20.0)
        .gap(14.0);
    let (Some(st), Some(r)) = (&s.status, s.review()) else {
        let msg = match &s.status {
            Some(st) if st.reviews.is_empty() => {
                "Pick the agents whose edits you want to try together, name the review and freeze it. You get a separate directory to run and inspect."
            }
            Some(_) => "Select a review.",
            None => "",
        };
        return shell
            .center()
            .child(text(msg).font(BODY).color(t.ink_2).wrap().max_w(460.0));
    };
    let mut chips = row().gap(6.0).flex_wrap();
    for a in &r.agents {
        let moved = r.changed_since.contains(a);
        chips = chips.child(if moved {
            chip(format!("{a} · changed since"), t.gold_ink, t.gold_bg)
        } else {
            chip(a.clone(), t.blue, t.blue_bg)
        });
    }
    if let Some(first) = r.combined.first() {
        let label = if r.combined.len() == 1 && first.len() <= 28 {
            format!("Merged {first}")
        } else {
            format!("Merged {}", model::files(r.combined.len()))
        };
        chips = chips.child(chip(label, t.blue, t.blue_bg).help(format!(
                "Combined text edits from multiple agents in\n{}",
                r.combined
                    .iter()
                    .take(8)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n")
            )));
    }
    if r.borrowed > 0 {
        let mut badge = chip(
            format!("{} borrowed", model::files(r.borrowed)),
            t.ink_2,
            t.paper_2,
        );
        if !r.sources.is_empty() {
            let provenance = r
                .sources
                .iter()
                .map(|b| format!("{} ← {} @ {} / {}", b.dest, b.repo, b.commit, b.source))
                .collect::<Vec<_>>()
                .join("\n");
            badge = badge
                .key("borrowed")
                .role("button")
                .label("Copy source paths and commits")
                .focusable(true)
                .cursor(Cursor::Pointer)
                .help(format!("Click to copy\n{provenance}"))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    tx.copy(provenance.clone());
                    s.notice = Some(Notice {
                        ok: true,
                        text: "Copied source paths and commits.".into(),
                    });
                });
        }
        chips = chips.child(badge);
    }
    let narrow = s.width < NARROW;
    let dir = s
        .client
        .path()
        .join("reviews")
        .join(&r.name)
        .to_string_lossy()
        .into_owned();
    let mut title = col()
        .gap(6.0)
        .min_w(0.0)
        .grow(1.0)
        .child(eyebrow(t, "Review"))
        .child(text(r.name.clone()).font(DISPLAY).color(t.ink))
        .child(
            text(format!("reviews/{}", r.name))
                .help(dir.clone())
                .font(mono(12.0))
                .color(t.ink_2)
                .truncate_middle()
                .selectable(true),
        )
        .child(
            text(format!(
                "Review {}   ·   Content {}",
                model::short(&r.identity),
                model::short(&r.candidate)
            ))
            .font(mono(11.0))
            .color(t.muted)
            .selectable(true),
        );
    if narrow {
        title = title.child(path_actions(t, "candidate", &dir));
    }
    let mut head = row().w_full().gap(12.0).child(title);
    if !narrow {
        head = head.child(path_actions(t, "candidate", &dir));
    }
    let mut c = shell.child(head).child(chips);
    if !r.changed_since.is_empty() {
        c = c.child(
            text(format!(
                "{} kept working after this freeze. This review still holds the version you froze.",
                r.changed_since.join(" and ")
            ))
            .font(SMALL)
            .color(t.gold_ink)
            .wrap(),
        );
    }
    if let Some(e) = &r.error {
        return c.child(
            text(format!("This review cannot be read: {e}"))
                .font(BODY)
                .color(t.fail)
                .wrap(),
        );
    }
    c.child(write_bar(s, t, st, r))
        .child(rule(t))
        .child(diff_header(s, t))
        .child(diff_body(s, t))
}

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let t = theme::theme();
    cx.focus_ring(2.0, 2.0, t.blue);
    let narrow = s.width < NARROW;
    let side = col()
        .key("sidebar")
        .min_h(0.0)
        .fill(t.paper)
        .scroll(ScrollSpec::default())
        .child(sidebar(s, &t));
    let body = if narrow {
        col()
            .key("body")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(side.w_full().h_frac(0.42))
            .child(rule(&t))
            .child(detail(s, &t))
    } else {
        row()
            .key("body")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(side.w(360.0).h_full())
            .child(el().w(1.0).h_full().fill(t.rule))
            .child(detail(s, &t))
    };
    col()
        .key("root")
        .w_full()
        .h_full()
        .fill(t.paper)
        .on_layout(|s: &mut State, r: [f32; 4]| {
            if (s.width - r[2]).abs() > 0.5 {
                s.width = r[2];
            }
        })
        .child(header(s, &t))
        .child(banners(s, &t))
        .child(body)
}
