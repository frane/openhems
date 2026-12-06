//! OpenHEMS command line.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

mod analysis;
mod config;
mod diagnostics;
mod discover;
mod learn;
mod logs;
mod notify;
mod report;
mod runtime;

#[derive(Parser)]
#[command(name = "openhems", version, about = "Open home energy management system")]
struct Cli {
    /// Configuration file.
    #[arg(
        short,
        long,
        global = true,
        default_value = "openhems.toml",
        env = "OPENHEMS_CONFIG"
    )]
    config: PathBuf,
    /// Secrets file (passwords, API keys).
    #[arg(long, global = true, default_value = "secrets.toml", env = "OPENHEMS_SECRETS")]
    secrets: PathBuf,
    /// Log filter, e.g. `info` or `openhems=debug`.
    #[arg(long, global = true, default_value = "info", env = "OPENHEMS_LOG")]
    log: String,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run OpenHEMS.
    Run {
        /// Listen address of the web interface (overrides the configuration).
        #[arg(long)]
        listen: Option<String>,
    },
    /// Run, plan and decide, but never write to a device.
    DryRun {
        #[arg(long)]
        listen: Option<String>,
    },
    /// Check the configuration and report every problem.
    Check,
    /// Write an example configuration (simulated household) to get started.
    Init {
        #[arg(long)]
        force: bool,
    },
    /// Look for devices on the network (mDNS, Modbus/SunSpec on a subnet).
    Discover {
        /// Subnet to scan for Modbus TCP, e.g. 192.168.1.0/24.
        #[arg(long)]
        subnet: Option<String>,
        /// Seconds to listen for mDNS announcements.
        #[arg(long, default_value_t = 5)]
        seconds: u64,
    },
    /// Read one device once and print what it reports.
    Probe {
        /// Device id from the configuration.
        device: String,
    },
    /// Run the simulated household from a start time with a fast clock.
    Simulate {
        /// Start time, e.g. 2026-06-21T04:00:00Z.
        #[arg(long)]
        start: Option<jiff::Timestamp>,
        #[arg(long)]
        listen: Option<String>,
    },
    /// List the supported devices (as JSON with `--json`).
    Devices {
        #[arg(long)]
        json: bool,
    },
    /// Copy the database to a backup file while running.
    Backup { to: PathBuf },
    /// Print a password hash for `[[api.users]]`.
    User {
        name: String,
        #[arg(long, default_value = "admin")]
        role: String,
    },
    /// Create an API token; prints the secret once and the entry for `[[api.tokens]]`.
    Token {
        name: String,
        #[arg(long, default_value = "viewer")]
        role: String,
    },
    /// Export the compliance log (grid operator limits) as CSV.
    Compliance {
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Export charging sessions as CSV.
    Sessions {
        #[arg(long, default_value_t = 365)]
        days: u64,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Commissioning report: every device, what it reports and controls, the grid
    /// operator signal path (Markdown).
    Report {
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// What the recorded days cost, and would have cost without the battery, without PV
    /// and battery, under other tariffs and with other battery sizes.
    Compare {
        /// Days back from now.
        #[arg(long, default_value_t = 30)]
        days: u64,
        /// Another tariff as `name=file.toml` (the file holds a `[tariff]` table).
        #[arg(long = "tariff")]
        tariffs: Vec<String>,
        /// A battery as `capacity_kwh:power_kw`, e.g. `10:5`.
        #[arg(long = "battery")]
        batteries: Vec<String>,
        /// Print JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// Explicit window instead of `--days`, e.g. 2026-06-01T00:00:00Z.
        #[arg(long, requires = "to")]
        from: Option<jiff::Timestamp>,
        #[arg(long, requires = "from")]
        to: Option<jiff::Timestamp>,
    },
}

fn logging(filter: &str) {
    use tracing_subscriber::Layer;
    let f = tracing_subscriber::EnvFilter::try_new(filter)
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    // Console output follows the filter; the store layer keeps its own minimum level
    // (set from `[logging]`) so the app can show logs below the console level.
    let console = tracing_subscriber::fmt::layer().with_target(false).with_filter(f);
    // Decided per event, so a diagnostic recording switches trace on without a restart.
    let store = logs::StoreLayer.with_filter(
        tracing_subscriber::filter::dynamic_filter_fn(|m, _| logs::wanted(m))
            .with_callsite_filter(|_| tracing::subscriber::Interest::sometimes()),
    );
    tracing_subscriber::registry().with(console).with(store).init();
}

/// Resolves on Ctrl-C or, on Unix, SIGTERM (systemd, containers).
async fn ctrl_c() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("signal handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

fn read_password() -> Result<String> {
    eprint!("Password: ");
    let mut s = String::new();
    std::io::stdin().read_line(&mut s)?;
    let s = s.trim_end_matches(['\n', '\r']).to_owned();
    if s.len() < 8 {
        bail!("use at least eight characters");
    }
    Ok(s)
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    logging(&cli.log);
    match cli.cmd {
        Cmd::Run { listen } => {
            if !cli.config.exists() {
                // First start: a home without devices; the app takes it from here.
                config::save(&cli.config, config::STARTER)?;
                tracing::info!(
                    "no configuration found; wrote {} — open the app to set up your home",
                    cli.config.display()
                );
            }
            let (cfg, text) = config::load(&cli.config, &cli.secrets)?;
            runtime::run(
                cfg,
                text,
                runtime::RunOptions {
                    listen,
                    config_path: Some(cli.config.clone()),
                    secrets_path: Some(cli.secrets.clone()),
                    ..Default::default()
                },
                ctrl_c(),
            )
            .await
        }
        Cmd::DryRun { listen } => {
            let (cfg, text) = config::load(&cli.config, &cli.secrets)?;
            tracing::info!("dry run: decisions are logged, nothing is written to devices");
            runtime::run(
                cfg,
                text,
                runtime::RunOptions {
                    listen,
                    dry_run: true,
                    ..Default::default()
                },
                ctrl_c(),
            )
            .await
        }
        Cmd::Check => {
            let (cfg, _) = config::load(&cli.config, &cli.secrets)?;
            let errs = cfg.validate();
            let mut problems = 0;
            for d in &cfg.devices {
                let config::DeviceDriver::Real(c) = &d.driver else {
                    continue;
                };
                if d.simulated() {
                    continue;
                }
                if matches!(c, openhems_drivers::DriverConfig::Eebus { .. }) {
                    if cfg.eebus.is_none() {
                        println!("device `{}`: EEBUS devices need an [eebus] section", d.id);
                        problems += 1;
                    }
                    continue;
                }
                if let Err(e) = openhems_drivers::build(c, cfg.profiles.as_deref()) {
                    println!("device `{}`: {e}", d.id);
                    problems += 1;
                }
            }
            if errs.is_empty() && problems == 0 {
                println!(
                    "{}: OK ({} assets, {} devices)",
                    cli.config.display(),
                    cfg.assets.len(),
                    cfg.devices.len()
                );
                Ok(())
            } else {
                for e in &errs {
                    println!("{e}");
                }
                bail!("{} problem(s)", errs.len() + problems)
            }
        }
        Cmd::Init { force } => {
            if cli.config.exists() && !force {
                bail!("{} exists (use --force to overwrite)", cli.config.display());
            }
            std::fs::write(&cli.config, config::EXAMPLE)?;
            println!("wrote {} — start with `openhems run`", cli.config.display());
            Ok(())
        }
        Cmd::Discover { subnet, seconds } => discover::run(subnet.as_deref(), seconds).await,
        Cmd::Probe { device } => {
            let (cfg, _) = config::load(&cli.config, &cli.secrets)?;
            let d = cfg
                .devices
                .iter()
                .find(|d| d.id == device)
                .with_context(|| format!("no device `{device}`"))?;
            let world = openhems_sim::World::new(cfg.simulation.clone().unwrap_or_default());
            let mut drv = match (d.simulated_driver(&world), &d.driver) {
                (Some(s), _) => s,
                (None, config::DeviceDriver::Real(c)) => {
                    openhems_drivers::build(c, cfg.profiles.as_deref()).map_err(anyhow::Error::msg)?
                }
                (None, config::DeviceDriver::Sim { .. }) => unreachable!("simulated devices always build"),
            };
            let cx = openhems_driver::DriverCx::new(
                std::sync::Arc::new(openhems_driver::SystemClock),
                std::sync::Arc::new(openhems_http::Client::new()),
            );
            drv.connect(&cx).await?;
            println!("{}", serde_json::to_string_pretty(&drv.describe())?);
            for u in drv.poll(&cx).await? {
                println!("{:<12} {:<28} {}", u.asset, u.channel.to_string(), u.value);
            }
            Ok(())
        }
        Cmd::Simulate { start, listen } => {
            let (cfg, text) = if cli.config.exists() {
                config::load(&cli.config, &cli.secrets)?
            } else {
                (
                    config::parse(config::EXAMPLE, &Default::default())?,
                    config::EXAMPLE.to_owned(),
                )
            };
            let start = start.unwrap_or_else(jiff::Timestamp::now);
            runtime::run(
                cfg,
                text,
                runtime::RunOptions {
                    listen,
                    start: Some(start),
                    ..Default::default()
                },
                ctrl_c(),
            )
            .await
        }
        Cmd::Devices { json } => {
            let list: Vec<serde_json::Value> = openhems_drivers::catalog()
                .iter()
                .map(|e| {
                    serde_json::json!({
                        "id": e.id,
                        "vendor": e.vendor,
                        "model": e.model,
                        "products": e.products,
                        "kinds": openhems_drivers::catalog_kinds(e),
                        "cloud": e.cloud,
                        // Devices tested on real hardware get "hardware"; the rest follow
                        // their manufacturer's documentation.
                        "status": "documented",
                    })
                })
                .collect();
            if json {
                println!("{}", serde_json::to_string_pretty(&list)?);
            } else {
                for e in &list {
                    println!(
                        "{:<16} {:<44} {}",
                        e["vendor"].as_str().unwrap_or(""),
                        e["model"].as_str().unwrap_or(""),
                        e["kinds"]
                            .as_array()
                            .map(|k| k.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "))
                            .unwrap_or_default()
                    );
                }
                println!("{} entries", list.len());
            }
            Ok(())
        }
        Cmd::Backup { to } => {
            let (cfg, _) = config::load(&cli.config, &cli.secrets)?;
            openhems_store::Store::open(&cfg.store.path)?.backup(&to)?;
            println!("backup written to {}", to.display());
            Ok(())
        }
        Cmd::User { name, role } => {
            let role: openhems_api::auth::Role = serde_json::from_value(serde_json::Value::String(role))
                .context("role: viewer, operator or admin")?;
            let pw = read_password()?;
            let u = openhems_api::auth::User {
                name,
                password_hash: openhems_api::auth::hash(&pw),
                role,
            };
            println!("[[api.users]]\n{}", toml::to_string(&u)?);
            Ok(())
        }
        Cmd::Token { name, role } => {
            let role: openhems_api::auth::Role = serde_json::from_value(serde_json::Value::String(role))
                .context("role: viewer, operator or admin")?;
            let secret = openhems_api::auth::new_secret();
            let t = openhems_api::auth::Token {
                name,
                hash: openhems_api::auth::hash(&secret),
                role,
            };
            eprintln!("token (shown once): {secret}");
            println!("[[api.tokens]]\n{}", toml::to_string(&t)?);
            Ok(())
        }
        Cmd::Compliance { out } => {
            let (cfg, _) = config::load(&cli.config, &cli.secrets)?;
            let store = openhems_store::Store::open(&cfg.store.path)?;
            let w = openhems_units::Interval::new(jiff::Timestamp::UNIX_EPOCH, jiff::Timestamp::now());
            let records: Vec<openhems_grid::Record> = store.compliance(w)?;
            let csv = openhems_grid::ComplianceLog { records }.to_csv();
            match out {
                Some(p) => std::fs::write(&p, csv)?,
                None => print!("{csv}"),
            }
            Ok(())
        }
        Cmd::Sessions { days, out } => {
            let (cfg, _) = config::load(&cli.config, &cli.secrets)?;
            let store = openhems_store::Store::open(&cfg.store.path)?;
            let now = jiff::Timestamp::now();
            let w = openhems_units::Interval::new(
                openhems_units::interval::sub(now, std::time::Duration::from_secs(days * 86_400)),
                now,
            );
            let mut csv =
                String::from("start,end,charger,vehicle,identifier,kwh,own_share,cost,co2_kg,max_kw\n");
            for s in store.sessions(w)? {
                csv.push_str(&format!(
                    "{},{},{},{},{},{:.3},{:.3},{:.2},{:.2},{:.1}\n",
                    s.start.map_or(String::new(), |t| t.to_string()),
                    s.end.map_or(String::new(), |t| t.to_string()),
                    s.charger,
                    s.vehicle.as_ref().map_or(String::new(), |v| v.to_string()),
                    s.identifier.clone().unwrap_or_default(),
                    s.energy_wh / 1000.0,
                    s.own_share(),
                    s.cost,
                    s.co2_g / 1000.0,
                    s.max_power_w / 1000.0
                ));
            }
            match out {
                Some(p) => std::fs::write(&p, csv)?,
                None => print!("{csv}"),
            }
            Ok(())
        }
        Cmd::Report { out } => {
            let (cfg, _) = config::load(&cli.config, &cli.secrets)?;
            let md = report::commissioning(&cfg).await;
            match out {
                Some(p) => std::fs::write(&p, md)?,
                None => print!("{md}"),
            }
            Ok(())
        }
        Cmd::Compare {
            days,
            tariffs,
            batteries,
            json,
            from,
            to,
        } => {
            #[derive(serde::Deserialize)]
            struct TariffFile {
                tariff: openhems_tariff::Tariff,
            }
            let (cfg, _) = config::load(&cli.config, &cli.secrets)?;
            let store = openhems_store::Store::open(&cfg.store.path)?;
            let mut others = Vec::new();
            for t in &tariffs {
                let (name, path) = t.split_once('=').context("--tariff name=file.toml")?;
                let text = std::fs::read_to_string(path).with_context(|| path.to_owned())?;
                let f: TariffFile = toml::from_str(&text).with_context(|| path.to_owned())?;
                others.push((name.to_owned(), f.tariff));
            }
            let mut packs = Vec::new();
            for b in &batteries {
                let (c, p) = b.split_once(':').context("--battery capacity_kwh:power_kw")?;
                packs.push((c.parse::<f64>()? * 1000.0, p.parse::<f64>()? * 1000.0));
            }
            let site = cfg.site();
            let cal = openhems_units::Calendar::named(&site.timezone)?;
            let w = match (from, to) {
                (Some(f), Some(t)) => openhems_units::Interval::new(f, t),
                _ => {
                    let today = cal.day_of(cal.date(jiff::Timestamp::now()));
                    openhems_units::Interval::new(
                        openhems_units::interval::sub(
                            today.start,
                            std::time::Duration::from_secs(days * 86_400),
                        ),
                        today.start,
                    )
                }
            };
            let r = analysis::compare(&site, &store, &cfg.tariff, w, &others, &packs);
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                println!("{} – {}", w.start, w.end);
                println!(
                    "{:<36} {:>10} {:>10} {:>10} {:>10}",
                    "", "import kWh", "export kWh", "net €", "vs actual"
                );
                let base = r.first().map_or(0.0, |c| c.cost.total.amount());
                for c in &r {
                    println!(
                        "{:<36} {:>10.1} {:>10.1} {:>10.2} {:>+10.2}",
                        c.label,
                        c.cost.import.as_kwh(),
                        c.cost.export.as_kwh(),
                        c.cost.total.amount(),
                        c.cost.total.amount() - base
                    );
                }
            }
            Ok(())
        }
    }
}
