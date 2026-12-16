//! Two deterministic discovery nodes, A and B, joined by link 1: they exchange hellos, find routes
//! to each other and pass one envelope. The network-frame fuzzer feeds its input to the warmed
//! node A; the seed generator records every frame that reached A, so seeds match the replay.

use pathweft_core::Identity;
use pathweft_core::Payload;
use pathweft_core::discovery::{
    CounterState, Discovery, Frame, Input, LinkId, LinkKind, Output, Random,
};

/// Deterministic randomness, so any crash reproduces.
pub struct Counter(pub u8);
impl Random for Counter {
    fn fill(&mut self, buf: &mut [u8]) {
        for byte in buf {
            self.0 = self.0.wrapping_mul(31).wrapping_add(7);
            *byte = self.0;
        }
    }
}

pub const LINK: LinkId = LinkId(1);

pub fn identities() -> (Identity, Identity) {
    (
        Identity::from_seed([1; 32]).unwrap(),
        Identity::from_seed([2; 32]).unwrap(),
    )
}

pub fn node(me: &Identity, peer: &Identity, seed: u8, relay: bool) -> Discovery {
    Discovery::new(
        me,
        [peer.public_key()],
        relay,
        true,
        CounterState::default(),
        Box::new(Counter(seed)),
    )
    .unwrap()
}

/// Delivers `Send` frames between A and B until neither sends more (at most 32 rounds). Frames
/// that reach A are appended to `to_a`.
fn pump(
    a: &mut Discovery,
    b: &mut Discovery,
    now: u64,
    mut from_a: Vec<Output>,
    mut from_b: Vec<Output>,
    to_a: &mut Vec<Frame>,
) {
    for _ in 0..32 {
        let frames = |outputs: &[Output]| -> Vec<Frame> {
            outputs
                .iter()
                .filter_map(|output| match output {
                    Output::Send { frame, .. } => Some(frame.clone()),
                    _ => None,
                })
                .collect()
        };
        let (for_b, for_a) = (frames(&from_a), frames(&from_b));
        if for_a.is_empty() && for_b.is_empty() {
            return;
        }
        from_a = Vec::new();
        from_b = Vec::new();
        for frame in for_a {
            to_a.push(frame.clone());
            from_a.extend(a.handle(
                now,
                Input::Frame {
                    link: Some(LINK),
                    frame,
                },
            ));
        }
        for frame in for_b {
            from_b.extend(b.handle(
                now,
                Input::Frame {
                    link: Some(LINK),
                    frame,
                },
            ));
        }
    }
}

/// Runs both nodes' timers at `now` (a route target answers after a short wait) and delivers what
/// they send.
fn tick(a: &mut Discovery, b: &mut Discovery, now: u64, to_a: &mut Vec<Frame>) {
    let (oa, ob) = (a.handle(now, Input::Tick), b.handle(now, Input::Tick));
    pump(a, b, now, oa, ob, to_a);
}

/// Node A after the conversation, and every frame that reached it.
pub fn warmed(relay: bool) -> (Discovery, Vec<Frame>) {
    let (alice, bob) = identities();
    let mut a = node(&alice, &bob, 1, relay);
    let mut b = node(&bob, &alice, 2, true);
    let mut to_a = Vec::new();
    let up = Input::LinkUp {
        link: LINK,
        kind: LinkKind::Lan,
    };
    let (oa, ob) = (a.handle(0, up.clone()), b.handle(0, up));
    pump(&mut a, &mut b, 0, oa, ob, &mut to_a);
    // B looks for A; A answers after its short wait.
    let ob = b.handle(
        1_000,
        Input::Want {
            destination: alice.id(),
        },
    );
    pump(&mut a, &mut b, 1_000, Vec::new(), ob, &mut to_a);
    tick(&mut a, &mut b, 2_000, &mut to_a);
    // B sends A an envelope along the path.
    let envelope = bob
        .seal(
            alice.public_key(),
            Payload::Text {
                text: "hello".into(),
            },
        )
        .unwrap();
    let ob = b.handle(
        3_000,
        Input::SendEnvelope {
            destination: alice.id(),
            envelope,
        },
    );
    pump(&mut a, &mut b, 3_000, Vec::new(), ob, &mut to_a);
    // A looks for B; B answers.
    let oa = a.handle(
        4_000,
        Input::Want {
            destination: bob.id(),
        },
    );
    pump(&mut a, &mut b, 4_000, oa, Vec::new(), &mut to_a);
    tick(&mut a, &mut b, 5_000, &mut to_a);
    (a, to_a)
}
