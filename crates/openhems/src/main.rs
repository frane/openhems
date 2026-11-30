//! OpenHEMS command line.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

mod config;
mod discover;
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
}

fn logging(filter: &str) {
    let f = tracing_subscriber::EnvFilter::try_new(filter)
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(f)
        .with_target(false)
        .init();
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
            let (cfg, text) = config::load(&cli.config, &cli.secrets)?;
            runtime::run(
                cfg,
                text,
                runtime::RunOptions {
                    listen,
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
            let mut drv = match &d.driver {
                config::DeviceDriver::Real(c) => {
                    openhems_drivers::build(c, cfg.profiles.as_deref()).map_err(anyhow::Error::msg)?
                }
                config::DeviceDriver::Sim { sim } => openhems_sim::driver(
                    *sim,
                    &openhems_sim::World::new(cfg.simulation.clone().unwrap_or_default()),
                ),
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
    }
}
