//! Ask to chat wire steps and the per-phone state machine.
//!
//! Two halves like the nearby target: the input as raw bytes against the decoders, and
//! the input as a script that makes correctly signed steps (and damaged copies) and
//! talks to two AskState machines, so that opened sealed parts are reached.
#![no_main]

use libfuzzer_sys::fuzz_target;
use pathweft_core::Identity;
use pathweft_core::discovery::Random;
use pathweft_core::nearby_ask::{
    AskAction, AskState, AskWire, DropReason, Inner, STEP_DONE, STEP_YES, WIRE_BYTES,
    ask_id_from_wire, parse_inner, verify_binding,
};
use pathweft_core::{ContactCard, PublicKey};

struct Counter(u32);
impl Random for Counter {
    fn fill(&mut self, buf: &mut [u8]) {
        for byte in buf {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *byte = (self.0 >> 24) as u8;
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

    fn take<const N: usize>(&mut self) -> [u8; N] {
        let mut out = [0_u8; N];
        let n = N.min(self.0.len());
        out[..n].copy_from_slice(&self.0[..n]);
        self.0 = &self.0[n..];
        out
    }
}

const T0: u64 = 1_766_600_000;
const UNTIL: u64 = T0 + 200_000;

fn ident(seed: [u8; 32]) -> Identity {
    Identity::from_seed(seed).expect("seed")
}

fn ids(day: &Identity) -> [(PublicKey, &Identity); 1] {
    [(day.public_key(), day)]
}

fn number(script: &mut Script) -> [u8; 16] {
    let mut number: [u8; 16] = script.take();
    if number == [0; 16] {
        number[0] = 1;
    }
    number
}

fn maybe_damage(script: &mut Script, wire: &mut [u8]) {
    if script.byte() % 3 == 0 && !wire.is_empty() {
        let at = usize::from(script.byte()) % wire.len();
        wire[at] ^= 1 << (script.byte() % 8);
    }
}

fn conversation(data: &[u8]) {
    let mut script = Script(data);
    let a_contact = ident([0xa1; 32]);
    let b_contact = ident([0xb1; 32]);
    let a_day = ident([0xa2; 32]);
    let b_day = ident([0xb2; 32]);
    let mut a_state = AskState::new(
        ident([0xa1; 32]),
        Some("Dev".to_owned()),
        Box::new(Counter(u32::from(script.byte()))),
    )
    .unwrap();
    let mut b_state = AskState::new(
        ident([0xb1; 32]),
        Some("Mica".to_owned()),
        Box::new(Counter(u32::from(script.byte()))),
    )
    .unwrap();
    a_state.note_seen_today(b_day.public_key(), UNTIL, "Juniper").unwrap();
    b_state.note_seen_today(a_day.public_key(), UNTIL, "Kite").unwrap();
    let mut wires: Vec<Vec<u8>> = Vec::new();
    let mut now = T0;
    for _ in 0..128 {
        if script.0.is_empty() {
            break;
        }
        let op = script.byte() % 10;
        match op {
            0 => {
                if let Ok(wire) = a_state.begin_ask_with_number(
                    now,
                    &a_day,
                    b_day.public_key(),
                    number(&mut script),
                ) {
                    wires.push(wire);
                }
            }
            1 => {
                if let Ok(wire) = b_state.begin_ask_with_number(
                    now,
                    &b_day,
                    a_day.public_key(),
                    number(&mut script),
                ) {
                    wires.push(wire);
                }
            }
            2..=5 => {
                if wires.is_empty() {
                    continue;
                }
                let mut wire = wires[usize::from(script.byte()) % wires.len()].clone();
                maybe_damage(&mut script, &mut wire);
                let to_b = script.byte() % 2 == 0;
                let out = if to_b {
                    b_state.receive(now, &wire, &ids(&b_day))
                } else {
                    a_state.receive(now, &wire, &ids(&a_day))
                };
                assert_eq!(out.dropped.is_some(), out.actions.is_empty());
                for action in out.actions {
                    match action {
                        AskAction::Send(next) => wires.push(next),
                        AskAction::Completed { peer_card, .. } => {
                            let _ = ContactCard::new(peer_card.key, peer_card.name.clone());
                        }
                        AskAction::IncomingRequest { .. } => {}
                    }
                }
            }
            6 => {
                if let Ok(wire) = b_state.answer_yes(now, &ids(&b_day), a_day.public_key()) {
                    wires.push(wire);
                }
                if let Ok(wire) = a_state.answer_yes(now, &ids(&a_day), b_day.public_key()) {
                    wires.push(wire);
                }
            }
            7 => {
                for (state, mine, theirs) in [
                    (&mut b_state, &b_day, &a_day),
                    (&mut a_state, &a_day, &b_day),
                ] {
                    let _ = (mine, theirs);
                    if let Some(row) = state
                        .rows(now, &[])
                        .iter()
                        .find(|row| row.state == pathweft_core::nearby_ask::RowState::Waiting)
                    {
                        let row_id = row.row_id;
                        let _ = state.answer_not_now(now, &row_id);
                    }
                }
            }
            8 => {
                let _ = b_state.block(a_day.public_key(), now);
                let _ = a_state.block(b_day.public_key(), now);
                if script.byte() % 4 == 0 {
                    b_state.unblock(&a_day.public_key());
                    a_state.unblock(&b_day.public_key());
                }
            }
            _ => {
                now += u64::from(script.byte()) * 61;
                b_state.tick(now);
                a_state.tick(now);
                let _ = b_state.needed_day_keys(now);
                let _ = a_state.needed_day_keys(now);
                if now % 5 == 0 {
                    let saved = a_state.export();
                    a_state = AskState::restore(
                        &saved,
                        ident([0xa1; 32]),
                        Box::new(Counter(u32::from(script.byte()))),
                    )
                    .unwrap_or_else(|_| {
                        AskState::new(
                            ident([0xa1; 32]),
                            Some("Dev".to_owned()),
                            Box::new(Counter(1)),
                        )
                        .unwrap()
                    });
                }
            }
        }
        assert!(wires.len() <= 4096);
    }
    let _ = (a_contact.public_key(), b_contact.public_key());
}

fuzz_target!(|data: &[u8]| {
    if let Ok(wire) = AskWire::decode_verified(data) {
        assert_eq!(wire.wire_bytes(), data);
        assert_eq!(wire.wire_bytes().len(), WIRE_BYTES);
        assert_eq!(ask_id_from_wire(data), Some(wire.id()));
        assert_eq!(wire.id(), wire.spread_id());
    } else {
        // A failed outer decode may still have a spread ID only when the shape is exact.
        if ask_id_from_wire(data).is_some() {
            assert_eq!(data.len(), WIRE_BYTES);
        }
    }
    if data.len() == 512
        && let Ok(inner) = parse_inner(data)
    {
        assert_eq!(inner.to_padded().unwrap().as_slice(), data);
        if let Inner::Card {
            step,
            number,
            card,
            binding,
        } = &inner
        {
            let a_day = ident([0xa2; 32]).public_key();
            let b_day = ident([0xb2; 32]).public_key();
            let role = if *step == STEP_YES {
                pathweft_core::nearby_ask::ROLE_B
            } else if *step == STEP_DONE {
                pathweft_core::nearby_ask::ROLE_A
            } else {
                return;
            };
            let _ = verify_binding(card, binding, number, &a_day, &b_day, role);
        }
    }
    conversation(data);
    let _ = DropReason::Malformed;
});
