//! Message definitions: which request to send and how to read the fields of the answer.
//! Definitions are data (e.g. loaded from TOML by an application); the crate ships none
//! for specific manufacturers.

use crate::telegram::{Request, Response};
use crate::types::Kind;
use crate::{Error, Result};

/// A field in a response (or in the data of a write).
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub name: String,
    /// Byte offset in the data.
    pub offset: usize,
    pub kind: Kind,
    /// Multiplied after decoding (e.g. 0.1).
    pub factor: f64,
}

/// A readable or writable message.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub name: String,
    /// Destination address of the device (slave address for reads).
    pub dest: u8,
    pub primary: u8,
    pub secondary: u8,
    /// Fixed request bytes (e.g. a register id) before any value.
    pub request: Vec<u8>,
    pub fields: Vec<Field>,
}

impl Message {
    /// The request reading this message.
    pub fn read(&self, source: u8) -> Result<Request> {
        Request::new(source, self.dest, self.primary, self.secondary, &self.request)
    }

    /// Decodes all fields of an answer; missing or "not available" fields are left out.
    pub fn decode(&self, r: &Response) -> Vec<(String, f64)> {
        self.fields
            .iter()
            .filter_map(|f| {
                f.kind
                    .decode(&r.data, f.offset)
                    .map(|v| (f.name.clone(), v * f.factor))
            })
            .collect()
    }

    /// The request writing `value` into the field `name` (appended after the fixed bytes).
    pub fn write(&self, source: u8, name: &str, value: f64) -> Result<Request> {
        let f = self
            .fields
            .iter()
            .find(|f| f.name == name)
            .ok_or(Error::Range("unknown field"))?;
        let mut data = self.request.clone();
        let raw = if f.factor == 0.0 { value } else { value / f.factor };
        data.extend(f.kind.encode(raw)?);
        Request::new(source, self.dest, self.primary, self.secondary, &data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_and_write() {
        let m = Message {
            name: "flow".into(),
            dest: 0x08,
            primary: 0xB5,
            secondary: 0x09,
            request: vec![0x0D, 0x01, 0x00],
            fields: vec![Field {
                name: "temp".into(),
                offset: 0,
                kind: Kind::Data2c,
                factor: 1.0,
            }],
        };
        let r = m.read(0x31).unwrap();
        assert_eq!(r.data, [0x0D, 0x01, 0x00]);
        let got = m.decode(&Response {
            data: vec![0x40, 0x01],
        });
        assert_eq!(got, vec![("temp".to_owned(), 20.0)]);
        let w = m.write(0x31, "temp", 20.0).unwrap();
        assert_eq!(w.data, [0x0D, 0x01, 0x00, 0x40, 0x01]);
    }
}
