//! The public live demo: every visitor gets an openHEMS of their own.
//!
//! A visitor without a demo cookie gets a fresh openHEMS process with the simulated house,
//! its own folder and its own database. Requests and the app's WebSocket are passed on to
//! that process. A process without traffic for a while, or older than the maximum age, is
//! stopped and its folder removed. `/_demo/reset` replaces the visitor's house with a
//! fresh one. The processes run with `OPENHEMS_DEMO=1`, which keeps them to simulated
//! devices.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use clap::Parser;
use http_body_util::{BodyExt, Full, combinators::BoxBody};
use hyper::body::Incoming;
use hyper::header::{self, HeaderValue};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

const COOKIE: &str = "ohdemo";
const EXAMPLE: &str = include_str!("../../../examples/simulation.toml");

#[derive(Parser, Clone)]
#[command(about = "Public live demo of openHEMS: one simulated house per visitor")]
struct Args {
    /// Address the demo listens on.
    #[arg(long, default_value = "0.0.0.0:8080", env = "DEMO_LISTEN")]
    listen: SocketAddr,
    /// The openHEMS binary.
    #[arg(long, default_value = "openhems", env = "DEMO_OPENHEMS")]
    openhems: PathBuf,
    /// Folder for the visitors' houses.
    #[arg(long, default_value = "/tmp/openhems-demo", env = "DEMO_DIR")]
    dir: PathBuf,
    /// Houses running at the same time.
    #[arg(long, default_value_t = 20, env = "DEMO_MAX")]
    max: usize,
    /// Minutes without traffic after which a house is stopped.
    #[arg(long, default_value_t = 20, env = "DEMO_IDLE_MIN")]
    idle_min: u64,
    /// Minutes after which a house is stopped in any case.
    #[arg(long, default_value_t = 120, env = "DEMO_MAX_AGE_MIN")]
    max_age_min: u64,
}

struct House {
    port: u16,
    dir: PathBuf,
    child: Child,
    started: Instant,
    seen: Instant,
    sockets: Arc<AtomicUsize>,
    /// A request came back with the house's cookie: someone is using it.
    visited: bool,
}

struct Demo {
    args: Args,
    houses: Mutex<HashMap<String, House>>,
    starting: AtomicUsize,
}

type Body = BoxBody<Bytes, hyper::Error>;

fn full(text: impl Into<Bytes>) -> Body {
    Full::new(text.into()).map_err(|never| match never {}).boxed()
}

fn page(status: StatusCode, refresh: Option<u32>, title: &str, text: &str) -> Response<Body> {
    let meta = refresh
        .map(|s| format!(r#"<meta http-equiv="refresh" content="{s}">"#))
        .unwrap_or_default();
    let html = format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">{meta}<title>openHEMS demo</title>
<style>body{{margin:0;min-height:100vh;display:grid;place-items:center;background:#faf7ef;color:#171727;font:16px/1.5 ui-sans-serif,system-ui,sans-serif}}main{{max-width:34rem;padding:24px}}h1{{font-size:22px;margin:0 0 8px}}p{{margin:0;color:#555467}}a{{color:#1914bf}}</style></head>
<body><main><h1>{title}</h1><p>{text}</p></main></body></html>"#
    );
    let mut r = Response::new(full(html));
    *r.status_mut() = status;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn cookie_of(req: &Request<Incoming>) -> Option<String> {
    req.headers()
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == COOKIE)
        .map(|(_, v)| v.to_owned())
}

fn set_cookie(req_https: bool, id: &str) -> HeaderValue {
    let secure = if req_https { "; Secure" } else { "" };
    HeaderValue::from_str(&format!("{COOKIE}={id}; Path=/; HttpOnly; SameSite=Lax{secure}"))
        .expect("cookie header")
}

fn session_id() -> String {
    use rand::Rng;
    const A: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut r = rand::thread_rng();
    (0..24).map(|_| A[r.gen_range(0..A.len())] as char).collect()
}

/// The demo configuration of one house: the simulated household, listening locally, with
/// simulated market prices and its own simulated sky instead of outside services. The seed
/// is 32 bits: TOML integers end at `i64::MAX`.
pub fn house_config(port: u16, seed: u32) -> String {
    EXAMPLE
        // Every visitor's household lives its own life.
        .replace(
            "realistic = true\n",
            &format!("realistic = true\nseed = {seed}\n"),
        )
        .replace(
            "listen = \"0.0.0.0:8080\"",
            &format!("listen = \"127.0.0.1:{port}\""),
        )
        .replace("path = \"openhems-simulation.sqlite\"", "path = \"house.sqlite\"")
        .replace(
            "provider = \"energy_charts\"\nzone = \"DE-LU\"",
            "provider = \"simulation\"\ntimezone = \"Europe/Berlin\"",
        )
        .replace("weather = [{ provider = \"open_meteo\" }]\n", "weather = []\n")
        .replace("co2_country = \"de\"\n", "")
}

fn free_port() -> Result<u16> {
    let l = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(l.local_addr()?.port())
}

impl Demo {
    /// Starts a house and waits until it answers.
    async fn start_house(&self) -> Result<(String, u16)> {
        let id = session_id();
        let port = free_port()?;
        let dir = self.args.dir.join(&id);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(
            dir.join("openhems.toml"),
            house_config(port, rand::random::<u32>()),
        )?;
        let child = Command::new(&self.args.openhems)
            .args(["--config", "openhems.toml", "--secrets", "secrets.toml", "run"])
            .current_dir(&dir)
            .env("OPENHEMS_DEMO", "1")
            .env("OPENHEMS_LOG", "warn")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("starting {}", self.args.openhems.display()))?;
        let mut house = House {
            port,
            dir,
            child,
            started: Instant::now(),
            seen: Instant::now(),
            sockets: Arc::new(AtomicUsize::new(0)),
            visited: false,
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
                break;
            }
            if let Ok(Some(status)) = house.child.try_wait() {
                remove(house).await;
                bail!("house ended at start: {status}");
            }
            if Instant::now() > deadline {
                remove(house).await;
                bail!("house did not answer within 30 s");
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        tracing::info!(session = %&id[..6], port, "house started");
        self.houses.lock().await.insert(id.clone(), house);
        Ok((id, port))
    }

    /// A new house if there is room, counting the ones still starting. The start runs on
    /// its own task: a visitor who leaves while the house boots (or a crawler that hangs up)
    /// must not leave the count of starting houses raised, or the demo stays "busy" with
    /// no house running.
    async fn new_house(self: &Arc<Self>) -> Option<Result<(String, u16)>> {
        {
            let houses = self.houses.lock().await;
            if houses.len() + self.starting.load(Ordering::SeqCst) >= self.args.max {
                return None;
            }
            self.starting.fetch_add(1, Ordering::SeqCst);
        }
        struct Starting(Arc<Demo>);
        impl Drop for Starting {
            fn drop(&mut self) {
                self.0.starting.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let guard = Starting(self.clone());
        let task = tokio::spawn(async move {
            let r = guard.0.start_house().await;
            drop(guard);
            r
        });
        Some(
            task.await
                .unwrap_or_else(|e| Err(anyhow::anyhow!("starting a house: {e}"))),
        )
    }

    async fn end_house(&self, id: &str) {
        let h = self.houses.lock().await.remove(id);
        if let Some(h) = h {
            remove(h).await;
        }
    }

    /// Stops houses nobody uses any more, or that ran their maximum time.
    async fn reap(&self) {
        let idle = Duration::from_secs(self.args.idle_min * 60);
        let max_age = Duration::from_secs(self.args.max_age_min * 60);
        let gone: Vec<House> = {
            let mut houses = self.houses.lock().await;
            let ids: Vec<String> = houses
                .iter_mut()
                .filter_map(|(id, h)| {
                    // A house nobody came back to (the visitor left while it started, or
                    // a crawler) gives its place up after two minutes.
                    let idle = if h.visited {
                        idle
                    } else {
                        idle.min(Duration::from_secs(120))
                    };
                    let quiet = h.sockets.load(Ordering::SeqCst) == 0 && h.seen.elapsed() > idle;
                    let ended = matches!(h.child.try_wait(), Ok(Some(_)));
                    (quiet || ended || h.started.elapsed() > max_age).then(|| id.clone())
                })
                .collect();
            ids.iter().filter_map(|id| houses.remove(id)).collect()
        };
        for h in gone {
            tracing::info!(port = h.port, "house stopped");
            remove(h).await;
        }
    }

    async fn handle(self: Arc<Self>, req: Request<Incoming>) -> Result<Response<Body>, hyper::Error> {
        let https = req
            .headers()
            .get("x-forwarded-proto")
            .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"https"));
        let path = req.uri().path().to_owned();
        if path == "/_demo/health" {
            let n = self.houses.lock().await.len();
            return Ok(Response::new(full(format!("ok {n}/{}\n", self.args.max))));
        }
        let id = cookie_of(&req);
        if path == "/_demo/reset" {
            if let Some(old) = &id {
                self.end_house(old).await;
            }
            let mut r = Response::new(full(""));
            *r.status_mut() = StatusCode::SEE_OTHER;
            r.headers_mut()
                .insert(header::LOCATION, HeaderValue::from_static("/"));
            r.headers_mut().insert(
                header::SET_COOKIE,
                HeaderValue::from_static("ohdemo=; Path=/; Max-Age=0"),
            );
            return Ok(r);
        }
        let known = match &id {
            Some(i) => {
                let mut houses = self.houses.lock().await;
                houses.get_mut(i).map(|h| {
                    h.seen = Instant::now();
                    h.visited = true;
                    (h.port, h.sockets.clone())
                })
            }
            None => None,
        };
        let (port, sockets, new_id) = match known {
            Some((p, s)) => (p, s, None),
            None => {
                if path == "/robots.txt" {
                    return Ok(Response::new(full("User-agent: *\nDisallow: /\n")));
                }
                // Only a page view starts a house: files, API calls and sockets without a
                // house (crawlers, an app page left open from an earlier house) do not.
                let wants_page = req.method() == hyper::Method::GET
                    && req
                        .headers()
                        .get(header::ACCEPT)
                        .and_then(|v| v.to_str().ok())
                        .is_some_and(|a| a.contains("text/html"));
                if is_upgrade(&req) || !wants_page {
                    return Ok(page(StatusCode::GONE, None, "Demo ended", "Reload the page."));
                }
                match self.new_house().await {
                    None => {
                        return Ok(page(
                            StatusCode::SERVICE_UNAVAILABLE,
                            Some(20),
                            "The demo is busy",
                            "All demo houses are in use right now. This page tries again in 20 seconds.",
                        ));
                    }
                    Some(Err(e)) => {
                        tracing::error!("starting a house: {e:#}");
                        return Ok(page(
                            StatusCode::SERVICE_UNAVAILABLE,
                            Some(10),
                            "The demo did not start",
                            "Something went wrong. This page tries again in 10 seconds.",
                        ));
                    }
                    Some(Ok((i, p))) => {
                        let s = self.houses.lock().await.get(&i).map(|h| h.sockets.clone());
                        (p, s.unwrap_or_default(), Some(i))
                    }
                }
            }
        };
        let mut resp = match forward(req, port, sockets).await {
            Ok(r) => r,
            Err(e) => {
                tracing::debug!("passing on: {e:#}");
                // The house restarts after some settings changes.
                page(
                    StatusCode::BAD_GATEWAY,
                    Some(2),
                    "One moment",
                    "Your demo house is restarting.",
                )
            }
        };
        if let Some(i) = new_id {
            resp.headers_mut()
                .append(header::SET_COOKIE, set_cookie(https, &i));
        }
        Ok(resp)
    }
}

fn is_upgrade(req: &Request<Incoming>) -> bool {
    req.headers()
        .get(header::UPGRADE)
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"websocket"))
}

async fn remove(mut h: House) {
    let _ = h.child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(5), h.child.wait()).await;
    if let Err(e) = tokio::fs::remove_dir_all(&h.dir).await {
        tracing::debug!(dir = %h.dir.display(), "removing: {e}");
    }
}

/// Passes one request to the house, including a WebSocket upgrade.
async fn forward(mut req: Request<Incoming>, port: u16, sockets: Arc<AtomicUsize>) -> Result<Response<Body>> {
    let stream = TcpStream::connect(("127.0.0.1", port)).await?;
    let (mut send, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(async move {
        if let Err(e) = conn.with_upgrades().await {
            tracing::debug!("house connection: {e}");
        }
    });
    let upgrade = is_upgrade(&req);
    let client_side = upgrade.then(|| hyper::upgrade::on(&mut req));
    let mut resp = send.send_request(req).await?;
    if let Some(client_side) = client_side
        && resp.status() == StatusCode::SWITCHING_PROTOCOLS
    {
        let house_side = hyper::upgrade::on(&mut resp);
        tokio::spawn(async move {
            let (Ok(a), Ok(b)) = (client_side.await, house_side.await) else {
                return;
            };
            sockets.fetch_add(1, Ordering::SeqCst);
            let _ = tokio::io::copy_bidirectional(&mut TokioIo::new(a), &mut TokioIo::new(b)).await;
            sockets.fetch_sub(1, Ordering::SeqCst);
        });
    }
    Ok(resp.map(|b| b.boxed()))
}

fn clean_dir(dir: &Path) -> Result<()> {
    if dir.exists() {
        for e in std::fs::read_dir(dir)? {
            let p = e?.path();
            if p.is_dir() {
                let _ = std::fs::remove_dir_all(p);
            }
        }
    }
    std::fs::create_dir_all(dir)?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("DEMO_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let args = Args::parse();
    // Houses of an earlier run are gone with their processes.
    clean_dir(&args.dir)?;
    let listener = TcpListener::bind(args.listen).await?;
    tracing::info!(listen = %args.listen, max = args.max, "demo ready");
    let demo = Arc::new(Demo {
        args,
        houses: Mutex::new(HashMap::new()),
        starting: AtomicUsize::new(0),
    });
    let reaper = demo.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            reaper.reap().await;
        }
    });
    let shutdown = demo.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        let all: Vec<House> = shutdown.houses.lock().await.drain().map(|(_, h)| h).collect();
        for h in all {
            remove(h).await;
        }
        std::process::exit(0);
    });
    loop {
        let (stream, _) = listener.accept().await?;
        let demo = demo.clone();
        tokio::spawn(async move {
            let svc = hyper::service::service_fn(move |req| demo.clone().handle(req));
            if let Err(e) = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), svc)
                .with_upgrades()
                .await
            {
                tracing::debug!("visitor connection: {e}");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn house_listens_locally_with_its_own_database() {
        let c = house_config(41234, 7);
        assert!(c.contains("listen = \"127.0.0.1:41234\""));
        assert!(c.contains("path = \"house.sqlite\""));
        assert!(!c.contains("0.0.0.0:8080"));
        // Nothing from outside: simulated prices and sky.
        assert!(c.contains("provider = \"simulation\""));
        assert!(!c.contains("energy_charts") && !c.contains("open_meteo") && !c.contains("co2_country"));
        assert_eq!(session_id().len(), 24);
    }

    #[test]
    fn every_seed_gives_a_valid_configuration() {
        for seed in [0, 7, u32::MAX] {
            let c = house_config(41234, seed);
            assert!(c.parse::<toml::Table>().is_ok(), "seed {seed}");
        }
    }
}
