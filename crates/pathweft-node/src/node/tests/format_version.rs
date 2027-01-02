//! E-132: one format version inside authenticated content; a mismatch is dropped and noted.
use super::*;
use crate::node::tests::group_messages;

fn counter(peer: &Peer, name: &str) -> u64 {
    peer.node().status()[name].as_u64().unwrap_or(0)
}

fn session_file(peer: &Peer, contact: NodeId) -> std::path::PathBuf {
    peer.dir
        .0
        .join("control.sock.sessions")
        .join(format!("{contact}.json"))
}

async fn stable_session(peer: &Peer, contact: NodeId) -> Vec<u8> {
    let path = session_file(peer, contact);
    timeout(Duration::from_secs(10), async {
        loop {
            let before = std::fs::read(&path).unwrap();
            sleep(Duration::from_millis(100)).await;
            if std::fs::read(&path).unwrap() == before {
                return before;
            }
        }
    })
    .await
    .expect("session file settles")
}

async fn send_text(peer: &Peer, to: NodeId, text: &str) {
    let response = peer
        .node()
        .request(Request::Queue {
            channel: None,
            to,
            message: text.to_owned(),
            ttl_ms: 600_000,
            reply: None,
        })
        .await;
    assert!(response.ok, "{:?}", response.error);
}

async fn wait_text(peer: &Peer, contact: NodeId, text: &str) {
    timeout(Duration::from_secs(20), async {
        loop {
            let page = peer.node().personal_messages(Some(contact), 0).unwrap();
            if page["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["text"] == text)
            {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{text:?} never arrived"));
}

async fn format_note(peer: &Peer, contact: NodeId) -> Option<String> {
    let page = peer.node().personal_messages(Some(contact), 0).unwrap();
    let page_note = page
        .get("format")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let view = peer
        .node()
        .request(Request::Network {
            after: None,
            contact: Some(contact),
            watching: false,
            start: 0,
        })
        .await
        .result
        .unwrap();
    let row_note = view["people"][0]
        .get("format")
        .and_then(Value::as_str)
        .map(str::to_owned);
    assert_eq!(page_note, row_note, "page and network row agree");
    page_note
}

/// Seal an Inner as the ratchet plaintext with a chosen format version.
async fn seal_with_version(from: &Peer, to: &Peer, inner: &Inner, version: u8) -> Envelope {
    let mut value = serde_json::to_value(inner).unwrap();
    value
        .as_object_mut()
        .unwrap()
        .insert("version".into(), json!(version));
    let plaintext = serde_json::to_vec(&value).unwrap();
    let sessions = from.node().state.sessions.as_ref().unwrap();
    let guard = sessions.lock(to.id).await.unwrap();
    let sealed = sessions.encrypt_locked(&guard, &plaintext).unwrap();
    from.node()
        .state
        .identity
        .seal(to.key, Payload::secure(&sealed.header, &sealed.ciphertext))
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn older_and_newer_content_is_dropped_noted_and_equal_clears() {
    let (mut a, mut b) = group_messages::fresh_secure_pair("A", "B").await;
    send_text(&a, b.id, "start").await;
    wait_text(&b, a.id, "start").await;
    assert_eq!(format_note(&b, a.id).await, None);

    for (version, name) in [
        (pathweft_core::FORMAT - 1, "older"),
        (pathweft_core::FORMAT + 1, "newer"),
    ] {
        let text = format!("dropped {name}");
        let inner = Inner::Text {
            sent_at_ms: 0,
            id: Uuid::new_v4(),
            text: text.clone(),
            reply: None,
        };
        let packet = seal_with_version(&a, &b, &inner, version).await;
        let before_session = stable_session(&b, a.id).await;
        let before = (
            counter(&b, "resets_sent"),
            counter(&b, "secure_receipts_sent"),
            counter(&b, "undecryptable"),
        );
        b.node().state.received(packet).await.unwrap();
        assert_eq!(
            std::fs::read(session_file(&b, a.id)).unwrap(),
            before_session,
            "{name}: session changed"
        );
        assert_eq!(
            (
                counter(&b, "resets_sent"),
                counter(&b, "secure_receipts_sent"),
                counter(&b, "undecryptable"),
            ),
            before,
            "{name}: receipt, reset or error counted"
        );
        let page = b.node().personal_messages(Some(a.id), 0).unwrap();
        assert!(
            page["messages"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["text"] != text),
            "{name}: text stored"
        );
        assert_eq!(format_note(&b, a.id).await.as_deref(), Some(name));
    }

    // An equal version is handled normally and clears the note.
    let equal = Inner::Text {
        sent_at_ms: 0,
        id: Uuid::new_v4(),
        text: "equal version".into(),
        reply: None,
    };
    let packet = seal_with_version(&a, &b, &equal, pathweft_core::FORMAT).await;
    b.node().state.received(packet).await.unwrap();
    wait_text(&b, a.id, "equal version").await;
    assert_eq!(format_note(&b, a.id).await, None);

    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forged_or_undecryptable_content_leaves_no_note() {
    let (mut a, mut b) = group_messages::fresh_secure_pair("A", "B").await;
    send_text(&a, b.id, "start").await;
    wait_text(&b, a.id, "start").await;
    assert_eq!(format_note(&b, a.id).await, None);

    let inner = Inner::Text {
        sent_at_ms: 0,
        id: Uuid::new_v4(),
        text: "corrupt me".into(),
        reply: None,
    };
    let envelope = seal_with_version(&a, &b, &inner, pathweft_core::FORMAT + 1).await;
    let Payload::Secure { header, ciphertext } =
        a.node().state.identity.open_sent(b.key, &envelope).unwrap()
    else {
        panic!("expected a secure payload");
    };
    let mut bytes = ciphertext.into_bytes();
    // The first letter, not the last: the last one of unpadded base64 may hold unused bits, and
    // then the changed text is refused as badly written before it gets anywhere.
    bytes[0] = if bytes[0] == b'A' { b'B' } else { b'A' };
    let corrupted = a
        .node()
        .state
        .identity
        .seal_with_id(
            b.key,
            Payload::Secure {
                header,
                ciphertext: String::from_utf8(bytes).unwrap(),
            },
            envelope.id,
        )
        .unwrap();
    let _ = b.node().state.received(corrupted).await;
    assert_eq!(format_note(&b, a.id).await, None);

    // A valid ratchet message whose JSON is malformed leaves no note either.
    let sessions = a.node().state.sessions.as_ref().unwrap();
    let guard = sessions.lock(b.id).await.unwrap();
    let sealed = sessions.encrypt_locked(&guard, b"not json").unwrap();
    let packet = a
        .node()
        .state
        .identity
        .seal(b.key, Payload::secure(&sealed.header, &sealed.ciphertext))
        .unwrap();
    let _ = b.node().state.received(packet).await;
    assert_eq!(format_note(&b, a.id).await, None);

    a.stop().await;
    b.stop().await;
}
