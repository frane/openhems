//! Register data types and their encoding in 16-bit words.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RegType {
    U16,
    I16,
    U32,
    I32,
    U64,
    I64,
    F32,
    F64,
    /// ASCII string over `n` registers (two characters each).
    #[serde(rename = "string")]
    Str(u16),
    /// A single bit of a register (0 = least significant).
    #[serde(rename = "bit")]
    Bit(u8),
    /// UTF-16 big-endian string over `n` registers (one character each).
    #[serde(rename = "utf16")]
    Utf16(u16),
    /// ASCII string over `n` registers with the two bytes of each register swapped.
    #[serde(rename = "string_swapped")]
    StrSwapped(u16),
    /// Raw bytes over `n` registers as lower-case hex (RFID UIDs, vehicle ids); empty
    /// while all bytes are zero.
    #[serde(rename = "hex")]
    Hex(u16),
}

impl RegType {
    pub fn words(self) -> u16 {
        match self {
            Self::U16 | Self::I16 | Self::Bit(_) => 1,
            Self::U32 | Self::I32 | Self::F32 => 2,
            Self::U64 | Self::I64 | Self::F64 => 4,
            Self::Str(n) | Self::Utf16(n) | Self::StrSwapped(n) | Self::Hex(n) => n,
        }
    }

    /// Whether the register holds text rather than a number.
    pub fn is_text(self) -> bool {
        matches!(
            self,
            Self::Str(_) | Self::Utf16(_) | Self::StrSwapped(_) | Self::Hex(_)
        )
    }

    /// SunSpec "not implemented" markers.
    pub fn is_unimplemented(self, words: &[u16]) -> bool {
        match self {
            Self::U16 => words[0] == 0xFFFF,
            Self::I16 => words[0] == 0x8000,
            Self::U32 => words[..2] == [0xFFFF, 0xFFFF],
            Self::I32 => words[..2] == [0x8000, 0x0000],
            Self::F32 => words[..2] == [0x7FC0, 0x0000],
            Self::U64 => words[..4] == [0xFFFF; 4],
            Self::I64 => words[..4] == [0x8000, 0, 0, 0],
            _ => false,
        }
    }
}

/// Order of 16-bit words for multi-word values (bytes within a word are always big-endian
/// on Modbus).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum WordOrder {
    /// Most significant word first.
    #[default]
    Big,
    /// Least significant word first (word swap).
    Little,
}

fn ordered(words: &[u16], order: WordOrder) -> Vec<u16> {
    let mut v = words.to_vec();
    if order == WordOrder::Little {
        v.reverse();
    }
    v
}

/// Decodes a number. Strings decode to `None`.
pub fn decode(words: &[u16], ty: RegType, order: WordOrder) -> Option<f64> {
    let n = ty.words() as usize;
    if words.len() < n {
        return None;
    }
    let w = ordered(&words[..n], if ty.is_text() { WordOrder::Big } else { order });
    let u64v = w.iter().fold(0u64, |acc, x| (acc << 16) | u64::from(*x));
    Some(match ty {
        RegType::U16 => f64::from(w[0]),
        RegType::I16 => f64::from(w[0] as i16),
        RegType::U32 => u64v as u32 as f64,
        RegType::I32 => f64::from(u64v as u32 as i32),
        RegType::U64 => u64v as f64,
        RegType::I64 => u64v as i64 as f64,
        RegType::F32 => f64::from(f32::from_bits(u64v as u32)),
        RegType::F64 => f64::from_bits(u64v),
        RegType::Bit(b) => f64::from((w[0] >> b) & 1),
        RegType::Str(_) | RegType::Utf16(_) | RegType::StrSwapped(_) | RegType::Hex(_) => return None,
    })
}

/// Decodes a string register block in the given encoding.
pub fn decode_text(words: &[u16], ty: RegType) -> String {
    match ty {
        RegType::Utf16(_) => String::from_utf16_lossy(words)
            .trim_end_matches(['\0', ' '])
            .trim()
            .to_owned(),
        RegType::Hex(_) => {
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
            if bytes.iter().all(|b| *b == 0) {
                String::new()
            } else {
                bytes.iter().map(|b| format!("{b:02x}")).collect()
            }
        }
        RegType::StrSwapped(_) => {
            let swapped: Vec<u16> = words.iter().map(|w| w.swap_bytes()).collect();
            decode_string(&swapped)
        }
        _ => decode_string(words),
    }
}

pub fn decode_string(words: &[u16]) -> String {
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
    String::from_utf8_lossy(&bytes)
        .trim_end_matches(['\0', ' '])
        .trim()
        .to_owned()
}

/// Encodes a number (rounded for integer types, saturating at the type's range).
pub fn encode(value: f64, ty: RegType, order: WordOrder) -> Vec<u16> {
    let words: Vec<u16> = match ty {
        RegType::U16 => vec![value.round().clamp(0.0, 65535.0) as u16],
        RegType::I16 => vec![value.round().clamp(-32768.0, 32767.0) as i16 as u16],
        RegType::U32 => {
            let v = value.round().clamp(0.0, u32::MAX as f64) as u32;
            vec![(v >> 16) as u16, v as u16]
        }
        RegType::I32 => {
            let v = value.round().clamp(i32::MIN as f64, i32::MAX as f64) as i32 as u32;
            vec![(v >> 16) as u16, v as u16]
        }
        RegType::U64 | RegType::I64 => {
            let v = if ty == RegType::U64 {
                value.round().max(0.0) as u64
            } else {
                value.round() as i64 as u64
            };
            vec![(v >> 48) as u16, (v >> 32) as u16, (v >> 16) as u16, v as u16]
        }
        RegType::F32 => {
            let v = (value as f32).to_bits();
            vec![(v >> 16) as u16, v as u16]
        }
        RegType::F64 => {
            let v = value.to_bits();
            vec![(v >> 48) as u16, (v >> 32) as u16, (v >> 16) as u16, v as u16]
        }
        RegType::Bit(b) => vec![u16::from(value != 0.0) << b],
        RegType::Str(n) | RegType::Utf16(n) | RegType::StrSwapped(n) | RegType::Hex(n) => vec![0; n as usize],
    };
    ordered(&words, order)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips() {
        for (v, ty) in [
            (-1234.0, RegType::I16),
            (54321.0, RegType::U16),
            (-123_456_789.0, RegType::I32),
            (4_000_000_000.0, RegType::U32),
            (12.5, RegType::F32),
            (-9.75, RegType::F64),
            (-5.0e12, RegType::I64),
        ] {
            for order in [WordOrder::Big, WordOrder::Little] {
                let w = encode(v, ty, order);
                assert_eq!(decode(&w, ty, order), Some(v), "{ty:?} {order:?}");
            }
        }
        assert_eq!(
            encode(70000.0, RegType::I32, WordOrder::Big),
            vec![0x0001, 0x1170]
        );
        assert_eq!(
            encode(70000.0, RegType::I32, WordOrder::Little),
            vec![0x1170, 0x0001]
        );
        assert_eq!(decode(&[0b100], RegType::Bit(2), WordOrder::Big), Some(1.0));
        assert_eq!(decode_string(&[0x5349, 0x4720, 0x0000]), "SIG");
        assert!(RegType::I16.is_unimplemented(&[0x8000]));
        assert_eq!(decode_text(&[0x04a1, 0xb2c3], RegType::Hex(2)), "04a1b2c3");
        assert_eq!(decode_text(&[0, 0], RegType::Hex(2)), "");
    }
}
