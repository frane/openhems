//! GPIO lines of the host (Raspberry Pi and other Linux boards): outputs as relays
//! (switchable loads, SG-Ready contacts via `sg_ready_relays`), inputs as contacts (the
//! grid operator's control box, ripple control receivers, off-grid signals).
//!
//! Uses the Linux GPIO character device (`/dev/gpiochipN`, uAPI v2). Lines are requested
//! once and held while OpenHEMS runs; on release outputs go back to their configured
//! idle level.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GpioConfig {
    /// Character device, e.g. `/dev/gpiochip0` (on a Raspberry Pi 5 the header is on
    /// `/dev/gpiochip4` or `gpiochip0` depending on the kernel).
    #[serde(default = "chip")]
    pub chip: String,
    #[serde(default)]
    pub outputs: Vec<Output>,
    #[serde(default)]
    pub inputs: Vec<Input>,
}

fn chip() -> String {
    "/dev/gpiochip0".into()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Output {
    pub key: String,
    /// Line offset on the chip (the BCM number on a Raspberry Pi).
    pub line: u32,
    /// The relay closes on a low level.
    #[serde(default)]
    pub active_low: bool,
    /// State on start and release.
    #[serde(default)]
    pub idle: bool,
    #[serde(default = "load")]
    pub kind: AssetKind,
}

fn load() -> AssetKind {
    AssetKind::Load
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputMeaning {
    /// Control contact (grid operator, ripple control).
    #[default]
    Contact,
    /// The site is off grid while the contact is closed.
    OffGrid,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Input {
    pub key: String,
    pub line: u32,
    #[serde(default)]
    pub active_low: bool,
    /// Enable the internal pull-up (contacts to ground).
    #[serde(default)]
    pub pull_up: bool,
    #[serde(default)]
    pub meaning: InputMeaning,
}

pub struct Gpio {
    cfg: GpioConfig,
    out: Option<sys::Lines>,
    inp: Option<sys::Lines>,
    state: Vec<bool>,
}

impl Gpio {
    pub fn new(cfg: GpioConfig) -> Self {
        let state = cfg.outputs.iter().map(|o| o.idle).collect();
        Self {
            cfg,
            out: None,
            inp: None,
            state,
        }
    }

    fn write_all(&mut self) -> Result<()> {
        let Some(l) = &self.out else {
            return Err(Error::Connect("GPIO not open".into()));
        };
        l.set(&self.state)
    }
}

#[async_trait]
impl Driver for Gpio {
    fn describe(&self) -> DeviceDescription {
        let mut assets: Vec<AssetDescription> = self
            .cfg
            .outputs
            .iter()
            .map(|o| AssetDescription {
                key: o.key.clone(),
                kind: o.kind,
                capabilities: vec![
                    Capability::Reads(Channel::SwitchState),
                    Capability::Accepts(Control::Switch),
                ],
            })
            .collect();
        assets.extend(self.cfg.inputs.iter().map(|i| AssetDescription {
            key: i.key.clone(),
            kind: AssetKind::ControlInput,
            capabilities: vec![Capability::Reads(match i.meaning {
                InputMeaning::Contact => Channel::Contact,
                InputMeaning::OffGrid => Channel::OffGrid,
            })],
        }));
        DeviceDescription {
            vendor: "GPIO".into(),
            model: self.cfg.chip.clone(),
            serial: None,
            firmware: None,
            assets,
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_millis(500)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        if !self.cfg.outputs.is_empty() {
            let lines: Vec<(u32, bool, bool)> = self
                .cfg
                .outputs
                .iter()
                .map(|o| (o.line, o.active_low, false))
                .collect();
            self.out = Some(sys::Lines::request(&self.cfg.chip, &lines, true, &self.state)?);
        }
        if !self.cfg.inputs.is_empty() {
            let lines: Vec<(u32, bool, bool)> = self
                .cfg
                .inputs
                .iter()
                .map(|i| (i.line, i.active_low, i.pull_up))
                .collect();
            self.inp = Some(sys::Lines::request(&self.cfg.chip, &lines, false, &[])?);
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(l) = &self.out {
            let v = l.get()?;
            for (o, s) in self.cfg.outputs.iter().zip(v) {
                out.push(ChannelUpdate::new(
                    &o.key,
                    Channel::SwitchState,
                    Value::Bool(s),
                    now,
                ));
            }
        }
        if let Some(l) = &self.inp {
            let v = l.get()?;
            for (i, s) in self.cfg.inputs.iter().zip(v) {
                let ch = match i.meaning {
                    InputMeaning::Contact => Channel::Contact,
                    InputMeaning::OffGrid => Channel::OffGrid,
                };
                out.push(ChannelUpdate::new(&i.key, ch, Value::Bool(s), now));
            }
        }
        Ok(out)
    }

    async fn apply(
        &mut self,
        _cx: &DriverCx,
        asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        let (Control::Switch, Value::Bool(on)) = (control, value) else {
            return Err(Error::Unsupported(format!("{control} on GPIO")));
        };
        let Some(i) = self.cfg.outputs.iter().position(|o| o.key == asset) else {
            return Err(Error::Unsupported(format!("no GPIO output {asset}")));
        };
        self.state[i] = *on;
        self.write_all()?;
        let rb = self
            .out
            .as_ref()
            .map(|l| l.get())
            .transpose()?
            .and_then(|v| v.get(i).copied());
        Ok(openhems_driver::outcome(value, rb.map(Value::Bool), 0.0))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        self.state = self.cfg.outputs.iter().map(|o| o.idle).collect();
        if self.out.is_some() {
            self.write_all()?;
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
pub(crate) mod sys {
    //! GPIO uAPI v2 (linux/gpio.h).
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    use openhems_driver::{Error, Result};

    const LINES_MAX: usize = 64;
    const NUM_ATTRS_MAX: usize = 10;
    const FLAG_ACTIVE_LOW: u64 = 1 << 1;
    const FLAG_INPUT: u64 = 1 << 2;
    const FLAG_OUTPUT: u64 = 1 << 3;
    const FLAG_BIAS_PULL_UP: u64 = 1 << 8;
    const ATTR_ID_OUTPUT_VALUES: u32 = 2;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct LineAttribute {
        id: u32,
        padding: u32,
        value: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct ConfigAttribute {
        attr: LineAttribute,
        mask: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct LineConfig {
        flags: u64,
        num_attrs: u32,
        padding: [u32; 5],
        attrs: [ConfigAttribute; NUM_ATTRS_MAX],
    }

    #[repr(C)]
    struct LineRequest {
        offsets: [u32; LINES_MAX],
        consumer: [u8; 32],
        config: LineConfig,
        num_lines: u32,
        event_buffer_size: u32,
        padding: [u32; 5],
        fd: i32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct LineValues {
        bits: u64,
        mask: u64,
    }

    const fn iowr(nr: u64, size: usize) -> u64 {
        (3 << 30) | ((size as u64) << 16) | (0xB4 << 8) | nr
    }
    const GET_LINE: u64 = iowr(0x07, std::mem::size_of::<LineRequest>());
    const GET_VALUES: u64 = iowr(0x0E, std::mem::size_of::<LineValues>());
    const SET_VALUES: u64 = iowr(0x0F, std::mem::size_of::<LineValues>());

    const _: () = assert!(std::mem::size_of::<LineRequest>() == 592);
    const _: () = assert!(std::mem::size_of::<LineValues>() == 16);

    pub struct Lines {
        fd: OwnedFd,
        n: usize,
    }

    fn os(what: &str) -> Error {
        Error::Connect(format!("GPIO {what}: {}", std::io::Error::last_os_error()))
    }

    impl Lines {
        /// `lines`: (offset, active low, pull-up).
        pub fn request(
            chip: &str,
            lines: &[(u32, bool, bool)],
            output: bool,
            initial: &[bool],
        ) -> Result<Self> {
            if lines.len() > LINES_MAX {
                return Err(Error::Config("at most 64 GPIO lines per direction".into()));
            }
            let chip = std::fs::File::open(chip).map_err(|e| Error::Connect(format!("{chip}: {e}")))?;
            // SAFETY: plain-old-data struct; zero is a valid bit pattern for every field.
            let mut req: LineRequest = unsafe { std::mem::zeroed() };
            for (i, (off, _, _)) in lines.iter().enumerate() {
                req.offsets[i] = *off;
            }
            let name = b"openhems";
            req.consumer[..name.len()].copy_from_slice(name);
            req.num_lines = lines.len() as u32;
            req.config.flags = if output { FLAG_OUTPUT } else { FLAG_INPUT };
            // Per-line flags for active-low and pull-up, output values as an attribute.
            let mut attrs = 0usize;
            let mut add = |flags: u64, mask: u64, id: u32| {
                if mask != 0 && attrs < NUM_ATTRS_MAX {
                    req.config.attrs[attrs] = ConfigAttribute {
                        attr: LineAttribute {
                            id,
                            padding: 0,
                            value: flags,
                        },
                        mask,
                    };
                    attrs += 1;
                }
            };
            let base = if output { FLAG_OUTPUT } else { FLAG_INPUT };
            for (al, pu) in [(true, false), (false, true), (true, true)] {
                let mask = lines
                    .iter()
                    .enumerate()
                    .filter(|(_, l)| l.1 == al && l.2 == pu)
                    .fold(0u64, |m, (i, _)| m | (1 << i));
                let flags = base
                    | if al { FLAG_ACTIVE_LOW } else { 0 }
                    | if pu && !output { FLAG_BIAS_PULL_UP } else { 0 };
                add(flags, mask, 1);
            }
            if output {
                let bits = initial
                    .iter()
                    .enumerate()
                    .fold(0u64, |b, (i, v)| b | (u64::from(*v) << i));
                add(bits, (1u64 << lines.len()) - 1, ATTR_ID_OUTPUT_VALUES);
            }
            req.config.num_attrs = attrs as u32;
            // SAFETY: the request struct matches the kernel's layout (size asserted above).
            let r = unsafe { libc::ioctl(chip.as_raw_fd(), GET_LINE as _, &mut req as *mut LineRequest) };
            if r < 0 || req.fd < 0 {
                return Err(os("request"));
            }
            // SAFETY: the kernel returned a fresh file descriptor we now own.
            let fd = unsafe { OwnedFd::from_raw_fd(req.fd) };
            Ok(Self { fd, n: lines.len() })
        }

        fn mask(&self) -> u64 {
            if self.n == 64 {
                u64::MAX
            } else {
                (1u64 << self.n) - 1
            }
        }

        pub fn get(&self) -> Result<Vec<bool>> {
            let mut v = LineValues {
                bits: 0,
                mask: self.mask(),
            };
            // SAFETY: LineValues matches struct gpio_v2_line_values.
            let r = unsafe { libc::ioctl(self.fd.as_raw_fd(), GET_VALUES as _, &mut v as *mut LineValues) };
            if r < 0 {
                return Err(os("read"));
            }
            Ok((0..self.n).map(|i| v.bits & (1 << i) != 0).collect())
        }

        pub fn set(&self, values: &[bool]) -> Result<()> {
            let bits = values
                .iter()
                .enumerate()
                .fold(0u64, |b, (i, v)| b | (u64::from(*v) << i));
            let mut v = LineValues {
                bits,
                mask: self.mask(),
            };
            // SAFETY: LineValues matches struct gpio_v2_line_values.
            let r = unsafe { libc::ioctl(self.fd.as_raw_fd(), SET_VALUES as _, &mut v as *mut LineValues) };
            if r < 0 {
                return Err(os("write"));
            }
            Ok(())
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) mod sys {
    use openhems_driver::{Error, Result};

    pub struct Lines;

    impl Lines {
        pub fn request(_: &str, _: &[(u32, bool, bool)], _: bool, _: &[bool]) -> Result<Self> {
            Err(Error::Unsupported("GPIO needs Linux".into()))
        }
        pub fn get(&self) -> Result<Vec<bool>> {
            Err(Error::Unsupported("GPIO needs Linux".into()))
        }
        pub fn set(&self, _: &[bool]) -> Result<()> {
            Err(Error::Unsupported("GPIO needs Linux".into()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_lines() {
        let g = Gpio::new(GpioConfig {
            chip: chip(),
            outputs: vec![Output {
                key: "sg1".into(),
                line: 17,
                active_low: true,
                idle: false,
                kind: AssetKind::Load,
            }],
            inputs: vec![Input {
                key: "box".into(),
                line: 27,
                active_low: false,
                pull_up: true,
                meaning: InputMeaning::Contact,
            }],
        });
        let d = g.describe();
        assert_eq!(d.assets.len(), 2);
        assert!(
            d.asset("sg1")
                .unwrap()
                .capabilities
                .contains(&Capability::Accepts(Control::Switch))
        );
        assert_eq!(d.asset("box").unwrap().kind, AssetKind::ControlInput);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn missing_chip_is_a_connection_error() {
        let r = sys::Lines::request("/dev/does-not-exist", &[(1, false, false)], true, &[false]);
        assert!(matches!(r, Err(Error::Connect(_))));
    }
}
