//! E-49: a whole personal conversation is deleted, also when the node stops in the middle of it.
//! D-54: how much may wait for one contact, and for how long.
use super::*;
use std::os::unix::fs::OpenOptionsExt;

struct Chat {
    folder: TestDirectory,
    owner: Identity,
    friend: Identity,
}

impl Chat {
    fn new() -> Self {
        let folder = TestDirectory(PathBuf::from(format!("/tmp/pw-test-{}", Uuid::new_v4())));
        storage::private_directory(&folder.0).unwrap();
        let (owner, friend) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        storage::save_identity(&folder.0.join("identity.json"), &owner).unwrap();
        storage::start_fresh_node_stores(&folder.0.join("control.sock"), owner.id()).unwrap();
        Self {
            folder,
            owner,
            friend,
        }
    }

    fn file(&self, suffix: &str) -> PathBuf {
        self.folder.0.join(format!("control.sock{suffix}"))
    }

    async fn start(&self) -> Node {
        let config = json!({"name":"phone","identity":self.folder.0.join("identity.json"),
            "control_socket":self.file(""),"listen":"127.0.0.1:0",
            "contacts":[self.friend.public_key()],"forward_secrecy":false});
        let config = serde_json::from_value(config).unwrap();
        Node::start_with_history(config, Arc::new(|_| {}))
            .await
            .unwrap()
    }

    fn receive(&self, node: &Node, text: &str) {
        self.receive_at(node, text, 0, 1);
    }

    fn receive_at(&self, node: &Node, text: &str, sent_at_ms: u64, now: u64) {
        let text = text.to_owned();
        let payload = Payload::Text {
            sent_at_ms,
            reply: None,
            text,
        };
        let packet = self.friend.seal(self.owner.public_key(), payload).unwrap();
        let mut inbox = node.state.inbox.lock().unwrap();
        let saved = inbox.accept(&self.owner, self.friend.public_key(), &packet, now);
        assert!(matches!(saved.unwrap(), Acceptance::New { .. }));
    }

    async fn write(&self, node: &Node, text: &str) {
        let queued = self.try_write(node, text).await;
        assert!(queued.ok, "{:?}", queued.error);
    }

    async fn try_write(&self, node: &Node, text: &str) -> Response {
        let week = 7 * 24 * 60 * 60 * 1000_u64;
        let queue = json!({"command":"queue","to":self.friend.id(),"message":text,"ttl_ms":week});
        node.request(serde_json::from_value(queue).unwrap()).await
    }

    fn texts(&self, node: &Node) -> HashSet<String> {
        let page = node.personal_messages(Some(self.friend.id()), 0).unwrap();
        let rows = page["messages"].as_array().unwrap().iter();
        rows.map(|row| row["text"].as_str().unwrap().to_owned())
            .collect()
    }
}

fn set<const N: usize>(texts: [&str; N]) -> HashSet<String> {
    texts.map(str::to_owned).into()
}

#[tokio::test]
async fn a_deletion_that_was_interrupted_is_finished_at_the_next_start() {
    let chat = Chat::new();
    let node = chat.start().await;
    chat.receive(&node, "from a friend");
    chat.write(&node, "from me").await;
    assert_eq!(chat.texts(&node), set(["from a friend", "from me"]));
    // The deletion stops after the outbox: the inbox cannot be saved, because the unfinished copy
    // it would write first is already there.
    let unfinished = storage::temporary_path(&chat.file(".inbox.json"), chat.owner.id());
    let mut options = std::fs::OpenOptions::new();
    let options = options.write(true).create_new(true).mode(0o600);
    options.open(unfinished).unwrap();
    let friend = chat.friend.id();
    assert!(node.forget_personal_messages(friend).is_err());
    assert!(chat.file(".chat-deletion.json").exists());
    // The node goes on, and the person writes again before it stops.
    chat.write(&node, "a new start").await;
    node.shutdown().await.unwrap();

    for _ in 0..2 {
        let node = chat.start().await;
        assert_eq!(chat.texts(&node), set(["a new start"]));
        assert!(!chat.file(".chat-deletion.json").exists());
        node.shutdown().await.unwrap();
    }
    let node = chat.start().await;
    chat.receive(&node, "hello again");
    assert_eq!(node.forget_personal_messages(friend).unwrap()["deleted"], 2);
    assert!(chat.texts(&node).is_empty());
    assert!(!chat.file(".chat-deletion.json").exists());
    node.shutdown().await.unwrap();
}

/// The owner's own search takes a whole conversation in one read (0.3.23): the screen page
/// stays at 32 rows with a next page, the big page returns everything.
#[tokio::test]
async fn a_big_personal_page_reads_the_whole_conversation() {
    let chat = Chat::new();
    let node = chat.start().await;
    for n in 0..40 {
        chat.receive(&node, &n.to_string());
    }
    let plain = node.personal_messages(Some(chat.friend.id()), 0).unwrap();
    assert_eq!(plain["messages"].as_array().unwrap().len(), 32);
    assert!(plain["next_start"].is_number());
    let big = node
        .personal_messages_page(chat.friend.id(), 0, 512)
        .unwrap();
    assert_eq!(big["messages"].as_array().unwrap().len(), 40);
    assert!(big["next_start"].is_null());
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_absent_friend_gets_sixteen_waiting_messages() {
    let chat = Chat::new();
    let node = chat.start().await;
    for n in 0..outbox::WAITING_PER_CONTACT {
        chat.write(&node, &n.to_string()).await;
    }
    let refused = chat.try_write(&node, "one too many").await.error.unwrap();
    assert!(refused.starts_with("16 messages already wait"), "{refused}");
    let free = node.state.outbox.lock().unwrap().free_slots();
    assert_eq!(free, outbox::CAPACITY - outbox::WAITING_PER_CONTACT);
    node.forget_personal_messages(chat.friend.id()).unwrap();
    chat.write(&node, "a new start").await;
    node.shutdown().await.unwrap();
}

/// E-128: the unread count must cover every retained received row of a chat, not the old 64.
#[tokio::test]
async fn incoming_ids_cover_every_retained_received_row() {
    let chat = Chat::new();
    let node = chat.start().await;
    for n in 0..300 {
        chat.receive(&node, &n.to_string());
    }
    let mut start = 0usize;
    let mut retained = 0usize;
    loop {
        let page = node
            .personal_messages(Some(chat.friend.id()), start)
            .unwrap();
        retained += page["messages"].as_array().unwrap().len();
        let Some(next) = page["next_start"].as_u64() else {
            break;
        };
        start = next as usize;
    }
    assert!(
        retained > 64 && retained <= crate::node::personal_chat::INCOMING_IDS,
        "retained {retained}, bound {}",
        crate::node::personal_chat::INCOMING_IDS
    );
    let conversations = node.personal_messages(None, 0).unwrap();
    let row = &conversations["conversations"][0];
    assert_eq!(row["incoming"].as_array().unwrap().len(), retained);
    assert_eq!(
        row["incoming"].as_array().unwrap().len(),
        row["incoming"]
            .as_array()
            .unwrap()
            .iter()
            .collect::<HashSet<_>>()
            .len()
    );
}

/// D-141: the latest personal chat page (`start == 0`) carries the chat's incoming IDs of that
/// exact snapshot so a message arriving afterwards stays unread; older pages and search pages
/// omit `incoming`.
#[tokio::test]
async fn newest_personal_page_carries_its_own_incoming_snapshot_not_later_arrivals() {
    let chat = Chat::new();
    let node = chat.start().await;
    for n in 0..100 {
        chat.receive(&node, &n.to_string());
    }
    let latest = node.personal_messages(Some(chat.friend.id()), 0).unwrap();
    let snapshot_incoming = latest["incoming"].as_array().unwrap();
    assert_eq!(snapshot_incoming.len(), 100);
    let conversations = node.personal_messages(None, 0).unwrap();
    assert_eq!(
        snapshot_incoming,
        conversations["conversations"][0]["incoming"]
            .as_array()
            .unwrap()
    );

    // An older page (`start > 0`) and a search page omit `incoming`.
    let older = node.personal_messages(Some(chat.friend.id()), 32).unwrap();
    assert!(older.get("incoming").is_none(), "{older}");
    let search = node
        .personal_messages_page(chat.friend.id(), 0, 512)
        .unwrap();
    assert!(search.get("incoming").is_none(), "{search}");

    // A message arriving after the page read is absent from the earlier page's `incoming` snapshot
    // and appears only on a fresh read of the latest page.
    chat.receive(&node, "arrived after page read");
    let fresh = node.personal_messages(Some(chat.friend.id()), 0).unwrap();
    let fresh_incoming = fresh["incoming"].as_array().unwrap();
    assert_eq!(fresh_incoming.len(), 101);
    let late = fresh["messages"].as_array().unwrap().last().unwrap()["message_id"].clone();
    assert!(!snapshot_incoming.contains(&late));
    assert!(fresh_incoming.contains(&late));
    node.shutdown().await.unwrap();
}

/// E-132: a text sent while the other phone was off arrives an hour later and reports the hour
/// it was sent; an implausible sender clock is stored but not shown.
#[tokio::test]
async fn a_text_sent_an_hour_before_it_arrives_shows_when_it_was_sent() {
    let chat = Chat::new();
    let node = chat.start().await;
    let now = crate::outbox::now_ms().unwrap();
    let sent = now - 3_600_000;
    chat.receive_at(&node, "while you were off", sent, now);
    let page = node.personal_messages(Some(chat.friend.id()), 0).unwrap();
    let row = &page["messages"][0];
    assert_eq!(row["sent_at_ms"].as_u64(), Some(sent));
    assert_eq!(row["received_at_ms"].as_u64(), Some(now));
    let conversations = node.personal_messages(None, 0).unwrap();
    assert_eq!(
        conversations["conversations"][0]["last"]["sent_at_ms"].as_u64(),
        Some(sent)
    );

    // Before 1 January 2026 and more than two minutes after arrival: hidden from the app,
    // while the stamped value itself stays stored.
    let friend = chat.friend.id();
    for bad in [storage::SENT_AT_FLOOR_MS - 1, now + 120_001] {
        let text = format!("bad clock {bad}");
        let payload = Payload::Text {
            sent_at_ms: bad,
            reply: None,
            text: text.clone(),
        };
        let packet = chat.friend.seal(chat.owner.public_key(), payload).unwrap();
        let saved = node
            .state
            .inbox
            .lock()
            .unwrap()
            .accept(&chat.owner, chat.friend.public_key(), &packet, now)
            .unwrap();
        let Acceptance::New { sent_at_ms, .. } = saved else {
            panic!("not new")
        };
        assert_eq!(sent_at_ms, bad);
    }
    let page = node.personal_messages(Some(friend), 0).unwrap();
    let rows = page["messages"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["sent_at_ms"].as_u64(), Some(sent));
    assert!(rows[1].get("sent_at_ms").is_none(), "{}", rows[1]);
    assert!(rows[2].get("sent_at_ms").is_none(), "{}", rows[2]);

    // The owner's own text keeps its signed sending time, unchanged across a restart.
    chat.write(&node, "mine").await;
    let own_row = |node: &Node| {
        let page = node.personal_messages(Some(friend), 0).unwrap();
        page["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["text"] == "mine")
            .unwrap()["sent_at_ms"]
            .as_u64()
            .unwrap()
    };
    let mine = own_row(&node);
    assert!(mine >= now && mine <= crate::outbox::now_ms().unwrap());
    node.shutdown().await.unwrap();
    let node = chat.start().await;
    assert_eq!(own_row(&node), mine);
    node.shutdown().await.unwrap();
}
