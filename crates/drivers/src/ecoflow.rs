//! EcoFlow PowerOcean and Stream through the EcoFlow developer API (access and secret key
//! from the EcoFlow developer console).
//!
//! Requests are signed: the parameters, flattened (`params.quotas[0]=…`, nested keys with
//! dots) and sorted, then `accessKey`, `nonce` and `timestamp`, joined with `&`, hashed
//! with HMAC-SHA256 under the secret key; the hex digest goes in the `sign` header with
//! the other three. Values: POST `/iot-open/sign/device/quota` with the quota names; the
//! Stream's backup reserve: PUT the same path with `cmdId` 17, `cmdFunc` 254 and
//! `cfgBackupReverseSoc` (at least 3 above the discharge limit `cmsMinDsgSoc`).
//!
//! Portable power stations, PowerStream and the Smart Plug read their quotas by family
//! (see [`family`]). A station reports its battery as all inputs minus all outputs
//! (`wattsInSum` − `wattsOutSum`, `powInSumW` − `powOutSumW`), PowerStream as the signed
//! `batInputWatts` (positive while charging, in 0.1 W). Solar inputs are W except where
//! the family says 0.1 W (`mppt.inWatts` on the first Delta and Delta Pro generation, the
//! PowerStream inputs, the Smart Plug's `2_1.watts`).

use async_trait::async_trait;
use hmac::{Hmac, Mac};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use sha2::Sha256;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EcoFlowConfig {
    pub access_key: String,
    pub secret_key: String,
    pub serial: String,
    /// "powerocean", "stream" or a portable family (see [`family`]).
    #[serde(default = "stream")]
    pub kind: String,
    /// "auto", "europe" or "america".
    #[serde(default = "auto")]
    pub region: String,
    #[serde(default = "min_soc")]
    pub min_soc: f64,
    #[serde(default = "max_soc")]
    pub max_soc: f64,
}

fn stream() -> String {
    "stream".into()
}
fn auto() -> String {
    "auto".into()
}
fn min_soc() -> f64 {
    10.0
}
fn max_soc() -> f64 {
    100.0
}

/// Quotas of a portable family.
#[derive(Debug, PartialEq)]
pub struct Family {
    /// State of charge, first one present.
    pub soc: &'static [&'static str],
    /// (all inputs, all outputs) in W.
    pub net: Option<(&'static str, &'static str)>,
    /// Signed battery power (positive while charging) and its scale.
    pub signed: Option<(&'static str, f64)>,
    /// Solar inputs, summed, and their scale.
    pub pv: &'static [&'static str],
    pub pv_scale: f64,
    /// Power of a plug and its scale.
    pub plug: Option<(&'static str, f64)>,
}

const NONE: Family = Family {
    soc: &[],
    net: None,
    signed: None,
    pv: &[],
    pv_scale: 1.0,
    plug: None,
};

/// The quotas of a portable family, `None` for PowerOcean and Stream.
pub fn family(kind: &str) -> Option<Family> {
    let pd = Some(("pd.wattsInSum", "pd.wattsOutSum"));
    Some(match kind {
        // Delta 2, River 2, River 2 Max, River 2 Pro
        "delta2" => Family {
            soc: &["bms_bmsStatus.soc", "pd.soc"],
            net: pd,
            pv: &["mppt.inWatts"],
            ..NONE
        },
        "delta2max" => Family {
            soc: &["bms_bmsStatus.soc", "pd.soc"],
            net: pd,
            pv: &["pd.pv1ChargeWatts", "pd.pv2ChargeWatts"],
            ..NONE
        },
        // Delta Pro, Delta Max, Delta Mini
        "delta_gen1" => Family {
            soc: &["bmsMaster.soc"],
            net: pd,
            pv: &["mppt.inWatts"],
            pv_scale: 0.1,
            ..NONE
        },
        // River Max, River Pro
        "river_gen1" => Family {
            soc: &["bmsMaster.soc"],
            net: pd,
            ..NONE
        },
        "river_mini" => Family {
            soc: &["inv.soc"],
            net: pd,
            ..NONE
        },
        // Delta 3 Max, Delta 3 Max Plus, Delta Pro 3
        "delta3" => Family {
            soc: &["cmsBattSoc", "bmsBattSoc"],
            net: Some(("powInSumW", "powOutSumW")),
            pv: &["powGetPv", "powGetPv2", "powGetPvH", "powGetPvL"],
            ..NONE
        },
        "delta_pro_ultra" => Family {
            soc: &["hs_yj751_pd_appshow_addr.soc"],
            net: Some((
                "hs_yj751_pd_appshow_addr.wattsInSum",
                "hs_yj751_pd_appshow_addr.wattsOutSum",
            )),
            pv: &[
                "hs_yj751_pd_appshow_addr.inLvMpptPwr",
                "hs_yj751_pd_appshow_addr.inHvMpptPwr",
            ],
            ..NONE
        },
        "powerstream" => Family {
            soc: &["20_1.batSoc"],
            signed: Some(("20_1.batInputWatts", 0.1)),
            pv: &["20_1.pv1InputWatts", "20_1.pv2InputWatts"],
            pv_scale: 0.1,
            ..NONE
        },
        "smart_plug" => Family {
            plug: Some(("2_1.watts", 0.1)),
            ..NONE
        },
        _ => return None,
    })
}

impl Family {
    fn names(&self) -> Vec<&'static str> {
        let mut v: Vec<&'static str> = self.soc.to_vec();
        v.extend(self.net.iter().flat_map(|(a, b)| [*a, *b]));
        v.extend(self.signed.iter().map(|x| x.0));
        v.extend(self.pv);
        v.extend(self.plug.iter().map(|x| x.0));
        v
    }

    /// (battery power, state of charge, PV power, plug power) in W and %.
    pub fn read(&self, d: &Json) -> (Option<f64>, Option<f64>, Option<f64>, Option<f64>) {
        let bat = match (self.net, self.signed) {
            (Some((i, o)), _) => num(d, i).zip(num(d, o)).map(|(i, o)| i - o),
            (None, Some((k, f))) => num(d, k).map(|w| w * f),
            _ => None,
        };
        let soc = self.soc.iter().find_map(|k| num(d, k));
        let pvs: Vec<f64> = self.pv.iter().filter_map(|k| num(d, k)).collect();
        let pv = (!pvs.is_empty()).then(|| pvs.iter().sum::<f64>() * self.pv_scale);
        let plug = self.plug.and_then(|(k, f)| num(d, k).map(|w| w * f));
        (bat, soc, pv, plug)
    }
}

/// Quota names (grid, PV, battery power, state of charge) of a device family.
fn keys(kind: &str) -> [&'static str; 4] {
    if kind.eq_ignore_ascii_case("powerocean") {
        ["sysGridPwr", "mpptPwr", "bpPwr", "bpSoc"]
    } else {
        ["powGetSysGrid", "powGetPvSum", "powGetBpCms", "cmsBattSoc"]
    }
}

fn flatten(prefix: &str, v: &Json, out: &mut Vec<String>) {
    match v {
        Json::Object(m) => {
            for (k, x) in m {
                let p = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flatten(&p, x, out);
            }
        }
        Json::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                flatten(&format!("{prefix}[{i}]"), x, out);
            }
        }
        Json::String(s) => out.push(format!("{prefix}={s}")),
        Json::Null => {}
        x => out.push(format!("{prefix}={x}")),
    }
}

/// The text that is signed for a request body.
pub fn sign_text(body: &Json, access: &str, nonce: &str, ts: &str) -> String {
    let mut parts = Vec::new();
    flatten("", body, &mut parts);
    parts.sort();
    let tail = format!("accessKey={access}&nonce={nonce}&timestamp={ts}");
    if parts.is_empty() {
        tail
    } else {
        format!("{}&{tail}", parts.join("&"))
    }
}

pub fn sign(text: &str, secret: &str) -> String {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(secret.as_bytes()).expect("any key length");
    m.update(text.as_bytes());
    m.finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub struct EcoFlow {
    cfg: EcoFlowConfig,
}

impl EcoFlow {
    pub fn new(cfg: EcoFlowConfig) -> Self {
        Self { cfg }
    }

    fn base(&self) -> &'static str {
        match self.cfg.region.as_str() {
            "europe" => "https://api-e.ecoflow.com",
            "america" => "https://api-a.ecoflow.com",
            _ => "https://api.ecoflow.com",
        }
    }

    async fn call(&self, cx: &DriverCx, put: bool, body: Json) -> Result<Json> {
        let nonce = format!("{:06}", rand::random::<u32>() % 1_000_000);
        let ts = cx.now().as_millisecond().to_string();
        let text = sign_text(&body, &self.cfg.access_key, &nonce, &ts);
        let url = format!("{}/iot-open/sign/device/quota", self.base());
        let mut req = if put {
            Request::put(url)
        } else {
            Request::post(url)
        };
        req = req
            .header("Content-Type", "application/json;charset=UTF-8")
            .header("accessKey", &self.cfg.access_key)
            .header("nonce", &nonce)
            .header("timestamp", &ts)
            .header("sign", sign(&text, &self.cfg.secret_key));
        req.body = Some(body.to_string().into_bytes());
        let r = cx.http.send(req).await?;
        r.check()?;
        let v: Json = r.json().map_err(Error::from)?;
        if v.get("code").and_then(Json::as_str) != Some("0") {
            return Err(Error::Device(format!(
                "EcoFlow {}: {}",
                v.get("code").and_then(Json::as_str).unwrap_or("?"),
                v.get("message").and_then(Json::as_str).unwrap_or("")
            )));
        }
        Ok(v)
    }

    async fn quotas(&self, cx: &DriverCx, names: &[&str]) -> Result<Json> {
        let v = self
            .call(
                cx,
                false,
                json!({"sn": self.cfg.serial, "params": {"quotas": names}}),
            )
            .await?;
        Ok(v.get("data").cloned().unwrap_or(Json::Null))
    }

    fn stream(&self) -> bool {
        self.cfg.kind.eq_ignore_ascii_case("stream")
    }
}

fn num(d: &Json, k: &str) -> Option<f64> {
    let v = d.get(k)?;
    v.as_f64().or_else(|| v.as_str()?.trim().parse().ok())
}

#[async_trait]
impl Driver for EcoFlow {
    fn describe(&self) -> DeviceDescription {
        if let Some(f) = family(&self.cfg.kind) {
            let mut assets = Vec::new();
            if f.plug.is_some() {
                assets.push(AssetDescription {
                    key: "plug".into(),
                    kind: AssetKind::Load,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                });
            } else {
                assets.push(AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
                });
            }
            if !f.pv.is_empty() {
                assets.push(AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                });
            }
            return DeviceDescription {
                vendor: "EcoFlow".into(),
                model: self.cfg.kind.clone(),
                serial: Some(self.cfg.serial.clone()),
                firmware: None,
                assets,
            };
        }
        let mut bat = vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)];
        if self.stream() {
            bat.push(Capability::Accepts(Control::Mode));
        }
        DeviceDescription {
            vendor: "EcoFlow".into(),
            model: if self.stream() { "Stream" } else { "PowerOcean" }.into(),
            serial: Some(self.cfg.serial.clone()),
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "grid".into(),
                    kind: AssetKind::Grid,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: bat,
                },
            ],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(30)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        if let Some(f) = family(&self.cfg.kind) {
            return self.quotas(cx, &f.names()).await.map(|_| ());
        }
        self.quotas(cx, &keys(&self.cfg.kind)[..1]).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        if let Some(f) = family(&self.cfg.kind) {
            let d = self.quotas(cx, &f.names()).await?;
            let (bat, soc, pv, plug) = f.read(&d);
            let now = cx.now();
            let mut out = Vec::new();
            let mut push = |a: &str, c, v| out.push(ChannelUpdate::new(a, c, v, now));
            if let Some(w) = bat {
                push("battery", Channel::Power, Value::Power(Power::watts(w)));
            }
            if let Some(p) = soc {
                push("battery", Channel::Soc, Value::Soc(Soc::percent(p)));
            }
            if let Some(w) = pv {
                push("pv", Channel::Power, Value::Power(Power::watts(-w.abs())));
            }
            if let Some(w) = plug {
                push("plug", Channel::Power, Value::Power(Power::watts(w.abs())));
            }
            return Ok(out);
        }
        let k = keys(&self.cfg.kind);
        let d = self.quotas(cx, &k).await?;
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(w) = num(&d, k[0]) {
            out.push(ChannelUpdate::new(
                "grid",
                Channel::Power,
                Value::Power(Power::watts(w)),
                now,
            ));
        }
        if let Some(w) = num(&d, k[1]) {
            out.push(ChannelUpdate::new(
                "pv",
                Channel::Power,
                Value::Power(Power::watts(-w)),
                now,
            ));
        }
        // Positive while charging, as by our convention.
        if let Some(w) = num(&d, k[2]) {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Power,
                Value::Power(Power::watts(w)),
                now,
            ));
        }
        if let Some(s) = num(&d, k[3]) {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Soc,
                Value::Soc(Soc::percent(s)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        if asset != "battery" || control != Control::Mode || !self.stream() {
            return Err(Error::Unsupported(format!("{control}")));
        }
        let d = self.quotas(cx, &["cmsMinDsgSoc", "cmsBattSoc"]).await?;
        let lo = num(&d, "cmsMinDsgSoc").unwrap_or(0.0);
        let reserve = match value {
            Value::Text(t) if t == "hold" => num(&d, "cmsBattSoc").unwrap_or(self.cfg.min_soc),
            Value::Text(t) if t == "charge" => self.cfg.max_soc,
            _ => self.cfg.min_soc,
        };
        let reserve = reserve.max(lo + 3.0).min(100.0).round();
        self.call(
            cx,
            true,
            json!({
                "sn": self.cfg.serial, "cmdId": 17, "cmdFunc": 254,
                "dirDest": 1, "dirSrc": 1, "dest": 2, "needAck": true,
                "params": {"cfgBackupReverseSoc": reserve as i64}
            }),
        )
        .await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        if self.stream() {
            let _ = self
                .apply(cx, "battery", Control::Mode, &Value::Text("normal".into()))
                .await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signing_text() {
        let b = json!({"sn": "HW51", "params": {"quotas": ["a", "b"]}});
        assert_eq!(
            sign_text(&b, "AK", "123456", "1700000000000"),
            "params.quotas[0]=a&params.quotas[1]=b&sn=HW51&accessKey=AK&nonce=123456&timestamp=1700000000000"
        );
        let p = json!({"sn": "X", "needAck": true, "cmdId": 17, "params": {"cfgBackupReverseSoc": 20}});
        assert!(
            sign_text(&p, "k", "n", "t")
                .starts_with("cmdId=17&needAck=true&params.cfgBackupReverseSoc=20&sn=X&")
        );
        assert_eq!(sign("abc", "key").len(), 64);
    }

    #[test]
    fn families() {
        let f = family("delta_gen1").unwrap();
        let d =
            json!({"bmsMaster.soc": 80, "pd.wattsInSum": 500, "pd.wattsOutSum": 120, "mppt.inWatts": 3000});
        assert_eq!(f.read(&d), (Some(380.0), Some(80.0), Some(300.0), None));
        let p = family("powerstream").unwrap();
        let d = json!({"20_1.batSoc": 55, "20_1.batInputWatts": -2500, "20_1.pv1InputWatts": 1200, "20_1.pv2InputWatts": "800"});
        assert_eq!(p.read(&d), (Some(-250.0), Some(55.0), Some(200.0), None));
        assert_eq!(
            family("smart_plug").unwrap().read(&json!({"2_1.watts": 455})).3,
            Some(45.5)
        );
        assert!(family("stream").is_none());
    }
}
