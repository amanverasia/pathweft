//! Text people paste or scan, and feed posts fetched from the network: invite, contact and feed
//! cards, and a signed feed post.
#![no_main]

use libfuzzer_sys::fuzz_target;
use pathweft_core::{ContactCard, FeedCard, FeedPost, InviteCard};

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        if let Ok(card) = InviteCard::parse(text) {
            assert_eq!(
                InviteCard::parse(&card.to_string()).unwrap().to_string(),
                card.to_string()
            );
        }
        if let Ok(card) = ContactCard::parse(text) {
            assert_eq!(
                card.to_string(),
                ContactCard::parse(&card.to_string()).unwrap().to_string()
            );
        }
        if let Ok(card) = FeedCard::parse(text) {
            assert_eq!(
                card.to_string(),
                FeedCard::parse(&card.to_string()).unwrap().to_string()
            );
        }
    }
    if let Ok(post) = FeedPost::decode_verified(data) {
        assert_eq!(post.bytes, data);
    }
});
