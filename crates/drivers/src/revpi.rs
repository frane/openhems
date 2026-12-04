//! Revolution Pi digital outputs and inputs through the piControl process image.
//!
//! The process image is the character device `/dev/piControl0`. Where each variable lives
//! comes from the PiCtory configuration (`/etc/revpi/config.rsc`, older systems
//! `/opt/KUNBUS/config.rsc`): `Devices[]` with the device's byte `offset` and its `inp`,
//! `out` and `mem` maps, each entry `[name, default, bit length, byte offset in the device,
//! exported, index, comment, bit position]`. A bit's byte is the device offset plus the
//! entry's offset plus bit position / 8.
//!
//! Single bits are written with the `KB_SET_VALUE` ioctl (`0x4B10`, a struct of the u16
//! address, the u8 bit and the u8 value), so the driver does not overwrite the other bits
//! of the byte; reads take the byte at the address.

use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::os::unix::io::AsRawFd;
use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

const IMAGE: &str = "/dev/piControl0";
const CONFIGS: [&str; 2] = ["/etc/revpi/config.rsc", "/opt/KUNBUS/config.rsc"];
const KB_SET_VALUE: u64 = 0x4B10;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RevPiConfig {
    /// Output variable as named in PiCtory, e.g. `O_1`.
    pub output: String,
    /// Input variable reported as a contact, e.g. `I_1` (optional).
    #[serde(default)]
    pub input: Option<String>,
}

/// Where a variable lives: absolute byte and, for a single bit, its position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Location {
    pub byte: u16,
    pub bit: Option<u8>,
}

fn int(v: &Json) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

/// Looks a variable up in the PiCtory configuration.
pub fn locate(rsc: &Json, name: &str) -> Option<Location> {
    for dev in rsc.get("Devices")?.as_array()? {
        let base = int(dev.get("offset")?)?;
        for section in ["inp", "out", "mem"] {
            let Some(map) = dev.get(section).and_then(Json::as_object) else {
                continue;
            };
            for e in map.values() {
                let Some(e) = e.as_array() else { continue };
                if e.first().and_then(Json::as_str) != Some(name) {
                    continue;
                }
                let offset = int(e.get(3)?)?;
                let bit = e.get(7).and_then(int);
                let byte = base + offset + bit.map_or(0, |b| b / 8);
                return Some(Location {
                    byte: u16::try_from(byte).ok()?,
                    bit: bit.map(|b| (b % 8) as u8),
                });
            }
        }
    }
    None
}

/// The value of a variable from its byte.
pub fn value_of(byte: u8, loc: Location) -> bool {
    match loc.bit {
        Some(b) => byte >> b & 1 == 1,
        None => byte != 0,
    }
}

pub struct RevPi {
    cfg: RevPiConfig,
    image: Option<File>,
    output: Option<Location>,
    input: Option<Location>,
}

impl RevPi {
    pub fn new(cfg: RevPiConfig) -> Self {
        Self {
            cfg,
            image: None,
            output: None,
            input: None,
        }
    }

    fn read(&self, loc: Location) -> Result<bool> {
        let f = self
            .image
            .as_ref()
            .ok_or_else(|| Error::Connect("not connected".into()))?;
        let mut b = [0u8; 1];
        f.read_exact_at(&mut b, u64::from(loc.byte))
            .map_err(|e| Error::Device(format!("{IMAGE}: {e}")))?;
        Ok(value_of(b[0], loc))
    }

    fn write(&self, loc: Location, on: bool) -> Result<()> {
        let f = self
            .image
            .as_ref()
            .ok_or_else(|| Error::Connect("not connected".into()))?;
        match loc.bit {
            Some(bit) => {
                let [lo, hi] = loc.byte.to_le_bytes();
                let mut v = [lo, hi, bit, u8::from(on)];
                #[cfg(not(target_os = "linux"))]
                let r: i32 = {
                    let _ = (f, &mut v, KB_SET_VALUE);
                    return Err(Error::Unsupported("Revolution Pi needs Linux".into()));
                };
                // SAFETY: the buffer outlives the call and has the size the request reads.
                #[cfg(target_os = "linux")]
                let r = unsafe { libc::ioctl(f.as_raw_fd(), KB_SET_VALUE as _, v.as_mut_ptr()) };
                if r < 0 {
                    return Err(Error::Device(format!(
                        "{IMAGE}: {}",
                        std::io::Error::last_os_error()
                    )));
                }
            }
            None => f
                .write_all_at(&[u8::from(on)], u64::from(loc.byte))
                .map_err(|e| Error::Device(format!("{IMAGE}: {e}")))?,
        }
        Ok(())
    }
}

#[async_trait]
impl Driver for RevPi {
    fn describe(&self) -> DeviceDescription {
        let mut assets = vec![AssetDescription {
            key: "output".into(),
            kind: AssetKind::Load,
            capabilities: vec![
                Capability::Reads(Channel::SwitchState),
                Capability::Accepts(Control::Switch),
            ],
        }];
        if self.cfg.input.is_some() {
            assets.push(AssetDescription {
                key: "input".into(),
                kind: AssetKind::ControlInput,
                capabilities: vec![Capability::Reads(Channel::Contact)],
            });
        }
        DeviceDescription {
            vendor: "KUNBUS".into(),
            model: "Revolution Pi".into(),
            serial: None,
            firmware: None,
            assets,
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        let text = CONFIGS
            .iter()
            .find_map(|p| std::fs::read_to_string(p).ok())
            .ok_or_else(|| Error::Connect("no PiCtory configuration (config.rsc)".into()))?;
        let rsc: Json =
            serde_json::from_str(&text).map_err(|e| Error::Protocol(format!("config.rsc: {e}")))?;
        let find = |n: &str| {
            locate(&rsc, n.trim()).ok_or_else(|| Error::Config(format!("no variable `{n}` in config.rsc")))
        };
        self.output = Some(find(&self.cfg.output)?);
        self.input = match &self.cfg.input {
            Some(n) if !n.trim().is_empty() => Some(find(n)?),
            _ => None,
        };
        self.image = Some(
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(IMAGE)
                .map_err(|e| Error::Connect(format!("{IMAGE}: {e}")))?,
        );
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(l) = self.output {
            out.push(ChannelUpdate::new(
                "output",
                Channel::SwitchState,
                Value::Bool(self.read(l)?),
                now,
            ));
        }
        if let Some(l) = self.input {
            out.push(ChannelUpdate::new(
                "input",
                Channel::Contact,
                Value::Bool(self.read(l)?),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        match (c, v, self.output) {
            (Control::Switch, Value::Bool(on), Some(l)) => {
                self.write(l, *on)?;
                Ok(ApplyOutcome::Applied {
                    read_back: Some(Value::Bool(self.read(l)?)),
                })
            }
            _ => Err(Error::Unsupported(format!("{c}"))),
        }
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables() {
        let rsc = serde_json::json!({"Devices": [
            {"offset": 0, "inp": {"0": ["RevPiStatus", "0", "8", "0", true, "0000", "", ""]}},
            {"offset": 11, "inp": {"0": ["I_1", "0", "1", "0", true, "0000", "", "0"],
                                    "1": ["I_10", "0", "1", "0", true, "0009", "", "9"]},
             "out": {"0": ["O_1", "0", "1", "70", true, "0100", "", "0"],
                     "1": ["O_12", "0", "1", "70", true, "0111", "", "11"]}}
        ]});
        assert_eq!(
            locate(&rsc, "O_1"),
            Some(Location {
                byte: 81,
                bit: Some(0)
            })
        );
        assert_eq!(
            locate(&rsc, "O_12"),
            Some(Location {
                byte: 82,
                bit: Some(3)
            })
        );
        assert_eq!(
            locate(&rsc, "I_10"),
            Some(Location {
                byte: 12,
                bit: Some(1)
            })
        );
        assert_eq!(locate(&rsc, "RevPiStatus"), Some(Location { byte: 0, bit: None }));
        assert_eq!(locate(&rsc, "O_99"), None);
        assert!(value_of(
            0b1000,
            Location {
                byte: 0,
                bit: Some(3)
            }
        ));
        assert!(!value_of(
            0b1000,
            Location {
                byte: 0,
                bit: Some(2)
            }
        ));
    }
}
