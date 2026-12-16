//! Wire format for feed exchanges. One request and one response per TCP
//! connection. The request frame is the ASCII prefix `PWF1` followed by JSON.
//! The response is one JSON frame. See `docs/feeds-spec.md`, "Wire protocol".

use crate::feeds::decode_post_hex;
use anyhow::{Result, bail, ensure};
use pathweft_core::{FeedPublicKey, IngestOutcome, feed::MAX_FEED_POST_BYTES};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub(crate) const PREFIX: &[u8] = b"PWF1";
pub(crate) const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(8);
/// Largest hex post accepted on the wire.
pub(crate) const MAX_HEX_POST: usize = 2 * MAX_FEED_POST_BYTES;
/// Most numbers a `get` may ask for.
pub(crate) const MAX_GET_NUMBERS: usize = pathweft_core::feed::MAX_GET_NUMBERS;
/// Most numbers a `list` reply may carry: posts, corrections and markers per feed.
pub(crate) const MAX_LIST_NUMBERS: usize = 192;

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Request {
    Post {
        hops_left: u8,
        age_ms: u64,
        post: String,
    },
    List {
        feed: String,
    },
    Get {
        feed: String,
        numbers: Vec<u64>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Stored,
    Corrected,
    Retracted,
    Duplicate,
    Conflict,
    Expired,
    Ignored,
    /// The uniform reply to a push when `serve_neighbours` is off. Says nothing about the outcome.
    Received,
}

impl From<IngestOutcome> for Outcome {
    fn from(outcome: IngestOutcome) -> Self {
        match outcome {
            IngestOutcome::Stored => Self::Stored,
            IngestOutcome::Corrected => Self::Corrected,
            IngestOutcome::Retracted => Self::Retracted,
            IngestOutcome::Duplicate => Self::Duplicate,
            IngestOutcome::Conflict => Self::Conflict,
            IngestOutcome::Expired => Self::Expired,
            IngestOutcome::Ignored(_) => Self::Ignored,
        }
    }
}

impl Outcome {
    /// Whether this outcome is a first acceptance, which is what triggers forwarding.
    pub(crate) fn is_first_acceptance(self) -> bool {
        matches!(self, Self::Stored | Self::Corrected | Self::Retracted)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WireItem {
    pub hops_left: u8,
    pub age_ms: u64,
    pub post: String,
}

/// Every reply has `ok`. Failures carry `error`; successes carry the field
/// for their request kind. Unknown fields are rejected on both sides.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reply {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub numbers: Option<Vec<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<WireItem>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Reply {
    pub(crate) fn outcome(outcome: Outcome) -> Self {
        Self {
            ok: true,
            outcome: Some(outcome),
            ..Self::default()
        }
    }

    pub(crate) fn numbers(numbers: Vec<u64>) -> Self {
        Self {
            ok: true,
            numbers: Some(numbers),
            ..Self::default()
        }
    }

    pub(crate) fn items(items: Vec<WireItem>) -> Self {
        Self {
            ok: true,
            items: Some(items),
            ..Self::default()
        }
    }

    pub(crate) fn failure(error: impl std::fmt::Display) -> Self {
        Self {
            ok: false,
            error: Some(error.to_string()),
            ..Self::default()
        }
    }
}

/// Parse one request body (the frame bytes after the prefix). The frame length
/// is already bounded by the wire layer. The hex post length, the number counts
/// and the feed key are checked here, before any signature work.
pub(crate) fn parse_request(body: &[u8]) -> Result<Request> {
    let request: Request = serde_json::from_slice(body)
        .map_err(|error| anyhow::anyhow!("malformed feed request: {error}"))?;
    match &request {
        Request::Post {
            hops_left, post, ..
        } => {
            ensure!(*hops_left >= 1, "hops_left must be at least 1");
            ensure!(post.len() <= MAX_HEX_POST, "post is too large");
            // The shared decoder checks lowercase hex and the byte bound again.
            decode_post_hex(post)?;
        }
        Request::List { feed } => {
            parse_key(feed)?;
        }
        Request::Get { feed, numbers } => {
            parse_key(feed)?;
            ensure!(
                (1..=MAX_GET_NUMBERS).contains(&numbers.len()),
                "get asks for 1 to {MAX_GET_NUMBERS} numbers"
            );
        }
    }
    Ok(request)
}

pub(crate) fn parse_key(text: &str) -> Result<FeedPublicKey> {
    ensure!(text.len() == 64, "feed key must be 64 hex characters");
    match text.parse::<FeedPublicKey>() {
        Ok(key) => Ok(key),
        Err(error) => bail!("invalid feed key: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pathweft_core::FeedPublicKey;

    fn key_hex() -> String {
        FeedPublicKey::from_bytes([0xab; 32]).to_string()
    }

    #[test]
    fn parses_each_kind() {
        let post = format!(
            r#"{{"kind":"post","hops_left":3,"age_ms":0,"post":"{}"}}"#,
            "ab".repeat(10)
        );
        assert!(matches!(
            parse_request(post.as_bytes()),
            Ok(Request::Post { hops_left: 3, .. })
        ));
        let list = format!(r#"{{"kind":"list","feed":"{}"}}"#, key_hex());
        assert!(matches!(
            parse_request(list.as_bytes()),
            Ok(Request::List { .. })
        ));
        let get = format!(
            r#"{{"kind":"get","feed":"{}","numbers":[1,2,3,4,5]}}"#,
            key_hex()
        );
        assert!(matches!(
            parse_request(get.as_bytes()),
            Ok(Request::Get { .. })
        ));
    }

    #[test]
    fn rejects_unknown_kinds_fields_and_bad_values() {
        let key = key_hex();
        let cases = [
            r#"{"kind":"mystery"}"#.to_string(),
            format!(r#"{{"kind":"list","feed":"{key}","extra":1}}"#),
            format!(r#"{{"kind":"list","feed":"{}"}}"#, key.to_uppercase()),
            format!(r#"{{"kind":"list","feed":"{}"}}"#, &key[..62]),
            format!(r#"{{"kind":"get","feed":"{key}","numbers":[]}}"#),
            format!(r#"{{"kind":"get","feed":"{key}","numbers":[1,2,3,4,5,6]}}"#),
            r#"{"kind":"post","hops_left":0,"age_ms":0,"post":"ab"}"#.to_string(),
            r#"{"kind":"post","hops_left":1,"age_ms":0,"post":"AB"}"#.to_string(),
            r#"{"kind":"post","hops_left":1,"age_ms":0,"post":"abc"}"#.to_string(),
            r#"not json"#.to_string(),
            format!(
                r#"{{"kind":"post","hops_left":1,"age_ms":0,"post":"{}"}}"#,
                "ab".repeat(MAX_FEED_POST_BYTES + 1)
            ),
        ];
        for case in cases {
            assert!(parse_request(case.as_bytes()).is_err(), "accepted {case}");
        }
    }

    #[test]
    fn reply_round_trips_and_rejects_unknown_fields() {
        let reply = Reply::outcome(Outcome::Duplicate);
        let text = serde_json::to_string(&reply).unwrap();
        assert_eq!(text, r#"{"ok":true,"outcome":"duplicate"}"#);
        assert!(serde_json::from_str::<Reply>(r#"{"ok":true,"extra":1}"#).is_err());
        let failure = serde_json::to_string(&Reply::failure("busy")).unwrap();
        assert_eq!(failure, r#"{"ok":false,"error":"busy"}"#);
    }
}
