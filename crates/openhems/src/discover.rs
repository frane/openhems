//! Device discovery: mDNS/DNS-SD browsing and a Modbus TCP scan for SunSpec devices.

use std::net::Ipv4Addr;
use std::time::Duration;

use anyhow::{Result, bail};
use openhems_driver::modbus::{Bus, Client, Endpoint, Table};

/// Service types worth looking for.
pub const SERVICES: &[(&str, &str)] = &[
    (
        "_ship._tcp.local.",
        "EEBUS device (heat pump, wallbox, inverter, control box)",
    ),
    ("_shelly._tcp.local.", "Shelly device"),
    ("_http._tcp.local.", "HTTP device (check the name)"),
    ("_modbus._tcp.local.", "Modbus TCP device"),
    ("_mqtt._tcp.local.", "MQTT broker"),
    ("_esphomelib._tcp.local.", "ESPHome device"),
    ("_hap._tcp.local.", "HomeKit device"),
];

fn subnet_hosts(cidr: &str) -> Result<Vec<Ipv4Addr>> {
    let (ip, bits) = cidr.split_once('/').unwrap_or((cidr, "24"));
    let ip: Ipv4Addr = ip.parse()?;
    let bits: u32 = bits.parse()?;
    if !(16..=30).contains(&bits) {
        bail!("use a subnet between /16 and /30");
    }
    let mask = u32::MAX << (32 - bits);
    let net = u32::from(ip) & mask;
    Ok((1..(1u32 << (32 - bits)) - 1)
        .map(|i| Ipv4Addr::from(net | i))
        .collect())
}

async fn probe_sunspec(ip: Ipv4Addr) -> Option<String> {
    let mut c = Client::new(Endpoint::Tcp {
        host: ip.to_string(),
        port: 502,
    });
    c.timeout = Duration::from_millis(800);
    for unit in [1u8, 126, 247, 0] {
        for base in [40000u16, 0, 50000] {
            if let Ok(w) = c.read(unit, Table::Holding, base, 2).await {
                if w == [0x5375, 0x6E53] {
                    let common = c.read(unit, Table::Holding, base + 4, 32).await.ok();
                    let name = common
                        .map(|w| openhems_driver::codec::decode_string(&w))
                        .unwrap_or_default();
                    return Some(format!("SunSpec at unit {unit}, base {base}: {name}"));
                }
            } else if unit == 1 && base == 40000 {
                // Not answering at all: no point trying further units.
                if c.read(unit, Table::Holding, 0, 1).await.is_err() {
                    return None;
                }
            }
        }
    }
    Some("Modbus TCP (no SunSpec)".into())
}

pub async fn run(subnet: Option<&str>, seconds: u64) -> Result<()> {
    println!("mDNS ({seconds} s):");
    let daemon = mdns_sd::ServiceDaemon::new()?;
    let mut receivers = Vec::new();
    for (ty, what) in SERVICES {
        if let Ok(r) = daemon.browse(ty) {
            receivers.push((ty, what, r));
        }
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
    let mut seen = std::collections::BTreeSet::new();
    while tokio::time::Instant::now() < deadline {
        for (_, what, r) in &receivers {
            while let Ok(ev) = r.try_recv() {
                if let mdns_sd::ServiceEvent::ServiceResolved(info) = ev
                    && seen.insert(info.get_fullname().to_owned())
                {
                    let addrs: Vec<String> = info.get_addresses().iter().map(|a| a.to_string()).collect();
                    println!("  {:<50} {:<20} {what}", info.get_fullname(), addrs.join(","));
                    if let Some(ski) = info.get_property_val_str("ski") {
                        println!("      SKI {ski}");
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let _ = daemon.shutdown();
    if let Some(s) = subnet {
        println!("Modbus TCP scan of {s} (port 502):");
        let hosts = subnet_hosts(s)?;
        let mut tasks = Vec::new();
        for chunk in hosts.chunks(32) {
            for ip in chunk {
                let ip = *ip;
                tasks.push(tokio::spawn(async move {
                    let open = tokio::time::timeout(
                        Duration::from_millis(400),
                        tokio::net::TcpStream::connect((ip, 502)),
                    )
                    .await;
                    match open {
                        Ok(Ok(_)) => probe_sunspec(ip).await.map(|d| (ip, d)),
                        _ => None,
                    }
                }));
            }
            for t in tasks.drain(..) {
                if let Ok(Some((ip, d))) = t.await {
                    println!("  {ip:<16} {d}");
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subnets() {
        let h = subnet_hosts("192.168.1.77/24").unwrap();
        assert_eq!(h.len(), 254);
        assert_eq!(h[0], Ipv4Addr::new(192, 168, 1, 1));
        assert!(subnet_hosts("10.0.0.0/8").is_err());
    }
}
