//! Telegrams: a master part `QQ ZZ PB SB NN D… CRC`, for a slave destination followed by
//! `ACK NN D… CRC ACK`. Broadcasts (`ZZ = FE`) are not acknowledged.

use crate::symbol::crc;
use crate::{ACK, BROADCAST, ESC, Error, NAK, Result, SYN};

/// A bus address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Address(pub u8);

const MASTER_NIBBLES: [u8; 5] = [0x0, 0x1, 0x3, 0x7, 0xF];

impl Address {
    /// One of the 25 master addresses (both nibbles from 0, 1, 3, 7, F).
    pub fn is_master(self) -> bool {
        MASTER_NIBBLES.contains(&(self.0 >> 4)) && MASTER_NIBBLES.contains(&(self.0 & 0xF))
    }

    pub fn is_broadcast(self) -> bool {
        self.0 == BROADCAST
    }

    /// Any address that may appear as destination of a request.
    pub fn is_valid(self) -> bool {
        self.0 != SYN && self.0 != ESC
    }

    /// A slave: neither master nor broadcast.
    pub fn is_slave(self) -> bool {
        self.is_valid() && !self.is_master() && !self.is_broadcast()
    }

    /// The slave address belonging to a master (master + 5).
    pub fn slave_of(self) -> Option<Address> {
        self.is_master().then(|| Address(self.0.wrapping_add(5)))
    }

    /// The master address belonging to a slave (slave − 5).
    pub fn master_of(self) -> Option<Address> {
        let m = Address(self.0.wrapping_sub(5));
        m.is_master().then_some(m)
    }
}

/// The master part of a telegram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub source: Address,
    pub dest: Address,
    pub primary: u8,
    pub secondary: u8,
    pub data: Vec<u8>,
}

/// The slave part of a telegram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub data: Vec<u8>,
}

/// A complete telegram as seen on the bus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Telegram {
    pub request: Request,
    pub response: Option<Response>,
}

impl Request {
    pub fn new(source: u8, dest: u8, primary: u8, secondary: u8, data: &[u8]) -> Result<Self> {
        let r = Self {
            source: Address(source),
            dest: Address(dest),
            primary,
            secondary,
            data: data.to_vec(),
        };
        r.check()?;
        Ok(r)
    }

    fn check(&self) -> Result<()> {
        if !self.source.is_master() {
            return Err(Error::Address(self.source.0));
        }
        if !self.dest.is_valid() {
            return Err(Error::Address(self.dest.0));
        }
        if self.data.len() > 16 {
            return Err(Error::TooLong(self.data.len()));
        }
        Ok(())
    }

    /// Symbols of the master part without CRC.
    pub fn symbols(&self) -> Vec<u8> {
        let mut s = vec![
            self.source.0,
            self.dest.0,
            self.primary,
            self.secondary,
            self.data.len() as u8,
        ];
        s.extend_from_slice(&self.data);
        s
    }

    /// Symbols of the master part with CRC (unstuffed).
    pub fn with_crc(&self) -> Vec<u8> {
        let mut s = self.symbols();
        s.push(crc(&s));
        s
    }

    /// Whether the destination answers with data.
    pub fn expects_response(&self) -> bool {
        self.dest.is_slave()
    }

    /// Whether the destination acknowledges.
    pub fn expects_ack(&self) -> bool {
        !self.dest.is_broadcast()
    }
}

impl Response {
    pub fn with_crc(&self) -> Vec<u8> {
        let mut s = vec![self.data.len() as u8];
        s.extend_from_slice(&self.data);
        s.push(crc(&s));
        s
    }
}

/// Parses the unstuffed symbols between two SYN symbols.
pub fn parse(symbols: &[u8]) -> Result<Telegram> {
    if symbols.len() < 6 {
        return Err(Error::Short);
    }
    let n = symbols[4] as usize;
    if n > 16 {
        return Err(Error::TooLong(n));
    }
    let end = 5 + n;
    if symbols.len() < end + 1 {
        return Err(Error::Short);
    }
    let want = crc(&symbols[..end]);
    if symbols[end] != want {
        return Err(Error::Crc {
            got: symbols[end],
            want,
        });
    }
    let request = Request {
        source: Address(symbols[0]),
        dest: Address(symbols[1]),
        primary: symbols[2],
        secondary: symbols[3],
        data: symbols[5..end].to_vec(),
    };
    let mut i = end + 1;
    if !request.expects_ack() {
        return Ok(Telegram {
            request,
            response: None,
        });
    }
    // A NAK makes the master repeat its part once.
    match symbols.get(i) {
        Some(&ACK) => i += 1,
        Some(&NAK) => {
            let rest = &symbols[i + 1..];
            return if rest.len() > end && rest[..=end] == symbols[..=end] {
                parse(rest)
            } else {
                Err(Error::Nak)
            };
        }
        _ => return Err(Error::Short),
    }
    if !request.expects_response() {
        return Ok(Telegram {
            request,
            response: None,
        });
    }
    let m = *symbols.get(i).ok_or(Error::Short)? as usize;
    if m > 16 {
        return Err(Error::TooLong(m));
    }
    let data_end = i + 1 + m;
    let got = *symbols.get(data_end).ok_or(Error::Short)?;
    let want = crc(&symbols[i..data_end]);
    if got != want {
        return Err(Error::Crc { got, want });
    }
    Ok(Telegram {
        request,
        response: Some(Response {
            data: symbols[i + 1..data_end].to_vec(),
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn master_addresses() {
        let masters: Vec<u8> = (0..=255u8).filter(|&a| Address(a).is_master()).collect();
        assert_eq!(masters.len(), 25);
        assert!(Address(0x10).is_master());
        assert!(Address(0xFF).is_master());
        assert_eq!(Address(0x10).slave_of(), Some(Address(0x15)));
        assert_eq!(Address(0x08).master_of(), Some(Address(0x03)));
        assert!(Address(0x08).is_slave());
        assert!(!Address(0xAA).is_valid());
    }

    #[test]
    fn round_trip_master_slave() {
        let req = Request::new(0x10, 0x08, 0x07, 0x04, &[]).unwrap();
        let resp = Response {
            data: vec![0xB5, b'B', b'A', b'I', b'0', b'0', 0x01, 0x02, 0x03, 0x04],
        };
        let mut s = req.with_crc();
        s.push(ACK);
        s.extend(resp.with_crc());
        s.push(ACK);
        let t = parse(&s).unwrap();
        assert_eq!(t.request, req);
        assert_eq!(t.response, Some(resp));
    }

    #[test]
    fn broadcast_has_no_ack() {
        let req = Request::new(0x10, 0xFE, 0xB5, 0x16, &[0x01, 0x02]).unwrap();
        let t = parse(&req.with_crc()).unwrap();
        assert!(t.response.is_none());
    }

    #[test]
    fn crc_errors_are_reported() {
        let mut s = Request::new(0x10, 0xFE, 0x07, 0x00, &[1]).unwrap().with_crc();
        *s.last_mut().unwrap() ^= 0xFF;
        assert!(matches!(parse(&s), Err(Error::Crc { .. })));
    }

    #[test]
    fn rejects_non_master_source_and_long_data() {
        assert!(Request::new(0x08, 0x15, 0, 0, &[]).is_err());
        assert!(Request::new(0x10, 0x08, 0, 0, &[0; 17]).is_err());
    }
}
