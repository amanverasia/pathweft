//! Entry points for the fuzz crate (`fuzz/`), compiled only under `cfg(fuzzing)`, which cargo-fuzz
//! sets: production builds never contain this module. Each one runs the node's real handlers on
//! the bytes a remote party controls. Where a protocol authenticates the sender first, the input is
//! what an attacker can send after authenticating with a key of its own.

use crate::feednet::{FeedRuntime, FeedsConfig};
use crate::mailbox::{self, MailboxConfig, MailboxRelay, store::Store};
use crate::{feeds, storage};
use pathweft_core::{FeedCard, FeedPost, FeedPostKind, FeedPublicKey, Identity, SigningKey};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};
use uuid::Uuid;

/// The mailbox label every session uses; it is registered to `pickup()`.
const LABEL: Uuid = Uuid::from_u128(1);

fn relay() -> &'static Identity {
    static KEY: OnceLock<Identity> = OnceLock::new();
    KEY.get_or_init(|| Identity::from_seed([3; 32]).unwrap())
}

/// The mailbox owner's pickup key, registered on `LABEL`.
fn pickup() -> &'static Identity {
    static KEY: OnceLock<Identity> = OnceLock::new();
    KEY.get_or_init(|| Identity::from_seed([4; 32]).unwrap())
}

/// Another client, with no account yet.
fn stranger() -> &'static Identity {
    static KEY: OnceLock<Identity> = OnceLock::new();
    KEY.get_or_init(|| Identity::from_seed([5; 32]).unwrap())
}

fn feed_signer() -> &'static SigningKey {
    static KEY: OnceLock<SigningKey> = OnceLock::new();
    KEY.get_or_init(|| SigningKey::from_seed([9; 32]).unwrap())
}

/// A fresh private folder, in memory where the system has one (each store write syncs).
fn scratch(tag: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let base = if std::path::Path::new("/dev/shm").is_dir() {
        PathBuf::from("/dev/shm")
    } else {
        std::env::temp_dir()
    };
    let dir = base.join(format!(
        "pw-fuzz-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    storage::private_directory(&dir).unwrap();
    dir
}

/// A mailbox relay session. Each line of `data` is one message, tried both as an account request
/// from a client with no account (`PMA1`: redeem, add, remove and list labels; `@INVITE@` stands
/// for the relay's real invite secret) and as an exchange message from the label's owner
/// (deposit, pickup, save). A fresh relay store each time: one label registered, one invite.
pub fn mailbox_session(data: &[u8]) {
    let dir = scratch("mailbox");
    let run = || {
        let mut store = Store::open(
            &dir.join("relay.sock"),
            relay().id(),
            MailboxConfig {
                max_wait_ms: 86_400_000,
                trusted_wall_clock: true,
                idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
            },
        )
        .unwrap();
        store.register(LABEL, pickup().public_key()).unwrap();
        let (_, secret) = store
            .create_invite(Some(4), None, true, None, None)
            .unwrap();
        let invite = hex::encode(*secret);
        let store = Mutex::new(store);
        for line in data.split(|byte| *byte == b'\n').take(32) {
            mailbox::account::fuzz_line(&store, stranger().public_key(), &invite, line);
            mailbox::protocol::fuzz_line(&store, LABEL, pickup().public_key(), line);
        }
        let mut store = store.into_inner().unwrap();
        let _ = store.reap();
        let _ = store.summary();
    };
    run();
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a mailbox owner opens after picking up a copy: anyone can seal anything to the owner's
/// mailbox key, so these bytes are the depositor's choice.
pub fn mailbox_copy(data: &[u8]) {
    mailbox::fuzz_copy(pickup(), LABEL, data);
}

/// A datagram on a discovered mailbox circuit, as `Network::incoming` receives it.
pub fn routed_datagram(data: &[u8]) {
    let (network, _starts) = mailbox::routed::Network::new();
    let peer = stranger().id();
    let hops = data.first().copied().unwrap_or(1);
    for allow_open in [true, false] {
        network.incoming(peer, data.to_vec(), hops, allow_open);
    }
}

/// One feed request body from a neighbour (`PWF1`: push a post, list a feed, get posts) to a node
/// that follows one feed and answers neighbours truthfully. The node lives for the whole run.
pub fn feed_request(data: &[u8]) {
    struct Node {
        runtime: Arc<FeedRuntime>,
        _tokio: tokio::runtime::Runtime,
    }
    static NODE: OnceLock<Node> = OnceLock::new();
    let node = NODE.get_or_init(|| {
        let tokio = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _entered = tokio.enter();
        let runtime = FeedRuntime::open(
            &FeedsConfig {
                dir: scratch("feeds"),
                neighbours: Vec::new(),
                trusted_wall_clock: true,
                sync_from: Vec::new(),
                sync_interval_secs: 300,
                serve_neighbours: true,
            },
            "fuzz",
            Arc::new(|_| {}),
        )
        .unwrap();
        runtime.follow(&feed_card()).unwrap();
        Node {
            runtime,
            _tokio: tokio,
        }
    });
    let _entered = node._tokio.enter();
    let _ = node.runtime.fuzz_answer(data);
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = feeds::decode_post_hex(text);
    }
}

fn feed_key() -> FeedPublicKey {
    FeedPublicKey::from_bytes(feed_signer().public_bytes())
}

fn feed_card() -> String {
    FeedCard::new(feed_key(), Some("fuzz".into()))
        .unwrap()
        .to_string()
}

/// Valid example inputs for each entry point, as (target, name, bytes): written by `fuzz/seeds`.
pub fn seeds() -> Vec<(&'static str, String, Vec<u8>)> {
    let mut out = Vec::new();
    let sender = stranger();
    let relay_target = MailboxRelay {
        address: Some("192.0.2.10:7000".parse().unwrap()),
        public_key: relay().public_key(),
    };
    let mut session = mailbox::account::fuzz_seed_lines(Uuid::from_u128(2));
    session.extend(mailbox::protocol::fuzz_seed_lines(
        sender,
        pickup().public_key(),
        relay_target,
        LABEL,
    ));
    for (index, line) in session.iter().enumerate() {
        out.push((
            "mailbox_session",
            format!("line-{index}"),
            line.clone().into_bytes(),
        ));
    }
    out.push((
        "mailbox_session",
        "all".into(),
        session.join("\n").into_bytes(),
    ));
    out.push((
        "mailbox_copy",
        "copy".into(),
        mailbox::fuzz_copy_seed(sender, pickup().public_key(), LABEL),
    ));
    let mut datagram = vec![1_u8];
    datagram.extend(Uuid::from_u128(5).as_bytes());
    datagram.extend(b"{\"hello\":1}");
    out.push(("routed_datagram", "open".into(), datagram));
    let now = feeds::wall_clock_ms().unwrap();
    let post = FeedPost::sign(
        feed_signer(),
        1,
        FeedPostKind::Post,
        0,
        now.saturating_sub(3_600_000),
        now + 86_400_000,
        "hello",
    )
    .unwrap();
    let key = feed_key().to_string();
    for (name, body) in [
        (
            "post",
            serde_json::json!({"kind":"post","hops_left":3,"age_ms":0,"post":feeds::encode_hex(&post.bytes)}),
        ),
        ("list", serde_json::json!({"kind":"list","feed":key})),
        (
            "get",
            serde_json::json!({"kind":"get","feed":key,"numbers":[1]}),
        ),
    ] {
        out.push(("feed_request", name.into(), body.to_string().into_bytes()));
    }
    out
}
