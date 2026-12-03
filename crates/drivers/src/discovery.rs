//! Finding devices in the local network and suggesting how to connect them.
//!
//! Sources: mDNS/DNS-SD (EEBUS, Shelly, HomeWizard, go-e, OpenEVSE, WARP, OpenDTU, Tasmota,
//! SmartEVSE, Home Assistant, ESPHome, MQTT brokers), SMA Speedwire energy meters,
//! charge points connected to the OCPP server, and a Modbus TCP scan (SunSpec and known
//! register fingerprints). Every finding carries a ready driver configuration when one is
//! clear, so adding a device is one step.

use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::time::Duration;

use openhems_driver::modbus::{Bus, Client, Endpoint, Table};
use openhems_model::AssetKind;
use serde::{Deserialize, Serialize};

use crate::DriverConfig;

/// One device found.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Found {
    /// Stable key (method and address).
    pub key: String,
    /// mdns, speedwire, ocpp, modbus
    pub method: String,
    pub name: String,
    #[serde(default)]
    pub vendor: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    pub address: String,
    /// What it most likely is.
    #[serde(default)]
    pub kind: Option<AssetKind>,
    /// How to connect it, when clear.
    #[serde(default)]
    pub driver: Option<DriverConfig>,
    /// Suggested device id.
    pub suggested_id: String,
    /// What is still needed (a password, a token, choosing a profile).
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Options {
    /// mDNS listening time.
    #[serde(default = "five")]
    pub seconds: u64,
    /// Subnet for the Modbus scan ("auto" = the local /24; none = no scan).
    #[serde(default = "auto")]
    pub subnet: Option<String>,
}

fn five() -> u64 {
    5
}
fn auto() -> Option<String> {
    Some("auto".into())
}

impl Default for Options {
    fn default() -> Self {
        Self {
            seconds: 5,
            subnet: auto(),
        }
    }
}

/// Service types worth browsing.
pub const SERVICES: &[&str] = &[
    "_ship._tcp.local.",
    "_shelly._tcp.local.",
    "_hwenergy._tcp.local.",
    "_http._tcp.local.",
    "_modbus._tcp.local.",
    "_mqtt._tcp.local.",
    "_esphomelib._tcp.local.",
    "_home-assistant._tcp.local.",
    "_openevse._tcp.local.",
];

/// A lower-case id from a name ("Shelly Pro 3EM" → "shelly-pro-3em").
pub fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').chars().take(32).collect()
}

fn http(profile: &str, ip: &str) -> DriverConfig {
    DriverConfig::Http {
        profile: profile.into(),
        base_url: Some(format!("http://{ip}")),
        host: None,
        username: None,
        password: None,
        secret: None,
        params: BTreeMap::new(),
    }
}

/// What an mDNS service is, from its type, instance name and TXT records.
pub fn classify_mdns(
    ty: &str,
    instance: &str,
    ip: &str,
    port: u16,
    txt: &BTreeMap<String, String>,
) -> Option<Found> {
    let lname = instance.to_ascii_lowercase();
    let mut f = Found {
        key: format!("mdns:{ty}:{instance}"),
        method: "mdns".into(),
        name: instance.to_owned(),
        vendor: txt.get("brand").cloned(),
        model: txt.get("model").cloned(),
        address: format!("{ip}:{port}"),
        kind: None,
        driver: None,
        suggested_id: slug(instance),
        note: None,
    };
    match ty {
        "_ship._tcp.local." => {
            let dtype = txt
                .get("type")
                .map(|t| t.to_ascii_lowercase())
                .unwrap_or_default();
            let kind = if dtype.contains("heat") {
                Some(AssetKind::HeatPump)
            } else if dtype.contains("charging") || dtype.contains("evse") || dtype.contains("wallbox") {
                Some(AssetKind::Wallbox)
            } else if dtype.contains("inverter") {
                Some(AssetKind::Inverter)
            } else {
                None
            };
            let ski = txt.get("ski").cloned().unwrap_or_default();
            f.key = format!("eebus:{ski}");
            f.kind = kind;
            let control_box =
                dtype.contains("grid") || dtype.contains("supply") || dtype.contains("controlbox");
            if control_box {
                f.note = Some("control box: enable the grid signal under Grid and pair it there".into());
            } else if !ski.is_empty() {
                f.driver = Some(DriverConfig::Eebus {
                    ski,
                    kind: kind.unwrap_or(AssetKind::HeatPump),
                });
                f.note = Some("confirm the pairing on the device".into());
            }
        }
        "_shelly._tcp.local." => {
            let app = txt.get("app").map(|a| a.to_ascii_lowercase()).unwrap_or_default();
            let gen2 = txt.get("gen").is_some_and(|g| g != "1");
            let meter = app.contains("3em")
                || app.contains("pro3em")
                || lname.contains("3em")
                || app.contains("proem");
            let kind = match (gen2, meter) {
                (true, true) => crate::shelly::Kind::ThreePhaseMeter,
                (true, false) => crate::shelly::Kind::Switch,
                (false, true) => crate::shelly::Kind::Gen1Meter,
                (false, false) => crate::shelly::Kind::Gen1Relay,
            };
            f.vendor = Some("Shelly".into());
            f.model = txt.get("app").cloned();
            f.kind = Some(if meter { AssetKind::Meter } else { AssetKind::Load });
            f.driver = Some(DriverConfig::Shelly(crate::shelly::ShellyConfig {
                host: ip.into(),
                kind,
                channels: Vec::new(),
                username: None,
                password: None,
                invert: false,
            }));
        }
        "_hwenergy._tcp.local." => {
            let product = txt.get("product_type").cloned().unwrap_or_default();
            f.vendor = Some("HomeWizard".into());
            f.model = Some(product.clone());
            f.kind = Some(AssetKind::Meter);
            let profile = if product.starts_with("HWE-P1") {
                "homewizard-p1"
            } else {
                "homewizard-kwh"
            };
            f.driver = Some(http(profile, ip));
            if txt.get("api_enabled").is_some_and(|v| v != "1") {
                f.note = Some("enable the local API in the HomeWizard app".into());
            }
        }
        "_openevse._tcp.local." => {
            f.vendor = Some("OpenEVSE".into());
            f.kind = Some(AssetKind::Wallbox);
            f.driver = Some(http("openevse", ip));
        }
        "_http._tcp.local." => {
            if lname.contains("go-e") || lname.starts_with("go-echarger") {
                f.vendor = Some("go-e".into());
                f.kind = Some(AssetKind::Wallbox);
                f.driver = Some(DriverConfig::GoE { host: ip.into() });
            } else if lname.contains("openevse") {
                f.vendor = Some("OpenEVSE".into());
                f.kind = Some(AssetKind::Wallbox);
                f.driver = Some(http("openevse", ip));
            } else if lname.starts_with("warp") {
                f.vendor = Some("Tinkerforge".into());
                f.kind = Some(AssetKind::Wallbox);
                f.driver = Some(http("warp", ip));
            } else if lname.contains("smartevse") {
                f.vendor = Some("SmartEVSE".into());
                f.kind = Some(AssetKind::Wallbox);
                f.driver = Some(http("smartevse", ip));
            } else if lname.contains("opendtu") {
                f.vendor = Some("OpenDTU".into());
                f.kind = Some(AssetKind::Pv);
                f.driver = Some(DriverConfig::Opendtu {
                    host: ip.into(),
                    password: None,
                });
                f.note = Some("the admin password is needed for the power limit".into());
            } else if lname.contains("ahoy") {
                f.vendor = Some("AhoyDTU".into());
                f.kind = Some(AssetKind::Pv);
                f.driver = Some(http("ahoydtu", ip));
            } else if lname.contains("tasmota") {
                f.vendor = Some("Tasmota".into());
                f.kind = Some(AssetKind::Load);
                f.driver = Some(http("tasmota", ip));
            } else if lname.contains("fronius") {
                f.vendor = Some("Fronius".into());
                f.kind = Some(AssetKind::Inverter);
                f.driver = Some(DriverConfig::Fronius { host: ip.into() });
            } else if lname.contains("shelly") {
                // Announced again under _shelly._tcp with more detail.
                return None;
            } else {
                return None;
            }
        }
        "_modbus._tcp.local." => {
            f.kind = None;
            f.note = Some("Modbus TCP device: choose a profile".into());
        }
        "_home-assistant._tcp.local." => {
            f.vendor = Some("Home Assistant".into());
            f.note = Some(
                "connect vehicles, meters and switches through Home Assistant with a long-lived token".into(),
            );
            let url = txt
                .get("internal_url")
                .cloned()
                .unwrap_or_else(|| format!("http://{ip}:{port}"));
            f.driver = Some(DriverConfig::Http {
                profile: "homeassistant-vehicle".into(),
                base_url: Some(url),
                host: None,
                username: None,
                password: None,
                secret: None,
                params: BTreeMap::new(),
            });
        }
        "_mqtt._tcp.local." => {
            f.note = Some("MQTT broker: usable for MQTT devices and the MQTT bridge".into());
        }
        "_esphomelib._tcp.local." => {
            f.vendor = Some("ESPHome".into());
            f.note = Some("ESPHome device: reachable through Home Assistant or MQTT".into());
        }
        _ => return None,
    }
    Some(f)
}

async fn mdns(seconds: u64) -> Vec<Found> {
    let Ok(daemon) = mdns_sd::ServiceDaemon::new() else {
        return Vec::new();
    };
    let mut receivers = Vec::new();
    for ty in SERVICES {
        if let Ok(r) = daemon.browse(ty) {
            receivers.push((*ty, r));
        }
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
    let mut out: BTreeMap<String, Found> = BTreeMap::new();
    while tokio::time::Instant::now() < deadline {
        for (ty, r) in &receivers {
            while let Ok(ev) = r.try_recv() {
                if let mdns_sd::ServiceEvent::ServiceResolved(info) = ev {
                    let Some(ip) = info
                        .get_addresses()
                        .iter()
                        .find(|a| a.is_ipv4())
                        .or_else(|| info.get_addresses().iter().next())
                        .map(|a| a.to_string())
                    else {
                        continue;
                    };
                    let instance = info
                        .get_fullname()
                        .strip_suffix(&format!(".{ty}"))
                        .unwrap_or(info.get_fullname())
                        .to_owned();
                    let txt: BTreeMap<String, String> = info
                        .get_properties()
                        .iter()
                        .map(|p| (p.key().to_owned(), p.val_str().to_owned()))
                        .collect();
                    if let Some(f) = classify_mdns(ty, &instance, &ip, info.get_port(), &txt) {
                        out.entry(f.key.clone()).or_insert(f);
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let _ = daemon.shutdown();
    out.into_values().collect()
}

/// SMA energy meters announcing themselves on the Speedwire multicast group.
async fn speedwire(seconds: u64) -> Vec<Found> {
    use socket2::{Domain, Protocol, Socket, Type};
    let sock = (|| -> std::io::Result<tokio::net::UdpSocket> {
        let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        s.set_reuse_address(true)?;
        #[cfg(unix)]
        s.set_reuse_port(true)?;
        s.bind(&std::net::SocketAddr::from(([0, 0, 0, 0], crate::meters::SPEEDWIRE_PORT)).into())?;
        s.join_multicast_v4(&crate::meters::SPEEDWIRE_GROUP, &Ipv4Addr::UNSPECIFIED)?;
        s.set_nonblocking(true)?;
        tokio::net::UdpSocket::from_std(s.into())
    })();
    let Ok(sock) = sock else { return Vec::new() };
    let mut seen = BTreeMap::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds.min(4));
    let mut buf = [0u8; 1500];
    while let Ok(Ok((n, from))) = tokio::time::timeout_at(deadline, sock.recv_from(&mut buf)).await {
        if let Some((serial, _)) = crate::meters::speedwire_reading(&buf[..n]) {
            seen.entry(serial).or_insert(from.ip().to_string());
        }
    }
    seen.into_iter()
        .map(|(serial, ip)| Found {
            key: format!("speedwire:{serial}"),
            method: "speedwire".into(),
            name: format!("SMA Energy Meter {serial}"),
            vendor: Some("SMA".into()),
            model: Some("Energy Meter / Sunny Home Manager".into()),
            address: ip,
            kind: Some(AssetKind::Meter),
            driver: Some(DriverConfig::Meter {
                protocol: crate::meters::Protocol::Speedwire,
                link: crate::meters::Link::Multicast {
                    serial: Some(serial),
                    interface: None,
                },
                key: None,
            }),
            suggested_id: "grid-meter".into(),
            note: None,
        })
        .collect()
}

/// The local /24 (from the address used for outgoing traffic).
pub fn local_subnet() -> Option<String> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    match s.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) if !ip.is_loopback() => {
            let o = ip.octets();
            Some(format!("{}.{}.{}.0/24", o[0], o[1], o[2]))
        }
        _ => None,
    }
}

pub fn subnet_hosts(cidr: &str) -> Result<Vec<Ipv4Addr>, String> {
    let (ip, bits) = cidr.split_once('/').unwrap_or((cidr, "24"));
    let ip: Ipv4Addr = ip.parse().map_err(|e| format!("{e}"))?;
    let bits: u32 = bits.parse().map_err(|e| format!("{e}"))?;
    if !(16..=30).contains(&bits) {
        return Err("use a subnet between /16 and /30".into());
    }
    let mask = u32::MAX << (32 - bits);
    let net = u32::from(ip) & mask;
    Ok((1..(1u32 << (32 - bits)) - 1)
        .map(|i| Ipv4Addr::from(net | i))
        .collect())
}

async fn read_text(c: &mut Client, unit: u8, table: Table, addr: u16, n: u16) -> Option<String> {
    let w = c.read(unit, table, addr, n).await.ok()?;
    let s = openhems_driver::codec::decode_string(&w);
    (!s.is_empty() && s.chars().all(|ch| !ch.is_control())).then_some(s)
}

/// Identifies a Modbus TCP device: SunSpec first, then known register fingerprints.
pub async fn probe_modbus(ip: Ipv4Addr, port: u16) -> Option<Found> {
    let mut c = Client::new(Endpoint::Tcp {
        host: ip.to_string(),
        port,
    });
    c.timeout = Duration::from_millis(800);
    let tcp = |port| Endpoint::Tcp {
        host: ip.to_string(),
        port,
    };
    let mut f = Found {
        key: format!("modbus:{ip}:{port}"),
        method: "modbus".into(),
        name: format!("Modbus TCP device at {ip}"),
        vendor: None,
        model: None,
        address: format!("{ip}:{port}"),
        kind: None,
        driver: None,
        suggested_id: format!("modbus-{}", ip.octets()[3]),
        note: Some("choose a profile".into()),
    };
    let units: &[u8] = if port == 1502 {
        &[71, 1]
    } else {
        &[1, 126, 247, 3, 100]
    };
    // Nothing answers at all: an open port without a Modbus server we can identify.
    if c.read(units[0], Table::Holding, 40000, 2).await.is_err()
        && c.read(units[0], Table::Holding, 0, 1).await.is_err()
        && c.read(units[0], Table::Input, 0, 1).await.is_err()
        && c.read(255, Table::Holding, 1016, 2).await.is_err()
    {
        return Some(f);
    }
    for &unit in units {
        for base in [40000u16, 0, 50000] {
            match c.read(unit, Table::Holding, base, 2).await {
                Ok(w) if w == [0x5375, 0x6E53] => {
                    let manufacturer = read_text(&mut c, unit, Table::Holding, base + 4, 16).await;
                    let model = read_text(&mut c, unit, Table::Holding, base + 20, 16).await;
                    f.vendor = manufacturer.clone();
                    f.model = model.clone();
                    f.name = [manufacturer.unwrap_or_default(), model.unwrap_or_default()]
                        .join(" ")
                        .trim()
                        .to_owned();
                    f.suggested_id = slug(&f.name);
                    f.kind = Some(AssetKind::Inverter);
                    let kostal = f
                        .vendor
                        .as_deref()
                        .is_some_and(|v| v.to_ascii_lowercase().contains("kostal"));
                    f.driver = Some(if kostal {
                        DriverConfig::Modbus {
                            profile: "kostal-plenticore".into(),
                            endpoint: tcp(port),
                            unit: Some(unit),
                            circuit: None,
                            nominal_power: None,
                        }
                    } else {
                        DriverConfig::Sunspec {
                            endpoint: tcp(port),
                            unit,
                            invert_meter: false,
                        }
                    });
                    f.note = None;
                    return Some(f);
                }
                _ => {}
            }
        }
    }
    // Fingerprints of devices without SunSpec.
    if let Some(m) = read_text(&mut c, 1, Table::Holding, 30000, 15).await
        && m.starts_with("SUN2000")
    {
        f.vendor = Some("Huawei".into());
        f.model = Some(m.clone());
        f.name = format!("Huawei {m}");
        f.suggested_id = "inverter".into();
        f.kind = Some(AssetKind::Inverter);
        f.driver = Some(DriverConfig::Modbus {
            profile: "huawei-sun2000".into(),
            endpoint: tcp(port),
            unit: Some(1),
            circuit: None,
            nominal_power: None,
        });
        f.note = None;
        return Some(f);
    }
    if let Ok(w) = c.read(255, Table::Holding, 1016, 2).await {
        let code = (u32::from(w[0]) << 16) | u32::from(w[1]);
        let s = code.to_string();
        let profile = match (s.len(), s.chars().next()) {
            (6, Some('3')) => Some("keba-p30-modbus"),
            (7, Some('4')) => Some("keba-p40-modbus"),
            _ => None,
        };
        if let Some(p) = profile {
            f.vendor = Some("KEBA".into());
            f.model = Some(
                if p.contains("p30") {
                    "KeContact P30"
                } else {
                    "KeContact P40"
                }
                .into(),
            );
            f.name = format!("KEBA {}", f.model.clone().unwrap_or_default());
            f.suggested_id = "wallbox".into();
            f.kind = Some(AssetKind::Wallbox);
            f.driver = Some(DriverConfig::Modbus {
                profile: p.into(),
                endpoint: tcp(port),
                unit: Some(255),
                circuit: None,
                nominal_power: None,
            });
            f.note = None;
            return Some(f);
        }
    }
    Some(f)
}

async fn modbus_scan(subnet: &str) -> Vec<Found> {
    let Ok(hosts) = subnet_hosts(subnet) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for chunk in hosts.chunks(64) {
        let mut tasks = Vec::new();
        for ip in chunk {
            let ip = *ip;
            tasks.push(tokio::spawn(async move {
                let mut found = Vec::new();
                for port in [502u16, 1502] {
                    let open = tokio::time::timeout(
                        Duration::from_millis(350),
                        tokio::net::TcpStream::connect((ip, port)),
                    )
                    .await;
                    if matches!(open, Ok(Ok(_)))
                        && let Some(f) = probe_modbus(ip, port).await
                    {
                        found.push(f);
                    }
                }
                found
            }));
        }
        for t in tasks {
            if let Ok(f) = t.await {
                out.extend(f);
            }
        }
    }
    out
}

/// Runs all discovery methods; `ocpp` adds connected charge points that are not yet
/// configured (`known` = configured charge point ids).
pub async fn scan(opts: &Options, ocpp: Option<&crate::ocpp::Server>, known: &[String]) -> Vec<Found> {
    let subnet = match opts.subnet.as_deref() {
        Some("auto") => local_subnet(),
        Some(s) => Some(s.to_owned()),
        None => None,
    };
    let (m, s, mb) = tokio::join!(mdns(opts.seconds), speedwire(opts.seconds), async {
        match &subnet {
            Some(sn) => modbus_scan(sn).await,
            None => Vec::new(),
        }
    });
    let mut out = Vec::new();
    out.extend(m);
    out.extend(s);
    // A device found by mDNS and by the scan: keep the mDNS finding.
    let ips: Vec<String> = out
        .iter()
        .map(|f| f.address.split(':').next().unwrap_or("").to_owned())
        .collect();
    out.extend(mb.into_iter().filter(|f| {
        f.driver.is_some() || !ips.contains(&f.address.split(':').next().unwrap_or("").to_owned())
    }));
    if let Some(srv) = ocpp {
        for id in srv.connected_ids() {
            if known.contains(&id) {
                continue;
            }
            out.push(Found {
                key: format!("ocpp:{id}"),
                method: "ocpp".into(),
                name: format!("Charge point {id}"),
                vendor: None,
                model: None,
                address: id.clone(),
                kind: Some(AssetKind::Wallbox),
                driver: Some(DriverConfig::Ocpp {
                    charge_point: id.clone(),
                    max_current: 16.0,
                    power_limit_key: None,
                }),
                suggested_id: slug(&id),
                note: None,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_services() {
        let txt = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>()
        };
        let f = classify_mdns(
            "_shelly._tcp.local.",
            "shellypro3em-08f9e0e5a1b2",
            "192.168.1.40",
            80,
            &txt(&[("gen", "2"), ("app", "Pro3EM")]),
        )
        .unwrap();
        assert!(
            matches!(f.driver, Some(DriverConfig::Shelly(ref c)) if c.kind == crate::shelly::Kind::ThreePhaseMeter)
        );
        assert_eq!(f.kind, Some(AssetKind::Meter));
        let f = classify_mdns(
            "_hwenergy._tcp.local.",
            "p1meter-3C39E7",
            "192.168.1.41",
            80,
            &txt(&[("product_type", "HWE-P1"), ("api_enabled", "1")]),
        )
        .unwrap();
        assert!(
            matches!(f.driver, Some(DriverConfig::Http { ref profile, .. }) if profile == "homewizard-p1")
        );
        let f = classify_mdns(
            "_ship._tcp.local.",
            "Vaillant-aroTHERM",
            "192.168.1.42",
            4712,
            &txt(&[
                ("ski", "ABCD"),
                ("type", "HeatPumpAppliance"),
                ("brand", "Vaillant"),
            ]),
        )
        .unwrap();
        assert!(
            matches!(f.driver, Some(DriverConfig::Eebus { ref ski, kind: AssetKind::HeatPump }) if ski == "ABCD")
        );
        assert!(
            classify_mdns(
                "_http._tcp.local.",
                "printer",
                "192.168.1.9",
                80,
                &BTreeMap::new()
            )
            .is_none()
        );
        assert_eq!(slug("Shelly Pro 3EM (Garage)"), "shelly-pro-3em-garage");
        assert_eq!(subnet_hosts("192.168.1.77/24").unwrap().len(), 254);
    }
}
