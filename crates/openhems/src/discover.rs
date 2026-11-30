//! `openhems discover`: prints what the discovery finds and how to configure it.

use anyhow::Result;
use openhems_drivers::discovery::{Options, scan};

pub async fn run(subnet: Option<&str>, seconds: u64) -> Result<()> {
    let opts = Options {
        seconds,
        subnet: Some(subnet.unwrap_or("auto").to_owned()),
    };
    println!("Searching for {seconds} s (mDNS, SMA Speedwire, Modbus TCP)…");
    let found = scan(&opts, None, &[]).await;
    if found.is_empty() {
        println!("Nothing found.");
    }
    for f in found {
        println!();
        println!("{} — {} ({})", f.name, f.address, f.method);
        if let Some(n) = &f.note {
            println!("  note: {n}");
        }
        if let Some(d) = &f.driver {
            #[derive(serde::Serialize)]
            struct Dev<'a> {
                id: &'a str,
                #[serde(flatten)]
                driver: &'a openhems_drivers::DriverConfig,
            }
            let t =
                toml::to_string(&serde_json::json!({ "device": [Dev { id: &f.suggested_id, driver: d }] }))?;
            for l in t.lines() {
                println!("  {l}");
            }
        }
    }
    Ok(())
}
