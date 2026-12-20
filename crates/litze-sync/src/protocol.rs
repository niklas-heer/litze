//! The Litze sync protocol, version 1.
//!
//! One session reconciles two trusted, dedicated stores. Records are
//! immutable and content-addressed, so a session only ever adds records.
//! The caller supplies the stream, its authentication and its timeouts.
//!
//! # Framing
//!
//! Every message is one frame: a one-byte type, a big-endian `u32` payload
//! length and the payload. Each type has its own payload limit, checked
//! before any payload byte is read, and buffers grow only as bytes arrive.
//! Nothing is a raw in-memory struct.
//!
//! | Type | Frame          | Payload                                         | Limit         |
//! |------|----------------|-------------------------------------------------|---------------|
//! | 1    | `Hello`        | magic `LITZSYNC`, version as `u16`              | 10 B          |
//! | 2    | `Inventory`    | one or more whole keys                          | 64 KiB        |
//! | 3    | `InventoryEnd` | total number of keys as `u64`                   | 8 B           |
//! | 4    | `Record`       | one key, then the record's canonical bytes      | key + 256 MiB |
//! | 5    | `Committed`    | records installed, records to follow, as `u64`s | 16 B          |
//! | 6    | `Abort`        | UTF-8 reason                                    | 1 KiB         |
//!
//! A key is a kind byte (0 tree, 1 revision, 2 decision, 3 release) and the
//! 32-byte identity. A release adds the 32-byte evidence identity. Integers
//! are big-endian.
//!
//! # Session
//!
//! 1. The client sends `Hello`. The server answers with its own `Hello`, even
//!    when the versions differ, so both sides can report the mismatch.
//! 2. The client sends its inventory: `Inventory` frames in strictly
//!    increasing key order, then `InventoryEnd`. The server replies the same
//!    way. Each side rejects an inventory that is unordered, repeats a key,
//!    lists one candidate twice or exceeds [`MAX_INVENTORY_KEYS`].
//! 3. Both sides compute the same difference. If a candidate is released
//!    on both sides with different evidence, both stop before any record
//!    moves. The combined inventory must also fit the key limit.
//! 4. The client sends each record the server lacks, in key order. Key
//!    order is dependency order: trees, revisions, decisions, releases. The
//!    server requires exactly the expected key next and imports each record
//!    durably before reading the next one.
//! 5. After the last import the server sends `Committed` and flushes. This
//!    frame means every uploaded record, including releases, is durable on
//!    the server. When the client has nothing to download, it is the last
//!    frame the server sends.
//! 6. The server sends each record the client lacks, in key order, and the
//!    client imports each one durably.
//!
//! Either side may send `Abort` instead of the next expected frame. A failed
//! session leaves whole records installed. The next session's inventories
//! skip them, so a retry resumes at a record boundary.

use std::cmp::Ordering;
use std::fmt;
use std::io::{self, Read, Write};

use litze::{CandidateId, DecisionId, EvidenceId, RevisionId, TreeId};
use litze_store::{Backend, RecordKey, Store};

/// The protocol version this build speaks. Peers must match exactly.
pub const VERSION: u16 = 1;

/// Largest accepted record, in bytes of its canonical encoding.
pub const MAX_RECORD_BYTES: usize = 256 * 1024 * 1024;

/// Largest accepted inventory, in keys.
pub const MAX_INVENTORY_KEYS: u64 = 1 << 20;

const MAGIC: &[u8; 8] = b"LITZSYNC";
const HEADER_LEN: usize = 5;
const MAX_INVENTORY_FRAME: usize = 64 * 1024;
const MAX_ABORT_BYTES: usize = 1024;
const KEY_LEN: usize = 33;
const RELEASE_KEY_LEN: usize = 65;

const HELLO: u8 = 1;
const INVENTORY: u8 = 2;
const INVENTORY_END: u8 = 3;
const RECORD: u8 = 4;
const COMMITTED: u8 = 5;
const ABORT: u8 = 6;

const TREE: u8 = 0;
const REVISION: u8 = 1;
const DECISION: u8 = 2;
const RELEASE: u8 = 3;

/// What one session moved, from the local side's perspective. Byte counts
/// cover record payloads only, not framing or inventories.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    /// Records sent to the peer.
    pub sent: u64,
    /// Records received and durably installed locally.
    pub received: u64,
    /// Payload bytes of the records sent.
    pub sent_bytes: u64,
    /// Payload bytes of the records received.
    pub received_bytes: u64,
}

/// Why a session failed. Records installed before the failure stay
/// installed and are skipped by the next session.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The stream failed.
    Io(io::Error),
    /// The local store failed or rejected a record.
    Store(litze_store::Error),
    /// The peer closed the stream before the next frame.
    Closed,
    /// The stream ended inside a frame.
    Truncated,
    /// The peer speaks another protocol version.
    Version {
        /// This build's version.
        local: u16,
        /// The peer's version.
        remote: u16,
    },
    /// The peer sent bytes that break the protocol.
    Protocol(String),
    /// A frame or record exceeds its limit.
    TooLarge {
        /// What was too large.
        what: &'static str,
        /// Its size.
        len: u64,
        /// The limit.
        limit: u64,
    },
    /// An inventory is unordered, repeats a key or a candidate.
    Inventory {
        /// `"local"` or `"remote"`.
        side: &'static str,
        /// What is wrong.
        reason: &'static str,
    },
    /// Both stores released this candidate with different evidence.
    ReleaseConflict {
        /// The candidate.
        candidate: CandidateId,
        /// The local evidence.
        local: EvidenceId,
        /// The peer's evidence.
        remote: EvidenceId,
    },
    /// The peer aborted the session.
    Remote(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "sync stream failed: {err}"),
            Self::Store(err) => write!(f, "{err}"),
            Self::Closed => f.write_str("peer closed the sync session early"),
            Self::Truncated => f.write_str("sync stream ended inside a frame"),
            Self::Version { local, remote } => write!(
                f,
                "peer speaks sync protocol version {remote}, this build speaks {local}"
            ),
            Self::Protocol(reason) => write!(f, "sync protocol violation: {reason}"),
            Self::TooLarge { what, len, limit } => {
                write!(f, "{what} size {len} exceeds the limit of {limit}")
            }
            Self::Inventory { side, reason } => write!(f, "{side} inventory is invalid: {reason}"),
            Self::ReleaseConflict {
                candidate,
                local,
                remote,
            } => write!(
                f,
                "candidate {} is released here with evidence {} and on the peer with {}",
                candidate.short(),
                local.short(),
                remote.short()
            ),
            Self::Remote(reason) => write!(f, "peer aborted the sync session: {reason}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Store(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            Self::Truncated
        } else {
            Self::Io(err)
        }
    }
}

impl From<litze_store::Error> for Error {
    fn from(err: litze_store::Error) -> Self {
        Self::Store(err)
    }
}

/// Reconciles `store` with the server at the other end of `stream`.
///
/// On success both stores hold the union of their records. Once the server
/// confirms, every uploaded record is durable there, even if this call later
/// fails while downloading.
///
/// # Errors
///
/// Fails on stream, framing, version and store errors, and before moving any
/// record when the stores released one candidate with different evidence.
pub fn sync<B: Backend, S: Read + Write>(
    store: &mut Store<B>,
    stream: &mut S,
) -> Result<Stats, Error> {
    run_client(store, stream)
}

/// Serves exactly one [`sync`] session from the client on `stream`.
///
/// # Errors
///
/// Fails like [`sync`]. Records installed before a failure stay installed.
pub fn serve<B: Backend, S: Read + Write>(
    store: &mut Store<B>,
    stream: &mut S,
) -> Result<Stats, Error> {
    run_server(store, stream)
}

/// The store operations the protocol needs. Tests drive the protocol with
/// an in-memory replica.
trait Replica {
    fn inventory(&mut self) -> Result<Vec<RecordKey>, litze_store::Error>;
    fn export(&self, key: RecordKey) -> Result<Vec<u8>, litze_store::Error>;
    fn import(&mut self, key: RecordKey, bytes: &[u8]) -> Result<(), litze_store::Error>;
}

impl<B: Backend> Replica for Store<B> {
    fn inventory(&mut self) -> Result<Vec<RecordKey>, litze_store::Error> {
        Store::inventory(self)
    }

    fn export(&self, key: RecordKey) -> Result<Vec<u8>, litze_store::Error> {
        self.export_record(key)
    }

    fn import(&mut self, key: RecordKey, bytes: &[u8]) -> Result<(), litze_store::Error> {
        self.import_record(key, bytes)
    }
}

fn run_client<R: Replica, S: Read + Write>(
    replica: &mut R,
    stream: &mut S,
) -> Result<Stats, Error> {
    let mut stats = Stats::default();
    let local = local_inventory(replica)?;

    write_hello(stream)?;
    stream.flush()?;
    read_hello(stream)?;

    write_inventory(stream, &local)?;
    stream.flush()?;
    let remote = read_inventory(stream)?;

    let plan = Plan::new(&local, &remote)?;

    for &key in &plan.local_only {
        if let Err(err) = send_record(replica, stream, key, &mut stats) {
            return Err(abort(stream, err));
        }
    }
    stream.flush()?;

    let (installed, following) = read_committed(stream)?;
    if installed != count(plan.local_only.len()) || following != count(plan.remote_only.len()) {
        return Err(Error::Protocol(format!(
            "server committed {installed} records and offers {following}, expected {} and {}",
            plan.local_only.len(),
            plan.remote_only.len()
        )));
    }

    for &key in &plan.remote_only {
        receive_record(replica, stream, key, &mut stats)?;
    }
    Ok(stats)
}

fn run_server<R: Replica, S: Read + Write>(
    replica: &mut R,
    stream: &mut S,
) -> Result<Stats, Error> {
    let mut stats = Stats::default();

    let remote_version = read_hello_version(stream)?;
    write_hello(stream)?;
    stream.flush()?;
    if remote_version != VERSION {
        return Err(Error::Version {
            local: VERSION,
            remote: remote_version,
        });
    }

    let inventories =
        read_inventory(stream).and_then(|remote| Ok((remote, local_inventory(replica)?)));
    let (remote, local) = match inventories {
        Ok(both) => both,
        Err(err) => return Err(abort(stream, err)),
    };
    write_inventory(stream, &local)?;
    stream.flush()?;

    let plan = Plan::new(&local, &remote)?;

    for &key in &plan.remote_only {
        if let Err(err) = receive_record(replica, stream, key, &mut stats) {
            return Err(abort(stream, err));
        }
    }

    write_frame(
        stream,
        COMMITTED,
        &committed_payload(stats.received, count(plan.local_only.len())),
    )?;
    stream.flush()?;

    for &key in &plan.local_only {
        if let Err(err) = send_record(replica, stream, key, &mut stats) {
            return Err(abort(stream, err));
        }
    }
    stream.flush()?;
    Ok(stats)
}

/// Sends `Abort` for errors the peer cannot see itself, then returns `err`.
/// Stream failures are not reported, since the stream is already broken.
fn abort<S: Write>(stream: &mut S, err: Error) -> Error {
    if matches!(
        err,
        Error::Io(_) | Error::Closed | Error::Truncated | Error::Remote(_)
    ) {
        return err;
    }
    let mut reason = err.to_string();
    if reason.len() > MAX_ABORT_BYTES {
        let mut end = MAX_ABORT_BYTES;
        while !reason.is_char_boundary(end) {
            end -= 1;
        }
        reason.truncate(end);
    }
    // Best effort: the original error matters more than a failed notice.
    let _ = write_frame(stream, ABORT, reason.as_bytes())
        .and_then(|()| stream.flush().map_err(Error::from));
    err
}

fn local_inventory<R: Replica>(replica: &mut R) -> Result<Vec<RecordKey>, Error> {
    let keys = replica.inventory()?;
    validate_inventory(&keys, "local")?;
    if count(keys.len()) > MAX_INVENTORY_KEYS {
        return Err(Error::TooLarge {
            what: "local inventory",
            len: count(keys.len()),
            limit: MAX_INVENTORY_KEYS,
        });
    }
    Ok(keys)
}

/// Keys must strictly increase and name each release slot once.
fn validate_inventory(keys: &[RecordKey], side: &'static str) -> Result<(), Error> {
    for pair in keys.windows(2) {
        let [a, b] = pair else { continue };
        if a >= b {
            return Err(Error::Inventory {
                side,
                reason: "keys are not in strictly increasing order",
            });
        }
        if let (RecordKey::Release { candidate: x, .. }, RecordKey::Release { candidate: y, .. }) =
            (a, b)
        {
            if x == y {
                return Err(Error::Inventory {
                    side,
                    reason: "a candidate is released twice",
                });
            }
        }
    }
    Ok(())
}

/// The identical difference both sides compute from the two inventories.
#[derive(Debug, PartialEq, Eq)]
struct Plan {
    local_only: Vec<RecordKey>,
    remote_only: Vec<RecordKey>,
}

impl Plan {
    fn new(local: &[RecordKey], remote: &[RecordKey]) -> Result<Self, Error> {
        Self::with_limit(local, remote, MAX_INVENTORY_KEYS)
    }

    fn with_limit(local: &[RecordKey], remote: &[RecordKey], limit: u64) -> Result<Self, Error> {
        let mut local_only = Vec::new();
        let mut remote_only = Vec::new();
        let (mut mine, mut theirs) = (local.iter().peekable(), remote.iter().peekable());
        loop {
            let order = match (mine.peek(), theirs.peek()) {
                (
                    Some(RecordKey::Release {
                        candidate,
                        evidence: here,
                    }),
                    Some(RecordKey::Release {
                        candidate: other,
                        evidence: there,
                    }),
                ) if candidate == other && here != there => {
                    return Err(Error::ReleaseConflict {
                        candidate: *candidate,
                        local: *here,
                        remote: *there,
                    });
                }
                (Some(a), Some(b)) => a.cmp(b),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => break,
            };
            match order {
                Ordering::Equal => {
                    mine.next();
                    theirs.next();
                }
                Ordering::Less => local_only.extend(mine.next()),
                Ordering::Greater => remote_only.extend(theirs.next()),
            }
        }
        // A successful exchange must leave each peer able to retry.
        let len = count(local.len()) + count(remote_only.len());
        if len > limit {
            return Err(Error::TooLarge {
                what: "combined inventory",
                len,
                limit,
            });
        }
        Ok(Self {
            local_only,
            remote_only,
        })
    }
}

fn send_record<R: Replica, S: Write>(
    replica: &R,
    stream: &mut S,
    key: RecordKey,
    stats: &mut Stats,
) -> Result<(), Error> {
    let bytes = replica.export(key)?;
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(Error::TooLarge {
            what: "local record",
            len: count(bytes.len()),
            limit: count(MAX_RECORD_BYTES),
        });
    }
    let mut head = Vec::with_capacity(HEADER_LEN + RELEASE_KEY_LEN);
    let key_len = encoded_key_len(key);
    head.push(RECORD);
    head.extend_from_slice(&frame_len(key_len + bytes.len())?.to_be_bytes());
    encode_key(&mut head, key);
    stream.write_all(&head)?;
    stream.write_all(&bytes)?;
    stats.sent += 1;
    stats.sent_bytes += count(bytes.len());
    Ok(())
}

fn receive_record<R: Replica, S: Read>(
    replica: &mut R,
    stream: &mut S,
    expected: RecordKey,
    stats: &mut Stats,
) -> Result<(), Error> {
    let (_, payload) = read_matching(stream, &[RECORD], encoded_key_len(expected))?;
    let (key, bytes) = decode_key(&payload)?;
    if key != expected {
        return Err(Error::Protocol(format!(
            "received record {key:?}, expected {expected:?}"
        )));
    }
    replica.import(key, bytes)?;
    stats.received += 1;
    stats.received_bytes += count(bytes.len());
    Ok(())
}

fn write_hello<S: Write>(stream: &mut S) -> Result<(), Error> {
    let mut payload = [0_u8; 10];
    let (magic, version) = payload.split_at_mut(MAGIC.len());
    magic.copy_from_slice(MAGIC);
    version.copy_from_slice(&VERSION.to_be_bytes());
    write_frame(stream, HELLO, &payload)
}

fn read_hello_version<S: Read>(stream: &mut S) -> Result<u16, Error> {
    let payload = read_frame(stream, HELLO)?;
    let Some((magic, version)) = payload.split_first_chunk::<8>() else {
        return Err(Error::Protocol("short hello".into()));
    };
    if magic != MAGIC {
        return Err(Error::Protocol("not a Litze sync peer".into()));
    }
    let Ok(version) = <[u8; 2]>::try_from(version) else {
        return Err(Error::Protocol("hello has the wrong length".into()));
    };
    Ok(u16::from_be_bytes(version))
}

fn read_hello<S: Read>(stream: &mut S) -> Result<(), Error> {
    let remote = read_hello_version(stream)?;
    if remote == VERSION {
        Ok(())
    } else {
        Err(Error::Version {
            local: VERSION,
            remote,
        })
    }
}

fn write_inventory<S: Write>(stream: &mut S, keys: &[RecordKey]) -> Result<(), Error> {
    let mut payload = Vec::with_capacity(MAX_INVENTORY_FRAME);
    for &key in keys {
        if payload.len() + encoded_key_len(key) > MAX_INVENTORY_FRAME {
            write_frame(stream, INVENTORY, &payload)?;
            payload.clear();
        }
        encode_key(&mut payload, key);
    }
    if !payload.is_empty() {
        write_frame(stream, INVENTORY, &payload)?;
    }
    write_frame(stream, INVENTORY_END, &count(keys.len()).to_be_bytes())
}

fn read_inventory<S: Read>(stream: &mut S) -> Result<Vec<RecordKey>, Error> {
    let mut keys: Vec<RecordKey> = Vec::new();
    loop {
        let (kind, payload) = read_matching(stream, &[INVENTORY, INVENTORY_END], 0)?;
        match kind {
            INVENTORY => {
                if payload.is_empty() {
                    return Err(Error::Protocol("empty inventory frame".into()));
                }
                let mut rest = payload.as_slice();
                while !rest.is_empty() {
                    if count(keys.len()) >= MAX_INVENTORY_KEYS {
                        return Err(Error::TooLarge {
                            what: "remote inventory",
                            len: count(keys.len()) + 1,
                            limit: MAX_INVENTORY_KEYS,
                        });
                    }
                    let (key, tail) = decode_key(rest)?;
                    if keys.last().is_some_and(|last| *last >= key) {
                        return Err(Error::Inventory {
                            side: "remote",
                            reason: "keys are not in strictly increasing order",
                        });
                    }
                    keys.push(key);
                    rest = tail;
                }
            }
            INVENTORY_END => {
                let total = u64_payload(&payload)?;
                if total != count(keys.len()) {
                    return Err(Error::Protocol(format!(
                        "inventory announced {total} keys but carried {}",
                        keys.len()
                    )));
                }
                validate_inventory(&keys, "remote")?;
                return Ok(keys);
            }
            other => return Err(unexpected(other, "an inventory frame")),
        }
    }
}

fn committed_payload(installed: u64, following: u64) -> [u8; 16] {
    let mut payload = [0_u8; 16];
    let (a, b) = payload.split_at_mut(8);
    a.copy_from_slice(&installed.to_be_bytes());
    b.copy_from_slice(&following.to_be_bytes());
    payload
}

fn read_committed<S: Read>(stream: &mut S) -> Result<(u64, u64), Error> {
    let payload = read_frame(stream, COMMITTED)?;
    let Some((a, b)) = payload.split_first_chunk::<8>() else {
        return Err(Error::Protocol("short committed frame".into()));
    };
    let Ok(b) = <[u8; 8]>::try_from(b) else {
        return Err(Error::Protocol(
            "committed frame has the wrong length".into(),
        ));
    };
    Ok((u64::from_be_bytes(*a), u64::from_be_bytes(b)))
}

fn u64_payload(payload: &[u8]) -> Result<u64, Error> {
    <[u8; 8]>::try_from(payload)
        .map(u64::from_be_bytes)
        .map_err(|_| Error::Protocol("integer frame has the wrong length".into()))
}

const fn encoded_key_len(key: RecordKey) -> usize {
    match key {
        RecordKey::Release { .. } => RELEASE_KEY_LEN,
        _ => KEY_LEN,
    }
}

fn encode_key(out: &mut Vec<u8>, key: RecordKey) {
    match key {
        RecordKey::Tree(id) => {
            out.push(TREE);
            out.extend_from_slice(id.as_bytes());
        }
        RecordKey::Revision(id) => {
            out.push(REVISION);
            out.extend_from_slice(id.as_bytes());
        }
        RecordKey::Decision(id) => {
            out.push(DECISION);
            out.extend_from_slice(id.as_bytes());
        }
        RecordKey::Release {
            candidate,
            evidence,
        } => {
            out.push(RELEASE);
            out.extend_from_slice(candidate.as_bytes());
            out.extend_from_slice(evidence.as_bytes());
        }
    }
}

/// Decodes one key from the front of `bytes` and returns the rest.
fn decode_key(bytes: &[u8]) -> Result<(RecordKey, &[u8]), Error> {
    let truncated = || Error::Protocol("truncated key".into());
    let Some((&kind, rest)) = bytes.split_first() else {
        return Err(truncated());
    };
    let (id, rest) = rest.split_first_chunk::<32>().ok_or_else(truncated)?;
    let key = match kind {
        TREE => RecordKey::Tree(TreeId::from_bytes(*id)),
        REVISION => RecordKey::Revision(RevisionId::from_bytes(*id)),
        DECISION => RecordKey::Decision(DecisionId::from_bytes(*id)),
        RELEASE => {
            let (evidence, rest) = rest.split_first_chunk::<32>().ok_or_else(truncated)?;
            return Ok((
                RecordKey::Release {
                    candidate: CandidateId::from_bytes(*id),
                    evidence: EvidenceId::from_bytes(*evidence),
                },
                rest,
            ));
        }
        other => return Err(Error::Protocol(format!("unknown record kind {other}"))),
    };
    Ok((key, rest))
}

fn frame_len(len: usize) -> Result<u32, Error> {
    u32::try_from(len).map_err(|_| Error::TooLarge {
        what: "frame",
        len: count(len),
        limit: u64::from(u32::MAX),
    })
}

fn write_frame<S: Write>(stream: &mut S, kind: u8, payload: &[u8]) -> Result<(), Error> {
    let mut frame = Vec::with_capacity(HEADER_LEN + payload.len());
    frame.push(kind);
    frame.extend_from_slice(&frame_len(payload.len())?.to_be_bytes());
    frame.extend_from_slice(payload);
    stream.write_all(&frame)?;
    Ok(())
}

const fn limit(kind: u8) -> Option<usize> {
    match kind {
        HELLO => Some(MAGIC.len() + 2),
        INVENTORY => Some(MAX_INVENTORY_FRAME),
        INVENTORY_END => Some(8),
        RECORD => Some(RELEASE_KEY_LEN + MAX_RECORD_BYTES),
        COMMITTED => Some(16),
        ABORT => Some(MAX_ABORT_BYTES),
        _ => None,
    }
}

fn unexpected(kind: u8, wanted: &str) -> Error {
    Error::Protocol(format!("received frame type {kind}, expected {wanted}"))
}

/// Reads a frame of type `kind`. An `Abort` becomes [`Error::Remote`].
fn read_frame<S: Read>(stream: &mut S, kind: u8) -> Result<Vec<u8>, Error> {
    read_matching(stream, &[kind], 0).map(|(_, payload)| payload)
}

const fn frame_name(kind: u8) -> &'static str {
    match kind {
        HELLO => "hello",
        INVENTORY => "inventory",
        INVENTORY_END => "inventory end",
        RECORD => "record",
        COMMITTED => "committed",
        _ => "abort",
    }
}

/// Reads one frame. Checks the type and length before reading the payload,
/// and grows the buffer only as bytes arrive.
fn read_matching<S: Read>(
    stream: &mut S,
    allowed: &[u8],
    key_len: usize,
) -> Result<(u8, Vec<u8>), Error> {
    let mut header = [0_u8; HEADER_LEN];
    let mut filled = 0;
    while filled < HEADER_LEN {
        let Some(slot) = header.get_mut(filled..) else {
            break;
        };
        match stream.read(slot) {
            Ok(0) if filled == 0 => return Err(Error::Closed),
            Ok(0) => return Err(Error::Truncated),
            Ok(n) => filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err.into()),
        }
    }
    let [kind, len @ ..] = header;
    let wire_len = u32::from_be_bytes(len);
    let len = usize::try_from(wire_len).map_err(|_| Error::TooLarge {
        what: "frame",
        len: u64::from(wire_len),
        limit: count(usize::MAX),
    })?;
    let Some(max) = limit(kind) else {
        return Err(Error::Protocol(format!("unknown frame type {kind}")));
    };
    if kind != ABORT && !allowed.contains(&kind) {
        return Err(unexpected(
            kind,
            frame_name(allowed.first().copied().unwrap_or(0)),
        ));
    }
    let max = if kind == RECORD {
        MAX_RECORD_BYTES + key_len
    } else {
        max
    };
    if len > max {
        return Err(Error::TooLarge {
            what: frame_name(kind),
            len: count(len),
            limit: count(max),
        });
    }
    let mut payload = Vec::with_capacity(len.min(MAX_INVENTORY_FRAME));
    let read = stream
        .by_ref()
        .take(u64::from(wire_len))
        .read_to_end(&mut payload)?;
    if read != len {
        return Err(Error::Truncated);
    }
    if kind == ABORT {
        return Err(Error::Remote(
            String::from_utf8_lossy(&payload).into_owned(),
        ));
    }
    Ok((kind, payload))
}

fn count(len: usize) -> u64 {
    u64::try_from(len).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests;
