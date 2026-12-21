//! What the welcome window decides without touching the screen or the disk: reading pasted
//! paths, proposing a session folder, splitting agent names and checking a request before it
//! reaches the CLI. The CLI still has the last word; these checks only catch mistakes early.

use std::path::{Component, Path, PathBuf};

/// Agents suggested for a first session. Editable; only an example.
pub const SUGGESTED_AGENTS: &str = "api ui shortcuts";
/// The CLI's limit for agent and session names.
const MAX_NAME: usize = 64;
/// The CLI reserves this name for review copies.
const RESERVED: &str = "reviews";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Create,
    Open,
}

/// The input a message belongs to, so the error shows under it and the field takes focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Repo,
    Session,
    Agents,
    Open,
}

impl Field {
    pub fn key(self) -> &'static str {
        match self {
            Field::Repo => "repo-field",
            Field::Session => "session-field",
            Field::Agents => "agents-field",
            Field::Open => "open-field",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub field: Field,
    pub text: String,
}

fn problem(field: Field, text: impl Into<String>) -> Problem {
    Problem {
        field,
        text: text.into(),
    }
}

/// A checked request, ready for `bridge::prepare`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Create {
        repo: PathBuf,
        session: PathBuf,
        agents: Vec<String>,
    },
    Open {
        session: PathBuf,
    },
}

/// Reads a typed or pasted path: trims whitespace and one pair of surrounding quotes, accepts
/// `file://` URLs from file managers, expands a leading `~` and drops `.` and trailing slashes.
/// Spaces inside the path stay. Returns `None` for an empty field.
pub fn parse_path(raw: &str, home: Option<&Path>) -> Option<Result<PathBuf, String>> {
    let mut text = raw.trim();
    // A paste of several lines (two files selected, say) keeps only the first.
    if let Some(first) = text.lines().find(|l| !l.trim().is_empty()) {
        text = first.trim();
    }
    for q in ['"', '\''] {
        if text.len() >= 2 && text.starts_with(q) && text.ends_with(q) {
            text = &text[1..text.len() - 1];
        }
    }
    if text.is_empty() {
        return None;
    }
    let decoded;
    if let Some(rest) = text.strip_prefix("file://") {
        // Only local files: `file:///x` or `file://localhost/x`.
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        if !rest.starts_with('/') {
            return Some(Err("Only local folders work here.".into()));
        }
        decoded = match percent_decode(rest) {
            Some(d) => d,
            None => return Some(Err("This link has an unreadable character.".into())),
        };
        text = &decoded;
    }
    let path = if text == "~" || text.starts_with("~/") {
        let Some(home) = home else {
            return Some(Err(
                "Your home folder is unknown. Write the full path.".into()
            ));
        };
        home.join(text.trim_start_matches('~').trim_start_matches('/'))
    } else {
        PathBuf::from(text)
    };
    if !path.is_absolute() {
        return Some(Err("Use a full path that starts with / or ~/.".into()));
    }
    // Lexical clean-up only: `..` stays, since resolving it needs the disk.
    let clean: PathBuf = path
        .components()
        .filter(|c| *c != Component::CurDir)
        .collect();
    Some(Ok(clean))
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Keep the parent path intact, even when it contains spaces.
pub fn propose_session(repo: &Path) -> Option<PathBuf> {
    const SUFFIX: &str = "-litze";
    let name = repo.file_name()?.to_str()?;
    let mut stem = name
        .split(|c: char| !name_char(c))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    stem.truncate(MAX_NAME - SUFFIX.len());
    let stem = stem.trim_matches(['-', '_']);
    let stem = if stem.is_empty() { "project" } else { stem };
    Some(repo.with_file_name(format!("{stem}{SUFFIX}")))
}

fn name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_')
}

fn valid_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphanumeric()) && name.chars().all(name_char)
}

pub fn session_problem(path: &Path) -> Option<String> {
    let Some(name) = path.file_name().and_then(|part| part.to_str()) else {
        return Some("The session needs its own folder name.".into());
    };
    if !valid_name(name) {
        return Some(
            "Start the folder name with a letter or digit. Use only A-Z, a-z, 0-9, - and _.".into(),
        );
    }
    (name.len() > MAX_NAME)
        .then(|| format!("Use at most {MAX_NAME} characters for the folder name."))
}

/// Splits agent names on spaces and commas, keeping their order.
pub fn split_agents(raw: &str) -> Vec<String> {
    raw.split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The CLI's own rule for an agent name, phrased for the window.
pub fn agent_problem(names: &[String]) -> Option<String> {
    if names.is_empty() {
        return Some("Name at least one agent, for example api.".into());
    }
    let mut seen = Vec::new();
    for name in names {
        if !valid_name(name) {
            return Some(format!(
                "“{name}” must start with a letter or digit and use only letters, digits, - and _."
            ));
        }
        if name.len() > MAX_NAME {
            return Some(format!("“{name}” is longer than {MAX_NAME} characters."));
        }
        if name.eq_ignore_ascii_case(RESERVED) {
            return Some(format!(
                "“{name}” is reserved for review copies. Pick another name."
            ));
        }
        let lower = name.to_ascii_lowercase();
        if seen.contains(&lower) {
            return Some(format!("“{name}” is listed twice."));
        }
        seen.push(lower);
    }
    None
}

fn required(
    raw: &str,
    home: Option<&Path>,
    field: Field,
    missing: &str,
) -> Result<PathBuf, Problem> {
    match parse_path(raw, home) {
        None => Err(problem(field, missing)),
        Some(Err(e)) => Err(problem(field, e)),
        Some(Ok(p)) => Ok(p),
    }
}

/// Checks the create form. Disk checks (does the folder exist?) stay with the probe and the CLI.
pub fn check_create(
    repo: &str,
    session: &str,
    agents: &str,
    home: Option<&Path>,
) -> Result<Request, Problem> {
    let repo = required(
        repo,
        home,
        Field::Repo,
        "Paste the folder of your Git project.",
    )?;
    let session = required(
        session,
        home,
        Field::Session,
        "Choose where the session folder goes.",
    )?;
    if let Some(why) = session_problem(&session) {
        return Err(problem(Field::Session, why));
    }
    if session.starts_with(&repo) {
        return Err(problem(
            Field::Session,
            "Put the session outside the project, for example next to it.",
        ));
    }
    let agents = split_agents(agents);
    if let Some(why) = agent_problem(&agents) {
        return Err(problem(Field::Agents, why));
    }
    Ok(Request::Create {
        repo,
        session,
        agents,
    })
}

pub fn check_open(session: &str, home: Option<&Path>) -> Result<Request, Problem> {
    let session = required(
        session,
        home,
        Field::Open,
        "Paste the folder of an existing session.",
    )?;
    Ok(Request::Open { session })
}

/// Shortens a path under the home folder to `~/…` for display.
pub fn tilde(path: &Path, home: Option<&Path>) -> String {
    if let Some(home) = home
        && let Ok(rest) = path.strip_prefix(home)
    {
        return if rest.as_os_str().is_empty() {
            "~".into()
        } else {
            format!("~/{}", rest.display())
        };
    }
    path.display().to_string()
}

/// What a quick look at the disk says about a path, shown under its field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hint {
    Good(String),
    Bad(String),
}

/// What the probe found about one path. Gathered off the UI thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Seen {
    pub exists: bool,
    pub is_dir: bool,
    pub has_git: bool,
    pub parent_is_dir: bool,
}

impl Seen {
    pub fn look(path: &Path) -> Self {
        let meta = std::fs::metadata(path).ok();
        Seen {
            exists: meta.is_some() || std::fs::symlink_metadata(path).is_ok(),
            is_dir: meta.as_ref().is_some_and(|m| m.is_dir()),
            has_git: path.join(".git").exists(),
            parent_is_dir: path.parent().is_some_and(Path::is_dir),
        }
    }
}

pub fn repo_hint(seen: Seen) -> Hint {
    match seen {
        Seen {
            is_dir: true,
            has_git: true,
            ..
        } => Hint::Good("Git project found.".into()),
        Seen { is_dir: true, .. } => {
            Hint::Bad("No .git here. Choose the project’s top folder.".into())
        }
        Seen { exists: true, .. } => Hint::Bad("This is a file, not a folder.".into()),
        _ => Hint::Bad("Nothing is at this path.".into()),
    }
}

pub fn new_session_hint(seen: Seen) -> Hint {
    if seen.exists {
        Hint::Bad("Already exists. A new session needs a new folder.".into())
    } else if !seen.parent_is_dir {
        Hint::Bad("Its parent folder does not exist.".into())
    } else {
        Hint::Good("Free. Litze creates this folder.".into())
    }
}

pub fn open_session_hint(seen: Seen) -> Hint {
    match seen {
        Seen { is_dir: true, .. } => {
            Hint::Good("Folder found. Litze checks it when you open it.".into())
        }
        Seen { exists: true, .. } => Hint::Bad("This is a file. Choose the session folder.".into()),
        _ => Hint::Bad("Nothing is at this path.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> Option<&'static Path> {
        Some(Path::new("/home/ada"))
    }

    fn path(raw: &str) -> Option<Result<PathBuf, String>> {
        parse_path(raw, home())
    }

    #[test]
    fn reads_pasted_paths() {
        assert_eq!(
            path("  /srv/my project/  "),
            Some(Ok("/srv/my project".into()))
        );
        assert_eq!(
            path("'/srv/my project'"),
            Some(Ok("/srv/my project".into()))
        );
        assert_eq!(path("\"/srv/x\"\n"), Some(Ok("/srv/x".into())));
        assert_eq!(path("~/code/shop"), Some(Ok("/home/ada/code/shop".into())));
        assert_eq!(path("~"), Some(Ok("/home/ada".into())));
        assert_eq!(
            path("file:///srv/my%20project"),
            Some(Ok("/srv/my project".into()))
        );
        assert_eq!(path("file://localhost/srv/x"), Some(Ok("/srv/x".into())));
        assert_eq!(path("/srv/./x"), Some(Ok("/srv/x".into())));
        assert_eq!(path("\n/srv/a\n/srv/b\n"), Some(Ok("/srv/a".into())));
        assert_eq!(path("   "), None);
        assert_eq!(path("''"), None);
    }

    #[test]
    fn rejects_unclear_paths() {
        assert!(matches!(path("code/shop"), Some(Err(_))));
        assert!(matches!(path("file://server/share"), Some(Err(_))));
        assert!(matches!(path("file:///bad%zz"), Some(Err(_))));
        assert!(matches!(parse_path("~/x", None), Some(Err(_))));
    }

    #[test]
    fn proposes_a_sibling_session() {
        assert_eq!(
            propose_session(Path::new("/srv/my shop")),
            Some("/srv/my-shop-litze".into())
        );
        assert_eq!(propose_session(Path::new("/")), None);
        for (project, expected) in [
            ("_app.nheer.io", "app-nheer-io-litze"),
            ("東京", "project-litze"),
            ("-My_App", "My_App-litze"),
        ] {
            let parent = Path::new("/my projects");
            assert_eq!(
                propose_session(&parent.join(project)),
                Some(parent.join(expected))
            );
        }
        let long = format!("/srv/{}", "a".repeat(90));
        assert_eq!(
            propose_session(Path::new(&long)),
            Some(format!("/srv/{}-litze", "a".repeat(58)).into())
        );
    }

    #[test]
    fn rejects_invalid_new_session_names() {
        for name in ["_app", "a.b", "a b", "東京", &"x".repeat(65)] {
            let path = format!("/my projects/{name}");
            assert!(session_problem(Path::new(&path)).is_some());
            assert_eq!(
                check_create("/r", &path, "api", home()).unwrap_err().field,
                Field::Session
            );
        }
        assert!(check_create("/r", "/my projects/Shop_1-v2", "api", home()).is_ok());
    }

    #[test]
    fn splits_and_checks_agents() {
        assert_eq!(
            split_agents(" api, ui\tshortcuts ,,"),
            ["api", "ui", "shortcuts"]
        );
        assert_eq!(agent_problem(&split_agents(SUGGESTED_AGENTS)), None);
        assert!(agent_problem(&[]).is_some());
        assert!(agent_problem(&split_agents("api API")).is_some());
        assert!(agent_problem(&split_agents("-api")).is_some());
        assert!(agent_problem(&split_agents("ui/x")).is_some());
        assert!(agent_problem(&split_agents("Reviews")).is_some());
        assert!(agent_problem(&["a".repeat(65)]).is_some());
        assert_eq!(agent_problem(&["a".repeat(64)]), None);
    }

    #[test]
    fn checks_the_create_form() {
        let ok = check_create("~/shop", "~/shop-litze", "api ui", home());
        assert_eq!(
            ok,
            Ok(Request::Create {
                repo: "/home/ada/shop".into(),
                session: "/home/ada/shop-litze".into(),
                agents: vec!["api".into(), "ui".into()],
            })
        );
        let field = |r: Result<Request, Problem>| r.unwrap_err().field;
        assert_eq!(field(check_create("", "/s", "api", home())), Field::Repo);
        assert_eq!(field(check_create("/r", "", "api", home())), Field::Session);
        assert_eq!(
            field(check_create("/r", "/r/inside", "api", home())),
            Field::Session
        );
        assert_eq!(
            field(check_create("/r", "/r", "api", home())),
            Field::Session
        );
        assert_eq!(
            field(check_create("/r", "/", "api", home())),
            Field::Session
        );
        assert_eq!(
            field(check_create("/r", "/s", " , ", home())),
            Field::Agents
        );
        // A sibling whose name only starts like the project is outside it.
        assert!(check_create("/r", "/r-litze", "api", home()).is_ok());
    }

    #[test]
    fn checks_the_open_form() {
        assert_eq!(
            check_open("'/srv/s 1'", home()),
            Ok(Request::Open {
                session: "/srv/s 1".into()
            })
        );
        assert_eq!(check_open("", home()).unwrap_err().field, Field::Open);
    }

    #[test]
    fn hints_follow_what_the_disk_shows() {
        let dir = Seen {
            exists: true,
            is_dir: true,
            has_git: false,
            parent_is_dir: true,
        };
        assert!(matches!(
            repo_hint(Seen {
                has_git: true,
                ..dir
            }),
            Hint::Good(_)
        ));
        assert!(matches!(repo_hint(dir), Hint::Bad(_)));
        assert!(matches!(new_session_hint(dir), Hint::Bad(_)));
        assert!(matches!(
            new_session_hint(Seen {
                parent_is_dir: true,
                ..Seen::default()
            }),
            Hint::Good(_)
        ));
        assert!(matches!(new_session_hint(Seen::default()), Hint::Bad(_)));
        assert!(matches!(open_session_hint(dir), Hint::Good(_)));
        assert!(matches!(open_session_hint(Seen::default()), Hint::Bad(_)));
    }

    #[test]
    fn looks_at_the_disk_without_changing_it() {
        let dir = std::env::temp_dir().join(format!("litze-seen-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("my project/.git")).unwrap();
        let repo = Seen::look(&dir.join("my project"));
        assert_eq!(
            repo,
            Seen {
                exists: true,
                is_dir: true,
                has_git: true,
                parent_is_dir: true
            }
        );
        let free = Seen::look(&dir.join("my project-litze"));
        assert_eq!(
            free,
            Seen {
                parent_is_dir: true,
                ..Seen::default()
            }
        );
        assert!(!dir.join("my project-litze").exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn shortens_home_paths() {
        assert_eq!(tilde(Path::new("/home/ada/x y"), home()), "~/x y");
        assert_eq!(tilde(Path::new("/home/ada"), home()), "~");
        assert_eq!(tilde(Path::new("/srv/x"), home()), "/srv/x");
    }
}
