//! Commissioning report (requirements R-16.12): devices, what they report, the grid
//! operator signal path and its last test, as Markdown.

use std::fmt::Write;
use std::sync::Arc;

use openhems_driver::{DriverCx, SystemClock};
use openhems_units::Interval;

use crate::config::{Config, DeviceDriver};

pub async fn commissioning(cfg: &Config) -> String {
    let mut s = String::new();
    let now = jiff::Timestamp::now();
    let _ = writeln!(s, "# Commissioning report: {}\n", cfg.site.name);
    let _ = writeln!(s, "Created {now} by openHEMS {}.\n", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(s, "## Site\n");
    let _ = writeln!(s, "- Time zone: {}", cfg.site.timezone);
    let _ = writeln!(
        s,
        "- Grid connection: {} phases, fuse {:.0} A",
        cfg.site.grid.phases,
        cfg.site.grid.fuse.a()
    );
    let errs = cfg.validate();
    let _ = writeln!(
        s,
        "- Configuration: {}\n",
        if errs.is_empty() {
            "valid".to_string()
        } else {
            errs.join("; ")
        }
    );

    let _ = writeln!(s, "## Devices\n");
    let cx = DriverCx::new(Arc::new(SystemClock), Arc::new(openhems_http::Client::new()));
    let world = openhems_sim::World::new(cfg.simulation.clone().unwrap_or_default());
    for d in &cfg.devices {
        let _ = writeln!(s, "### {}\n", d.id);
        let drv = match &d.driver {
            _ if d.simulated() => d.simulated_driver(&world).ok_or_else(String::new),
            DeviceDriver::Real(openhems_drivers::DriverConfig::Eebus { ski, .. }) => {
                let _ = writeln!(
                    s,
                    "EEBUS peer `{ski}`: checked while running (see the grid page).\n"
                );
                continue;
            }
            DeviceDriver::Real(openhems_drivers::DriverConfig::Ocpp { charge_point, .. }) => {
                let _ = writeln!(
                    s,
                    "OCPP charge point `{charge_point}`: connects to openHEMS while running.\n"
                );
                continue;
            }
            DeviceDriver::Real(c) => openhems_drivers::build(c, cfg.profiles.as_deref()),
            DeviceDriver::Sim { .. } => d.simulated_driver(&world).ok_or_else(String::new),
        };
        let mut drv = match drv {
            Ok(d) => d,
            Err(e) => {
                let _ = writeln!(s, "**Configuration error:** {e}\n");
                continue;
            }
        };
        let connect = tokio::time::timeout(std::time::Duration::from_secs(15), drv.connect(&cx)).await;
        match connect {
            Ok(Ok(())) => {
                let desc = drv.describe();
                let _ = writeln!(
                    s,
                    "Connected. {} {} {} {}\n",
                    desc.vendor,
                    desc.model,
                    desc.serial
                        .as_deref()
                        .map_or(String::new(), |x| format!("serial {x}")),
                    desc.firmware
                        .as_deref()
                        .map_or(String::new(), |x| format!("firmware {x}"))
                );
                match tokio::time::timeout(std::time::Duration::from_secs(15), drv.poll(&cx)).await {
                    Ok(Ok(u)) => {
                        let _ = writeln!(s, "| Asset | Value | Reading |\n|---|---|---|");
                        for x in u {
                            let _ = writeln!(s, "| {} | {} | {} |", x.asset, x.channel, x.value);
                        }
                        let _ = writeln!(s);
                    }
                    Ok(Err(e)) => {
                        let _ = writeln!(s, "**Read failed:** {e}\n");
                    }
                    Err(_) => {
                        let _ = writeln!(s, "**Read timed out.**\n");
                    }
                }
                let controls: Vec<String> = desc
                    .assets
                    .iter()
                    .flat_map(|a| {
                        a.capabilities.iter().filter_map(move |c| match c {
                            openhems_model::Capability::Accepts(ctl) => Some(format!("{}: {ctl}", a.key)),
                            _ => None,
                        })
                    })
                    .collect();
                let _ = writeln!(
                    s,
                    "Controls: {}{}\n",
                    if controls.is_empty() {
                        "none".into()
                    } else {
                        controls.join(", ")
                    },
                    if d.read_only {
                        " (configured read-only)"
                    } else {
                        ""
                    }
                );
            }
            Ok(Err(e)) => {
                let _ = writeln!(s, "**Not reachable:** {e}\n");
            }
            Err(_) => {
                let _ = writeln!(s, "**Not reachable:** timeout\n");
            }
        }
    }

    let _ = writeln!(s, "## Grid operator (§14a EnWG)\n");
    let controllable: Vec<String> = cfg
        .assets
        .iter()
        .filter(|a| a.asset.grid_controllable)
        .map(|a| format!("{} ({:?})", a.asset.name, a.asset.kind))
        .collect();
    let _ = writeln!(
        s,
        "- Controllable consumers: {}",
        if controllable.is_empty() {
            "none".into()
        } else {
            controllable.join(", ")
        }
    );
    let path = match (&cfg.eebus, &cfg.grid.contact_asset) {
        (Some(e), _) if e.controllable_system => "EEBUS (LPC) from the control box".to_string(),
        (_, Some(a)) => format!("relay contact on `{a}`"),
        _ if cfg.grid.consumption_control => "configured, no signal path yet".to_string(),
        _ => "not configured".to_string(),
    };
    let _ = writeln!(s, "- Signal path: {path}");
    if let Ok(store) = openhems_store::Store::open(&cfg.store.path) {
        let w = Interval::new(jiff::Timestamp::UNIX_EPOCH, now);
        let records: Vec<openhems_grid::Record> = store.compliance(w).unwrap_or_default();
        match records.last() {
            Some(r) => {
                let _ = writeln!(
                    s,
                    "- Last record: {} {:?}, limit {}, drawn {}",
                    r.at,
                    r.event,
                    r.limit.map_or("–".into(), |p| format!("{:.0} W", p.w())),
                    r.measured.map_or("–".into(), |p| format!("{:.0} W", p.w()))
                );
            }
            None => {
                let _ = writeln!(
                    s,
                    "- No limit received or tested yet (test one on the grid page)."
                );
            }
        }
    }
    s
}
