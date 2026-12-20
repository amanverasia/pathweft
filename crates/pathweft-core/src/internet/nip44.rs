//! Standard v2, limited to the two-byte length profile.
use super::{Invalid, Result, keys::Secret, require};
use crate::crypto::{hkdf_sha256_expand, hkdf_sha256_extract, hmac_sha256, random_fill};
use base64::{Engine, engine::general_purpose::STANDARD};
use chacha20::{
    ChaCha20,
    cipher::{KeyIvInit, StreamCipher},
};
use k256::{
    ecdh::diffie_hellman,
    schnorr::{SigningKey, VerifyingKey},
};
use zeroize::Zeroizing;

fn shared_x(secret: &[u8; 32], peer: &[u8; 32]) -> Result<Secret> {
    let sk = SigningKey::from_bytes(secret).map_err(|_| Invalid)?;
    let pk = VerifyingKey::from_bytes(peer).map_err(|_| Invalid)?;
    let shared = diffie_hellman(sk.as_nonzero_scalar(), pk.as_affine());
    Ok(Zeroizing::new((*shared.raw_secret_bytes()).into()))
}
pub fn conversation_key(secret: &[u8; 32], peer: &[u8; 32]) -> Result<Secret> {
    let x = shared_x(secret, peer)?;
    Ok(hkdf_sha256_extract(b"nip44-v2", &*x)?)
}
fn pad_plaintext(text: &str) -> Result<Zeroizing<Vec<u8>>> {
    let padded = calc_padded_len(text.len())?;
    let mut out = Zeroizing::new(vec![0; 2 + padded]);
    out[..2].copy_from_slice(&(text.len() as u16).to_be_bytes());
    out[2..2 + text.len()].copy_from_slice(text.as_bytes());
    Ok(out)
}
pub fn calc_padded_len(n: usize) -> Result<usize> {
    require((1..=65535).contains(&n))?;
    Ok(padded_len(n))
}
fn padded_len(n: usize) -> usize {
    n.next_multiple_of(32.max(n.next_power_of_two() / 8))
}
fn message_keys(key: &[u8; 32], nonce: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    Ok(hkdf_sha256_expand(key, nonce, 76)?)
}
fn crypt(keys: &[u8], bytes: &mut [u8]) {
    ChaCha20::new_from_slices(&keys[..32], &keys[32..44])
        .expect("fixed key schedule")
        .apply_keystream(bytes)
}
fn mac(keys: &[u8], data: &[u8]) -> Result<Secret> {
    Ok(hmac_sha256(
        keys[44..].try_into().map_err(|_| Invalid)?,
        data,
    )?)
}
pub fn encrypt(key: &[u8; 32], text: &str) -> Result<String> {
    let mut nonce = [0; 32];
    random_fill(&mut nonce);
    encrypt_with_nonce(key, text, &nonce)
}
/// Use a fresh independent nonce for each encryption.
pub fn encrypt_with_nonce(key: &[u8; 32], text: &str, nonce: &[u8; 32]) -> Result<String> {
    let padded = pad_plaintext(text)?;
    let keys = message_keys(key, nonce)?;
    let mut data = Vec::with_capacity(65 + padded.len());
    data.push(2);
    data.extend_from_slice(nonce);
    data.extend_from_slice(&padded);
    crypt(&keys, &mut data[33..]);
    let tag = mac(&keys, &data[1..])?;
    data.extend_from_slice(&*tag);
    Ok(STANDARD.encode(data))
}
pub fn decrypt(key: &[u8; 32], payload: &str) -> Result<Zeroizing<String>> {
    require((132..=87472).contains(&payload.len()))?;
    let mut data = Zeroizing::new(STANDARD.decode(payload).map_err(|_| Invalid)?);
    require((99..=65603).contains(&data.len()) && data[0] == 2)?;
    let end = data.len() - 32;
    let keys = message_keys(key, &data[1..33])?;
    let tag = mac(&keys, &data[1..end])?;
    require(constant_time_eq::constant_time_eq(&*tag, &data[end..]))?;
    crypt(&keys, &mut data[33..end]);
    let n = u16::from_be_bytes([data[33], data[34]]) as usize;
    require(calc_padded_len(n)? == end - 35 && data[35 + n..end].iter().all(|&b| b == 0))?;
    Ok(Zeroizing::new(
        std::str::from_utf8(&data[35..35 + n])
            .map_err(|_| Invalid)?
            .to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::super::keys::public_key;
    use super::*;
    use serde_json::Value;
    use sha2::{Digest, Sha256};
    fn strval(v: &Value) -> &str {
        v.as_str().unwrap()
    }
    fn bytes(v: &Value) -> [u8; 32] {
        hex::decode(strval(v)).unwrap().try_into().unwrap()
    }
    fn rows(v: &Value) -> &[Value] {
        v.as_array().unwrap()
    }
    fn hash(s: &str) -> String {
        hex::encode(Sha256::digest(s))
    }
    #[test]
    fn upstream() {
        let all: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/nip44.vectors.json")).unwrap();
        let v = &all["v2"]["valid"];
        let bad = &all["v2"]["invalid"];
        for r in rows(&v["get_conversation_key"]) {
            assert_eq!(
                *conversation_key(&bytes(&r["sec1"]), &bytes(&r["pub2"])).unwrap(),
                bytes(&r["conversation_key"])
            );
        }
        for r in rows(&bad["get_conversation_key"]) {
            assert!(conversation_key(&bytes(&r["sec1"]), &bytes(&r["pub2"])).is_err())
        }
        let keys = &v["get_message_keys"];
        for r in rows(&keys["keys"]) {
            let k = message_keys(&bytes(&keys["conversation_key"]), &bytes(&r["nonce"])).unwrap();
            assert_eq!(hex::encode(&k[..32]), r["chacha_key"]);
            assert_eq!(hex::encode(&k[32..44]), r["chacha_nonce"]);
            assert_eq!(hex::encode(&k[44..]), r["hmac_key"]);
        }
        for row in rows(&v["calc_padded_len"]) {
            let n = row[0].as_u64().unwrap() as usize;
            assert_eq!(padded_len(n) as u64, row[1].as_u64().unwrap())
        }
        for n in rows(&bad["encrypt_msg_lengths"]) {
            assert!(calc_padded_len(n.as_u64().unwrap() as usize).is_err())
        }
        for r in rows(&v["encrypt_decrypt"]) {
            let a = bytes(&r["sec1"]);
            let b = bytes(&r["sec2"]);
            let key = conversation_key(&a, &public_key(&b).unwrap()).unwrap();
            let other = conversation_key(&b, &public_key(&a).unwrap()).unwrap();
            assert_eq!(*key, bytes(&r["conversation_key"]));
            let payload =
                encrypt_with_nonce(&key, strval(&r["plaintext"]), &bytes(&r["nonce"])).unwrap();
            assert_eq!(payload, r["payload"]);
            assert_eq!(*decrypt(&other, &payload).unwrap(), r["plaintext"]);
        }
        for r in rows(&v["encrypt_decrypt_long_msg"]) {
            let text = strval(&r["pattern"]).repeat(r["repeat"].as_u64().unwrap() as usize);
            assert_eq!(hash(&text), r["plaintext_sha256"]);
            let key = bytes(&r["conversation_key"]);
            let payload = encrypt_with_nonce(&key, &text, &bytes(&r["nonce"])).unwrap();
            assert_eq!(hash(&payload), r["payload_sha256"]);
            assert_eq!(*decrypt(&key, &payload).unwrap(), text);
        }
        for r in rows(&bad["decrypt"]) {
            assert!(
                decrypt(&bytes(&r["conversation_key"]), strval(&r["payload"])).is_err(),
                "{}",
                r["note"]
            )
        }
    }
    #[test]
    fn independent_boundaries() {
        let k = conversation_key(&[1; 32], &public_key(&[2; 32]).unwrap()).unwrap();
        let cases: Vec<(usize, String)> =
            serde_json::from_str(include_str!("../../tests/fixtures/nip44-boundaries.json"))
                .unwrap();
        for (n, expected) in cases {
            let s = "x".repeat(n);
            let p = encrypt_with_nonce(&k, &s, &[4; 32]).unwrap();
            assert_eq!(hash(&p), expected);
            assert_eq!(*decrypt(&k, &p).unwrap(), s)
        }
        for n in [0, 65536] {
            assert!(encrypt(&k, &"x".repeat(n)).is_err())
        }
    }
    #[test]
    fn intermediate_values_and_raw_ecdh_x() {
        let sec1 = [1; 32];
        let sec2 = [2; 32];
        let pub1 = public_key(&sec1).unwrap();
        let pub2 = public_key(&sec2).unwrap();
        assert_eq!(
            hex::encode(pub1),
            "1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f"
        );
        assert_eq!(
            hex::encode(pub2),
            "4d4b6cd1361032ca9bd2aeb9d900aa4d45d9ead80ac9423374c451a7254d0766"
        );
        let x12 = shared_x(&sec1, &pub2).unwrap();
        let x21 = shared_x(&sec2, &pub1).unwrap();
        assert_eq!(
            hex::encode(*x12),
            "d0158a38faf6118af133af12d9bfa388eab4a08d1a2088ea6e6ec1269e03567f"
        );
        assert_eq!(*x12, *x21);
        let conv = conversation_key(&sec1, &pub2).unwrap();
        assert_eq!(
            hex::encode(*conv),
            "59c6d24d9c3a7bf8ca4cec54031a3e2ecfaa553452a2b2fa3147e31ee55f33d5"
        );
        let nonce = [4; 32];
        let cases: Vec<(String, usize, &str, usize, &str, &str, &str)> = vec![
            (
                "x".into(),
                34,
                "6081e4d55e0af2014e5a8e1b1d90f18220fe8078bd2cb6f4d7822634625c2965",
                34,
                "0d804915b33ebae39b18a8b1a574df871c5bc6ab7bf8def8fd2e7d177bb0bf0c",
                "fca7636f01307af0b368a5f91f8f3383a3aa472dd0889f32e2cf24278396e856",
                "5090591a426540279053eb6845ea9dc3ba4d7d12266a117d45907ef7ca401a80",
            ),
            (
                "x".repeat(31),
                34,
                "831b9db1ca1c679f482eaf2ac755e27e600289f81689a179eef16929b39cecdd",
                34,
                "3da4846185fd63908f1a4261b771ca84401ebc307bbd12b8f2a9d3ebc6dfc6eb",
                "9e812d8e0c42e23693b204d1fc5daa0b93da2fc45620001e56a5c56679f00caf",
                "f2e6bb95c18cd6502936b8567202f75b9dda52534f354f51010005916b1fbc75",
            ),
            (
                "x".repeat(32),
                34,
                "e4777f102586df45552e55cd24da8468575d067332c421b2acf2a9613b4dee97",
                34,
                "ac12df0511b36ceb6954e935f133a0baf825d980f1d644a1211e75139079c806",
                "a9a7af8c41026953738cea4d6c65f25e46bfc907425cca3737200581e6a914ef",
                "05315241f6ba5b386c13684373f65e0538bd90e202deb5ef073f1ffea7fdf7b6",
            ),
            (
                "x".repeat(33),
                66,
                "af0168d86499c8c66b9d9478f3cdff0cb5fac1b08c3a6bad5247500ba8693278",
                66,
                "f927ce0097aca160b475adac66ab176a6167ad50f6f8435708e56ddfe1c8fac1",
                "bad931c7822e8e4ff975596b106a600559f7c805858635f2be3f3279ab701f39",
                "897fb260961ff7c88edd07bde594aabecace4b561a58c1829009c148aa66b2ba",
            ),
            (
                "x".repeat(255),
                258,
                "d685792cba42bfc8d2addf0b4e7a01522369a417c6bb1b21067b5042b4b85818",
                258,
                "e466dc82e04cca941ee3473e4a2905bdb9bc97603cfb1eec610a9c14b362f11b",
                "2b4b405a14fc8be5be4ce146e91c2701c921b41c00198a3c6f38d4d961697cb3",
                "5f5fc2f239bbd14c87e151a08902e5df55e2d095c9798fa83c10ffc5c38eef4e",
            ),
            (
                "x".repeat(256),
                258,
                "a064a9b43d40b82b3ba38417a0791cdd929b501123cc998ae9c0a5b711320878",
                258,
                "0de4d92495d59a743cd69979808cd718a83f4e3e12b11118f8843ce1f8761f0a",
                "ec54cb750c48065e05e3b8699b030a8683662adb05c7933c1be3ce3bb9cba12d",
                "8ca937ccf621285b0ec77e87098b9784adad101b95021fd02a57826e1a36ccef",
            ),
            (
                "x".repeat(257),
                322,
                "be53f69ac0e840f2b35c5b65149f2f565c090fa67ef51da3cc23acd9eb7a1daa",
                322,
                "1070ef4de0df977e7b3deadce2bb84847983651e0ed83779638256955b441355",
                "b902ba5bb3acd935b1f6257c3b6e497cd6e72b2950c3fadb681ee49db41acd37",
                "db0e73b20dc16001ec6eea5bc21e450b0f2e183295f7119a46df6edf16f427fc",
            ),
            (
                "h\u{00e9}llo \u{1f30d}".into(),
                34,
                "ca678038ed8fdd93f7b05669fae84f7bd3ef6ce9a29fb3eede6defeacb2de279",
                34,
                "81f24b6260f8e602c5e22588a81b4967b82c51095455b002d1837f09964e1df3",
                "195e0b82a2812abb05077704fef84419c59a8310608845572fb7559d7138c646",
                "0d886e6592b9f78b73813071bd7baa863c309dbc242c9cbe48b13b0eb4c5254b",
            ),
        ];
        for (text, plen, phash, clen, chash, mac_hex, b64hash) in cases {
            let padded = pad_plaintext(&text).unwrap();
            assert_eq!(padded.len(), plen);
            assert_eq!(hex::encode(Sha256::digest(&*padded)), phash);
            let b64 = encrypt_with_nonce(&conv, &text, &nonce).unwrap();
            assert_eq!(hash(&b64), b64hash);
            let raw = STANDARD.decode(&b64).unwrap();
            assert_eq!(raw[0], 2);
            assert_eq!(&raw[1..33], &nonce);
            let ct = &raw[33..raw.len() - 32];
            assert_eq!(ct.len(), clen);
            assert_eq!(hex::encode(Sha256::digest(ct)), chash);
            assert_eq!(hex::encode(&raw[raw.len() - 32..]), mac_hex);
            assert_eq!(*decrypt(&conv, &b64).unwrap(), text);
        }
    }
    #[test]
    fn authenticated_malformed_and_tampering() {
        let key = [5; 32];
        let nonce = [6; 32];
        let keys = message_keys(&key, &nonce).unwrap();
        let p = encrypt_with_nonce(&key, "a", &nonce).unwrap();
        assert!(decrypt(&key, &format!("v2:{p}")).is_err());
        assert!(decrypt(&[7; 32], &p).is_err());
        for i in [0, 1, 33, 98] {
            let mut b = STANDARD.decode(&p).unwrap();
            b[i] ^= 1;
            assert!(decrypt(&key, &STANDARD.encode(b)).is_err())
        }
        for (i, x) in [(34, 0), (34, 33), (35, 255), (36, 1)] {
            let mut b = STANDARD.decode(&p).unwrap();
            b.truncate(67);
            crypt(&keys, &mut b[33..]);
            b[i] = x;
            crypt(&keys, &mut b[33..]);
            let tag = mac(&keys, &b[1..]).unwrap();
            b.extend_from_slice(&*tag);
            assert!(decrypt(&key, &STANDARD.encode(b)).is_err())
        }
    }
}
