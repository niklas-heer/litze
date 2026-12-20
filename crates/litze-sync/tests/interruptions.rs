//! Replay deterministic short reads and disconnects against both protocol roles.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::{
    collections::BTreeMap,
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    time::Duration,
};

use litze::{Check, Snapshot, compose};
use litze_store::{Backend, Store};
use litze_sync::{Stats, serve, sync};

/// Durable records only. File/directory faults are covered in litze-store.
#[derive(Clone, Default)]
struct Records {
    files: BTreeMap<String, Vec<u8>>,
    stage: Option<Vec<u8>>,
}

impl Backend for Records {
    fn read(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        Ok(self.files.get(key).cloned())
    }
    fn keys(&self) -> io::Result<Vec<String>> {
        Ok(self.files.keys().cloned().collect())
    }
    fn stage(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.stage = Some(bytes.to_vec());
        Ok(())
    }
    fn sync_staged(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn install(&mut self, key: &str) -> io::Result<()> {
        if self.files.contains_key(key) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        self.files.insert(
            key.to_owned(),
            self.stage.take().ok_or(io::ErrorKind::NotFound)?,
        );
        Ok(())
    }
    fn clear_stage(&mut self) -> io::Result<()> {
        self.stage = None;
        Ok(())
    }
    fn sync_dir(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Restrict every read and write, even on a complete exchange. The recorded
/// outgoing stream supplies the peer's input during deterministic replay.
struct Stream<S> {
    inner: S,
    sent: Vec<u8>,
}

impl<S: Read> Read for Stream<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(13);
        self.inner.read(&mut buf[..n])
    }
}
impl<S: Write> Write for Stream<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(&buf[..buf.len().min(31)])?;
        self.sent.extend_from_slice(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn connect(client: &mut Store<Records>, server: &mut Store<Records>) -> (Stats, Vec<u8>, Vec<u8>) {
    let (a, b) = UnixStream::pair().unwrap();
    for socket in [&a, &b] {
        let limit = Some(Duration::from_secs(5));
        socket.set_read_timeout(limit).unwrap();
        socket.set_write_timeout(limit).unwrap();
    }
    std::thread::scope(|scope| {
        let worker = scope.spawn(move || {
            let mut stream = Stream {
                inner: b,
                sent: vec![],
            };
            serve(server, &mut stream).unwrap();
            stream.sent
        });
        let mut stream = Stream {
            inner: a,
            sent: vec![],
        };
        let stats = sync(client, &mut stream).unwrap();
        drop(stream.inner);
        (stats, stream.sent, worker.join().unwrap())
    })
}

fn origin() -> Records {
    let mut store = Store::new(Records::default());
    let base = Snapshot::new([("file", "original")]);
    let tree = store.put_snapshot(&base).unwrap();
    let mut draft = base.fork("offline");
    draft.write("file", [0, 0xff, 1, 2]);
    let change = draft.change();
    let id = store.put_revision(&change).unwrap();
    let candidate = compose(&base, &[change]).unwrap();
    let checked = candidate.check(&[&Check::new("edited", |view| {
        (view.read("file") == Some(&[0, 0xff, 1, 2][..]))
            .then_some(())
            .ok_or_else(|| "wrong bytes".to_owned())
    })]);
    store.publish(&checked, tree, &[id], &[]).unwrap();
    store.into_backend()
}

/// Read only a prefix, accept the entire outbound stream.
struct Prefix<'a>(&'a [u8]);
impl Read for Prefix<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.0.read(b)
    }
}
impl Write for Prefix<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn disconnected_receivers_retain_only_complete_records_and_resume() {
    let source = origin();
    let keys = Store::new(source.clone()).inventory().unwrap();
    let full = std::env::var_os("LITZE_SYNC_ALL_CUTS").is_some();
    for upload in [true, false] {
        let mut from = Store::new(source.clone());
        let mut to = Store::new(Records::default());
        let bytes = if upload {
            connect(&mut from, &mut to).1
        } else {
            connect(&mut to, &mut from).2
        };
        assert_eq!(to.into_backend().files, source.files);
        let step = if full { 1 } else { (bytes.len() / 24).max(1) };
        let mut previous = 0;
        let mut partial = false;
        let last = bytes.len() - 1;
        if full {
            eprintln!("upload={upload}, checking all {} byte cuts", bytes.len());
        }
        for cut in (0..last).step_by(step).chain([last]) {
            let mut receiver = Store::new(Records::default());
            let mut broken = Stream {
                inner: Prefix(&bytes[..cut]),
                sent: vec![],
            };
            let result = if upload {
                serve(&mut receiver, &mut broken)
            } else {
                sync(&mut receiver, &mut broken)
            };
            let trace = format!("upload={upload}, received={cut}/{}", bytes.len());
            assert!(result.is_err(), "truncation succeeded: {trace}");
            let saved = receiver.inventory().unwrap();
            assert!(
                saved.len() >= previous && keys.starts_with(&saved),
                "{trace}"
            );
            previous = saved.len();
            partial |= !saved.is_empty() && saved.len() < keys.len();
            for (name, bytes) in &receiver.backend_mut().files {
                assert_eq!(source.files.get(name), Some(bytes), "{trace}");
            }
            let mut reopened = Store::new(receiver.into_backend());
            let mut peer = Store::new(source.clone());
            let count = if upload {
                connect(&mut peer, &mut reopened).0.sent
            } else {
                connect(&mut reopened, &mut peer).0.received
            };
            assert_eq!(count, (keys.len() - saved.len()) as u64, "{trace}");
            assert_eq!(reopened.into_backend().files, source.files, "{trace}");
        }
        assert!(partial, "no cut preserved a strict prefix, upload={upload}");
    }
}
