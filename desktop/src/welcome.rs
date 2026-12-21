//! The window Litze shows when it starts without a session: start a new session from a Git
//! project or open an existing one, without a terminal. Each success opens the session in its
//! own `litze-desktop` process and leaves this window open for the next one.
//!
//! `form` holds the decisions, `view` draws them and `recent` remembers opened sessions. All
//! session work goes through `bridge::prepare`; this window only looks at whether paths exist.

mod form;
mod recent;
mod view;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use rune::{App, AppSpec, Key, KeyEvent, Latest, TextEdit, Tx};

use form::{Field, Hint, Mode, Problem, Request, Seen};

pub(crate) fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

pub struct Notice {
    pub ok: bool,
    pub text: String,
}

/// A finished create or open, reported back from its thread.
struct Outcome {
    request: Request,
    /// The prepared session, or why the CLI refused it.
    prepared: Result<PathBuf, String>,
    /// Whether the session window started.
    launched: Result<(), String>,
}

/// Disk hints arrive off the UI thread; each field asks again as its text changes.
struct Probe {
    latest: Latest<(PathBuf, Seen)>,
    hint: Option<Hint>,
}

impl Probe {
    fn new() -> Self {
        Self {
            latest: Latest::default().debounce(Duration::from_millis(140)),
            hint: None,
        }
    }
}

pub struct Welcome {
    pub mode: Mode,
    pub repo: TextEdit,
    pub session: TextEdit,
    pub agents: TextEdit,
    pub open: TextEdit,
    /// The session field follows the project until someone types their own folder.
    session_auto: bool,
    repo_probe: Probe,
    session_probe: Probe,
    open_probe: Probe,
    pub problem: Option<Problem>,
    pub notice: Option<Notice>,
    /// The request running now. Every action waits for it.
    pub busy: Option<Request>,
    pub recent: Vec<PathBuf>,
    writer: Option<recent::Writer>,
    pub home: Option<PathBuf>,
    /// False for snapshots: no probes, no saved state.
    live: bool,
    tx: Sender<Outcome>,
    rx: Receiver<Outcome>,
    waker: Option<rune::Waker>,
}

impl Welcome {
    fn new(live: bool) -> Self {
        let (tx, rx) = channel();
        let recent_file = if live { recent::location() } else { None };
        Self {
            mode: Mode::Create,
            repo: TextEdit::new(""),
            session: TextEdit::new(""),
            agents: TextEdit::new(form::SUGGESTED_AGENTS),
            open: TextEdit::new(""),
            session_auto: true,
            repo_probe: Probe::new(),
            session_probe: Probe::new(),
            open_probe: Probe::new(),
            problem: None,
            notice: None,
            busy: None,
            recent: recent_file.as_deref().map(recent::load).unwrap_or_default(),
            writer: recent_file.and_then(recent::Writer::start),
            home: home(),
            live,
            tx,
            rx,
            waker: None,
        }
    }

    pub fn hint(&self, field: Field) -> Option<&Hint> {
        match field {
            Field::Repo => self.repo_probe.hint.as_ref(),
            Field::Session => self.session_probe.hint.as_ref(),
            Field::Open => self.open_probe.hint.as_ref(),
            Field::Agents => None,
        }
    }

    pub fn agent_names(&self) -> Vec<String> {
        form::split_agents(&self.agents.text)
    }

    pub fn set_mode(&mut self, mode: Mode, tx: &mut Tx) {
        if self.mode != mode {
            self.mode = mode;
            self.problem = None;
        }
        tx.focus(
            if mode == Mode::Create {
                Field::Repo.key()
            } else {
                Field::Open.key()
            },
            false,
        );
    }

    fn clear_problem(&mut self, field: Field) {
        if self.problem.as_ref().is_some_and(|p| p.field == field) {
            self.problem = None;
        }
    }

    pub fn repo_changed(&mut self) {
        self.clear_problem(Field::Repo);
        let parsed = form::parse_path(&self.repo.text, self.home.as_deref());
        if self.session_auto {
            let proposal = match &parsed {
                Some(Ok(repo)) => {
                    form::propose_session(repo).map(|p| form::tilde(&p, self.home.as_deref()))
                }
                _ => None,
            };
            self.session = TextEdit::new(proposal.unwrap_or_default());
            self.clear_problem(Field::Session);
            self.probe(Field::Session);
        }
        self.probe(Field::Repo);
    }

    pub fn session_changed(&mut self) {
        self.clear_problem(Field::Session);
        // Typing your own folder stops the proposal; emptying the field brings it back.
        self.session_auto = self.session.text.trim().is_empty();
        self.probe(Field::Session);
    }

    pub fn agents_changed(&mut self) {
        self.clear_problem(Field::Agents);
    }

    pub fn open_changed(&mut self) {
        self.clear_problem(Field::Open);
        self.probe(Field::Open);
    }

    /// Asks what the disk shows at the field's path, off the UI thread.
    fn probe(&mut self, field: Field) {
        let (raw, probe) = match field {
            Field::Repo => (&self.repo.text, &mut self.repo_probe),
            Field::Session => (&self.session.text, &mut self.session_probe),
            Field::Open => (&self.open.text, &mut self.open_probe),
            Field::Agents => return,
        };
        probe.hint = None;
        match form::parse_path(raw, self.home.as_deref()) {
            Some(Ok(path)) if self.live => {
                if field == Field::Session
                    && let Some(message) = form::session_problem(&path)
                {
                    probe.latest.cancel();
                    probe.hint = Some(Hint::Bad(message));
                    return;
                }
                probe.latest.request(path, |path| {
                    let seen = Seen::look(&path);
                    (path, seen)
                });
            }
            _ => probe.latest.cancel(),
        }
    }

    /// Applies answers that arrived. Returns whether anything visible changed.
    fn take_answers(&mut self) -> bool {
        let mut changed = false;
        if let Some((_, seen)) = self.repo_probe.latest.take() {
            self.repo_probe.hint = Some(form::repo_hint(seen));
            changed = true;
        }
        if let Some((_, seen)) = self.session_probe.latest.take() {
            self.session_probe.hint = Some(form::new_session_hint(seen));
            changed = true;
        }
        if let Some((_, seen)) = self.open_probe.latest.take() {
            self.open_probe.hint = Some(form::open_session_hint(seen));
            changed = true;
        }
        while let Ok(outcome) = self.rx.try_recv() {
            self.finish(outcome);
            changed = true;
        }
        changed
    }

    /// Checks the visible form and starts it. Returns the field to focus on a problem.
    pub fn submit(&mut self) -> Option<Field> {
        if self.busy.is_some() {
            return None;
        }
        let home = self.home.as_deref();
        let checked = match self.mode {
            Mode::Create => {
                form::check_create(&self.repo.text, &self.session.text, &self.agents.text, home)
            }
            Mode::Open => form::check_open(&self.open.text, home),
        };
        match checked {
            Ok(request) => {
                self.start(request);
                None
            }
            Err(problem) => {
                let field = problem.field;
                self.problem = Some(problem);
                Some(field)
            }
        }
    }

    pub fn open_recent(&mut self, path: &Path) {
        if self.busy.is_some() {
            return;
        }
        self.mode = Mode::Open;
        self.open = TextEdit::new(path.display().to_string());
        self.open_changed();
        self.start(Request::Open {
            session: path.to_path_buf(),
        });
    }

    pub fn forget(&mut self, path: &Path) {
        self.recent = recent::forget(&self.recent, path);
        if let Some(writer) = &self.writer {
            writer.update(&self.recent);
        }
    }

    fn start(&mut self, request: Request) {
        self.problem = None;
        self.notice = None;
        self.busy = Some(request.clone());
        if !self.live {
            return;
        }
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        let failed = request.clone();
        let spawned = std::thread::Builder::new()
            .name("litze-welcome".into())
            .spawn(move || {
                let _ = tx.send(perform(request));
                if let Some(w) = waker {
                    w();
                }
            });
        if let Err(e) = spawned {
            self.finish(Outcome {
                request: failed,
                prepared: Err(format!("Cannot start the work: {e}")),
                launched: Ok(()),
            });
        }
    }

    fn finish(&mut self, outcome: Outcome) {
        self.busy = None;
        let session = match outcome.prepared {
            Ok(session) => session,
            Err(e) => {
                let field = match outcome.request {
                    Request::Create { .. } => Field::Session,
                    Request::Open { .. } => Field::Open,
                };
                self.notice = Some(Notice { ok: false, text: e });
                // A refused create usually concerns the session folder; re-check it.
                self.probe(field);
                return;
            }
        };
        // The session exists now, even when its window did not start.
        self.recent = recent::remember(&self.recent, &session);
        if let Some(writer) = &self.writer {
            writer.update(&self.recent);
        }
        let name = form::tilde(&session, self.home.as_deref());
        let created = matches!(outcome.request, Request::Create { .. });
        self.notice = Some(match outcome.launched {
            Ok(()) if created => Notice {
                ok: true,
                text: format!("Started {name}. It opens in its own window."),
            },
            Ok(()) => Notice {
                ok: true,
                text: format!("Opening {name} in its own window."),
            },
            Err(e) => Notice {
                ok: false,
                text: format!("{name} is ready, but its window did not start: {e}"),
            },
        });
        if created {
            // The folder exists now; show that instead of the earlier "free".
            self.probe(Field::Session);
        }
    }
}

/// Prepares the session through the CLI, then opens it in a new process.
fn perform(request: Request) -> Outcome {
    let prepared = match &request {
        Request::Create {
            repo,
            session,
            agents,
        } => crate::bridge::prepare(Some(repo), session, agents),
        Request::Open { session } => crate::bridge::prepare(None, session, &[]),
    };
    let launched = match &prepared {
        Ok(session) => launch(session),
        Err(_) => Ok(()),
    };
    Outcome {
        request,
        prepared,
        launched,
    }
}

/// Starts this program again with the session as its only argument. No shell is involved, so
/// spaces and quotes in the path reach it unchanged.
fn launch(session: &Path) -> Result<(), String> {
    if !session.is_absolute() {
        return Err("the session path is not absolute".into());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut child = Command::new(exe)
        .arg(session)
        .stdin(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    // Reap the child when it exits so it never lingers as a zombie while this window stays.
    let _ = std::thread::Builder::new()
        .name("litze-child".into())
        .spawn(move || child.wait());
    Ok(())
}

fn setup(s: &mut Welcome, waker: rune::Waker) {
    for probe in [&s.repo_probe, &s.session_probe, &s.open_probe] {
        probe.latest.set_waker(waker.clone());
    }
    s.waker = Some(waker);
}

fn poll(s: &mut Welcome, _now: f64, _tx: &mut Tx) -> bool {
    s.take_answers()
}

fn on_key_capture(s: &mut Welcome, ev: &KeyEvent, tx: &mut Tx) -> bool {
    match &ev.key {
        Key::Command('n') => s.set_mode(Mode::Create, tx),
        Key::Command('o') => s.set_mode(Mode::Open, tx),
        _ => return false,
    }
    true
}

/// Runs a submit from a field or button and moves focus to any problem.
pub fn submit(s: &mut Welcome, tx: &mut Tx) {
    if let Some(field) = s.submit() {
        tx.focus(field.key(), true);
    }
}

fn init_unused() -> Welcome {
    unreachable!("state comes from App::init")
}

fn spec() -> AppSpec<Welcome> {
    AppSpec {
        setup: Some(setup),
        poll: Some(poll),
        min_size: Some((460.0, 560.0)),
        ..AppSpec::new("Litze", (760.0, 780.0), init_unused, view::view)
    }
}

/// Opens the welcome window.
pub fn run() -> Result<(), String> {
    let state = Welcome::new(true);
    App::new(spec())
        .init(move || state)
        .on_key_capture(on_key_capture)
        .try_run()
}

/// The example a snapshot shows. `LITZE_WELCOME_SCENE` picks `create` (default), `error`,
/// `busy` or `open`. Nothing is read from or written to the disk.
fn example(scene: &str) -> Welcome {
    let mut s = Welcome::new(false);
    s.home = Some(PathBuf::from("/home/ada"));
    s.repo = TextEdit::new("~/code/shop");
    s.session = TextEdit::new("~/code/shop-litze");
    s.repo_probe.hint = Some(form::repo_hint(Seen {
        exists: true,
        is_dir: true,
        has_git: true,
        parent_is_dir: true,
    }));
    s.session_probe.hint = Some(form::new_session_hint(Seen {
        parent_is_dir: true,
        ..Seen::default()
    }));
    s.recent = [
        "/home/ada/code/shop-litze-2",
        "/home/ada/work/billing service-litze",
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect();
    match scene {
        "error" => {
            s.agents = TextEdit::new("api ui api");
            s.submit();
        }
        "busy" => {
            s.submit();
        }
        "open" => {
            s.mode = Mode::Open;
            s.open = TextEdit::new("~/code/shop-litze-2");
            s.open_probe.hint = Some(form::open_session_hint(Seen {
                exists: true,
                is_dir: true,
                ..Seen::default()
            }));
            s.notice = Some(Notice {
                ok: true,
                text: "Opening ~/code/shop-litze in its own window.".into(),
            });
        }
        _ => {}
    }
    s
}

/// Renders the welcome window headless to a PNG at `path`.
pub fn snapshot(path: &Path) -> Result<(), String> {
    let scene = std::env::var("LITZE_WELCOME_SCENE").unwrap_or_default();
    let state = example(&scene);
    let size = std::env::var("LITZE_SNAP_SIZE").unwrap_or_else(|_| "760x780".into());
    let args = vec![
        "--snap".into(),
        path.to_string_lossy().into_owned(),
        "--size".into(),
        size,
    ];
    App::new(spec()).init(move || state).args(args).try_run()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn welcome() -> Welcome {
        let mut s = Welcome::new(false);
        s.home = Some(PathBuf::from("/home/ada"));
        s
    }

    #[test]
    fn session_follows_the_project_until_edited() {
        let mut s = welcome();
        s.repo = TextEdit::new("/srv/my shop");
        s.repo_changed();
        assert_eq!(s.session.text, "/srv/my-shop-litze");
        s.repo = TextEdit::new("~/shop");
        s.repo_changed();
        assert_eq!(s.session.text, "~/shop-litze");
        s.session = TextEdit::new("/tmp/mine");
        s.session_changed();
        s.repo = TextEdit::new("/srv/other");
        s.repo_changed();
        assert_eq!(s.session.text, "/tmp/mine");
        s.session = TextEdit::new("");
        s.session_changed();
        s.repo_changed();
        assert_eq!(s.session.text, "/srv/other-litze");
    }

    #[test]
    fn a_problem_names_its_field_and_clears_on_edit() {
        let mut s = welcome();
        s.repo = TextEdit::new("/srv/shop");
        s.repo_changed();
        s.agents = TextEdit::new("api api");
        assert_eq!(s.submit(), Some(Field::Agents));
        assert!(s.busy.is_none());
        s.repo_changed();
        assert!(
            s.problem.is_some(),
            "editing another field keeps the message"
        );
        s.agents_changed();
        assert!(s.problem.is_none());
    }

    #[test]
    fn one_request_at_a_time() {
        let mut s = welcome();
        s.repo = TextEdit::new("/srv/shop");
        s.repo_changed();
        assert_eq!(s.submit(), None);
        assert!(matches!(s.busy, Some(Request::Create { .. })));
        s.mode = Mode::Open;
        s.open = TextEdit::new("/srv/other");
        assert_eq!(s.submit(), None);
        assert!(
            matches!(s.busy, Some(Request::Create { .. })),
            "a second submit waits"
        );
        s.open_recent(Path::new("/srv/x"));
        assert!(matches!(s.busy, Some(Request::Create { .. })));
    }

    #[test]
    fn success_is_remembered_and_failure_reported() {
        let mut s = welcome();
        let request = Request::Open {
            session: "/srv/s".into(),
        };
        s.busy = Some(request.clone());
        s.finish(Outcome {
            request: request.clone(),
            prepared: Err("not a session".into()),
            launched: Ok(()),
        });
        assert!(s.busy.is_none());
        assert!(
            s.notice
                .as_ref()
                .is_some_and(|n| !n.ok && n.text == "not a session")
        );
        assert!(s.recent.is_empty());

        s.finish(Outcome {
            request: request.clone(),
            prepared: Ok("/srv/s".into()),
            launched: Ok(()),
        });
        assert!(s.notice.as_ref().is_some_and(|n| n.ok));
        assert_eq!(s.recent, [PathBuf::from("/srv/s")]);

        s.finish(Outcome {
            request,
            prepared: Ok("/srv/t".into()),
            launched: Err("no exe".into()),
        });
        assert!(
            s.notice
                .as_ref()
                .is_some_and(|n| !n.ok && n.text.contains("no exe"))
        );
        assert_eq!(s.recent[0], PathBuf::from("/srv/t"));
        s.forget(Path::new("/srv/t"));
        assert_eq!(s.recent, [PathBuf::from("/srv/s")]);
    }

    #[test]
    fn recent_sessions_open_directly() {
        let mut s = welcome();
        s.open_recent(Path::new("/srv/a b"));
        assert_eq!(s.mode, Mode::Open);
        assert_eq!(s.open.text, "/srv/a b");
        assert_eq!(
            s.busy,
            Some(Request::Open {
                session: "/srv/a b".into()
            })
        );
    }

    #[test]
    fn launch_refuses_relative_paths() {
        assert!(launch(Path::new("relative")).is_err());
    }
}
