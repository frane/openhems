//! Traffic capture: drivers record requests and responses as JSON lines, the simulator
//! replays them (requirements R-3.5).

use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    pub at: Timestamp,
    pub device: String,
    /// "tx" for requests, "rx" for responses.
    pub dir: String,
    /// Protocol-specific summary, e.g. `read holding 30003 x2` or the URL.
    pub what: String,
    /// Payload as hex or text.
    pub data: String,
}

/// A sink shared by drivers.
#[derive(Clone)]
pub struct Capture {
    out: Arc<Mutex<Box<dyn Write + Send>>>,
}

impl Capture {
    pub fn to_file(path: &Path) -> std::io::Result<Self> {
        let f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            out: Arc::new(Mutex::new(Box::new(std::io::BufWriter::new(f)))),
        })
    }

    pub fn to_writer(w: Box<dyn Write + Send>) -> Self {
        Self {
            out: Arc::new(Mutex::new(w)),
        }
    }

    pub fn record(&self, f: &Frame) {
        if let Ok(mut o) = self.out.lock() {
            let _ = serde_json::to_writer(&mut *o, f);
            let _ = o.write_all(b"\n");
            let _ = o.flush();
        }
    }
}

/// Reads a capture file.
pub fn read(path: &Path) -> std::io::Result<Vec<Frame>> {
    let s = std::fs::read_to_string(path)?;
    Ok(s.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect())
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn words_hex(words: &[u16]) -> String {
    words
        .iter()
        .map(|w| format!("{w:04x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_and_read() {
        let dir = std::env::temp_dir().join(format!("openhems-capture-{}", std::process::id()));
        let c = Capture::to_file(&dir).unwrap();
        let f = Frame {
            at: "2026-11-30T10:00:00Z".parse().unwrap(),
            device: "sim".into(),
            dir: "tx".into(),
            what: "read holding 30003 x2".into(),
            data: words_hex(&[1, 0xabcd]),
        };
        c.record(&f);
        drop(c);
        let back = read(&dir).unwrap();
        assert_eq!(back, vec![f]);
        std::fs::remove_file(dir).ok();
    }
}
