//! Shared 100,000-file fixture for the large examples.
//!
//! Include it with `#[path = "../../../examples/support/large.rs"] mod large;`.
//! Files live at `d000/f000.dat` through `d099/f999.dat`. Each holds 1,024
//! deterministic printable ASCII bytes without `"` or `\`, so JSON encoding
//! never escapes them. Contents repeat across directories: file `i` holds
//! blob `i % 1000`, and a `NNN:` prefix keeps the 1,000 blobs distinct.

use litze::Snapshot;

/// Files in the full fixture.
pub const FILES: usize = 100_000;

const FILE_BYTES: usize = 1024;
const BLOBS: usize = 1000;

/// Path of file `i`: directory `i / 1000`, file `i % 1000`.
pub fn path(i: usize) -> String {
    format!("d{:03}/f{:03}.dat", i / BLOBS, i % BLOBS)
}

/// 1,024 bytes of blob `i % 1000`.
pub fn content(i: usize) -> Vec<u8> {
    const ALPHABET: &[u8] = b" !#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[]^_`abcdefghijklmnopqrstuvwxyz{|}~";
    let blob = i % BLOBS;
    let mut bytes = format!("{blob:03}:").into_bytes();
    // xorshift64 seeded by the blob, never zero.
    let mut state = (blob as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    while bytes.len() < FILE_BYTES {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let pick = usize::try_from(state % ALPHABET.len() as u64).unwrap_or(0);
        bytes.push(ALPHABET.get(pick).copied().unwrap_or(b'.'));
    }
    bytes
}

/// The first `files` fixture files.
pub fn snapshot(files: usize) -> Snapshot {
    Snapshot::new((0..files).map(|i| (path(i), content(i))))
}
