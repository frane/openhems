//! The standard eBUS data types. Multi-byte values are sent low byte first. Each type has a
//! replacement value meaning "not available", decoded as `None`.

use crate::{Error, Result};

/// BCD: 0–99 in one byte (`FF` = not available).
pub fn bcd(b: u8) -> Option<u8> {
    let (h, l) = (b >> 4, b & 0xF);
    (h <= 9 && l <= 9).then_some(h * 10 + l)
}

pub fn to_bcd(v: u8) -> Result<u8> {
    if v > 99 {
        return Err(Error::Range("BCD"));
    }
    Ok(((v / 10) << 4) | (v % 10))
}

/// DATA1b: signed byte, −127…127 (`80` = not available).
pub fn data1b(b: u8) -> Option<f64> {
    (b != 0x80).then_some(f64::from(b as i8))
}

/// DATA1c: unsigned byte in halves, 0…100 (`FF` = not available).
pub fn data1c(b: u8) -> Option<f64> {
    (b != 0xFF).then_some(f64::from(b) / 2.0)
}

pub fn to_data1c(v: f64) -> Result<u8> {
    let r = (v * 2.0).round();
    if !(0.0..=254.0).contains(&r) {
        return Err(Error::Range("DATA1c"));
    }
    Ok(r as u8)
}

fn i16le(b: [u8; 2]) -> i16 {
    i16::from_le_bytes(b)
}

/// DATA2b: signed 16 bit in 1/256 (`00 80` = not available).
pub fn data2b(b: [u8; 2]) -> Option<f64> {
    let v = i16le(b);
    (v != i16::MIN).then_some(f64::from(v) / 256.0)
}

pub fn to_data2b(v: f64) -> Result<[u8; 2]> {
    let r = (v * 256.0).round();
    if !(-32767.0..=32767.0).contains(&r) {
        return Err(Error::Range("DATA2b"));
    }
    Ok((r as i16).to_le_bytes())
}

/// DATA2c: signed 16 bit in 1/16 (`00 80` = not available).
pub fn data2c(b: [u8; 2]) -> Option<f64> {
    let v = i16le(b);
    (v != i16::MIN).then_some(f64::from(v) / 16.0)
}

pub fn to_data2c(v: f64) -> Result<[u8; 2]> {
    let r = (v * 16.0).round();
    if !(-32767.0..=32767.0).contains(&r) {
        return Err(Error::Range("DATA2c"));
    }
    Ok((r as i16).to_le_bytes())
}

/// Unsigned 16 bit, low byte first (`FF FF` = not available).
pub fn word(b: [u8; 2]) -> Option<u16> {
    let v = u16::from_le_bytes(b);
    (v != u16::MAX).then_some(v)
}

/// Signed 16 bit, low byte first (`00 80` = not available).
pub fn sint(b: [u8; 2]) -> Option<i16> {
    let v = i16le(b);
    (v != i16::MIN).then_some(v)
}

/// Unsigned 32 bit, low byte first.
pub fn ulong(b: [u8; 4]) -> Option<u32> {
    let v = u32::from_le_bytes(b);
    (v != u32::MAX).then_some(v)
}

/// IEEE 754 single precision, low byte first (NaN = not available).
pub fn float(b: [u8; 4]) -> Option<f64> {
    let v = f32::from_le_bytes(b);
    (!v.is_nan()).then_some(f64::from(v))
}

/// A field type in a message definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Bcd,
    Data1b,
    Data1c,
    Data2b,
    Data2c,
    Uchar,
    Schar,
    Word,
    Sint,
    Ulong,
    Float,
}

impl Kind {
    /// Number of bytes on the bus.
    pub fn size(self) -> usize {
        match self {
            Self::Bcd | Self::Data1b | Self::Data1c | Self::Uchar | Self::Schar => 1,
            Self::Data2b | Self::Data2c | Self::Word | Self::Sint => 2,
            Self::Ulong | Self::Float => 4,
        }
    }

    /// Decodes the field at `offset`; `None` when out of range or not available.
    pub fn decode(self, data: &[u8], offset: usize) -> Option<f64> {
        let b = data.get(offset..offset + self.size())?;
        let two = || [b[0], b[1]];
        let four = || [b[0], b[1], b[2], b[3]];
        match self {
            Self::Bcd => bcd(b[0]).map(f64::from),
            Self::Data1b => data1b(b[0]),
            Self::Data1c => data1c(b[0]),
            Self::Uchar => (b[0] != 0xFF).then_some(f64::from(b[0])),
            Self::Schar => (b[0] != 0x80).then_some(f64::from(b[0] as i8)),
            Self::Data2b => data2b(two()),
            Self::Data2c => data2c(two()),
            Self::Word => word(two()).map(f64::from),
            Self::Sint => sint(two()).map(f64::from),
            Self::Ulong => ulong(four()).map(f64::from),
            Self::Float => float(four()),
        }
    }

    /// Encodes a value; `Err` when it does not fit.
    pub fn encode(self, v: f64) -> Result<Vec<u8>> {
        let int = |lo: f64, hi: f64, name: &'static str| {
            let r = v.round();
            if (lo..=hi).contains(&r) {
                Ok(r)
            } else {
                Err(Error::Range(name))
            }
        };
        Ok(match self {
            Self::Bcd => vec![to_bcd(int(0.0, 99.0, "BCD")? as u8)?],
            Self::Data1b => vec![int(-127.0, 127.0, "DATA1b")? as i8 as u8],
            Self::Data1c => vec![to_data1c(v)?],
            Self::Uchar => vec![int(0.0, 254.0, "UCH")? as u8],
            Self::Schar => vec![int(-127.0, 127.0, "SCH")? as i8 as u8],
            Self::Data2b => to_data2b(v)?.to_vec(),
            Self::Data2c => to_data2c(v)?.to_vec(),
            Self::Word => (int(0.0, 65534.0, "WORD")? as u16).to_le_bytes().to_vec(),
            Self::Sint => (int(-32767.0, 32767.0, "SINT")? as i16).to_le_bytes().to_vec(),
            Self::Ulong => (int(0.0, 4_294_967_294.0, "ULONG")? as u32)
                .to_le_bytes()
                .to_vec(),
            Self::Float => (v as f32).to_le_bytes().to_vec(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_examples() {
        // DATA2b: 0x00 0x80 not available, 0x01 0x00 = 1/256, 0xFF 0xFF = -1/256.
        assert_eq!(data2b([0x00, 0x80]), None);
        assert_eq!(data2b([0x01, 0x00]), Some(1.0 / 256.0));
        assert_eq!(data2b([0xFF, 0xFF]), Some(-1.0 / 256.0));
        assert_eq!(data2b([0x00, 0x15]), Some(21.0));
        // DATA2c: 0x40 0x01 = 20.0 (0x0140 / 16).
        assert_eq!(data2c([0x40, 0x01]), Some(20.0));
        assert_eq!(data1c(0x64), Some(50.0));
        assert_eq!(data1b(0xFF), Some(-1.0));
        assert_eq!(bcd(0x42), Some(42));
        assert_eq!(bcd(0xFF), None);
    }

    #[test]
    fn encode_decode_round_trip() {
        for (k, v) in [
            (Kind::Data2b, 45.5),
            (Kind::Data2c, -12.25),
            (Kind::Data1c, 37.5),
            (Kind::Bcd, 59.0),
            (Kind::Sint, -300.0),
            (Kind::Word, 4000.0),
            (Kind::Float, 1.5),
        ] {
            let b = k.encode(v).unwrap();
            assert_eq!(b.len(), k.size());
            assert_eq!(k.decode(&b, 0), Some(v), "{k:?}");
        }
        assert!(Kind::Bcd.encode(120.0).is_err());
    }
}
