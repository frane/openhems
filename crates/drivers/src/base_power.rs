//! Base Power home batteries through the Base app's cloud (`https://dashboard.baseapis.net`,
//! gRPC-Web with protobuf messages, package `dashboard.mobile.v2`).
//!
//! Sign-in runs through Clerk (`https://clerk.basepowercompany.com`, native client): `POST
//! /v1/client/sign_ins` (form `identifier` = e-mail, `Authorization: Bearer <publishable
//! key>`) answers the client token in the `Authorization` header, the sign-in ID and the
//! e-mail ID of the factor `email_code`; `POST /v1/client/sign_ins/<id>/
//! prepare_first_factor` (form `strategy=email_code`, `email_address_id`) sends the code
//! by e-mail, and `POST /v1/client/sign_ins/<id>/attempt_first_factor` (form
//! `strategy=email_code`, `code`) answers `client.sessions[0].id`. Every Clerk request
//! carries the client token and `x-mobile: 1`; Clerk may hand out a new client token in the
//! `Authorization` header of any answer. `POST /v1/client/sessions/<session>/tokens` answers
//! `{jwt}`, valid for 60 s; 401, 404 or 422 there means the sign-in has ended.
//!
//! RPC: `POST /<service>/<method>` with the frame `0x00`, 4-byte length, message, the
//! headers `authorization: <jwt>`, `content-type: application/grpc-web+proto`,
//! `x-grpc-web: 1`. The answer is the message frame and a trailer frame (flag `0x80`) with
//! `grpc-status` (16: token missing or expired).
//!
//! - `LocationsService/ListLocations` (empty request): `1` repeated location
//!   `{1 address_id}`.
//! - `BatteryService/GetSnapshot` (`{1 address_id}`): `1` snapshot with `1` Wi-Fi and one
//!   state of `2` telemetry unavailable, `3` on grid `{2 power_flow}`, `4` outage
//!   `{2 state_of_energy_percent, 3 power_flow}`, `5` no home power `{2 soe}`, `6`
//!   overcurrent `{2 soe, 3 power_flow}`, `7` overcurrent standby `{2 soe}`.
//!   `power_flow` doubles in kW: `1` from grid (negative is export), `2` from storage
//!   (positive is discharging), `3` from solar, `5` to home. The state of charge is only
//!   sent off grid.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Http, Request, Response};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use sha2::Digest;
use std::path::PathBuf;

const CLERK: &str = "https://clerk.basepowercompany.com";
const CLERK_QUERY: &str = "_is_native=1&_clerk_js_version=5";
const API: &str = "https://dashboard.baseapis.net/dashboard.mobile.v2";
const UA: &str = "Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/125.0.0.0 Mobile Safari/537.36";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BasePowerConfig {
    pub email: String,
    /// Session from the sign-in (`{"client_token", "session_id"}`).
    #[serde(default)]
    pub credentials: String,
    /// Address ID of the site; the first site of the account when empty.
    #[serde(default)]
    pub address_id: Option<String>,
}

fn b64(b: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(b)
}

/// Clerk's publishable key is `pk_live_` and the Base64 of the Clerk domain with `$`.
fn publishable_key() -> String {
    format!("pk_live_{}", b64(b"clerk.basepowercompany.com$"))
}

fn clerk(url: String, auth: &str) -> Request {
    Request::post(url)
        .header("Authorization", auth)
        .header("x-mobile", "1")
        .header("User-Agent", UA)
}

fn rotated(r: &Response, old: &str) -> String {
    r.header("authorization")
        .filter(|t| !t.is_empty())
        .unwrap_or(old)
        .to_owned()
}

/// First step: sends the code by e-mail; returns the state for the second step.
pub async fn sign_in_start(http: &dyn Http, email: &str) -> Result<String> {
    let r = http
        .send(
            clerk(
                format!("{CLERK}/v1/client/sign_ins?{CLERK_QUERY}"),
                &format!("Bearer {}", publishable_key()),
            )
            .form(&[("identifier", email.trim())]),
        )
        .await?;
    if r.status != 200 {
        return Err(Error::Device(format!(
            "Base refused the e-mail address ({})",
            r.status
        )));
    }
    let v: Json = r.json()?;
    let mut token = r.header("authorization").unwrap_or_default().to_owned();
    if token.is_empty() {
        token = v
            .pointer("/client/id")
            .and_then(Json::as_str)
            .unwrap_or_default()
            .to_owned();
    }
    let id = v
        .pointer("/response/id")
        .and_then(Json::as_str)
        .ok_or_else(|| Error::Protocol("Base: no sign-in".into()))?
        .to_owned();
    let email_id = v
        .pointer("/response/supported_first_factors")
        .and_then(Json::as_array)
        .and_then(|f| {
            f.iter()
                .find(|x| x.get("strategy").and_then(Json::as_str) == Some("email_code"))
        })
        .and_then(|x| x.get("email_address_id"))
        .and_then(Json::as_str)
        .ok_or_else(|| Error::Device("Base offers no sign-in code by e-mail for this account".into()))?
        .to_owned();
    let r = http
        .send(
            clerk(
                format!("{CLERK}/v1/client/sign_ins/{id}/prepare_first_factor?{CLERK_QUERY}"),
                &token,
            )
            .form(&[("strategy", "email_code"), ("email_address_id", &email_id)]),
        )
        .await?;
    if r.status != 200 {
        return Err(Error::Device(format!(
            "Base could not send the code ({})",
            r.status
        )));
    }
    let token = rotated(&r, &token);
    Ok(json!({"sign_in_id": id, "client_token": token}).to_string())
}

/// Second step with the code from the e-mail; returns the session.
pub async fn sign_in_finish(http: &dyn Http, code: &str, state: &str) -> Result<String> {
    let s: Json = serde_json::from_str(state).map_err(|_| Error::Config("start the sign-in again".into()))?;
    let id = s.get("sign_in_id").and_then(Json::as_str).unwrap_or_default();
    let token = s.get("client_token").and_then(Json::as_str).unwrap_or_default();
    let r = http
        .send(
            clerk(
                format!("{CLERK}/v1/client/sign_ins/{id}/attempt_first_factor?{CLERK_QUERY}"),
                token,
            )
            .form(&[("strategy", "email_code"), ("code", code.trim())]),
        )
        .await?;
    if r.status != 200 {
        return Err(Error::Device(format!("Base refused the code ({})", r.status)));
    }
    let token = rotated(&r, token);
    let v: Json = r.json()?;
    let session = v
        .pointer("/client/sessions/0/id")
        .and_then(Json::as_str)
        .ok_or_else(|| Error::Protocol("Base: no session".into()))?;
    Ok(json!({"client_token": token, "session_id": session}).to_string())
}

// ---------------------------------------------------------------------------- protobuf

#[derive(Debug, PartialEq)]
enum Field<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Double(f64),
    Other,
}

fn varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let mut r = 0u64;
    for shift in (0..64).step_by(7) {
        let x = *b.get(*i)?;
        *i += 1;
        r |= u64::from(x & 0x7F) << shift;
        if x & 0x80 == 0 {
            return Some(r);
        }
    }
    None
}

fn fields(b: &[u8]) -> Vec<(u64, Field<'_>)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let Some(tag) = varint(b, &mut i) else { break };
        let f = match tag & 7 {
            0 => match varint(b, &mut i) {
                Some(v) => Field::Varint(v),
                None => break,
            },
            1 => match b.get(i..i + 8) {
                Some(x) => {
                    i += 8;
                    Field::Double(f64::from_le_bytes(x.try_into().expect("8 bytes")))
                }
                None => break,
            },
            2 => {
                let Some(n) = varint(b, &mut i) else { break };
                let Some(x) = b.get(i..i + n as usize) else { break };
                i += n as usize;
                Field::Bytes(x)
            }
            5 => {
                if i + 4 > b.len() {
                    break;
                }
                i += 4;
                Field::Other
            }
            _ => break,
        };
        out.push((tag >> 3, f));
    }
    out
}

fn put_varint(mut v: u64, out: &mut Vec<u8>) {
    while v > 0x7F {
        out.push((v as u8 & 0x7F) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// `{1 address_id}`.
pub fn address_request(address: &str) -> Vec<u8> {
    let mut out = vec![0x0A];
    put_varint(address.len() as u64, &mut out);
    out.extend_from_slice(address.as_bytes());
    out
}

/// gRPC-Web frame around a message.
pub fn frame(msg: &[u8]) -> Vec<u8> {
    let mut out = vec![0];
    out.extend_from_slice(&(msg.len() as u32).to_be_bytes());
    out.extend_from_slice(msg);
    out
}

/// The message and the `grpc-status` of a gRPC-Web answer.
pub fn unframe(b: &[u8]) -> (Vec<u8>, Option<String>) {
    let (mut msg, mut status) = (None, None);
    let mut i = 0;
    while i + 5 <= b.len() {
        let flag = b[i];
        let n = u32::from_be_bytes([b[i + 1], b[i + 2], b[i + 3], b[i + 4]]) as usize;
        i += 5;
        let Some(x) = b.get(i..i + n) else { break };
        i += n;
        if flag & 0x80 != 0 {
            for line in String::from_utf8_lossy(x).lines() {
                if let Some((k, v)) = line.split_once(':')
                    && k.trim().eq_ignore_ascii_case("grpc-status")
                {
                    status = Some(v.trim().to_owned());
                }
            }
        } else if msg.is_none() {
            msg = Some(x.to_vec());
        }
    }
    (msg.unwrap_or_default(), status)
}

/// Address IDs from `ListLocations`.
pub fn locations(msg: &[u8]) -> Vec<String> {
    fields(msg)
        .into_iter()
        .filter_map(|(n, f)| match (n, f) {
            (1, Field::Bytes(loc)) => fields(loc).into_iter().find_map(|(m, g)| match (m, g) {
                (1, Field::Bytes(id)) => Some(String::from_utf8_lossy(id).trim().to_owned()),
                _ => None,
            }),
            _ => None,
        })
        .filter(|s| !s.is_empty())
        .collect()
}

/// Values of one snapshot (kW for the flows).
#[derive(Debug, Default, PartialEq)]
pub struct Snapshot {
    pub state: Option<&'static str>,
    pub soc: Option<f64>,
    pub from_grid: Option<f64>,
    pub from_storage: Option<f64>,
    pub from_solar: Option<f64>,
    pub to_home: Option<f64>,
}

/// Parses `GetSnapshot`. Fields left out are zero (protobuf 3).
pub fn snapshot(msg: &[u8]) -> Snapshot {
    let mut s = Snapshot::default();
    let Some(snap) = fields(msg).into_iter().find_map(|(n, f)| match (n, f) {
        (1, Field::Bytes(x)) => Some(x),
        _ => None,
    }) else {
        return s;
    };
    for (n, f) in fields(snap) {
        let Field::Bytes(body) = f else { continue };
        // (name, field of the state of energy, field of the power flow)
        let (name, soe, flow) = match n {
            2 => ("telemetry_unavailable", None, None),
            3 => ("on_grid", None, Some(2)),
            4 => ("outage", Some(2), Some(3)),
            5 => ("no_home_power", Some(2), None),
            6 => ("overcurrent", Some(2), Some(3)),
            7 => ("overcurrent_standby", Some(2), None),
            _ => continue,
        };
        s.state = Some(name);
        if soe.is_some() {
            s.soc = Some(0.0);
        }
        if flow.is_some() {
            s.from_grid = Some(0.0);
            s.from_storage = Some(0.0);
            s.from_solar = Some(0.0);
            s.to_home = Some(0.0);
        }
        for (m, g) in fields(body) {
            match g {
                Field::Varint(v) if Some(m) == soe => s.soc = Some(v as i64 as f64),
                Field::Bytes(pf) if Some(m) == flow => {
                    for (k, x) in fields(pf) {
                        let Field::Double(kw) = x else { continue };
                        match k {
                            1 => s.from_grid = Some(kw),
                            2 => s.from_storage = Some(kw),
                            3 => s.from_solar = Some(kw),
                            5 => s.to_home = Some(kw),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }
    s
}

// ---------------------------------------------------------------------------- driver

pub struct BasePower {
    cfg: BasePowerConfig,
    state_file: PathBuf,
    client_token: String,
    session_id: String,
    jwt: String,
    jwt_until: i64,
    address: Option<String>,
}

impl BasePower {
    pub fn new(cfg: BasePowerConfig, state_dir: Option<PathBuf>) -> Self {
        let tag: String = sha2::Sha256::digest(cfg.credentials.as_bytes())[..4]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let state_file = state_dir
            .unwrap_or_else(|| PathBuf::from("."))
            .join(format!("base-power-{tag}.json"));
        Self {
            cfg,
            state_file,
            client_token: String::new(),
            session_id: String::new(),
            jwt: String::new(),
            jwt_until: 0,
            address: None,
        }
    }

    fn load(&mut self) -> Result<()> {
        if !self.session_id.is_empty() {
            return Ok(());
        }
        let s: Json = serde_json::from_str(self.cfg.credentials.trim())
            .map_err(|_| Error::Config("sign in to Base in the app first".into()))?;
        let get = |v: &Json, k: &str| v.get(k).and_then(Json::as_str).unwrap_or_default().to_owned();
        self.session_id = get(&s, "session_id");
        self.client_token = get(&s, "client_token");
        // Clerk hands out new client tokens: the newest one is kept in the state file.
        if let Some(t) = std::fs::read(&self.state_file)
            .ok()
            .and_then(|b| serde_json::from_slice::<Json>(&b).ok())
            .map(|v| get(&v, "client_token"))
            .filter(|t| !t.is_empty())
        {
            self.client_token = t;
        }
        if self.session_id.is_empty() || self.client_token.is_empty() {
            return Err(Error::Config("sign in to Base in the app first".into()));
        }
        Ok(())
    }

    fn keep(&self) {
        if let Some(dir) = self.state_file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let b = json!({"client_token": self.client_token}).to_string();
        if std::fs::write(&self.state_file, b).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&self.state_file, std::fs::Permissions::from_mode(0o600));
            }
        }
    }

    async fn token(&mut self, cx: &DriverCx, force: bool) -> Result<String> {
        self.load()?;
        let now = cx.now().as_second();
        if !force && !self.jwt.is_empty() && now < self.jwt_until {
            return Ok(self.jwt.clone());
        }
        let r = cx
            .http
            .send(clerk(
                format!(
                    "{CLERK}/v1/client/sessions/{}/tokens?{CLERK_QUERY}",
                    self.session_id
                ),
                &self.client_token,
            ))
            .await?;
        if matches!(r.status, 401 | 404 | 422) {
            return Err(Error::Config(
                "Base sign-in ended: sign in again in the app".into(),
            ));
        }
        r.check()?;
        let t = rotated(&r, &self.client_token);
        if t != self.client_token {
            self.client_token = t;
            self.keep();
        }
        let v: Json = r.json()?;
        self.jwt = v
            .get("jwt")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Protocol("Base: no token".into()))?
            .to_owned();
        self.jwt_until = now + 50;
        Ok(self.jwt.clone())
    }

    async fn rpc(&mut self, cx: &DriverCx, path: &str, msg: &[u8]) -> Result<Vec<u8>> {
        for attempt in 0..2 {
            let jwt = self.token(cx, attempt == 1).await?;
            let mut req = Request::post(format!("{API}/{path}"))
                .header("authorization", jwt)
                .header("content-type", "application/grpc-web+proto")
                .header("x-grpc-web", "1");
            req.body = Some(frame(msg));
            let r = cx.http.send(req).await?;
            if r.status == 401 && attempt == 0 {
                continue;
            }
            r.check()?;
            let status = r.header("grpc-status").map(str::to_owned);
            let (body, trailer) = unframe(&r.body);
            match trailer.or(status).as_deref() {
                None | Some("0") => return Ok(body),
                Some("16") if attempt == 0 => continue,
                Some(s) => return Err(Error::Device(format!("Base: {path} answered status {s}"))),
            }
        }
        Err(Error::Config(
            "Base refused the sign-in: sign in again in the app".into(),
        ))
    }

    async fn site(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(a) = &self.address {
            return Ok(a.clone());
        }
        let a = match self.cfg.address_id.clone().filter(|s| !s.trim().is_empty()) {
            Some(a) => a.trim().to_owned(),
            None => locations(&self.rpc(cx, "LocationsService/ListLocations", &[]).await?)
                .into_iter()
                .next()
                .ok_or_else(|| Error::Config("no site in the Base account".into()))?,
        };
        self.address = Some(a.clone());
        Ok(a)
    }
}

#[async_trait]
impl Driver for BasePower {
    fn describe(&self) -> DeviceDescription {
        let reads = |k: &str, kind, soc| AssetDescription {
            key: k.into(),
            kind,
            capabilities: if soc {
                vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)]
            } else {
                vec![Capability::Reads(Channel::Power)]
            },
        };
        DeviceDescription {
            vendor: "Base Power".into(),
            model: "Home battery (cloud)".into(),
            serial: self.address.clone(),
            firmware: None,
            assets: vec![
                reads("battery", AssetKind::Battery, true),
                reads("pv", AssetKind::Pv, false),
                reads("grid", AssetKind::Grid, false),
                reads("load", AssetKind::Load, false),
            ],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.site(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let a = self.site(cx).await?;
        let s = snapshot(
            &self
                .rpc(cx, "BatteryService/GetSnapshot", &address_request(&a))
                .await?,
        );
        let now = cx.now();
        let w = |kw: f64| Value::Power(Power::watts(kw * 1000.0));
        let mut out = Vec::new();
        if let Some(kw) = s.from_storage {
            // Base: positive is discharging.
            out.push(ChannelUpdate::new("battery", Channel::Power, w(-kw), now));
        }
        if let Some(p) = s.soc {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Soc,
                Value::Soc(Soc::percent(p)),
                now,
            ));
        }
        if let Some(kw) = s.from_solar {
            out.push(ChannelUpdate::new("pv", Channel::Power, w(-kw.abs()), now));
        }
        if let Some(kw) = s.from_grid {
            out.push(ChannelUpdate::new("grid", Channel::Power, w(kw), now));
        }
        if let Some(kw) = s.to_home {
            out.push(ChannelUpdate::new("load", Channel::Power, w(kw.abs()), now));
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, _v: &Value) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{c}")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn double(field: u8, v: f64) -> Vec<u8> {
        let mut o = vec![field << 3 | 1];
        o.extend_from_slice(&v.to_le_bytes());
        o
    }

    fn sub(field: u8, b: &[u8]) -> Vec<u8> {
        let mut o = vec![field << 3 | 2];
        put_varint(b.len() as u64, &mut o);
        o.extend_from_slice(b);
        o
    }

    #[test]
    fn key_and_frames() {
        assert_eq!(publishable_key(), "pk_live_Y2xlcmsuYmFzZXBvd2VyY29tcGFueS5jb20k");
        assert_eq!(address_request("ab"), vec![0x0A, 2, b'a', b'b']);
        let mut answer = frame(&[1, 2]);
        let trailer = b"grpc-status: 16\r\ngrpc-message: x\r\n";
        answer.push(0x80);
        answer.extend_from_slice(&(trailer.len() as u32).to_be_bytes());
        answer.extend_from_slice(trailer);
        assert_eq!(unframe(&answer), (vec![1, 2], Some("16".into())));
        let list = [sub(1, &sub(1, b"addr-1")), sub(1, &sub(1, b"addr-2"))].concat();
        assert_eq!(locations(&list), vec!["addr-1".to_string(), "addr-2".to_string()]);
    }

    #[test]
    fn states() {
        let flow = [double(1, 1.6), double(2, -0.5), double(5, 1.1)].concat();
        let on_grid = sub(1, &sub(3, &sub(2, &flow)));
        let s = snapshot(&on_grid);
        assert_eq!(s.state, Some("on_grid"));
        assert_eq!(
            (s.from_grid, s.from_storage, s.from_solar, s.to_home),
            (Some(1.6), Some(-0.5), Some(0.0), Some(1.1))
        );
        assert_eq!(s.soc, None);
        let outage = sub(1, &sub(4, &[vec![0x10, 71], sub(3, &double(2, 2.0))].concat()));
        let s = snapshot(&outage);
        assert_eq!(
            (s.state, s.soc, s.from_storage),
            (Some("outage"), Some(71.0), Some(2.0))
        );
        let idle = sub(1, &sub(5, &[]));
        assert_eq!(snapshot(&idle).soc, Some(0.0));
    }
}
