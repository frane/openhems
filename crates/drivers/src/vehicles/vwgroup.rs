//! Volkswagen, Audi, Škoda, SEAT and Cupra through the EU Data Act portal of the group.
//!
//! The portal is no live service: once the household has enabled data sharing in the
//! browser, it stores a zipped JSON dataset about every 15 minutes with the data points
//! that changed. The driver downloads new datasets and merges them.

use std::collections::BTreeMap;
use std::io::Read;

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;

use super::{CloudVehicle, Cx, VehicleStatus, at, vwid};

const BASE: &str = "https://eu-data-act.vwgroup-datahub.com";
/// Datasets fetched on the first run.
const BACKFILL: usize = 8;

pub struct Brand {
    pub key: &'static str,
    pub name: &'static str,
    pub client_id: &'static str,
    pub state: &'static str,
}

pub const BRANDS: &[Brand] = &[
    Brand {
        key: "vw",
        name: "Volkswagen",
        client_id: "9b58543e-1c15-4193-91d5-8a14145bebb0@apps_vw-dilab_com",
        state: "VOLKSWAGEN_PASSENGER_CARS",
    },
    Brand {
        key: "audi",
        name: "Audi",
        client_id: "cc29b87a-5e9a-4362-aecf-5adea6b01bbb@apps_vw-dilab_com",
        state: "AUDI",
    },
    Brand {
        key: "skoda_dataact",
        name: "Škoda",
        client_id: "3ea88bf9-1d4e-4a68-b3ad-4098c1f1d246@apps_vw-dilab_com",
        state: "SKODA",
    },
    Brand {
        key: "seat",
        name: "SEAT",
        client_id: "f85e5b69-e3b2-43aa-9c0d-1b7d0e0b576f@apps_vw-dilab_com",
        state: "SEAT",
    },
    Brand {
        key: "cupra",
        name: "Cupra",
        client_id: "f85e5b69-e3b2-43aa-9c0d-1b7d0e0b576f@apps_vw-dilab_com",
        state: "CUPRA",
    },
];

pub fn brand(key: &str) -> Option<&'static Brand> {
    BRANDS.iter().find(|b| b.key == key)
}

/// A merged data point: value, its time, and the dataset counter it came with.
#[derive(Clone, Debug, PartialEq)]
struct Point {
    value: String,
    ts: String,
    seq: u64,
}

pub struct VwGroup {
    b: &'static Brand,
    signed_in: bool,
    vin: Option<String>,
    name: Option<String>,
    identifier: Option<String>,
    after: String,
    seq: u64,
    /// By key and by field name.
    data: BTreeMap<String, Point>,
}

/// The first JSON file of a zip archive.
pub fn unzip_json(b: &[u8]) -> Option<Vec<u8>> {
    let mut i = 0;
    while i + 30 <= b.len() {
        if b[i..i + 4] != [0x50, 0x4b, 0x03, 0x04] {
            break;
        }
        let u16le = |o: usize| u16::from_le_bytes([b[i + o], b[i + o + 1]]) as usize;
        let u32le =
            |o: usize| u32::from_le_bytes([b[i + o], b[i + o + 1], b[i + o + 2], b[i + o + 3]]) as usize;
        let flags = u16le(6);
        let method = u16le(8);
        let mut size = u32le(18);
        let name_len = u16le(26);
        let extra = u16le(28);
        let name = String::from_utf8_lossy(b.get(i + 30..i + 30 + name_len)?).to_ascii_lowercase();
        let start = i + 30 + name_len + extra;
        if flags & 0x08 != 0 && size == 0 {
            // Size in a data descriptor: take it from the central directory.
            size = central_size(b, &name)?;
        }
        let data = b.get(start..start + size)?;
        if name.ends_with(".json") {
            return match method {
                0 => Some(data.to_vec()),
                8 => {
                    let mut out = Vec::new();
                    flate2::read::DeflateDecoder::new(data)
                        .read_to_end(&mut out)
                        .ok()?;
                    Some(out)
                }
                _ => None,
            };
        }
        i = start + size + if flags & 0x08 != 0 { 16 } else { 0 };
    }
    None
}

fn central_size(b: &[u8], name: &str) -> Option<usize> {
    let mut i = 0;
    while i + 46 <= b.len() {
        if b[i..i + 4] == [0x50, 0x4b, 0x01, 0x02] {
            let u16le = |o: usize| u16::from_le_bytes([b[i + o], b[i + o + 1]]) as usize;
            let size = u32::from_le_bytes([b[i + 20], b[i + 21], b[i + 22], b[i + 23]]) as usize;
            let n = u16le(28);
            let entry = String::from_utf8_lossy(b.get(i + 46..i + 46 + n)?).to_ascii_lowercase();
            if entry == name {
                return Some(size);
            }
            i += 46 + n + u16le(30) + u16le(32);
        } else {
            i += 1;
        }
    }
    None
}

impl VwGroup {
    pub fn new(b: &'static Brand) -> Self {
        Self {
            b,
            signed_in: false,
            vin: None,
            name: None,
            identifier: None,
            after: String::new(),
            seq: 0,
            data: BTreeMap::new(),
        }
    }

    async fn login(&mut self, cx: &mut Cx<'_>) -> Result<()> {
        cx.session.clear_cookies();
        let (user, pw) = (cx.cfg.user.clone(), cx.cfg.password.clone());
        let state = format!("de__en__{}", self.b.state);
        let redirect = format!("{BASE}/login");
        // The sign-in ends on the portal itself, which sets its session cookies.
        let r = vwid::login(
            cx.session,
            vwid::AUTHORIZE,
            &[
                ("client_id", self.b.client_id),
                ("response_type", "code"),
                ("scope", "openid cars profile"),
                ("redirect_uri", &redirect),
                ("prompt", "login"),
                ("state", &state),
            ],
            &user,
            &pw,
        )
        .await;
        // The sign-in ends on the portal's user page.
        let landed = r?.landed;
        if !landed.is_some_and(|u| {
            u.host_str() == Some("eu-data-act.vwgroup-datahub.com") && u.path().ends_with("user.html")
        }) {
            return Err(Error::Device(
                "sign-in did not reach the EU Data Act portal: open it once in the browser and confirm the consent".into(),
            ));
        }
        self.signed_in = true;
        Ok(())
    }

    async fn get(
        &mut self,
        cx: &mut Cx<'_>,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<openhems_http::Response> {
        if !self.signed_in {
            self.login(cx).await?;
        }
        let mk = || {
            let mut r = Request::get(url.to_owned()).header("Accept", "application/json");
            for (k, v) in headers {
                r = r.header(*k, *v);
            }
            r
        };
        let r = cx.session.send(mk()).await?;
        if r.status == 401 || r.status == 403 {
            self.login(cx).await?;
            return cx.session.send(mk()).await;
        }
        Ok(r)
    }

    fn merge(&mut self, doc: &serde_json::Value) {
        self.seq += 1;
        let mut newest: BTreeMap<String, Point> = BTreeMap::new();
        for p in at(doc, "Data").as_array().into_iter().flatten() {
            let value = match &p["value"] {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Null => continue,
                v => v.to_string(),
            };
            if value.is_empty() {
                continue;
            }
            let ts = p["timestampUtc"].as_str().unwrap_or("").to_owned();
            let pt = Point {
                value,
                ts: ts.clone(),
                seq: self.seq,
            };
            for id in [p["key"].as_str(), p["dataFieldName"].as_str()]
                .into_iter()
                .flatten()
            {
                if id.is_empty() {
                    continue;
                }
                if newest.get(id).is_none_or(|e| e.ts <= ts) {
                    newest.insert(id.to_owned(), pt.clone());
                }
            }
        }
        self.data.extend(newest);
    }

    /// The most recently delivered of several data points.
    fn lookup(&self, ids: &[&str]) -> Option<&str> {
        ids.iter()
            .filter_map(|i| self.data.get(*i))
            .max_by_key(|p| p.seq)
            .map(|p| p.value.as_str())
    }

    fn number(&self, ids: &[&str]) -> Option<f64> {
        self.lookup(ids).and_then(|v| v.trim().parse().ok())
    }

    pub fn status_now(&self) -> VehicleStatus {
        let soc = self
            .number(&[
                "506cb83e-f99f-3af3-bbeb-0429b69a78d9",
                "battery_level_HV.value",
                "state_of_charge",
                "0a18a053-b4b0-3db1-be44-a6c5dba629b1",
            ])
            .or_else(|| {
                let c = self.number(&["energy_contents.current_energy_content.physical_value"])?;
                let m = self.number(&["energy_contents.maximal_energy_content.physical_value"])?;
                (m > 0.0 && (0.0..=m).contains(&c)).then(|| c / m * 100.0)
            });
        let plugged = self
            .lookup(&["plug_state", "charging_plug1_connectionstate"])
            .map(|v| v.eq_ignore_ascii_case("connected"));
        let mut charging = self
            .lookup(&["charging_state", "charging_state_report.current_charge_state"])
            .map(|v| {
                v.to_ascii_uppercase().contains("CHARGING_HV")
                    || v.eq_ignore_ascii_case("charging")
                    || v.eq_ignore_ascii_case("conservationCharging")
                    || v.eq_ignore_ascii_case("CHARGE_STATE_CONSERVATION_CHARGING")
            });
        if charging != Some(true)
            && let Some(s) = self.lookup(&["charging_state_report.charging_scenario"])
        {
            let u = s.to_ascii_uppercase();
            if u.ends_with("_ACTIVE") {
                charging = Some(true);
            } else if u.ends_with("_FINISHED") {
                charging = Some(false);
            }
        }
        let mut limit_ids = vec!["settings.target_soc"];
        if self.lookup(&["setting.bcam_activation"]) == Some("BCAM_ACTIVATION_ACTIVATED") {
            limit_ids.push("battery_care_mode.charge_bcam_threshold");
        }
        VehicleStatus {
            soc,
            range_km: self.number(&[
                "cruising_range_secondary_engine",
                "cruising_range_primary_engine",
                "cruising_range_combined",
                "0ca40e18-0564-3eda-bcc0-7aee9ef44f04",
            ]),
            plugged: plugged.or(charging.filter(|c| *c)),
            charging,
            limit_soc: self.number(&limit_ids),
            ..Default::default()
        }
    }
}

#[async_trait]
impl CloudVehicle for VwGroup {
    fn vendor(&self) -> String {
        self.b.name.into()
    }

    fn model(&self) -> String {
        self.name.clone().unwrap_or_else(|| "Vehicle".into())
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        if self.vin.is_none() {
            let r = self
                .get(
                    cx,
                    &format!("{BASE}/proxy_api/consent/me/vehicles?viewPosition=FRONT_LEFT"),
                    &[],
                )
                .await?;
            let v: serde_json::Value =
                serde_json::from_slice(&r.body).map_err(|e| Error::Protocol(e.to_string()))?;
            let list = v
                .as_array()
                .cloned()
                .or_else(|| v["vehicles"].as_array().cloned())
                .unwrap_or_default();
            let vin_of = |c: &serde_json::Value| {
                c["vin"]
                    .as_str()
                    .or(c["vehicleIdentificationNumber"].as_str())
                    .unwrap_or("")
                    .to_owned()
            };
            let car = list
                .iter()
                .find(|c| cx.cfg.vin.is_empty() || vin_of(c) == cx.cfg.vin)
                .ok_or_else(|| Error::Config("vehicle not linked in the EU Data Act portal".into()))?;
            self.vin = Some(vin_of(car));
            self.name = ["nickName", "vehicleNickname", "nickname", "modelName"]
                .iter()
                .find_map(|k| car[*k].as_str().filter(|s| !s.is_empty()))
                .map(str::to_owned);
        }
        let vin = self.vin.clone().unwrap_or_default();
        if self.identifier.is_none() {
            let r = self
                .get(
                    cx,
                    &format!("{BASE}/proxy_api/euda-apim/datarequest/vehicles/{vin}/metadata/partial"),
                    &[],
                )
                .await?;
            if r.status == 404 {
                return Err(Error::Config(
                    "no data request set up: enable data sharing in the EU Data Act portal".into(),
                ));
            }
            let v: serde_json::Value =
                serde_json::from_slice(&r.body).map_err(|e| Error::Protocol(e.to_string()))?;
            self.identifier = v["Identifier"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if self.identifier.is_none() {
                return Err(Error::Config("no data request for this vehicle".into()));
            }
        }
        let id = self.identifier.clone().unwrap_or_default();
        let r = self
            .get(
                cx,
                &format!("{BASE}/proxy_api/euda-apim/datadelivery/vehicles/{vin}/{id}/list"),
                &[("type", "partial")],
            )
            .await?;
        if r.status != 404 {
            let v: serde_json::Value =
                serde_json::from_slice(&r.body).map_err(|e| Error::Protocol(e.to_string()))?;
            let mut files: Vec<(String, String)> = v
                .as_array()
                .cloned()
                .or_else(|| v["files"].as_array().cloned())
                .unwrap_or_default()
                .iter()
                .filter_map(|f| {
                    Some((
                        f["name"].as_str()?.to_owned(),
                        f["createdOn"].as_str().unwrap_or("").to_owned(),
                    ))
                })
                .filter(|(n, _)| !n.to_ascii_lowercase().ends_with("_no_content_found.zip"))
                .collect();
            files.sort_by(|a, b| a.1.cmp(&b.1));
            let pending: Vec<(String, String)> = if self.after.is_empty() {
                files.iter().rev().take(BACKFILL).rev().cloned().collect()
            } else {
                files.into_iter().filter(|(_, c)| *c > self.after).collect()
            };
            for (name, created) in pending {
                let z = self
                    .get(
                        cx,
                        &format!("{BASE}/proxy_api/euda-apim/datadelivery/vehicles/{vin}/{id}/download"),
                        &[("filename", &name), ("type", "partial")],
                    )
                    .await?;
                if !z.is_success() {
                    break;
                }
                if let Some(doc) = unzip_json(&z.body).and_then(|j| serde_json::from_slice(&j).ok()) {
                    self.merge(&doc);
                }
                if created > self.after {
                    self.after = created;
                }
            }
        }
        if self.data.is_empty() {
            return Err(Error::Device("no dataset delivered yet".into()));
        }
        Ok(self.status_now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn datasets_unzip_and_merge() {
        let json = br#"{"vin":"V1","Data":[
            {"key":"506cb83e-f99f-3af3-bbeb-0429b69a78d9","dataFieldName":"battery_state_report.soc","value":"64","timestampUtc":"2026-12-01T10:00:00Z"},
            {"key":"k2","dataFieldName":"plug_state","value":"connected","timestampUtc":"2026-12-01T10:00:00Z"},
            {"key":"k3","dataFieldName":"charging_state_report.charging_scenario","value":"CHARGING_SCENARIO_ACTIVE","timestampUtc":"2026-12-01T10:00:00Z"},
            {"key":"k4","dataFieldName":"cruising_range_primary_engine","value":"280","timestampUtc":"2026-12-01T10:00:00Z"}]}"#;
        let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(json).unwrap();
        let comp = enc.finish().unwrap();
        let name = b"data.json";
        let mut z = vec![0x50, 0x4b, 0x03, 0x04, 20, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        z.extend((comp.len() as u32).to_le_bytes());
        z.extend((json.len() as u32).to_le_bytes());
        z.extend((name.len() as u16).to_le_bytes());
        z.extend(0u16.to_le_bytes());
        z.extend(name);
        z.extend(&comp);
        let doc: serde_json::Value = serde_json::from_slice(&unzip_json(&z).unwrap()).unwrap();
        let mut v = VwGroup::new(brand("vw").unwrap());
        v.merge(&doc);
        let s = v.status_now();
        assert_eq!(
            (s.soc, s.plugged, s.charging, s.range_km),
            (Some(64.0), Some(true), Some(true), Some(280.0))
        );
    }
}
