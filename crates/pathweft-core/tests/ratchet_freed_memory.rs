//! Security review K-1 (23 Nov 2026, PENDING S-18): serialising a ratchet session, or saving or
//! loading a session file holding one, must not leave a copy of its secrets in memory that is
//! freed without being wiped. Part 1 of the fix (buffers sized in advance) made saving pass. Part 2
//! stores the session as a JSON object inside the file instead of an escaped string, so loading
//! no longer un-escapes it through serde_json's scratch buffer.
//!
//! This file is its own test binary, so it can install an allocator that scans every block as it
//! is freed. `Zeroizing` wipes the final buffer, but a buffer that grows by reallocation leaves the
//! old, unwiped blocks behind; the allocator below reports any freed block that still holds the
//! session's ratchet secret in hex.

use pathweft_core::ratchet::Session;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};

/// The secret used below, as the lowercase hex that `to_json` writes.
const NEEDLE: &[u8; 64] = b"5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a";

static SCANNING: AtomicBool = AtomicBool::new(false);
static LEAKED_BLOCKS: AtomicUsize = AtomicUsize::new(0);
/// A second needle, set at run time: raw key bytes (a message key is derived, not chosen).
static RAW_ACTIVE: AtomicBool = AtomicBool::new(false);
static RAW_NEEDLE: [AtomicU8; 32] = [const { AtomicU8::new(0) }; 32];
/// The scan state is global, so the tests in this file take turns.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct ScanOnFree;

unsafe impl GlobalAlloc for ScanOnFree {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if SCANNING.load(Ordering::SeqCst) && layout.size() >= 32 {
            // SAFETY: the block is still owned by the caller until System.dealloc below.
            let block = unsafe { std::slice::from_raw_parts(ptr, layout.size()) };
            let raw = RAW_ACTIVE.load(Ordering::SeqCst).then(|| {
                RAW_NEEDLE
                    .each_ref()
                    .map(|byte| byte.load(Ordering::SeqCst))
            });
            let held = match raw {
                Some(raw) => block.windows(raw.len()).any(|window| window == raw),
                None => block.windows(NEEDLE.len()).any(|window| window == NEEDLE),
            };
            if held {
                LEAKED_BLOCKS.fetch_add(1, Ordering::SeqCst);
            }
        }
        unsafe { System.dealloc(ptr, layout) }
    }
    // No `realloc` override: the default allocates, copies and calls `dealloc` on the old block,
    // so every block a growing buffer leaves behind is scanned.
}

#[global_allocator]
static ALLOCATOR: ScanOnFree = ScanOnFree;

#[test]
fn serialising_a_session_leaves_no_secret_in_freed_memory() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Any valid X25519 public key works as Bob's ratchet key here.
    let bob_secret = [0x11_u8; 32];
    let bob_public = pathweft_core::ratchet::x25519_public_key(&bob_secret);
    // Our sending ratchet secret is 0x5a repeated: `to_json` writes it as the hex in NEEDLE.
    let session = Session::init_alice(&[7; 32], [3; 128], bob_public, [0x5a; 32], None).unwrap();

    LEAKED_BLOCKS.store(0, Ordering::SeqCst);
    SCANNING.store(true, Ordering::SeqCst);
    let json = session.to_json();
    SCANNING.store(false, Ordering::SeqCst);

    assert!(
        json.as_bytes()
            .windows(NEEDLE.len())
            .any(|window| window == NEEDLE),
        "the test must look for a secret that to_json really writes"
    );
    let leaked = LEAKED_BLOCKS.load(Ordering::SeqCst);
    assert_eq!(
        leaked, 0,
        "{leaked} freed block(s) still held the session's ratchet secret"
    );
}

/// The shape before part 2 (version 4 and older), kept as a regression check: `to_json` output as
/// a JSON string, so saving escaped every quote; `to_zeroizing_json` is what the node's save uses.
#[test]
fn saving_a_session_file_shape_leaves_no_secret_in_freed_memory() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    #[derive(serde::Serialize)]
    struct SessionFile<'a> {
        version: u8,
        ratchet: &'a str,
        labels: Vec<u32>,
    }
    let bob_public = pathweft_core::ratchet::x25519_public_key(&[0x11; 32]);
    let session = Session::init_alice(&[7; 32], [3; 128], bob_public, [0x5a; 32], None).unwrap();
    let blob = session.to_json();
    let file = SessionFile {
        version: 4,
        ratchet: &blob,
        labels: (0..512).collect(),
    };

    LEAKED_BLOCKS.store(0, Ordering::SeqCst);
    SCANNING.store(true, Ordering::SeqCst);
    let bytes = pathweft_core::to_zeroizing_json(&file).unwrap();
    SCANNING.store(false, Ordering::SeqCst);

    assert!(
        bytes.len() > blob.len(),
        "the file must contain the escaped session"
    );
    let leaked = LEAKED_BLOCKS.load(Ordering::SeqCst);
    assert_eq!(
        leaked, 0,
        "{leaked} freed block(s) still held the session's ratchet secret"
    );
}

/// The node's session file: the session as a JSON object inside the file.
#[derive(serde::Serialize, serde::Deserialize)]
struct StoredFile {
    version: u8,
    ratchet: Session,
    labels: Vec<u32>,
}

fn file_bytes(escaped: bool) -> zeroize::Zeroizing<Vec<u8>> {
    let bob_public = pathweft_core::ratchet::x25519_public_key(&[0x11; 32]);
    let session = Session::init_alice(&[7; 32], [3; 128], bob_public, [0x5a; 32], None).unwrap();
    let file = StoredFile {
        version: 5,
        ratchet: session,
        labels: (0..512).collect(),
    };
    let mut value = serde_json::to_value(&file).unwrap();
    let _ = escaped;
    if escaped {
        // The old escaped-string form is no longer read; still build a string for the case.
        value["ratchet"] = serde_json::Value::String(file.ratchet.to_json().to_string());
    }
    let bytes = zeroize::Zeroizing::new(serde_json::to_vec(&value).unwrap());
    assert!(
        bytes.windows(NEEDLE.len()).any(|window| window == NEEDLE),
        "the file must contain the secret"
    );
    bytes
}

/// Loads the file and drops the result while freed blocks are scanned; returns how many held the
/// secret.
fn leaked_on_load(bytes: &[u8]) -> usize {
    LEAKED_BLOCKS.store(0, Ordering::SeqCst);
    SCANNING.store(true, Ordering::SeqCst);
    let file: StoredFile = serde_json::from_slice(bytes).unwrap();
    drop(file);
    SCANNING.store(false, Ordering::SeqCst);
    LEAKED_BLOCKS.load(Ordering::SeqCst)
}

/// Saving the version 5 shape: the session is serialised in place (twice, by the measuring pass
/// and the writing pass of `to_zeroizing_json`).
#[test]
fn saving_a_session_file_with_the_session_as_an_object_leaves_no_secret_in_freed_memory() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let bob_public = pathweft_core::ratchet::x25519_public_key(&[0x11; 32]);
    let file = StoredFile {
        version: 5,
        ratchet: Session::init_alice(&[7; 32], [3; 128], bob_public, [0x5a; 32], None).unwrap(),
        labels: (0..512).collect(),
    };
    LEAKED_BLOCKS.store(0, Ordering::SeqCst);
    SCANNING.store(true, Ordering::SeqCst);
    let bytes = pathweft_core::to_zeroizing_json(&file).unwrap();
    SCANNING.store(false, Ordering::SeqCst);
    assert!(
        bytes.windows(NEEDLE.len()).any(|window| window == NEEDLE),
        "the file must contain the secret"
    );
    let leaked = LEAKED_BLOCKS.load(Ordering::SeqCst);
    assert_eq!(
        leaked, 0,
        "{leaked} freed block(s) still held the session's ratchet secret"
    );
}

#[test]
fn loading_a_session_file_leaves_no_secret_in_freed_memory() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let bytes = file_bytes(false);
    let leaked = leaked_on_load(&bytes);
    assert_eq!(
        leaked, 0,
        "{leaked} freed block(s) still held the session's ratchet secret"
    );
}

/// E-132 clean break: the old escaped form is no longer read. The scan still sees copies from
/// parsing the string on the refusal path, so it remains a positive control for the scan.
#[test]
fn loading_the_old_escaped_form_is_refused() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let bytes = file_bytes(true);
    LEAKED_BLOCKS.store(0, Ordering::SeqCst);
    SCANNING.store(true, Ordering::SeqCst);
    let loaded = serde_json::from_slice::<StoredFile>(&bytes);
    SCANNING.store(false, Ordering::SeqCst);
    assert!(loaded.is_err(), "the old escaped session form is not read");
    assert!(
        LEAKED_BLOCKS.load(Ordering::SeqCst) > 0,
        "control: the scan sees copies from the refused input"
    );
}

/// The message key stored for skipped message `n` of the receiving chain, from the session's JSON.
fn skipped_key(session: &Session, n: u32) -> [u8; 32] {
    let json: serde_json::Value = serde_json::from_str(&session.to_json()).unwrap();
    let entry = json["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["n"] == n)
        .expect("a stored skipped key");
    let mut key = [0_u8; 32];
    hex::decode_to_slice(entry["mk"].as_str().unwrap(), &mut key).unwrap();
    key
}

/// Runs `step` while freed blocks are scanned for `key`; returns how many held it.
fn leaked_during(key: [u8; 32], step: impl FnOnce()) -> usize {
    for (slot, byte) in RAW_NEEDLE.iter().zip(key) {
        slot.store(byte, Ordering::SeqCst);
    }
    LEAKED_BLOCKS.store(0, Ordering::SeqCst);
    RAW_ACTIVE.store(true, Ordering::SeqCst);
    SCANNING.store(true, Ordering::SeqCst);
    step();
    SCANNING.store(false, Ordering::SeqCst);
    RAW_ACTIVE.store(false, Ordering::SeqCst);
    LEAKED_BLOCKS.load(Ordering::SeqCst)
}

/// Security review finding K-2 (S-22): the session kept skipped message keys inline in a
/// `VecDeque`. Growing it moved the keys and freed the old buffer unwiped, and using the oldest
/// stored key (or dropping it at the 2000-key limit) left its bytes in the vacated slot. Each key
/// now lives in its own box, wiped when dropped, so the queue only moves pointers.
#[test]
fn skipped_message_keys_leave_no_copy_in_freed_memory() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (alice_id, bob_id) = (
        pathweft_core::Identity::generate().unwrap(),
        pathweft_core::Identity::generate().unwrap(),
    );
    let mut alice = pathweft_core::ratchet::start_session(
        &alice_id,
        bob_id.public_key(),
        None,
        [0x21; 32],
        [0x22; 32],
    )
    .unwrap();
    let mut sent = Vec::new();
    for n in 0..10_u8 {
        let (next, header, ciphertext) = alice.encrypt(&[n; 16]).unwrap();
        alice = next;
        sent.push((header, ciphertext));
    }
    let (bob, _) = pathweft_core::ratchet::accept_first_flight_for(
        &bob_id,
        alice_id.public_key(),
        None,
        &sent[0].0,
        &sent[0].1,
        [0x23; 32],
    )
    .unwrap();
    // Message 9 first: keys for 1 to 8 are stored. Learn them from an unscanned run.
    let (learn, _) = bob.decrypt(&sent[9].0, &sent[9].1, [0x24; 32]).unwrap();
    let first = skipped_key(&learn, 1);
    drop(learn);

    // Storing eight keys grows the queue: the outgrown buffers still hold key 1.
    let mut after_nine = None;
    let grown = leaked_during(first, || {
        after_nine = Some(bob.decrypt(&sent[9].0, &sent[9].1, [0x24; 32]).unwrap().0);
    });
    let after_nine = after_nine.unwrap();
    // Message 1 uses the oldest stored key; the new session no longer lists it, and is then
    // dropped. (`after_nine` still holds key 1 legitimately and is not freed here.)
    let used_left = leaked_during(first, || {
        let (after_one, _) = after_nine
            .decrypt(&sent[1].0, &sent[1].1, [0x25; 32])
            .unwrap();
        assert_eq!(after_one.skipped_len(), 7);
        drop(after_one);
    });
    assert_eq!(
        (grown, used_left),
        (0, 0),
        "freed blocks holding (a stored key while the queue grew, a used key)"
    );
}

/// S-22: the node keeps a contact's sessions in a list (`Vec`) that grows and shrinks. Holding
/// each session in a box keeps its chain keys out of the list's buffer; the control shows what a
/// list of inline sessions leaves behind when it grows.
fn leaked_by_a_growing_list(boxed: bool) -> usize {
    let bob_public = pathweft_core::ratchet::x25519_public_key(&[0x11; 32]);
    let session = Session::init_alice(&[7; 32], [3; 128], bob_public, [0x5a; 32], None).unwrap();
    // The sending ratchet secret is 0x5a repeated; inline, the session holds those raw bytes.
    leaked_during([0x5a; 32], || {
        if boxed {
            let mut list: Vec<Box<Session>> = Vec::with_capacity(1);
            for _ in 0..5 {
                list.push(Box::new(session.clone()));
            }
            list.remove(0);
        } else {
            let mut list: Vec<Session> = Vec::with_capacity(1);
            for _ in 0..5 {
                list.push(session.clone());
            }
            list.remove(0);
        }
    })
}

#[test]
fn a_growing_list_of_boxed_sessions_leaves_no_secret_in_freed_memory() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert_eq!(leaked_by_a_growing_list(true), 0);
    assert!(
        leaked_by_a_growing_list(false) > 0,
        "the control: inline sessions leave copies the scan detects"
    );
}
