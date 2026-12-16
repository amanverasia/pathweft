//! Writes one valid example of each input format into `fuzz/corpus/<target>/`, so the fuzzer
//! starts from real messages instead of having to discover the formats. Usage, from `fuzz/`:
//! `RUSTFLAGS="--cfg fuzzing" cargo run --manifest-path seeds/Cargo.toml -- corpus`. The flag
//! compiles the node's test-only seed builder (`pathweft_node::fuzz_api`).

#[cfg(not(fuzzing))]
compile_error!("build the seeds with RUSTFLAGS=\"--cfg fuzzing\"");

#[path = "../../fuzz_targets/common/discovery_pair.rs"]
mod discovery_pair;

use pathweft_core::link::{InitiatorHandshake, LinkAuthConfig, ResponderHandshake};
use pathweft_core::ratchet::{accept_first_flight_for, start_session};
use pathweft_core::{
    ContactCard, FeedCard, FeedPost, FeedPostKind, FeedPublicKey, Identity, Inner, InviteCard,
    Payload, SigningKey,
};
use std::{fs, path::Path};

fn save(root: &Path, target: &str, name: &str, bytes: &[u8]) {
    let dir = root.join(target);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(name), bytes).unwrap();
}

fn main() {
    let root = std::env::args().nth(1).expect("usage: seeds <corpus-dir>");
    let root = Path::new(&root);
    let alice = Identity::from_seed([1; 32]).unwrap();
    let bob = Identity::from_seed([2; 32]).unwrap();

    // Envelopes and discovery frames.
    let envelope = alice
        .seal(
            bob.public_key(),
            Payload::Text {
                text: "hello".into(),
            },
        )
        .unwrap();
    save(
        root,
        "network_frame",
        "envelope",
        &serde_json::to_vec(&envelope).unwrap(),
    );
    // Every frame that reached node A in the fuzzer's own warm-up conversation.
    let (_, frames) = discovery_pair::warmed(true);
    for (index, frame) in frames.iter().enumerate() {
        save(
            root,
            "network_frame",
            &format!("frame-{index}"),
            &serde_json::to_vec(frame).unwrap(),
        );
    }

    // Payloads, a ratchet message, its header and inner message.
    let session = start_session(&alice, bob.public_key(), None, [0x21; 32], [0x22; 32]).unwrap();
    let inner = Inner::from_payload(envelope.id, &Payload::Text { text: "hi".into() }).unwrap();
    let inner_bytes = inner.to_bytes().unwrap();
    let (session, header, ciphertext) = session.encrypt(&inner_bytes).unwrap();
    save(
        root,
        "payload",
        "text",
        &serde_json::to_vec(&Payload::Text {
            text: "hello".into(),
        })
        .unwrap(),
    );
    save(
        root,
        "payload",
        "secure",
        &serde_json::to_vec(&Payload::secure(&header, &ciphertext)).unwrap(),
    );
    save(root, "payload", "header", &header.to_bytes());
    save(root, "payload", "inner", &inner_bytes);
    let (bob_session, _) = accept_first_flight_for(
        &bob,
        alice.public_key(),
        None,
        &header,
        &ciphertext,
        [0x23; 32],
    )
    .unwrap();
    let _ = bob_session;
    let (_, header2, ciphertext2) = session.encrypt(b"second").unwrap();
    let mut message = vec![header2.to_bytes().len() as u8];
    message.extend(header2.to_bytes());
    message.extend(ciphertext2);
    save(root, "ratchet_decrypt", "message", &message);

    // Protected Links handshake messages and a data record.
    let relay = Identity::from_seed([3; 32]).unwrap();
    let (initiator, msg1) =
        InitiatorHandshake::start(LinkAuthConfig::anonymous(None), [5; 32]).unwrap();
    let (responder, msg2) =
        ResponderHandshake::accept(LinkAuthConfig::public_relay(&relay, None), &msg1, [6; 32])
            .unwrap();
    let (mut initiator, msg3, _) = initiator.finish(&msg2).unwrap();
    let _ = responder.finish(&msg3).unwrap();
    let mut handshake = msg1.to_vec();
    handshake.extend(msg3);
    save(root, "link", "msg1-msg3", &handshake);
    save(root, "link", "msg2", &msg2);
    for (index, record) in initiator
        .seal_data(b"frame")
        .unwrap()
        .into_iter()
        .enumerate()
    {
        save(root, "link", &format!("record-{index}"), &record);
    }

    // Cards and a signed feed post.
    let invite = InviteCard::new(
        relay.public_key(),
        zeroize::Zeroizing::new([0x42; 16]),
        Some("192.0.2.10:7000".parse().unwrap()),
    )
    .unwrap();
    save(
        root,
        "text_formats",
        "invite",
        invite.to_string().as_bytes(),
    );
    let contact = ContactCard::new(alice.public_key(), Some("alice".into())).unwrap();
    save(
        root,
        "text_formats",
        "contact",
        contact.to_string().as_bytes(),
    );
    let signer = SigningKey::from_seed([9; 32]).unwrap();
    let feed = FeedCard::new(
        FeedPublicKey::from_bytes(signer.public_bytes()),
        Some("news".into()),
    )
    .unwrap();
    save(root, "text_formats", "feed", feed.to_string().as_bytes());
    let post = FeedPost::sign(
        &signer,
        1,
        FeedPostKind::Post,
        0,
        1_800_000_000_000,
        1_800_086_400_000,
        "hello",
    )
    .unwrap();
    save(root, "text_formats", "post", &post.bytes);
    // The node's own protocols.
    for (target, name, bytes) in pathweft_node::fuzz_api::seeds() {
        save(root, target, &name, &bytes);
    }
    println!("seeds written under {}", root.display());
}
