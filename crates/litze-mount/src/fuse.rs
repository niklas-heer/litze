//! Linux FUSE mount of a [`Workspace`](crate::Workspace).
//!
//! Regular files map to workspace paths; directories exist implicitly while
//! they contain a file. Listing and `stat` never download content. Reads
//! fetch a file's content once per open, writes buffer the whole file and
//! persist it on `flush`, `fsync`, `close`, truncation and rename. All I/O
//! bypasses the kernel page cache so every read sees the current state.

mod view;

use std::cell::RefCell;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use fuser::consts::FOPEN_DIRECT_IO;
use fuser::{
    FileAttr, FileType, Filesystem, MountOption, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory,
    ReplyEmpty, ReplyEntry, ReplyOpen, ReplyStatfs, ReplyWrite, Request, TimeOrNow,
};

use view::{Attr, Kind, View};

/// Attribute and entry lifetime in the kernel. Zero keeps the kernel from
/// answering from stale metadata after a change made through another path.
const TTL: Duration = Duration::ZERO;
const FILE_MODE: u16 = 0o600;
const DIR_MODE: u16 = 0o700;
const BLOCK_SIZE: u32 = 4096;

/// Mounts `workspace` at `mountpoint` and serves it until it is unmounted
/// with `fusermount3 -u`.
///
/// The mountpoint must be an empty directory. Files are private to the user
/// who owns the mountpoint. Directories cannot be created, removed or
/// renamed; they appear while they contain files.
///
/// # Errors
///
/// Fails when the mountpoint is unusable, the kernel refuses the mount, or
/// writes still pending when the mount ends cannot be persisted.
pub fn mount(workspace: crate::Workspace, mountpoint: &Path) -> io::Result<()> {
    let metadata = std::fs::metadata(mountpoint)?;
    if !metadata.is_dir() {
        return Err(io::Error::new(
            ErrorKind::NotADirectory,
            format!("mountpoint {} is not a directory", mountpoint.display()),
        ));
    }
    if std::fs::read_dir(mountpoint)?.next().is_some() {
        return Err(io::Error::new(
            ErrorKind::DirectoryNotEmpty,
            format!("mountpoint {} is not empty", mountpoint.display()),
        ));
    }
    let failure = Rc::new(RefCell::new(None));
    let fs = Fs {
        state: std::fs::File::open(workspace.state_dir())?,
        view: View::new(workspace),
        uid: metadata.uid(),
        gid: metadata.gid(),
        failure: Rc::clone(&failure),
    };
    let options = [
        MountOption::FSName("litze".to_owned()),
        MountOption::Subtype("litze".to_owned()),
        MountOption::DefaultPermissions,
        MountOption::NoDev,
        MountOption::NoSuid,
        MountOption::NoAtime,
        MountOption::RW,
    ];
    fuser::mount2(fs, mountpoint, &options)?;
    failure.borrow_mut().take().map_or(Ok(()), Err)
}

/// Maps an error to the errno the kernel reports.
fn errno(error: &io::Error) -> i32 {
    if let Some(code) = error.raw_os_error() {
        return code;
    }
    match error.kind() {
        ErrorKind::NotConnected => libc::ENETDOWN,
        ErrorKind::NotFound => libc::ENOENT,
        ErrorKind::InvalidInput => libc::EINVAL,
        ErrorKind::IsADirectory => libc::EISDIR,
        ErrorKind::NotADirectory => libc::ENOTDIR,
        ErrorKind::AlreadyExists => libc::EEXIST,
        ErrorKind::PermissionDenied => libc::EACCES,
        ErrorKind::DirectoryNotEmpty => libc::ENOTEMPTY,
        ErrorKind::StorageFull => libc::ENOSPC,
        ErrorKind::FileTooLarge => libc::EFBIG,
        ErrorKind::ReadOnlyFilesystem => libc::EROFS,
        ErrorKind::WouldBlock => libc::EAGAIN,
        ErrorKind::Unsupported => libc::EOPNOTSUPP,
        _ => libc::EIO,
    }
}

/// Converts a kernel-supplied name, refusing names that are not UTF-8.
fn utf8(name: &OsStr) -> Result<&str, i32> {
    name.to_str().ok_or(libc::EINVAL)
}

/// Whether open flags allow writing.
fn writable(flags: i32) -> bool {
    matches!(flags & libc::O_ACCMODE, libc::O_WRONLY | libc::O_RDWR)
}

fn time(value: TimeOrNow) -> SystemTime {
    match value {
        TimeOrNow::SpecificTime(time) => time,
        TimeOrNow::Now => SystemTime::now(),
    }
}

struct Fs<S> {
    state: std::fs::File,
    view: View<S>,
    uid: u32,
    gid: u32,
    failure: Rc<RefCell<Option<io::Error>>>,
}

impl<S: view::Store> Fs<S> {
    fn attr(&self, attr: Attr) -> FileAttr {
        let (kind, perm, nlink) = match attr.kind {
            Kind::File => (FileType::RegularFile, FILE_MODE, 1),
            // Directories are implicit. Signal an unknown link count so
            // walkers do not mistake every directory for a leaf.
            Kind::Dir => (FileType::Directory, DIR_MODE, 1),
        };
        FileAttr {
            ino: attr.ino,
            size: attr.size,
            blocks: attr.size.div_ceil(512),
            atime: attr.mtime,
            mtime: attr.mtime,
            ctime: attr.mtime,
            crtime: attr.mtime,
            kind,
            perm,
            nlink,
            uid: self.uid,
            gid: self.gid,
            rdev: 0,
            blksize: BLOCK_SIZE,
            flags: 0,
        }
    }

    fn reply_attr(&self, result: io::Result<Attr>, reply: ReplyAttr) {
        match result {
            Ok(attr) => reply.attr(&TTL, &self.attr(attr)),
            Err(error) => reply.error(errno(&error)),
        }
    }
}

fn reply_empty(result: io::Result<()>, reply: ReplyEmpty) {
    match result {
        Ok(()) => reply.ok(),
        Err(error) => reply.error(errno(&error)),
    }
}

impl<S: view::Store> Filesystem for Fs<S> {
    fn statfs(&mut self, _req: &Request<'_>, _ino: u64, reply: ReplyStatfs) {
        // Private edits consume space on the state volume. The origin and
        // the clean cache may live on entirely different filesystems.
        match nix::sys::statvfs::fstatvfs(&self.state) {
            Ok(stats) => reply.statfs(
                stats.blocks(),
                stats.blocks_free(),
                stats.blocks_available(),
                stats.files(),
                stats.files_free(),
                u32::try_from(stats.block_size()).unwrap_or(BLOCK_SIZE),
                255,
                u32::try_from(stats.fragment_size()).unwrap_or(BLOCK_SIZE),
            ),
            Err(error) => reply.error(error as i32),
        }
    }

    fn destroy(&mut self) {
        if let Err(error) = self.view.flush_all() {
            *self.failure.borrow_mut() = Some(error);
        }
    }

    fn lookup(&mut self, _req: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
        let result = utf8(name).map(|name| self.view.lookup(parent, name));
        match result {
            Ok(Ok(attr)) => reply.entry(&TTL, &self.attr(attr), 0),
            Ok(Err(error)) => reply.error(errno(&error)),
            Err(code) => reply.error(code),
        }
    }

    fn getattr(&mut self, _req: &Request<'_>, ino: u64, _fh: Option<u64>, reply: ReplyAttr) {
        let result = self.view.getattr(ino);
        self.reply_attr(result, reply);
    }

    fn setattr(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        mode: Option<u32>,
        uid: Option<u32>,
        gid: Option<u32>,
        size: Option<u64>,
        atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        fh: Option<u64>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        flags: Option<u32>,
        reply: ReplyAttr,
    ) {
        let current = match self.view.getattr(ino) {
            Ok(attr) => attr,
            Err(error) => return reply.error(errno(&error)),
        };
        let expected = match current.kind {
            Kind::File => FILE_MODE,
            Kind::Dir => DIR_MODE,
        };
        // Permissions and ownership are fixed; accept only no-op changes.
        let mode_changes = mode.is_some_and(|mode| mode & 0o7777 != u32::from(expected));
        let owner_changes =
            uid.is_some_and(|uid| uid != self.uid) || gid.is_some_and(|gid| gid != self.gid);
        if mode_changes || owner_changes || flags.is_some_and(|flags| flags != 0) {
            return reply.error(libc::EPERM);
        }
        // Access times are not kept: the mount uses `noatime`.
        let _ = atime;
        let result = self.view.setattr(ino, fh, size, mtime.map(time));
        self.reply_attr(result, reply);
    }

    fn unlink(&mut self, _req: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        match utf8(name) {
            Ok(name) => reply_empty(self.view.unlink(parent, name), reply),
            Err(code) => reply.error(code),
        }
    }

    fn rename(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        newparent: u64,
        newname: &OsStr,
        flags: u32,
        reply: ReplyEmpty,
    ) {
        match (utf8(name), utf8(newname)) {
            (Ok(name), Ok(newname)) => {
                let result = self.view.rename(parent, name, newparent, newname, flags);
                reply_empty(result, reply);
            }
            (Err(code), _) | (_, Err(code)) => reply.error(code),
        }
    }

    fn open(&mut self, _req: &Request<'_>, ino: u64, flags: i32, reply: ReplyOpen) {
        let write = writable(flags);
        let result = if write && flags & libc::O_TRUNC != 0 {
            self.view.open_truncated(ino)
        } else {
            self.view.open(ino, write)
        };
        match result {
            Ok(fh) => reply.opened(fh, FOPEN_DIRECT_IO),
            Err(error) => reply.error(errno(&error)),
        }
    }

    fn read(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        fh: u64,
        offset: i64,
        size: u32,
        _flags: i32,
        _lock_owner: Option<u64>,
        reply: ReplyData,
    ) {
        match self.view.read(ino, fh, offset, size) {
            Ok(bytes) => reply.data(&bytes),
            Err(error) => reply.error(errno(&error)),
        }
    }

    fn write(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        fh: u64,
        offset: i64,
        data: &[u8],
        _write_flags: u32,
        _flags: i32,
        _lock_owner: Option<u64>,
        reply: ReplyWrite,
    ) {
        match self.view.write(ino, fh, offset, data) {
            Ok(written) => reply.written(written),
            Err(error) => reply.error(errno(&error)),
        }
    }

    fn flush(&mut self, _req: &Request<'_>, ino: u64, fh: u64, _lock: u64, reply: ReplyEmpty) {
        reply_empty(self.view.flush(ino, fh), reply);
    }

    fn release(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        fh: u64,
        _flags: i32,
        _lock_owner: Option<u64>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        reply_empty(self.view.release(ino, fh), reply);
    }

    fn fsync(&mut self, _req: &Request<'_>, ino: u64, fh: u64, _data: bool, reply: ReplyEmpty) {
        reply_empty(self.view.flush(ino, fh), reply);
    }

    fn opendir(&mut self, _req: &Request<'_>, ino: u64, _flags: i32, reply: ReplyOpen) {
        match self.view.getattr(ino) {
            Ok(attr) if attr.kind == Kind::Dir => reply.opened(0, 0),
            Ok(_) => reply.error(libc::ENOTDIR),
            Err(error) => reply.error(errno(&error)),
        }
    }

    fn readdir(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        _fh: u64,
        offset: i64,
        mut reply: ReplyDirectory,
    ) {
        let entries = self.view.readdir(ino).and_then(|children| {
            let parent = self.view.parent_ino(ino)?;
            let mut entries = vec![
                (ino, FileType::Directory, ".".to_owned()),
                (parent, FileType::Directory, "..".to_owned()),
            ];
            entries.extend(children.into_iter().map(|entry| {
                let kind = match entry.kind {
                    Kind::File => FileType::RegularFile,
                    Kind::Dir => FileType::Directory,
                };
                (entry.ino, kind, entry.name)
            }));
            Ok(entries)
        });
        let entries = match entries {
            Ok(entries) => entries,
            Err(error) => return reply.error(errno(&error)),
        };
        let Ok(skip) = usize::try_from(offset) else {
            return reply.error(libc::EINVAL);
        };
        for (index, (ino, kind, name)) in entries.into_iter().enumerate().skip(skip) {
            let next = i64::try_from(index).map_or(i64::MAX, |index| index.saturating_add(1));
            if reply.add(ino, next, kind, name) {
                break;
            }
        }
        reply.ok();
    }

    fn create(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        _mode: u32,
        _umask: u32,
        flags: i32,
        reply: ReplyCreate,
    ) {
        let result = utf8(name).map(|name| self.view.create(parent, name, writable(flags)));
        match result {
            Ok(Ok((attr, fh))) => reply.created(&TTL, &self.attr(attr), 0, fh, FOPEN_DIRECT_IO),
            Ok(Err(error)) => reply.error(errno(&error)),
            Err(code) => reply.error(code),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_error_kinds_to_distinct_errnos() {
        let code = |kind: ErrorKind| errno(&kind.into());
        assert_eq!(code(ErrorKind::NotConnected), libc::ENETDOWN);
        assert_eq!(code(ErrorKind::NotFound), libc::ENOENT);
        assert_eq!(code(ErrorKind::InvalidData), libc::EIO);
        assert_eq!(code(ErrorKind::InvalidInput), libc::EINVAL);
        assert_eq!(code(ErrorKind::IsADirectory), libc::EISDIR);
        assert_eq!(code(ErrorKind::NotADirectory), libc::ENOTDIR);
        assert_eq!(
            errno(&io::Error::from_raw_os_error(libc::ESTALE)),
            libc::ESTALE
        );
    }

    #[test]
    fn recognises_write_access() {
        assert!(!writable(libc::O_RDONLY));
        assert!(writable(libc::O_WRONLY | libc::O_TRUNC));
        assert!(writable(libc::O_RDWR));
    }

    #[test]
    fn rejects_non_utf8_names() {
        use std::os::unix::ffi::OsStrExt;
        assert_eq!(utf8(OsStr::from_bytes(b"\xff")), Err(libc::EINVAL));
        assert_eq!(utf8(OsStr::new("ok")), Ok("ok"));
    }
}
