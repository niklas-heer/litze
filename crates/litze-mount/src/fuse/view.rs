//! Kernel-independent state behind the FUSE mount: inode numbers, open
//! handles, implicit directories and write buffers over a [`Store`].

use std::collections::{BTreeSet, HashMap};
use std::io::{self, ErrorKind};
use std::time::SystemTime;

/// Inode number of the mount root.
pub(super) const ROOT: u64 = 1;

/// Largest file the mount accepts. Files are buffered whole in memory while
/// they are written, so offsets and sizes past this limit fail with `EFBIG`.
pub(super) const MAX_FILE_SIZE: u64 = 1 << 30;

/// `RENAME_NOREPLACE` from `renameat2(2)`.
const RENAME_NOREPLACE: u32 = 1;

/// The workspace operations the mount needs.
pub(super) trait Store {
    fn index_generation(&self) -> u64;
    fn paths(&self) -> Vec<String>;
    fn size(&self, path: &str) -> io::Result<u64>;
    fn read(&self, path: &str) -> io::Result<Vec<u8>>;
    fn write(&mut self, path: &str, bytes: &[u8]) -> io::Result<()>;
    fn delete(&mut self, path: &str) -> io::Result<()>;
    fn rename(&mut self, from: &str, to: &str) -> io::Result<()>;
}

impl Store for crate::Workspace {
    fn index_generation(&self) -> u64 {
        crate::Workspace::index_generation(self)
    }
    fn paths(&self) -> Vec<String> {
        crate::Workspace::paths(self)
    }
    fn size(&self, path: &str) -> io::Result<u64> {
        crate::Workspace::size(self, path)
    }
    fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        crate::Workspace::read(self, path)
    }
    fn write(&mut self, path: &str, bytes: &[u8]) -> io::Result<()> {
        crate::Workspace::write(self, path, bytes)
    }
    fn delete(&mut self, path: &str) -> io::Result<()> {
        crate::Workspace::delete(self, path)
    }
    fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
        crate::Workspace::rename(self, from, to)
    }
}

/// Whether an inode is a regular file or an implicit directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    File,
    Dir,
}

/// Attributes the mount reports for an inode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Attr {
    pub ino: u64,
    pub kind: Kind,
    pub size: u64,
    pub mtime: SystemTime,
}

/// One directory entry, without `.` and `..`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DirEntry {
    pub ino: u64,
    pub kind: Kind,
    pub name: String,
}

#[derive(Debug)]
struct Node {
    /// Current path, or `None` once the file was unlinked or replaced.
    path: Option<String>,
    kind: Kind,
    /// Whole content while the file is open or has unsaved writes.
    data: Option<Vec<u8>>,
    dirty: bool,
    /// Set when the node was detached while it held unsaved writes, so
    /// closing a writer reports the loss instead of success.
    lost: bool,
    open: u32,
    mtime: SystemTime,
}

#[derive(Debug, Clone, Copy)]
struct Handle {
    ino: u64,
    writable: bool,
}

/// Mount state over a store.
pub(super) struct View<S> {
    store: S,
    /// Visible file paths, refreshed after every change.
    files: BTreeSet<String>,
    nodes: HashMap<u64, Node>,
    by_path: HashMap<String, u64>,
    handles: HashMap<u64, Handle>,
    next_ino: u64,
    next_fh: u64,
    epoch: SystemTime,
}

fn errno(code: i32) -> io::Error {
    io::Error::from_raw_os_error(code)
}

fn stale() -> io::Error {
    errno(libc::ESTALE)
}

fn too_large() -> io::Error {
    errno(libc::EFBIG)
}

fn join(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    }
}

fn parent_of(path: &str) -> &str {
    path.rfind('/').and_then(|at| path.get(..at)).unwrap_or("")
}

/// Checks one name the kernel passes for a directory entry.
fn check_name(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.len() > 255
        || name.contains(['/', '\0'])
    {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("unsupported file name {name:?}"),
        ));
    }
    Ok(())
}

fn to_usize(value: u64) -> io::Result<usize> {
    usize::try_from(value).map_err(|_| too_large())
}

impl<S: Store> View<S> {
    pub(super) fn new(store: S) -> Self {
        let epoch = SystemTime::now();
        let mut view = Self {
            store,
            files: BTreeSet::new(),
            nodes: HashMap::new(),
            by_path: HashMap::new(),
            handles: HashMap::new(),
            next_ino: ROOT + 1,
            next_fh: 1,
            epoch,
        };
        view.refresh();
        view.nodes.insert(
            ROOT,
            Node {
                path: Some(String::new()),
                kind: Kind::Dir,
                data: None,
                dirty: false,
                lost: false,
                open: 0,
                mtime: epoch,
            },
        );
        view.by_path.insert(String::new(), ROOT);
        view
    }

    fn refresh(&mut self) {
        self.files = self.store.paths().into_iter().collect();
    }

    fn is_file(&self, path: &str) -> bool {
        self.files.contains(path)
    }

    fn is_dir(&self, path: &str) -> bool {
        if path.is_empty() {
            return true;
        }
        let prefix = format!("{path}/");
        self.files
            .range(prefix.clone()..)
            .next()
            .is_some_and(|file| file.starts_with(&prefix))
    }

    fn kind_of(&self, path: &str) -> Option<Kind> {
        if self.is_file(path) {
            Some(Kind::File)
        } else if self.is_dir(path) {
            Some(Kind::Dir)
        } else {
            None
        }
    }

    /// Detaches a path's inode so a later file at the path gets a new one.
    /// Open handles on the detached inode then fail with `ESTALE`.
    fn detach(&mut self, path: &str) {
        let Some(ino) = self.by_path.remove(path) else {
            return;
        };
        if let Some(node) = self.nodes.get_mut(&ino) {
            node.path = None;
            node.data = None;
            node.lost |= node.dirty;
            node.dirty = false;
            if node.open == 0 {
                self.nodes.remove(&ino);
            }
        }
    }

    /// Returns the inode for a visible path, assigning a new one when needed.
    fn ino_for(&mut self, path: &str, kind: Kind) -> u64 {
        if let Some(&ino) = self.by_path.get(path) {
            if self.nodes.get(&ino).is_some_and(|node| node.kind == kind) {
                return ino;
            }
            self.detach(path);
        }
        let ino = self.next_ino;
        self.next_ino += 1;
        self.nodes.insert(
            ino,
            Node {
                path: Some(path.to_owned()),
                kind,
                data: None,
                dirty: false,
                lost: false,
                open: 0,
                mtime: self.epoch,
            },
        );
        self.by_path.insert(path.to_owned(), ino);
        ino
    }

    /// The current path of a visible inode of the given kind.
    fn path_of(&self, ino: u64) -> io::Result<(String, Kind)> {
        let node = self.nodes.get(&ino).ok_or_else(stale)?;
        let path = node.path.clone().ok_or_else(stale)?;
        let visible = match node.kind {
            Kind::File => self.is_file(&path),
            Kind::Dir => self.is_dir(&path),
        };
        if !visible {
            return Err(match node.kind {
                Kind::File => stale(),
                Kind::Dir => ErrorKind::NotFound.into(),
            });
        }
        Ok((path, node.kind))
    }

    fn dir_path(&self, ino: u64) -> io::Result<String> {
        match self.path_of(ino)? {
            (path, Kind::Dir) => Ok(path),
            (_, Kind::File) => Err(ErrorKind::NotADirectory.into()),
        }
    }

    fn file_path(&self, ino: u64) -> io::Result<String> {
        match self.path_of(ino)? {
            (path, Kind::File) => Ok(path),
            (_, Kind::Dir) => Err(ErrorKind::IsADirectory.into()),
        }
    }

    fn child_path(&self, parent: u64, name: &str) -> io::Result<String> {
        check_name(name)?;
        let dir = self.dir_path(parent)?;
        Ok(join(&dir, name))
    }

    /// Attributes of an inode, without downloading content.
    pub(super) fn getattr(&mut self, ino: u64) -> io::Result<Attr> {
        let (path, kind) = self.path_of(ino)?;
        let node = self.nodes.get(&ino).ok_or_else(stale)?;
        let size = match (kind, &node.data) {
            (Kind::Dir, _) => 0,
            (Kind::File, Some(data)) => data.len() as u64,
            (Kind::File, None) => self.store.size(&path)?,
        };
        Ok(Attr {
            ino,
            kind,
            size,
            mtime: node.mtime,
        })
    }

    pub(super) fn lookup(&mut self, parent: u64, name: &str) -> io::Result<Attr> {
        let path = self.child_path(parent, name)?;
        let kind = self.kind_of(&path).ok_or(ErrorKind::NotFound)?;
        let ino = self.ino_for(&path, kind);
        self.getattr(ino)
    }

    /// Children of a directory in name order, without `.` and `..`.
    pub(super) fn readdir(&mut self, ino: u64) -> io::Result<Vec<DirEntry>> {
        let dir = self.dir_path(ino)?;
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        let mut children: Vec<(String, Kind)> = Vec::new();
        for file in self.files.range(prefix.clone()..) {
            let Some(rest) = file.strip_prefix(&prefix) else {
                break;
            };
            let (name, kind) = match rest.split_once('/') {
                Some((name, _)) => (name, Kind::Dir),
                None => (rest, Kind::File),
            };
            if children.last().is_none_or(|(last, _)| last != name) {
                children.push((name.to_owned(), kind));
            }
        }
        Ok(children
            .into_iter()
            .map(|(name, kind)| {
                let ino = self.ino_for(&join(&dir, &name), kind);
                DirEntry { ino, kind, name }
            })
            .collect())
    }

    fn new_handle(&mut self, ino: u64, writable: bool) -> io::Result<u64> {
        let node = self.nodes.get_mut(&ino).ok_or_else(stale)?;
        node.open += 1;
        let fh = self.next_fh;
        self.next_fh += 1;
        self.handles.insert(fh, Handle { ino, writable });
        Ok(fh)
    }

    pub(super) fn open(&mut self, ino: u64, writable: bool) -> io::Result<u64> {
        self.file_path(ino)?;
        self.new_handle(ino, writable)
    }

    /// Opens a file for writing and truncates it, as `O_TRUNC` asks. When
    /// the truncation fails, the handle is dropped without persisting
    /// anything, so a failed open leaves no handle behind.
    pub(super) fn open_truncated(&mut self, ino: u64) -> io::Result<u64> {
        let fh = self.open(ino, true)?;
        if let Err(error) = self.setattr(ino, Some(fh), Some(0), None) {
            self.drop_handle(fh);
            return Err(error);
        }
        Ok(fh)
    }

    pub(super) fn create(
        &mut self,
        parent: u64,
        name: &str,
        writable: bool,
    ) -> io::Result<(Attr, u64)> {
        let path = self.child_path(parent, name)?;
        if self.kind_of(&path).is_some() {
            return Err(ErrorKind::AlreadyExists.into());
        }
        // An index rename can become visible before its directory sync
        // fails. Reconcile names even when durability is uncertain.
        let created = self.store.write(&path, &[]);
        self.refresh();
        created?;
        if !self.is_file(&path) {
            return Err(io::Error::other("created file is not visible"));
        }
        let ino = self.ino_for(&path, Kind::File);
        let now = SystemTime::now();
        if let Some(node) = self.nodes.get_mut(&ino) {
            node.data = Some(Vec::new());
            node.dirty = false;
            node.mtime = now;
        }
        let fh = self.new_handle(ino, writable)?;
        Ok((self.getattr(ino)?, fh))
    }

    /// Resolves an open handle to its inode, even when the file is gone.
    fn any_handle(&self, ino: u64, fh: u64) -> io::Result<Handle> {
        let handle = *self.handles.get(&fh).ok_or_else(|| errno(libc::EBADF))?;
        if handle.ino != ino {
            return Err(errno(libc::EBADF));
        }
        Ok(handle)
    }

    /// Resolves an open handle to its inode, refusing stale handles.
    fn handle(&self, ino: u64, fh: u64) -> io::Result<Handle> {
        let handle = self.any_handle(ino, fh)?;
        self.file_path(ino)?;
        Ok(handle)
    }

    /// Loads a file's content into its node and returns it.
    fn load(&mut self, ino: u64) -> io::Result<&mut Vec<u8>> {
        let path = self.file_path(ino)?;
        let node = self.nodes.get(&ino).ok_or_else(stale)?;
        if node.data.is_none() {
            let bytes = self.store.read(&path)?;
            if bytes.len() as u64 > MAX_FILE_SIZE {
                return Err(too_large());
            }
            if let Some(node) = self.nodes.get_mut(&ino) {
                node.data = Some(bytes);
            }
        }
        self.nodes
            .get_mut(&ino)
            .and_then(|node| node.data.as_mut())
            .ok_or_else(stale)
    }

    pub(super) fn read(
        &mut self,
        ino: u64,
        fh: u64,
        offset: i64,
        size: u32,
    ) -> io::Result<Vec<u8>> {
        self.handle(ino, fh)?;
        let offset = u64::try_from(offset).map_err(|_| ErrorKind::InvalidInput)?;
        let data = self.load(ino)?;
        let len = data.len() as u64;
        let start = to_usize(offset.min(len))?;
        let end = to_usize(offset.saturating_add(u64::from(size)).min(len))?;
        Ok(data.get(start..end).unwrap_or_default().to_vec())
    }

    pub(super) fn write(
        &mut self,
        ino: u64,
        fh: u64,
        offset: i64,
        bytes: &[u8],
    ) -> io::Result<u32> {
        let handle = self.handle(ino, fh)?;
        if !handle.writable {
            return Err(errno(libc::EBADF));
        }
        let offset = u64::try_from(offset).map_err(|_| ErrorKind::InvalidInput)?;
        let written = u32::try_from(bytes.len()).map_err(|_| ErrorKind::InvalidInput)?;
        let end = offset
            .checked_add(u64::from(written))
            .filter(|end| *end <= MAX_FILE_SIZE)
            .ok_or_else(too_large)?;
        let (start, end) = (to_usize(offset)?, to_usize(end)?);
        let data = self.load(ino)?;
        if data.len() < end {
            data.resize(end, 0);
        }
        data.get_mut(start..end)
            .ok_or_else(|| io::Error::other("write range out of buffer"))?
            .copy_from_slice(bytes);
        if let Some(node) = self.nodes.get_mut(&ino) {
            node.dirty = true;
            node.mtime = SystemTime::now();
        }
        Ok(written)
    }

    /// Persists unsaved writes of an inode, if any.
    fn persist(&mut self, ino: u64) -> io::Result<()> {
        let Some(node) = self.nodes.get(&ino) else {
            return Ok(());
        };
        if !node.dirty {
            return Ok(());
        }
        let path = self.file_path(ino)?;
        let data = self
            .nodes
            .get(&ino)
            .and_then(|node| node.data.as_deref())
            .ok_or_else(stale)?;
        // A failed write may still have become visible, so names follow
        // the store either way. The buffer stays dirty in both cases: it
        // holds either unsaved writes or the visible content whose
        // durability a later flush retries.
        let written = self.store.write(&path, data);
        self.refresh();
        written?;
        if let Some(node) = self.nodes.get_mut(&ino) {
            node.dirty = false;
        }
        Ok(())
    }

    /// Persists what a handle wrote. Read-only handles persist nothing,
    /// not even another writer's buffered edits. A handle on a detached
    /// file has nothing to persist and only fails when unsaved writes were
    /// lost with the file.
    fn settle(&mut self, handle: Handle) -> io::Result<()> {
        if !handle.writable {
            return Ok(());
        }
        let Some(node) = self.nodes.get(&handle.ino) else {
            return Err(stale());
        };
        if node.path.is_none() {
            return if node.lost { Err(stale()) } else { Ok(()) };
        }
        self.persist(handle.ino)
    }

    pub(super) fn flush(&mut self, ino: u64, fh: u64) -> io::Result<()> {
        let handle = self.any_handle(ino, fh)?;
        self.settle(handle)
    }

    /// Forgets a handle without persisting anything.
    fn drop_handle(&mut self, fh: u64) -> Option<Handle> {
        let handle = self.handles.remove(&fh)?;
        if let Some(node) = self.nodes.get_mut(&handle.ino) {
            node.open = node.open.saturating_sub(1);
            if node.open == 0 {
                if node.path.is_none() {
                    self.nodes.remove(&handle.ino);
                } else if !node.dirty {
                    node.data = None;
                }
            }
        }
        Some(handle)
    }

    pub(super) fn release(&mut self, ino: u64, fh: u64) -> io::Result<()> {
        let handle = self.any_handle(ino, fh)?;
        let saved = self.settle(handle);
        self.drop_handle(fh);
        saved
    }

    /// Persists every unsaved write; used when the mount ends.
    pub(super) fn flush_all(&mut self) -> io::Result<()> {
        let mut dirty: Vec<u64> = self
            .nodes
            .iter()
            .filter(|(_, node)| node.dirty)
            .map(|(ino, _)| *ino)
            .collect();
        dirty.sort_unstable();
        let mut first = None;
        for ino in dirty {
            if let Err(error) = self.persist(ino) {
                first.get_or_insert(error);
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// Changes the size or modification time of an inode.
    pub(super) fn setattr(
        &mut self,
        ino: u64,
        fh: Option<u64>,
        size: Option<u64>,
        mtime: Option<SystemTime>,
    ) -> io::Result<Attr> {
        if let Some(fh) = fh {
            self.handle(ino, fh)?;
        }
        if let Some(size) = size {
            if size > MAX_FILE_SIZE {
                return Err(too_large());
            }
            self.resize(ino, size)?;
        }
        if let Some(mtime) = mtime {
            self.path_of(ino)?;
            if let Some(node) = self.nodes.get_mut(&ino) {
                node.mtime = mtime;
            }
        }
        self.getattr(ino)
    }

    /// Resizes a file and persists the result. The node changes only once
    /// the store shows the new content: a write that fails before the
    /// index switch leaves the previous content and any unsaved writes in
    /// place, while one installed before its sync failed keeps the new
    /// content as a dirty buffer, so reads match the store and a later
    /// flush retries the sync.
    fn resize(&mut self, ino: u64, size: u64) -> io::Result<()> {
        let path = self.file_path(ino)?;
        let len = to_usize(size)?;
        let loaded = self.nodes.get(&ino).ok_or_else(stale)?.data.as_ref();
        let resized =
            match loaded.map(|data| data.get(..len.min(data.len())).unwrap_or_default().to_vec()) {
                Some(mut resized) => {
                    resized.resize(len, 0);
                    resized
                }
                None if len == 0 => Vec::new(),
                None if self.store.size(&path)? == size => {
                    if let Some(node) = self.nodes.get_mut(&ino) {
                        node.mtime = SystemTime::now();
                    }
                    return Ok(());
                }
                None => {
                    let mut resized = self.store.read(&path)?;
                    if resized.len() as u64 > MAX_FILE_SIZE {
                        return Err(too_large());
                    }
                    resized.resize(len, 0);
                    resized
                }
            };
        // The resized bytes may already be on disk while the open file
        // has newer unsaved edits. Only an index switch proves installation.
        let before = self.store.index_generation();
        let written = self.store.write(&path, &resized);
        self.refresh();
        let installed = written.is_ok() || self.store.index_generation() != before;
        if installed {
            if let Some(node) = self.nodes.get_mut(&ino) {
                node.dirty = written.is_err();
                node.data = (node.dirty || node.open > 0).then_some(resized);
                node.mtime = SystemTime::now();
            }
        }
        written
    }

    pub(super) fn unlink(&mut self, parent: u64, name: &str) -> io::Result<()> {
        let path = self.child_path(parent, name)?;
        match self.kind_of(&path) {
            None => return Err(ErrorKind::NotFound.into()),
            Some(Kind::Dir) => return Err(ErrorKind::IsADirectory.into()),
            Some(Kind::File) => {}
        }
        let deleted = self.store.delete(&path);
        self.refresh();
        if !self.is_file(&path) {
            self.detach(&path);
        }
        deleted
    }

    pub(super) fn rename(
        &mut self,
        parent: u64,
        name: &str,
        new_parent: u64,
        new_name: &str,
        flags: u32,
    ) -> io::Result<()> {
        if flags & !RENAME_NOREPLACE != 0 {
            return Err(ErrorKind::InvalidInput.into());
        }
        let from = self.child_path(parent, name)?;
        let to = self.child_path(new_parent, new_name)?;
        match self.kind_of(&from) {
            None => return Err(ErrorKind::NotFound.into()),
            Some(Kind::Dir) => return Err(errno(libc::EOPNOTSUPP)),
            Some(Kind::File) => {}
        }
        match self.kind_of(&to) {
            Some(_) if flags & RENAME_NOREPLACE != 0 => {
                return Err(ErrorKind::AlreadyExists.into());
            }
            Some(Kind::Dir) => return Err(ErrorKind::IsADirectory.into()),
            Some(Kind::File) | None => {}
        }
        if from == to {
            return Ok(());
        }
        let from_ino = self.ino_for(&from, Kind::File);
        self.persist(from_ino)?;
        let moved = self.store.rename(&from, &to);
        self.refresh();
        if self.is_file(&from) {
            return moved;
        }
        self.detach(&to);
        self.by_path.remove(&from);
        self.by_path.insert(to.clone(), from_ino);
        if let Some(node) = self.nodes.get_mut(&from_ino) {
            node.path = Some(to);
        }
        moved
    }

    /// The parent inode of a directory, for `..` entries.
    pub(super) fn parent_ino(&mut self, ino: u64) -> io::Result<u64> {
        let dir = self.dir_path(ino)?;
        if dir.is_empty() {
            return Ok(ROOT);
        }
        let parent = parent_of(&dir).to_owned();
        Ok(self.ino_for(&parent, Kind::Dir))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    #[derive(Default)]
    struct Fake {
        files: BTreeMap<String, Vec<u8>>,
        /// Paths whose content is only remote.
        remote: BTreeSet<String>,
        offline: bool,
        reads: std::cell::Cell<usize>,
        fail_writes: bool,
        fail_after_install: bool,
        /// Write attempts, failed ones included.
        writes: usize,
        generation: u64,
    }

    impl Fake {
        fn barrier(&self) -> io::Result<()> {
            if self.fail_after_install {
                return Err(io::Error::other("injected final directory sync failure"));
            }
            Ok(())
        }
        fn with(files: &[(&str, &str)]) -> Self {
            Self {
                files: files
                    .iter()
                    .map(|(path, data)| ((*path).to_owned(), data.as_bytes().to_vec()))
                    .collect(),
                ..Self::default()
            }
        }
    }

    impl Store for Fake {
        fn index_generation(&self) -> u64 {
            self.generation
        }
        fn paths(&self) -> Vec<String> {
            self.files.keys().cloned().collect()
        }
        fn size(&self, path: &str) -> io::Result<u64> {
            Ok(self.files.get(path).ok_or(ErrorKind::NotFound)?.len() as u64)
        }
        fn read(&self, path: &str) -> io::Result<Vec<u8>> {
            self.reads.set(self.reads.get() + 1);
            if self.offline && self.remote.contains(path) {
                return Err(ErrorKind::NotConnected.into());
            }
            Ok(self.files.get(path).ok_or(ErrorKind::NotFound)?.clone())
        }
        fn write(&mut self, path: &str, bytes: &[u8]) -> io::Result<()> {
            self.writes += 1;
            if self.fail_writes {
                return Err(ErrorKind::StorageFull.into());
            }
            let ancestor_is_file = path
                .match_indices('/')
                .any(|(at, _)| path.get(..at).is_some_and(|p| self.files.contains_key(p)));
            if ancestor_is_file {
                return Err(ErrorKind::NotADirectory.into());
            }
            self.remote.remove(path);
            self.files.insert(path.to_owned(), bytes.to_vec());
            self.generation += 1;
            self.barrier()
        }
        fn delete(&mut self, path: &str) -> io::Result<()> {
            self.files.remove(path).ok_or(ErrorKind::NotFound)?;
            self.barrier()
        }
        fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
            let bytes = self.files.remove(from).ok_or(ErrorKind::NotFound)?;
            self.files.insert(to.to_owned(), bytes);
            self.barrier()
        }
    }

    fn names(view: &mut View<Fake>, ino: u64) -> io::Result<Vec<(String, Kind)>> {
        Ok(view
            .readdir(ino)?
            .into_iter()
            .map(|entry| (entry.name, entry.kind))
            .collect())
    }

    #[test]
    fn lists_implicit_directories_without_downloading() -> io::Result<()> {
        let mut view = View::new(Fake::with(&[
            ("README.md", "hi"),
            ("src/lib.rs", "lib"),
            ("src/fuse/view.rs", "view"),
            ("srcx", "x"),
        ]));
        assert_eq!(
            names(&mut view, ROOT)?,
            vec![
                ("README.md".to_owned(), Kind::File),
                ("src".to_owned(), Kind::Dir),
                ("srcx".to_owned(), Kind::File)
            ]
        );
        let src = view.lookup(ROOT, "src")?;
        assert_eq!(src.kind, Kind::Dir);
        assert_eq!(
            names(&mut view, src.ino)?,
            vec![
                ("fuse".to_owned(), Kind::Dir),
                ("lib.rs".to_owned(), Kind::File)
            ]
        );
        let fuse = view.lookup(src.ino, "fuse")?;
        assert_eq!(view.parent_ino(fuse.ino)?, src.ino);
        assert_eq!(view.parent_ino(src.ino)?, ROOT);
        let file = view.lookup(fuse.ino, "view.rs")?;
        assert_eq!((file.kind, file.size), (Kind::File, 4));
        assert_eq!(view.store.reads.get(), 0);
        assert_eq!(
            view.lookup(ROOT, "missing").map_err(|e| e.kind()),
            Err(ErrorKind::NotFound)
        );
        assert_eq!(
            view.readdir(file.ino).map_err(|e| e.kind()),
            Err(ErrorKind::NotADirectory)
        );
        assert_eq!(
            view.lookup(ROOT, "..").map_err(|e| e.kind()),
            Err(ErrorKind::InvalidInput)
        );
        Ok(())
    }

    #[test]
    fn offline_read_is_distinct_from_missing() -> io::Result<()> {
        let mut fake = Fake::with(&[("a", "remote bytes")]);
        fake.remote.insert("a".to_owned());
        fake.offline = true;
        let mut view = View::new(fake);
        let a = view.lookup(ROOT, "a")?;
        assert_eq!(a.size, 12);
        let fh = view.open(a.ino, false)?;
        let error = view.read(a.ino, fh, 0, 10).err().map(|e| e.kind());
        assert_eq!(error, Some(ErrorKind::NotConnected));
        view.release(a.ino, fh)?;
        Ok(())
    }

    #[test]
    fn offset_writes_and_truncate() -> io::Result<()> {
        let mut view = View::new(Fake::with(&[("a", "hello world")]));
        let a = view.lookup(ROOT, "a")?;
        let fh = view.open(a.ino, true)?;
        assert_eq!(view.write(a.ino, fh, 6, b"there")?, 5);
        assert_eq!(view.write(a.ino, fh, 14, b"!")?, 1);
        assert_eq!(view.read(a.ino, fh, 0, 100)?, b"hello there\0\0\0!");
        assert_eq!(view.read(a.ino, fh, 100, 10)?, b"");
        assert_eq!(view.getattr(a.ino)?.size, 15);
        // Not yet persisted until flush.
        assert_eq!(view.store.files.get("a").map(Vec::len), Some(11));
        view.flush(a.ino, fh)?;
        assert_eq!(
            view.store.files.get("a").map(Vec::as_slice),
            Some(&b"hello there\0\0\0!"[..])
        );
        assert_eq!(view.setattr(a.ino, Some(fh), Some(5), None)?.size, 5);
        assert_eq!(
            view.store.files.get("a").map(Vec::as_slice),
            Some(&b"hello"[..])
        );
        view.release(a.ino, fh)?;
        assert_eq!(view.setattr(a.ino, None, Some(0), None)?.size, 0);
        assert_eq!(view.store.files.get("a").map(Vec::len), Some(0));
        Ok(())
    }

    #[test]
    fn truncate_to_zero_works_offline() -> io::Result<()> {
        let mut fake = Fake::with(&[("a", "remote")]);
        fake.remote.insert("a".to_owned());
        fake.offline = true;
        let mut view = View::new(fake);
        let a = view.lookup(ROOT, "a")?;
        let fh = view.open(a.ino, true)?;
        view.setattr(a.ino, Some(fh), Some(0), None)?;
        view.write(a.ino, fh, 0, b"new")?;
        view.release(a.ino, fh)?;
        assert_eq!(
            view.store.files.get("a").map(Vec::as_slice),
            Some(&b"new"[..])
        );
        assert_eq!(view.store.reads.get(), 0);
        Ok(())
    }

    #[test]
    fn rejects_unsafe_offsets_and_sizes() -> io::Result<()> {
        let mut view = View::new(Fake::with(&[("a", "x")]));
        let a = view.lookup(ROOT, "a")?;
        let fh = view.open(a.ino, true)?;
        let code = |r: io::Result<u32>| r.err().and_then(|e| e.raw_os_error().or(Some(-1)));
        assert_eq!(code(view.write(a.ino, fh, -1, b"x")), Some(-1));
        assert_eq!(
            view.write(a.ino, fh, -1, b"x").map_err(|e| e.kind()),
            Err(ErrorKind::InvalidInput)
        );
        let at_limit = i64::try_from(MAX_FILE_SIZE).map_err(|_| ErrorKind::InvalidInput)?;
        assert_eq!(
            code(view.write(a.ino, fh, at_limit, b"x")),
            Some(libc::EFBIG)
        );
        assert_eq!(
            code(view.write(a.ino, fh, i64::MAX, b"x")),
            Some(libc::EFBIG)
        );
        assert_eq!(
            view.setattr(a.ino, None, Some(MAX_FILE_SIZE + 1), None)
                .err()
                .and_then(|e| e.raw_os_error()),
            Some(libc::EFBIG)
        );
        assert!(view.read(a.ino, fh, -5, 1).is_err());
        let ro = view.open(a.ino, false)?;
        assert_eq!(code(view.write(a.ino, ro, 0, b"x")), Some(libc::EBADF));
        Ok(())
    }

    #[test]
    fn editor_save_replaces_target_atomically() -> io::Result<()> {
        let mut view = View::new(Fake::with(&[("dir/file.txt", "old")]));
        let dir = view.lookup(ROOT, "dir")?;
        let target = view.lookup(dir.ino, "file.txt")?;
        let reader = view.open(target.ino, false)?;
        let (tmp, fh) = view.create(dir.ino, ".file.txt.swp", true)?;
        view.write(tmp.ino, fh, 0, b"new content")?;
        view.flush(tmp.ino, fh)?;
        view.rename(dir.ino, ".file.txt.swp", dir.ino, "file.txt", 0)?;
        // The handle still writes the renamed file, not a stale path.
        view.write(tmp.ino, fh, 0, b"NEW")?;
        view.release(tmp.ino, fh)?;
        assert_eq!(
            view.store.files.get("dir/file.txt").map(Vec::as_slice),
            Some(&b"NEW content"[..])
        );
        assert!(!view.store.files.contains_key("dir/.file.txt.swp"));
        // The replaced file's open handle is stale, not silently redirected.
        assert_eq!(
            view.read(target.ino, reader, 0, 10)
                .err()
                .and_then(|e| e.raw_os_error()),
            Some(libc::ESTALE)
        );
        view.release(target.ino, reader)?;
        // The new file has the renamed inode; the old inode is gone.
        let now = view.lookup(dir.ino, "file.txt")?;
        assert_eq!(now.ino, tmp.ino);
        assert_ne!(now.ino, target.ino);
        assert!(view.getattr(target.ino).is_err());
        Ok(())
    }

    #[test]
    fn rename_flags_and_type_mismatches() -> io::Result<()> {
        let mut view = View::new(Fake::with(&[("a", "1"), ("b", "2"), ("d/x", "3")]));
        let raw = |r: io::Result<()>| r.err().map(|e| (e.kind(), e.raw_os_error()));
        assert_eq!(
            raw(view.rename(ROOT, "a", ROOT, "b", RENAME_NOREPLACE)),
            Some((ErrorKind::AlreadyExists, None))
        );
        assert_eq!(
            raw(view.rename(ROOT, "a", ROOT, "b", 2)),
            Some((ErrorKind::InvalidInput, None))
        );
        assert_eq!(
            raw(view.rename(ROOT, "a", ROOT, "d", 0)),
            Some((ErrorKind::IsADirectory, None))
        );
        assert_eq!(
            raw(view.rename(ROOT, "d", ROOT, "e", 0)).and_then(|(_, code)| code),
            Some(libc::EOPNOTSUPP)
        );
        assert_eq!(
            raw(view.rename(ROOT, "zz", ROOT, "e", 0)),
            Some((ErrorKind::NotFound, None))
        );
        let a = view.lookup(ROOT, "a")?;
        assert_eq!(
            raw(view.rename(a.ino, "x", ROOT, "e", 0)),
            Some((ErrorKind::NotADirectory, None))
        );
        view.rename(ROOT, "a", ROOT, "a", 0)?;
        // Moving the last file out of a directory makes the directory vanish.
        let d = view.lookup(ROOT, "d")?;
        view.rename(d.ino, "x", ROOT, "x", 0)?;
        assert_eq!(
            view.getattr(d.ino).map_err(|e| e.kind()),
            Err(ErrorKind::NotFound)
        );
        assert_eq!(view.lookup(ROOT, "x")?.size, 1);
        Ok(())
    }

    #[test]
    fn unlinked_inodes_are_never_reused() -> io::Result<()> {
        let mut view = View::new(Fake::with(&[("a", "first")]));
        let first = view.lookup(ROOT, "a")?;
        let fh = view.open(first.ino, true)?;
        view.unlink(ROOT, "a")?;
        assert_eq!(
            view.write(first.ino, fh, 0, b"x")
                .err()
                .and_then(|e| e.raw_os_error()),
            Some(libc::ESTALE)
        );
        assert_eq!(
            view.lookup(ROOT, "a").map_err(|e| e.kind()),
            Err(ErrorKind::NotFound)
        );
        let (second, fh2) = view.create(ROOT, "a", true)?;
        assert_ne!(second.ino, first.ino);
        assert_eq!(second.size, 0);
        assert_eq!(view.read(second.ino, fh2, 0, 10)?, b"");
        // A stale handle cannot reach the new file through the old inode.
        assert!(view.read(second.ino, fh, 0, 10).is_err());
        view.release(first.ino, fh)?;
        view.release(second.ino, fh2)?;
        assert_eq!(
            view.unlink(ROOT, "missing").map_err(|e| e.kind()),
            Err(ErrorKind::NotFound)
        );
        Ok(())
    }

    #[test]
    fn create_rejects_collisions() -> io::Result<()> {
        let mut view = View::new(Fake::with(&[("a", "1"), ("d/x", "2")]));
        let kind = |r: io::Result<(Attr, u64)>| r.err().map(|e| e.kind());
        assert_eq!(
            kind(view.create(ROOT, "a", true)),
            Some(ErrorKind::AlreadyExists)
        );
        assert_eq!(
            kind(view.create(ROOT, "d", true)),
            Some(ErrorKind::AlreadyExists)
        );
        let a = view.lookup(ROOT, "a")?;
        assert_eq!(
            kind(view.create(a.ino, "b", true)),
            Some(ErrorKind::NotADirectory)
        );
        let d = view.lookup(ROOT, "d")?;
        assert_eq!(
            view.unlink(ROOT, "d").map_err(|e| e.kind()),
            Err(ErrorKind::IsADirectory)
        );
        let (y, fh) = view.create(d.ino, "y", true)?;
        view.release(y.ino, fh)?;
        assert_eq!(view.store.files.get("d/y").map(Vec::len), Some(0));
        Ok(())
    }

    #[test]
    fn failed_persistence_keeps_writes_pending() -> io::Result<()> {
        let mut view = View::new(Fake::with(&[("a", "old")]));
        let a = view.lookup(ROOT, "a")?;
        let fh = view.open(a.ino, true)?;
        view.write(a.ino, fh, 0, b"new")?;
        view.store.fail_writes = true;
        assert_eq!(
            view.flush(a.ino, fh).map_err(|e| e.kind()),
            Err(ErrorKind::StorageFull)
        );
        assert_eq!(
            view.store.files.get("a").map(Vec::as_slice),
            Some(&b"old"[..])
        );
        assert!(view.release(a.ino, fh).is_err());
        view.store.fail_writes = false;
        view.flush_all()?;
        assert_eq!(
            view.store.files.get("a").map(Vec::as_slice),
            Some(&b"new"[..])
        );
        Ok(())
    }

    #[test]
    fn clean_content_is_dropped_after_close() -> io::Result<()> {
        let mut view = View::new(Fake::with(&[("a", "abc")]));
        let a = view.lookup(ROOT, "a")?;
        let fh = view.open(a.ino, false)?;
        assert_eq!(view.read(a.ino, fh, 1, 1)?, b"b");
        assert_eq!(view.read(a.ino, fh, 2, 1)?, b"c");
        assert_eq!(view.store.reads.get(), 1);
        view.release(a.ino, fh)?;
        assert!(
            view.nodes
                .get(&a.ino)
                .is_some_and(|node| node.data.is_none())
        );
        assert_eq!(
            view.release(a.ino, fh).err().and_then(|e| e.raw_os_error()),
            Some(libc::EBADF)
        );
        Ok(())
    }

    #[test]
    fn visible_names_survive_a_lost_durability_confirmation() -> io::Result<()> {
        let mut view = View::new(Fake::with(&[("a", "original"), ("b", "old")]));
        let first = view.lookup(ROOT, "a")?;
        let old = view.lookup(ROOT, "b")?;
        let fh = view.open(old.ino, true)?;
        view.store.fail_after_install = true;
        assert!(view.rename(ROOT, "a", ROOT, "b", 0).is_err());
        assert_eq!(view.lookup(ROOT, "b")?.ino, first.ino);
        assert!(view.write(old.ino, fh, 0, b"wrong").is_err());
        view.release(old.ino, fh)?;
        assert!(view.unlink(ROOT, "b").is_err());
        assert!(view.lookup(ROOT, "b").is_err());
        assert!(view.create(ROOT, "b", true).is_err());
        assert_ne!(view.lookup(ROOT, "b")?.ino, first.ino);
        Ok(())
    }
    fn stored(view: &View<Fake>, path: &str) -> Option<Vec<u8>> {
        view.store.files.get(path).cloned()
    }

    fn os_error<T>(result: io::Result<T>) -> Option<i32> {
        result.err().and_then(|e| e.raw_os_error())
    }

    #[test]
    fn failed_truncate_keeps_previous_content() -> io::Result<()> {
        // Shrink, grow and zero, each from a clean unloaded file, a clean
        // loaded file and a file with unsaved writes.
        for size in [0, 2, 9] {
            for state in ["unloaded", "loaded", "dirty"] {
                let mut view = View::new(Fake::with(&[("a", "hello")]));
                let a = view.lookup(ROOT, "a")?;
                let fh = view.open(a.ino, true)?;
                let expected: &[u8] = match state {
                    "unloaded" => b"hello",
                    "loaded" => {
                        view.read(a.ino, fh, 0, 1)?;
                        b"hello"
                    }
                    _ => {
                        view.write(a.ino, fh, 0, b"J")?;
                        b"Jello"
                    }
                };
                view.store.fail_writes = true;
                assert_eq!(
                    view.setattr(a.ino, Some(fh), Some(size), None)
                        .map_err(|e| e.kind())
                        .err(),
                    Some(ErrorKind::StorageFull),
                    "{state} to {size}"
                );
                assert_eq!(stored(&view, "a").as_deref(), Some(&b"hello"[..]));
                assert_eq!(view.getattr(a.ino)?.size, 5, "{state} to {size}");
                assert_eq!(view.read(a.ino, fh, 0, 100)?, expected, "{state} to {size}");
                view.store.fail_writes = false;
                view.release(a.ino, fh)?;
                view.flush_all()?;
                // The failed size is never persisted later.
                assert_eq!(stored(&view, "a").as_deref(), Some(expected));
            }
        }
        Ok(())
    }

    #[test]
    fn failed_resize_back_to_saved_bytes_preserves_the_dirty_suffix() -> io::Result<()> {
        let mut view = View::new(Fake::with(&[("a", "original")]));
        let a = view.lookup(ROOT, "a")?;
        let fh = view.open(a.ino, true)?;
        view.write(a.ino, fh, 8, b"+draft")?;
        view.store.fail_writes = true;
        assert!(view.setattr(a.ino, Some(fh), Some(8), None).is_err());
        assert_eq!(view.read(a.ino, fh, 0, 100)?, b"original+draft");
        view.store.fail_writes = false;
        view.release(a.ino, fh)?;
        assert_eq!(stored(&view, "a"), Some(b"original+draft".to_vec()));
        Ok(())
    }

    #[test]
    fn failed_path_truncate_leaves_closed_file_alone() -> io::Result<()> {
        let mut view = View::new(Fake::with(&[("a", "hello")]));
        let a = view.lookup(ROOT, "a")?;
        view.store.fail_writes = true;
        assert!(view.setattr(a.ino, None, Some(0), None).is_err());
        assert!(view.setattr(a.ino, None, Some(2), None).is_err());
        view.store.fail_writes = false;
        assert!(
            view.nodes
                .get(&a.ino)
                .is_some_and(|node| node.data.is_none() && !node.dirty)
        );
        let writes = view.store.writes;
        view.flush_all()?;
        assert_eq!(view.store.writes, writes);
        assert_eq!(view.getattr(a.ino)?.size, 5);
        Ok(())
    }

    #[test]
    fn truncate_installed_before_failed_sync_reads_and_retries() -> io::Result<()> {
        for size in [0, 2, 9] {
            let mut view = View::new(Fake::with(&[("a", "hello")]));
            let a = view.lookup(ROOT, "a")?;
            view.store.fail_after_install = true;
            assert!(view.setattr(a.ino, None, Some(size), None).is_err());
            let mut expected = b"hello".to_vec();
            expected.resize(to_usize(size)?, 0);
            // The change is visible, and the view agrees with the store.
            assert_eq!(stored(&view, "a"), Some(expected.clone()));
            assert_eq!(view.getattr(a.ino)?.size, size);
            let fh = view.open(a.ino, false)?;
            assert_eq!(view.read(a.ino, fh, 0, 100)?, expected);
            view.release(a.ino, fh)?;
            // The buffer stays dirty so a later flush retries the sync.
            assert!(view.nodes.get(&a.ino).is_some_and(|node| node.dirty));
            assert!(view.flush_all().is_err());
            view.store.fail_after_install = false;
            view.flush_all()?;
            assert!(view.nodes.get(&a.ino).is_some_and(|node| !node.dirty));
            assert_eq!(stored(&view, "a"), Some(expected));
        }
        Ok(())
    }

    #[test]
    fn failed_open_truncate_leaves_no_handle() -> io::Result<()> {
        let mut view = View::new(Fake::with(&[("a", "hello")]));
        let a = view.lookup(ROOT, "a")?;
        view.store.fail_writes = true;
        assert!(view.open_truncated(a.ino).is_err());
        assert!(view.handles.is_empty());
        assert!(
            view.nodes
                .get(&a.ino)
                .is_some_and(|node| node.open == 0 && !node.dirty && node.data.is_none())
        );
        view.store.fail_writes = false;
        let writes = view.store.writes;
        view.flush_all()?;
        assert_eq!(view.store.writes, writes);
        assert_eq!(stored(&view, "a").as_deref(), Some(&b"hello"[..]));

        // Another writer's unsaved edits survive the failed truncation.
        let fh = view.open(a.ino, true)?;
        view.write(a.ino, fh, 0, b"J")?;
        view.store.fail_writes = true;
        assert!(view.open_truncated(a.ino).is_err());
        assert_eq!(view.handles.len(), 1);
        assert!(view.nodes.get(&a.ino).is_some_and(|node| node.open == 1));
        view.store.fail_writes = false;
        view.release(a.ino, fh)?;
        assert_eq!(stored(&view, "a").as_deref(), Some(&b"Jello"[..]));

        // A truncation installed before its sync failed still fails the
        // open and drops the handle; only the durability retry remains.
        view.store.fail_after_install = true;
        assert!(view.open_truncated(a.ino).is_err());
        assert!(view.handles.is_empty());
        assert_eq!(stored(&view, "a").as_deref(), Some(&b""[..]));
        view.store.fail_after_install = false;
        view.flush_all()?;
        assert_eq!(stored(&view, "a").as_deref(), Some(&b""[..]));

        let fh = view.open_truncated(a.ino)?;
        view.write(a.ino, fh, 0, b"ok")?;
        view.release(a.ino, fh)?;
        assert_eq!(stored(&view, "a").as_deref(), Some(&b"ok"[..]));
        Ok(())
    }

    #[test]
    fn clean_handles_close_after_unlink_or_replacement() -> io::Result<()> {
        let mut view = View::new(Fake::with(&[("a", "one"), ("b", "two"), ("c", "three")]));
        let a = view.lookup(ROOT, "a")?;
        let b = view.lookup(ROOT, "b")?;
        let reader = view.open(a.ino, false)?;
        assert_eq!(view.read(a.ino, reader, 0, 10)?, b"one");
        let writer = view.open(a.ino, true)?;
        view.write(a.ino, writer, 0, b"ONE")?;
        view.flush(a.ino, writer)?;
        let replaced = view.open(b.ino, false)?;
        view.unlink(ROOT, "a")?;
        view.rename(ROOT, "c", ROOT, "b", 0)?;
        assert_eq!(
            os_error(view.read(a.ino, reader, 0, 10)),
            Some(libc::ESTALE)
        );
        assert_eq!(
            os_error(view.read(b.ino, replaced, 0, 10)),
            Some(libc::ESTALE)
        );
        view.flush(a.ino, reader)?;
        view.release(a.ino, reader)?;
        view.flush(a.ino, writer)?;
        view.release(a.ino, writer)?;
        view.flush(b.ino, replaced)?;
        view.release(b.ino, replaced)?;
        assert!(view.handles.is_empty());
        assert!(!view.nodes.contains_key(&a.ino));
        assert!(!view.nodes.contains_key(&b.ino));
        Ok(())
    }

    #[test]
    fn writer_with_lost_writes_reports_on_close() -> io::Result<()> {
        let mut view = View::new(Fake::with(&[("a", "one")]));
        let a = view.lookup(ROOT, "a")?;
        let writer = view.open(a.ino, true)?;
        let reader = view.open(a.ino, false)?;
        view.write(a.ino, writer, 0, b"unsaved")?;
        view.unlink(ROOT, "a")?;
        view.flush(a.ino, reader)?;
        view.release(a.ino, reader)?;
        assert_eq!(os_error(view.flush(a.ino, writer)), Some(libc::ESTALE));
        assert_eq!(os_error(view.release(a.ino, writer)), Some(libc::ESTALE));
        assert!(view.handles.is_empty());
        assert!(!view.nodes.contains_key(&a.ino));
        assert!(!view.store.files.contains_key("a"));
        Ok(())
    }

    #[test]
    fn mismatched_release_leaves_the_handle_and_pending_writes_alone() -> io::Result<()> {
        let mut view = View::new(Fake::with(&[("a", "first"), ("b", "second")]));
        let a = view.lookup(ROOT, "a")?;
        let b = view.lookup(ROOT, "b")?;
        let fh = view.open(a.ino, true)?;
        view.write(a.ino, fh, 0, b"draft")?;
        assert_eq!(
            view.release(b.ino, fh).err().and_then(|e| e.raw_os_error()),
            Some(libc::EBADF)
        );
        assert_eq!(view.store.writes, 0);
        view.release(a.ino, fh)?;
        assert_eq!(stored(&view, "a"), Some(b"draft".to_vec()));
        Ok(())
    }

    #[test]
    fn readers_never_persist_another_writers_edits() -> io::Result<()> {
        let mut view = View::new(Fake::with(&[("a", "old")]));
        let a = view.lookup(ROOT, "a")?;
        let writer = view.open(a.ino, true)?;
        let reader = view.open(a.ino, false)?;
        view.write(a.ino, writer, 0, b"new")?;
        view.flush(a.ino, reader)?;
        view.release(a.ino, reader)?;
        assert_eq!(stored(&view, "a").as_deref(), Some(&b"old"[..]));
        assert_eq!(view.store.writes, 0);
        view.flush(a.ino, writer)?;
        assert_eq!(stored(&view, "a").as_deref(), Some(&b"new"[..]));
        view.release(a.ino, writer)?;
        Ok(())
    }
}
