//! Three agents build project search; only the reviewed work comes back.
//!
//! Run with:
//!
//! ```text
//! cargo build --locked --bin litze
//! cargo run --locked --example agents
//! ```
//!
//! The example drives the real `litze` binary from the same target profile,
//! or the path in `LITZE_BIN`. It needs `git` and `rustc` on `PATH` and works
//! only inside a private temporary directory: two throwaway Git repositories
//! (an app and a design system) with a dummy identity, no signing, no hooks
//! and no global or system Git configuration.
//!
//! The story: agents `api`, `ui` and `shortcuts` each edit their own copy of
//! the app. `api` and `ui` also change different values on the same line of
//! `src/main.rs`: `api` sets the result limit and `ui` turns on the icon. The `first` review takes `api` and `ui` plus the design system's
//! search icon, builds and runs the result, and is applied while `shortcuts`
//! stays out and `api` has already moved on to a newer draft. The example
//! then checks that the app received exactly the reviewed bytes, that its Git
//! index is unchanged and that the excluded and newer work is still waiting.
//!
//! Exit codes: 0 every check passed, 1 a step or check failed.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const DATE: &str = "1767225600 +0000";

const MAIN_RS: &str = r#"mod keys;
mod panel;
mod search;

const VIEW: panel::View = panel::View { limit: 0, icon: false };

const NOTES: [&str; 5] = [
    "Release checklist",
    "Search design notes",
    "Team lunch",
    "Research search ranking",
    "Search shortcut ideas",
];

fn main() {
    let query = std::env::args().nth(1).unwrap_or_default();
    let hits = search::find(&NOTES, &query, VIEW.limit);
    print!("{}", panel::render(&query, &hits, VIEW.icon));
    if let Some(hint) = keys::hint() {
        println!("{hint}");
    }
}
"#;

/// The line in `src/main.rs` that both `api` and `ui` change.
const VIEW_BASE: &str = "const VIEW: panel::View = panel::View { limit: 0, icon: false };";
/// `api` shows the two best matches.
const VIEW_API: &str = "const VIEW: panel::View = panel::View { limit: 2, icon: false };";
/// `ui` turns on the design system's search icon.
const VIEW_UI: &str = "const VIEW: panel::View = panel::View { limit: 0, icon: true };";
/// The reviewed line holds both values.
const VIEW_REVIEWED: &str = "const VIEW: panel::View = panel::View { limit: 2, icon: true };";

const SEARCH_BASE: &str = r"pub fn find<'a>(_notes: &[&'a str], _query: &str, _limit: usize) -> Vec<&'a str> {
    Vec::new()
}
";

const SEARCH_FIRST: &str = r"pub fn find<'a>(notes: &[&'a str], query: &str, limit: usize) -> Vec<&'a str> {
    let query = query.to_lowercase();
    notes
        .iter()
        .copied()
        .filter(|note| note.to_lowercase().contains(&query))
        .take(limit)
        .collect()
}
";

const SEARCH_NEXT: &str = r"pub fn find<'a>(notes: &[&'a str], query: &str, limit: usize) -> Vec<&'a str> {
    let query = query.to_lowercase();
    let mut hits: Vec<&'a str> = notes
        .iter()
        .copied()
        .filter(|note| note.to_lowercase().contains(&query))
        .collect();
    hits.sort_by_key(|note| !note.to_lowercase().starts_with(&query));
    hits.truncate(limit);
    hits
}
";

const PANEL_BASE: &str = r#"pub struct View {
    pub limit: usize,
    pub icon: bool,
}

pub fn render(query: &str, _hits: &[&str], _icon: bool) -> String {
    format!("Search for {query:?} is not available yet\n")
}
"#;

const PANEL_UI: &str = r#"const ICON: &str = include_str!("../assets/search.svg");

pub struct View {
    pub limit: usize,
    pub icon: bool,
}

pub fn render(query: &str, hits: &[&str], icon: bool) -> String {
    let mut out = String::new();
    if icon {
        let title = ICON
            .split_once("<title>")
            .and_then(|(_, rest)| rest.split_once("</title>"))
            .map_or("?", |(title, _)| title);
        out.push_str(&format!("[{title} icon] "));
    }
    out.push_str(&format!("{} result(s) for {query:?}\n", hits.len()));
    for hit in hits {
        out.push_str("  - ");
        out.push_str(hit);
        out.push('\n');
    }
    out
}
"#;

const KEYS_BASE: &str = r#"pub fn hint() -> Option<&'static str> {
    Some("Press Ctrl+F to search")
}
"#;

const KEYS_SHORTCUTS: &str = r#"pub fn hint() -> Option<&'static str> {
    Some("Press Ctrl+K to search")
}
"#;

const ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><title>Magnifier</title><circle cx="10" cy="10" r="6" fill="none" stroke="currentColor" stroke-width="2"/><path d="m15 15 6 6" stroke="currentColor" stroke-width="2"/></svg>
"#;

const CLOSE_ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><title>Close</title><path d="m6 6 12 12M18 6 6 18" stroke="currentColor" stroke-width="2"/></svg>
"#;

const EXPECTED_RUN: &str = "[Magnifier icon] 2 result(s) for \"search\"
  - Search design notes
  - Research search ranking
Press Ctrl+F to search
";

const EXPECTED_STATUS: &str = " M src/main.rs
 M src/panel.rs
 M src/search.rs
?? assets/
";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("agents example failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let litze = litze_binary()?;
    let tmp = tempfile::tempdir().map_err(|e| format!("create temporary directory: {e}"))?;
    let root = tmp
        .path()
        .canonicalize()
        .map_err(|e| format!("resolve temporary directory: {e}"))?;
    let demo = Demo::new(root, litze)?;
    let app = demo.root.join("app");
    let design = demo.root.join("design-system");
    let session = demo.root.join("search");

    demo.repo(
        &app,
        &[
            ("src/main.rs", MAIN_RS),
            ("src/search.rs", SEARCH_BASE),
            ("src/panel.rs", PANEL_BASE),
            ("src/keys.rs", KEYS_BASE),
        ],
    )?;
    demo.repo(
        &design,
        &[("icons/search.svg", ICON), ("icons/close.svg", CLOSE_ICON)],
    )?;
    conduct_review(&demo, &app, &session)
}

fn conduct_review(demo: &Demo, app: &Path, session: &Path) -> Result<(), String> {
    let index_before = demo.git(app, &["ls-files", "--stage"])?;

    println!("Three agents build project search. Commands run in the app repository.");
    println!();
    demo.litze(app, &["start", "../search", "api", "ui", "shortcuts"])?;

    say("Each agent edits its own copy:");
    write(&session.join("api/src/search.rs"), SEARCH_FIRST)?;
    write(&session.join("api/src/main.rs"), &main_with(VIEW_API))?;
    println!("  api        src/search.rs  case-insensitive matching");
    println!("             src/main.rs    limit: 2 (show the two best matches)");
    write(&session.join("ui/src/panel.rs"), PANEL_UI)?;
    write(&session.join("ui/src/main.rs"), &main_with(VIEW_UI))?;
    println!("  ui         src/panel.rs   result list with the search icon");
    println!("             src/main.rs    icon: true (on the same line as api's limit)");
    write(&session.join("shortcuts/src/keys.rs"), KEYS_SHORTCUTS)?;
    println!("  shortcuts  src/keys.rs    Ctrl+K hint (not ready for review)");
    println!();
    demo.litze(app, &["status", "../search"])?;

    say("The hint changed by one letter. Leave it out until the binding is ready.");
    demo.litze(
        app,
        &["diff", "../search", "--agent", "shortcuts", "--edits"],
    )?;

    say("Review api and ui together with the design system's icon.");
    say("Both changed the VIEW line in src/main.rs; the review keeps both values.");
    demo.litze(
        app,
        &[
            "try",
            "../search",
            "first",
            "api",
            "ui",
            "--from",
            "../design-system",
            "icons/search.svg",
            "assets/search.svg",
        ],
    )?;

    expect_file(
        &session.join("reviews/first/src/main.rs"),
        &main_with(VIEW_REVIEWED),
        "combined VIEW line",
    )?;
    run_review(demo, session, app)?;

    say("api moves on to a newer draft after the freeze:");
    write(&session.join("api/src/search.rs"), SEARCH_NEXT)?;
    println!("  api        src/search.rs  prefix matches first");
    println!();

    say("Check which agents moved on since first:");
    demo.litze(app, &["status", "../search"])?;
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|s| s == "--desktop") {
        return open_desktop(demo, session, args.get(1..).unwrap_or_default());
    }
    if !args.is_empty() {
        return Err("usage: agents [--desktop [--snap PNG]]".into());
    }
    demo.litze(app, &["diff", "../search", "first"])?;
    bring_back(demo, app, session, &index_before)
}

fn bring_back(demo: &Demo, app: &Path, session: &Path, index_before: &str) -> Result<(), String> {
    say("Bring back exactly what was reviewed:");
    demo.litze(app, &["apply", "../search", "first"])?;
    println!("$ git status --short");
    let status = demo.git(app, &["status", "--short", "--untracked-files=normal"])?;
    print!("{status}");

    expect_file(
        &app.join("src/search.rs"),
        SEARCH_FIRST,
        "reviewed api draft",
    )?;
    expect_file(&app.join("src/panel.rs"), PANEL_UI, "reviewed ui panel")?;
    expect_file(&app.join("assets/search.svg"), ICON, "design-system icon")?;
    expect_file(&app.join("src/keys.rs"), KEYS_BASE, "untouched keys")?;
    expect_file(
        &app.join("src/main.rs"),
        &main_with(VIEW_REVIEWED),
        "reviewed VIEW line from api and ui",
    )?;
    expect_file(
        &session.join("api/src/search.rs"),
        SEARCH_NEXT,
        "newer api draft",
    )?;
    expect_file(
        &session.join("shortcuts/src/keys.rs"),
        KEYS_SHORTCUTS,
        "excluded shortcuts work",
    )?;
    if status != EXPECTED_STATUS {
        return Err(format!(
            "git status is {status:?}, expected {EXPECTED_STATUS:?}"
        ));
    }
    if demo.git(app, &["ls-files", "--stage"])? != index_before {
        return Err("the app's Git index changed".to_owned());
    }

    println!();
    println!("Checked:");
    println!("  src/search.rs holds api's reviewed draft, not the newer one");
    println!("  src/panel.rs and assets/search.svg match the review");
    println!("  src/main.rs holds api's limit and ui's icon on one line: {VIEW_REVIEWED}");
    println!("  src/keys.rs is untouched; the Ctrl+K work waits in ../search/shortcuts");
    println!("  the Git index is unchanged; nothing was staged or committed");
    say(
        "In this disposable project, commit the reviewed files and carry the other drafts forward.",
    );
    demo.git(
        app,
        &[
            "add",
            "--",
            "src/main.rs",
            "src/search.rs",
            "src/panel.rs",
            "assets/search.svg",
        ],
    )?;
    demo.git(app, &["commit", "--quiet", "-m", "Add project search"])?;
    demo.litze(
        app,
        &["advance", "../search", "../next", "--after", "first"],
    )?;
    let next = demo.root.join("next");
    expect_file(
        &next.join("api/src/search.rs"),
        SEARCH_NEXT,
        "next API draft",
    )?;
    expect_file(
        &next.join("ui/src/search.rs"),
        SEARCH_FIRST,
        "committed API",
    )?;
    expect_file(
        &next.join("shortcuts/src/keys.rs"),
        KEYS_SHORTCUTS,
        "pending shortcut",
    )?;
    expect_file(
        &next.join("shortcuts/src/panel.rs"),
        PANEL_UI,
        "committed UI",
    )?;
    for agent in ["api", "ui", "shortcuts"] {
        expect_file(
            &next.join(agent).join("src/main.rs"),
            &main_with(VIEW_REVIEWED),
            "committed VIEW line",
        )?;
    }
    expect_file(
        &session.join("reviews/first/src/search.rs"),
        SEARCH_FIRST,
        "original review",
    )?;
    demo.litze(app, &["status", "../next"])?;
    Ok(())
}

fn open_desktop(demo: &Demo, session: &Path, args: &[String]) -> Result<(), String> {
    let bin = std::env::var_os("LITZE_DESKTOP_BIN")
        .ok_or("run mise run desktop-demo to build both executables")?;
    let mut cmd = Command::new(bin);
    cmd.env("LITZE_BIN", &demo.litze).arg(session);
    match args {
        [] => {}
        [flag, path] if flag == "--snap" => {
            cmd.arg(flag).arg(path);
        }
        _ => return Err("usage: agents --desktop [--snap PNG]".into()),
    }
    say("This project is temporary. Closing the window removes the demo and its drafts.");
    let status = cmd
        .status()
        .map_err(|e| format!("open litze-desktop: {e}"))?;
    if !status.success() {
        return Err(format!("desktop exited with {status}"));
    }
    Ok(())
}

fn run_review(demo: &Demo, session: &Path, app: &Path) -> Result<(), String> {
    say("Build and run the review copy:");
    let review = session.join("reviews/first");
    let bin_dir = demo.root.join("bin");
    fs::create_dir(&bin_dir).map_err(|e| format!("create {}: {e}", bin_dir.display()))?;
    let binary = bin_dir.join(format!("search{}", std::env::consts::EXE_SUFFIX));
    let binary_arg = path_str(&binary)?;
    println!(
        "$ (cd ../search/reviews/first && rustc --edition 2021 -o ../../../bin/search src/main.rs)"
    );
    demo.run(
        &review,
        Path::new("rustc"),
        &["--edition", "2021", "-o", binary_arg, "src/main.rs"],
    )?;
    println!("$ ../bin/search search");
    let output = demo.run(app, &binary, &["search"])?;
    print!("{output}");
    if output != EXPECTED_RUN {
        return Err(format!(
            "review build printed {output:?}, expected {EXPECTED_RUN:?}"
        ));
    }

    Ok(())
}

/// Runs commands inside the private directory with an isolated Git setup.
struct Demo {
    root: PathBuf,
    litze: PathBuf,
    git_config: PathBuf,
    hooks: PathBuf,
}

impl Demo {
    fn new(root: PathBuf, litze: PathBuf) -> Result<Self, String> {
        let git_config = root.join("empty.gitconfig");
        write(&git_config, "")?;
        let hooks = root.join("no-hooks");
        Ok(Self {
            root,
            litze,
            git_config,
            hooks,
        })
    }

    /// Creates a repository with one commit holding `files`.
    fn repo(&self, dir: &Path, files: &[(&str, &str)]) -> Result<(), String> {
        for (path, contents) in files {
            write(&dir.join(path), contents)?;
        }
        let hooks = path_str(&self.hooks)?;
        self.git(dir, &["init", "--quiet"])?;
        for (key, value) in [
            ("user.name", "Example Agent"),
            ("user.email", "agent@example.invalid"),
            ("commit.gpgsign", "false"),
            ("tag.gpgsign", "false"),
            ("core.hooksPath", hooks),
        ] {
            self.git(dir, &["config", "--local", key, value])?;
        }
        self.git(dir, &["add", "--all"])?;
        self.git(
            dir,
            &["commit", "--quiet", "--no-verify", "-m", "Initial commit"],
        )?;
        Ok(())
    }

    fn git(&self, dir: &Path, args: &[&str]) -> Result<String, String> {
        self.run(dir, Path::new("git"), args)
    }

    /// Prints a litze command and its output as a user would see them.
    fn litze(&self, dir: &Path, args: &[&str]) -> Result<(), String> {
        println!("$ litze {}", args.join(" "));
        let output = self.run(dir, &self.litze, args)?;
        print!("{}", self.shown(&output));
        println!();
        Ok(())
    }

    fn run(&self, dir: &Path, program: &Path, args: &[&str]) -> Result<String, String> {
        let output = Command::new(program)
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &self.git_config)
            .env("GIT_AUTHOR_DATE", DATE)
            .env("GIT_COMMITTER_DATE", DATE)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .map_err(|e| format!("run {}: {e}", program.display()))?;
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        if output.status.success() {
            Ok(stdout)
        } else {
            Err(format!(
                "`{} {}` failed with {}:\n{}{}",
                program.display(),
                args.join(" "),
                output.status,
                self.shown(&stdout),
                self.shown(&String::from_utf8_lossy(&output.stderr)),
            ))
        }
    }

    /// Hides the random temporary path so the transcript stays stable.
    fn shown(&self, text: &str) -> String {
        text.replace(&*self.root.to_string_lossy(), "$TMP")
    }
}

fn litze_binary() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("LITZE_BIN") {
        let path = PathBuf::from(path);
        if !path.is_file() {
            return Err("set LITZE_BIN to a built litze executable".into());
        }
        return std::path::absolute(path).map_err(|e| format!("resolve LITZE_BIN: {e}"));
    }
    let exe = std::env::current_exe().map_err(|e| format!("locate example binary: {e}"))?;
    let profile = exe
        .parent()
        .and_then(Path::parent)
        .ok_or("cannot find the target profile directory")?;
    let binary = profile.join(format!("litze{}", std::env::consts::EXE_SUFFIX));
    if binary.is_file() {
        Ok(binary)
    } else {
        Err(format!(
            "{} not found; run `cargo build --locked --bin litze` first or set LITZE_BIN",
            binary.display()
        ))
    }
}

/// `src/main.rs` with its VIEW line replaced by `view`.
fn main_with(view: &str) -> String {
    MAIN_RS.replacen(VIEW_BASE, view, 1)
}

fn say(text: &str) {
    println!("# {text}");
}

fn write(path: &Path, contents: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    fs::write(path, contents).map_err(|e| format!("write {}: {e}", path.display()))
}

fn expect_file(path: &Path, expected: &str, what: &str) -> Result<(), String> {
    let actual = fs::read(path).map_err(|e| format!("read {what} at {}: {e}", path.display()))?;
    if actual == expected.as_bytes() {
        Ok(())
    } else {
        Err(format!("{} does not hold the {what}", path.display()))
    }
}

fn path_str(path: &Path) -> Result<&str, String> {
    path.to_str()
        .ok_or_else(|| format!("{} is not valid UTF-8", path.display()))
}
