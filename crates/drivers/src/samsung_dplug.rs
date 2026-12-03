//! Older Samsung split air conditioners (AR..HSFS generation, Wi-Fi modules SWL-Bxxx) over
//! the local DPLUG / AC14K protocol: mutual TLS 1.0 on port 2878, one XML message per line
//! (`\r\n`).
//!
//! The module greets with a line containing `DPLUG`, then `InvalidateAccount`.
//! `<Request Type="GetToken" />` hands out a token once the unit is switched on within
//! about 40 s. `<Request Type="AuthToken"><User Token="…"/></Request>` authenticates;
//! `DeviceList` names the `DUID`; `DeviceState` answers `Attr ID Type Value` triples;
//! `DeviceControl` with one `Attr ID Value` writes. Attributes: `AC_FUN_POWER` (On/Off),
//! `AC_FUN_TEMPSET`, `AC_FUN_TEMPNOW`, `AC_OUTDOOR_TEMP` (°F), `AC_ADD2_USEDPOWER`
//! (0.1 kWh, negative without metering), `AC_ADD2_OPTIONCODE` (bit 4: °F display).
//!
//! The module only accepts a client certificate signed by the manufacturer; the user
//! supplies it as PEM (key and chain). TLS 1.0 with legacy ciphers needs OpenSSL, so the
//! connection is only built with the `dplug` feature.

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::{Energy, Temperature};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SamsungDplugConfig {
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
    /// Token of the unit; fetched on first connect (switch the unit on) when empty.
    #[serde(default)]
    pub token: Option<String>,
    /// The manufacturer's client certificate as PEM (private key and certificate chain),
    /// pasted or as the path of a file.
    pub client_certificate: String,
}

fn port() -> u16 {
    2878
}

const OPTION_FAHRENHEIT: i64 = 4;

/// `Attr ID="…" … Value="…"` pairs of a line.
pub fn attrs(line: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut rest = line;
    while let Some(i) = rest.find("Attr ID=\"") {
        rest = &rest[i + 9..];
        let Some(e) = rest.find('"') else { break };
        let id = rest[..e].to_owned();
        let tag_end = rest.find('>').unwrap_or(rest.len());
        if let Some(v) = rest[..tag_end].find("Value=\"") {
            let v = &rest[v + 7..];
            if let Some(ve) = v.find('"') {
                out.insert(id, v[..ve].to_owned());
            }
        }
    }
    out
}

/// The value of `name="…"` in a line.
pub fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let key = format!("{name}=\"");
    let i = line.find(&key)? + key.len();
    let e = line[i..].find('"')?;
    Some(&line[i..i + e])
}

/// PEM blocks rebuilt with line breaks, also from text pasted into a single-line field;
/// a value without a PEM block is read as a file path.
pub fn pem(v: &str) -> Result<String> {
    let text = if v.contains("-----BEGIN") {
        v.to_owned()
    } else {
        std::fs::read_to_string(v.trim())
            .map_err(|e| Error::Config(format!("client certificate {}: {e}", v.trim())))?
    };
    let mut out = String::new();
    let mut rest = text.as_str();
    while let Some(i) = rest.find("-----BEGIN ") {
        rest = &rest[i + 11..];
        let Some(e) = rest.find("-----") else { break };
        let label = rest[..e].to_owned();
        rest = &rest[e + 5..];
        let end = format!("-----END {label}-----");
        let Some(j) = rest.find(&end) else { break };
        let body: String = rest[..j].chars().filter(|c| !c.is_whitespace()).collect();
        rest = &rest[j + end.len()..];
        out.push_str(&format!("-----BEGIN {label}-----\n"));
        for chunk in body.as_bytes().chunks(64) {
            out.push_str(&String::from_utf8_lossy(chunk));
            out.push('\n');
        }
        out.push_str(&end);
        out.push('\n');
    }
    if out.is_empty() {
        return Err(Error::Config("the client certificate holds no PEM block".into()));
    }
    Ok(out)
}

fn f_to_c(f: f64) -> f64 {
    (f - 32.0) / 1.8
}

/// Updates of a device state.
pub fn updates(s: &HashMap<String, String>, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let num = |k: &str| s.get(k).and_then(|v| v.trim().parse::<f64>().ok());
    let fahrenheit = num("AC_ADD2_OPTIONCODE").is_some_and(|o| o as i64 & OPTION_FAHRENHEIT != 0);
    let mut out = Vec::new();
    if let Some(p) = s.get("AC_FUN_POWER") {
        out.push(ChannelUpdate::new(
            "ac",
            Channel::SwitchState,
            Value::Bool(p == "On"),
            now,
        ));
    }
    if let Some(t) = num("AC_FUN_TEMPNOW") {
        let c = if fahrenheit { f_to_c(t) } else { t };
        out.push(ChannelUpdate::new(
            "ac",
            Channel::Temperature(TempRole::Room),
            Value::Temperature(Temperature::celsius(c)),
            now,
        ));
    }
    if let Some(t) = num("AC_OUTDOOR_TEMP") {
        out.push(ChannelUpdate::new(
            "ac",
            Channel::Temperature(TempRole::Outdoor),
            Value::Temperature(Temperature::celsius(f_to_c(t))),
            now,
        ));
    }
    if let Some(e) = num("AC_ADD2_USEDPOWER").filter(|e| *e >= 0.0) {
        out.push(ChannelUpdate::new(
            "ac",
            Channel::EnergyIn,
            Value::Energy(Energy::wh(e * 100.0)),
            now,
        ));
    }
    out
}

/// One exchange on a fresh connection.
#[cfg_attr(not(feature = "dplug"), allow(dead_code))]
enum Job {
    Token,
    State {
        token: String,
        duid: Option<String>,
    },
    Set {
        token: String,
        duid: Option<String>,
        attr: String,
        value: String,
    },
}

/// What a job found: the DUID and the state (or the token).
#[cfg_attr(not(feature = "dplug"), allow(dead_code))]
struct Found {
    duid: Option<String>,
    state: HashMap<String, String>,
    token: Option<String>,
}

#[cfg(feature = "dplug")]
mod tls {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::{Duration, Instant};

    use openssl::pkey::PKey;
    use openssl::ssl::{SslConnector, SslMethod, SslStream, SslVerifyMode, SslVersion};
    use openssl::x509::X509;

    use super::{Error, Found, Job, Result, attrs, field};

    struct Conn {
        s: SslStream<TcpStream>,
        buf: Vec<u8>,
    }

    impl Conn {
        fn line(&mut self, timeout: Duration) -> Result<String> {
            let end = Instant::now() + timeout;
            loop {
                if let Some(i) = self.buf.windows(2).position(|w| w == b"\r\n") {
                    let l: Vec<u8> = self.buf.drain(..i + 2).collect();
                    return Ok(String::from_utf8_lossy(&l[..i]).trim().to_owned());
                }
                let left = end.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(Error::Timeout);
                }
                self.s
                    .get_ref()
                    .set_read_timeout(Some(left))
                    .map_err(|e| Error::Connect(e.to_string()))?;
                let mut chunk = [0u8; 4096];
                match self.s.read(&mut chunk) {
                    Ok(0) => return Err(Error::Protocol("DPLUG: connection closed".into())),
                    Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        return Err(Error::Timeout);
                    }
                    Err(e) => return Err(Error::Connect(e.to_string())),
                }
            }
        }

        fn until(&mut self, needle: &str, timeout: Duration) -> Result<String> {
            let end = Instant::now() + timeout;
            loop {
                let left = end.saturating_duration_since(Instant::now());
                let l = self.line(left)?;
                if l.contains(needle) {
                    return Ok(l);
                }
            }
        }

        fn send(&mut self, m: &str) -> Result<()> {
            self.s
                .write_all(format!("{m}\r\n").as_bytes())
                .map_err(|e| Error::Connect(e.to_string()))
        }
    }

    fn connect(host: &str, port: u16, pem: &str) -> Result<Conn> {
        let ssl = |e: openssl::error::ErrorStack| Error::Connect(format!("TLS: {e}"));
        let key = PKey::private_key_from_pem(pem.as_bytes())
            .map_err(|_| Error::Config("no private key in the client certificate".into()))?;
        let certs = X509::stack_from_pem(pem.as_bytes())
            .map_err(|_| Error::Config("no certificate in the client certificate".into()))?;
        let leaf_at = certs
            .iter()
            .position(|c| c.public_key().is_ok_and(|k| k.public_eq(&key)))
            .ok_or_else(|| Error::Config("the client certificate does not match its key".into()))?;
        let mut b = SslConnector::builder(SslMethod::tls_client()).map_err(ssl)?;
        b.set_verify(SslVerifyMode::NONE);
        b.set_min_proto_version(Some(SslVersion::TLS1)).map_err(ssl)?;
        b.set_cipher_list("HIGH:!DH:!aNULL:@SECLEVEL=0").map_err(ssl)?;
        b.set_certificate(&certs[leaf_at]).map_err(ssl)?;
        for (i, c) in certs.iter().enumerate() {
            if i != leaf_at {
                b.add_extra_chain_cert(c.clone()).map_err(ssl)?;
            }
        }
        b.set_private_key(&key).map_err(ssl)?;
        let connector = b.build();
        let addr = std::net::ToSocketAddrs::to_socket_addrs(&(host, port))
            .map_err(|e| Error::Connect(e.to_string()))?
            .next()
            .ok_or_else(|| Error::Connect(format!("no address for {host}")))?;
        let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(10))
            .map_err(|e| Error::Connect(e.to_string()))?;
        tcp.set_read_timeout(Some(Duration::from_secs(10)))
            .map_err(|e| Error::Connect(e.to_string()))?;
        let mut cfg = connector.configure().map_err(ssl)?;
        cfg.set_verify_hostname(false);
        let s = cfg
            .connect(host, tcp)
            .map_err(|e| Error::Connect(format!("TLS: {e}")))?;
        let mut c = Conn { s, buf: Vec::new() };
        let greeting = c.line(Duration::from_secs(5))?;
        if !greeting.contains("DPLUG") {
            return Err(Error::Protocol(format!("not a DPLUG module: {greeting}")));
        }
        let l = c.line(Duration::from_secs(5))?;
        if !l.contains("InvalidateAccount") {
            c.line(Duration::from_secs(5))?;
        }
        Ok(c)
    }

    fn auth(c: &mut Conn, token: &str) -> Result<()> {
        c.send(&format!(
            r#"<Request Type="AuthToken"><User Token="{token}"/></Request>"#
        ))?;
        for _ in 0..4 {
            let l = c.line(Duration::from_secs(5))?;
            if l.contains(r#"Type="AuthToken""#) && l.contains(r#"Status="Okay""#) {
                return Ok(());
            }
            if l.contains(r#"Status="Fail""#) && l.contains("Auth") {
                return Err(Error::Config("the air conditioner refused the token".into()));
            }
        }
        Err(Error::Protocol("DPLUG: no answer to the token".into()))
    }

    fn duid(c: &mut Conn, known: Option<String>) -> Result<String> {
        if let Some(d) = known {
            return Ok(d);
        }
        c.send(r#"<Request Type="DeviceList"></Request>"#)?;
        let l = c.until("DeviceList", Duration::from_secs(6))?;
        let i = l
            .find("Device DUID=\"")
            .ok_or_else(|| Error::Protocol("DPLUG: no DUID".into()))?;
        field(&l[i..], "DUID")
            .map(str::to_owned)
            .ok_or_else(|| Error::Protocol("DPLUG: no DUID".into()))
    }

    pub(super) fn run(host: &str, port: u16, pem: &str, job: Job) -> Result<Found> {
        let mut c = connect(host, port, pem)?;
        match job {
            Job::Token => {
                c.send(r#"<Request Type="GetToken" />"#)?;
                c.until(r#"Type="GetToken""#, Duration::from_secs(6))?;
                let l = c.until("Token=", Duration::from_secs(60))?;
                let t = field(&l, "Token").ok_or_else(|| Error::Protocol("DPLUG: no token".into()))?;
                Ok(Found {
                    duid: None,
                    state: Default::default(),
                    token: Some(t.to_owned()),
                })
            }
            Job::State { token, duid: d } => {
                auth(&mut c, &token)?;
                let d = duid(&mut c, d)?;
                c.send(&format!(r#"<Request Type="DeviceState" DUID="{d}"></Request>"#))?;
                let l = c.until(r#"Type="DeviceState""#, Duration::from_secs(6))?;
                if !l.contains(r#"Status="Okay""#) {
                    return Err(Error::Protocol(format!("DPLUG: {l}")));
                }
                Ok(Found {
                    duid: Some(d),
                    state: attrs(&l),
                    token: None,
                })
            }
            Job::Set {
                token,
                duid: d,
                attr,
                value,
            } => {
                auth(&mut c, &token)?;
                let d = duid(&mut c, d)?;
                c.send(&format!(
                    r#"<Request Type="DeviceControl"><Control CommandID="cmd" DUID="{d}"><Attr ID="{attr}" Value="{value}" /></Control></Request>"#
                ))?;
                let l = c.until(r#"Type="DeviceControl""#, Duration::from_secs(6))?;
                if !l.contains(r#"Status="Okay""#) {
                    return Err(Error::Protocol(format!("DPLUG refused {attr}={value}")));
                }
                Ok(Found {
                    duid: Some(d),
                    state: Default::default(),
                    token: None,
                })
            }
        }
    }
}

#[cfg(not(feature = "dplug"))]
mod tls {
    use super::{Error, Found, Job, Result};

    pub(super) fn run(_host: &str, _port: u16, _pem: &str, _job: Job) -> Result<Found> {
        Err(Error::Config(
            "this build has no support for Samsung DPLUG (build with the `dplug` feature)".into(),
        ))
    }
}

pub struct SamsungDplug {
    cfg: SamsungDplugConfig,
    state_file: PathBuf,
    token: Option<String>,
    duid: Option<String>,
    fahrenheit: bool,
}

impl SamsungDplug {
    pub fn new(cfg: SamsungDplugConfig, state_dir: Option<PathBuf>) -> Self {
        let tag: String = cfg.host.chars().filter(char::is_ascii_alphanumeric).collect();
        Self {
            state_file: state_dir
                .unwrap_or_else(|| PathBuf::from("."))
                .join(format!("samsung-dplug-{tag}.json")),
            token: cfg.token.clone().filter(|t| !t.trim().is_empty()),
            cfg,
            duid: None,
            fahrenheit: false,
        }
    }

    async fn job(&self, job: Job) -> Result<Found> {
        let host = self.cfg.host.trim().to_owned();
        let port = self.cfg.port;
        let pem = pem(&self.cfg.client_certificate)?;
        tokio::task::spawn_blocking(move || tls::run(&host, port, &pem, job))
            .await
            .map_err(|e| Error::Protocol(e.to_string()))?
    }

    fn save(&self) {
        if let Some(dir) = self.state_file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let body = json!({"token": self.token, "duid": self.duid}).to_string();
        if std::fs::write(&self.state_file, body).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&self.state_file, std::fs::Permissions::from_mode(0o600));
            }
        }
    }

    async fn token(&mut self) -> Result<String> {
        if let Some(t) = &self.token {
            return Ok(t.clone());
        }
        if let Some(v) = std::fs::read(&self.state_file)
            .ok()
            .and_then(|b| serde_json::from_slice::<Json>(&b).ok())
        {
            self.duid = v.get("duid").and_then(Json::as_str).map(str::to_owned);
            if let Some(t) = v.get("token").and_then(Json::as_str) {
                self.token = Some(t.to_owned());
                return Ok(t.to_owned());
            }
        }
        tracing::info!("Samsung DPLUG: switch the air conditioner on now to hand out its token");
        let t = self
            .job(Job::Token)
            .await?
            .token
            .ok_or_else(|| Error::Protocol("DPLUG: no token".into()))?;
        self.token = Some(t.clone());
        self.save();
        Ok(t)
    }

    async fn state(&mut self) -> Result<HashMap<String, String>> {
        let token = self.token().await?;
        let f = self
            .job(Job::State {
                token,
                duid: self.duid.clone(),
            })
            .await?;
        if f.duid != self.duid {
            self.duid = f.duid;
            self.save();
        }
        self.fahrenheit = f
            .state
            .get("AC_ADD2_OPTIONCODE")
            .and_then(|o| o.trim().parse::<i64>().ok())
            .is_some_and(|o| o & OPTION_FAHRENHEIT != 0);
        Ok(f.state)
    }
}

#[async_trait]
impl Driver for SamsungDplug {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Samsung".into(),
            model: "Air conditioner (DPLUG)".into(),
            serial: self.duid.clone(),
            firmware: None,
            assets: vec![AssetDescription {
                key: "ac".into(),
                kind: AssetKind::Load,
                capabilities: vec![
                    Capability::Reads(Channel::SwitchState),
                    Capability::Reads(Channel::Temperature(TempRole::Room)),
                    Capability::Reads(Channel::Temperature(TempRole::Outdoor)),
                    Capability::Reads(Channel::EnergyIn),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::Room)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(60)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.state().await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let s = self.state().await?;
        Ok(updates(&s, cx.now()))
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let (attr, value) = match c {
            Control::Switch => (
                "AC_FUN_POWER",
                if v.as_bool().unwrap_or(false) { "On" } else { "Off" }.to_owned(),
            ),
            Control::TemperatureSetpoint(TempRole::Room) => {
                let t = v
                    .as_temperature()
                    .map(|t| t.c())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
                let raw = if self.fahrenheit {
                    (t * 1.8 + 32.0).round().clamp(60.0, 86.0)
                } else {
                    t.round().clamp(16.0, 30.0)
                };
                ("AC_FUN_TEMPSET", (raw as i64).to_string())
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        let token = self.token().await?;
        self.job(Job::Set {
            token,
            duid: self.duid.clone(),
            attr: attr.into(),
            value,
        })
        .await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_state() {
        let l = r#"<Response Type="DeviceState" Status="Okay"><DeviceState><Device DUID="7825AD1234" GroupID="AC" ModelID="AC"><Attr ID="AC_FUN_POWER" Type="RW" Value="On"/><Attr ID="AC_FUN_TEMPSET" Type="RW" Value="22"/><Attr ID="AC_FUN_TEMPNOW" Type="R" Value="25"/><Attr ID="AC_OUTDOOR_TEMP" Type="R" Value="50"/><Attr ID="AC_ADD2_USEDPOWER" Type="R" Value="1234"/><Attr ID="AC_ADD2_OPTIONCODE" Type="R" Value="16384"/></Device></DeviceState></Response>"#;
        let s = attrs(l);
        assert_eq!(s["AC_FUN_TEMPSET"], "22");
        assert_eq!(field(l, "DUID"), Some("7825AD1234"));
        let u = updates(&s, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u.len(), 4);
        assert_eq!(u[0].value.as_bool(), Some(true));
        assert_eq!(u[1].value.as_temperature().map(|t| t.c()), Some(25.0));
        assert_eq!(u[2].value.as_temperature().map(|t| t.c()), Some(10.0));
        assert_eq!(u[3].value.as_f64(), Some(123_400.0));
        let flat = "Bag Attributes x -----BEGIN PRIVATE KEY----- QUJD REVG -----END PRIVATE KEY----- -----BEGIN CERTIFICATE----- R0hJ -----END CERTIFICATE-----";
        assert_eq!(
            pem(flat).unwrap(),
            "-----BEGIN PRIVATE KEY-----\nQUJDREVG\n-----END PRIVATE KEY-----\n-----BEGIN CERTIFICATE-----\nR0hJ\n-----END CERTIFICATE-----\n"
        );
        // Pushes carry ID and Value without Type.
        assert_eq!(
            attrs(r#"<Update Type="Status"><Attr ID="AC_FUN_POWER" Value="Off"/></Update>"#)["AC_FUN_POWER"],
            "Off"
        );
    }
}
