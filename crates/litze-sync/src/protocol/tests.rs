//! Protocol tests against an in-memory replica. Store semantics are tested
//! with real stores in the crate's integration tests.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::BTreeMap;
use std::io::{self, Cursor, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;

use super::*;

const NONE: [RecordKey; 0] = [];

#[derive(Debug, Default, Clone)]
struct Fake {
    records: BTreeMap<RecordKey, Vec<u8>>,
    imports: Vec<RecordKey>,
    fail_import: Option<RecordKey>,
}

impl Fake {
    fn with(keys: &[RecordKey]) -> Self {
        let mut fake = Self::default();
        for &key in keys {
            fake.records.insert(key, body(key));
        }
        fake
    }

    fn keys(&self) -> Vec<RecordKey> {
        self.records.keys().copied().collect()
    }
}

impl Replica for Fake {
    fn inventory(&mut self) -> Result<Vec<RecordKey>, litze_store::Error> {
        Ok(self.keys())
    }

    fn export(&self, key: RecordKey) -> Result<Vec<u8>, litze_store::Error> {
        self.records
            .get(&key)
            .cloned()
            .ok_or_else(|| litze_store::Error::Missing {
                key: format!("{key:?}"),
            })
    }

    fn import(&mut self, key: RecordKey, bytes: &[u8]) -> Result<(), litze_store::Error> {
        if self.fail_import == Some(key) {
            return Err(litze_store::Error::InvalidInput {
                reason: "injected import failure",
            });
        }
        assert_eq!(bytes, body(key), "record bytes must arrive intact");
        if let Some(last) = self.imports.last() {
            assert!(*last < key, "imports must follow key order");
        }
        if let RecordKey::Release { candidate, .. } = key {
            let taken = self
                .records
                .keys()
                .any(|k| matches!(k, RecordKey::Release { candidate: c, .. } if *c == candidate));
            if taken {
                return Err(litze_store::Error::ReleaseConflict { candidate });
            }
        }
        self.imports.push(key);
        self.records.insert(key, bytes.to_vec());
        Ok(())
    }
}

/// Distinct, key-derived bytes of varying length.
fn body(key: RecordKey) -> Vec<u8> {
    let mut out = format!("{key:?}").into_bytes();
    let extra = usize::from(match key {
        RecordKey::Tree(id) => id.as_bytes()[0],
        RecordKey::Revision(id) => id.as_bytes()[0],
        RecordKey::Decision(id) => id.as_bytes()[0],
        RecordKey::Release { evidence, .. } => evidence.as_bytes()[0],
    });
    out.resize(out.len() + extra * 7, b'x');
    out
}

fn tree(n: u8) -> RecordKey {
    RecordKey::Tree(TreeId::from_bytes([n; 32]))
}

fn rev(n: u8) -> RecordKey {
    RecordKey::Revision(RevisionId::from_bytes([n; 32]))
}

fn dec(n: u8) -> RecordKey {
    RecordKey::Decision(DecisionId::from_bytes([n; 32]))
}

fn rel(candidate: u8, evidence: u8) -> RecordKey {
    RecordKey::Release {
        candidate: CandidateId::from_bytes([candidate; 32]),
        evidence: EvidenceId::from_bytes([evidence; 32]),
    }
}

fn many_trees(count: u32) -> Vec<RecordKey> {
    (0..count)
        .map(|i| {
            let mut id = [0_u8; 32];
            id[..4].copy_from_slice(&i.to_be_bytes());
            RecordKey::Tree(TreeId::from_bytes(id))
        })
        .collect()
}

/// A stream fed from canned bytes that records what is written to it.
struct Script {
    input: Cursor<Vec<u8>>,
    output: Vec<u8>,
}

impl Script {
    fn new(input: Vec<u8>) -> Self {
        Self {
            input: Cursor::new(input),
            output: Vec::new(),
        }
    }

    fn frames(&self) -> Vec<(u8, Vec<u8>)> {
        parse(&self.output)
    }
}

impl Read for Script {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.input.read(buf)
    }
}

impl Write for Script {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.output.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Copies everything written to the stream.
struct Tap<S> {
    inner: S,
    written: Vec<u8>,
}

impl<S: Read> Read for Tap<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl<S: Write> Write for Tap<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written.extend_from_slice(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn parse(mut bytes: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let mut frames = Vec::new();
    while !bytes.is_empty() {
        let frame = match read_any_frame(&mut bytes) {
            Err(Error::Remote(reason)) => (ABORT, reason.into_bytes()),
            other => other.unwrap(),
        };
        frames.push(frame);
    }
    frames
}

fn frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    write_frame(&mut out, kind, payload).unwrap();
    out
}

fn hello_bytes(version: u16) -> Vec<u8> {
    let mut payload = MAGIC.to_vec();
    payload.extend_from_slice(&version.to_be_bytes());
    frame(HELLO, &payload)
}

fn inventory_bytes(keys: &[RecordKey]) -> Vec<u8> {
    let mut out = Vec::new();
    write_inventory(&mut out, keys).unwrap();
    out
}

fn record_bytes(key: RecordKey) -> Vec<u8> {
    let mut payload = Vec::new();
    encode_key(&mut payload, key);
    payload.extend_from_slice(&body(key));
    frame(RECORD, &payload)
}

fn concat(parts: &[Vec<u8>]) -> Vec<u8> {
    parts.concat()
}

/// Runs a full session over loopback TCP.
fn session(client: Fake, server: Fake) -> (Fake, Result<Stats, Error>, Fake, Result<Stats, Error>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let mut server = server;
        let (mut stream, _) = listener.accept().unwrap();
        let result = run_server(&mut server, &mut stream);
        (server, result)
    });
    let mut client = client;
    let mut stream = TcpStream::connect(address).unwrap();
    let client_result = run_client(&mut client, &mut stream);
    drop(stream);
    let (server, server_result) = handle.join().unwrap();
    (client, client_result, server, server_result)
}

#[test]
fn exchanges_missing_records_in_both_directions() {
    let client = Fake::with(&[tree(1), tree(2), rev(1), rel(1, 1)]);
    let server = Fake::with(&[tree(1), tree(3), dec(4)]);
    let (client, client_stats, server, server_stats) = session(client, server);
    let (client_stats, server_stats) = (client_stats.unwrap(), server_stats.unwrap());

    let union = vec![tree(1), tree(2), tree(3), rev(1), dec(4), rel(1, 1)];
    assert_eq!(client.keys(), union);
    assert_eq!(server.keys(), union);
    assert_eq!(server.imports, vec![tree(2), rev(1), rel(1, 1)]);
    assert_eq!(client.imports, vec![tree(3), dec(4)]);

    let up: u64 = [tree(2), rev(1), rel(1, 1)]
        .iter()
        .map(|&k| body(k).len() as u64)
        .sum();
    let down: u64 = [tree(3), dec(4)]
        .iter()
        .map(|&k| body(k).len() as u64)
        .sum();
    assert_eq!(
        client_stats,
        Stats {
            sent: 3,
            received: 2,
            sent_bytes: up,
            received_bytes: down
        }
    );
    assert_eq!(
        server_stats,
        Stats {
            sent: 2,
            received: 3,
            sent_bytes: down,
            received_bytes: up
        }
    );
}

#[test]
fn equal_stores_move_nothing() {
    let keys = [tree(1), rev(2), rel(3, 3)];
    let (client, a, server, b) = session(Fake::with(&keys), Fake::with(&keys));
    assert_eq!(a.unwrap(), Stats::default());
    assert_eq!(b.unwrap(), Stats::default());
    assert_eq!(client.imports, NONE);
    assert_eq!(server.imports, NONE);
}

#[test]
fn empty_stores_sync() {
    let (_, a, _, b) = session(Fake::default(), Fake::default());
    assert_eq!(a.unwrap(), Stats::default());
    assert_eq!(b.unwrap(), Stats::default());
}

#[test]
fn competing_evidence_stops_both_sides_before_any_transfer() {
    let client = Fake::with(&[tree(2), rel(1, 1)]);
    let server = Fake::with(&[tree(3), rel(1, 2)]);
    let (client, a, server, b) = session(client, server);
    for result in [a, b] {
        assert!(
            matches!(result, Err(Error::ReleaseConflict { candidate, .. }) if candidate == CandidateId::from_bytes([1; 32])),
        );
    }
    assert_eq!(client.imports, NONE);
    assert_eq!(server.imports, NONE);
}

#[test]
fn same_release_on_both_sides_is_not_a_conflict() {
    let (_, a, _, b) = session(
        Fake::with(&[rel(1, 1), tree(1)]),
        Fake::with(&[rel(1, 1), tree(2)]),
    );
    assert_eq!(a.unwrap().sent, 1);
    assert_eq!(b.unwrap().sent, 1);
}

#[test]
fn committed_is_the_last_server_frame_for_uploads_and_a_retry_moves_nothing() {
    // Capture a clean client's bytes, then replay them to a fresh server
    // whose reply is never delivered.
    let keys = [tree(1), rev(1), rel(1, 1)];
    let (mut client_bytes, mut server) = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let mut server = Fake::default();
            let (mut stream, _) = listener.accept().unwrap();
            run_server(&mut server, &mut stream).unwrap();
        });
        let mut tap = Tap {
            inner: TcpStream::connect(address).unwrap(),
            written: Vec::new(),
        };
        run_client(&mut Fake::with(&keys), &mut tap).unwrap();
        handle.join().unwrap();
        (tap.written, Fake::default())
    };
    let mut script = Script::new(std::mem::take(&mut client_bytes));
    let stats = run_server(&mut server, &mut script).unwrap();
    assert_eq!(stats.received, 3);
    assert_eq!(server.keys(), keys);
    let frames = script.frames();
    let kinds: Vec<u8> = frames.iter().map(|(kind, _)| *kind).collect();
    assert_eq!(kinds, vec![HELLO, INVENTORY_END, COMMITTED]);
    assert_eq!(frames[2].1, committed_payload(3, 0));

    // The client never saw the reply and retries against the same server.
    let (client, a, server, b) = session(Fake::with(&keys), server);
    assert_eq!(a.unwrap(), Stats::default());
    assert_eq!(b.unwrap(), Stats::default());
    assert_eq!(client.keys(), server.keys());
    assert_eq!(server.imports, keys.to_vec(), "one import per record");
}

#[test]
fn import_failure_aborts_and_keeps_earlier_records_for_resume() {
    let keys = [tree(1), tree(2), rev(3)];
    let server = Fake {
        fail_import: Some(tree(2)),
        ..Fake::default()
    };
    let (_, a, server, b) = session(Fake::with(&keys), server);
    assert!(matches!(a, Err(Error::Remote(reason)) if reason.contains("injected import failure")));
    assert!(matches!(b, Err(Error::Store(_))));
    assert_eq!(server.keys(), vec![tree(1)]);

    let mut server = server;
    server.fail_import = None;
    let (_, a, server, _) = session(Fake::with(&keys), server);
    assert_eq!(a.unwrap().sent, 2, "resumes after the installed record");
    assert_eq!(server.keys(), keys.to_vec());
}

#[test]
fn large_inventories_split_into_bounded_frames() {
    let keys = many_trees(5000);
    let bytes = inventory_bytes(&keys);
    let frames = parse(&bytes);
    assert!(frames.len() > 3);
    for (kind, payload) in &frames[..frames.len() - 1] {
        assert_eq!(*kind, INVENTORY);
        assert!(payload.len() <= MAX_INVENTORY_FRAME);
        assert_eq!(payload.len() % KEY_LEN, 0, "keys never span frames");
    }
    assert_eq!(read_inventory(&mut bytes.as_slice()).unwrap(), keys);

    let (_, a, server, _) = session(Fake::with(&keys), Fake::with(&keys[..10]));
    assert_eq!(a.unwrap().sent, 4990);
    assert_eq!(server.keys(), keys);
}

#[test]
fn rejects_inventory_beyond_the_key_limit() {
    let keys = many_trees(u32::try_from(MAX_INVENTORY_KEYS).unwrap() + 1);
    let bytes = inventory_bytes(&keys);
    assert!(matches!(
        read_inventory(&mut bytes.as_slice()),
        Err(Error::TooLarge {
            what: "remote inventory",
            ..
        })
    ));
}

fn server_error(input: Vec<u8>) -> (Error, Script, Fake) {
    let mut fake = Fake::with(&[tree(9)]);
    let mut script = Script::new(input);
    let err = run_server(&mut fake, &mut script).unwrap_err();
    (err, script, fake)
}

fn client_error(server_bytes: Vec<u8>, local: &[RecordKey]) -> (Error, Fake) {
    let mut fake = Fake::with(local);
    let mut script = Script::new(server_bytes);
    let err = run_client(&mut fake, &mut script).unwrap_err();
    (err, fake)
}

#[test]
fn rejects_malformed_hellos() {
    assert!(matches!(server_error(Vec::new()).0, Error::Closed));
    assert!(matches!(
        server_error(vec![HELLO, 0, 0]).0,
        Error::Truncated
    ));
    assert!(matches!(
        server_error(frame(9, b"")).0,
        Error::Protocol(reason) if reason.contains("unknown frame type")
    ));
    assert!(matches!(
        server_error(frame(HELLO, b"NOTLITZE\0\x01")).0,
        Error::Protocol(_)
    ));
    assert!(matches!(
        server_error(frame(HELLO, b"LITZSYNC\0")).0,
        Error::Protocol(_)
    ));
    assert!(matches!(
        server_error(frame(HELLO, b"LITZSYNC\0\x01\0")).0,
        Error::TooLarge { .. }
    ));
    assert!(matches!(
        server_error(inventory_bytes(&[])).0,
        Error::Protocol(reason) if reason.contains("expected hello")
    ));
}

#[test]
fn version_mismatch_is_reported_by_both_sides() {
    let (err, script, _) = server_error(hello_bytes(VERSION + 1));
    assert!(matches!(err, Error::Version { local: VERSION, remote } if remote == VERSION + 1));
    assert_eq!(
        script.output,
        hello_bytes(VERSION),
        "server still announces its version"
    );

    let (err, _) = client_error(hello_bytes(VERSION + 1), &[]);
    assert!(matches!(err, Error::Version { remote, .. } if remote == VERSION + 1));
}

#[test]
fn oversized_lengths_fail_before_reading_the_payload() {
    let mut header = vec![RECORD];
    header.extend_from_slice(&u32::MAX.to_be_bytes());
    let mut reader = header.as_slice();
    assert!(matches!(
        read_any_frame(&mut reader),
        Err(Error::TooLarge { what: "record", .. })
    ));

    let mut header = vec![INVENTORY];
    header.extend_from_slice(&(u32::try_from(MAX_INVENTORY_FRAME).unwrap() + 1).to_be_bytes());
    assert!(matches!(
        read_any_frame(&mut header.as_slice()),
        Err(Error::TooLarge { .. })
    ));
}

#[test]
fn truncated_frames_are_not_mistaken_for_short_payloads() {
    let full = record_bytes(tree(1));
    for cut in 1..full.len() {
        assert!(
            matches!(read_any_frame(&mut &full[..cut]), Err(Error::Truncated)),
            "cut at {cut}"
        );
    }
    assert!(matches!(
        read_any_frame(&mut &full[..0]),
        Err(Error::Closed)
    ));
}

#[test]
fn rejects_malformed_remote_inventories() {
    let reject = |inventory: Vec<u8>| {
        let (err, script, fake) = server_error(concat(&[hello_bytes(VERSION), inventory]));
        assert_eq!(fake.imports, NONE);
        assert_eq!(
            script.frames().last().map(|(kind, _)| *kind),
            Some(ABORT),
            "server explains the rejection"
        );
        err
    };
    let mut unordered = Vec::new();
    encode_key(&mut unordered, tree(2));
    encode_key(&mut unordered, tree(1));
    assert!(matches!(
        reject(concat(&[
            frame(INVENTORY, &unordered),
            frame(INVENTORY_END, &2_u64.to_be_bytes())
        ])),
        Error::Inventory { side: "remote", .. }
    ));

    // Order is checked across frame boundaries, including repeats.
    let mut parts = inventory_bytes(&[tree(1)]);
    parts.truncate(parts.len() - 13);
    let repeated = concat(&[
        parts.clone(),
        parts,
        frame(INVENTORY_END, &2_u64.to_be_bytes()),
    ]);
    assert!(matches!(reject(repeated), Error::Inventory { .. }));

    assert!(matches!(
        reject(inventory_bytes(&[rel(1, 1), rel(1, 2)])),
        Error::Inventory {
            reason: "a candidate is released twice",
            ..
        }
    ));

    let mut wrong_count = inventory_bytes(&[tree(1)]);
    wrong_count.truncate(wrong_count.len() - 13);
    wrong_count.extend(frame(INVENTORY_END, &5_u64.to_be_bytes()));
    assert!(matches!(reject(wrong_count), Error::Protocol(_)));

    let mut unknown_kind = vec![7_u8];
    unknown_kind.extend_from_slice(&[0; 32]);
    assert!(matches!(
        reject(frame(INVENTORY, &unknown_kind)),
        Error::Protocol(reason) if reason.contains("unknown record kind")
    ));

    let mut partial_key = Vec::new();
    encode_key(&mut partial_key, rel(1, 1));
    partial_key.pop();
    assert!(matches!(
        reject(frame(INVENTORY, &partial_key)),
        Error::Protocol(_)
    ));

    assert!(matches!(reject(frame(INVENTORY, &[])), Error::Protocol(_)));
    assert!(matches!(
        reject(frame(INVENTORY_END, &[0; 7])),
        Error::Protocol(_)
    ));
    assert!(matches!(
        reject(frame(COMMITTED, &[0; 16])),
        Error::Protocol(_)
    ));
}

#[test]
fn server_requires_the_expected_record_in_order() {
    let preamble = || {
        concat(&[
            hello_bytes(VERSION),
            inventory_bytes(&[tree(1), tree(2), tree(9)]),
        ])
    };

    let (err, script, fake) = server_error(concat(&[preamble(), record_bytes(tree(2))]));
    assert!(matches!(err, Error::Protocol(reason) if reason.contains("expected")));
    assert_eq!(fake.imports, NONE, "nothing installed out of order");
    assert_eq!(script.frames().last().map(|(kind, _)| *kind), Some(ABORT));

    // A record whose key is right but whose payload is cut off is never imported.
    let mut cut = record_bytes(tree(1));
    cut.truncate(cut.len() - 1);
    let (err, _, fake) = server_error(concat(&[preamble(), cut]));
    assert!(matches!(err, Error::Truncated));
    assert_eq!(fake.imports, NONE);

    // The stream closes after one whole record: that record stays installed.
    let (err, script, fake) = server_error(concat(&[preamble(), record_bytes(tree(1))]));
    assert!(matches!(err, Error::Closed));
    assert_eq!(fake.imports, vec![tree(1)]);
    assert!(
        !script.frames().iter().any(|(kind, _)| *kind == COMMITTED),
        "no success before every record is installed"
    );

    // An Abort from the client stops the server.
    let (err, _, _) = server_error(concat(&[preamble(), frame(ABORT, b"client gave up")]));
    assert!(matches!(err, Error::Remote(reason) if reason == "client gave up"));
}

#[test]
fn client_checks_the_servers_commitment() {
    let local = [tree(1)];
    let server_inventory = [tree(1), tree(2)];
    let reply = |committed: [u8; 16]| {
        concat(&[
            hello_bytes(VERSION),
            inventory_bytes(&server_inventory),
            frame(COMMITTED, &committed),
            record_bytes(tree(2)),
        ])
    };

    let mut fake = Fake::with(&local);
    let stats = run_client(&mut fake, &mut Script::new(reply(committed_payload(0, 1)))).unwrap();
    assert_eq!(stats.received, 1);
    assert_eq!(fake.keys(), server_inventory.to_vec());

    let (err, fake) = client_error(reply(committed_payload(0, 2)), &local);
    assert!(matches!(err, Error::Protocol(_)));
    assert_eq!(fake.imports, NONE);

    let (err, _) = client_error(
        concat(&[
            hello_bytes(VERSION),
            inventory_bytes(&server_inventory),
            record_bytes(tree(2)),
        ]),
        &local,
    );
    assert!(matches!(err, Error::Protocol(reason) if reason.contains("expected committed")));

    let (err, _) = client_error(
        concat(&[hello_bytes(VERSION), frame(ABORT, b"no space left")]),
        &local,
    );
    assert!(matches!(err, Error::Remote(reason) if reason == "no space left"));
}

#[test]
fn client_detects_competing_evidence_without_sending_records() {
    let (err, fake) = client_error(
        concat(&[hello_bytes(VERSION), inventory_bytes(&[rel(4, 2)])]),
        &[tree(1), rel(4, 1)],
    );
    assert!(matches!(err, Error::ReleaseConflict { .. }));
    assert_eq!(fake.imports, NONE);
}

#[test]
fn export_failures_are_announced_in_both_directions() {
    struct Broken(Fake);
    impl Replica for Broken {
        fn inventory(&mut self) -> Result<Vec<RecordKey>, litze_store::Error> {
            self.0.inventory()
        }
        fn export(&self, _: RecordKey) -> Result<Vec<u8>, litze_store::Error> {
            Err(litze_store::Error::InvalidInput {
                reason: "disk on fire",
            })
        }
        fn import(&mut self, key: RecordKey, bytes: &[u8]) -> Result<(), litze_store::Error> {
            self.0.import(key, bytes)
        }
    }
    let mut script = Script::new(concat(&[hello_bytes(VERSION), inventory_bytes(&[])]));
    let err = run_client(&mut Broken(Fake::with(&[tree(1)])), &mut script).unwrap_err();
    assert!(matches!(err, Error::Store(_)));
    let frames = script.frames();
    assert!(matches!(frames.last(), Some((ABORT, reason)) if reason.ends_with(b"disk on fire")));
    let mut script = Script::new(concat(&[hello_bytes(VERSION), inventory_bytes(&[])]));
    let err = run_server(&mut Broken(Fake::with(&[tree(1)])), &mut script).unwrap_err();
    assert!(matches!(err, Error::Store(_)));
    let frames = script.frames();
    assert!(matches!(frames.last(), Some((ABORT, reason)) if reason.ends_with(b"disk on fire")));
}

#[test]
fn keys_round_trip_and_reject_invalid_local_inventories() {
    for key in [tree(1), rev(2), dec(3), rel(4, 5)] {
        let mut bytes = Vec::new();
        encode_key(&mut bytes, key);
        assert_eq!(bytes.len(), encoded_key_len(key));
        bytes.push(0xaa);
        assert_eq!(decode_key(&bytes).unwrap(), (key, &[0xaa][..]));
    }
    assert!(validate_inventory(&[tree(1), tree(1)], "local").is_err());
    assert!(validate_inventory(&[rel(1, 2), rel(1, 3)], "local").is_err());
    assert!(validate_inventory(&[tree(1), rev(1), dec(1), rel(1, 1), rel(2, 1)], "local").is_ok());
}

#[test]
fn abort_reasons_are_bounded() {
    let mut out = Vec::new();
    let long = Error::Protocol("é".repeat(MAX_ABORT_BYTES));
    let _ = abort(&mut out, long);
    let frames = parse(&out);
    assert!(frames[0].1.len() <= MAX_ABORT_BYTES);
    assert!(std::str::from_utf8(&frames[0].1).is_ok());
}

fn read_any_frame<S: Read>(stream: &mut S) -> Result<(u8, Vec<u8>), Error> {
    read_matching(
        stream,
        &[HELLO, INVENTORY, INVENTORY_END, RECORD, COMMITTED],
        RELEASE_KEY_LEN,
    )
}

#[test]
fn record_limit_excludes_the_exact_key_size() {
    for key in [tree(1), rev(1), dec(1), rel(1, 2)] {
        let mut header = vec![RECORD];
        header.extend_from_slice(
            &frame_len(MAX_RECORD_BYTES + encoded_key_len(key) + 1)
                .unwrap()
                .to_be_bytes(),
        );
        assert!(matches!(
            receive_record(
                &mut Fake::default(),
                &mut header.as_slice(),
                key,
                &mut Stats::default()
            ),
            Err(Error::TooLarge { .. })
        ));
        assert!(matches!(
            read_hello(&mut header.as_slice()),
            Err(Error::Protocol(_))
        ));
    }
}

#[test]
fn merged_inventory_must_fit_on_retry() {
    let a = [tree(1), rev(2)];
    let b = [tree(1), rev(3)];
    assert!(Plan::with_limit(&a, &b, 3).is_ok());
    for (local, remote) in [(&a, &b), (&b, &a)] {
        assert!(matches!(
            Plan::with_limit(local, remote, 2),
            Err(Error::TooLarge {
                len: 3,
                limit: 2,
                ..
            })
        ));
    }
}
