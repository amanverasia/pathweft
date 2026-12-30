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
        let text = text.to_owned();
        let payload = Payload::Text { reply: None, text };
        let packet = self.friend.seal(self.owner.public_key(), payload).unwrap();
        let mut inbox = node.state.inbox.lock().unwrap();
        let saved = inbox.accept(&self.owner, self.friend.public_key(), &packet, 1);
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
