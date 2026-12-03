//! CyberPower switched PDUs over SNMP v1/v2c.
//!
//! The ePDU branch `1.3.6.1.4.1.3808.1.1.3`: load status `.2.3.1.1.<column>.1` with 7 real
//! power (W) and 10 energy (0.1 kWh); outlet status `.3.5.1.1.4.<outlet>` (1 on, 2 off);
//! outlet command `.3.3.1.1.4.<outlet>` (1 on, 2 off).

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power};
use serde::{Deserialize, Serialize};

use crate::snmp::Agent;

const LOAD: &str = "1.3.6.1.4.1.3808.1.1.3.2.3.1.1";
const OUTLET_STATUS: &str = "1.3.6.1.4.1.3808.1.1.3.3.5.1.1.4";
const OUTLET_COMMAND: &str = "1.3.6.1.4.1.3808.1.1.3.3.3.1.1.4";
const MODEL: &str = "1.3.6.1.4.1.3808.1.1.3.1.5.0";
const SERIAL: &str = "1.3.6.1.4.1.3808.1.1.3.1.6.0";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CyberpowerPduConfig {
    pub host: String,
    #[serde(default = "private")]
    pub community: String,
    #[serde(default = "snmp_port")]
    pub port: u16,
    /// `v2c` or `v1`.
    #[serde(default = "v2c")]
    pub snmp_version: String,
    /// The outlet to switch (1 …); the whole PDU only when empty.
    #[serde(default)]
    pub outlet: Option<u32>,
}

fn private() -> String {
    "private".into()
}

fn snmp_port() -> u16 {
    161
}

fn v2c() -> String {
    "v2c".into()
}

pub struct CyberpowerPdu {
    cfg: CyberpowerPduConfig,
    agent: Agent,
    model: Option<String>,
    serial: Option<String>,
}

impl CyberpowerPdu {
    pub fn new(cfg: CyberpowerPduConfig) -> Self {
        let agent = Agent {
            host: cfg.host.clone(),
            port: cfg.port,
            community: cfg.community.clone(),
            version: if cfg.snmp_version.trim().eq_ignore_ascii_case("v1") {
                0
            } else {
                1
            },
        };
        Self {
            cfg,
            agent,
            model: None,
            serial: None,
        }
    }

    fn outlet(&self) -> Option<u32> {
        self.cfg.outlet.filter(|o| *o > 0)
    }
}

#[async_trait]
impl Driver for CyberpowerPdu {
    fn describe(&self) -> DeviceDescription {
        let mut capabilities = vec![
            Capability::Reads(Channel::Power),
            Capability::Reads(Channel::EnergyIn),
        ];
        if self.outlet().is_some() {
            capabilities.push(Capability::Reads(Channel::SwitchState));
            capabilities.push(Capability::Accepts(Control::Switch));
        }
        DeviceDescription {
            vendor: "CyberPower".into(),
            model: self.model.clone().unwrap_or_else(|| "Switched PDU".into()),
            serial: self.serial.clone(),
            firmware: None,
            assets: vec![AssetDescription {
                key: "pdu".into(),
                kind: AssetKind::Load,
                capabilities,
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(30)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        let v = self.agent.get(&[MODEL, SERIAL]).await?;
        self.model = v.first().and_then(|x| x.as_text()).filter(|s| !s.is_empty());
        self.serial = v.get(1).and_then(|x| x.as_text()).filter(|s| !s.is_empty());
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let power = format!("{LOAD}.7.1");
        let energy = format!("{LOAD}.10.1");
        let status = self.outlet().map(|o| format!("{OUTLET_STATUS}.{o}"));
        let mut oids = vec![power.as_str(), energy.as_str()];
        if let Some(s) = &status {
            oids.push(s);
        }
        let v = self.agent.get(&oids).await?;
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(p) = v.first().and_then(|x| x.as_f64()) {
            out.push(ChannelUpdate::new(
                "pdu",
                Channel::Power,
                Value::Power(Power::watts(p)),
                now,
            ));
        }
        if let Some(e) = v.get(1).and_then(|x| x.as_f64()) {
            out.push(ChannelUpdate::new(
                "pdu",
                Channel::EnergyIn,
                Value::Energy(Energy::wh(e * 100.0)),
                now,
            ));
        }
        if status.is_some()
            && let Some(s) = v.get(2).and_then(|x| x.as_f64())
        {
            out.push(ChannelUpdate::new(
                "pdu",
                Channel::SwitchState,
                Value::Bool(s == 1.0),
                now,
            ));
        }
        if out.is_empty() {
            return Err(Error::Protocol("CyberPower: the PDU answered no values".into()));
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let (Control::Switch, Some(o)) = (c, self.outlet()) else {
            return Err(Error::Unsupported(format!("{c}")));
        };
        let on = v.as_bool().unwrap_or(false);
        self.agent
            .set_int(&format!("{OUTLET_COMMAND}.{o}"), if on { 1 } else { 2 })
            .await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}
