//! Sessions opened from the welcome window, remembered for next time. Best effort and private:
//! one absolute path per line in `$XDG_STATE_HOME/litze/recent-sessions` (or
//! `~/.local/state/litze/`), readable only by the user. Only paths are kept, never contents.
//! Any failure leaves the list as it was; the window works without it.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

const LIMIT: usize = 8;
const FILE: &str = "recent-sessions";

/// Where the list lives, if a state folder can be found.
pub fn location() -> Option<PathBuf> {
    let base = match std::env::var_os("XDG_STATE_HOME").map(PathBuf::from) {
        Some(p) if p.is_absolute() => p,
        _ => super::home()?.join(".local/state"),
    };
    Some(base.join("litze").join(FILE))
}

pub fn parse(text: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for line in text.lines() {
        let p = PathBuf::from(line);
        if !line.is_empty() && p.is_absolute() && !out.contains(&p) && out.len() < LIMIT {
            out.push(p);
        }
    }
    out
}

/// Paths with a line break cannot be stored one per line, so they are left out.
pub fn render(list: &[PathBuf]) -> String {
    list.iter()
        .filter_map(|p| p.to_str())
        .filter(|s| !s.contains(['\n', '\r']))
        .map(|s| format!("{s}\n"))
        .collect()
}

/// `path` moves to the front.
pub fn remember(list: &[PathBuf], path: &Path) -> Vec<PathBuf> {
    let mut out = vec![path.to_path_buf()];
    out.extend(list.iter().filter(|p| p.as_path() != path).cloned());
    out.truncate(LIMIT);
    out
}

pub fn forget(list: &[PathBuf], path: &Path) -> Vec<PathBuf> {
    list.iter()
        .filter(|p| p.as_path() != path)
        .cloned()
        .collect()
}

pub fn load(file: &Path) -> Vec<PathBuf> {
    fs::read_to_string(file)
        .map(|t| parse(&t))
        .unwrap_or_default()
}

/// Replaces the file through a private temporary sibling, so a crash never leaves half a list.
pub fn save(file: &Path, list: &[PathBuf]) -> std::io::Result<()> {
    let dir = file.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)?;
    let tmp = dir.join(format!(".{FILE}.{}", std::process::id()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut f = options.open(&tmp)?;
    let result = f
        .write_all(render(list).as_bytes())
        .and_then(|()| f.sync_all())
        .and_then(|()| fs::rename(&tmp, file));
    if result.is_err() {
        fs::remove_file(&tmp).ok();
    }
    result
}

/// Keep writes in UI order so a slow save cannot undo a later Forget.
pub struct Writer {
    tx: Option<std::sync::mpsc::Sender<Vec<PathBuf>>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Writer {
    pub fn start(file: PathBuf) -> Option<Self> {
        let (tx, rx) = std::sync::mpsc::channel::<Vec<PathBuf>>();
        let handle = std::thread::Builder::new()
            .name("litze-recent".into())
            .spawn(move || {
                while let Ok(list) = rx.recv() {
                    let _ = save(&file, &list);
                }
            })
            .ok()?;
        Some(Self {
            tx: Some(tx),
            handle: Some(handle),
        })
    }
    pub fn update(&self, list: &[PathBuf]) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(list.to_vec());
        }
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn keeps_newest_first_without_duplicates() {
        let list = remember(&[p("/a"), p("/b")], Path::new("/b"));
        assert_eq!(list, [p("/b"), p("/a")]);
        let mut many = Vec::new();
        for i in 0..20 {
            many = remember(&many, &p(&format!("/s{i}")));
        }
        assert_eq!(many.len(), LIMIT);
        assert_eq!(many[0], p("/s19"));
        assert_eq!(forget(&list, Path::new("/a")), [p("/b")]);
    }

    #[test]
    fn reads_only_absolute_unique_lines() {
        assert_eq!(parse("/a b\nrel\n\n/a b\n/c\n"), [p("/a b"), p("/c")]);
        assert_eq!(parse(&render(&[p("/x y"), p("/bad\nline")])), [p("/x y")]);
    }

    #[test]
    fn fast_forget_survives_exit() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        let writer = Writer::start(file.clone()).unwrap();
        writer.update(&[p("/a"), p("/b")]);
        writer.update(&[p("/b")]);
        drop(writer);
        assert_eq!(load(&file), [p("/b")]);
    }

    #[test]
    fn saves_privately_and_round_trips() {
        let dir = std::env::temp_dir().join(format!("litze-recent-{}", std::process::id()));
        let file = dir.join("state/litze").join(FILE);
        save(&file, &[p("/s 1"), p("/s2")]).unwrap();
        assert_eq!(load(&file), [p("/s 1"), p("/s2")]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert!(load(&dir.join("missing")).is_empty());
        fs::remove_dir_all(&dir).ok();
    }
}
