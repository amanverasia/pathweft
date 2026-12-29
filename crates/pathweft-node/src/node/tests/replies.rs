//! Step R4: personal replies. The gate (saved version 3 with a fresh proof, under the session
//! lock, before sealing) decides whether the link travels; an unknown or version-2 contact
//! gets the ordinary 0.3.22 text bytes and still receives the text. The sender always keeps
//! its own link. A resend carries what was first sealed, even when the version was learned in
//! between.
use super::*;
use crate::ReplyTarget;
use crate::node::tests::group_messages;

const TTL: u64 = 600_000;

/// Forget a learned version and its proof, and spend today's `Features` throttle, so the
/// hello loop's tick does not teach version 3 behind this test's back.
fn forget_version(peer: &Peer, contact: NodeId) {
    peer.node().state.groupmsg.set_contact_version(contact, 0);
    let now = outbox::now_ms().unwrap_or(0);
    peer.node().state.features.mark_proof(contact, 0);
    peer.node().state.features.mark_sent(contact, now);
    peer.node().state.features.mark_answer(contact, now);
}

fn teach3(peer: &Peer, contact: NodeId) {
    peer.node().state.features_raise(contact, 3);
}

async fn established_pair() -> (Peer, Peer) {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    group_messages::start_secure(&mut a, &[&b]).await;
    group_messages::start_secure(&mut b, &[&a]).await;
    let _group = group_messages::group_of(&a, &[&b]).await;
    (a, b)
}

async fn queue(peer: &Peer, to: NodeId, text: &str, reply: Option<ReplyTarget>) -> Value {
    let response = peer
        .node()
        .request(Request::Queue {
            to,
            message: text.to_owned(),
            ttl_ms: TTL,
            channel: None,
            reply,
        })
        .await;
    assert!(response.ok, "queue failed: {:?}", response.error);
    response.result.unwrap()
}

/// Wait until `peer`'s page for `contact` holds a text with this content; return its row.
async fn wait_row(peer: &Peer, contact: NodeId, text: &str) -> Value {
    let mut found = None;
    let _ = timeout(Duration::from_secs(20), async {
        loop {
            let page = peer.node().personal_messages(Some(contact), 0).unwrap();
            if let Some(row) = page["messages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["text"] == text)
            {
                found = Some(row.clone());
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    found.unwrap_or_else(|| panic!("text {text:?} never arrived"))
}

fn row_with_text<'a>(rows: &'a [Value], text: &str) -> &'a Value {
    rows.iter().find(|row| row["text"] == text).unwrap()
}

/// Exchange one text each way so both chats hold ids to reply to.
async fn exchange(a: &Peer, b: &Peer) -> (Uuid, Uuid) {
    let from_a = queue(a, b.id, "first from A", None).await;
    let a_id: Uuid = serde_json::from_value(from_a["message_id"].clone()).unwrap();
    wait_row(b, a.id, "first from A").await;
    let from_b = queue(b, a.id, "first from B", None).await;
    let b_id: Uuid = serde_json::from_value(from_b["message_id"].clone()).unwrap();
    wait_row(a, b.id, "first from B").await;
    (a_id, b_id)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn version3_contact_gets_the_link_and_both_sides_show_the_quote() {
    let (mut a, mut b) = established_pair().await;
    forget_version(&a, b.id);
    forget_version(&b, a.id);
    let (a_id, _b_id) = exchange(&a, &b).await;
    // Both know version 3 with a fresh proof (the real Features flow is covered in R2 tests).
    teach3(&a, b.id);
    teach3(&b, a.id);
    queue(
        &b,
        a.id,
        "answer to A",
        Some(ReplyTarget {
            to: a_id,
            mine: false,
        }),
    )
    .await;
    let at_a = wait_row(&a, b.id, "answer to A").await;
    assert_eq!(at_a["reply"]["state"], "present");
    assert_eq!(
        at_a["reply"]["author_own"], true,
        "the original was A's own text"
    );
    assert_eq!(at_a["reply"]["text"], "first from A");
    assert_eq!(at_a["reply"]["to"], a_id.to_string());
    let page_b = b.node().personal_messages(Some(a.id), 0).unwrap();
    let at_b = row_with_text(page_b["messages"].as_array().unwrap(), "answer to A");
    assert_eq!(at_b["reply"]["state"], "present");
    assert_eq!(at_b["reply"]["author_own"], false);
    assert_eq!(at_b["reply"]["text"], "first from A");
    assert_eq!(page_b["peer_takes_replies"], "yes");
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_and_v2_contacts_get_the_plain_text_and_no_link() {
    let (mut a, mut b) = established_pair().await;
    forget_version(&a, b.id);
    forget_version(&b, a.id);
    let (a_id, _) = exchange(&a, &b).await;
    // Unknown at B again (the exchange's own traffic may have re-taught B): forget once more
    // immediately before sealing, so nothing can teach B in between.
    forget_version(&b, a.id);
    // Unknown at B: the sealed payload kept in B's outbox carries no reply field at all.
    let sent = queue(
        &b,
        a.id,
        "plain answer",
        Some(ReplyTarget {
            to: a_id,
            mine: false,
        }),
    )
    .await;
    let message_id: Uuid = serde_json::from_value(sent["message_id"].clone()).unwrap();
    let stored = b
        .node()
        .state
        .outbox
        .lock()
        .unwrap()
        .read_inner(message_id, &b.node().state.identity)
        .unwrap()
        .expect("a secure queued text keeps its payload");
    assert_eq!(
        stored,
        Payload::Text {
            text: "plain answer".into(),
            reply: None,
        },
        "the bytes for an unknown contact are the 0.3.22 form"
    );
    let at_a = wait_row(&a, b.id, "plain answer").await;
    assert!(at_a.get("reply").is_none(), "no link travelled: {at_a}");
    // B keeps its own link either way.
    let page_b = b.node().personal_messages(Some(a.id), 0).unwrap();
    let at_b = row_with_text(page_b["messages"].as_array().unwrap(), "plain answer");
    assert_eq!(at_b["reply"]["state"], "present");
    assert_eq!(
        b.node().personal_messages(Some(a.id), 0).unwrap()["peer_takes_replies"],
        "unknown"
    );
    // Version 2 saved (with a fresh proof): still plain.
    b.node().state.groupmsg.raise_contact_version(a.id, 2);
    b.node().state.features_note_proof(a.id);
    queue(
        &b,
        a.id,
        "second plain answer",
        Some(ReplyTarget {
            to: a_id,
            mine: false,
        }),
    )
    .await;
    let at_a2 = wait_row(&a, b.id, "second plain answer").await;
    assert!(
        at_a2.get("reply").is_none(),
        "no link to a v2 contact: {at_a2}"
    );
    assert_eq!(
        b.node().personal_messages(Some(a.id), 0).unwrap()["peer_takes_replies"],
        "no"
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resend_carries_what_was_first_sealed_even_if_version_learned_since() {
    let (mut a, mut b) = established_pair().await;
    forget_version(&a, b.id);
    forget_version(&b, a.id);
    let (_a_id, b_id) = exchange(&a, &b).await;
    b.stop().await;
    // A seals the reply while B is unknown (no link), then learns B is version 3, then B returns.
    queue(
        &a,
        b.id,
        "waiting answer",
        Some(ReplyTarget {
            to: b_id,
            mine: false,
        }),
    )
    .await;
    a.node().state.features_raise(b.id, 3);
    group_messages::start_secure(&mut b, &[&a]).await;
    let at_b = wait_row(&b, a.id, "waiting answer").await;
    assert!(
        at_b.get("reply").is_none(),
        "the resend kept the first-sealed bytes: {at_b}"
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quote_states_missing_and_truncated_and_bad_targets() {
    let (mut a, mut b) = established_pair().await;
    forget_version(&a, b.id);
    forget_version(&b, a.id);
    // Teach version 3 both ways so the link travels.
    let long = "é".repeat(200);
    let sent_long = queue(&a, b.id, &long, None).await;
    let long_id: Uuid = serde_json::from_value(sent_long["message_id"].clone()).unwrap();
    wait_row(&b, a.id, &long).await;
    let first_b = queue(&b, a.id, "first from B", None).await;
    let b_id: Uuid = serde_json::from_value(first_b["message_id"].clone()).unwrap();
    wait_row(&a, b.id, "first from B").await;
    teach3(&a, b.id);
    teach3(&b, a.id);
    queue(
        &b,
        a.id,
        "about the long one",
        Some(ReplyTarget {
            to: long_id,
            mine: false,
        }),
    )
    .await;
    let at_a = wait_row(&a, b.id, "about the long one").await;
    let preview = at_a["reply"]["text"].as_str().unwrap();
    assert!(
        preview.len() <= 200 && long.starts_with(preview),
        "{preview:?}"
    );
    assert!(
        preview.len() > 100,
        "a real start of the original: {preview:?}"
    );
    // Forget the original on the reading phone (B received it): B's quote becomes missing,
    // without text. A's own copy still shows the preview.
    let forgot = b
        .node()
        .request(Request::InboxForget {
            message_id: long_id,
            source: Some(a.id),
            channel: None,
        })
        .await;
    assert!(forgot.ok, "{:?}", forgot.error);
    let page_b = b.node().personal_messages(Some(a.id), 0).unwrap();
    let row = row_with_text(page_b["messages"].as_array().unwrap(), "about the long one");
    assert_eq!(row["reply"]["state"], "missing");
    assert!(row["reply"].get("text").is_none());
    // Bad targets are refused before anything is sealed.
    for target in [
        ReplyTarget {
            to: Uuid::nil(),
            mine: false,
        },
        ReplyTarget {
            to: Uuid::new_v4(),
            mine: false,
        },
        ReplyTarget {
            to: b_id,
            mine: true,
        },
    ] {
        let refused = a
            .node()
            .request(Request::Queue {
                to: b.id,
                message: "should not go".into(),
                ttl_ms: TTL,
                channel: None,
                reply: Some(target),
            })
            .await;
        assert!(!refused.ok, "{target:?} was accepted");
        assert!(
            refused
                .error
                .as_deref()
                .unwrap()
                .starts_with("reply_bad_target"),
            "{:?}",
            refused.error
        );
    }
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn personal_message_page_holds_the_named_message() {
    // A plain (forward-secrecy off) node: receive forty texts by sealing them straight in.
    let folder = TestDirectory(PathBuf::from(format!("/tmp/pw-test-{}", Uuid::new_v4())));
    storage::private_directory(&folder.0).unwrap();
    let owner = Identity::generate().unwrap();
    let friend = Identity::generate().unwrap();
    storage::save_identity(&folder.0.join("identity.json"), &owner).unwrap();
    let config = json!({"name":"phone","identity":folder.0.join("identity.json"),
        "control_socket":folder.0.join("control.sock"),"listen":"127.0.0.1:0",
        "contacts":[friend.public_key()],"forward_secrecy":false});
    let config = serde_json::from_value(config).unwrap();
    let node = Node::start_with_history(config, Arc::new(|_| {}))
        .await
        .unwrap();
    let mut ids = Vec::new();
    for n in 0..40 {
        let payload = Payload::Text {
            text: format!("message {n}"),
            reply: None,
        };
        let packet = friend.seal(owner.public_key(), payload).unwrap();
        ids.push(packet.id);
        let mut inbox = node.state.inbox.lock().unwrap();
        let saved = inbox.accept(&owner, friend.public_key(), &packet, n + 1);
        assert!(matches!(saved.unwrap(), Acceptance::New { .. }));
        drop(inbox);
    }
    let page = node
        .personal_message_page(friend.id(), ids[20], false)
        .unwrap();
    let rows = page["messages"].as_array().unwrap();
    assert!(
        rows.iter()
            .any(|row| row["message_id"] == ids[20].to_string())
    );
    let start = page["start"].as_u64().unwrap();
    let again = node
        .personal_messages(Some(friend.id()), start as usize)
        .unwrap();
    let again_ids: Vec<_> = again["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["message_id"].clone())
        .collect();
    let page_ids: Vec<_> = rows.iter().map(|row| row["message_id"].clone()).collect();
    assert_eq!(again_ids, page_ids, "the same page by its start");
    // Wrong direction and unknown ids are message_gone.
    let wrong = node.personal_message_page(friend.id(), ids[20], true);
    assert!(wrong.is_err() && wrong.unwrap_err().to_string().starts_with("message_gone"));
    let unknown = node.personal_message_page(friend.id(), Uuid::new_v4(), false);
    assert!(unknown.is_err());
    node.shutdown().await.unwrap();
}

/// Exact copies of the 0.3.22 readers (review H1): the same serde shapes, with
/// `deny_unknown_fields` and no `reply` field anywhere. 0.3.24 already reads the field; the
/// plain stored form also keeps a phone going back further able to open its chats.
#[derive(serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[allow(dead_code)] // only whether the old reader accepts matters, not the fields
enum OldPayload {
    Text { text: String },
}

#[derive(serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[allow(dead_code)]
enum OldInner {
    Text { id: Uuid, text: String },
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stored_reply_bytes_stay_readable_by_the_old_reader() {
    let (mut a, mut b) = established_pair().await;
    // The test peers start without kept history; attach it so the finished-move happens here.
    a.node()
        .state
        .keep_history(&a.dir.0.join("control.sock"))
        .unwrap();
    forget_version(&a, b.id);
    forget_version(&b, a.id);
    let (a_id, _b_id) = exchange(&a, &b).await;
    b.stop().await;
    // Version 3 at A: the first seal carries the link, but what is kept at rest must be the
    // plain form, or going back to 0.3.22 would break this chat (review H1).
    teach3(&a, b.id);
    let queued = queue(
        &a,
        b.id,
        "waiting reply",
        Some(ReplyTarget {
            to: a_id,
            mine: true,
        }),
    )
    .await;
    let message_id: Uuid = serde_json::from_value(queued["message_id"].clone()).unwrap();
    // The old reader copy really is strict: the gated inner form is refused by it.
    let gated = Inner::Text {
        id: message_id,
        text: "waiting reply".into(),
        reply: Some(pathweft_core::ReplyRef {
            to: a_id,
            mine: true,
        }),
    };
    assert!(
        serde_json::from_slice::<OldInner>(&gated.to_bytes().unwrap()).is_err(),
        "0.3.22 reader copy refuses a reply-carrying inner"
    );
    let plain_inner = Inner::Text {
        id: message_id,
        text: "waiting reply".into(),
        reply: None,
    };
    assert!(
        serde_json::from_slice::<OldInner>(&plain_inner.to_bytes().unwrap()).is_ok(),
        "0.3.22 reader copy accepts the plain inner"
    );
    // Outbox (still waiting): stored payload is plain and old-readable.
    let stored = a
        .node()
        .state
        .outbox
        .lock()
        .unwrap()
        .read_inner(message_id, &a.node().state.identity)
        .unwrap()
        .expect("waiting entry keeps its inner payload");
    assert!(
        matches!(stored, Payload::Text { reply: None, .. }),
        "outbox keeps the plain form: {stored:?}"
    );
    let bytes = serde_json::to_vec(&stored).unwrap();
    assert!(
        serde_json::from_slice::<OldPayload>(&bytes).is_ok(),
        "0.3.22 reader copy accepts the waiting outbox bytes"
    );
    // Deliver it, then push it into history (16+ finished texts) and check those bytes too.
    group_messages::start_secure(&mut b, &[&a]).await;
    wait_row(&b, a.id, "waiting reply").await;
    for i in 0..18 {
        let text = format!("filler {i}");
        queue(&a, b.id, &text, None).await;
        wait_row(&b, a.id, &text).await;
    }
    // Poll until the finished-move takes the reply into history (it keeps the newest few).
    let mut historical = None;
    let _ = timeout(Duration::from_secs(30), async {
        loop {
            a.node().state.move_finished_texts().unwrap();
            historical = a
                .node()
                .state
                .outbox
                .lock()
                .unwrap()
                .history_inner_payload(&a.node().state.identity, b.id, message_id)
                .unwrap();
            if historical.is_some() {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    let historical = historical.expect("the reply moved into history");
    assert!(
        matches!(historical, Payload::Text { reply: None, .. }),
        "history keeps the plain form: {historical:?}"
    );
    let bytes = serde_json::to_vec(&historical).unwrap();
    assert!(
        serde_json::from_slice::<OldPayload>(&bytes).is_ok(),
        "0.3.22 reader copy accepts the history bytes"
    );
    // The sender still sees its own quote (the link lives in the extras file).
    let page = a.node().personal_messages(Some(b.id), 0).unwrap();
    let own = row_with_text(page["messages"].as_array().unwrap(), "waiting reply");
    assert_eq!(own["reply"]["state"], "present");
    a.stop().await;
    b.stop().await;
}

/// A listener standing in for a stopped peer: records every envelope written to it and never
/// answers (review H1b tests). The first flight reaches it, receipt queries reach it, and a
/// phone that dropped the text as malformed behaves exactly like this.
struct Capture {
    frames: Arc<Mutex<Vec<Envelope>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Capture {
    async fn start(addr: std::net::SocketAddr) -> Self {
        let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
        let frames: Arc<Mutex<Vec<Envelope>>> = Arc::default();
        let sink = frames.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let sink = sink.clone();
                tokio::spawn(async move {
                    if let Ok(envelope) = crate::wire::read::<Envelope, _>(&mut stream).await {
                        sink.lock().unwrap().push(envelope);
                    }
                });
            }
        });
        Self { frames, task }
    }

    /// The first flight of one text: its envelope id is the inner message id. The capture also
    /// takes other secure frames (group catch-up, receipts), so "the first secure one" is not it.
    fn first_flight(&self, message_id: Uuid) -> Option<Envelope> {
        self.frames
            .lock()
            .unwrap()
            .iter()
            .find(|frame| frame.id == message_id)
            .cloned()
    }

    /// How many redeliveries taken so far hold exactly the first flight of this text.
    fn redelivered(&self, receiver: &Identity, sender: PublicKey, message_id: Uuid) -> usize {
        let first = self.first_flight(message_id).expect("the first flight");
        let first = receiver.open(sender, &first).unwrap();
        self.frames
            .lock()
            .unwrap()
            .iter()
            .filter(|frame| {
                matches!(
                    receiver.open(sender, frame),
                    Ok(Payload::Redelivery { packet })
                        if packet.id == message_id
                            && receiver.open(sender, &packet).is_ok_and(|inner| inner == first)
                )
            })
            .count()
    }

    async fn stop(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn identity_of(peer: &Peer) -> Identity {
    storage::load_identity(&peer.dir.0.join("identity.json")).unwrap()
}

/// This peer's raw outbox entry envelope id for a message id (the file the worker commits).
fn stored_envelope_id(peer: &Peer, message_id: Uuid) -> Option<Uuid> {
    let raw: Value =
        serde_json::from_slice(&std::fs::read(peer.dir.0.join("control.sock.outbox.json")).ok()?)
            .ok()?;
    raw["entries"]
        .as_array()?
        .iter()
        // `message_id` is written only when it differs from the envelope's id.
        .find(|entry| {
            entry["message_id"] == json!(message_id) || entry["packet"]["id"] == json!(message_id)
        })
        .and_then(|entry| entry["packet"]["id"].as_str())
        .and_then(|id| Uuid::parse_str(id).ok())
}

/// Shorten this peer's receipt recovery so a query and the step after it happen in moments.
fn shorten_recovery(peer: &Peer) {
    let mut outbox = peer.node().state.outbox.lock().unwrap();
    outbox.set_receipt_wait_ms(50);
    outbox.set_recovery_step_ms(50);
}

/// Nudge an entry due now (test-only setter), so recovery passes do not wait out backoffs.
fn nudge(peer: &Peer, message_id: Uuid) {
    let mut outbox = peer.node().state.outbox.lock().unwrap();
    outbox.set_next_attempt_ms(message_id, 1);
}

/// Review H1b, old receiver: the proof says version 3 but the phone is really on 0.3.22 rules
/// and drops the reply-carrying first flight as malformed. It never answers the receipt query,
/// so after that first unanswered query the sender reseals the same inner id in plain form and
/// the text still arrives, without the quote.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unanswered_query_reseals_plain_and_the_text_still_arrives() {
    let (mut a, mut b) = established_pair().await;
    forget_version(&a, b.id);
    forget_version(&b, a.id);
    let (_a_id, b_id) = exchange(&a, &b).await;
    teach3(&a, b.id);
    teach3(&b, a.id);
    shorten_recovery(&a);
    b.stop().await;
    let capture = Capture::start(b.addr).await;
    let queued = queue(
        &a,
        b.id,
        "answer drops plain",
        Some(ReplyTarget {
            to: b_id,
            mine: false,
        }),
    )
    .await;
    let message_id: Uuid = serde_json::from_value(queued["message_id"].clone()).unwrap();
    let mut before = 0;
    // The capture (the old phone) takes the first flight and stays silent. Poll until the
    // entry was resealed: its envelope id is no longer the inner id.
    let mut resealed = false;
    let _ = timeout(Duration::from_secs(25), async {
        loop {
            if stored_envelope_id(&a, message_id).is_some_and(|id| id != message_id) {
                resealed = true;
                break;
            }
            before = attempts(&a, message_id).0;
            nudge(&a, message_id);
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(resealed, "entry resealed plain after the unanswered query");
    assert!(before > 0, "the first flight counted");
    assert!(
        attempts(&a, message_id).0 >= before,
        "the attempts counter is kept, so the mailbox is not put off"
    );
    capture.stop().await;
    // The real B comes back: the resealed plain text arrives, once, with no quote.
    group_messages::start_secure(&mut b, &[&a]).await;
    let row = wait_row(&b, a.id, "answer drops plain").await;
    assert!(
        row.get("reply").is_none(),
        "the resealed text arrives plain: {row}"
    );
    let page = b.node().personal_messages(Some(a.id), 0).unwrap();
    let count = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["text"] == "answer drops plain")
        .count();
    assert_eq!(count, 1, "shown once");
    a.stop().await;
    b.stop().await;
}

/// Review H1b, new receiver, lost receipt: B took the first flight (with the quote) but its
/// receipt never reached A. A's query is answered from B's stored receipt, so no reseal
/// happens: the text stays shown once, with the quote.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn answered_query_keeps_the_quote_and_shows_once() {
    let (mut a, mut b) = established_pair().await;
    forget_version(&a, b.id);
    forget_version(&b, a.id);
    let (_a_id, b_id) = exchange(&a, &b).await;
    teach3(&a, b.id);
    teach3(&b, a.id);
    shorten_recovery(&a);
    b.stop().await;
    let capture = Capture::start(b.addr).await;
    let queued = queue(
        &a,
        b.id,
        "kept quote",
        Some(ReplyTarget {
            to: b_id,
            mine: false,
        }),
    )
    .await;
    let message_id: Uuid = serde_json::from_value(queued["message_id"].clone()).unwrap();
    let mut first_flight = None;
    let _ = timeout(Duration::from_secs(25), async {
        loop {
            first_flight = capture.first_flight(message_id);
            if first_flight.is_some() {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let first_flight = first_flight.expect("the first flight reached the capture");
    capture.stop().await;
    // A goes away so B's receipt has nowhere to go; B takes the first flight by hand.
    a.stop().await;
    group_messages::start_secure(&mut b, &[&a]).await;
    // B takes it and mints its receipt; sending that receipt to the stopped A fails here,
    // which is exactly the lost receipt this test is about.
    let _ = b.node().state.received(first_flight).await;
    let at_b = wait_row(&b, a.id, "kept quote").await;
    assert_eq!(
        at_b["reply"]["state"], "present",
        "B shows the quote: {at_b}"
    );
    // A returns alone: its query reaches B, B answers from its stored receipt, A confirms
    // without resealing (the envelope id is still the inner id).
    group_messages::start_secure(&mut a, &[&b]).await;
    shorten_recovery(&a);
    let mut delivered = false;
    let mut reseal_seen = false;
    let _ = timeout(Duration::from_secs(25), async {
        loop {
            nudge(&a, message_id);
            if stored_envelope_id(&a, message_id).is_some_and(|id| id != message_id) {
                reseal_seen = true;
            }
            let list = a.node().state.outbox.lock().unwrap().list();
            if list["entries"].as_array().unwrap().iter().any(|entry| {
                entry["message_id"] == json!(message_id) && entry["state"] == "delivered"
            }) {
                delivered = true;
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(delivered, "the answered query confirmed the entry");
    assert!(!reseal_seen, "no reseal happened");
    let page = b.node().personal_messages(Some(a.id), 0).unwrap();
    let rows: Vec<_> = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["text"] == "kept quote")
        .collect();
    assert_eq!(rows.len(), 1, "shown once");
    assert_eq!(rows[0]["reply"]["state"], "present", "still with the quote");
    a.stop().await;
    b.stop().await;
}

/// Review H1b: when B's session is reset (B could not decrypt, so it sends SessionReset and A
/// applies it), A's version proof for B is cleared and the gate closes, even though the saved
/// version 3 stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_reset_clears_the_version_proof() {
    let (mut a, mut b) = established_pair().await;
    forget_version(&a, b.id);
    forget_version(&b, a.id);
    let _ = exchange(&a, &b).await;
    teach3(&a, b.id);
    assert!(
        a.node().state.peer_takes_new_forms(b.id),
        "gate open with a fresh proof"
    );
    // Two real secure envelopes for B, sealed one after the other. B takes the first, so the
    // second is on a chain B is reading: only then does a corrupted copy ask for a reset.
    // (Without it the answer depends on whether B happened to have read anything of this chain.)
    b.stop().await;
    let mut sealed = Vec::new();
    for text in ["read me first", "corrupt me"] {
        let queued = queue(&a, b.id, text, None).await;
        let message_id: Uuid = serde_json::from_value(queued["message_id"].clone()).unwrap();
        let raw: Value = serde_json::from_slice(
            &std::fs::read(a.dir.0.join("control.sock.outbox.json")).unwrap(),
        )
        .unwrap();
        let packet: Envelope = serde_json::from_value(
            raw["entries"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["packet"]["id"] == json!(message_id))
                .unwrap()["packet"]
                .clone(),
        )
        .unwrap();
        // Withdraw it: A would otherwise deliver the good copy as soon as B is back, and the
        // corrupted one would then be a mere repeat.
        a.node()
            .state
            .outbox
            .lock()
            .unwrap()
            .cancel(message_id)
            .unwrap();
        sealed.push(packet);
    }
    let packet = sealed.pop().unwrap();
    let first = sealed.pop().unwrap();
    let Payload::Secure { header, ciphertext } = identity_of(&a).open_sent(b.key, &packet).unwrap()
    else {
        panic!("expected a secure envelope");
    };
    let mut bytes = ciphertext.into_bytes();
    let mid = bytes.len() / 2;
    bytes[mid] = if bytes[mid] == b'A' { b'B' } else { b'A' };
    let corrupted = identity_of(&a)
        .seal_with_id(
            b.key,
            Payload::Secure {
                header,
                ciphertext: String::from_utf8(bytes).unwrap(),
            },
            packet.id,
        )
        .expect("the corrupted envelope seals");
    group_messages::start_secure(&mut b, &[&a]).await;
    let _ = b.node().state.received(first).await;
    wait_row(&b, a.id, "read me first").await;
    let _ = b.node().state.received(corrupted).await;
    // B answers undecryptable with a SessionReset; A applies it and clears the proof.
    let mut cleared = false;
    let _ = timeout(Duration::from_secs(25), async {
        loop {
            if !a.node().state.peer_takes_new_forms(b.id) {
                cleared = true;
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(cleared, "the version proof was cleared by the reset");
    assert_eq!(
        a.node().state.groupmsg.contact_version(b.id),
        3,
        "the saved version itself stays"
    );
    a.stop().await;
    b.stop().await;
}

/// A secure text of `from` with a chosen inner id, as a changed app could make it.
async fn crafted(from: &Peer, to: &Peer, inner: Inner) -> Envelope {
    let sessions = from.node().state.sessions.as_ref().unwrap();
    let guard = sessions.lock(to.id).await.unwrap();
    let plaintext = inner.to_bytes().unwrap();
    let sealed = sessions.encrypt_locked(&guard, &plaintext).unwrap();
    identity_of(from)
        .seal_with_id(
            to.key,
            Payload::secure(&sealed.header, &sealed.ciphertext),
            Uuid::new_v4(),
        )
        .unwrap()
}

fn quoting(id: Uuid, text: &str, to: Uuid, mine: bool) -> Inner {
    Inner::Text {
        id,
        text: text.to_owned(),
        reply: Some(pathweft_core::ReplyRef { to, mine }),
    }
}

fn rows(peer: &Peer, contact: NodeId) -> Vec<Value> {
    peer.node().personal_messages(Some(contact), 0).unwrap()["messages"]
        .as_array()
        .unwrap()
        .clone()
}

/// A contact cannot put a quote on a message of mine by sending a text under its id.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_text_under_the_id_of_my_message_puts_no_quote_on_it() {
    let (mut a, mut b) = established_pair().await;
    let (a_id, b_id) = exchange(&a, &b).await;
    let forged = crafted(&b, &a, quoting(a_id, "forged", b_id, true)).await;
    let _ = a.node().state.received(forged).await;
    let forged_row = wait_row(&a, b.id, "forged").await;
    assert!(forged_row.get("reply").is_none(), "{forged_row}");
    let all = rows(&a, b.id);
    let mine = row_with_text(&all, "first from A");
    assert!(mine.get("reply").is_none(), "a quote I never wrote: {mine}");
    let links = a
        .node()
        .state
        .chat_extras
        .data(crate::chat_extras::ChatId::personal(b.id))
        .links;
    assert!(links.is_empty(), "nothing saved: {links:?}");
    a.stop().await;
    b.stop().await;
}

/// A repeat of an old message cannot add a quote to it afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resent_old_message_gets_no_quote_afterwards() {
    let (mut a, mut b) = established_pair().await;
    let (a_id, b_id) = exchange(&a, &b).await;
    let again = crafted(&b, &a, quoting(b_id, "first from B", a_id, false)).await;
    let _ = a.node().state.received(again).await;
    let all = rows(&a, b.id);
    let row = row_with_text(&all, "first from B");
    assert!(row.get("reply").is_none(), "added afterwards: {row}");
    a.stop().await;
    b.stop().await;
}

/// A received text under the id of my message shares no reaction with it, in either direction.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_text_under_the_id_of_my_message_shares_no_reaction_with_it() {
    let (mut a, mut b) = established_pair().await;
    let (a_id, _) = exchange(&a, &b).await;
    let forged = crafted(
        &b,
        &a,
        Inner::Text {
            id: a_id,
            text: "forged".to_owned(),
            reply: None,
        },
    )
    .await;
    let _ = a.node().state.received(forged).await;
    wait_row(&a, b.id, "forged").await;
    teach3(&a, b.id);
    let refused = a.node().reaction_set(b.id, a_id, false, 2).await;
    assert_eq!(refused.unwrap_err().to_string(), "message_gone");
    a.node().reaction_set(b.id, a_id, true, 3).await.unwrap();
    let mut all = rows(&a, b.id);
    let _ = timeout(Duration::from_secs(20), async {
        while row_with_text(&all, "first from A")["reactions"]["own"] != 3 {
            sleep(Duration::from_millis(50)).await;
            all = rows(&a, b.id);
        }
    })
    .await;
    assert_eq!(row_with_text(&all, "first from A")["reactions"]["own"], 3);
    let other = row_with_text(&all, "forged");
    assert!(other.get("reactions").is_none(), "{other}");
    a.stop().await;
    b.stop().await;
}

fn attempts(peer: &Peer, message_id: Uuid) -> (u64, u64) {
    let raw: Value = serde_json::from_slice(
        &std::fs::read(peer.dir.0.join("control.sock.outbox.json")).unwrap(),
    )
    .unwrap();
    let entry = raw["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| {
            entry["message_id"] == json!(message_id) || entry["packet"]["id"] == json!(message_id)
        })
        .unwrap();
    (
        entry["attempts"].as_u64().unwrap(),
        entry["redeliveries"].as_u64().unwrap_or(0),
    )
}

/// A text that left without a link is never sealed again after an unanswered query: the same
/// envelope goes out, as on `main`. Covers a plain text and a reply to an older phone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_text_without_a_link_keeps_its_envelope_after_an_unanswered_query() {
    for older_reply in [false, true] {
        let (mut a, mut b) = established_pair().await;
        forget_version(&a, b.id);
        forget_version(&b, a.id);
        let (_, b_id) = exchange(&a, &b).await;
        forget_version(&a, b.id);
        shorten_recovery(&a);
        b.stop().await;
        let capture = Capture::start(b.addr).await;
        let reply = older_reply.then_some(ReplyTarget {
            to: b_id,
            mine: false,
        });
        let queued = queue(&a, b.id, "no link inside", reply).await;
        let message_id: Uuid = serde_json::from_value(queued["message_id"].clone()).unwrap();
        // The first flight, then (after the unanswered query) the same bytes again.
        let _ = timeout(Duration::from_secs(25), async {
            loop {
                nudge(&a, message_id);
                let resealed =
                    stored_envelope_id(&a, message_id).is_some_and(|id| id != message_id);
                if resealed || attempts(&a, message_id).1 >= 2 {
                    break;
                }
                sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
        let envelope = stored_envelope_id(&a, message_id).unwrap();
        assert_eq!(envelope, message_id, "resealed (older_reply={older_reply})");
        assert!(attempts(&a, message_id).1 >= 2, "redelivered as before");
        let copies = capture.redelivered(&identity_of(&b), a.key, message_id);
        assert!(copies >= 2, "the same sealed bytes each time: {copies}");
        capture.stop().await;
        a.stop().await;
    }
}

/// Review nit: the sender's own link is saved also when a direct send times out after the
/// envelope was written (the text may already be with the peer; a resend dedups there).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn timed_out_direct_reply_still_saves_the_own_link() {
    let (mut a, mut b) = established_pair().await;
    forget_version(&a, b.id);
    forget_version(&b, a.id);
    let (_a_id, b_id) = exchange(&a, &b).await;
    teach3(&a, b.id);
    b.stop().await;
    // A capture listener takes the bytes (so the write happens) and never answers.
    let capture = Capture::start(b.addr).await;
    let response = a
        .node()
        .request(Request::Send {
            to: b.id,
            message: "direct reply".to_owned(),
            timeout_ms: 800,
            channel: None,
            reply: Some(ReplyTarget {
                to: b_id,
                mine: false,
            }),
        })
        .await;
    assert!(!response.ok, "the send timed out waiting for its receipt");
    let link = a
        .node()
        .state
        .chat_extras
        .data(crate::chat_extras::ChatId::personal(b.id))
        .links
        .into_iter()
        .find(|link| link.to == crate::chat_extras::TargetId::personal(b_id))
        .expect("the sender's own link was saved despite the timeout");
    let crate::chat_extras::TargetId::Personal(sent) = link.message else {
        panic!("a personal link");
    };
    let mut frame = None;
    let _ = timeout(Duration::from_secs(10), async {
        loop {
            frame = capture.first_flight(sent);
            if frame.is_some() {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        frame.is_some(),
        "the link names the envelope that was written"
    );
    capture.stop().await;
    a.stop().await;
}

/// The mark "this reply left with its link" is what allows the plain reseal to a contact that
/// went back to an older app, so it is on disk when the queue request returns, not a delayed
/// save later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_queued_reply_that_was_sealed_with_its_link_is_marked_on_disk_at_once() {
    let (mut a, mut b) = established_pair().await;
    forget_version(&a, b.id);
    forget_version(&b, a.id);
    let (_, b_id) = exchange(&a, &b).await;
    b.stop().await;
    teach3(&a, b.id);
    let reply = Some(ReplyTarget {
        to: b_id,
        mine: false,
    });
    let queued = queue(&a, b.id, "marked at once", reply).await;
    let message_id: Uuid = serde_json::from_value(queued["message_id"].clone()).unwrap();
    let directory =
        crate::chat_extras::ChatExtras::directory_for(&a.dir.0.join("control.sock")).unwrap();
    let again = crate::chat_extras::ChatExtras::open(directory, a.id).unwrap();
    assert!(
        again.own_link_sealed(
            crate::chat_extras::ChatId::personal(b.id),
            crate::chat_extras::TargetId::personal(message_id),
        ),
        "the mark is not on disk"
    );
    a.stop().await;
}

/// A save of the mark that fails loses the quote's mark only: the request succeeds and the
/// text waits in the outbox exactly once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_save_of_the_mark_still_queues_the_reply_once() {
    use std::os::unix::fs::PermissionsExt;
    let (mut a, mut b) = established_pair().await;
    forget_version(&a, b.id);
    forget_version(&b, a.id);
    let (_, b_id) = exchange(&a, &b).await;
    b.stop().await;
    teach3(&a, b.id);
    let directory =
        crate::chat_extras::ChatExtras::directory_for(&a.dir.0.join("control.sock")).unwrap();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o500)).unwrap();
    let reply = Some(ReplyTarget {
        to: b_id,
        mine: false,
    });
    let queued = timeout(
        Duration::from_secs(15),
        queue(&a, b.id, "kept although the mark is not", reply),
    )
    .await;
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    queued.expect("the request ends when the save fails");
    let page = a.node().personal_messages(Some(b.id), 0).unwrap();
    let copies = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["text"] == "kept although the mark is not")
        .count();
    assert_eq!(copies, 1, "{page}");
    a.stop().await;
}
