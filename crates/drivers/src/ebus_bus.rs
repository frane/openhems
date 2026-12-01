//! Heating systems on eBUS, through an enhanced adapter (network or USB) or an existing
//! ebusd. Which values to read and write is configured as message definitions.

use async_trait::async_trait;
use ebus::message::{Field, Message};
use ebus::types::Kind;
use ebus::{Request, Response};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power, Temperature};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Adapter {
    /// Enhanced adapter over TCP (`host:port`).
    Tcp,
    /// Enhanced adapter on a serial port (`/dev/ttyUSB0`).
    Serial,
    /// A running ebusd (`host:port`, usually 8888).
    Ebusd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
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

impl From<FieldType> for Kind {
    fn from(t: FieldType) -> Self {
        match t {
            FieldType::Bcd => Kind::Bcd,
            FieldType::Data1b => Kind::Data1b,
            FieldType::Data1c => Kind::Data1c,
            FieldType::Data2b => Kind::Data2b,
            FieldType::Data2c => Kind::Data2c,
            FieldType::Uchar => Kind::Uchar,
            FieldType::Schar => Kind::Schar,
            FieldType::Word => Kind::Word,
            FieldType::Sint => Kind::Sint,
            FieldType::Ulong => Kind::Ulong,
            FieldType::Float => Kind::Float,
        }
    }
}

fn one() -> f64 {
    1.0
}

/// One message: destination, command and the field of interest.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MessageDef {
    pub dest: u8,
    pub primary: u8,
    pub secondary: u8,
    #[serde(default)]
    pub request: Vec<u8>,
    #[serde(default)]
    pub offset: usize,
    #[serde(rename = "type")]
    pub ty: FieldType,
    #[serde(default = "one")]
    pub factor: f64,
}

impl MessageDef {
    fn message(&self) -> Message {
        Message {
            name: String::new(),
            dest: self.dest,
            primary: self.primary,
            secondary: self.secondary,
            request: self.request.clone(),
            fields: vec![Field {
                name: "v".into(),
                offset: self.offset,
                kind: self.ty.into(),
                factor: self.factor,
            }],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EbusRead {
    #[serde(flatten)]
    pub channel: Channel,
    #[serde(flatten)]
    pub message: MessageDef,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EbusControl {
    #[serde(flatten)]
    pub control: Control,
    #[serde(flatten)]
    pub message: MessageDef,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EbusConfig {
    pub adapter: Adapter,
    /// `host:port` or serial device.
    pub address: String,
    /// Our master address on the bus.
    #[serde(default = "source")]
    pub source: u8,
    #[serde(default = "heat_pump")]
    pub kind: AssetKind,
    #[serde(default)]
    pub read: Vec<EbusRead>,
    #[serde(default)]
    pub control: Vec<EbusControl>,
}

fn source() -> u8 {
    0x31
}
fn heat_pump() -> AssetKind {
    AssetKind::HeatPump
}

enum Link {
    Tcp(ebus::client::EnhancedClient<tokio::net::TcpStream>),
    Serial(ebus::client::EnhancedClient<tokio_serial::SerialStream>),
    Ebusd(ebus::ebusd::Ebusd),
}

impl Link {
    async fn transact(&mut self, r: &Request) -> ebus::Result<Option<Response>> {
        match self {
            Self::Tcp(c) => c.transact(r).await,
            Self::Serial(c) => c.transact(r).await,
            Self::Ebusd(c) => c.transact(r).await,
        }
    }
}

pub struct EbusBus {
    cfg: EbusConfig,
    link: Option<Link>,
}

fn bus_err(e: ebus::Error) -> Error {
    match e {
        ebus::Error::Timeout => Error::Timeout,
        ebus::Error::Io(e) => Error::Connect(e.to_string()),
        e => Error::Protocol(e.to_string()),
    }
}

impl EbusBus {
    pub fn new(cfg: EbusConfig) -> Self {
        Self { cfg, link: None }
    }

    async fn link(&mut self) -> Result<&mut Link> {
        if self.link.is_none() {
            let a = &self.cfg.address;
            self.link = Some(match self.cfg.adapter {
                Adapter::Tcp => Link::Tcp(ebus::client::tcp(a).await.map_err(bus_err)?),
                Adapter::Serial => Link::Serial(ebus::client::serial(a).await.map_err(bus_err)?),
                Adapter::Ebusd => Link::Ebusd(ebus::ebusd::Ebusd::connect(a).await.map_err(bus_err)?),
            });
        }
        Ok(self.link.as_mut().expect("set above"))
    }

    async fn transact(&mut self, r: &Request) -> Result<Option<Response>> {
        let res = self.link().await?.transact(r).await;
        if matches!(res, Err(ebus::Error::Io(_)) | Err(ebus::Error::Adapter(_))) {
            self.link = None;
        }
        res.map_err(bus_err)
    }

    fn key(&self) -> &'static str {
        match self.cfg.kind {
            AssetKind::HeatPump => "heat_pump",
            _ => "heater",
        }
    }
}

fn value_for(ch: Channel, x: f64) -> Value {
    match ch {
        Channel::Power | Channel::PhasePower(_) => Value::Power(Power::watts(x)),
        Channel::EnergyIn | Channel::EnergyOut => Value::Energy(Energy::wh(x)),
        Channel::Temperature(_) => Value::Temperature(Temperature::celsius(x)),
        Channel::Active | Channel::SwitchState => Value::Bool(x != 0.0),
        _ => Value::Number(x),
    }
}

#[async_trait]
impl Driver for EbusBus {
    fn describe(&self) -> DeviceDescription {
        let mut caps: Vec<Capability> = self
            .cfg
            .read
            .iter()
            .map(|r| Capability::Reads(r.channel))
            .collect();
        caps.extend(self.cfg.control.iter().map(|c| Capability::Accepts(c.control)));
        DeviceDescription {
            vendor: "eBUS".into(),
            model: "heating system".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: self.key().into(),
                kind: self.cfg.kind,
                capabilities: caps,
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.link().await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        let key = self.key();
        let mut out = Vec::new();
        for r in self.cfg.read.clone() {
            let m = r.message.message();
            let req = m.read(self.cfg.source).map_err(bus_err)?;
            match self.transact(&req).await {
                Ok(Some(resp)) => {
                    if let Some((_, v)) = m.decode(&resp).into_iter().next() {
                        out.push(ChannelUpdate::new(key, r.channel, value_for(r.channel, v), now));
                    }
                }
                Ok(None) => {}
                // One failed message (busy bus, lost arbitration) does not fail the device.
                Err(Error::Protocol(e)) => tracing::debug!("eBUS {}: {e}", r.channel),
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    async fn apply(
        &mut self,
        _cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        let def = self
            .cfg
            .control
            .iter()
            .find(|c| c.control == control)
            .cloned()
            .ok_or_else(|| Error::Unsupported(format!("{control}")))?;
        let mut x = match value {
            Value::Temperature(t) => t.c(),
            v => v.as_f64().ok_or_else(|| Error::Unsupported(format!("{value}")))?,
        };
        if let Some(m) = def.min {
            x = x.max(m);
        }
        if let Some(m) = def.max {
            x = x.min(m);
        }
        let req = def
            .message
            .message()
            .write(self.cfg.source, "v", x)
            .map_err(bus_err)?;
        self.transact(&req).await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}
