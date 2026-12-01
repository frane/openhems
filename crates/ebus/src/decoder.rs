//! Passive decoding of the raw byte stream: everything between two SYN symbols is one
//! telegram (or a lone SYN when the bus is idle).

use crate::symbol::unstuff;
use crate::telegram::{Telegram, parse};
use crate::{Result, SYN};

/// Collects wire bytes and yields telegrams.
#[derive(Debug, Default)]
pub struct Decoder {
    buf: Vec<u8>,
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one wire byte. Returns a decoded telegram (or the reason it was invalid) when
    /// a SYN closes a non-empty frame.
    pub fn push(&mut self, b: u8) -> Option<Result<Telegram>> {
        if b != SYN {
            // A runaway frame without SYN is noise; keep the buffer bounded.
            if self.buf.len() < 64 {
                self.buf.push(b);
            }
            return None;
        }
        if self.buf.is_empty() {
            return None;
        }
        let frame = core::mem::take(&mut self.buf);
        Some(match unstuff(&frame) {
            Some(s) => parse(&s),
            None => Err(crate::Error::Short),
        })
    }

    /// Feeds many bytes, collecting all results.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Result<Telegram>> {
        bytes.iter().filter_map(|&b| self.push(b)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::symbol::stuff;
    use crate::telegram::{Request, Response};
    use crate::{ACK, SYN};

    #[test]
    fn decodes_a_stream() {
        let req = Request::new(0x10, 0x08, 0xB5, 0x09, &[0x0D, 0xAA, 0x00]).unwrap();
        let resp = Response {
            data: vec![0xA9, 0x02],
        };
        let mut sym = req.with_crc();
        sym.push(ACK);
        sym.extend(resp.with_crc());
        sym.push(ACK);
        let mut wire = vec![SYN, SYN];
        wire.extend(stuff(&sym));
        wire.push(SYN);
        let out = Decoder::new().feed(&wire);
        assert_eq!(out.len(), 1);
        let t = out.into_iter().next().unwrap().unwrap();
        assert_eq!(t.request, req);
        assert_eq!(t.response, Some(resp));
    }
}
