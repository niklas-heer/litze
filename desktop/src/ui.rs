//! The Litze desktop window: state, background updates and keyboard routing.
//! `view` draws it; `model` decides what is allowed; `worker` talks to the CLI.

pub mod diff;
pub mod model;
#[cfg(test)]
mod session_test;
mod theme;
mod view;
pub mod worker;

use std::collections::BTreeSet;
use std::path::PathBuf;

use rune::{App, AppSpec, Key, KeyEvent, TextEdit, Tx};

use crate::bridge::{Client, Review, Status};
use model::{Confirm, Write};
use worker::{Done, Job, Worker};

/// The diff on screen, bound to the review version it was read from.
pub enum DiffView {
    None,
    Loading {
        review: String,
    },
    Ready {
        review: String,
        identity: String,
        raw: String,
        patch: diff::Patch,
    },
    Failed {
        review: String,
        error: String,
    },
}

pub struct Notice {
    pub ok: bool,
    pub text: String,
}

pub struct State {
    pub client: Client,
    pub status: Option<Status>,
    overlapping: BTreeSet<String>,
    /// The last status read failed; older status, if any, stays visible but stale.
    pub status_error: Option<String>,
    pub selected: Option<String>,
    pub diff: DiffView,
    pub picked: BTreeSet<String>,
    pub name: TextEdit,
    pub borrowing: bool,
    pub from: [TextEdit; 3],
    pub next: TextEdit,
    pub after: TextEdit,

    pub confirm: Option<Confirm>,
    pub busy: Option<Job>,
    queued: Option<Job>,
    pub notice: Option<Notice>,
    pub width: f32,
    /// Headless snapshots run jobs on this thread instead of the worker.
    sync: bool,
    worker: Worker,
}

impl State {
    pub fn new(client: Client) -> Self {
        Self {
            client,
            status: None,
            overlapping: BTreeSet::new(),
            status_error: None,
            selected: None,
            diff: DiffView::None,
            picked: BTreeSet::new(),
            name: TextEdit::new(""),
            borrowing: false,
            from: std::array::from_fn(|_| TextEdit::new("")),
            next: TextEdit::new(""),
            after: TextEdit::new(""),
            confirm: None,
            busy: None,
            queued: None,
            notice: None,
            width: 1280.0,
            sync: false,
            worker: Worker::default(),
        }
    }

    pub fn review(&self) -> Option<&Review> {
        let name = self.selected.as_deref()?;
        self.status
            .as_ref()?
            .reviews
            .iter()
            .find(|r| r.name == name)
    }

    /// The review identity whose diff is fully on screen.
    pub fn seen(&self) -> Option<&str> {
        match &self.diff {
            DiffView::Ready {
                review, identity, ..
            } if Some(review) == self.selected.as_ref() => Some(identity),
            _ => None,
        }
    }

    /// Starts `job` now, or after the running one. A write never queues behind another.
    pub fn submit(&mut self, job: Job) {
        if self.sync {
            self.run_now(job);
        } else if self.busy.is_none() {
            self.worker.start(&self.client, job.clone());
            self.busy = Some(job);
        } else if !job.writes()
            && (job == Job::Refresh || self.queued.as_ref() != Some(&Job::Refresh))
        {
            self.queued = Some(job);
        }
    }

    pub fn refresh(&mut self) {
        self.confirm = None;
        self.submit(Job::Refresh);
    }

    pub fn select(&mut self, name: &str) {
        if self.selected.as_deref() == Some(name) && !matches!(self.diff, DiffView::Failed { .. }) {
            return;
        }
        self.selected = Some(name.to_owned());
        if self.confirm.as_ref().is_some_and(|c| c.review != name) {
            self.confirm = None;
        }
        self.load_diff();
    }

    fn load_diff(&mut self) {
        let Some(review) = self.review() else {
            self.diff = DiffView::None;
            return;
        };
        if review.error.is_some() {
            self.diff = DiffView::None;
            return;
        }
        let job = Job::Diff {
            review: review.name.clone(),
            identity: review.identity.clone(),
        };
        self.diff = DiffView::Loading {
            review: review.name.clone(),
        };
        self.submit(job);
    }

    pub fn toggle_agent(&mut self, name: &str) {
        if !self.picked.remove(name) {
            self.picked.insert(name.to_owned());
        }
    }

    fn initialize(&mut self) {
        if let Some(status) = self.client.initial.take() {
            self.set_status(status);
        } else {
            self.refresh();
        }
    }

    pub fn blocked(&self) -> bool {
        self.busy.is_some() || self.status_error.is_some()
    }

    pub fn advance(&mut self) {
        if self.blocked()
            || self
                .status
                .as_ref()
                .is_none_or(|s| s.pending || s.head.is_none() || s.head.as_ref() == Some(&s.commit))
        {
            return;
        }
        let next = self.next.text.trim();
        if model::check_name(next).is_err() {
            self.notice = Some(Notice {
                ok: false,
                text: "Choose a new sibling folder name, using letters, digits, - or _.".into(),
            });
            return;
        }
        let after = self
            .after
            .text
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        self.confirm = None;
        self.submit(Job::Advance {
            next: next.into(),
            after,
        });
    }

    pub fn freeze(&mut self) {
        let name = self.name.text.trim().to_owned();
        if let Some(why) =
            model::freeze_block(self.status.as_ref(), &self.picked, &name, self.blocked())
        {
            self.notice = Some(Notice {
                ok: false,
                text: why,
            });
            return;
        }
        let borrow = self.borrowing.then(|| {
            self.from
                .each_ref()
                .map(|field| field.text.trim().to_owned())
        });
        if borrow
            .as_ref()
            .is_some_and(|paths| paths.iter().any(String::is_empty))
        {
            self.notice = Some(Notice {
                ok: false,
                text: "Fill in the repository, source and destination, or cancel the import."
                    .into(),
            });
            return;
        }
        self.confirm = None;
        self.submit(Job::Freeze {
            borrow,
            name,
            agents: self.picked.iter().cloned().collect(),
        });
    }

    /// First step: arm a confirmation for the selected review.
    pub fn arm(&mut self, write: Write) {
        let busy = self.blocked();
        if let Some(why) = model::write_block(
            self.status.as_ref(),
            self.review(),
            write,
            self.seen(),
            busy,
        ) {
            self.notice = Some(Notice {
                ok: false,
                text: why,
            });
            return;
        }
        let (Some(status), Some(review)) = (self.status.as_ref(), self.review()) else {
            return;
        };
        self.confirm = Some(Confirm {
            write,
            review: review.name.clone(),
            identity: review.identity.clone(),
            session: status.identity.clone(),
        });
    }

    /// Second step: run the armed write if nothing moved since it was armed.
    pub fn confirm(&mut self) {
        let Some(c) = self.confirm.take() else { return };
        let busy = self.blocked();
        let blocked = model::confirm_still_valid(&c, self.status.as_ref())
            .err()
            .or_else(|| {
                model::write_block(
                    self.status.as_ref(),
                    self.review(),
                    c.write,
                    self.seen(),
                    busy,
                )
            });
        if let Some(why) = blocked {
            self.notice = Some(Notice {
                ok: false,
                text: why,
            });
            return;
        }
        let job = match c.write {
            Write::Apply => Job::Apply {
                review: c.review,
                identity: c.identity,
            },
            Write::Recover => Job::Recover {
                review: c.review,
                identity: c.identity,
            },
        };
        self.submit(job);
    }

    pub fn cancel(&mut self) -> bool {
        self.confirm.take().is_some()
    }

    pub fn step_review(&mut self, forward: bool) {
        let Some(status) = &self.status else { return };
        if let Some(i) = model::step(&status.reviews, self.selected.as_deref(), forward) {
            let name = status.reviews[i].name.clone();
            self.select(&name);
        }
    }

    fn set_status(&mut self, status: Status) {
        self.picked
            .retain(|p| status.agents.iter().any(|a| &a.name == p));
        if status.head.as_ref() != Some(&status.commit) {
            self.confirm = None;
        }
        self.overlapping = model::overlapping_agents(&status)
            .into_iter()
            .map(str::to_owned)
            .collect();
        self.status = Some(status);
        self.status_error = None;
        if let Some(c) = self.confirm.clone()
            && let Err(why) = model::confirm_still_valid(&c, self.status.as_ref())
        {
            self.confirm = None;
            self.notice = Some(Notice {
                ok: false,
                text: why,
            });
        }
        // An interrupted apply points at its review; otherwise keep the selection or
        // show the newest review.
        let target = self
            .status
            .as_ref()
            .filter(|s| s.pending)
            .and_then(|s| s.pending_review.clone());
        if let Some(name) = target.filter(|n| self.selected.as_ref() != Some(n))
            && self
                .status
                .as_ref()
                .is_some_and(|s| s.reviews.iter().any(|r| r.name == name))
        {
            self.selected = Some(name);
            self.confirm = None;
            self.load_diff();
            return;
        }
        let keep = self.review().is_some();
        if !keep {
            self.selected = self
                .status
                .as_ref()
                .and_then(|s| s.reviews.last())
                .map(|r| r.name.clone());
            self.load_diff();
            return;
        }
        // A review that moved underneath its diff gets the new diff.
        let fresh = match (&self.diff, self.review()) {
            (DiffView::Ready { identity, .. }, Some(r)) => *identity == r.identity,
            _ => false,
        };
        if !fresh {
            self.load_diff();
        }
    }

    /// Applies a finished job. Returns whether anything visible changed.
    pub fn finish(&mut self, mut done: Done) {
        self.busy = None;
        match &done.job {
            Job::Advance { .. } => {
                if let Some(client) = done.next {
                    self.client = client;
                    self.picked.clear();
                    self.selected = None;
                    self.diff = DiffView::None;
                    self.name = TextEdit::new("");
                    self.next = TextEdit::new("");
                    self.after = TextEdit::new("");
                    self.borrowing = false;
                    self.queued = None;
                    self.initialize();
                    self.notice = Some(Notice {
                        ok: true,
                        text: format!(
                            "Opened {}. Point agents to their new folders. The old session is intact.",
                            self.client.path().display()
                        ),
                    });
                } else if let Err(e) = &done.result {
                    self.notice = Some(Notice {
                        ok: false,
                        text: e.clone(),
                    });
                }
            }
            Job::Refresh => {
                if let Err(e) = &done.result {
                    self.notice = Some(Notice {
                        ok: false,
                        text: e.clone(),
                    });
                }
            }
            Job::Diff { review, identity } => {
                if self.selected.as_ref() == Some(review) {
                    self.diff = match (done.result.as_mut(), done.patch.take()) {
                        (Ok(raw), Some(patch)) => DiffView::Ready {
                            review: review.clone(),
                            identity: identity.clone(),
                            patch,
                            raw: std::mem::take(raw),
                        },
                        (Ok(_), None) => DiffView::None,
                        (Err(e), _) => DiffView::Failed {
                            review: review.clone(),
                            error: e.clone(),
                        },
                    };
                }
            }
            Job::Freeze { name, .. } => match &done.result {
                Ok(_) => {
                    self.notice = Some(Notice {
                        ok: true,
                        text: format!("Froze {name}. Agents keep working."),
                    });
                    self.name = TextEdit::new("");
                    self.borrowing = false;
                    self.selected = Some(name.clone());
                    self.diff = DiffView::None;
                }
                Err(e) => {
                    self.notice = Some(Notice {
                        ok: false,
                        text: e.clone(),
                    })
                }
            },
            Job::Apply { review, .. } | Job::Recover { review, .. } => {
                let verb = if matches!(done.job, Job::Apply { .. }) {
                    "Applied"
                } else {
                    "Recovered"
                };
                self.notice = Some(match &done.result {
                    Ok(_) => Notice {
                        ok: true,
                        text: format!("{verb} {review} to the working tree. Nothing is staged."),
                    },
                    Err(e) => Notice {
                        ok: false,
                        text: e.clone(),
                    },
                });
            }
        }
        match done.status {
            Some(Ok(status)) => self.set_status(status),
            Some(Err(e)) => {
                self.confirm = None;
                if let DiffView::Loading { review } = &self.diff {
                    self.diff = DiffView::Failed {
                        review: review.clone(),
                        error: e.clone(),
                    };
                }
                self.status_error = Some(e);
            }
            None => {}
        }
        if let Some(next) = self.queued.take() {
            // A successful refresh can already have started the selected diff.
            let wanted = match &next {
                Job::Diff { review, identity } => {
                    matches!(&self.diff, DiffView::Loading { review: loading } if loading == review)
                        && self.busy.as_ref() != Some(&next)
                        && self
                            .review()
                            .is_some_and(|r| &r.name == review && &r.identity == identity)
                }
                _ => true,
            };
            if wanted {
                self.submit(next);
            }
        }
    }

    /// Runs `job` on this thread, for headless snapshots.
    fn run_now(&mut self, job: Job) {
        self.busy = Some(job.clone());
        let done = worker::run(&self.client, &job);
        self.finish(done);
    }
}

fn setup(s: &mut State, waker: rune::Waker) {
    s.worker.set_waker(waker);
    if s.status.is_none() {
        s.initialize();
    }
}

fn poll(s: &mut State, _now: f64, _tx: &mut Tx) -> bool {
    let mut changed = false;
    while let Some(done) = s.worker.take() {
        s.finish(done);
        changed = true;
    }
    changed
}

/// Window-wide shortcuts that work even while a field has focus.
fn on_key_capture(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    match &ev.key {
        Key::Command('r') => s.refresh(),
        Key::Function(5) => s.refresh(),
        Key::Escape if s.confirm.is_some() => {
            s.cancel();
        }
        Key::Up | Key::Down if ev.mods.alt && !tx.text_focused() => {
            s.step_review(matches!(ev.key, Key::Down))
        }
        _ => return false,
    }
    true
}

fn init_unused() -> State {
    unreachable!("state comes from App::init")
}

/// Opens the window, or renders one snapshot of the real session to `snap`.
pub fn run(client: Client, snap: Option<PathBuf>) -> Result<(), String> {
    let mut state = State::new(client);
    let mut args = Vec::new();
    if let Some(path) = &snap {
        // A snapshot shows real data: read status and the selected diff before rendering.
        state.sync = true;
        state.initialize();
        state.sync = false;
        args = vec![
            "--snap".into(),
            path.to_string_lossy().into_owned(),
            "--size".into(),
            "1280x820".into(),
        ];
        if let Ok(size) = std::env::var("LITZE_SNAP_SIZE") {
            if let Some(w) = size.split('x').next().and_then(|w| w.parse().ok()) {
                state.width = w;
            }
            args[3] = size;
        }
    }
    let spec = AppSpec {
        setup: Some(setup),
        poll: Some(poll),
        min_size: Some((420.0, 360.0)),
        ..AppSpec::new("Litze", (1280.0, 820.0), init_unused, view::view)
    };
    App::new(spec)
        .init(move || state)
        .on_key_capture(on_key_capture)
        .args(args)
        .try_run()
}
