//! CRC-8 (polynomial 0x9B) and byte stuffing.
//!
//! On the wire, `0xA9` is sent as `A9 00` and `0xAA` as `A9 01`. The CRC is computed over
//! the stuffed byte sequence, as it appears on the wire.

use crate::{ESC, SYN};

/// Adds one wire byte to a running CRC.
pub fn crc_byte(crc: u8, b: u8) -> u8 {
    let mut c = crc ^ b;
    for _ in 0..8 {
        c = if c & 0x80 != 0 { (c << 1) ^ 0x9B } else { c << 1 };
    }
    c
}

/// CRC over unstuffed symbols, stuffing them on the fly.
pub fn crc(symbols: &[u8]) -> u8 {
    let mut c = 0;
    for &s in symbols {
        for w in stuff_one(s) {
            c = crc_byte(c, w);
        }
    }
    c
}

fn stuff_one(s: u8) -> Vec<u8> {
    match s {
        ESC => vec![ESC, 0x00],
        SYN => vec![ESC, 0x01],
        b => vec![b],
    }
}

/// Wire bytes for a symbol sequence.
pub fn stuff(symbols: &[u8]) -> Vec<u8> {
    symbols.iter().flat_map(|&s| stuff_one(s)).collect()
}

/// Symbols from wire bytes; `None` for an invalid escape.
pub fn unstuff(wire: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(wire.len());
    let mut it = wire.iter();
    while let Some(&b) = it.next() {
        if b == ESC {
            match it.next() {
                Some(0x00) => out.push(ESC),
                Some(0x01) => out.push(SYN),
                _ => return None,
            }
        } else {
            out.push(b);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stuffing_round_trip() {
        let s = [0x10, 0xA9, 0xAA, 0x00];
        let w = stuff(&s);
        assert_eq!(w, [0x10, 0xA9, 0x00, 0xA9, 0x01, 0x00]);
        assert_eq!(unstuff(&w).unwrap(), s);
        assert!(unstuff(&[0xA9, 0x05]).is_none());
    }

    #[test]
    fn crc_of_escaped_symbols_covers_the_wire_bytes() {
        let mut c = 0;
        for b in [0xA9, 0x00] {
            c = crc_byte(c, b);
        }
        assert_eq!(crc(&[0xA9]), c);
    }
}
