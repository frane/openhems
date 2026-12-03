//! NRGkick (first generation) over Bluetooth LE through BlueZ on Linux.
//!
//! The charger is found by its address, paired without input and trusted, then read and
//! written through GATT characteristics. All values are big-endian:
//!
//! - info `8f75bba0-…`: current (i8), kWh per 100 km (i16), amount per kWh (i8), RCD
//!   enabled, error code, efficiency, charging active, pause charging, maximum current,
//!   BLE transmit power (i8 each), 2 bytes padding.
//! - energy `0379e580-…`: total energy in Wh (u32), the last three charges (u32 each),
//!   energy limit (u16), 1 byte padding.
//! - power `fd005380-…`: total, L1, L2, L3, peak power in 10 W (u16 each), frequency (u16),
//!   temperature (i16), range (u16), costs (u16), control pilot state (i8: 4 = A, 3 = B,
//!   2 = C).
//! - voltage and current `171bad00-…`: L1–L3 voltage in 0.1 V and current in 0.01 A
//!   (u16 each), 2 bytes padding.
//! - settings `14b3afc0-…` (write): PIN (u16), current (u8), energy limit (u16, 19997 =
//!   none), kWh per 100 km (u16), amount per kWh (u8), 2 bytes padding, efficiency (u8),
//!   pause (u8), BLE transmit power (i8), 5 bytes padding.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Phase, Value};
use openhems_units::{Current, Energy, Power};
use serde::{Deserialize, Serialize};

pub const INFO: &str = "8f75bba0-c903-11e4-9fe8-0002a5d6b15d";
pub const ENERGY: &str = "0379e580-ad1b-11e4-8bdd-0002a5d6b15d";
pub const POWER: &str = "fd005380-b065-11e4-9ce2-0002a5d6b15d";
pub const VOLTAGE_CURRENT: &str = "171bad00-b066-11e4-aeda-0002a5d6b15d";
pub const SETTINGS: &str = "14b3afc0-ad1b-11e4-baab-0002a5d6b15d";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NrgkickBleConfig {
    /// Bluetooth address, e.g. `AA:BB:CC:DD:EE:FF`.
    pub mac: String,
    /// PIN printed on the charger (needed for changes).
    pub pin: String,
    /// Bluetooth adapter.
    #[serde(default = "hci0")]
    pub adapter: String,
}

fn hci0() -> String {
    "hci0".into()
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Info {
    pub kwh_per_100: i16,
    pub amount_per_kwh: i8,
    pub efficiency: i8,
    pub charging_active: bool,
    pub pause_charging: bool,
    pub ble_power: i8,
}

fn be16(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*b.get(i)?, *b.get(i + 1)?]))
}

pub fn parse_info(b: &[u8]) -> Option<Info> {
    Some(Info {
        kwh_per_100: be16(b, 1)? as i16,
        amount_per_kwh: *b.get(3)? as i8,
        efficiency: *b.get(6)? as i8,
        charging_active: *b.get(7)? == 1,
        pause_charging: *b.get(8)? == 1,
        ble_power: *b.get(10)? as i8,
    })
}

pub fn settings(pin: u16, current: u8, pause: bool, info: &Info) -> Vec<u8> {
    let mut v = Vec::with_capacity(18);
    v.extend(pin.to_be_bytes());
    v.push(current);
    v.extend(19_997u16.to_be_bytes());
    v.extend((info.kwh_per_100 as u16).to_be_bytes());
    v.push(info.amount_per_kwh as u8);
    v.extend([0, 0]);
    v.push(info.efficiency as u8);
    v.push(u8::from(pause));
    v.push(info.ble_power as u8);
    v.extend([0; 5]);
    v
}

/// Channel updates from the power, energy and voltage/current characteristics.
pub fn updates(
    power: &[u8],
    energy: Option<&[u8]>,
    vc: Option<&[u8]>,
    now: jiff::Timestamp,
) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("charger", c, v, now));
    if let Some(p) = be16(power, 0) {
        push(Channel::Power, Value::Power(Power::watts(f64::from(p) * 10.0)));
    }
    if let Some(cp) = power.get(18).map(|x| *x as i8) {
        let (conn, active, letter) = match cp {
            2 => (true, true, "C"),
            3 => (true, false, "B"),
            _ => (false, false, "A"),
        };
        push(Channel::Status, Value::Text(letter.into()));
        push(Channel::VehicleConnected, Value::Bool(conn));
        push(Channel::Active, Value::Bool(active));
    }
    if let Some(e) = energy.and_then(|e| e.get(0..4)) {
        let wh = u32::from_be_bytes([e[0], e[1], e[2], e[3]]);
        push(Channel::EnergyIn, Value::Energy(Energy::wh(f64::from(wh))));
    }
    if let Some(vc) = vc {
        for (i, ph) in Phase::ALL.iter().enumerate() {
            if let Some(u) = be16(vc, i * 2) {
                push(Channel::PhaseVoltage(*ph), Value::Number(f64::from(u) / 10.0));
            }
            if let Some(a) = be16(vc, 6 + i * 2) {
                push(
                    Channel::PhaseCurrent(*ph),
                    Value::Current(Current::amps(f64::from(a) / 100.0)),
                );
            }
        }
    }
    out
}

pub struct NrgkickBle {
    cfg: NrgkickBleConfig,
    pin: u16,
    current: u8,
    pause: bool,
    #[cfg(target_os = "linux")]
    link: Option<bluez::Link>,
}

impl NrgkickBle {
    pub fn new(cfg: NrgkickBleConfig) -> Result<Self> {
        let pin = cfg
            .pin
            .trim()
            .parse()
            .map_err(|_| Error::Config(format!("invalid PIN `{}`", cfg.pin)))?;
        Ok(Self {
            cfg,
            pin,
            current: 6,
            pause: true,
            #[cfg(target_os = "linux")]
            link: None,
        })
    }

    #[cfg(target_os = "linux")]
    async fn link(&mut self) -> Result<&bluez::Link> {
        if self.link.is_none() {
            self.link = Some(bluez::Link::open(&self.cfg.adapter, &self.cfg.mac).await?);
        }
        self.link.as_ref().ok_or(Error::Timeout)
    }

    #[cfg(target_os = "linux")]
    async fn read(&mut self, uuid: &str) -> Result<Vec<u8>> {
        // The charger answers slowly; keep requests apart.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let r = self.link().await?.read(uuid).await;
        if r.is_err() {
            self.link = None;
        }
        r
    }

    #[cfg(target_os = "linux")]
    async fn write_settings(&mut self) -> Result<()> {
        let info = parse_info(&self.read(INFO).await?).ok_or_else(|| Error::Protocol("short info".into()))?;
        let data = settings(self.pin, self.current, self.pause, &info);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let r = self.link().await?.write(SETTINGS, data).await;
        if r.is_err() {
            self.link = None;
        }
        r
    }

    #[cfg(not(target_os = "linux"))]
    async fn read(&mut self, _uuid: &str) -> Result<Vec<u8>> {
        Err(Error::Unsupported("Bluetooth needs Linux with BlueZ".into()))
    }

    #[cfg(not(target_os = "linux"))]
    async fn write_settings(&mut self) -> Result<()> {
        Err(Error::Unsupported("Bluetooth needs Linux with BlueZ".into()))
    }
}

#[async_trait]
impl Driver for NrgkickBle {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "NRGkick".into(),
            model: "NRGkick (Bluetooth)".into(),
            serial: Some(self.cfg.mac.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "charger".into(),
                kind: AssetKind::Wallbox,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::EnergyIn),
                    Capability::Reads(Channel::VehicleConnected),
                    Capability::Reads(Channel::Active),
                    Capability::Accepts(Control::CurrentLimit),
                ],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.read(INFO).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let power = self.read(POWER).await?;
        let energy = self.read(ENERGY).await.ok();
        let vc = self.read(VOLTAGE_CURRENT).await.ok();
        Ok(updates(&power, energy.as_deref(), vc.as_deref(), cx.now()))
    }

    async fn apply(
        &mut self,
        _cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        match control {
            Control::CurrentLimit => {
                let a = value.as_current().map_or(0.0, |c| c.a());
                if a < 6.0 {
                    self.pause = true;
                } else {
                    self.pause = false;
                    self.current = a.round().clamp(6.0, 32.0) as u8;
                }
                self.write_settings().await?;
                Ok(ApplyOutcome::Applied { read_back: None })
            }
            c => Err(Error::Unsupported(format!("{c}"))),
        }
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        // Leave the charger paused when OpenHEMS stops controlling it.
        self.pause = true;
        let _ = self.write_settings().await;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
pub(crate) mod bluez {
    //! The few BlueZ D-Bus calls needed: discovery, pairing without input, GATT read, write
    //! and request/notification exchanges.

    use std::collections::HashMap;
    use std::time::Duration;

    use openhems_driver::{Error, Result};
    use zbus::zvariant::{ObjectPath, OwnedObjectPath, Value};

    const AGENT: &str = "/org/openhems/nrgkick_agent";

    fn err(e: impl std::fmt::Display) -> Error {
        Error::Connect(format!("bluetooth: {e}"))
    }

    /// Accepts pairing without a PIN prompt (the charger has no display).
    struct Agent;

    #[zbus::interface(name = "org.bluez.Agent1")]
    impl Agent {
        fn release(&self) {}
        fn request_pin_code(&self, _device: ObjectPath<'_>) -> String {
            String::new()
        }
        fn display_pin_code(&self, _device: ObjectPath<'_>, _pin: &str) {}
        fn request_passkey(&self, _device: ObjectPath<'_>) -> u32 {
            0
        }
        fn display_passkey(&self, _device: ObjectPath<'_>, _passkey: u32, _entered: u16) {}
        fn request_confirmation(&self, _device: ObjectPath<'_>, _passkey: u32) {}
        fn request_authorization(&self, _device: ObjectPath<'_>) {}
        fn authorize_service(&self, _device: ObjectPath<'_>, _uuid: &str) {}
        fn cancel(&self) {}
    }

    pub struct Link {
        conn: zbus::Connection,
        device: OwnedObjectPath,
    }

    async fn proxy<'a>(conn: &zbus::Connection, path: &'a str, iface: &'a str) -> Result<zbus::Proxy<'a>> {
        zbus::Proxy::new(conn, "org.bluez", path, iface)
            .await
            .map_err(err)
    }

    type Objects = HashMap<
        OwnedObjectPath,
        HashMap<zbus::names::OwnedInterfaceName, HashMap<String, zbus::zvariant::OwnedValue>>,
    >;

    async fn objects(conn: &zbus::Connection) -> Result<Objects> {
        let om = zbus::fdo::ObjectManagerProxy::builder(conn)
            .destination("org.bluez")
            .map_err(err)?
            .path("/")
            .map_err(err)?
            .build()
            .await
            .map_err(err)?;
        om.get_managed_objects().await.map_err(err)
    }

    fn text(v: &zbus::zvariant::OwnedValue) -> Option<String> {
        match &**v {
            Value::Str(s) => Some(s.as_str().to_owned()),
            _ => None,
        }
    }

    /// Passive listening for advertisements (no connection).
    pub struct Scanner {
        conn: zbus::Connection,
        adapter: String,
    }

    impl Scanner {
        /// Starts LE discovery with every advertisement reported.
        pub async fn open(adapter: &str) -> Result<Self> {
            let conn = zbus::Connection::system().await.map_err(err)?;
            let path = format!("/org/bluez/{adapter}");
            let a = proxy(&conn, &path, "org.bluez.Adapter1").await?;
            let mut filter: HashMap<&str, Value<'_>> = HashMap::new();
            filter.insert("Transport", Value::from("le"));
            filter.insert("DuplicateData", Value::from(true));
            let _: core::result::Result<(), _> = a.call("SetDiscoveryFilter", &(filter,)).await;
            let r: core::result::Result<(), zbus::Error> = a.call("StartDiscovery", &()).await;
            if let Err(e) = r
                && !e.to_string().contains("InProgress")
            {
                return Err(err(e));
            }
            Ok(Self { conn, adapter: path })
        }

        /// The latest manufacturer data of `company` advertised by `mac`.
        pub async fn manufacturer_data(&self, mac: &str, company: u16) -> Result<Option<Vec<u8>>> {
            let device = format!(
                "{}/dev_{}",
                self.adapter,
                mac.trim().to_uppercase().replace(':', "_")
            );
            let objs = objects(&self.conn).await?;
            let Some(ifs) = objs.iter().find(|(p, _)| p.as_str() == device).map(|(_, i)| i) else {
                return Ok(None);
            };
            let Some(md) = ifs
                .iter()
                .find(|(n, _)| n.as_str() == "org.bluez.Device1")
                .and_then(|(_, props)| props.get("ManufacturerData"))
            else {
                return Ok(None);
            };
            let Value::Dict(d) = &**md else {
                return Ok(None);
            };
            for (k, v) in d.iter() {
                let Value::U16(id) = k else { continue };
                if *id != company {
                    continue;
                }
                let inner = match v {
                    Value::Value(b) => &**b,
                    other => other,
                };
                if let Value::Array(a) = inner {
                    let bytes: Vec<u8> = a
                        .iter()
                        .filter_map(|x| match x {
                            Value::U8(b) => Some(*b),
                            _ => None,
                        })
                        .collect();
                    return Ok(Some(bytes));
                }
            }
            Ok(None)
        }
    }

    impl Link {
        pub async fn open(adapter: &str, mac: &str) -> Result<Self> {
            Self::open_as(adapter, mac, "NoInputNoOutput").await
        }

        /// Opens the link; a pairing that is still needed runs with an agent of this
        /// capability (`KeyboardDisplay` makes BlueZ ask for protection against
        /// man-in-the-middle attacks, which some devices insist on even for Just Works).
        pub async fn open_as(adapter: &str, mac: &str, capability: &str) -> Result<Self> {
            let conn = zbus::Connection::system().await.map_err(err)?;
            let adapter_path = format!("/org/bluez/{adapter}");
            let device = format!(
                "{adapter_path}/dev_{}",
                mac.trim().to_uppercase().replace(':', "_")
            );
            // Discover the charger if BlueZ does not know it yet.
            let known = |o: &Objects| o.keys().any(|k| k.as_str() == device);
            if !known(&objects(&conn).await?) {
                let a = proxy(&conn, &adapter_path, "org.bluez.Adapter1").await?;
                let _: () = a.call("StartDiscovery", &()).await.map_err(err)?;
                let mut found = false;
                for _ in 0..20 {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    if known(&objects(&conn).await?) {
                        found = true;
                        break;
                    }
                }
                let _: core::result::Result<(), _> = a.call("StopDiscovery", &()).await;
                if !found {
                    return Err(Error::Connect(
                        "device not found; is Bluetooth on and the device in range?".into(),
                    ));
                }
            }
            let d = proxy(&conn, &device, "org.bluez.Device1").await?;
            let paired: bool = d.get_property("Paired").await.map_err(err)?;
            if !paired {
                conn.object_server().at(AGENT, Agent).await.map_err(err)?;
                let am = proxy(&conn, "/org/bluez", "org.bluez.AgentManager1").await?;
                let path = ObjectPath::try_from(AGENT).map_err(err)?;
                let _: core::result::Result<(), _> = am.call("RegisterAgent", &(&path, capability)).await;
                let _: () = d.call("Pair", &()).await.map_err(err)?;
                let _: core::result::Result<(), _> = am.call("UnregisterAgent", &(&path,)).await;
            }
            d.set_property("Trusted", true).await.map_err(err)?;
            let connected: bool = d.get_property("Connected").await.map_err(err)?;
            if !connected {
                let r: core::result::Result<(), zbus::Error> = d.call("Connect", &()).await;
                if let Err(e) = r
                    && !e.to_string().contains("refused")
                {
                    return Err(err(e));
                }
            }
            // Wait until the GATT services are known.
            for _ in 0..20 {
                if d.get_property::<bool>("ServicesResolved").await.unwrap_or(false) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Ok(Self {
                conn,
                device: OwnedObjectPath::try_from(device).map_err(err)?,
            })
        }

        async fn characteristic(&self, uuid: &str) -> Result<String> {
            let objs = objects(&self.conn).await?;
            objs.iter()
                .filter(|(p, _)| p.as_str().starts_with(self.device.as_str()))
                .find_map(|(p, ifs)| {
                    let c = ifs
                        .iter()
                        .find(|(n, _)| n.as_str() == "org.bluez.GattCharacteristic1")?
                        .1;
                    c.get("UUID")
                        .and_then(text)
                        .filter(|u| u.eq_ignore_ascii_case(uuid))
                        .map(|_| p.as_str().to_owned())
                })
                .ok_or_else(|| Error::Protocol(format!("characteristic {uuid} not found")))
        }

        pub async fn read(&self, uuid: &str) -> Result<Vec<u8>> {
            let path = self.characteristic(uuid).await?;
            let c = proxy(&self.conn, &path, "org.bluez.GattCharacteristic1").await?;
            let opts: HashMap<&str, Value<'_>> = HashMap::new();
            c.call("ReadValue", &(opts,)).await.map_err(err)
        }

        pub async fn write(&self, uuid: &str, data: Vec<u8>) -> Result<()> {
            let path = self.characteristic(uuid).await?;
            let c = proxy(&self.conn, &path, "org.bluez.GattCharacteristic1").await?;
            let opts: HashMap<&str, Value<'_>> = HashMap::new();
            c.call("WriteValue", &(data, opts)).await.map_err(err)
        }

        /// Writes with a response from the device (a write request, not a command).
        pub async fn write_request(&self, uuid: &str, data: Vec<u8>) -> Result<()> {
            let path = self.characteristic(uuid).await?;
            let c = proxy(&self.conn, &path, "org.bluez.GattCharacteristic1").await?;
            let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
            opts.insert("type", Value::from("request"));
            c.call("WriteValue", &(data, opts)).await.map_err(err)
        }

        /// The next notification of a characteristic, waiting at most `within`.
        pub async fn next_notification(&self, uuid: &str, within: Duration) -> Result<Vec<u8>> {
            use futures::StreamExt;
            let npath = self.characteristic(uuid).await?;
            let n = proxy(&self.conn, &npath, "org.bluez.GattCharacteristic1").await?;
            let mut changes = n.receive_property_changed::<Vec<u8>>("Value").await;
            let notifying: bool = n.get_property("Notifying").await.unwrap_or(false);
            if !notifying {
                let _: () = n.call("StartNotify", &()).await.map_err(err)?;
            }
            let Ok(Some(c)) = tokio::time::timeout(within, changes.next()).await else {
                return Err(Error::Timeout);
            };
            c.get().await.map_err(err)
        }

        /// Drops the connection so that other centrals (such as a phone app) can connect.
        pub async fn disconnect(&self) -> Result<()> {
            let d = proxy(&self.conn, self.device.as_str(), "org.bluez.Device1").await?;
            d.call("Disconnect", &()).await.map_err(err)
        }

        /// Whether the device is still connected.
        pub async fn connected(&self) -> bool {
            match proxy(&self.conn, self.device.as_str(), "org.bluez.Device1").await {
                Ok(d) => d.get_property::<bool>("Connected").await.unwrap_or(false),
                Err(_) => false,
            }
        }

        /// Writes `data` to one characteristic and collects the notifications of another
        /// until `done` accepts the collected bytes (or five seconds pass). Empty `data` only
        /// listens.
        pub async fn exchange(
            &self,
            write_uuid: &str,
            notify_uuid: &str,
            data: Vec<u8>,
            done: impl Fn(&[u8]) -> bool,
        ) -> Result<Vec<u8>> {
            self.exchange_as(write_uuid, notify_uuid, data, false, done).await
        }

        /// As [`Link::exchange`]; `request` writes with a response from the device.
        pub async fn exchange_as(
            &self,
            write_uuid: &str,
            notify_uuid: &str,
            data: Vec<u8>,
            request: bool,
            done: impl Fn(&[u8]) -> bool,
        ) -> Result<Vec<u8>> {
            use futures::StreamExt;
            let npath = self.characteristic(notify_uuid).await?;
            let n = proxy(&self.conn, &npath, "org.bluez.GattCharacteristic1").await?;
            let mut changes = n.receive_property_changed::<Vec<u8>>("Value").await;
            let notifying: bool = n.get_property("Notifying").await.unwrap_or(false);
            if !notifying {
                let _: () = n.call("StartNotify", &()).await.map_err(err)?;
            }
            if !data.is_empty() {
                if request {
                    self.write_request(write_uuid, data).await?;
                } else {
                    self.write(write_uuid, data).await?;
                }
            }
            let mut out = Vec::new();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while !done(&out) {
                let Ok(Some(c)) = tokio::time::timeout_at(deadline, changes.next()).await else {
                    return Err(Error::Timeout);
                };
                if let Ok(v) = c.get().await {
                    out.extend_from_slice(&v);
                }
            }
            Ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts() {
        let info = [16, 0, 180, 30, 1, 0, 90, 1, 0, 32, 4, 0, 0];
        let i = parse_info(&info).unwrap();
        assert_eq!(i.kwh_per_100, 180);
        assert!(i.charging_active && !i.pause_charging);
        let s = settings(1234, 16, false, &i);
        assert_eq!(s.len(), 18);
        assert_eq!(&s[..5], &[0x04, 0xD2, 16, 0x4E, 0x1D]);
        let mut power = vec![0u8; 19];
        power[0..2].copy_from_slice(&720u16.to_be_bytes());
        power[18] = 2;
        let mut vc = vec![0u8; 14];
        vc[6..8].copy_from_slice(&1050u16.to_be_bytes());
        let u = updates(
            &power,
            Some(&[0, 0, 0x30, 0x39]),
            Some(&vc),
            "2026-12-01T10:00:00Z".parse().unwrap(),
        );
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Power && x.value == Value::Power(Power::watts(7200.0)))
        );
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Active && x.value == Value::Bool(true))
        );
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::EnergyIn && x.value == Value::Energy(Energy::wh(12345.0)))
        );
        assert!(u.iter().any(|x| x.channel == Channel::PhaseCurrent(Phase::L1)
            && x.value == Value::Current(Current::amps(10.5))));
    }
}
