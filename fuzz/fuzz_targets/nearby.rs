//! Nearby public channel wire messages, name/text validation, and `PWN1` spreading frames.
//!
//! Two halves: the input as raw bytes against the decoders, and the input as a script that makes
//! correctly signed messages and talks to the state machine, so that accepted items are reached.
#![no_main]

use libfuzzer_sys::fuzz_target;
use pathweft_core::Identity;
use pathweft_core::discovery::{Code, LinkId, Random};
use pathweft_core::nearby::{
    KIND_TEXT, MSG_SIGN_DOMAIN, NearbyMessage, VERSION, message_id_from_wire, validate_name,
    validate_text,
};
use pathweft_core::spread::{
    CLASS_CHANNEL, Clock, HaveEntry, Input, LinkMedium, MAX_HELD_MESSAGES, NeighbourKey, Output,
    Spread, SpreadFrame,
};

struct Counter(u8);
impl Random for Counter {
    fn fill(&mut self, buf: &mut [u8]) {
        for byte in buf {
            self.0 = self.0.wrapping_mul(31).wrapping_add(7);
            *byte = self.0;
        }
    }
}

/// Reads the input as a script; zeroes once it is used up.
struct Script<'a>(&'a [u8]);
impl<'a> Script<'a> {
    fn byte(&mut self) -> u8 {
        let Some((&first, rest)) = self.0.split_first() else {
            return 0;
        };
        self.0 = rest;
        first
    }

    fn take(&mut self, n: usize) -> &'a [u8] {
        let (head, rest) = self.0.split_at(n.min(self.0.len()));
        self.0 = rest;
        head
    }
}

const WALL: u32 = 1_766_600_000;

/// A message signed properly. Most have valid fields; `flags` lets each one be anything.
fn signed_message(script: &mut Script, now_secs: u32) -> Option<Vec<u8>> {
    let identity = Identity::from_seed([1 + script.byte() % 4; 32]).ok()?;
    let flags = script.byte();
    let odd = |bit: u8| flags & (1 << bit) != 0 && flags & 0x80 != 0;
    let skew = i32::from(i16::from_be_bytes([script.byte(), script.byte()]));
    let skew = if odd(0) { skew } else { skew % 300 };
    let mut field = |raw: bool, len: usize| {
        let bytes = script.take(len);
        if raw {
            bytes.to_vec()
        } else {
            let mut letters: Vec<u8> = bytes.iter().map(|b| b'a' + b % 26).collect();
            letters.resize(len, b'x');
            letters
        }
    };
    let name = field(odd(1), 2 + usize::from(flags % 16));
    let text = field(
        odd(2),
        1 + usize::from(flags % 32) * if odd(3) { 20 } else { 1 },
    );
    let mut wire = vec![
        if odd(4) { flags % 3 } else { VERSION },
        if odd(5) { flags % 3 } else { KIND_TEXT },
    ];
    wire.extend_from_slice(&identity.public_key().to_bytes());
    wire.extend_from_slice(&now_secs.wrapping_add_signed(skew).to_be_bytes());
    wire.push(name.len() as u8);
    wire.extend_from_slice(&name);
    wire.extend_from_slice(&(text.len() as u16).to_be_bytes());
    wire.extend_from_slice(&text);
    let signature = identity.sign(MSG_SIGN_DOMAIN, &wire).ok()?;
    wire.extend_from_slice(&signature);
    Some(wire)
}

struct World {
    spread: Spread,
    now_ms: u64,
    has_clock: bool,
    /// Sends not yet reported as written, by link.
    unwritten: Vec<(LinkId, u64)>,
}

impl World {
    fn clock(&self) -> Clock {
        Clock {
            mono_ms: self.now_ms,
            wall_secs: self.has_clock.then(|| u64::from(WALL) + self.now_ms / 1000),
        }
    }

    fn input(&mut self, input: Input) {
        let tick = matches!(input, Input::Tick);
        for out in self.spread.handle(self.clock(), input) {
            match out {
                Output::Send {
                    link,
                    number,
                    frame,
                } => {
                    if self.unwritten.len() < 64 {
                        self.unwritten.push((link, number));
                    }
                    let bytes = frame.encode().expect("own frames encode");
                    assert_eq!(SpreadFrame::decode(&bytes), Ok(frame));
                }
                Output::Delivered { message, .. } => {
                    let again = NearbyMessage::decode_verified(message.wire_bytes());
                    assert_eq!(again, Ok(message));
                }
                _ => {}
            }
        }
        assert!(self.spread.held_count() <= MAX_HELD_MESSAGES);
        if tick {
            assert!(self.spread.next_timer_ms().is_none_or(|t| t > self.now_ms));
        }
    }

    fn up(&mut self, link: u32) {
        self.input(Input::NeighbourUp {
            link: LinkId(link),
            neighbour: NeighbourKey([link as u8 % 3; 16]),
            medium: if link % 2 == 0 {
                LinkMedium::Ble
            } else {
                LinkMedium::Wifi
            },
            own_code: Code([link as u8; 16]),
            peer_code: peer_code(link),
        });
    }

    fn frame(&mut self, link: u32, frame: SpreadFrame) {
        let link = Some(LinkId(link));
        self.input(Input::Frame { link, frame });
    }
}

fn peer_code(link: u32) -> Code {
    Code([100 + link as u8; 16])
}

fn conversation(data: &[u8]) {
    let mut script = Script(data);
    let mut world = World {
        spread: Spread::new(Box::new(Counter(script.byte()))),
        now_ms: 1_000,
        has_clock: script.byte() % 4 != 0,
        unwritten: Vec::new(),
    };
    let mut messages: Vec<Vec<u8>> = Vec::new();
    for link in 0..3 {
        world.up(link);
    }
    for _ in 0..256 {
        if script.0.is_empty() {
            break;
        }
        let op = script.byte() % 12;
        let link = u32::from(script.byte() % 4);
        let sender = peer_code(link);
        let class = CLASS_CHANNEL;
        match op {
            0 => world.up(link),
            1 => world.input(Input::NeighbourDown { link: LinkId(link) }),
            2 => {
                let now_secs = WALL + (world.now_ms / 1000) as u32;
                if messages.len() < 64
                    && let Some(wire) = signed_message(&mut script, now_secs)
                {
                    messages.push(wire);
                }
            }
            // Offer a message, hand it over, ask for it, or say it is gone.
            3..=6 => {
                if messages.is_empty() {
                    continue;
                }
                let bytes = messages[usize::from(script.byte()) % messages.len()].clone();
                let Some(id) = message_id_from_wire(&bytes) else {
                    continue;
                };
                // Usually a plausible offer; now and then false numbers.
                let (hops, age) = (script.byte(), script.byte());
                let hops_left = if hops < 200 { 1 + hops % 8 } else { hops % 10 };
                let age_secs = if age < 200 {
                    u16::from(age % 60)
                } else {
                    u16::from(age - 200) * 500
                };
                let author_tag = NearbyMessage::decode_verified(&bytes)
                    .map(|m| m.author_tag())
                    .unwrap_or(pathweft_core::nearby::AuthorTag([0; 4]));
                let have = SpreadFrame::Have {
                    sender,
                    class,
                    entries: vec![HaveEntry {
                        id,
                        author_tag,
                        hops_left,
                        age_secs,
                    }],
                };
                let item = SpreadFrame::Item {
                    sender,
                    class,
                    hops_left,
                    age_secs,
                    bytes,
                };
                let ids = vec![id];
                match op {
                    3 => world.frame(link, have),
                    4 => {
                        world.frame(link, have);
                        world.frame(link, item);
                    }
                    5 => world.frame(link, SpreadFrame::Want { sender, class, ids }),
                    _ => world.frame(link, SpreadFrame::Gone { sender, ids }),
                }
            }
            // Report a send: mostly the oldest of the link, sometimes a later one, so that
            // reports go missing; some are never reported at all.
            7 => {
                let skip = usize::from(script.byte() % 4) / 3;
                let link = LinkId(link);
                let mut of_link = world.unwritten.iter().enumerate();
                if let Some(at) = of_link
                    .by_ref()
                    .filter(|(_, (l, _))| *l == link)
                    .nth(skip)
                    .map(|(at, _)| at)
                {
                    let (_, number) = world.unwritten.remove(at);
                    world.input(Input::Written { link, number });
                }
            }
            8 => world.input(Input::PrivateActivity { link: LinkId(link) }),
            9 => {
                if let Some(bytes) = messages.last()
                    && let Ok(message) = NearbyMessage::decode_verified(bytes)
                {
                    world.input(Input::LocalMessage { message });
                }
            }
            10 => {
                let seen = world.spread.export_seen();
                let exported = world.spread.export(world.now_ms);
                let rng = Box::new(Counter(link as u8));
                world.spread = Spread::restore(exported, 1, world.clock(), rng);
                world.spread.restore_seen(&seen);
            }
            _ => {
                let step = u64::from(script.byte());
                world.now_ms += step * step * u64::from(script.byte() % 8 + 1);
                world.input(Input::Tick);
            }
        }
    }
}

fuzz_target!(|data: &[u8]| {
    if let Ok(msg) = NearbyMessage::decode_verified(data) {
        assert_eq!(msg.wire_bytes(), data);
        assert_eq!(message_id_from_wire(data), Some(msg.id()));
        assert!(validate_name(msg.name()).is_ok());
        assert!(validate_text(msg.text()).is_ok());
    }
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = validate_name(text);
        let _ = validate_text(text);
    }
    if let Ok(frame) = SpreadFrame::decode(data) {
        let reencoded = frame.encode().expect("decoded frame must re-encode");
        assert_eq!(reencoded, data);
    }
    conversation(data);
});
