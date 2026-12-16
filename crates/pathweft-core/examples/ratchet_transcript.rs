//! Cross-check transcript runner for the ratchet (docs/forward-secrecy-spec.md).
//!
//! Usage: `ratchet_transcript <input.json> <output.json>`. Uses only the public API of the crate.
//! Input and output formats are documented in scripts/ratchet_transcript_inputs.py.

use pathweft_core::ratchet::{
    AD_BYTES, Header, Init, RatchetError, Session, accept_first_flight, derive_sk_initiator,
    x25519_public_key,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, process::ExitCode};

fn hex32(value: &Value) -> Result<[u8; 32], String> {
    let text = value.as_str().ok_or("expected a hex string")?;
    hex::decode(text)
        .map_err(|e| e.to_string())?
        .try_into()
        .map_err(|_| "expected 32 bytes".to_string())
}

fn field<'a>(value: &'a Value, name: &str) -> Result<&'a Value, String> {
    value.get(name).ok_or_else(|| format!("missing {name}"))
}

struct Message {
    header: Header,
    ciphertext: Vec<u8>,
}

/// Per-conversation secrets: the initial conversation uses the top-level input values, each
/// `restart` op switches to `restarts[k]`.
struct Conversation {
    ek_a_sec: [u8; 32],
    alice_dh_sec: [u8; 32],
    hk_b_sec: [u8; 32],
    hello_id: u64,
}

fn conversation_from(
    alice: &Value,
    hk_sec: &Value,
    hello_id: &Value,
) -> Result<Conversation, String> {
    Ok(Conversation {
        ek_a_sec: hex32(field(alice, "ek_sec")?)?,
        alice_dh_sec: hex32(field(alice, "dh_sec")?)?,
        hk_b_sec: hex32(hk_sec)?,
        hello_id: hello_id.as_u64().ok_or("hello_id")?,
    })
}

fn run_scenario(input: &Value, use_hello: bool) -> Result<Vec<Value>, String> {
    let ad_a =
        hex::decode(field(input, "ad_a")?.as_str().ok_or("ad_a")?).map_err(|e| e.to_string())?;
    let ad_b =
        hex::decode(field(input, "ad_b")?.as_str().ok_or("ad_b")?).map_err(|e| e.to_string())?;
    if ad_a.len() != 64 || ad_b.len() != 64 {
        return Err("ad_a and ad_b must be 64 bytes".into());
    }
    let mut ad = [0_u8; AD_BYTES];
    ad[..64].copy_from_slice(&ad_a);
    ad[64..].copy_from_slice(&ad_b);

    let alice = field(input, "alice")?;
    let bob = field(input, "bob")?;
    let ik_a_sec = hex32(field(alice, "ik_sec")?)?;
    let ik_b_sec = hex32(field(bob, "ik_sec")?)?;
    let ik_a_pub = x25519_public_key(&ik_a_sec);
    let ik_b_pub = x25519_public_key(&ik_b_sec);
    let restarts = input
        .get("restarts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let new_alice = |conv: &Conversation| -> Result<Session, String> {
        let hk_b_pub = x25519_public_key(&conv.hk_b_sec);
        let sk = derive_sk_initiator(
            &ik_a_sec,
            &conv.ek_a_sec,
            &ik_b_pub,
            use_hello.then_some(hk_b_pub),
        )
        .map_err(|e| e.to_string())?;
        let init = Init {
            ek_pub: x25519_public_key(&conv.ek_a_sec),
            hello_id: use_hello.then_some(conv.hello_id),
        };
        Session::init_alice(
            &sk,
            ad,
            if use_hello { hk_b_pub } else { ik_b_pub },
            conv.alice_dh_sec,
            Some(init),
        )
        .map_err(|e| e.to_string())
    };

    let mut conv = conversation_from(alice, field(bob, "hk_sec")?, field(input, "hello_id")?)?;
    let mut alice_session = Some(new_alice(&conv)?);
    // Bob has no session until a first delivery to him authenticates.
    let mut bob_session: Option<Session> = None;

    let ops = field(input, "ops")?.as_array().ok_or("ops")?;
    let fresh = field(input, "fresh_secrets")?
        .as_array()
        .ok_or("fresh_secrets")?;
    let mut messages: BTreeMap<usize, Message> = BTreeMap::new();
    let mut out = Vec::with_capacity(ops.len());

    for (index, op) in ops.iter().enumerate() {
        let kind = field(op, "op")?.as_str().ok_or("op")?;
        match kind {
            "restart" => {
                let k = field(op, "index")?.as_u64().ok_or("index")? as usize;
                let r = restarts.get(k).ok_or("restart index out of range")?;
                conv = conversation_from(
                    field(r, "alice")?,
                    field(field(r, "bob")?, "hk_sec")?,
                    field(r, "hello_id")?,
                )?;
                alice_session = Some(new_alice(&conv)?);
                bob_session = None;
                out.push(json!({ "restart": k }));
            }
            "encrypt" => {
                let who = field(op, "who")?.as_str().ok_or("who")?;
                let plaintext = hex::decode(field(op, "plaintext_hex")?.as_str().ok_or("pt")?)
                    .map_err(|e| e.to_string())?;
                let slot = match who {
                    "alice" => &mut alice_session,
                    "bob" => &mut bob_session,
                    other => return Err(format!("unknown party {other}")),
                };
                let result = match slot.as_ref() {
                    Some(session) => session.encrypt(&plaintext),
                    None => Err(RatchetError::NoChain),
                };
                match result {
                    Ok((next, header, ciphertext)) => {
                        *slot = Some(next);
                        out.push(json!({
                            "header_hex": hex::encode(header.to_bytes()),
                            "ciphertext_hex": hex::encode(&ciphertext),
                        }));
                        messages.insert(index, Message { header, ciphertext });
                    }
                    Err(error) => out.push(json!({ "error": error.name() })),
                }
            }
            "deliver" => {
                let to = field(op, "to")?.as_str().ok_or("to")?;
                let msg = field(op, "msg")?.as_u64().ok_or("msg")? as usize;
                let tamper = field(op, "tamper")?.as_str();
                let fresh_secret = hex32(fresh.get(index).ok_or("fresh_secrets too short")?)?;
                let entry = match messages.get(&msg) {
                    None => {
                        out.push(json!({ "ok": false, "error": "malformed" }));
                        continue;
                    }
                    Some(message) => message,
                };
                let mut header = entry.header.clone();
                let mut ciphertext = entry.ciphertext.clone();
                match tamper {
                    None => {}
                    Some("ciphertext_last_byte") => {
                        if let Some(last) = ciphertext.last_mut() {
                            *last ^= 1;
                        }
                    }
                    Some("header_n_plus_1") => header.n = header.n.wrapping_add(1),
                    Some(other) => return Err(format!("unknown tamper {other}")),
                }
                let slot = match to {
                    "alice" => &mut alice_session,
                    "bob" => &mut bob_session,
                    other => return Err(format!("unknown party {other}")),
                };
                let result = match (to, slot.as_ref()) {
                    (_, Some(session)) => session.decrypt(&header, &ciphertext, fresh_secret),
                    // Bob's first flight: the session exists only if the message authenticates.
                    ("bob", None) => accept_first_flight(
                        &ik_b_sec,
                        use_hello.then_some(conv.hk_b_sec),
                        &ik_a_pub,
                        ad,
                        &header,
                        &ciphertext,
                        fresh_secret,
                    ),
                    (_, None) => Err(RatchetError::Malformed),
                };
                match result {
                    Ok((next, plaintext)) => {
                        *slot = Some(next);
                        out.push(
                            json!({ "ok": true, "plaintext_hex": hex::encode(&plaintext[..]) }),
                        );
                    }
                    Err(error) => out.push(json!({ "ok": false, "error": error.name() })),
                }
            }
            other => return Err(format!("unknown op {other}")),
        }
    }
    Ok(out)
}

fn run(input_path: &str, output_path: &str) -> Result<(), String> {
    let input: Value =
        serde_json::from_str(&std::fs::read_to_string(input_path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    if input.get("version").and_then(Value::as_u64) != Some(1) {
        return Err("unsupported input version".into());
    }
    let mut scenarios = serde_json::Map::new();
    for scenario in field(&input, "scenarios")?.as_array().ok_or("scenarios")? {
        let name = field(scenario, "name")?.as_str().ok_or("name")?;
        let use_hello = field(scenario, "use_hello")?.as_bool().ok_or("use_hello")?;
        scenarios.insert(
            name.to_string(),
            Value::Array(run_scenario(&input, use_hello)?),
        );
    }
    // serde_json maps are sorted by key (no preserve_order feature).
    let document = json!({ "version": 1, "scenarios": scenarios });
    let mut bytes = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b" ");
    let mut serializer = serde_json::Serializer::with_formatter(&mut bytes, formatter);
    document
        .serialize(&mut serializer)
        .map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    std::fs::write(output_path, bytes).map_err(|e| e.to_string())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: ratchet_transcript <input.json> <output.json>");
        return ExitCode::from(2);
    }
    match run(&args[1], &args[2]) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}
