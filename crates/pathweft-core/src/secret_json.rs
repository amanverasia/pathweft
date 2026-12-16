//! JSON for values that hold secrets (security review K-1, PENDING S-18).
//!
//! `Zeroizing::new(serde_json::to_vec(value))` wipes only the final buffer: while the JSON is
//! written, the vector grows by reallocation and each outgrown block is freed with the secrets
//! still in it. [`to_zeroizing_json`] measures the JSON first and then writes it into a buffer of
//! exactly that size, so the buffer is never reallocated.

use serde::Serialize;
use std::io;
use zeroize::Zeroizing;

/// Counts the bytes written to it and keeps none of them.
struct Measure(usize);

impl io::Write for Measure {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// `serde_json::to_vec`, written into a buffer sized in advance and wiped on drop. Serialising
/// twice gives the same bytes for every type in this workspace (no hash maps), so the second pass
/// fits the measured capacity exactly; if a type ever did differ, the result would still be
/// correct, only no longer free of reallocation.
pub fn to_zeroizing_json<T: Serialize + ?Sized>(
    value: &T,
) -> serde_json::Result<Zeroizing<Vec<u8>>> {
    let mut measure = Measure(0);
    serde_json::to_writer(&mut measure, value)?;
    let mut out = Zeroizing::new(Vec::with_capacity(measure.0));
    serde_json::to_writer(&mut *out, value)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_buffer_is_sized_once_and_matches_serde_json() {
        #[derive(Serialize)]
        struct File<'a> {
            name: &'a str,
            nested: String,
            numbers: Vec<u32>,
        }
        let nested = serde_json::json!({"key": "5a".repeat(32), "n": 7}).to_string();
        let value = File {
            name: "quote \" and \u{1} control",
            nested,
            numbers: (0..500).collect(),
        };
        let out = to_zeroizing_json(&value).unwrap();
        assert_eq!(*out, serde_json::to_vec(&value).unwrap());
        // Capacity only grows on reallocation: equal to the length means it never grew.
        assert_eq!(out.capacity(), out.len());
    }
}
