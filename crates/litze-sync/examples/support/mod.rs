use std::fs;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use litze_store::{Disk, Store};
use litze_sync::{Stats, serve, sync};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub struct Directory(PathBuf);

impl Directory {
    pub fn new(parent: &Path) -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = NEXT.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)?
            .as_nanos();
        let path = parent.join(format!("litze-sync-{}-{stamp}-{nonce}", std::process::id()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }

    pub fn open(&self) -> Result<Store<Disk>> {
        Ok(Store::new(Disk::open(&self.0)?))
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("Could not remove {} ({error})", self.0.display());
        }
    }
}

struct Counted {
    stream: TcpStream,
    bytes: u64,
}

impl Counted {
    fn new(stream: TcpStream) -> io::Result<Self> {
        let timeout = Some(Duration::from_secs(30));
        stream.set_read_timeout(timeout)?;
        stream.set_write_timeout(timeout)?;
        stream.set_nodelay(true)?;
        Ok(Self { stream, bytes: 0 })
    }
}

impl Read for Counted {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.read(buf)
    }
}

impl Write for Counted {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.stream.write(buf)?;
        self.bytes += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

/// Each exchange gets a new connection and fresh disk handles. The timer
/// starts once both sockets are configured and includes the server thread.
pub fn exchange(client: &Directory, server: &Directory) -> Result<(Stats, Duration, u64)> {
    let mut local = client.open()?;
    let mut peer = server.open()?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let mut outgoing = Counted::new(TcpStream::connect(listener.local_addr()?)?)?;
    let mut incoming = Counted::new(listener.accept()?.0)?;
    drop(listener);
    let start = Instant::now();
    let (stats, other, bytes) = std::thread::scope(|scope| -> Result<_> {
        let worker = scope.spawn(move || {
            let result = serve(&mut peer, &mut incoming);
            (result, incoming.bytes)
        });
        let result = sync(&mut local, &mut outgoing);
        let sent = outgoing.bytes;
        drop(outgoing);
        let (remote, received) = worker.join().map_err(|_| "server stopped")?;
        Ok((result?, remote?, sent + received))
    })?;
    let elapsed = start.elapsed();
    if stats.sent != other.received
        || stats.received != other.sent
        || stats.sent_bytes != other.received_bytes
        || stats.received_bytes != other.sent_bytes
    {
        return Err("transfer totals differ between peers".into());
    }
    Ok((stats, elapsed, bytes))
}
