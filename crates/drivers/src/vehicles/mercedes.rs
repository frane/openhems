//! Mercedes-Benz and smart (#1 to #5 use the smart app) through the Mercedes me cloud.
//!
//! Sign-in needs a captcha, so the household enters the refresh token of a browser
//! sign-in; it renews itself afterwards. Values come as protocol buffers.

use std::collections::BTreeMap;

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;

use super::{CloudVehicle, Cx, VehicleStatus, at};

const ID: &str = "https://id.mercedes-benz.com";

struct Region {
    bff: &'static str,
    widget: &'static str,
    app_version: &'static str,
    app_name: &'static str,
    agent: String,
}

fn region(r: &str) -> Region {
    match r.to_ascii_uppercase().as_str() {
        "APAC" => Region {
            bff: "https://bff.amap-prod.mobilesdk.mercedes-benz.com",
            widget: "https://widget.amap-prod.mobilesdk.mercedes-benz.com",
            app_version: "1.65.0",
            app_name: "mycar-store-ap",
            agent: "mycar-store-ap v1.65.0, ios 26.3, SDK 4.4.2".into(),
        },
        "NORAM" => Region {
            bff: "https://bff.amap-prod.mobilesdk.mercedes-benz.com",
            widget: "https://widget.amap-prod.mobilesdk.mercedes-benz.com",
            app_version: "3.65.1",
            app_name: "mycar-store-us",
            agent: "MyCar/3.65.1 (com.daimler.ris.mercedesme.us.ios; ios 26.3) Alamofire/5.4.0".into(),
        },
        _ => Region {
            bff: "https://bff.emea-prod.mobilesdk.mercedes-benz.com",
            widget: "https://widget.emea-prod.mobilesdk.mercedes-benz.com",
            app_version: "1.65.1 (3174)",
            app_name: "mycar-store-ece",
            agent: "MyCar/1.65.1 (3174) (com.daimler.ris.mercedesme.ece.ios; ios 26.3) Alamofire/5.4.0"
                .into(),
        },
    }
}

fn headers(r: &Region, req: Request) -> Request {
    req.header("Ris-Os-Name", "ios")
        .header("Ris-Os-Version", "26.3")
        .header("Ris-Sdk-Version", "4.4.2")
        .header("Ris-Application-Version", r.app_version)
        .header("X-Applicationname", r.app_name)
        .header("X-Locale", "en-GB")
        .header("X-Trackingid", super::web::random_string(32))
        .header("X-Sessionid", super::web::random_string(32))
        .header("Accept-Language", "en-GB")
        .header("User-Agent", r.agent.clone())
}

/// A decoded attribute: integer or flag.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Attr {
    Int(i64),
    Bool(bool),
}

fn varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let mut x = 0u64;
    for s in 0..10 {
        let byte = *b.get(*i)?;
        *i += 1;
        x |= u64::from(byte & 0x7f) << (7 * s);
        if byte & 0x80 == 0 {
            return Some(x);
        }
    }
    None
}

/// The fields of a protocol buffer message: number, wire type, payload or value.
fn fields(b: &[u8]) -> Vec<(u64, &[u8], u64)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let Some(tag) = varint(b, &mut i) else { break };
        let (n, wt) = (tag >> 3, tag & 7);
        match wt {
            0 => {
                let Some(v) = varint(b, &mut i) else { break };
                out.push((n, &b[0..0], v));
            }
            1 => i += 8,
            2 => {
                let Some(len) = varint(b, &mut i) else { break };
                let end = i + len as usize;
                let Some(p) = b.get(i..end) else { break };
                out.push((n, p, 0));
                i = end;
            }
            5 => i += 4,
            _ => break,
        }
    }
    out
}

/// The `attributes` map (field 11) of a `VEPUpdate`.
pub fn attributes(b: &[u8]) -> BTreeMap<String, Attr> {
    let mut m = BTreeMap::new();
    for (n, entry, _) in fields(b) {
        if n != 11 {
            continue;
        }
        let mut key = None;
        let mut val = None;
        for (k, p, _) in fields(entry) {
            match k {
                1 => key = Some(String::from_utf8_lossy(p).into_owned()),
                2 => {
                    for (f, _, v) in fields(p) {
                        match f {
                            4 => val = Some(Attr::Int(v as i64)),
                            5 => val = Some(Attr::Bool(v != 0)),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        if let (Some(k), Some(v)) = (key, val) {
            m.insert(k, v);
        }
    }
    m
}

#[derive(Default)]
pub struct Mercedes {
    vin: Option<String>,
}

impl Mercedes {
    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        let refresh = cx
            .state
            .str("refresh_token")
            .map(str::to_owned)
            .unwrap_or_else(|| cx.cfg.refresh_token.clone());
        if refresh.is_empty() {
            return Err(Error::Config("refresh token missing".into()));
        }
        let r = region(&cx.cfg.region);
        let req = headers(&r, Request::post(format!("{ID}/as/token.oauth2")))
            .form(&[("grant_type", "refresh_token"), ("refresh_token", &refresh)]);
        let v = cx.json(req).await?;
        cx.state.store_tokens(&v, cx.now)
    }
}

#[async_trait]
impl CloudVehicle for Mercedes {
    fn vendor(&self) -> String {
        "Mercedes-Benz".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        let t = self.token(cx).await?;
        let r = region(&cx.cfg.region);
        if self.vin.is_none() {
            let v = cx
                .json(headers(&r, Request::get(format!("{}/v2/vehicles", r.bff))).bearer(&t))
                .await?;
            let mut all: Vec<&serde_json::Value> = at(&v, "assignedVehicles")
                .as_array()
                .into_iter()
                .flatten()
                .collect();
            for f in at(&v, "fleets").as_array().into_iter().flatten() {
                all.extend(at(f, "bookedVehicles").as_array().into_iter().flatten());
            }
            let ids: Vec<String> = all
                .iter()
                .filter_map(|c| {
                    at(c, "vin")
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .or(at(c, "fin").as_str())
                        .map(str::to_owned)
                })
                .collect();
            self.vin = Some(if cx.cfg.vin.is_empty() {
                ids.first()
                    .cloned()
                    .ok_or_else(|| Error::Config("no vehicle in the account".into()))?
            } else {
                cx.cfg.vin.clone()
            });
        }
        let vin = self.vin.clone().unwrap_or_default();
        let resp = cx
            .session
            .send(
                headers(
                    &r,
                    Request::get(format!("{}/v1/vehicle/{vin}/vehicleattributes", r.widget)),
                )
                .bearer(&t),
            )
            .await?;
        if !resp.is_success() {
            cx.state.remove("access_token");
            return Err(Error::Device(format!("HTTP {}", resp.status)));
        }
        let a = attributes(&resp.body);
        let int = |k: &str| match a.get(k) {
            Some(Attr::Int(i)) => Some(*i as f64),
            _ => None,
        };
        let flag = |k: &str| match a.get(k) {
            Some(Attr::Bool(b)) => Some(*b),
            _ => None,
        };
        Ok(VehicleStatus {
            soc: int("soc"),
            range_km: int("rangeelectric"),
            climate: match (flag("precondNow"), flag("precondActive")) {
                (Some(true), _) | (_, Some(true)) => Some(true),
                (None, None) => None,
                _ => Some(false),
            },
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(key: &str, field: u8, v: u8) -> Vec<u8> {
        let val = vec![field << 3, v];
        let mut e = vec![0x0a, key.len() as u8];
        e.extend(key.as_bytes());
        e.extend([0x12, val.len() as u8]);
        e.extend(val);
        let mut out = vec![(11 << 3) | 2, e.len() as u8];
        out.extend(e);
        out
    }

    #[test]
    fn attribute_map() {
        let mut b = vec![0x08, 0x01];
        b.extend(entry("soc", 4, 73));
        b.extend(entry("precondNow", 5, 1));
        let a = attributes(&b);
        assert_eq!(a.get("soc"), Some(&Attr::Int(73)));
        assert_eq!(a.get("precondNow"), Some(&Attr::Bool(true)));
    }
}
