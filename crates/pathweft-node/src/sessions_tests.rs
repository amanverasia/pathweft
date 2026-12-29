//! Session-store tests for slice 3a part 1: the version 2 file, the guard API, session start,
//! encrypt, the two-step receive, the race rule and the forward-secrecy check. Two stores (two
//! nodes) are driven by hand: nothing here touches a socket.
use super::*;
use pathweft_core::{
    Identity, Inner,
    ratchet::{accept_first_flight_for, start_session},
};
use sha2::{Digest, Sha256};
use std::{fs, sync::atomic::AtomicU64};

const T0: u64 = CLOCK_SET_MS + 1_000_000;

fn h32(label: &str) -> [u8; 32] {
    Sha256::digest(label.as_bytes()).into()
}

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        Self(PathBuf::from(format!(
            "/tmp/pw-flow-{}",
            Uuid::new_v4().simple()
        )))
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// One node: an identity and its session store in a private directory.
struct Side {
    _dir: Dir,
    store: Arc<SessionStore>,
    identity: Identity,
    seed: u8,
    tag: String,
    counter: AtomicU64,
}

/// A message on the wire between two sides.
#[derive(Clone, Debug)]
struct Wire {
    header: Header,
    ciphertext: Vec<u8>,
    label: Label,
    text: String,
}

#[derive(Debug, PartialEq, Eq)]
enum Got {
    Text {
        text: String,
        kind: ReceiveKind,
        started: Option<FirstFlight>,
        replacement: Option<HelloIssue>,
    },
    Duplicate,
    Undecryptable(UndecryptableReason, bool),
}

impl Got {
    fn text(&self) -> &str {
        match self {
            Got::Text { text, .. } => text,
            other => panic!("expected a message, got {other:?}"),
        }
    }
}

impl Side {
    fn new(seed: u8, tag: &str) -> Side {
        let dir = Dir::new();
        let identity = Identity::from_seed([seed; 32]).unwrap();
        let store =
            Arc::new(SessionStore::open(dir.0.join("sessions"), identity.id(), 256).unwrap());
        Side {
            _dir: dir,
            store,
            identity,
            seed,
            tag: tag.into(),
            counter: AtomicU64::new(0),
        }
    }

    fn id(&self) -> NodeId {
        self.identity.id()
    }

    fn key(&self) -> PublicKey {
        self.identity.public_key()
    }

    fn fresh(&self) -> [u8; 32] {
        let n = self.counter.fetch_add(1, Ordering::Relaxed);
        h32(&format!("flow/{}/{}/{n}", self.tag, self.seed))
    }

    fn path(&self, peer: &Side) -> PathBuf {
        self.store.path(peer.id())
    }

    fn bytes(&self, peer: &Side) -> Vec<u8> {
        fs::read(self.path(peer)).unwrap_or_default()
    }

    /// The contact file as the store would load it (no repair).
    fn file(&self, peer: &Side) -> SessionFile {
        serde_json::from_slice(&fs::read(self.path(peer)).unwrap()).unwrap()
    }

    /// `self` issues a hello key to `peer`, who stores it.
    async fn offer_hello(&self, peer: &Side) -> HelloIssue {
        let issue = self
            .store
            .issue_hello(peer.id(), T0)
            .await
            .unwrap()
            .unwrap();
        peer.store
            .record_peer_hello(self.id(), issue.id, issue.hk_public, Uuid::new_v4(), T0)
            .await
            .unwrap();
        issue
    }

    /// Start a session with `peer` as the initiator, using the stored hello key if asked.
    async fn begin(&self, peer: &Side, hello: bool) -> FirstFlight {
        let guard = self.store.lock(peer.id()).await.unwrap();
        let hello = hello.then(|| {
            self.store
                .peer_hello_locked(&guard)
                .unwrap()
                .expect("a hello key was offered")
        });
        let ek = self.fresh();
        let session = start_session(&self.identity, peer.key(), hello, ek, self.fresh()).unwrap();
        let first_flight = FirstFlight::of(hello.map(|(id, _)| id));
        self.store
            .begin_session_initiator_locked(
                &guard,
                &session,
                first_flight,
                x25519_public_key(&ek),
                T0,
            )
            .unwrap();
        first_flight
    }

    async fn try_send(&self, peer: &Side, text: &str) -> Result<Wire> {
        let guard = self.store.lock(peer.id()).await?;
        let inner = Inner::Text {
            id: Uuid::new_v4(),
            text: text.into(),
            reply: None,
        };
        let sealed = self
            .store
            .encrypt_locked(&guard, &inner.to_bytes().unwrap())?;
        Ok(Wire {
            header: sealed.header,
            ciphertext: sealed.ciphertext,
            label: sealed.label,
            text: text.into(),
        })
    }

    async fn send(&self, peer: &Side, text: &str) -> Wire {
        self.try_send(peer, text).await.unwrap()
    }

    /// Receive: `try_receive_locked`, then commit.
    async fn recv(&self, from: &Side, wire: &Wire) -> Got {
        self.recv_with(from, wire, false).await
    }

    async fn recv_with(&self, from: &Side, wire: &Wire, label_known: bool) -> Got {
        let guard = self.store.lock(from.id()).await.unwrap();
        let received = self
            .store
            .try_receive_locked(
                &guard,
                &self.identity,
                from.key(),
                &wire.header,
                &wire.ciphertext,
                label_known,
                self.fresh(),
                T0,
                true,
            )
            .unwrap();
        match received {
            Received::Message(pending) => {
                let inner = Inner::from_bytes(&pending.plaintext).unwrap();
                assert_eq!(pending.label, wire.label);
                let (kind, started) = (pending.kind, pending.started);
                let committed = self
                    .store
                    .commit_receive_locked(&guard, pending, T0, Instant::now())
                    .unwrap();
                assert!(!committed.hello_deletion_pending);
                let (_, payload) = inner.into_payload().unwrap();
                let pathweft_core::Payload::Text { text, .. } = payload else {
                    panic!("not text")
                };
                Got::Text {
                    text,
                    kind,
                    started,
                    replacement: committed.replacement,
                }
            }
            Received::Duplicate { label, .. } => {
                assert_eq!(label, wire.label);
                Got::Duplicate
            }
            Received::Filtered => panic!("the test installed no receive filter"),
            Received::Deferred { .. } => panic!("unexpected deferred restart"),
            Received::RestartRequested { .. } => panic!("unexpected strict restart request"),
            Received::Undecryptable {
                reason, live_chain, ..
            } => Got::Undecryptable(reason, live_chain),
        }
    }
}

/// Deliver `wire` to `to` and assert it arrived as `wire.text`.
async fn deliver(to: &Side, from: &Side, wire: &Wire) {
    let got = to.recv(from, wire).await;
    assert_eq!(got.text(), wire.text);
}

fn roles(file: &SessionFile) -> Vec<(Role, bool)> {
    file.sessions
        .iter()
        .map(|record| (record.role, record.retired))
        .collect()
}

// ---- file shape, version 1, size bound ----------------------------------------------------------

#[tokio::test]
async fn a_version_1_file_loads_reads_change_nothing_and_the_next_save_writes_version_3() {
    let a = Side::new(1, "a");
    let b = Side::new(2, "b");
    a.store.issue_hello(b.id(), T0).await.unwrap().unwrap();
    // Turn the version 2 file into what slice 2 wrote.
    let mut value: serde_json::Value = serde_json::from_slice(&a.bytes(&b)).unwrap();
    let object = value.as_object_mut().unwrap();
    object.insert("version".into(), 1.into());
    for field in [
        "peer_secure_seen",
        "next_session_id",
        "sessions",
        "active",
        "seen_eks",
    ] {
        object.remove(field).expect("a version 2 field");
    }
    let v1 = serde_json::to_vec(&value).unwrap();
    fs::write(a.path(&b), &v1).unwrap();
    // Reads work and write nothing.
    assert_eq!(a.store.list(b.id()).await.unwrap().unwrap().keys.len(), 1);
    assert!(!a.store.has_session(b.id()).await.unwrap());
    assert!(!a.store.peer_secure_seen(b.id()).await.unwrap());
    assert!(a.store.active_summary(b.id()).await.unwrap().is_none());
    assert_eq!(a.bytes(&b), v1);
    // The next change writes version 3 and keeps the key.
    a.store.issue_hello(b.id(), T0).await.unwrap().unwrap();
    let file = a.file(&b);
    assert_eq!(file.version, 3);
    assert_eq!(file.issued.len(), 2);
    assert!(file.sessions.is_empty() && file.next_session_id == 1);
    // A version 1 file holding session state is refused.
    let object = value.as_object_mut().unwrap();
    object.insert("sessions".into(), serde_json::json!([]));
    object.insert("next_session_id".into(), 7.into());
    fs::write(a.path(&b), serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(a.store.list(b.id()).await.is_err());
}

#[tokio::test]
async fn damaged_session_files_are_refused() {
    let a = Side::new(1, "a");
    let b = Side::new(2, "b");
    b.offer_hello(&a).await;
    a.begin(&b, false).await;
    let good = a.bytes(&b);
    let text = String::from_utf8(good.clone()).unwrap();
    let with = |edit: &dyn Fn(&mut serde_json::Value)| {
        let mut value: serde_json::Value = serde_json::from_slice(&good).unwrap();
        edit(&mut value);
        fs::write(a.path(&b), serde_json::to_vec(&value).unwrap()).unwrap();
        a.store.load_raw(b.id()).is_err()
    };
    assert!(with(&|v| v["active"] = 99.into()), "active record missing");
    assert!(
        with(&|v| v["sessions"][0]["retired"] = true.into()),
        "active retired"
    );
    assert!(with(&|v| v["sessions"][0]["id"] = 0.into()));
    assert!(with(
        &|v| v["sessions"][0]["peer_ek_pub"] = v["sessions"][0]["our_ek_pub"].clone()
    ));
    assert!(with(
        &|v| v["sessions"][0]["our_ek_pub"] = serde_json::Value::Null
    ));
    assert!(with(&|v| v["sessions"][0]["hello_id"] = 5.into()));
    assert!(with(&|v| v["sessions"][0]["ratchet"] = "{}".into()));
    assert!(with(&|v| v["sessions"][0]["extra"] = 1.into()));
    assert!(with(&|v| v["sessions"][0]["role"] = "observer".into()));
    assert!(with(&|v| v["sessions"][0]["first_flight"] = "maybe".into()));
    assert!(with(&|v| v["seen_eks"] = serde_json::json!(["AB"])));
    assert!(with(
        &|v| v["sessions"][0]["sends_since_last_receive"] = 951.into()
    ));
    // 129 first-flight keys, 5 records, 513 labels.
    assert!(with(&|v| v["seen_eks"] = serde_json::Value::Array(
        (0..129).map(|_| format!("{:064x}", 1).into()).collect()
    )));
    assert!(with(&|v| {
        let record = v["sessions"][0].clone();
        v["sessions"] = serde_json::Value::Array(vec![record; 5]);
        v["next_session_id"] = 9.into();
    }));
    assert!(with(&|v| v["sessions"][0]["seen_labels"] =
        serde_json::Value::Array(
            (0..513)
                .map(|n| serde_json::json!({"ratchet_pub": format!("{:064x}", 1), "n": n}))
                .collect()
        )));
    // The original still loads.
    fs::write(a.path(&b), &text).unwrap();
    assert!(a.store.load_raw(b.id()).unwrap().is_some());
}

/// Two skip jumps of 1000 (the first message accepted is number 1000, then number 2001) leave a
/// responder session holding the full 2000 stored skipped keys.
fn worst_case_session(group: Option<NodeId>) -> Session {
    let a = Identity::from_seed([31; 32]).unwrap();
    let b = Identity::from_seed([32; 32]).unwrap();
    let mut alice = match group {
        Some(group) => {
            ratchet::start_group_session(&a, b.public_key(), group, None, h32("ek"), h32("ratchet"))
        }
        None => start_session(&a, b.public_key(), None, h32("ek"), h32("ratchet")),
    }
    .unwrap();
    let mut wires = Vec::new();
    for n in 0..2002 {
        let (next, header, ciphertext) = alice.encrypt(b"x").unwrap();
        alice = next;
        if n == 1000 || n == 2001 {
            wires.push((header, ciphertext));
        }
    }
    let (header, ciphertext) = &wires[0];
    let (bob, _) = match group {
        Some(group) => ratchet::accept_group_first_flight(
            &b,
            a.public_key(),
            group,
            None,
            header,
            ciphertext,
            h32("fresh1"),
        ),
        None => {
            accept_first_flight_for(&b, a.public_key(), None, header, ciphertext, h32("fresh1"))
        }
    }
    .unwrap();
    let (bob, _) = bob
        .decrypt(&wires[1].0, &wires[1].1, h32("fresh2"))
        .unwrap();
    assert_eq!(bob.skipped_len(), 2000);
    bob
}

/// The worst case the bounds allow: four sessions with 2000 skipped keys each, 512 labels each
/// (ten-digit numbers), 128 first-flight keys, 64 hello keys, a peer hello and 8 envelope ids.
fn worst_case_file(store: &SessionStore, owner: NodeId, contact: NodeId) -> SessionFile {
    let blob = RatchetBlob::from_session(&worst_case_session(None));
    let mut file = SessionFile::fresh(owner, contact, T0);
    for _ in 0..MAX_UNUSED_KEYS {
        file.new_key(T0).unwrap();
    }
    for key in &mut file.issued {
        key.envelopes = (0..MAX_ENVELOPES).map(|_| Uuid::new_v4()).collect();
        key.last_queued_ms = Some(u64::MAX);
    }
    file.peer_hello = Some(PeerHello {
        id: u64::MAX,
        hk_public: [0xab; 32],
    });
    file.peer_hello_envelopes = (0..MAX_ENVELOPES).map(|_| Uuid::new_v4()).collect();
    file.seen_eks = (0..MAX_SEEN_EKS)
        .map(|i| Key32(h32(&format!("ek{i}"))))
        .collect();
    for index in 0..MAX_SESSIONS {
        let id = file.allocate_session_id().unwrap();
        file.sessions.push(SessionRecord {
            id,
            role: Role::Responder,
            ratchet: blob.clone(),
            first_flight: FirstFlight::Hello,
            hello_id: Some(u64::MAX),
            our_ek_pub: None,
            peer_ek_pub: Some(Key32(h32(&format!("peer{index}")))),
            started_ms: u64::MAX,
            retired: index >= 2,
            pending: index == 1,
            retired_ms: (index >= 2).then_some(u64::MAX),
            ack_due: false,
            seen_labels: (0..MAX_SEEN_LABELS)
                .map(|n| Label {
                    ratchet_pub: h32(&format!("label{index}/{n}")),
                    n: u32::MAX - n as u32,
                })
                .collect(),
            sends_since_last_receive: MAX_SENDS_SINCE_RECEIVE,
            catch_up_spent: 0,
            summary_spent: 0,
            recent_send_pubs: (0..MAX_RECENT_SEND_PUBS)
                .map(|n| Key32(h32(&format!("send{index}/{n}"))))
                .collect(),
        });
    }
    file.active = Some(1);
    for _ in 0..MAX_RESTART_LOG {
        file.push_restart_log(u64::MAX, RestartHow::Confirmed, Some(FirstFlight::Hello))
            .unwrap();
    }
    file.refused_eks = (0..MAX_REFUSED_EKS)
        .map(|i| Key32(h32(&format!("refused{i}"))))
        .collect();
    file.strict_restart = true;
    file.restart_request = Some(RestartRequest {
        ek_pub: h32("req"),
        hello_id: Some(u64::MAX),
        first_flight: FirstFlight::Hello,
        received_ms: u64::MAX,
        approved: false,
    });
    store.save(&file).unwrap();
    file
}

#[tokio::test]
async fn scoped_peer_file_checks_scope_and_shares_the_existing_session_budgets() {
    let dir = Dir::new();
    let peer = Identity::from_seed([31; 32]).unwrap().id();
    let owner = Identity::from_seed([32; 32]).unwrap().id();
    let group = Identity::from_seed([33; 32]).unwrap().id();
    let store = SessionStore::open(dir.0.join("sessions"), owner, 256).unwrap();
    let guard = store.lock(peer).await.unwrap();
    let mut personal = worst_case_file(&store, owner, peer);
    let record = personal.sessions.last().unwrap().clone();
    let mut scoped = SessionFile::fresh(owner, peer, T0);
    scoped.next_session_id = personal.next_session_id;
    scoped.sessions.push(SessionRecord {
        ratchet: RatchetBlob::from_session(&worst_case_session(Some(group))),
        ..record
    });
    scoped.version = scoped.current_version();
    personal.group_scopes.insert(group, scoped.clone());
    assert!(
        store
            .save(&personal)
            .unwrap_err()
            .to_string()
            .contains("too many sessions")
    );
    assert_eq!(
        store.load_raw(peer).unwrap().unwrap().version,
        VERSION_RATCHET_OBJECT
    );
    personal.sessions.pop();
    let mut excess_hello = personal.clone();
    excess_hello
        .group_scopes
        .get_mut(&group)
        .unwrap()
        .new_key(T0)
        .unwrap();
    assert!(
        store
            .save(&excess_hello)
            .unwrap_err()
            .to_string()
            .contains("too many hello keys")
    );
    let mut excess_replay = personal.clone();
    excess_replay
        .group_scopes
        .get_mut(&group)
        .unwrap()
        .seen_eks
        .push(Key32([42; 32]));
    store.save(&excess_replay).unwrap();
    let trimmed = store.load_raw(peer).unwrap().unwrap();
    assert_eq!(trimmed.seen_eks, personal.seen_eks);
    assert!(trimmed.group_scopes[&group].seen_eks.is_empty());

    let mut wrong_personal = personal.clone();
    wrong_personal.sessions.last_mut().unwrap().ratchet = scoped.sessions[0].ratchet.clone();
    assert!(
        store
            .save(&wrong_personal)
            .unwrap_err()
            .to_string()
            .contains("personal session record belongs to a group scope")
    );
    let mut wrong_group = personal.clone();
    wrong_group.group_scopes.clear();
    wrong_group.group_scopes.insert(peer, scoped);
    assert!(
        store
            .save(&wrong_group)
            .unwrap_err()
            .to_string()
            .contains("different scope")
    );
    store.save(&personal).unwrap();
    let bytes = fs::metadata(store.path(peer)).unwrap().len();
    eprintln!("scoped session file: {bytes} bytes of {MAX_FILE_BYTES}");
    assert!(bytes <= MAX_FILE_BYTES as u64);
    drop(guard);
    drop(store);
    let store = SessionStore::open(dir.0.join("sessions"), owner, 256).unwrap();
    let _guard = store.lock(peer).await.unwrap();
    let mut after = store.load_raw(peer).unwrap().unwrap();
    assert_eq!(after.version, VERSION_GROUP_SCOPES);
    assert_eq!(after.active, personal.active);
    assert_eq!(
        after.group_scopes[&group].sessions[0]
            .ratchet
            .session()
            .unwrap()
            .skipped_len(),
        2000
    );
    after.group_scopes.clear();
    store.save(&after).unwrap();
    assert_eq!(
        store.load_raw(peer).unwrap().unwrap().version,
        VERSION_RATCHET_OBJECT
    );
}

/// E-23: the expire pass stamps skipped keys that have no time (made by an older build or under an
/// unset clock), keeps them for 8 days from then and deletes them after; with an unset clock it
/// neither stamps nor deletes (the 2000-key count limit alone applies). Saving stamps new keys.
#[tokio::test]
async fn skipped_keys_are_stamped_by_the_expire_pass_and_deleted_after_eight_days() {
    let dir = Dir::new();
    let (owner, contact) = (
        Identity::from_seed([1; 32]).unwrap().id(),
        Identity::from_seed([2; 32]).unwrap().id(),
    );
    let store = SessionStore::open(dir.0.join("sessions"), owner, 256).unwrap();
    // The in-memory file was never stamped (saving stamps only the copy it writes).
    let mut file = worst_case_file(&store, owner, contact);
    let made = |file: &SessionFile| -> Vec<u64> {
        file.sessions
            .iter()
            .flat_map(|record| record.ratchet.session.skipped_made_ms())
            .collect()
    };
    assert!(made(&file).iter().all(|at| *at == 0));
    let total = made(&file).len();
    assert_eq!(total, 2000 * MAX_SESSIONS);
    // Unset clock: nothing is stamped or deleted.
    let outcome = file.expire(CLOCK_SET_MS - 1);
    assert_eq!(outcome.skipped_expired, 0);
    assert!(made(&file).iter().all(|at| *at == 0));
    // The first pass with a set clock stamps every key and deletes none.
    let outcome = file.expire(T0);
    assert!(outcome.changed);
    assert_eq!(outcome.skipped_expired, 0);
    assert!(made(&file).iter().all(|at| *at == T0));
    // Exactly 8 days later they are kept; a millisecond later they are all deleted.
    let outcome = file.expire(T0 + SKIPPED_KEY_MAX_AGE_MS);
    assert_eq!(outcome.skipped_expired, 0);
    assert!(!outcome.changed);
    let outcome = file.expire(T0 + SKIPPED_KEY_MAX_AGE_MS + 1);
    assert_eq!(outcome.skipped_expired, total);
    assert!(outcome.changed);
    assert!(made(&file).is_empty());
    // What `save` wrote: every key stamped with the device clock at the time of the save.
    let on_disk = store.load_raw(contact).unwrap().unwrap();
    assert!(made(&on_disk).iter().all(|at| *at >= CLOCK_SET_MS));
    assert_eq!(made(&on_disk).len(), total);
}

#[tokio::test]
async fn the_worst_case_file_saves_loads_and_fits_the_bound_with_margin() {
    let dir = Dir::new();
    let (owner, contact) = (
        Identity::from_seed([1; 32]).unwrap().id(),
        Identity::from_seed([2; 32]).unwrap().id(),
    );
    let store = SessionStore::open(dir.0.join("sessions"), owner, 256).unwrap();
    let session = worst_case_session(None);
    let json_len = session.to_json().len();
    let file = worst_case_file(&store, owner, contact);
    let on_disk = fs::metadata(store.path(contact)).unwrap().len() as usize;
    let record_len = serde_json::to_vec(&file.sessions[0]).unwrap().len();
    // Skipped numbers here have four digits; a long-lived session could have up to ten.
    let extra_digits = 6 * 2000 * MAX_SESSIONS;
    println!(
        "MEASURED session.to_json() with 2000 skipped keys: {json_len} bytes; one record (ratchet as an object, 512 labels): {record_len}; whole file with 4 sessions: {on_disk}; with ten-digit skipped numbers: {}; bound: {MAX_FILE_BYTES}",
        on_disk + extra_digits
    );
    assert!(
        on_disk + extra_digits <= MAX_FILE_BYTES * 85 / 100,
        "margin is under 15%"
    );
    // The core library's bound for a session in the old string form is 512 KiB.
    assert!(json_len < 512 * 1024 * 80 / 100, "per-record bound margin");
    // It loads back whole and every session parses.
    let loaded = store.load_raw(contact).unwrap().unwrap();
    assert_eq!(loaded.sessions.len(), 4);
    assert_eq!(loaded.sessions[3].seen_labels.len(), MAX_SEEN_LABELS);
    assert_eq!(loaded.issued.len(), MAX_UNUSED_KEYS);
    assert_eq!(loaded.seen_eks.len(), MAX_SEEN_EKS);
    assert_eq!(
        loaded.sessions[0].ratchet.session().unwrap().skipped_len(),
        2000
    );
    // A change to it (a lock, an operation) saves again.
    let guard = store.lock(contact).await.unwrap();
    assert!(
        store
            .note_hello_queued_locked(&guard, file.issued[0].id, Uuid::new_v4(), T0)
            .unwrap()
    );
}

#[tokio::test]
async fn a_save_over_the_bound_is_refused_and_the_old_file_is_untouched() {
    let dir = Dir::new();
    let (owner, contact) = (
        Identity::from_seed([1; 32]).unwrap().id(),
        Identity::from_seed([2; 32]).unwrap().id(),
    );
    let store = SessionStore::open(dir.0.join("sessions"), owner, 256)
        .unwrap()
        .with_max_file_bytes(3000);
    let mut refused = false;
    for _ in 0..20 {
        let before = fs::read(store.path(contact)).unwrap_or_default();
        match store.issue_hello(contact, T0).await {
            Ok(Some(_)) => {}
            Ok(None) => unreachable!(),
            Err(error) => {
                assert!(error.to_string().contains("size limit"), "{error}");
                // The old file is byte for byte what it was, loads, and no temporary is left.
                assert_eq!(fs::read(store.path(contact)).unwrap(), before);
                assert!(store.list(contact).await.unwrap().is_some());
                let names: Vec<_> = fs::read_dir(dir.0.join("sessions"))
                    .unwrap()
                    .map(|e| e.unwrap().file_name().into_string().unwrap())
                    .collect();
                assert_eq!(names, vec![format!("{contact}.json")]);
                refused = true;
                break;
            }
        }
    }
    assert!(refused, "the bound was never reached");
}

// ---- locking ------------------------------------------------------------------------------------

#[tokio::test]
async fn a_held_guard_can_run_every_locked_operation_and_blocks_only_its_own_contact() {
    let a = Side::new(1, "a");
    let (b, c) = (Side::new(2, "b"), Side::new(3, "c"));
    let guard = a.store.lock(b.id()).await.unwrap();
    // Every _locked operation completes while this task holds the guard.
    let work = async {
        let s = &a.store;
        let issue = s.issue_hello_locked(&guard, T0).unwrap().unwrap();
        assert!(
            s.record_peer_hello_locked(&guard, 5, [5; 32], Uuid::new_v4(), T0)
                .unwrap()
        );
        let envelope = Uuid::new_v4();
        assert!(
            s.note_hello_queued_locked(&guard, issue.id, envelope, T0)
                .unwrap()
        );
        assert!(s.mark_hello_acked_locked(&guard, envelope).unwrap());
        assert!(!s.hello_accepted_envelope_locked(&guard, envelope).unwrap());
        assert!(s.hello_secret_locked(&guard, issue.id).unwrap().is_some());
        assert_eq!(s.peer_hello_locked(&guard).unwrap(), Some((5, [5; 32])));
        assert!(!s.expire_locked(&guard, T0).unwrap().changed);
        assert_eq!(s.list_locked(&guard).unwrap().unwrap().keys.len(), 1);
        assert!(!s.has_session_locked(&guard).unwrap());
        assert!(!s.peer_secure_seen_locked(&guard).unwrap());
        assert!(s.active_summary_locked(&guard).unwrap().is_none());
        let consumed = s
            .consume_hello_locked(&guard, issue.id, T0, Instant::now())
            .unwrap();
        assert!(consumed.replacement.is_some());
        assert!(s.hello_secret_locked(&guard, issue.id).unwrap().is_none());
    };
    tokio::time::timeout(Duration::from_secs(5), work)
        .await
        .expect("locked operations must not wait for the lock their own guard holds");
    // A second task for the same contact waits until the guard drops ...
    let waiting = {
        let store = a.store.clone();
        let contact = b.id();
        tokio::spawn(async move { store.issue_hello(contact, T0).await.unwrap().unwrap().id })
    };
    // ... while a different contact is not blocked at all.
    tokio::time::timeout(Duration::from_secs(5), a.store.issue_hello(c.id(), T0))
        .await
        .expect("a different contact must not block")
        .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        !waiting.is_finished(),
        "the same contact must wait for the guard"
    );
    drop(guard);
    let id = tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .expect("the waiter proceeds once the guard drops")
        .unwrap();
    assert!(id >= 1);
}

#[tokio::test]
async fn a_guard_from_another_store_is_refused() {
    let a = Side::new(1, "a");
    let other = Side::new(1, "other");
    let b = Side::new(2, "b");
    let foreign = other.store.lock(b.id()).await.unwrap();
    let error = a.store.issue_hello_locked(&foreign, T0).unwrap_err();
    assert!(error.to_string().contains("another session store"));
    assert!(a.store.list_locked(&foreign).is_err());
    assert!(a.bytes(&b).is_empty(), "nothing was written");
}

// ---- session start, send, receive ---------------------------------------------------------------

#[tokio::test]
async fn a_hello_first_flight_two_way_exchange_and_the_hello_key_is_consumed() {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    let hello = b.offer_hello(&a).await;
    assert!(!a.store.peer_secure_seen(b.id()).await.unwrap());
    assert_eq!(a.begin(&b, true).await, FirstFlight::Hello);
    // The peer's one-time hello is cleared once used.
    assert!(a.store.peer_hello(b.id()).await.unwrap().is_none());
    let summary = a.store.active_summary(b.id()).await.unwrap().unwrap();
    assert_eq!(
        (summary.role, summary.first_flight),
        (Role::Initiator, FirstFlight::Hello)
    );
    assert!(!summary.established);
    // Having a session is not the same as the peer having spoken Secure.
    assert!(a.store.has_session(b.id()).await.unwrap());
    assert!(!a.store.peer_secure_seen(b.id()).await.unwrap());
    let w1 = a.send(&b, "one").await;
    let w2 = a.send(&b, "two").await;
    assert_eq!(w1.header.init.unwrap().hello_id, Some(hello.id));
    assert_eq!((w1.header.n, w2.header.n), (0, 1));
    // B accepts the first flight: new session, hello key deleted after, one replacement issued.
    assert!(
        b.store
            .hello_secret_locked(&b.store.lock(a.id()).await.unwrap(), hello.id)
            .unwrap()
            .is_some()
    );
    let got = b.recv(&a, &w1).await;
    let Got::Text {
        text,
        kind,
        started,
        replacement,
    } = got
    else {
        panic!()
    };
    assert_eq!(
        (text.as_str(), kind, started),
        ("one", ReceiveKind::New, Some(FirstFlight::Hello))
    );
    let replacement = replacement.expect("one replacement hello key");
    assert!(replacement.id > hello.id);
    let snapshot = b.store.list(a.id()).await.unwrap().unwrap();
    assert!(snapshot.keys.iter().all(|key| key.id != hello.id));
    assert_eq!(snapshot.keys.len(), 1);
    assert!(b.store.peer_secure_seen(a.id()).await.unwrap());
    assert!(b.store.peer_secure_seen(a.id()).await.unwrap());
    let summary = b.store.active_summary(a.id()).await.unwrap().unwrap();
    assert_eq!(
        (summary.role, summary.first_flight),
        (Role::Responder, FirstFlight::Hello)
    );
    assert!(summary.established);
    deliver(&b, &a, &w2).await;
    // The reply reaches A: no more init block, A is established and has seen Secure.
    let r1 = b.send(&a, "reply").await;
    assert!(r1.header.init.is_none());
    assert_eq!(
        b.store
            .active_summary(a.id())
            .await
            .unwrap()
            .unwrap()
            .sends_since_last_receive,
        1
    );
    deliver(&a, &b, &r1).await;
    assert!(a.store.peer_secure_seen(b.id()).await.unwrap());
    assert!(
        a.store
            .active_summary(b.id())
            .await
            .unwrap()
            .unwrap()
            .established
    );
    let w3 = a.send(&b, "three").await;
    assert!(w3.header.init.is_none());
    deliver(&b, &a, &w3).await;
    // Receiving reset B's send counter.
    assert_eq!(
        b.store
            .active_summary(a.id())
            .await
            .unwrap()
            .unwrap()
            .sends_since_last_receive,
        0
    );
}

#[tokio::test]
async fn a_fallback_first_flight_works_and_consumes_no_hello_key() {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    // B holds a hello key of its own for A; A never got one, so A falls back.
    let own = b.store.issue_hello(a.id(), T0).await.unwrap().unwrap();
    assert_eq!(a.begin(&b, false).await, FirstFlight::Fallback);
    assert!(
        !b.store
            .list(a.id())
            .await
            .unwrap()
            .unwrap()
            .peer_speaks_protocol
    );
    let w1 = a.send(&b, "weak window").await;
    assert_eq!(w1.header.init.unwrap().hello_id, None);
    let Got::Text {
        started,
        replacement,
        ..
    } = b.recv(&a, &w1).await
    else {
        panic!()
    };
    assert_eq!(started, Some(FirstFlight::Fallback));
    assert!(replacement.is_none());
    // A Secure message also marks the peer as speaking the protocol.
    assert!(
        b.store
            .list(a.id())
            .await
            .unwrap()
            .unwrap()
            .peer_speaks_protocol
    );
    let keys = b.store.list(a.id()).await.unwrap().unwrap().keys;
    assert_eq!(
        keys.iter().map(|key| key.id).collect::<Vec<_>>(),
        vec![own.id]
    );
    let r = b.send(&a, "back").await;
    deliver(&a, &b, &r).await;
}

#[tokio::test]
async fn out_of_order_lost_and_reordered_around_a_dh_step() {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    b.offer_hello(&a).await;
    a.begin(&b, true).await;
    let w: Vec<Wire> = {
        let mut out = Vec::new();
        for i in 0..6 {
            out.push(a.send(&b, &format!("w{i}")).await);
        }
        out
    };
    // The first flight arrives as message 2 (skipping 0 and 1); 0 and 1 follow; 3 is lost for
    // good; 5 arrives before 4.
    let got = b.recv(&a, &w[2]).await;
    assert!(matches!(
        got,
        Got::Text {
            started: Some(FirstFlight::Hello),
            ..
        }
    ));
    assert_eq!(b.file(&a).sessions.len(), 1);
    deliver(&b, &a, &w[0]).await;
    deliver(&b, &a, &w[1]).await;
    deliver(&b, &a, &w[5]).await;
    deliver(&b, &a, &w[4]).await;
    // Same-message duplicates are recognised, and message 3 is still decryptable later.
    assert_eq!(b.recv(&a, &w[4]).await, Got::Duplicate);
    assert_eq!(b.recv(&a, &w[0]).await, Got::Duplicate);
    deliver(&b, &a, &w[3]).await;
    // B replies twice (one chain), A receives only the first: the other is "in flight".
    let s0 = b.send(&a, "s0").await;
    let s1 = b.send(&a, "s1").await;
    deliver(&a, &b, &s0).await;
    // A answers on a new chain (its DH step happened on s0); B steps and replies on a new chain
    // whose pn covers s1.
    let t0 = a.send(&b, "t0").await;
    assert_ne!(t0.header.ratchet_pub, w[0].header.ratchet_pub);
    deliver(&b, &a, &t0).await;
    let s2 = b.send(&a, "s2").await;
    assert_eq!(s2.header.pn, 2);
    assert_ne!(s2.header.ratchet_pub, s0.header.ratchet_pub);
    // s2 reaches A BEFORE s1 (reorder around a DH step): A stores s1's key, then reads s1.
    deliver(&a, &b, &s2).await;
    deliver(&a, &b, &s1).await;
    assert_eq!(a.recv(&b, &s1).await, Got::Duplicate);
    assert_eq!(a.recv(&b, &s2).await, Got::Duplicate);
}

#[tokio::test]
async fn duplicates_interrupted_receives_and_undecryptable_reasons() {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    a.begin(&b, false).await;
    let (w0, w1, w2) = (
        a.send(&b, "0").await,
        a.send(&b, "1").await,
        a.send(&b, "2").await,
    );
    deliver(&b, &a, &w0).await;
    // The same ciphertext twice: a duplicate, and the file is byte for byte unchanged.
    let before = b.bytes(&a);
    assert_eq!(b.recv(&a, &w0).await, Got::Duplicate);
    assert_eq!(b.bytes(&a), before);
    // A caller that saved the message but crashed before the session save: try again with the
    // label known. First time: the pending state is dropped (the "crash").
    {
        let guard = b.store.lock(a.id()).await.unwrap();
        let received = b
            .store
            .try_receive_locked(
                &guard,
                &b.identity,
                a.key(),
                &w1.header,
                &w1.ciphertext,
                false,
                b.fresh(),
                T0,
                true,
            )
            .unwrap();
        assert!(matches!(&received, Received::Message(p) if p.kind == ReceiveKind::New));
        drop(received);
    }
    assert_eq!(b.bytes(&a), before, "dropping a Pending changes nothing");
    let got = b.recv_with(&a, &w1, true).await;
    assert!(matches!(&got, Got::Text { text, kind: ReceiveKind::Interrupted, .. } if text == "1"));
    // Now the label is in the session log: a duplicate even without the caller's help.
    assert_eq!(b.recv(&a, &w1).await, Got::Duplicate);
    // A known label whose decrypt fails stays a duplicate whatever the reason (never a reset).
    let mut forged = w2.clone();
    forged.ciphertext[0] ^= 1;
    assert_eq!(b.recv_with(&a, &forged, true).await, Got::Duplicate);
    // An unknown label that fails: auth, skip_limit (with and without the live chain).
    let mut bad = w2.clone();
    bad.ciphertext[0] ^= 1;
    assert_eq!(
        b.recv(&a, &bad).await,
        Got::Undecryptable(UndecryptableReason::Auth, true)
    );
    let far = Wire {
        header: Header {
            n: w2.header.n + 5000,
            ..w2.header.clone()
        },
        ..w2.clone()
    };
    // A first-flight header with an unseen label would be a new flight; this one's ek is known.
    assert_eq!(
        b.recv(&a, &far).await,
        Got::Undecryptable(UndecryptableReason::SkipLimit, true)
    );
    let elsewhere = Wire {
        header: Header {
            ratchet_pub: h32("other chain"),
            pn: 5000,
            init: None,
            ..w2.header.clone()
        },
        ..w2.clone()
    };
    assert!(matches!(
        b.recv(&a, &elsewhere).await,
        Got::Undecryptable(
            UndecryptableReason::SkipLimit | UndecryptableReason::Auth,
            false
        )
    ));
    // Nothing has changed b's file through all the failures.
    let after = b.bytes(&a);
    let _ = b.recv(&a, &bad).await;
    assert_eq!(b.bytes(&a), after);
    // A message with no init for a contact we hold no session with.
    let stranger = Side::new(3, "c");
    let mut next = a.send(&b, "3").await;
    next.header.init = None;
    assert_eq!(
        stranger.recv(&a, &next).await,
        Got::Undecryptable(UndecryptableReason::NoSession, false)
    );
    assert!(stranger.bytes(&a).is_empty());
    deliver(&b, &a, &w2).await;
}

#[tokio::test]
async fn a_replayed_first_flight_never_replaces_a_session_and_an_unknown_hello_changes_nothing() {
    for hello in [false, true] {
        let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
        if hello {
            b.offer_hello(&a).await;
        }
        a.begin(&b, hello).await;
        let w0 = a.send(&b, "first").await;
        let w1 = a.send(&b, "second").await;
        deliver(&b, &a, &w0).await;
        let after_first = b.bytes(&a);
        let session_before = b.file(&a).sessions[0].ratchet.session.to_json().to_string();
        // The replay is a duplicate (label known) and changes nothing.
        assert_eq!(b.recv(&a, &w0).await, Got::Duplicate);
        assert_eq!(b.bytes(&a), after_first);
        // Forget the labels (as if the bounded log had dropped them): the replay is now an
        // undecryptable message of the known first flight, never a new session or a restart.
        let mut file = b.file(&a);
        file.sessions[0].seen_labels.clear();
        b.store.save(&file).unwrap();
        let stripped = b.bytes(&a);
        assert_eq!(
            b.recv(&a, &w0).await,
            // Slice 4a: n (0) is below the live chain's `nr()` (1), so it is a STALE message of the
            // live chain, not "live" (a lost message, never a lost session).
            Got::Undecryptable(UndecryptableReason::Auth, false),
            "hello = {hello}"
        );
        assert_eq!(b.bytes(&a), stripped);
        assert_eq!(b.file(&a).sessions.len(), 1);
        assert_eq!(
            b.file(&a).sessions[0].ratchet.session.to_json().to_string(),
            session_before
        );
        // The rest of the first flight still decrypts on the same session.
        deliver(&b, &a, &w1).await;
        assert_eq!(b.file(&a).sessions.len(), 1);
    }
    // A first flight naming a deleted hello key: unknown_hello, no file byte changes.
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    let hello = b.offer_hello(&a).await;
    a.begin(&b, true).await;
    let w0 = a.send(&b, "late").await;
    b.store
        .consume_hello(a.id(), hello.id, T0, Instant::now())
        .await
        .unwrap();
    let before = b.bytes(&a);
    assert_eq!(
        b.recv(&a, &w0).await,
        Got::Undecryptable(UndecryptableReason::UnknownHello, false)
    );
    assert_eq!(b.bytes(&a), before);
    assert!(!b.store.has_session(a.id()).await.unwrap());
}

#[tokio::test]
async fn an_interrupted_first_flight_is_completed_by_the_redelivery() {
    for hello in [false, true] {
        let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
        let offered = if hello {
            Some(b.offer_hello(&a).await)
        } else {
            None
        };
        a.begin(&b, hello).await;
        let w0 = a.send(&b, "first").await;
        // The node saved the message in its inbox and died before committing: no session exists.
        {
            let guard = b.store.lock(a.id()).await.unwrap();
            let received = b
                .store
                .try_receive_locked(
                    &guard,
                    &b.identity,
                    a.key(),
                    &w0.header,
                    &w0.ciphertext,
                    false,
                    b.fresh(),
                    T0,
                    true,
                )
                .unwrap();
            assert!(matches!(received, Received::Message(_)));
        }
        assert!(!b.store.has_session(a.id()).await.unwrap());
        // The key is still there, so the redelivery decrypts again and finishes the job.
        let got = b.recv_with(&a, &w0, true).await;
        let Got::Text { kind, started, .. } = got else {
            panic!()
        };
        assert_eq!(kind, ReceiveKind::Interrupted);
        assert!(started.is_some());
        assert!(b.store.has_session(a.id()).await.unwrap());
        if let Some(offered) = offered {
            let keys = b.store.list(a.id()).await.unwrap().unwrap().keys;
            assert!(keys.iter().all(|key| key.id != offered.id));
        }
        assert_eq!(b.recv(&a, &w0).await, Got::Duplicate);
    }
}

#[tokio::test]
async fn a_first_flight_for_an_established_contact_creates_a_pending_record_and_keeps_active() {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    a.begin(&b, false).await;
    let w0 = a.send(&b, "established").await;
    deliver(&b, &a, &w0).await;
    let active_before = b.file(&a).active.unwrap();
    // A loses its state and starts over (same identity, new files, new ephemerals).
    let a2 = Side::new(1, "a-after-restart");
    assert_eq!(a2.id(), a.id());
    a2.begin(&b, false).await;
    let fresh_flight = a2.send(&b, "after restart").await;
    let got = b.recv(&a2, &fresh_flight).await;
    assert_eq!(got.text(), "after restart");
    assert!(matches!(got, Got::Text { started: None, .. }));
    let after = b.file(&a);
    assert_eq!(after.active, Some(active_before), "active stays untouched");
    assert_eq!(after.sessions.len(), 2);
    let pending = after.pending_record().expect("pending record created");
    assert_eq!(pending.role, Role::Responder);
    assert!(!pending.retired);
    assert_ne!(pending.id, active_before);
    // The same with an established initiator session at A's side.
    let r = b.send(&a, "reply").await;
    deliver(&a, &b, &r).await;
    let a_active_before = a.file(&b).active.unwrap();
    let b2 = Side::new(2, "b-after-restart");
    b2.begin(&a, false).await;
    let flight = b2.send(&a, "b restarted").await;
    let got = a.recv(&b2, &flight).await;
    assert_eq!(got.text(), "b restarted");
    assert!(matches!(got, Got::Text { started: None, .. }));
    let a_after = a.file(&b);
    assert_eq!(a_after.active, Some(a_active_before));
    assert!(a_after.pending_record().is_some());
}

// ---- the race rule ------------------------------------------------------------------------------

#[tokio::test]
async fn both_sides_start_sessions_before_either_receives_and_agree_on_the_smaller_node_id() {
    for hello in [false, true] {
        // Whichever seed order, the node with the smaller ID owns the winning session.
        let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
        let (small, big) = if a.id() < b.id() { (&a, &b) } else { (&b, &a) };
        if hello {
            a.offer_hello(&b).await;
            b.offer_hello(&a).await;
        }
        a.begin(&b, hello).await;
        b.begin(&a, hello).await;
        let a1 = a.send(&b, "a1").await;
        let a2 = a.send(&b, "a2").await;
        let b1 = b.send(&a, "b1").await;
        let b2 = b.send(&a, "b2").await;
        // Each first flight crosses the other; both are delivered.
        deliver(&a, &b, &b1).await;
        deliver(&b, &a, &a1).await;
        // The smaller node's own initiator session is active at the smaller node; the bigger
        // node switched to the session the smaller one started.
        let small_peer = if std::ptr::eq(small, &a) { &b } else { &a };
        let big_peer = if std::ptr::eq(big, &a) { &b } else { &a };
        let small_file = small.file(small_peer);
        let big_file = big.file(big_peer);
        let small_active = small_file.active_record().unwrap();
        let big_active = big_file.active_record().unwrap();
        assert_eq!(small_active.role, Role::Initiator);
        assert_eq!(big_active.role, Role::Responder);
        assert_eq!(
            big_active.peer_ek_pub, small_active.our_ek_pub,
            "same winning session"
        );
        // The smaller node keeps the other session retired to decrypt what is in flight.
        assert_eq!(
            roles(&small_file),
            vec![(Role::Initiator, false), (Role::Responder, true)]
        );
        // The bigger node's active session has received a message: its loser is already gone.
        assert_eq!(roles(&big_file), vec![(Role::Responder, false)]);
        // The retired session still decrypts what the bigger node had in flight on it.
        let in_flight_to_small = if std::ptr::eq(big, &a) { &a2 } else { &b2 };
        deliver(small, big, in_flight_to_small).await;
        // And the smaller node's own second message reaches the bigger node on the winner.
        let in_flight_to_big = if std::ptr::eq(small, &a) { &a2 } else { &b2 };
        deliver(big, small, in_flight_to_big).await;
        assert_eq!(
            small.file(small_peer).sessions.len(),
            2,
            "retired session stays until the active receives"
        );
        // The bigger node answers on the winning session; the smaller node's active session
        // receives it. The retired loser is NOT dropped yet (slice 3b): a late message of it
        // (for example from a relay mailbox) must still decrypt; it goes when 8 days old.
        let reply = big.send(small, "reply on the winner").await;
        assert!(reply.header.init.is_none());
        deliver(small, big, &reply).await;
        assert_eq!(
            roles(&small.file(small_peer)),
            vec![(Role::Initiator, false), (Role::Responder, true)]
        );
        // Conversation continues both ways on one session.
        let more = small.send(big, "from the smaller node").await;
        deliver(big, small, &more).await;
        let back = big.send(small, "and back").await;
        deliver(small, big, &back).await;
    }
}

// ---- crash behaviour ----------------------------------------------------------------------------

#[tokio::test]
async fn a_crash_between_the_session_save_and_the_hello_deletion_is_completed_by_the_next_operation()
 {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    let hello = b.offer_hello(&a).await;
    a.begin(&b, true).await;
    let w0 = a.send(&b, "hello flight").await;
    {
        let guard = b.store.lock(a.id()).await.unwrap();
        let Received::Message(pending) = b
            .store
            .try_receive_locked(
                &guard,
                &b.identity,
                a.key(),
                &w0.header,
                &w0.ciphertext,
                false,
                b.fresh(),
                T0,
                true,
            )
            .unwrap()
        else {
            panic!()
        };
        // The session is saved but the process dies before the hello key is deleted.
        b.store
            .commit_receive_without_hello_deletion(&guard, pending)
            .unwrap();
    }
    let on_disk = b.file(&a);
    assert_eq!(on_disk.sessions.len(), 1);
    assert!(
        on_disk.issued.iter().any(|key| key.id == hello.id),
        "the used key is still on disk after the crash"
    );
    // The next locked operation (any) completes the deletion, durably and idempotently.
    let snapshot = b.store.list(a.id()).await.unwrap().unwrap();
    assert!(snapshot.keys.iter().all(|key| key.id != hello.id));
    assert!(b.file(&a).issued.iter().all(|key| key.id != hello.id));
    let again = b.bytes(&a);
    b.store.list(a.id()).await.unwrap();
    assert_eq!(b.bytes(&a), again, "idempotent: nothing more to repair");
    // And the redelivered message is a duplicate; the session works.
    assert_eq!(b.recv(&a, &w0).await, Got::Duplicate);
    let reply = b.send(&a, "ok").await;
    deliver(&a, &b, &reply).await;
}

#[tokio::test]
async fn a_pending_is_refused_when_the_file_changed_or_the_guard_differs() {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    a.begin(&b, false).await;
    let (w0, w1) = (a.send(&b, "0").await, a.send(&b, "1").await);
    let guard = b.store.lock(a.id()).await.unwrap();
    let Received::Message(pending) = b
        .store
        .try_receive_locked(
            &guard,
            &b.identity,
            a.key(),
            &w0.header,
            &w0.ciphertext,
            false,
            b.fresh(),
            T0,
            true,
        )
        .unwrap()
    else {
        panic!()
    };
    // Something else saved the contact's file in between (here a hello was recorded).
    b.store
        .record_peer_hello_locked(&guard, 9, [9; 32], Uuid::new_v4(), T0)
        .unwrap();
    let error = b
        .store
        .commit_receive_locked(&guard, pending, T0, Instant::now())
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<SessionError>(),
        Some(&SessionError::StalePending)
    );
    assert!(b.file(&a).sessions.is_empty(), "nothing was committed");
    drop(guard);
    // A fresh try and commit works.
    deliver(&b, &a, &w1).await;
}

// ---- send limits and bounds ---------------------------------------------------------------------

#[tokio::test]
async fn the_950_cap_refuses_with_a_typed_error_and_a_receive_resets_the_counter() {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    a.begin(&b, false).await;
    let first = a.send(&b, "first").await;
    // 949 sends happened (the first plus 948 more): set the counter instead of looping 948 times
    // with fsync.
    let mut file = a.file(&b);
    file.sessions[0].sends_since_last_receive = MAX_SENDS_SINCE_RECEIVE - 1;
    a.store.save(&file).unwrap();
    let last = a.send(&b, "the 950th").await;
    assert_eq!(
        a.store
            .active_summary(b.id())
            .await
            .unwrap()
            .unwrap()
            .sends_since_last_receive,
        950
    );
    let before = a.bytes(&b);
    let error = a.try_send(&b, "951st").await.unwrap_err();
    assert_eq!(
        error.downcast_ref::<SessionError>(),
        Some(&SessionError::SessionFull)
    );
    assert_eq!(a.bytes(&b), before, "a refusal changes nothing");
    // The peer answers; the counter resets and sending works again.
    deliver(&b, &a, &first).await;
    deliver(&b, &a, &last).await;
    let reply = b.send(&a, "ack").await;
    deliver(&a, &b, &reply).await;
    assert_eq!(
        a.store
            .active_summary(b.id())
            .await
            .unwrap()
            .unwrap()
            .sends_since_last_receive,
        0
    );
    let again = a.send(&b, "after the reply").await;
    deliver(&b, &a, &again).await;
    // No session at all: a typed error too.
    let none = a.try_send(&Side::new(7, "x"), "nobody").await.unwrap_err();
    assert_eq!(
        none.downcast_ref::<SessionError>(),
        Some(&SessionError::NoSession)
    );
}

#[tokio::test]
async fn encrypt_saves_the_session_before_returning() {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    a.begin(&b, false).await;
    let mut numbers = Vec::new();
    for round in 0..3 {
        // A brand-new store over the same directory (as after a crash right after the call) must
        // continue after the number just used, never repeat it.
        let reopened = SessionStore::open(a.store.dir.clone(), a.id(), 256).unwrap();
        let guard = reopened.lock(b.id()).await.unwrap();
        let sealed = reopened
            .encrypt_locked(&guard, format!("m{round}").as_bytes())
            .unwrap();
        numbers.push(sealed.header.n);
    }
    assert_eq!(numbers, vec![0, 1, 2]);
}

#[tokio::test]
async fn thirty_two_concurrent_encrypts_through_the_guard_use_each_number_once() {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    a.begin(&b, false).await;
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..32 {
        let store = a.store.clone();
        let contact = b.id();
        tasks.spawn(async move {
            let guard = store.lock(contact).await.unwrap();
            store.encrypt_locked(&guard, b"x").unwrap().header.n
        });
    }
    let mut numbers = Vec::new();
    while let Some(n) = tasks.join_next().await {
        numbers.push(n.unwrap());
    }
    numbers.sort_unstable();
    assert_eq!(numbers, (0..32).collect::<Vec<_>>());
    let next = a.send(&b, "after").await;
    assert_eq!(next.header.n, 32);
}

#[tokio::test]
async fn the_four_session_bound_drops_the_oldest_retired_and_refuses_when_none_is_retired() {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    // Four records, the third retired, no active one: starting a session drops the retired one.
    let owner = a.id();
    let mut file = SessionFile::fresh(owner, b.id(), T0);
    let blob = {
        let session = start_session(&a.identity, b.key(), None, h32("e"), h32("r")).unwrap();
        RatchetBlob::from_session(&session)
    };
    for index in 0..4 {
        let id = file.allocate_session_id().unwrap();
        file.sessions.push(SessionRecord {
            id,
            role: Role::Responder,
            ratchet: blob.clone(),
            first_flight: FirstFlight::Fallback,
            hello_id: None,
            our_ek_pub: None,
            peer_ek_pub: Some(Key32(h32(&format!("peer{index}")))),
            started_ms: T0,
            retired: index == 2,
            pending: false,
            retired_ms: None,
            ack_due: false,
            seen_labels: Vec::new(),
            sends_since_last_receive: 0,
            catch_up_spent: 0,
            summary_spent: 0,
            recent_send_pubs: Vec::new(),
        });
    }
    a.store.save(&file).unwrap();
    a.begin(&b, false).await;
    let after = a.file(&b);
    assert_eq!(after.sessions.len(), 4);
    assert_eq!(
        after.sessions.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![1, 2, 4, 5]
    );
    assert_eq!(after.active, Some(5));
    // Active exists now: a second start is a typed refusal and changes nothing.
    let before = a.bytes(&b);
    let guard = a.store.lock(b.id()).await.unwrap();
    let session = start_session(&a.identity, b.key(), None, h32("e2"), h32("r2")).unwrap();
    let error = a
        .store
        .begin_session_initiator_locked(
            &guard,
            &session,
            FirstFlight::Fallback,
            x25519_public_key(&h32("e2")),
            T0,
        )
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<SessionError>(),
        Some(&SessionError::ActiveSessionExists)
    );
    drop(guard);
    assert_eq!(a.bytes(&b), before);
    // Four records, none retired, no active: a typed refusal for start and for a new first flight.
    let mut full = a.file(&b);
    full.active = None;
    for record in &mut full.sessions {
        record.retired = false;
    }
    a.store.save(&full).unwrap();
    let before = a.bytes(&b);
    let guard = a.store.lock(b.id()).await.unwrap();
    let session = start_session(&a.identity, b.key(), None, h32("e3"), h32("r3")).unwrap();
    let error = a
        .store
        .begin_session_initiator_locked(
            &guard,
            &session,
            FirstFlight::Fallback,
            x25519_public_key(&h32("e3")),
            T0,
        )
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<SessionError>(),
        Some(&SessionError::TooManySessions)
    );
    drop(guard);
    assert_eq!(a.bytes(&b), before);
}

// ---- secrets ------------------------------------------------------------------------------------

#[tokio::test]
async fn ratchet_state_never_appears_in_debug_summaries_or_listings() {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    let hello = b.offer_hello(&a).await;
    a.begin(&b, true).await;
    let w0 = a.send(&b, "secret session").await;
    let guard = b.store.lock(a.id()).await.unwrap();
    let Received::Message(pending) = b
        .store
        .try_receive_locked(
            &guard,
            &b.identity,
            a.key(),
            &w0.header,
            &w0.ciphertext,
            false,
            b.fresh(),
            T0,
            true,
        )
        .unwrap()
    else {
        panic!()
    };
    let pending_debug = format!("{pending:?}");
    b.store
        .commit_receive_locked(&guard, pending, T0, Instant::now())
        .unwrap();
    drop(guard);
    let file = b.file(&a);
    let blob = file.sessions[0].ratchet.session.to_json().to_string();
    let rk = serde_json::from_str::<serde_json::Value>(&blob).unwrap()["rk"]
        .as_str()
        .unwrap()
        .to_string();
    let mut outputs = vec![
        pending_debug,
        format!("{file:?}"),
        format!("{:?}", file.sessions),
        format!("{:?}", file.sessions[0].ratchet),
        b.store.summary().to_string(),
        b.store.sessions(&[a.key()]).await.to_string(),
        format!("{:?}", b.store.list(a.id()).await.unwrap()),
        format!("{:?}", b.store.active_summary(a.id()).await.unwrap()),
        format!("{:?}", b.store.view(a.id())),
    ];
    outputs.push(format!("{:?}", file.issued));
    for output in outputs {
        assert!(!output.contains(&rk), "{output}");
        assert!(!output.contains(&blob), "{output}");
        assert!(!output.contains("secret session"), "{output}");
        assert!(
            !output.contains(&hex::encode(hello.hk_public)) || output.contains("hk_public"),
            "{output}"
        );
    }
    // The state is in the (private) file, as it must be.
    assert!(b.bytes(&a).windows(rk.len()).any(|w| w == rk.as_bytes()));
    assert_eq!(
        format!("{:?}", file.sessions[0].ratchet),
        "RatchetBlob(<redacted>)"
    );
}

#[test]
fn the_label_log_and_replay_guard_are_bounded_oldest_first() {
    let mut labels = Vec::new();
    for n in 0..(MAX_SEEN_LABELS as u32 + 100) {
        push_label(
            &mut labels,
            Label {
                ratchet_pub: [1; 32],
                n,
            },
        );
    }
    assert_eq!(labels.len(), MAX_SEEN_LABELS);
    assert_eq!(labels[0].n, 100);
    push_label(
        &mut labels,
        Label {
            ratchet_pub: [1; 32],
            n: 100,
        },
    );
    assert_eq!(
        labels.len(),
        MAX_SEEN_LABELS,
        "a repeat is not stored twice"
    );
    assert_eq!(labels.last().unwrap().n, MAX_SEEN_LABELS as u32 + 99);
}

// ---- forward secrecy at store level ----------------------------------------------------------

/// What a thief who holds the receiver's files and identity seed can try on one recorded message:
/// every stored session, then the first-flight derivation with the identity key alone and with each
/// hello secret still on disk. Returns whether the message was read.
fn thief_reads(files: &SessionFile, seed: [u8; 32], peer: PublicKey, wire: &Wire) -> bool {
    let identity = Identity::from_seed(seed).unwrap();
    for record in &files.sessions {
        let session = record.ratchet.session().unwrap();
        if session
            .decrypt(&wire.header, &wire.ciphertext, [7; 32])
            .is_ok()
        {
            return true;
        }
    }
    let mut secrets = vec![None];
    secrets.extend(files.issued.iter().map(|key| Some(*key.secret.expose())));
    secrets.into_iter().any(|secret| {
        accept_first_flight_for(
            &identity,
            peer,
            secret,
            &wire.header,
            &wire.ciphertext,
            [7; 32],
        )
        .is_ok()
    })
}

async fn conversation(hello: bool) -> (Side, Side, Vec<Wire>, usize) {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    if hello {
        b.offer_hello(&a).await;
    }
    a.begin(&b, hello).await;
    let mut wires = Vec::new();
    // Three messages before any reply carry the first-flight block.
    for i in 0..3 {
        let w = a.send(&b, &format!("flight {i}")).await;
        deliver(&b, &a, &w).await;
        wires.push(w);
    }
    let first_flight_messages = wires.len();
    for round in 0..4 {
        let r = b.send(&a, &format!("reply {round}")).await;
        deliver(&a, &b, &r).await;
        wires.push(r);
        let w = a.send(&b, &format!("later {round}")).await;
        assert!(w.header.init.is_none());
        deliver(&b, &a, &w).await;
        wires.push(w);
    }
    assert!(wires.len() >= 10);
    (a, b, wires, first_flight_messages)
}

#[tokio::test]
async fn after_ten_messages_a_thief_with_the_receivers_files_and_seed_reads_no_hello_session_message()
 {
    let (a, b, wires, _) = conversation(true).await;
    let files = b.file(&a);
    for (index, wire) in wires.iter().enumerate() {
        assert!(
            !thief_reads(&files, [2; 32], a.key(), wire),
            "message {index} was readable"
        );
    }
}

#[tokio::test]
async fn a_one_way_fallback_flight_is_readable_with_the_identity_seed_and_later_messages_are_not() {
    let (a, b, wires, flight) = conversation(false).await;
    let files = b.file(&a);
    // The documented weak window: every message sent before the first reply carries the init
    // block and is readable by whoever later steals the identity key.
    for (index, wire) in wires.iter().enumerate() {
        let read = thief_reads(&files, [2; 32], a.key(), wire);
        assert_eq!(read, index < flight, "message {index}");
    }
}

// ---- slice 3b: giving back the number of a message that never left ------------------------------

/// Two sides with an established conversation and nothing in flight.
async fn established() -> (Side, Side) {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    a.begin(&b, false).await;
    let first = a.send(&b, "a1").await;
    deliver(&b, &a, &first).await;
    let reply = b.send(&a, "b1").await;
    deliver(&a, &b, &reply).await;
    (a, b)
}

async fn encrypt_with_token(side: &Side, peer: &Side, text: &str) -> Sealed {
    let guard = side.store.lock(peer.id()).await.unwrap();
    let inner = Inner::Text {
        id: Uuid::new_v4(),
        text: text.into(),
        reply: None,
    };
    side.store
        .encrypt_locked(&guard, &inner.to_bytes().unwrap())
        .unwrap()
}

async fn rollback(side: &Side, peer: &Side, token: UnsentToken) -> bool {
    let guard = side.store.lock(peer.id()).await.unwrap();
    side.store.rollback_unsent_locked(&guard, token).unwrap()
}

#[tokio::test]
async fn rolling_back_an_unsent_message_restores_the_file_byte_for_byte() {
    let (a, b) = established().await;
    let before = a.bytes(&b);
    let numbers = a.send(&b, "probe").await.header.n;
    let before = if a.bytes(&b) == before {
        before
    } else {
        a.bytes(&b)
    };
    for round in 0..5 {
        let sealed = encrypt_with_token(&a, &b, "never sent").await;
        assert_eq!(
            sealed.header.n,
            numbers + 1,
            "round {round}: the same number again"
        );
        assert_ne!(a.bytes(&b), before, "the encrypt changed the file");
        assert!(!sealed.unsent.started_session());
        assert!(rollback(&a, &b, sealed.unsent).await);
        assert_eq!(a.bytes(&b), before, "round {round}: byte-identical");
    }
    let summary = a.store.active_summary(b.id()).await.unwrap().unwrap();
    assert_eq!(summary.sends_since_last_receive, 1, "the probe only");
    // The next real send takes the number the rolled-back ones gave back, and it decrypts.
    let wire = a.send(&b, "after the rollbacks").await;
    assert_eq!(wire.header.n, numbers + 1);
    deliver(&b, &a, &wire).await;
}

#[tokio::test]
async fn a_retried_personal_hello_cannot_restore_an_offer_used_before_restart() {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    let old = b.offer_hello(&a).await;
    a.begin(&b, true).await;
    let store = SessionStore::open(a._dir.0.join("sessions"), a.id(), 256).unwrap();
    assert!(
        !store
            .record_peer_hello(b.id(), old.id, old.hk_public, Uuid::new_v4(), T0)
            .await
            .unwrap()
    );
    assert_eq!(store.peer_hello(b.id()).await.unwrap(), None);
    let next = b.store.issue_hello(a.id(), T0).await.unwrap().unwrap();
    assert!(
        store
            .record_peer_hello(b.id(), next.id, next.hk_public, Uuid::new_v4(), T0)
            .await
            .unwrap()
    );
    assert_eq!(
        store.peer_hello(b.id()).await.unwrap(),
        Some((next.id, next.hk_public))
    );
}

#[tokio::test]
async fn rolling_back_a_send_that_started_the_session_removes_it_and_restores_the_hello_key() {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    let hello = b.offer_hello(&a).await;
    let before = a.bytes(&b);
    assert!(a.file(&b).peer_hello.is_some());
    a.begin(&b, true).await;
    assert!(
        a.file(&b).peer_hello.is_none(),
        "the hello key was consumed by the start"
    );
    let sealed = encrypt_with_token(&a, &b, "first flight never sent").await;
    assert!(sealed.header.init.is_some() && sealed.unsent.started_session());
    assert!(rollback(&a, &b, sealed.unsent).await);
    assert_eq!(
        a.bytes(&b),
        before,
        "no session and the peer's hello key is back"
    );
    let file = a.file(&b);
    assert!(file.sessions.is_empty() && file.active.is_none());
    assert_eq!(file.peer_hello.as_ref().map(|peer| peer.id), Some(hello.id));
    // A later start uses the same hello key and works end to end.
    a.begin(&b, true).await;
    let flight = a.send(&b, "the real first flight").await;
    assert_eq!(flight.header.n, 0);
    let got = b.recv(&a, &flight).await;
    assert_eq!(got.text(), "the real first flight");
}

#[tokio::test]
async fn failure_after_rename_invalidates_both_pending_receive_and_unsent_rollback() {
    let (a, b) = established().await;
    let unsent = encrypt_with_token(&a, &b, "never sent").await;
    let incoming = b.send(&a, "incoming").await;
    let guard = a.store.lock(b.id()).await.unwrap();
    let Received::Message(pending) = a
        .store
        .try_receive_locked(
            &guard,
            &a.identity,
            b.key(),
            &incoming.header,
            &incoming.ciphertext,
            false,
            a.fresh(),
            T0,
            true,
        )
        .unwrap()
    else {
        panic!("expected a staged receive");
    };
    let path = a.path(&b);
    let before = a.bytes(&b);
    storage::fail_after_rename::arm(&path);
    let result = a.store.encrypt_locked(&guard, b"intervening save");
    storage::fail_after_rename::disarm(&path);
    assert!(result.unwrap_err().to_string().contains("after the rename"));
    let advanced = a.bytes(&b);
    assert_ne!(advanced, before);
    assert!(a.store.scoped_peers().contains(&b.id()));
    let error = a
        .store
        .commit_receive_locked(&guard, pending, T0, Instant::now())
        .unwrap_err();
    assert_eq!(error.downcast_ref(), Some(&SessionError::StalePending));
    assert!(
        !a.store
            .rollback_unsent_locked(&guard, unsent.unsent)
            .unwrap()
    );
    assert_eq!(a.bytes(&b), advanced);
    drop(guard);

    let next = a.send(&b, "continues from disk").await;
    assert_eq!(next.header.n, unsent.header.n + 2);
    deliver(&b, &a, &next).await;
    deliver(&a, &b, &incoming).await;
}

#[tokio::test]
async fn a_rollback_is_refused_when_anything_else_saved_the_file_since() {
    let (a, b) = established().await;
    // Another send after the encrypt: the gap stays, the later send's state stays.
    let first = encrypt_with_token(&a, &b, "the unsent one").await;
    let second = a.send(&b, "sent meanwhile").await;
    let after_second = a.bytes(&b);
    assert!(!rollback(&a, &b, first.unsent).await);
    assert_eq!(
        a.bytes(&b),
        after_second,
        "a refused rollback changes nothing"
    );
    deliver(&b, &a, &second).await;

    // A receive that committed in between.
    let third = encrypt_with_token(&a, &b, "another unsent one").await;
    let incoming = b.send(&a, "b2").await;
    deliver(&a, &b, &incoming).await;
    let after_receive = a.bytes(&b);
    assert!(!rollback(&a, &b, third.unsent).await);
    assert_eq!(a.bytes(&b), after_receive);
    assert_eq!(
        a.store
            .active_summary(b.id())
            .await
            .unwrap()
            .unwrap()
            .sends_since_last_receive,
        0,
        "the receive's counter reset is kept"
    );

    // A token is for one contact of one store, and a second rollback with a new token for the
    // same state is refused once something saved.
    let (c, d) = (Side::new(3, "c"), Side::new(4, "d"));
    c.begin(&d, false).await;
    let wrong = encrypt_with_token(&c, &d, "x").await;
    let guard = a.store.lock(b.id()).await.unwrap();
    assert!(
        a.store
            .rollback_unsent_locked(&guard, wrong.unsent)
            .is_err()
    );
}

#[tokio::test]
async fn a_rolled_back_message_number_is_reused_and_a_gap_left_by_a_refusal_is_skipped() {
    let (a, b) = established().await;
    let kept = encrypt_with_token(&a, &b, "gap").await;
    let gap_number = kept.header.n;
    let next = a.send(&b, "after the gap").await;
    assert_eq!(next.header.n, gap_number + 1);
    // The receiver skips the gap (a stored skipped key) and decrypts what arrived.
    deliver(&b, &a, &next).await;
    assert!(!rollback(&a, &b, kept.unsent).await);
}

// ---- slice 3b: retired race losers are kept by age ----------------------------------------------

/// A race: both sides start a session before either receives; returns (smaller node, bigger node).
async fn raced() -> (Side, Side, Wire, Wire) {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    let (small, big) = if a.id() < b.id() { (a, b) } else { (b, a) };
    small.begin(&big, false).await;
    big.begin(&small, false).await;
    let small_first = small.send(&big, "small first").await;
    let big_first = big.send(&small, "big first").await;
    let big_late = big.send(&small, "big late").await;
    deliver(&small, &big, &big_first).await;
    deliver(&big, &small, &small_first).await;
    (small, big, small_first, big_late)
}

#[tokio::test]
async fn a_late_message_of_the_retired_loser_still_decrypts_after_the_winner_received() {
    let (small, big, _, big_late) = raced().await;
    // The winner (the smaller node's session) received a message at the smaller node: the loser
    // record is still there, retired.
    let reply = big.send(&small, "winner reply").await;
    deliver(&small, &big, &reply).await;
    assert_eq!(
        roles(&small.file(&big)),
        vec![(Role::Initiator, false), (Role::Responder, true)]
    );
    // The bigger node's message on its own (losing) initiator session arrives late: it is routed
    // to the retired record through the replay guard and delivered once.
    let got = small.recv(&big, &big_late).await;
    assert_eq!(got.text(), "big late");
    // A second delivery of it is a duplicate and changes nothing.
    let before = small.bytes(&big);
    assert_eq!(small.recv(&big, &big_late).await, Got::Duplicate);
    assert_eq!(small.bytes(&big), before);
}

#[tokio::test]
async fn a_retired_loser_is_dropped_at_eight_days_by_expire_and_kept_without_a_clock() {
    let (small, big, _, _) = raced().await;
    let day = 24 * 60 * 60 * 1000;
    // Seven days after the loser started: kept.
    {
        let guard = small.store.lock(big.id()).await.unwrap();
        assert!(
            !small
                .store
                .expire_locked(&guard, T0 + 7 * day)
                .unwrap()
                .changed
        );
    }
    assert_eq!(small.file(&big).sessions.len(), 2);
    // An unset wall clock never ages anything.
    {
        let guard = small.store.lock(big.id()).await.unwrap();
        assert!(!small.store.expire_locked(&guard, 5).unwrap().changed);
    }
    assert_eq!(small.file(&big).sessions.len(), 2);
    // Over eight days: dropped (the active session stays).
    {
        let guard = small.store.lock(big.id()).await.unwrap();
        assert!(
            small
                .store
                .expire_locked(&guard, T0 + 8 * day + 1)
                .unwrap()
                .changed
        );
    }
    assert_eq!(roles(&small.file(&big)), vec![(Role::Initiator, false)]);

    // A record retired under an unset clock is kept even when the clock is valid now, until
    // the four-record bound drops the oldest retired one.
    let (small, big, _, _) = raced().await;
    let mut value: serde_json::Value = serde_json::from_slice(&small.bytes(&big)).unwrap();
    for record in value["sessions"].as_array_mut().unwrap() {
        if record["retired"] == true {
            record["started_ms"] = 3.into();
            record["retired_ms"] = 3.into();
        }
    }
    fs::write(small.path(&big), serde_json::to_vec(&value).unwrap()).unwrap();
    {
        let guard = small.store.lock(big.id()).await.unwrap();
        assert!(
            !small
                .store
                .expire_locked(&guard, T0 + 100 * day)
                .unwrap()
                .changed
        );
    }
    assert_eq!(small.file(&big).sessions.len(), 2);
}

// ---- slice 4a part 1: the session's own recent sending ratchet keys ----------------------------

fn send_pubs(side: &Side, peer: &Side) -> Vec<[u8; 32]> {
    side.file(peer)
        .sessions
        .iter()
        .flat_map(|record| record.recent_send_pubs.iter().map(|key| key.0))
        .collect()
}

#[tokio::test]
async fn recent_send_pubs_follow_the_sending_key_across_dh_steps_and_keep_the_newest_eight() {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    a.begin(&b, false).await;
    assert!(send_pubs(&a, &b).is_empty(), "nothing sent yet");
    let first = a.send(&b, "a0").await;
    // The initial key is included, once however many messages use it.
    let again = a.send(&b, "a0b").await;
    assert_eq!(first.header.ratchet_pub, again.header.ratchet_pub);
    assert_eq!(send_pubs(&a, &b), vec![first.header.ratchet_pub]);
    deliver(&b, &a, &first).await;
    deliver(&b, &a, &again).await;
    // The responder has no sending key until it sends; its first send records its first key.
    assert!(send_pubs(&b, &a).is_empty());
    let reply = b.send(&a, "b0").await;
    assert_eq!(send_pubs(&b, &a), vec![reply.header.ratchet_pub]);
    assert_ne!(
        reply.header.ratchet_pub, first.header.ratchet_pub,
        "the responder's key is its own, not the first flight's"
    );
    deliver(&a, &b, &reply).await;
    // Twelve more round trips: every receive makes the next send a DH step, so a new key each
    // time. Only the newest eight are kept, newest last.
    let mut sent = vec![first.header.ratchet_pub];
    for round in 0..12 {
        let wire = a.send(&b, &format!("a{round}")).await;
        sent.push(wire.header.ratchet_pub);
        deliver(&b, &a, &wire).await;
        let back = b.send(&a, &format!("b{round}")).await;
        deliver(&a, &b, &back).await;
    }
    sent.dedup();
    assert!(sent.len() > MAX_RECENT_SEND_PUBS);
    assert_eq!(
        send_pubs(&a, &b),
        sent[sent.len() - MAX_RECENT_SEND_PUBS..].to_vec()
    );
    assert_eq!(send_pubs(&b, &a).len(), MAX_RECENT_SEND_PUBS);
    // Persisted: a fresh store over the same directory reads the same keys, in the same order.
    let reopened = SessionStore::open(a._dir.0.join("sessions"), a.id(), 256).unwrap();
    let guard = reopened.lock(b.id()).await.unwrap();
    assert_eq!(
        reopened.sending_keys_locked(&guard).unwrap(),
        send_pubs(&a, &b)
    );
}

#[tokio::test]
async fn sending_keys_are_the_union_over_all_records_in_order_without_repeats_and_a_pure_read() {
    let (a, b) = established().await;
    let mut file = a.file(&b);
    let known = file.sessions[0].recent_send_pubs.clone();
    assert!(!known.is_empty());
    let mut other = file.sessions[0].clone();
    other.id = file.allocate_session_id().unwrap();
    other.retired = true;
    other.recent_send_pubs = vec![Key32(h32("old-one")), known[0], Key32(h32("old-two"))];
    file.sessions.push(other);
    a.store.save(&file).unwrap();
    let bytes = a.bytes(&b);
    let guard = a.store.lock(b.id()).await.unwrap();
    let keys = a.store.sending_keys_locked(&guard).unwrap();
    let expected: Vec<[u8; 32]> = known
        .iter()
        .map(|key| key.0)
        .chain([h32("old-one"), h32("old-two")])
        .collect();
    assert_eq!(keys, expected);
    drop(guard);
    assert_eq!(a.bytes(&b), bytes, "a pure read changes nothing");
    // A contact with no file has no keys.
    let guard = a.store.lock(id_of(99)).await.unwrap();
    assert!(a.store.sending_keys_locked(&guard).unwrap().is_empty());
}

fn id_of(n: u8) -> NodeId {
    Identity::from_seed([n; 32]).unwrap().id()
}

#[tokio::test]
async fn rolling_back_an_unsent_message_restores_recent_send_pubs_with_the_rest_of_the_file() {
    let (a, b) = established().await;
    // After the receive in `established`, the next send is a DH step: a new key.
    let before_bytes = a.bytes(&b);
    let before_keys = send_pubs(&a, &b);
    let sealed = encrypt_with_token(&a, &b, "a new key, never sent").await;
    let after_keys = send_pubs(&a, &b);
    assert_eq!(after_keys.len(), before_keys.len() + 1);
    assert_eq!(after_keys.last(), Some(&sealed.header.ratchet_pub));
    assert!(rollback(&a, &b, sealed.unsent).await);
    assert_eq!(a.bytes(&b), before_bytes);
    assert_eq!(send_pubs(&a, &b), before_keys);
    // A rollback of a send that started the session leaves no record, so no keys.
    let (c, d) = (Side::new(3, "c"), Side::new(4, "d"));
    c.begin(&d, false).await;
    let sealed = encrypt_with_token(&c, &d, "first flight never sent").await;
    assert_eq!(send_pubs(&c, &d), vec![sealed.header.ratchet_pub]);
    assert!(rollback(&c, &d, sealed.unsent).await);
    assert!(c.file(&d).sessions.is_empty());
    assert!(send_pubs(&c, &d).is_empty());
}

/// S-23: a hello secret is held through a pointer, so the `issued` list never holds it inline.
#[test]
fn a_hello_secret_is_held_through_a_pointer() {
    assert_eq!(
        std::mem::size_of::<HelloSecret>(),
        std::mem::size_of::<usize>(),
        "the hello secret must be boxed"
    );
}

/// S-22: a record holds its ratchet session through a pointer, so the records list never holds
/// chain keys inline (growing or shifting it would free copies unwiped).
#[test]
fn a_session_record_holds_its_ratchet_through_a_pointer() {
    assert!(
        std::mem::size_of::<RatchetBlob>() <= 2 * std::mem::size_of::<usize>(),
        "RatchetBlob is {} bytes: the session must be boxed",
        std::mem::size_of::<RatchetBlob>()
    );
}

/// A file as written before version 5: each record's ratchet session as an escaped JSON string.
fn as_old_form(value: &mut serde_json::Value, version: u8) {
    value["version"] = version.into();
    for record in value["sessions"].as_array_mut().unwrap() {
        let text = serde_json::to_string(&record["ratchet"]).unwrap();
        record["ratchet"] = text.into();
    }
}

#[tokio::test]
async fn an_old_file_without_recent_send_pubs_loads_and_the_next_send_records_the_key() {
    let (a, b) = established().await;
    // Clear the slice 4b-2 `ack_due` flag on the newly-established initiator so the baseline file
    // holds no 4b fields (before version 5 it was written as version 3).
    let clear = a.send(&b, "clear ack_due").await;
    deliver(&b, &a, &clear).await;
    let mut value: serde_json::Value = serde_json::from_slice(&a.bytes(&b)).unwrap();
    assert_eq!(value["version"], 5);
    assert!(value["sessions"][0]["ratchet"].is_object());
    // S-18 part 2: the ratchet's form must match the version, both ways.
    let mut string_in_v5 = value.clone();
    as_old_form(&mut string_in_v5, 5);
    fs::write(a.path(&b), serde_json::to_vec(&string_in_v5).unwrap()).unwrap();
    assert!(a.store.active_summary(b.id()).await.is_err());
    let mut object_in_v3 = value.clone();
    object_in_v3["version"] = 3.into();
    fs::write(a.path(&b), serde_json::to_vec(&object_in_v3).unwrap()).unwrap();
    assert!(a.store.active_summary(b.id()).await.is_err());
    // What slice 4a wrote: version 3, the ratchet as an escaped string.
    as_old_form(&mut value, 3);
    let with_keys = value.clone();
    // What slices 3a and 3b wrote: version 2, no `recent_send_pubs` anywhere.
    value["version"] = 2.into();
    for record in value["sessions"].as_array_mut().unwrap() {
        assert!(
            record
                .as_object_mut()
                .unwrap()
                .remove("recent_send_pubs")
                .is_some()
        );
    }
    let old = serde_json::to_vec(&value).unwrap();
    fs::write(a.path(&b), &old).unwrap();
    // Reading it rewrites it once as version 5 (S-18 part 2): the same state, every ratchet now an
    // object. A second read writes nothing.
    assert!(a.store.active_summary(b.id()).await.unwrap().is_some());
    let rewritten: serde_json::Value = serde_json::from_slice(&a.bytes(&b)).unwrap();
    assert_eq!(rewritten["version"], 5);
    assert!(
        rewritten["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|record| record["ratchet"].is_object()),
        "the rewrite stores every ratchet as an object"
    );
    let mut back = rewritten.clone();
    as_old_form(&mut back, 2);
    for record in back["sessions"].as_array_mut().unwrap() {
        let keys = record.as_object_mut().unwrap().remove("recent_send_pubs");
        assert!(keys.is_none_or(|keys| keys == serde_json::json!([])));
    }
    assert_eq!(
        back, value,
        "the rewrite changes only the ratchet's form and the version"
    );
    let once = a.bytes(&b);
    assert!(a.store.active_summary(b.id()).await.unwrap().is_some());
    assert_eq!(a.bytes(&b), once);
    assert!(send_pubs(&a, &b).is_empty());
    let wire = a.send(&b, "after an old file").await;
    assert_eq!(a.file(&b).version, 5, "the next save writes version 5");
    assert_eq!(send_pubs(&a, &b), vec![wire.header.ratchet_pub]);
    // A version 2 file that holds sending keys is refused.
    let mut refused = with_keys.clone();
    refused["version"] = 2.into();
    fs::write(a.path(&b), serde_json::to_vec(&refused).unwrap()).unwrap();
    assert!(a.store.active_summary(b.id()).await.is_err());
    fs::write(a.path(&b), serde_json::to_vec(&with_keys).unwrap()).unwrap();
    assert!(a.store.active_summary(b.id()).await.unwrap().is_some());
    deliver(&b, &a, &wire).await;
    // More than eight, or a malformed key, is refused.
    let mut value: serde_json::Value = serde_json::from_slice(&a.bytes(&b)).unwrap();
    value["sessions"][0]["recent_send_pubs"] = serde_json::json!(
        (0..=MAX_RECENT_SEND_PUBS)
            .map(|n| hex_of(&h32(&format!("k{n}"))))
            .collect::<Vec<_>>()
    );
    fs::write(a.path(&b), serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(a.store.active_summary(b.id()).await.is_err());
    value["sessions"][0]["recent_send_pubs"] = serde_json::json!(["not hex"]);
    fs::write(a.path(&b), serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(a.store.active_summary(b.id()).await.is_err());
}

fn hex_of(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

// ---- slice 4a part 2: classification of undecryptable messages, SessionReset ----------------------

/// The full classification of what `recv` would say about a message, as a reset verdict.
async fn verdict(to: &Side, from: &Side, header: &Header, ciphertext: &[u8]) -> ResetVerdict {
    let guard = to.store.lock(from.id()).await.unwrap();
    let received = to
        .store
        .try_receive_locked(
            &guard,
            &to.identity,
            from.key(),
            header,
            ciphertext,
            false,
            to.fresh(),
            T0,
            true,
        )
        .unwrap();
    match received {
        Received::Undecryptable {
            reason,
            live_chain,
            stale,
            first_flight,
            replayed,
            had_established,
            recent_initiator,
            ek_orphaned,
        } => reset_verdict(
            reason,
            live_chain,
            stale,
            first_flight,
            replayed,
            had_established,
            recent_initiator,
            ek_orphaned,
        ),
        other => panic!(
            "expected undecryptable, got a message or a duplicate: {}",
            { matches!(other, Received::Duplicate { .. }) }
        ),
    }
}

#[test]
fn the_reset_verdict_table_covers_every_rule_and_never_resets_for_the_excluded_cases() {
    use ResetVerdict::*;
    use UndecryptableReason::*;
    // (reason, live_chain, stale, first_flight, replayed, had_established, recent_initiator, ek_orphaned) -> verdict
    let table = [
        // (a) no established session, no recent initiator, not a first flight
        (
            (NoSession, false, false, false, false, false, false, false),
            Reset,
        ),
        (
            (Auth, false, false, false, false, false, false, false),
            Reset,
        ),
        (
            (SkipLimit, false, false, false, false, false, false, false),
            Reset,
        ),
        // Within the 2-minute initiator grace: straggler, not reset
        (
            (Auth, false, false, false, false, false, true, false),
            Straggler,
        ),
        (
            (SkipLimit, false, false, false, false, false, true, false),
            Straggler,
        ),
        // (b) a first flight that cannot be accepted
        (
            (UnknownHello, false, false, true, false, false, false, false),
            Reset,
        ),
        (
            (UnknownHello, false, false, true, false, true, false, false),
            Reset,
        ),
        ((Auth, false, false, true, false, true, false, false), Reset),
        (
            (Malformed, false, false, true, false, true, false, false),
            Reset,
        ),
        // (c) the live chain, at or above nr()
        ((Auth, true, false, false, false, true, false, false), Reset),
        (
            (SkipLimit, true, false, false, false, true, false, false),
            Reset,
        ),
        // (d) orphaned ek (in seen_eks, no responder record, not refused) -> reset
        (
            (NoSession, false, false, true, true, true, false, true),
            Reset,
        ),
        (
            (NoSession, false, false, true, true, false, false, true),
            Reset,
        ),
        // never: a straggler of an older chain, a stale live-chain message, malformed live
        (
            (Auth, false, false, false, false, true, false, false),
            Straggler,
        ),
        (
            (SkipLimit, false, false, false, false, true, false, false),
            Straggler,
        ),
        ((Auth, false, true, false, false, true, false, false), Stale),
        (
            (Malformed, true, false, false, false, true, false, false),
            Straggler,
        ),
        // never: a non-orphaned replayed first flight or a refused ek
        (
            (Auth, false, false, true, true, true, false, false),
            Ignored,
        ),
        (
            (NoSession, false, false, true, true, false, false, false),
            Ignored,
        ),
    ];
    for ((reason, live, stale, first, replayed, had, recent, orphaned), expected) in table {
        assert_eq!(
            reset_verdict(reason, live, stale, first, replayed, had, recent, orphaned),
            expected,
            "{reason:?} live={live} stale={stale} first={first} replayed={replayed} had={had} recent={recent} orphaned={orphaned}"
        );
    }
}

#[tokio::test]
async fn live_chain_stale_straggler_and_no_record_are_told_apart_by_nr() {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    a.begin(&b, false).await;
    let w0 = a.send(&b, "0").await;
    let _w1 = a.send(&b, "1").await;
    let w2 = a.send(&b, "2").await;
    deliver(&b, &a, &w0).await;
    deliver(&b, &a, &w2).await; // nr is 3 now, number 1 is a stored skipped key
    let garbage = vec![9_u8; 40];
    let mut header = w0.header;
    header.init = None;
    // At or above nr(): a failure on the live chain is a lost session.
    header.n = 3;
    assert_eq!(
        verdict(&b, &a, &header, &garbage).await,
        ResetVerdict::Reset
    );
    // A gap beyond MAX_SKIP on the live chain too (skip_limit).
    header.n = 3 + 1001;
    assert_eq!(
        verdict(&b, &a, &header, &garbage).await,
        ResetVerdict::Reset
    );
    // Below nr(): a late or replayed message whose key is gone is a LOST MESSAGE, never a reset.
    header.n = 1;
    assert_eq!(
        verdict(&b, &a, &header, &garbage).await,
        ResetVerdict::Stale
    );
    // A ratchet key that is not the live chain (an older chain, or a made-up one): straggler.
    header.ratchet_pub = x25519_public_key(&h32("an older chain"));
    header.n = 0;
    assert_eq!(
        verdict(&b, &a, &header, &garbage).await,
        ResetVerdict::Straggler
    );
    // No record at all and no first flight: a lost session.
    let stranger = Side::new(3, "c");
    header.n = 4;
    assert_eq!(
        verdict(&stranger, &a, &header, &garbage).await,
        ResetVerdict::Reset
    );
    // None of these changed anything on b.
    let after = b.bytes(&a);
    let _ = verdict(&b, &a, &header, &garbage).await;
    assert_eq!(b.bytes(&a), after);
}

/// `a` has an active session with `b` that sent `a.send` messages under a known key.
async fn sender_with_session() -> (Side, Side, [u8; 32]) {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    b.offer_hello(&a).await;
    a.begin(&b, true).await;
    let w0 = a.send(&b, "first").await;
    (a, b, w0.header.ratchet_pub)
}

async fn apply(a: &Side, b: &Side, key: [u8; 32], floor: u64) -> ResetApplied {
    let guard = a.store.lock(b.id()).await.unwrap();
    a.store.apply_reset_locked(&guard, key, floor, T0).unwrap()
}

#[tokio::test]
async fn a_matching_reset_removes_the_active_session_and_keeps_peer_secure_seen() {
    let (a, b, key) = sender_with_session().await;
    // Mark that a Secure message from b was seen, as after a receipt.
    let mut file = a.file(&b);
    file.peer_secure_seen = true;
    a.store.save(&file).unwrap();
    assert_eq!(
        apply(&a, &b, key, 1).await,
        ResetApplied::ActiveLost {
            hello_cleared: false
        }
    );
    let file = a.file(&b);
    assert!(file.sessions.is_empty() && file.active.is_none());
    assert!(file.peer_secure_seen, "peer_secure_seen is kept");
    assert!(a.store.active_summary(b.id()).await.unwrap().is_none());
    // The same reset again matches nothing and changes nothing (idempotent).
    let bytes = a.bytes(&b);
    assert_eq!(apply(&a, &b, key, 1).await, ResetApplied::NoMatch);
    assert_eq!(a.bytes(&b), bytes);
    // The next send starts a new session with new keys; the old reset cannot match it.
    b.offer_hello(&a).await;
    a.begin(&b, false).await;
    let w = a.send(&b, "again").await;
    assert_ne!(w.header.ratchet_pub, key);
    let bytes = a.bytes(&b);
    assert_eq!(apply(&a, &b, key, 1).await, ResetApplied::NoMatch);
    assert_eq!(a.bytes(&b), bytes);
}

#[tokio::test]
async fn a_reset_naming_a_key_we_never_used_changes_nothing() {
    let (a, b, _) = sender_with_session().await;
    let bytes = a.bytes(&b);
    assert_eq!(
        apply(&a, &b, x25519_public_key(&h32("never used")), 99).await,
        ResetApplied::NoMatch
    );
    assert_eq!(a.bytes(&b), bytes);
    // No file at all for the contact is just as harmless.
    let c = Side::new(3, "c");
    assert_eq!(apply(&a, &c, [7; 32], 1).await, ResetApplied::NoMatch);
}

#[tokio::test]
async fn the_peer_hello_is_dropped_only_below_the_hello_floor() {
    for (floor_offset, kept) in [(0_i64, true), (1, false), (-1, true)] {
        let (a, b, key) = sender_with_session().await;
        // A holds a hello key of b (newer than the one used by the first flight).
        let newer = b.offer_hello(&a).await;
        assert!(a.file(&b).peer_hello.is_some());
        let floor = (newer.id as i64 + floor_offset) as u64;
        let applied = apply(&a, &b, key, floor).await;
        assert_eq!(
            applied,
            ResetApplied::ActiveLost {
                hello_cleared: !kept
            }
        );
        assert_eq!(
            a.file(&b).peer_hello.is_some(),
            kept,
            "floor offset {floor_offset}"
        );
    }
}

#[tokio::test]
async fn a_reset_naming_a_retired_loser_removes_only_that_record() {
    let (a, b, key) = sender_with_session().await;
    // Arrangement: a second, newer active session and the first one retired (a race loser that
    // had sent). Built by editing the record, the way no natural flow leaves it.
    let mut file = a.file(&b);
    let mut loser = file.sessions[0].clone();
    loser.retired = true;
    let winner = SessionRecord {
        id: 2,
        recent_send_pubs: vec![Key32(h32("winner key"))],
        ..file.sessions[0].clone()
    };
    loser.id = 1;
    file.sessions = vec![loser, winner];
    file.next_session_id = 3;
    file.active = Some(2);
    a.store.save(&file).unwrap();
    assert_eq!(apply(&a, &b, key, 1).await, ResetApplied::RetiredDropped);
    let file = a.file(&b);
    assert_eq!(file.sessions.len(), 1);
    assert_eq!(file.active, Some(2), "the active session is untouched");
}

#[tokio::test]
async fn the_hello_floor_is_the_lowest_unused_id_or_the_next_id() {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    let guard = a.store.lock(b.id()).await.unwrap();
    // No file: seeded from the clock in milliseconds like a new file's next id.
    assert_eq!(
        a.store.hello_floor_locked(&guard, 5_000_000).unwrap(),
        5_000_000
    );
    drop(guard);
    let first = a.store.issue_hello(b.id(), T0).await.unwrap().unwrap();
    let second = a.store.issue_hello(b.id(), T0).await.unwrap().unwrap();
    let guard = a.store.lock(b.id()).await.unwrap();
    assert_eq!(a.store.hello_floor_locked(&guard, T0).unwrap(), first.id);
    drop(guard);
    // With every key consumed the floor is the next id to be issued.
    let mut file = a.file(&b);
    file.issued.clear();
    a.store.save(&file).unwrap();
    let guard = a.store.lock(b.id()).await.unwrap();
    assert_eq!(
        a.store.hello_floor_locked(&guard, T0).unwrap(),
        second.id + 1
    );
}

// ---- slice 4b-1: pending restart sessions, promotion, retirement, v4 validation ----------------

/// Establish an active session between `a` (initiator) and `b` (responder) with one round trip.
async fn established_pair_sides() -> (Side, Side) {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    b.offer_hello(&a).await;
    a.begin(&b, true).await;
    let w0 = a.send(&b, "init").await;
    deliver(&b, &a, &w0).await;
    let r0 = b.send(&a, "reply").await;
    deliver(&a, &b, &r0).await;
    (a, b)
}

async fn recv_at(
    to: &Side,
    from: &Side,
    wire: &Wire,
    now_ms: u64,
    restart_allowed: bool,
) -> (Option<PendingCreated>, Option<RestartEntry>, bool, u32) {
    let guard = to.store.lock(from.id()).await.unwrap();
    let Received::Message(pending) = to
        .store
        .try_receive_locked(
            &guard,
            &to.identity,
            from.key(),
            &wire.header,
            &wire.ciphertext,
            false,
            to.fresh(),
            now_ms,
            restart_allowed,
        )
        .unwrap()
    else {
        panic!("expected Received::Message");
    };
    let out = (
        pending.pending_created,
        pending.promoted.clone(),
        pending.unconfirmed,
        pending.session_id,
    );
    to.store
        .commit_receive_locked(&guard, pending, now_ms, Instant::now())
        .unwrap();
    out
}

async fn send_on(side: &Side, peer: &Side, record_id: u32, text: &str) -> Wire {
    let guard = side.store.lock(peer.id()).await.unwrap();
    let inner = Inner::Text {
        id: Uuid::new_v4(),
        text: text.into(),
        reply: None,
    };
    let sealed = side
        .store
        .encrypt_on_locked(&guard, record_id, &inner.to_bytes().unwrap())
        .unwrap();
    Wire {
        header: sealed.header,
        ciphertext: sealed.ciphertext,
        label: sealed.label,
        text: text.into(),
    }
}

// S1: A restart creates a pending record, leaves active untouched, adds ek, consumes hello, writes v4.
#[tokio::test]
async fn s1_restart_creates_pending_leaves_active_consumes_hello_and_writes_v4() {
    let (_a, b) = established_pair_sides().await;
    let old_active = b.file(&_a).active.unwrap();
    let old_active_blob = b
        .file(&_a)
        .active_record()
        .unwrap()
        .ratchet
        .session
        .to_json()
        .to_string();

    let a2 = Side::new(1, "a-restarted");
    let hello = b.offer_hello(&a2).await;
    a2.begin(&b, true).await;
    let f0 = a2.send(&b, "restart flight").await;
    let ek = f0.header.init.unwrap().ek_pub;

    let (created, promoted, unconfirmed, pending_id) = recv_at(&b, &a2, &f0, T0 + 1000, true).await;
    assert_eq!(
        created,
        Some(PendingCreated {
            first_flight: FirstFlight::Hello,
            replaced_pending: false,
        })
    );
    assert!(promoted.is_none());
    assert!(unconfirmed);
    assert_ne!(pending_id, old_active);

    let raw: serde_json::Value = serde_json::from_slice(&b.bytes(&a2)).unwrap();
    assert_eq!(
        raw["version"], 5,
        "a file with sessions is written as version 5"
    );
    let file = b.file(&a2);
    assert_eq!(file.active, Some(old_active));
    assert_eq!(
        file.active_record()
            .unwrap()
            .ratchet
            .session
            .to_json()
            .to_string(),
        old_active_blob,
        "old active session untouched"
    );
    let pending = file.pending_record().unwrap();
    assert_eq!(pending.id, pending_id);
    assert_eq!(pending.role, Role::Responder);
    assert!(!pending.retired);
    assert!(pending.retired_ms.is_none());
    assert!(file.seen_eks.contains(&Key32(ek)));
    assert!(
        file.issued.iter().all(|k| k.id != hello.id),
        "hello key consumed"
    );
}

// S2: One pending only (replacement in place), 4-record cap drops oldest retired, never active.
#[tokio::test]
async fn s2_one_pending_replaces_in_place_and_cap_drops_oldest_retired_never_active() {
    let (_a, b) = established_pair_sides().await;
    let active_id = b.file(&_a).active.unwrap();
    // Seed two retired records so file has active + 2 retired = 3 records.
    let mut file = b.file(&_a);
    let template = file.sessions[0].clone();
    for i in 0..2_u32 {
        let id = file.allocate_session_id().unwrap();
        let mut retired = template.clone();
        retired.id = id;
        retired.retired = true;
        retired.retired_ms = Some(T0 + i as u64);
        retired.peer_ek_pub = Some(Key32(h32(&format!("ret-{i}"))));
        file.sessions.push(retired);
    }
    let oldest_retired_id = file.sessions[1].id;
    let newer_retired_id = file.sessions[2].id;
    b.store.save(&file).unwrap();

    // First restart: fills slot 4 (active + 2 retired + pending = 4).
    let a2 = Side::new(1, "a-r1");
    a2.begin(&b, false).await;
    let f1 = a2.send(&b, "r1").await;
    let (c1, _, _, p1) = recv_at(&b, &a2, &f1, T0 + 10, true).await;
    assert!(!c1.unwrap().replaced_pending);
    assert_eq!(b.file(&a2).sessions.len(), 4);
    assert_eq!(b.file(&a2).pending_record().unwrap().id, p1);

    // Second restart: replaces p1 in place, keeping both retired records (still 4 total).
    let a3 = Side::new(1, "a-r2");
    a3.begin(&b, false).await;
    let f2 = a3.send(&b, "r2").await;
    let (c2, _, _, p2) = recv_at(&b, &a3, &f2, T0 + 20, true).await;
    assert!(c2.unwrap().replaced_pending);
    let after = b.file(&a3);
    assert_eq!(after.sessions.len(), 4);
    assert_eq!(after.active, Some(active_id));
    assert_eq!(after.pending_record().unwrap().id, p2);
    assert!(after.record(p1).is_none());
    assert!(after.record(oldest_retired_id).is_some());
    assert!(after.record(newer_retired_id).is_some());
    // Replaced pending's ek stays in seen_eks.
    assert!(
        after
            .seen_eks
            .contains(&Key32(f1.header.init.unwrap().ek_pub))
    );

    // Now test 4-record eviction when admitting a pending with active + 3 retired = 4 records.
    let mut file = b.file(&a3);
    file.sessions.retain(|r| !r.pending);
    let extra_id = file.allocate_session_id().unwrap();
    let mut extra = template.clone();
    extra.id = extra_id;
    extra.retired = true;
    extra.retired_ms = Some(T0 + 50);
    extra.peer_ek_pub = Some(Key32(h32("ret-extra")));
    file.sessions.push(extra);
    assert_eq!(file.sessions.len(), 4);
    b.store.save(&file).unwrap();

    let a4 = Side::new(1, "a-r3");
    a4.begin(&b, false).await;
    let f3 = a4.send(&b, "r3").await;
    let (c3, _, _, p3) = recv_at(&b, &a4, &f3, T0 + 60, true).await;
    assert!(!c3.unwrap().replaced_pending);
    let after = b.file(&a4);
    assert_eq!(after.sessions.len(), 4);
    assert_eq!(after.active, Some(active_id), "active never dropped");
    assert_eq!(after.pending_record().unwrap().id, p3);
    assert!(
        after.record(oldest_retired_id).is_none(),
        "oldest retired dropped to make room"
    );
    assert!(after.record(newer_retired_id).is_some());
    assert!(after.record(extra_id).is_some());
}

// S3 + advisor checks: replay of same ek leaves genuine pending byte-identical;
// aged-out fallback replay + recorded n=1 and recorded later chain message never promote.
#[tokio::test]
async fn s3_replays_and_same_chain_messages_never_promote_or_mutate_pending() {
    let (_a, b) = established_pair_sides().await;
    let active_before = b.file(&_a).active.unwrap();

    // Genuine restart creates a pending record and exchanges a reply so we record genuine later traffic.
    let a2 = Side::new(1, "a-genuine");
    a2.begin(&b, false).await;
    let f0 = a2.send(&b, "first").await;
    let f1 = a2.send(&b, "second same chain").await;
    let (_, _, _, p1) = recv_at(&b, &a2, &f0, T0 + 10, true).await;

    // Advisor check: replaying the same ek while a genuine pending record exists changes nothing (byte-identical).
    let bytes_before = b.bytes(&a2);
    assert_eq!(b.recv(&a2, &f0).await, Got::Duplicate);
    assert_eq!(
        b.bytes(&a2),
        bytes_before,
        "byte-identical on same-ek replay"
    );

    // Genuine reply on p1, so a2 advances its DH ratchet and sends a genuine confirming message f2.
    let reply_on_p1 = send_on(&b, &a2, p1, "reply on pending").await;
    deliver(&a2, &b, &reply_on_p1).await;
    let genuine_confirm = a2.send(&b, "confirm").await;
    assert!(genuine_confirm.header.init.is_none());

    // Now simulate f0's ek ageing out of seen_eks (128 later flights) and drop p1 so a fallback replay
    // of f0 creates a brand-new pending record with a fresh B ratchet key.
    let mut file = b.file(&a2);
    file.sessions.retain(|r| !r.pending);
    file.seen_eks.clear();
    b.store.save(&file).unwrap();

    let (created, promoted, unconfirmed, p_replay) = recv_at(&b, &a2, &f0, T0 + 20, true).await;
    assert!(created.is_some());
    assert!(promoted.is_none());
    assert!(unconfirmed);

    // Advisor check: replaying recorded same-chain message n=1 (f1) decrypts on the pending chain
    // (no DH step) and NEVER promotes!
    let (created1, promoted1, unconfirmed1, via1) = recv_at(&b, &a2, &f1, T0 + 21, true).await;
    assert!(created1.is_none());
    assert!(promoted1.is_none(), "same-chain n=1 must never promote");
    assert!(unconfirmed1);
    assert_eq!(via1, p_replay);
    assert_eq!(b.file(&a2).active, Some(active_before));

    // Even after B sends a fresh reply on p_replay (Ns = 1), the recorded genuine_confirm was sealed
    // under p1's ratchet key, NOT p_replay's fresh key, so it FAILS authentication and never promotes!
    let _reply_on_replay = send_on(&b, &a2, p_replay, "reply on replay").await;
    let before_forged = b.bytes(&a2);
    assert_eq!(
        b.recv(&a2, &genuine_confirm).await,
        Got::Undecryptable(UndecryptableReason::Auth, false)
    );
    assert_eq!(b.bytes(&a2), before_forged);
    assert_eq!(b.file(&a2).active, Some(active_before));
    assert!(b.file(&a2).pending_record().is_some());
}

// S4: Promotion happens ONLY on confirmed() (DH step while Ns > 0); single save retires old active
// with retired_ms (or drops unestablished initiator) and writes restart_log.
#[tokio::test]
async fn s4_promotion_requires_confirmed_retires_old_with_retired_ms_and_logs() {
    let (_a, b) = established_pair_sides().await;
    let old_active = b.file(&_a).active.unwrap();
    let a2 = Side::new(1, "a-s4");
    b.offer_hello(&a2).await;
    a2.begin(&b, true).await;
    let f0 = a2.send(&b, "m0").await;
    let f1 = a2.send(&b, "m1").await;

    // First flight: not promoted.
    let (_, p, u, pending_id) = recv_at(&b, &a2, &f0, T0 + 100, true).await;
    assert!(p.is_none() && u);
    // Init-carrying chain message n=1: not promoted.
    let (_, p, u, _) = recv_at(&b, &a2, &f1, T0 + 101, true).await;
    assert!(p.is_none() && u);
    // Still Ns == 0 on pending: even if a crafted message tried a DH step it couldn't confirm
    // (because a2 doesn't know B's fresh key without B sending on pending). Verify Ns == 0.
    assert_eq!(
        b.file(&a2)
            .pending_record()
            .unwrap()
            .ratchet
            .session()
            .unwrap()
            .ns(),
        0
    );

    // B answers on the pending record (Ns becomes 1); a2 decrypts and sends a confirming message.
    let reply = send_on(&b, &a2, pending_id, "receipt").await;
    assert_eq!(
        b.file(&a2)
            .pending_record()
            .unwrap()
            .ratchet
            .session()
            .unwrap()
            .ns(),
        1
    );
    deliver(&a2, &b, &reply).await;
    let m2 = a2.send(&b, "confirming").await;
    let promote_ms = T0 + 5000;
    let (created, promoted, unconfirmed, via) = recv_at(&b, &a2, &m2, promote_ms, true).await;
    assert!(created.is_none());
    assert!(!unconfirmed, "promoting message is confirmed");
    assert_eq!(via, pending_id);
    let entry = promoted.expect("promoted on confirmed()");
    assert_eq!(
        entry,
        RestartEntry {
            seq: 1,
            at_ms: promote_ms,
            how: RestartHow::Confirmed,
            first_flight: Some(FirstFlight::Hello),
        }
    );
    let file = b.file(&a2);
    assert_eq!(file.active, Some(pending_id));
    assert!(file.pending_record().is_none());
    let old = file
        .record(old_active)
        .expect("old active retired, not dropped");
    assert!(old.retired);
    assert_eq!(old.retired_ms, Some(promote_ms));
    assert_eq!(file.restart_log, vec![entry]);
    assert_eq!(file.next_restart_seq, 2);

    // Also test promotion when previous active was an unestablished initiator (reset-then-send):
    // it is DROPPED rather than retired.
    let b_key = *b
        .file(&a2)
        .active_record()
        .unwrap()
        .recent_send_pubs
        .last()
        .unwrap();
    // Ensure b has a send pub on active so reset can drop it.
    let _ = b.send(&a2, "probe").await;
    let live_key = b
        .file(&a2)
        .active_record()
        .unwrap()
        .recent_send_pubs
        .last()
        .unwrap()
        .0;
    assert_ne!(live_key, [0; 32]);
    let _ = b_key;
    assert!(matches!(
        apply(&b, &a2, live_key, 1).await,
        ResetApplied::ActiveLost { .. }
    ));
    // Now b has active = None, peer_secure_seen = true -> next first flight from a3 is a pending restart (row 9)!
    let a3 = Side::new(1, "a-s4-post-reset");
    a3.begin(&b, false).await;
    let r0 = a3.send(&b, "post-reset flight").await;
    let (c, _, _, p_id) = recv_at(&b, &a3, &r0, T0 + 6000, true).await;
    assert!(c.is_some());
    assert!(b.file(&a3).active.is_none());
    // B now starts an unestablished initiator session of its own while p_id is pending.
    b.begin(&a3, false).await;
    let unest_id = b.file(&a3).active.unwrap();
    // B answers on p_id and a3 confirms.
    let rep = send_on(&b, &a3, p_id, "r").await;
    deliver(&a3, &b, &rep).await;
    let conf = a3.send(&b, "c").await;
    let (_, prom, _, _) = recv_at(&b, &a3, &conf, T0 + 7000, true).await;
    assert!(prom.is_some());
    let file = b.file(&a3);
    assert_eq!(file.active, Some(p_id));
    assert!(
        file.record(unest_id).is_none(),
        "unestablished initiator dropped at promotion"
    );
}

// S5: Retention counts from retired_ms (old active retired today survives 8 days); unset clock keeps it.
#[tokio::test]
async fn s5_retired_retention_counts_from_retired_ms() {
    let (_a, b) = established_pair_sides().await;
    let old_active = b.file(&_a).active.unwrap();
    // Retire old_active 30 days after it started!
    let retire_at = T0 + 30 * DAY_MS;
    let a2 = Side::new(1, "a-s5");
    a2.begin(&b, false).await;
    let f0 = a2.send(&b, "f0").await;
    let (_, _, _, p) = recv_at(&b, &a2, &f0, retire_at, true).await;
    let rep = send_on(&b, &a2, p, "rep").await;
    deliver(&a2, &b, &rep).await;
    let f1 = a2.send(&b, "f1").await;
    recv_at(&b, &a2, &f1, retire_at, true).await;

    assert_eq!(b.file(&a2).record(old_active).unwrap().started_ms, T0);
    assert_eq!(
        b.file(&a2).record(old_active).unwrap().retired_ms,
        Some(retire_at)
    );
    // First expire any 30-day-old replacement hello keys from T0 so subsequent expire calls test
    // only `old_active`'s retirement retention.
    let _ = b.store.expire(a2.id(), retire_at + 1).await.unwrap();
    assert!(b.file(&a2).record(old_active).is_some());
    // 7 days after retirement (37 days after start): STILL KEPT!
    assert!(
        !b.store
            .expire(a2.id(), retire_at + 7 * DAY_MS)
            .await
            .unwrap()
    );
    assert!(b.file(&a2).record(old_active).is_some());
    // Exactly 8 days after retirement: STILL KEPT!
    assert!(
        !b.store
            .expire(a2.id(), retire_at + RETIRED_KEEP_MS)
            .await
            .unwrap()
    );
    assert!(b.file(&a2).record(old_active).is_some());
    // 8 days + 1 ms after retirement: DROPPED!
    assert!(
        b.store
            .expire(a2.id(), retire_at + RETIRED_KEEP_MS + 1)
            .await
            .unwrap()
    );
    assert!(b.file(&a2).record(old_active).is_none());
}

// S6: Pending expiry at 7 days, never with an unset clock, ek stays, hello key not resurrected.
#[tokio::test]
async fn s6_pending_expires_at_seven_days_keeps_ek_and_never_resurrects_hello() {
    let (_a, b) = established_pair_sides().await;
    let a2 = Side::new(1, "a-s6");
    let hello = b.offer_hello(&a2).await;
    a2.begin(&b, true).await;
    let f0 = a2.send(&b, "f0").await;
    let ek = f0.header.init.unwrap().ek_pub;
    recv_at(&b, &a2, &f0, T0, true).await;

    // Unset clock: never expires.
    let out = b.store.expire_outcome(a2.id(), 100).await.unwrap();
    assert!(!out.changed && !out.pending_expired);
    // At exactly 7 days: still kept.
    let out = b
        .store
        .expire_outcome(a2.id(), T0 + PENDING_TTL_MS)
        .await
        .unwrap();
    assert!(!out.pending_expired);
    assert!(b.file(&a2).pending_record().is_some());
    // At 7 days + 1 ms: expires!
    let out = b
        .store
        .expire_outcome(a2.id(), T0 + PENDING_TTL_MS + 1)
        .await
        .unwrap();
    assert!(out.changed && out.pending_expired);
    let file = b.file(&a2);
    assert!(file.pending_record().is_none());
    assert!(file.seen_eks.contains(&Key32(ek)), "ek stays in seen_eks");
    assert!(
        file.issued.iter().all(|k| k.id != hello.id),
        "hello key is never resurrected"
    );

    // A pending created with an unset clock is never expired even when the clock is later set.
    let a3 = Side::new(1, "a-s6-unset");
    a3.begin(&b, false).await;
    let f_unset = a3.send(&b, "unset").await;
    recv_at(&b, &a3, &f_unset, 50, true).await;
    let out = b
        .store
        .expire_outcome(a3.id(), T0 + 100 * DAY_MS)
        .await
        .unwrap();
    assert!(!out.pending_expired);
    assert!(b.file(&a3).pending_record().is_some());
}

// S7: Reset matching: pending only -> PendingDropped; active with pending present -> ActiveLost
// leaving pending alone and writing durable `lost` log entry; retired -> RetiredDropped.
#[tokio::test]
async fn s7_reset_matching_handles_pending_active_with_pending_and_retired() {
    let (_a, b) = established_pair_sides().await;
    let active_key = b.send(&_a, "from active").await.header.ratchet_pub;
    let a2 = Side::new(1, "a-s7");
    a2.begin(&b, false).await;
    let f0 = a2.send(&b, "f0").await;
    let (_, _, _, p_id) = recv_at(&b, &a2, &f0, T0, true).await;
    let pending_key = send_on(&b, &a2, p_id, "on pending")
        .await
        .header
        .ratchet_pub;

    // 1. Reset naming pending_key: removes ONLY pending; active untouched; no lost log entry.
    assert_eq!(
        apply(&b, &a2, pending_key, 1).await,
        ResetApplied::PendingDropped
    );
    assert!(b.file(&a2).active.is_some());
    assert!(b.file(&a2).pending_record().is_none());
    assert!(b.file(&a2).restart_log.is_empty());

    // 2. Recreate a pending record, then reset naming active_key: active removed, pending KEPT,
    // durable `lost` entry written to restart_log.
    let a3 = Side::new(1, "a-s7-2");
    a3.begin(&b, false).await;
    let f1 = a3.send(&b, "f1").await;
    let (_, _, _, p2) = recv_at(&b, &a3, &f1, T0 + 10, true).await;
    assert_eq!(
        apply(&b, &a3, active_key, 1).await,
        ResetApplied::ActiveLost {
            hello_cleared: false
        }
    );
    let file = b.file(&a3);
    assert!(file.active.is_none());
    assert_eq!(
        file.pending_record().map(|r| r.id),
        Some(p2),
        "pending is left alone, never adopted without proof"
    );
    assert_eq!(
        file.restart_log,
        vec![RestartEntry {
            seq: 1,
            at_ms: T0,
            how: RestartHow::Lost,
            first_flight: None,
        }]
    );
}

// S8: Verdict integration: had_established + 2-minute grace, orphaned ek -> Reset, refused ek -> Ignored.
#[tokio::test]
async fn s8_verdict_had_established_grace_orphaned_ek_and_refused_ek() {
    // 1. Unestablished initiator: within 2-minute grace -> Straggler; past 2 minutes -> Reset;
    // unset clock -> no grace -> Reset.
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    b.begin(&a, false).await; // B has unestablished initiator started at T0
    let fake_old = Header {
        ratchet_pub: x25519_public_key(&h32("old peer key")),
        pn: 0,
        n: 0,
        init: None,
    };
    let check_at = |now_ms: u64| {
        let store = b.store.clone();
        let ident = &b.identity;
        let a_id = a.id();
        let a_key = a.key();
        let hdr = fake_old.clone();
        async move {
            let guard = store.lock(a_id).await.unwrap();
            match store
                .try_receive_locked(
                    &guard,
                    ident,
                    a_key,
                    &hdr,
                    &[9; 40],
                    false,
                    h32("f"),
                    now_ms,
                    true,
                )
                .unwrap()
            {
                Received::Undecryptable {
                    reason,
                    live_chain,
                    stale,
                    first_flight,
                    replayed,
                    had_established,
                    recent_initiator,
                    ek_orphaned,
                } => reset_verdict(
                    reason,
                    live_chain,
                    stale,
                    first_flight,
                    replayed,
                    had_established,
                    recent_initiator,
                    ek_orphaned,
                ),
                _ => panic!("expected undecryptable"),
            }
        }
    };
    assert_eq!(
        check_at(T0 + ESTABLISH_GRACE_MS - 1).await,
        ResetVerdict::Straggler,
        "within 2-minute grace"
    );
    assert_eq!(
        check_at(T0 + ESTABLISH_GRACE_MS).await,
        ResetVerdict::Reset,
        "at/past 2-minute grace"
    );
    assert_eq!(
        check_at(500).await,
        ResetVerdict::Reset,
        "unset clock: no grace"
    );

    // 2. Orphaned ek (pending expired, ek still in seen_eks) -> Reset; refused ek -> Ignored.
    let (_a0, b2) = established_pair_sides().await;
    let a2 = Side::new(1, "a-orph");
    a2.begin(&b2, false).await;
    let f0 = a2.send(&b2, "f0").await;
    let f1 = a2.send(&b2, "f1").await;
    recv_at(&b2, &a2, &f0, T0, true).await;
    b2.store
        .expire_outcome(a2.id(), T0 + PENDING_TTL_MS + 1)
        .await
        .unwrap();
    assert_eq!(
        verdict(&b2, &a2, &f1.header, &f1.ciphertext).await,
        ResetVerdict::Reset,
        "orphaned ek triggers Reset"
    );

    // Put the same ek in refused_eks: now Row 3 wins -> Ignored (never a reset).
    let mut file = b2.file(&a2);
    file.refused_eks.push(Key32(f1.header.init.unwrap().ek_pub));
    b2.store.save(&file).unwrap();
    assert_eq!(
        verdict(&b2, &a2, &f1.header, &f1.ciphertext).await,
        ResetVerdict::Ignored,
        "refused ek is never a reset"
    );
}

// S9: live_sending_keys_locked vs sending_keys_locked, reply_record_locked, record_sending_keys_locked.
#[tokio::test]
async fn s9_live_keys_reply_record_and_per_record_sending_keys() {
    let (_a, b) = established_pair_sides().await;
    let old_id = b.file(&_a).active.unwrap();
    let old_key = b.send(&_a, "old").await.header.ratchet_pub;

    // Create pending record and send a receipt on it.
    let a2 = Side::new(1, "a-s9");
    a2.begin(&b, false).await;
    let f0 = a2.send(&b, "f0").await;
    let (_, _, _, pending_id) = recv_at(&b, &a2, &f0, T0, true).await;
    let pending_reply = send_on(&b, &a2, pending_id, "r").await;
    let pending_key = pending_reply.header.ratchet_pub;

    {
        let guard = b.store.lock(a2.id()).await.unwrap();
        assert_eq!(
            b.store
                .reply_record_locked(&guard, Some(pending_id))
                .unwrap(),
            Some(pending_id),
            "pending answers on pending"
        );
        assert_eq!(
            b.store.reply_record_locked(&guard, Some(old_id)).unwrap(),
            Some(old_id),
            "active answers on active"
        );
        assert_eq!(
            b.store.reply_record_locked(&guard, None).unwrap(),
            Some(old_id)
        );
        assert_eq!(
            b.store
                .record_sending_keys_locked(&guard, pending_id)
                .unwrap(),
            vec![pending_key]
        );
        assert!(
            !b.store
                .record_sending_keys_locked(&guard, old_id)
                .unwrap()
                .contains(&pending_key)
        );
    }

    // Promote pending -> old_id becomes retired; live_sending_keys_locked excludes old_key, while
    // sending_keys_locked still includes old_key for reset matching.
    deliver(&a2, &b, &pending_reply).await;
    let conf = a2.send(&b, "conf").await;
    recv_at(&b, &a2, &conf, T0 + 100, true).await;
    let new_key = b.send(&a2, "new").await.header.ratchet_pub;
    {
        let guard = b.store.lock(a2.id()).await.unwrap();
        let live = b.store.live_sending_keys_locked(&guard).unwrap();
        let all = b.store.sending_keys_locked(&guard).unwrap();
        assert!(
            !live.contains(&old_key),
            "retired record excluded from live keys"
        );
        assert!(live.contains(&new_key));
        assert!(
            all.contains(&old_key),
            "retired record still kept for reset matching"
        );
        assert!(all.contains(&new_key));
        // A message from the retired old_id now answers on the active (promoted) record.
        assert_eq!(
            b.store.reply_record_locked(&guard, Some(old_id)).unwrap(),
            Some(pending_id)
        );
    }
}

// S10: Validation refusals for version 4 invariants and v4 fields in version 3 files, plus v4 worst-case size.
#[tokio::test]
async fn s10_validation_refuses_invalid_v4_states_and_v4_fields_in_v3() {
    let (_a, b) = established_pair_sides().await;
    let a2 = Side::new(1, "a-s10");
    a2.begin(&b, false).await;
    let f0 = a2.send(&b, "f0").await;
    recv_at(&b, &a2, &f0, T0, true).await;
    let good_v4 = b.bytes(&a2);
    let path = b.path(&a2);

    let check_refused = |mutate: &dyn Fn(&mut serde_json::Value), label: &str| {
        let mut val: serde_json::Value = serde_json::from_slice(&good_v4).unwrap();
        mutate(&mut val);
        fs::write(&path, serde_json::to_vec(&val).unwrap()).unwrap();
        let res = b.store.load_raw(a2.id());
        assert!(res.is_err(), "expected refusal for: {label}");
    };

    // 4b field in a version 3 file.
    check_refused(&|v| v["version"] = 3.into(), "v4 fields in version 3");
    check_refused(&|v| v["version"] = 6.into(), "version 6 without scopes");
    check_refused(&|v| v["version"] = 7.into(), "unknown version 7");
    // Pending that is also active.
    check_refused(
        &|v| {
            let pid = v["sessions"][1]["id"].clone();
            v["active"] = pid;
        },
        "pending is active",
    );
    // Two pending records.
    check_refused(
        &|v| {
            v["sessions"][0]["pending"] = true.into();
            v["active"] = serde_json::Value::Null;
        },
        "two pending records",
    );
    // Pending initiator.
    check_refused(
        &|v| {
            v["sessions"][1]["role"] = "initiator".into();
            v["sessions"][1]["our_ek_pub"] = v["sessions"][1]["peer_ek_pub"].clone();
            v["sessions"][1]["peer_ek_pub"] = serde_json::Value::Null;
        },
        "pending initiator",
    );
    // Pending with retired_ms.
    check_refused(
        &|v| v["sessions"][1]["retired_ms"] = T0.into(),
        "pending with retired_ms",
    );
    // retired_ms on non-retired record.
    check_refused(
        &|v| v["sessions"][0]["retired_ms"] = T0.into(),
        "retired_ms on active",
    );
    // ack_due on responder.
    check_refused(
        &|v| v["sessions"][1]["ack_due"] = true.into(),
        "ack_due on responder",
    );
    // restart_log seq >= next_restart_seq.
    check_refused(
        &|v| {
            v["restart_log"] = json!([{"seq":1,"at_ms":T0,"how":"lost","first_flight":null}]);
            v["next_restart_seq"] = 1.into();
        },
        "restart_log seq >= next_restart_seq",
    );
    // restart_log over MAX_RESTART_LOG (9 entries).
    check_refused(
        &|v| {
            let entries: Vec<_> = (1..=9_u32)
                .map(|s| json!({"seq":s,"at_ms":T0,"how":"lost","first_flight":null}))
                .collect();
            v["restart_log"] = json!(entries);
            v["next_restart_seq"] = 10.into();
        },
        "restart_log > 8",
    );
    // restart_log Lost with first_flight Some.
    check_refused(
        &|v| {
            v["restart_log"] = json!([{"seq":1,"at_ms":T0,"how":"lost","first_flight":"hello"}]);
            v["next_restart_seq"] = 2.into();
        },
        "lost entry with first_flight",
    );
    // restart_request with hello first_flight but missing hello_id.
    check_refused(
        &|v| {
            v["restart_request"] = json!({
                "ek_pub": hex::encode([1_u8; 32]),
                "hello_id": null,
                "first_flight": "hello",
                "received_ms": T0,
                "approved": false,
            });
        },
        "invalid restart_request hello_id",
    );
    // refused_eks > 16.
    check_refused(
        &|v| {
            let eks: Vec<_> = (0..17_u8).map(|i| hex::encode([i + 1; 32])).collect();
            v["refused_eks"] = json!(eks);
        },
        "refused_eks > 16",
    );
    // Restore valid v4 file and verify it loads.
    fs::write(&path, &good_v4).unwrap();
    assert!(b.store.load_raw(a2.id()).unwrap().is_some());
}

// S11: encrypt_on_locked on pending saves Ns, recent_send_pubs and counter durably; refuses retired.
#[tokio::test]
async fn s11_encrypt_on_locked_saves_durably_on_pending_and_refuses_retired() {
    let (_a, b) = established_pair_sides().await;
    let a2 = Side::new(1, "a-s11");
    a2.begin(&b, false).await;
    let f0 = a2.send(&b, "f0").await;
    let (_, _, _, p_id) = recv_at(&b, &a2, &f0, T0, true).await;

    let wire = send_on(&b, &a2, p_id, "receipt on pending").await;
    let reopened = SessionStore::open(b._dir.0.join("sessions"), b.id(), 256).unwrap();
    let guard = reopened.lock(a2.id()).await.unwrap();
    let info = reopened
        .record_send_info_locked(&guard, p_id)
        .unwrap()
        .unwrap();
    assert_eq!(info.sends_since_last_receive, 1);
    assert_eq!(
        reopened.record_sending_keys_locked(&guard, p_id).unwrap(),
        vec![wire.header.ratchet_pub]
    );
    assert_eq!(
        b.file(&a2)
            .record(p_id)
            .unwrap()
            .ratchet
            .session()
            .unwrap()
            .ns(),
        1
    );
    // Retire a record and check encrypt_on_locked refuses it with NoSession.
    let mut file = b.file(&a2);
    let active_id = file.active.unwrap();
    file.sessions
        .iter_mut()
        .find(|r| r.id == p_id)
        .unwrap()
        .pending = false;
    file.sessions
        .iter_mut()
        .find(|r| r.id == p_id)
        .unwrap()
        .retired = true;
    file.sessions
        .iter_mut()
        .find(|r| r.id == p_id)
        .unwrap()
        .retired_ms = Some(T0);
    b.store.save(&file).unwrap();
    let err = reopened
        .encrypt_on_locked(&guard, p_id, b"nope")
        .unwrap_err();
    assert_eq!(
        err.downcast_ref::<SessionError>(),
        Some(&SessionError::NoSession)
    );
    // Active still works.
    assert!(reopened.encrypt_on_locked(&guard, active_id, b"ok").is_ok());
}

// ---- slice 4b-2: fail-closed strict store, hello-key protection, SessionAck, ms hello IDs ----

// S12: D14 fail-closed strict_contacts.json survives deleting `<contact>.json` and gates incoming
// first flights; startup config merge works on empty dir; turning strict off clears request.
#[tokio::test]
async fn s12_fail_closed_strict_store_survives_session_file_loss() {
    let (a, b) = established_pair_sides().await;
    {
        let guard = b.store.lock(a.id()).await.unwrap();
        b.store.set_strict_restart_locked(&guard, true).unwrap();
    }
    assert!(b.store.is_strict(a.id()));

    // Delete `<a.id>.json` completely: strict_contacts.json is separate, so strict stays ON!
    fs::remove_file(b._dir.0.join("sessions").join(format!("{}.json", a.id()))).unwrap();
    let reopened = SessionStore::open(b._dir.0.join("sessions"), b.id(), 256).unwrap();
    assert!(reopened.is_strict(a.id()));

    // Incoming first flight from a2 while `<a.id>.json` is missing MUST still be gated (Row 11)!
    let a2 = Side::new(1, "a-s12");
    a2.begin(&b, false).await;
    let f0 = a2.send(&b, "strict after loss").await;
    {
        let guard = reopened.lock(a2.id()).await.unwrap();
        let got = reopened
            .try_receive_locked(
                &guard,
                &b.identity,
                a2.key(),
                &f0.header,
                &f0.ciphertext,
                false,
                b.fresh(),
                T0,
                true,
            )
            .unwrap();
        assert!(matches!(
            got,
            Received::RestartRequested {
                duplicate: false,
                first_flight: FirstFlight::Fallback,
            }
        ));
    }
    // Turning strict off clears the outstanding restart_request and removes contact from strict_contacts.json.
    {
        let guard = reopened.lock(a2.id()).await.unwrap();
        reopened.set_strict_restart_locked(&guard, false).unwrap();
    }
    assert!(!reopened.is_strict(a2.id()));
    assert!(
        reopened
            .load_raw(a2.id())
            .unwrap()
            .unwrap()
            .restart_request
            .is_none()
    );

    // Startup config merge enforces strict mode even on a brand-new empty sessions dir.
    let fresh_dir = Dir::new();
    let fresh = SessionStore::open(fresh_dir.0.join("sessions"), b.id(), 256).unwrap();
    fresh.merge_strict_contacts(&[a.id()]).unwrap();
    assert!(fresh.is_strict(a.id()));
}

// D-42: a strict restart from a BLOCKED contact is dropped with nothing saved, even when its
// plaintext would pass the receive filter (a typed group-message copy); an unblocked contact's
// identical first flight still stores the request.
#[tokio::test]
async fn a_strict_restart_from_a_blocked_contact_is_dropped_and_saves_nothing() {
    let (a, b) = established_pair_sides().await;
    {
        let guard = b.store.lock(a.id()).await.unwrap();
        b.store.set_strict_restart_locked(&guard, true).unwrap();
    }
    let a2 = Side::new(1, "a-blocked");
    a2.begin(&b, false).await;
    let f0 = a2.send(&b, "restart from a blocked contact").await;
    let receive = |blocked: bool| {
        let (b, a2, f0) = (&b, &a2, &f0);
        async move {
            let guard = b.store.lock(a2.id()).await.unwrap();
            let filter = |_: &[u8]| false;
            match b
                .store
                .try_receive_filtered_locked(
                    &guard,
                    &b.identity,
                    a2.key(),
                    &f0.header,
                    &f0.ciphertext,
                    false,
                    b.fresh(),
                    T0,
                    true,
                    blocked,
                    Some(&filter),
                )
                .unwrap()
            {
                Received::Filtered => "filtered",
                Received::RestartRequested { .. } => "restart_requested",
                _ => "other",
            }
        }
    };
    let before = b.bytes(&a2);
    assert_eq!(receive(true).await, "filtered");
    assert_eq!(b.bytes(&a2), before, "nothing was saved");
    assert!(
        b.store
            .load_raw(a2.id())
            .ok()
            .flatten()
            .is_none_or(|file| file.restart_request.is_none())
    );
    // The same flight from an unblocked contact is a request for the owner to review.
    assert_eq!(receive(false).await, "restart_requested");
    assert!(
        b.store
            .load_raw(a2.id())
            .unwrap()
            .unwrap()
            .restart_request
            .is_some()
    );
}

// S13: strict lifecycle (Row 11, Row 2 duplicate no-I/O, hello-key protection past 30d, 7d request
// expiry, approve -> Row 9 clears request, reject -> refused_eks Row 3 silent, stale approved clear).
#[tokio::test]
async fn s13_strict_lifecycle_hello_protection_expiry_approve_and_reject() {
    let (a, b) = established_pair_sides().await;
    let hello = b.store.issue_hello(a.id(), T0).await.unwrap().unwrap();
    {
        let guard = b.store.lock(a.id()).await.unwrap();
        b.store.set_strict_restart_locked(&guard, true).unwrap();
    }

    // A restarts naming B's hello key, arriving on day 25 (so 30d key expiry falls inside the 7d request window).
    let a2 = Side::new(1, "a-s13");
    a2.store
        .record_peer_hello(b.id(), hello.id, hello.hk_public, Uuid::new_v4(), T0)
        .await
        .unwrap();
    a2.begin(&b, true).await;
    let f0 = a2.send(&b, "strict hello flight").await;
    let day25 = T0 + 25 * DAY_MS;

    // Row 11: saves restart_request, does NOT consume hello key, does NOT add ek to seen_eks.
    {
        let guard = b.store.lock(a2.id()).await.unwrap();
        let got = b
            .store
            .try_receive_locked(
                &guard,
                &b.identity,
                a2.key(),
                &f0.header,
                &f0.ciphertext,
                false,
                b.fresh(),
                day25,
                true,
            )
            .unwrap();
        assert!(matches!(
            got,
            Received::RestartRequested {
                duplicate: false,
                first_flight: FirstFlight::Hello,
            }
        ));
    }
    let bytes_after_req =
        fs::read(b._dir.0.join("sessions").join(format!("{}.json", a2.id()))).unwrap();
    let file = b.file(&a2);
    assert!(file.restart_request.is_some());
    assert!(
        file.issued.iter().any(|k| k.id == hello.id),
        "hello key not consumed"
    );
    assert!(
        !file
            .seen_eks
            .contains(&Key32(f0.header.init.unwrap().ek_pub))
    );
    assert!(file.pending_record().is_none());

    // Row 2: repeat of same ek writes NOTHING (byte-identical file).
    {
        let guard = b.store.lock(a2.id()).await.unwrap();
        let got = b
            .store
            .try_receive_locked(
                &guard,
                &b.identity,
                a2.key(),
                &f0.header,
                &f0.ciphertext,
                false,
                b.fresh(),
                day25 + 1_000,
                true,
            )
            .unwrap();
        assert!(matches!(
            got,
            Received::RestartRequested {
                duplicate: true,
                first_flight: FirstFlight::Hello,
            }
        ));
    }
    assert_eq!(
        fs::read(b._dir.0.join("sessions").join(format!("{}.json", a2.id()))).unwrap(),
        bytes_after_req,
        "Row 2 duplicate writes nothing"
    );

    // Day 31 (> 30d key age, but request is only 6d old): hello key MUST be protected!
    let day31 = T0 + 31 * DAY_MS;
    let out31 = b.store.expire_outcome(a2.id(), day31).await.unwrap();
    assert!(!out31.request_expired);
    assert!(
        b.file(&a2).issued.iter().any(|k| k.id == hello.id),
        "hello key protected while restart_request lives"
    );

    // Day 32 + 1s (request > 7d old): request expires AND now the >30d hello key also expires!
    let day32 = day25 + PENDING_TTL_MS + 1_000;
    let out32 = b.store.expire_outcome(a2.id(), day32).await.unwrap();
    assert!(out32.request_expired);
    assert!(b.file(&a2).restart_request.is_none());
    assert!(b.file(&a2).issued.iter().all(|k| k.id != hello.id));

    // Reject flow: new fallback request -> reject adds ek to refused_eks -> Row 3 Ignored.
    let a3 = Side::new(1, "a-s13-rej");
    a3.begin(&b, false).await;
    let f_rej = a3.send(&b, "to reject").await;
    {
        let guard = b.store.lock(a3.id()).await.unwrap();
        assert!(matches!(
            b.store
                .try_receive_locked(
                    &guard,
                    &b.identity,
                    a3.key(),
                    &f_rej.header,
                    &f_rej.ciphertext,
                    false,
                    b.fresh(),
                    day32 + 1_000,
                    true,
                )
                .unwrap(),
            Received::RestartRequested {
                duplicate: false,
                ..
            }
        ));
        let shown = b.file(&a3).restart_request.unwrap().received_ms;
        b.store.reject_restart_locked(&guard, shown).unwrap();
        let after = b
            .store
            .try_receive_locked(
                &guard,
                &b.identity,
                a3.key(),
                &f_rej.header,
                &f_rej.ciphertext,
                false,
                b.fresh(),
                day32 + 2_000,
                true,
            )
            .unwrap();
        match after {
            Received::Undecryptable {
                replayed,
                ek_orphaned,
                ..
            } => {
                assert!(replayed && !ek_orphaned, "Row 3 refused ek is Ignored");
            }
            _ => panic!("expected Row 3 Undecryptable"),
        }
    }

    // Approve flow: new fallback request -> approve -> next delivery enters Row 9 and clears request.
    let a4 = Side::new(1, "a-s13-app");
    a4.begin(&b, false).await;
    let f_app = a4.send(&b, "to approve").await;
    {
        let guard = b.store.lock(a4.id()).await.unwrap();
        assert!(matches!(
            b.store
                .try_receive_locked(
                    &guard,
                    &b.identity,
                    a4.key(),
                    &f_app.header,
                    &f_app.ciphertext,
                    false,
                    b.fresh(),
                    day32 + 3_000,
                    true,
                )
                .unwrap(),
            Received::RestartRequested {
                duplicate: false,
                ..
            }
        ));
        let shown = b.file(&a4).restart_request.unwrap().received_ms;
        b.store.approve_restart_locked(&guard, shown).unwrap();
        let pending = match b
            .store
            .try_receive_locked(
                &guard,
                &b.identity,
                a4.key(),
                &f_app.header,
                &f_app.ciphertext,
                false,
                b.fresh(),
                day32 + 4_000,
                false, // even if budget is full, explicit owner approval admits it
            )
            .unwrap()
        {
            Received::Message(p) => p,
            _ => panic!("expected approved Row 9 pending message"),
        };
        assert!(pending.pending_created.is_some());
        b.store
            .commit_receive_locked(&guard, pending, day32 + 4_000, Instant::now())
            .unwrap();
    }
    let final_file = b.file(&a4);
    assert!(final_file.restart_request.is_none());
    assert!(final_file.pending_record().is_some());
}

// S-2 (security review N-3): approve and reject name the request the owner was shown. A newer
// request that replaces it while the prompt is open, even in the same millisecond, gets a
// different `received_ms`, so a stale answer changes nothing and the new request still waits.
#[tokio::test]
async fn s2_restart_answers_bind_to_the_request_shown_not_just_the_contact() {
    let (a, b) = established_pair_sides().await;
    {
        let guard = b.store.lock(a.id()).await.unwrap();
        b.store.set_strict_restart_locked(&guard, true).unwrap();
    }
    let at = T0 + DAY_MS;
    let request = |side: Side, text: &'static str| {
        let b = &b;
        async move {
            side.begin(b, false).await;
            let flight = side.send(b, text).await;
            let guard = b.store.lock(side.id()).await.unwrap();
            let got = b
                .store
                .try_receive_locked(
                    &guard,
                    &b.identity,
                    side.key(),
                    &flight.header,
                    &flight.ciphertext,
                    false,
                    b.fresh(),
                    at,
                    true,
                )
                .unwrap();
            assert!(matches!(
                got,
                Received::RestartRequested {
                    duplicate: false,
                    ..
                }
            ));
            b.file(&side).restart_request.unwrap()
        }
    };

    // The owner opens the prompt for the first request...
    let shown = request(Side::new(1, "a-s2-first"), "first restart").await;
    // ...and before they answer, A restarts again: a new key replaces it in the same millisecond.
    let newer = request(Side::new(1, "a-s2-second"), "second restart").await;
    assert_ne!(newer.ek_pub, shown.ek_pub);
    assert_ne!(
        newer.received_ms, shown.received_ms,
        "a replacement gets a new handle"
    );

    let guard = b.store.lock(a.id()).await.unwrap();
    let before = fs::read(b._dir.0.join("sessions").join(format!("{}.json", a.id()))).unwrap();
    for error in [
        b.store
            .approve_restart_locked(&guard, shown.received_ms)
            .unwrap_err(),
        b.store
            .reject_restart_locked(&guard, shown.received_ms)
            .unwrap_err(),
    ] {
        assert!(error.to_string().contains("changed"), "{error}");
    }
    assert_eq!(
        fs::read(b._dir.0.join("sessions").join(format!("{}.json", a.id()))).unwrap(),
        before,
        "a stale answer writes nothing"
    );
    let waiting = b.file(&a).restart_request.unwrap();
    assert_eq!(waiting.ek_pub, newer.ek_pub);
    assert!(!waiting.approved, "the unseen request was not approved");

    // Answering the request now shown works.
    b.store
        .approve_restart_locked(&guard, newer.received_ms)
        .unwrap();
    let approved = b.file(&a).restart_request.unwrap();
    assert!(approved.approved && approved.ek_pub == newer.ek_pub);
}

// S14: initiator first receive sets ack_due atomically; mint_session_ack_locked encrypts and clears
// ack_due; sending a normal text on an established initiator also clears ack_due.
#[tokio::test]
async fn s14_initiator_first_receive_sets_ack_due_and_mint_clears_it() {
    let (a, b) = (Side::new(1, "a-s14"), Side::new(2, "b-s14"));
    b.offer_hello(&a).await;
    a.begin(&b, true).await;
    let w0 = a.send(&b, "first").await;
    deliver(&b, &a, &w0).await;
    let b_reply = b.send(&a, "reply").await;

    // A receives B's first reply on its unestablished initiator record -> ack_due becomes true!
    let ack_id = {
        let guard = a.store.lock(b.id()).await.unwrap();
        let pending = match a
            .store
            .try_receive_locked(
                &guard,
                &a.identity,
                b.key(),
                &b_reply.header,
                &b_reply.ciphertext,
                false,
                a.fresh(),
                T0,
                true,
            )
            .unwrap()
        {
            Received::Message(p) => p,
            _ => panic!("expected message"),
        };
        let due = pending
            .ack_due_session
            .expect("initiator first receive owes ack");
        a.store
            .commit_receive_locked(&guard, pending, T0, Instant::now())
            .unwrap();
        assert_eq!(a.store.ack_due_record_locked(&guard).unwrap(), Some(due));
        due
    };

    // Minting SessionAck encrypts on `ack_id`, records send key, and clears `ack_due` in one save.
    let sealed = {
        let guard = a.store.lock(b.id()).await.unwrap();
        let sealed = a
            .store
            .mint_session_ack_locked(&guard, ack_id, &Inner::SessionAck {}.to_bytes().unwrap())
            .unwrap()
            .expect("minted ack");
        assert_eq!(a.store.ack_due_record_locked(&guard).unwrap(), None);
        // Second call returns None (ack_due already cleared).
        assert!(
            a.store
                .mint_session_ack_locked(&guard, ack_id, &Inner::SessionAck {}.to_bytes().unwrap())
                .unwrap()
                .is_none()
        );
        sealed
    };
    // B decrypts A's SessionAck cleanly and sees Inner::SessionAck {}.
    {
        let guard = b.store.lock(a.id()).await.unwrap();
        let pending = match b
            .store
            .try_receive_locked(
                &guard,
                &b.identity,
                a.key(),
                &sealed.header,
                &sealed.ciphertext,
                false,
                b.fresh(),
                T0,
                true,
            )
            .unwrap()
        {
            Received::Message(p) => p,
            _ => panic!("B must decrypt SessionAck"),
        };
        assert_eq!(
            Inner::from_bytes(&pending.plaintext).unwrap(),
            Inner::SessionAck {}
        );
        b.store
            .commit_receive_locked(&guard, pending, T0, Instant::now())
            .unwrap();
    }
}

// S15: millisecond-seeded hello IDs are above any legacy second-seeded ID.
#[tokio::test]
async fn s15_hello_ids_are_seeded_in_milliseconds() {
    let (a, b) = (Side::new(1, "a-s15"), Side::new(2, "b-s15"));
    let first = a.store.issue_hello(b.id(), T0).await.unwrap().unwrap();
    assert_eq!(first.id, T0);
    assert!(first.id > T0 / 1000);
}

// S16: a restart deferred by the accept budget (section 4 row 10) writes nothing: the file stays
// byte for byte, its first-flight key is not recorded and its hello key is not consumed, so the very
// same first flight becomes the pending record once the budget has room.
#[tokio::test]
async fn s16_a_deferred_restart_writes_nothing_and_the_same_flight_is_admitted_later() {
    let (_a, b) = established_pair_sides().await;
    let a2 = Side::new(1, "a-restarted-s16");
    let hello = b.offer_hello(&a2).await;
    a2.begin(&b, true).await;
    let f0 = a2.send(&b, "deferred flight").await;
    let ek = f0.header.init.unwrap().ek_pub;
    let before = b.bytes(&a2);

    {
        let guard = b.store.lock(a2.id()).await.unwrap();
        let received = b
            .store
            .try_receive_locked(
                &guard,
                &b.identity,
                a2.key(),
                &f0.header,
                &f0.ciphertext,
                false,
                b.fresh(),
                T0 + 1000,
                false,
            )
            .unwrap();
        assert!(matches!(
            received,
            Received::Deferred {
                reason: DeferReason::RateLimit
            }
        ));
    }
    assert_eq!(b.bytes(&a2), before, "a deferred restart writes nothing");
    let file = b.file(&a2);
    assert!(
        !file.seen_eks.contains(&Key32(ek)),
        "first-flight key not recorded"
    );
    assert!(
        file.issued.iter().any(|key| key.id == hello.id),
        "hello key not consumed"
    );
    assert!(file.pending_record().is_none());

    // The budget has room again: the very same first flight is admitted as the pending record.
    let (created, promoted, unconfirmed, _) = recv_at(&b, &a2, &f0, T0 + 2000, true).await;
    assert_eq!(
        created,
        Some(PendingCreated {
            first_flight: FirstFlight::Hello,
            replaced_pending: false,
        })
    );
    assert!(promoted.is_none());
    assert!(unconfirmed);
    assert!(b.file(&a2).seen_eks.contains(&Key32(ek)));
}

/// A scope with one session record (taken from the worst-case template) and nothing else.
fn scope_with_record(
    template: &SessionRecord,
    owner: NodeId,
    peer: NodeId,
    group: NodeId,
    edit: impl FnOnce(&mut SessionRecord),
) -> SessionFile {
    let mut scope = SessionFile::fresh(owner, peer, T0);
    let mut record = SessionRecord {
        ratchet: RatchetBlob::from_session(&worst_case_session(Some(group))),
        ..template.clone()
    };
    record.id = scope.allocate_session_id().unwrap();
    record.seen_labels.clear();
    record.recent_send_pubs.clear();
    edit(&mut record);
    scope.sessions.push(record);
    scope.version = scope.current_version();
    scope
}

/// D-31 and the live-path review items: nested scopes are aged like the personal state, a restart
/// decision that expires names its group, an empty scope disappears, and the version of a scope
/// follows its content.
#[tokio::test]
async fn nested_scopes_expire_prune_and_keep_their_version_with_their_content() {
    let dir = Dir::new();
    let owner = Identity::from_seed([41; 32]).unwrap().id();
    let peer = Identity::from_seed([42; 32]).unwrap().id();
    let (aged, kept) = (
        Identity::from_seed([43; 32]).unwrap().id(),
        Identity::from_seed([44; 32]).unwrap().id(),
    );
    let store = SessionStore::open(dir.0.join("sessions"), owner, 256).unwrap();
    let template = worst_case_file(&store, owner, peer)
        .sessions
        .last()
        .unwrap()
        .clone();
    let mut file = SessionFile::fresh(owner, peer, T0);
    // The aged scope: a pending record and a restart request, both older than seven days, and a
    // retired record older than eight. Nothing else is left in it once they go.
    let mut old = scope_with_record(&template, owner, peer, aged, |record| {
        record.pending = true;
        record.started_ms = T0;
    });
    let mut retired = old.sessions[0].clone();
    retired.id = old.allocate_session_id().unwrap();
    retired.pending = false;
    retired.retired = true;
    retired.retired_ms = Some(T0);
    old.sessions.push(retired);
    old.restart_request = Some(RestartRequest {
        ek_pub: h32("req"),
        hello_id: None,
        first_flight: FirstFlight::Hello,
        received_ms: T0,
        approved: false,
    });
    // The kept scope holds a young session and an unused hello key.
    let mut young = scope_with_record(&template, owner, peer, kept, |_| {});
    young.new_key(T0).unwrap();
    file.group_scopes.insert(aged, old);
    file.group_scopes.insert(kept, young);
    let now = T0 + 9 * DAY_MS;
    let outcome = file.expire(now);
    assert!(outcome.changed);
    // The personal fields stay false; the scopes report their own group.
    assert!(!outcome.pending_expired && !outcome.request_expired);
    assert_eq!(outcome.scoped_pending_expired, vec![aged]);
    assert_eq!(outcome.scoped_request_expired, vec![aged]);
    // Nothing is left in the aged scope, so the scope itself is gone.
    assert!(!file.group_scopes.contains_key(&aged));
    let scope = &file.group_scopes[&kept];
    assert_eq!(scope.version, scope.current_version());
    assert_eq!(scope.sessions.len(), 1);
    // A retired record inside a scope is pruned by `prune_retired` too, and the version of the
    // scope follows its content.
    file.group_scopes.get_mut(&kept).unwrap().sessions[0].retired = true;
    file.group_scopes.get_mut(&kept).unwrap().sessions[0].retired_ms = Some(T0);
    file.group_scopes.get_mut(&kept).unwrap().active = None;
    assert!(file.prune_retired(now));
    let scope = &file.group_scopes[&kept];
    assert!(scope.sessions.is_empty());
    assert_eq!(scope.version, scope.current_version());
    assert_eq!(scope.version, VERSION);
    store.save(&file).unwrap();
    assert_eq!(store.load_raw(peer).unwrap().unwrap().group_scopes.len(), 1);
}

/// Hello keys belong to one scope. A personal first flight never consumes a group's key, and a
/// group's never consumes a personal one, even when the key numbers are the same.
#[tokio::test]
async fn hello_keys_are_scope_specific() {
    let dir = Dir::new();
    let owner = Identity::from_seed([51; 32]).unwrap().id();
    let peer = Identity::from_seed([52; 32]).unwrap().id();
    let group = Identity::from_seed([53; 32]).unwrap().id();
    let store = SessionStore::open(dir.0.join("sessions"), owner, 256).unwrap();
    let template = worst_case_file(&store, owner, peer)
        .sessions
        .last()
        .unwrap()
        .clone();
    let mut personal = SessionFile::fresh(owner, peer, T0);
    let personal_key = personal.new_key(T0).unwrap();
    let mut scope = scope_with_record(&template, owner, peer, group, |record| {
        record.role = Role::Responder;
        record.hello_id = Some(personal_key.id);
    });
    let group_key = scope.new_key(T0).unwrap();
    // Both files issued key number 0 for different secrets.
    assert_eq!(personal_key.id, group_key.id);
    assert_ne!(personal_key.hk_public, group_key.hk_public);
    scope.issued.retain(|key| key.id == group_key.id);
    personal.group_scopes.insert(group, scope);
    // The scope's responder record used hello number 0: that consumes the scope's key 0 only.
    assert!(personal.finish_hello_deletions());
    assert_eq!(personal.issued.len(), 1, "the personal key survives");
    assert!(personal.group_scopes[&group].issued.is_empty());
    // And the reverse: a personal responder record leaves the scope's key alone.
    let mut other = SessionFile::fresh(owner, peer, T0);
    let personal_key = other.new_key(T0).unwrap();
    let mut scope = scope_with_record(&template, owner, peer, group, |_| {});
    scope.new_key(T0).unwrap();
    other.sessions.push(SessionRecord {
        id: 1,
        role: Role::Responder,
        hello_id: Some(personal_key.id),
        ..scope.sessions[0].clone()
    });
    other.active = Some(1);
    other.next_session_id = 2;
    other.group_scopes.insert(group, scope);
    assert!(other.finish_hello_deletions());
    assert!(other.issued.is_empty());
    assert_eq!(other.group_scopes[&group].issued.len(), 1);
}

#[tokio::test]
async fn a_full_peer_file_defers_new_groups_and_group_keys_give_way_to_personal_growth() {
    let dir = Dir::new();
    let peer = Identity::from_seed([71; 32]).unwrap().id();
    let owner = Identity::from_seed([72; 32]).unwrap().id();
    let group = Identity::from_seed([73; 32]).unwrap().id();
    let store = SessionStore::open(dir.0.join("sessions"), owner, 256).unwrap();
    let mut file = worst_case_file(&store, owner, peer);
    let group_guard = store.lock_group(peer, group).await.unwrap();
    assert!(
        store
            .issue_hello_locked(&group_guard, T0)
            .unwrap()
            .is_none()
    );
    assert!(!store.scope_exists_locked(&group_guard).unwrap());
    drop(group_guard);

    file.issued.pop().unwrap();
    file.sessions.pop().unwrap();
    file.restart_request = None;
    file.strict_restart = false;
    store.save(&file).unwrap();

    let group_guard = store.lock_group(peer, group).await.unwrap();
    assert!(
        store
            .issue_hello_locked(&group_guard, T0)
            .unwrap()
            .is_some()
    );
    assert!(store.scope_exists_locked(&group_guard).unwrap());
    drop(group_guard);

    let personal = store.lock(peer).await.unwrap();
    assert!(store.issue_hello_locked(&personal, T0).unwrap().is_some());
    let saved = store.load_raw(peer).unwrap().unwrap();
    assert_eq!(saved.issued.len(), MAX_UNUSED_KEYS);
    assert_eq!(saved.active, file.active);
    assert_eq!(saved.sessions.len(), file.sessions.len());
    assert!(saved.group_scopes.is_empty());
}

#[tokio::test]
async fn scoped_restart_decisions_name_one_group() {
    let dir = Dir::new();
    let owner = Identity::from_seed([71; 32]).unwrap().id();
    let peer = Identity::from_seed([72; 32]).unwrap().id();
    let group = Identity::from_seed([73; 32]).unwrap().id();
    let other = Identity::from_seed([74; 32]).unwrap().id();
    let store = SessionStore::open(dir.0.join("sessions"), owner, 256).unwrap();
    let guard = store.lock_group(peer, group).await.unwrap();
    let hello = store.issue_hello_locked(&guard, T0).unwrap().unwrap();
    let mut scope = store.load_scope(&guard, true).unwrap().unwrap();
    scope.restart_request = Some(RestartRequest {
        ek_pub: [42; 32],
        hello_id: Some(hello.id),
        first_flight: FirstFlight::Hello,
        received_ms: T0,
        approved: false,
    });
    store.save_scope(&guard, &scope).unwrap();
    drop(guard);

    let wrong = store.lock_group(peer, other).await.unwrap();
    assert!(store.approve_restart_locked(&wrong, T0).is_err());
    drop(wrong);
    let personal = store.lock(peer).await.unwrap();
    assert!(store.reject_restart_locked(&personal, T0).is_err());
    drop(personal);
    let right = store.lock_group(peer, group).await.unwrap();
    assert!(store.approve_restart_locked(&right, T0 + 1).is_err());
    assert_eq!(
        store.approve_restart_locked(&right, T0).unwrap(),
        FirstFlight::Hello
    );
    store.reject_restart_locked(&right, T0).unwrap();
    let saved = store.load_scope(&right, true).unwrap().unwrap();
    assert!(saved.restart_request.is_none());
    assert!(saved.refused_eks.contains(&Key32([42; 32])));
}

#[tokio::test]
async fn scoped_rolling_history_trims_the_oldest_group_entry_after_reopen() {
    let dir = Dir::new();
    let peer = Identity::from_seed([31; 32]).unwrap().id();
    let owner = Identity::from_seed([32; 32]).unwrap().id();
    let groups: Vec<_> = (0..=MAX_ENVELOPES)
        .map(|index| Identity::from_seed([100 + index as u8; 32]).unwrap().id())
        .collect();
    let path = dir.0.join("sessions");
    let store = SessionStore::open(path.clone(), owner, 256).unwrap();
    let oldest = Uuid::new_v4();
    let newest = Uuid::new_v4();

    // Fill all four shared windows from one group, then save a second group after reopening.
    let guard = store.lock_group(peer, groups[0]).await.unwrap();
    let mut scope = SessionFile::fresh(owner, peer, T0);
    scope.peer_speaks_protocol = true;
    scope.peer_hello_envelopes = (0..MAX_ENVELOPES).map(|_| Uuid::new_v4()).collect();
    scope.peer_hello_envelopes[0] = oldest;
    scope.seen_eks = (0..MAX_SEEN_EKS).map(|i| Key32([i as u8; 32])).collect();
    scope.refused_eks = scope.seen_eks[..MAX_REFUSED_EKS].to_vec();
    for _ in 0..MAX_RESTART_LOG {
        scope.push_restart_log(T0, RestartHow::Lost, None).unwrap();
    }
    store.save_scope(&guard, &scope).unwrap();
    drop(guard);
    drop(store);

    let store = SessionStore::open(path, owner, 256).unwrap();
    let guard = store.lock_group(peer, groups[1]).await.unwrap();
    let mut next = SessionFile::fresh(owner, peer, T0);
    next.peer_speaks_protocol = true;
    next.peer_hello_envelopes.push(newest);
    next.seen_eks.push(Key32([200; 32]));
    next.refused_eks.push(Key32([201; 32]));
    next.push_restart_log(T0, RestartHow::Lost, None).unwrap();
    store.save_scope(&guard, &next).unwrap();
    let saved = store.load_raw(peer).unwrap().unwrap();
    let old = &saved.group_scopes[&groups[0]];
    assert_eq!(old.peer_hello_envelopes, scope.peer_hello_envelopes[1..]);
    assert_eq!(old.seen_eks, scope.seen_eks[1..]);
    assert_eq!(old.refused_eks, scope.refused_eks[1..]);
    assert_eq!(old.restart_log, scope.restart_log[1..]);
    assert_eq!(
        saved.group_scopes[&groups[1]].peer_hello_envelopes,
        [newest]
    );
    drop(guard);

    // Nine scopes can all receive a Hello. Add a new entry to the oldest scope again
    // to prove trimming distinguishes old and new entries of the same group.
    for &group in &groups[2..] {
        let guard = store.lock_group(peer, group).await.unwrap();
        store.issue_hello_locked(&guard, T0).unwrap().unwrap();
        assert!(
            store
                .record_peer_hello_locked(&guard, 1, [1; 32], Uuid::new_v4(), T0)
                .unwrap()
        );
    }
    let guard = store.lock_group(peer, groups[0]).await.unwrap();
    let last = Uuid::new_v4();
    assert!(
        store
            .record_peer_hello_locked(&guard, 2, [2; 32], last, T0)
            .unwrap()
    );
    let saved = store.load_raw(peer).unwrap().unwrap();
    assert_eq!(saved.group_scopes.len(), groups.len());
    assert_eq!(saved.group_scopes[&groups[0]].peer_hello_envelopes, [last]);
    assert!(
        saved.group_scopes[&groups[1]]
            .peer_hello_envelopes
            .is_empty()
    );
    assert_eq!(saved.group_window_order.hellos.len(), MAX_ENVELOPES);
}

#[tokio::test]
async fn scoped_restart_first_flight_defers_when_other_scopes_fill_the_budget() {
    let dir = Dir::new();
    let peer = Identity::from_seed([31; 32]).unwrap();
    let owner = Identity::from_seed([32; 32]).unwrap();
    let group = Identity::from_seed([33; 32]).unwrap().id();
    let store = SessionStore::open(dir.0.join("sessions"), owner.id(), 256).unwrap();
    let mut file = worst_case_file(&store, owner.id(), peer.id());
    file.issued.pop();
    file.sessions[1].pending = false;
    file.restart_request = None;
    file.strict_restart = false;
    let mut scope = SessionFile::fresh(owner.id(), peer.id(), T0);
    scope.peer_secure_seen = true;
    let hello = scope.new_key(T0).unwrap();
    file.group_scopes.insert(group, scope);
    store.save(&file).unwrap();
    let guard = store.lock_group(peer.id(), group).await.unwrap();
    let initiator = ratchet::start_group_session(
        &peer,
        owner.public_key(),
        group,
        Some((hello.id, hello.hk_public)),
        h32("restart ek"),
        h32("restart dh"),
    )
    .unwrap();
    let (_, header, ciphertext) = initiator.encrypt(b"restart").unwrap();
    let received = store
        .try_receive_locked(
            &guard,
            &owner,
            peer.public_key(),
            &header,
            &ciphertext,
            false,
            h32("restart receive dh"),
            T0,
            true,
        )
        .unwrap();
    assert!(matches!(
        received,
        Received::Deferred {
            reason: DeferReason::Capacity
        }
    ));
    assert_eq!(
        store
            .load_scope(&guard, false)
            .unwrap()
            .unwrap()
            .sessions
            .len(),
        0
    );
}

#[tokio::test]
async fn scoped_personal_growth_evicts_highest_group_for_file_size() {
    let dir = Dir::new();
    let peer = Identity::from_seed([31; 32]).unwrap().id();
    let owner = Identity::from_seed([32; 32]).unwrap().id();
    let mut groups = [
        Identity::from_seed([33; 32]).unwrap().id(),
        Identity::from_seed([34; 32]).unwrap().id(),
    ];
    groups.sort();
    let mut store = SessionStore::open(dir.0.join("sessions"), owner, 256).unwrap();
    let mut file = worst_case_file(&store, owner, peer);
    let template = file.sessions.pop().unwrap();
    file.sessions.pop().unwrap();
    for group in groups {
        let scope = scope_with_record(&template, owner, peer, group, |_| {});
        file.group_scopes.insert(group, scope);
    }
    file.issued[0].last_queued_ms = None;
    file.peer_hello_envelopes.clear();
    store.save(&file).unwrap();
    store.max_file_bytes = fs::metadata(store.path(peer)).unwrap().len() as usize;
    let evicted = std::sync::Arc::new(Mutex::new(Vec::new()));
    let events = evicted.clone();
    store.on_scope_evicted(move |peer, group| events.lock().unwrap().push((peer, group)));

    // Increase only the serialized size while all count budgets still fit.
    let guard = store.lock(peer).await.unwrap();
    let mut growing = store.load_raw(peer).unwrap().unwrap();
    growing.issued[0].last_queued_ms = Some(u64::MAX);
    growing.peer_hello_envelopes = (0..MAX_ENVELOPES).map(|_| Uuid::new_v4()).collect();
    growing.check_shared_group_budget().unwrap();
    store.write_file(growing, true).unwrap();
    drop(guard);
    let saved = store.load_raw(peer).unwrap().unwrap();
    assert!(saved.group_scopes.contains_key(&groups[0]));
    assert!(!saved.group_scopes.contains_key(&groups[1]));
    assert_eq!(*evicted.lock().unwrap(), [(peer, groups[1])]);
}

#[tokio::test]
async fn scoped_summary_limit_survives_restart_and_resets_only_on_commit() {
    let (a, b) = (Side::new(1, "a"), Side::new(2, "b"));
    let group = Identity::from_seed([3; 32]).unwrap().id();
    let session =
        ratchet::start_group_session(&a.identity, b.key(), group, None, a.fresh(), a.fresh())
            .unwrap();
    let guard = a.store.lock_group(b.id(), group).await.unwrap();
    let record = a
        .store
        .begin_session_initiator_locked(
            &guard,
            &session,
            FirstFlight::Fallback,
            session.init().unwrap().ek_pub,
            T0,
        )
        .unwrap();
    let first = a
        .store
        .encrypt_scoped_summary_locked(&guard, b"first")
        .unwrap();
    let (receiver, _) = ratchet::accept_group_first_flight(
        &b.identity,
        a.key(),
        group,
        None,
        &first.header,
        &first.ciphertext,
        b.fresh(),
    )
    .unwrap();
    for _ in 1..4 {
        a.store
            .encrypt_scoped_summary_locked(&guard, b"summary")
            .unwrap();
    }
    drop(guard);

    let store = SessionStore::open(a._dir.0.join("sessions"), a.id(), 256).unwrap();
    let guard = store.lock_group(b.id(), group).await.unwrap();
    let exhausted = || {
        let before = a.bytes(&b);
        let error = store
            .encrypt_scoped_summary_locked(&guard, b"summary")
            .unwrap_err();
        assert_eq!(error.downcast_ref(), Some(&SessionError::SummaryExhausted));
        assert_eq!(a.bytes(&b), before);
    };
    exhausted();
    assert_eq!(
        store.catch_up_spent_locked(&guard, record).unwrap(),
        Some(0)
    );
    for _ in 0..4 {
        store.encrypt_catchup_locked(&guard, b"history").unwrap();
    }
    store.encrypt_locked(&guard, b"ordinary control").unwrap();
    let (_, header, ciphertext) = receiver.encrypt(b"reply").unwrap();
    let receive = || {
        let Received::Message(pending) = store
            .try_receive_locked(
                &guard,
                &a.identity,
                b.key(),
                &header,
                &ciphertext,
                false,
                a.fresh(),
                T0,
                true,
            )
            .unwrap()
        else {
            panic!("expected the first reply")
        };
        pending
    };
    drop(receive());
    exhausted();
    store
        .commit_receive_locked(&guard, receive(), T0, Instant::now())
        .unwrap();
    let saved = a.file(&b);
    let active = saved.group_scopes[&group].record(record).unwrap();
    assert_eq!((active.summary_spent, active.catch_up_spent), (0, 0));
    assert!(
        !String::from_utf8(a.bytes(&b))
            .unwrap()
            .contains("summary_spent")
    );
    store
        .encrypt_scoped_summary_locked(&guard, b"fresh summary")
        .unwrap();
}

#[tokio::test]
async fn catchup_reply_seals_only_on_the_exact_receive_record() {
    let (a, b) = established().await;
    let guard = a.store.lock(b.id()).await.unwrap();
    let summary = a
        .store
        .active_summary_locked(&guard)
        .unwrap()
        .expect("an active session");
    // A missing record is refused without falling back to the active one or spending credit.
    let error = a
        .store
        .encrypt_catchup_on_locked(&guard, summary.id + 99, b"{}")
        .unwrap_err();
    assert!(matches!(
        error.downcast_ref::<SessionError>(),
        Some(SessionError::NoSession)
    ));
    assert_eq!(
        a.store.catch_up_spent_locked(&guard, summary.id).unwrap(),
        Some(0)
    );
    for _ in 0..4 {
        let sealed = a
            .store
            .encrypt_catchup_on_locked(&guard, summary.id, b"{}")
            .unwrap();
        assert_eq!(sealed.record_id, summary.id);
    }
    assert_eq!(
        a.store.catch_up_spent_locked(&guard, summary.id).unwrap(),
        Some(4)
    );
    let error = a
        .store
        .encrypt_catchup_on_locked(&guard, summary.id, b"{}")
        .unwrap_err();
    assert!(matches!(
        error.downcast_ref::<SessionError>(),
        Some(SessionError::CatchUpExhausted)
    ));
}
