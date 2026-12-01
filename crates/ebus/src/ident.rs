//! Device identification: service `07 04` to a slave answers manufacturer, device id
//! (five ASCII characters), software and hardware version.

use crate::telegram::Request;
use crate::types::bcd;
use crate::{Error, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub manufacturer: u8,
    pub device: String,
    pub software: String,
    pub hardware: String,
}

impl Identity {
    pub fn manufacturer_name(&self) -> Option<&'static str> {
        manufacturer(self.manufacturer)
    }
}

/// Names of manufacturer codes.
pub fn manufacturer(code: u8) -> Option<&'static str> {
    Some(match code {
        0xB5 => "Vaillant",
        0x19 => "Wolf",
        _ => return None,
    })
}

pub fn request(source: u8, dest: u8) -> Result<Request> {
    Request::new(source, dest, 0x07, 0x04, &[])
}

fn version(b: &[u8]) -> String {
    match (bcd(b[0]), bcd(b[1])) {
        (Some(h), Some(l)) => format!("{h}.{l:02}"),
        _ => format!("{:02x}{:02x}", b[0], b[1]),
    }
}

pub fn parse(data: &[u8]) -> Result<Identity> {
    if data.len() < 10 {
        return Err(Error::Short);
    }
    Ok(Identity {
        manufacturer: data[0],
        device: data[1..6]
            .iter()
            .map(|&c| if c.is_ascii_graphic() { c as char } else { ' ' })
            .collect::<String>()
            .trim()
            .to_owned(),
        software: version(&data[6..8]),
        hardware: version(&data[8..10]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_identity() {
        let id = parse(&[0xB5, b'B', b'A', b'I', b'0', b'0', 0x01, 0x23, 0x74, 0x03]).unwrap();
        assert_eq!(id.manufacturer_name(), Some("Vaillant"));
        assert_eq!(id.device, "BAI00");
        assert_eq!(id.software, "1.23");
        assert_eq!(id.hardware, "74.03");
    }
}
