//! Kia, Hyundai and Genesis through the Connected Car cloud (Europe and Australia).
//!
//! Sign-in uses a refresh token: the makers' sign-in page asks for a captcha, so the
//! household signs in once in a browser and enters the refresh token shown at the end
//! (in the password field). Older cars answer on the `status` API, cars with ccOS on
//! `ccs2/carstatus`.

use async_trait::async_trait;
use base64::Engine;
use openhems_driver::{Error, Result};
use openhems_http::Request;
use openhems_model::Control;

use super::{CloudVehicle, Cx, VehicleStatus, at, num};

pub struct Brand {
    pub name: &'static str,
    pub uri: &'static str,
    pub service_id: &'static str,
    pub service_secret: &'static str,
    pub app_id: &'static str,
    pub cfb: &'static str,
    pub basic: &'static str,
    pub push_type: &'static str,
    pub login_host: &'static str,
    pub token_path: &'static str,
    pub use_basic: bool,
}

pub const KIA: Brand = Brand {
    name: "Kia",
    uri: "https://prd.eu-ccapi.kia.com:8080",
    service_id: "fdc85c00-0a2f-4c64-bcb4-2cfb1500730a",
    service_secret: "secret",
    app_id: "a2b8469b-30a3-4361-8e13-6fceea8fbe74",
    cfb: "wLTVxwidmH8CfJYBWSnHD6E0huk0ozdiuygB4hLkM5XCgzAL1Dk5sE36d/bx5PFMbZs=",
    basic: "ZmRjODVjMDAtMGEyZi00YzY0LWJjYjQtMmNmYjE1MDA3MzBhOnNlY3JldA==",
    push_type: "APNS",
    login_host: "https://idpconnect-eu.kia.com",
    token_path: "/auth/api/v2/user/oauth2/token",
    use_basic: false,
};

pub const HYUNDAI: Brand = Brand {
    name: "Hyundai",
    uri: "https://prd.eu-ccapi.hyundai.com:8080",
    service_id: "6d477c38-3ca4-4cf3-9557-2a1929a94654",
    service_secret: "KUy49XxPzLpLuoK0xhBC77W6VXhmtQR9iQhmIFjjoY4IpxsV",
    app_id: "014d2225-8495-4735-812d-2616334fd15d",
    cfb: "RFtoRq/vDXJmRndoZaZQyfOot7OrIqGVFj96iY2WL3yyH5Z/pUvlUhqmCxD2t+D65SQ=",
    basic: "NmQ0NzdjMzgtM2NhNC00Y2YzLTk1NTctMmExOTI5YTk0NjU0OktVeTQ5WHhQekxwTHVvSzB4aEJDNzdXNlZYaG10UVI5aVFobUlGampvWTRJcHhzVg==",
    push_type: "GCM",
    login_host: "https://idpconnect-eu.hyundai.com",
    token_path: "/auth/api/v2/user/oauth2/token",
    use_basic: false,
};

pub const HYUNDAI_AU: Brand = Brand {
    name: "Hyundai",
    uri: "https://au-apigw.ccs.hyundai.com.au:8080",
    service_id: "855c72df-dfd7-4230-ab03-67cbf902bb1c",
    service_secret: "e6fbwHM32YNbhQl0pviaPp3rf4t3S6k91eceA3MJLdbdThCO",
    app_id: "f9ccfdac-a48d-4c57-bd32-9116963c24ed",
    cfb: "nGDHng3k4Cg9gWV+C+A6Yk/ecDopUNTkGmDpr2qVKAQXx9bvY2/YLoHPfObliK32mZQ=",
    basic: "ODU1YzcyZGYtZGZkNy00MjMwLWFiMDMtNjdjYmY5MDJiYjFjOmU2ZmJ3SE0zMllOYmhRbDBwdmlhUHAzcmY0dDNTNms5MWVjZUEzTUpMZGJkVGhDTw==",
    push_type: "GCM",
    login_host: "https://au-apigw.ccs.hyundai.com.au:8080",
    token_path: "/api/v1/user/oauth2/token",
    use_basic: true,
};

pub const GENESIS: Brand = Brand {
    name: "Genesis",
    uri: "https://prd-eu-ccapi.genesis.com:443",
    service_id: "3020afa2-30ff-412a-aa51-d28fbe901e10",
    service_secret: "FKDdlef2ffdleFEweELFKERiLER2FED21sDdwdgQz6hFESE3",
    app_id: "f11f2b86-e0e7-4851-90df-5600b01d8b70",
    cfb: "RFtoRq/vDXJmRndoZaZQyYo3/qFLtVReW8P7utRPcc0ZxOzOELm9mexvviBk/qqIp4A=",
    basic: "MzAyMGFmYTItMzBmZi00MTJhLWFhNTEtZDI4ZmJlOTAxZTEwOkZLRGRsZWYyZmZkbGVGRXdlRUxGS0VSaUxFUjJGRUQyMXNEZHdkZ1F6NmhGRVNFMw==",
    push_type: "GCM",
    login_host: "https://idpconnect-eu.genesis.com",
    token_path: "/auth/api/v2/user/oauth2/token",
    use_basic: false,
};

pub struct Bluelink {
    b: &'static Brand,
    vehicle: Option<(String, i64, String)>,
}

/// The request stamp: the application id and the time in milliseconds, XOR the brand key.
pub fn stamp(b: &Brand, millis: i64) -> Result<String> {
    let cfb = base64::engine::general_purpose::STANDARD
        .decode(b.cfb)
        .map_err(|e| Error::Config(e.to_string()))?;
    let raw = format!("{}:{millis}", b.app_id);
    if raw.len() != cfb.len() {
        return Err(Error::Protocol("stamp length".into()));
    }
    let x: Vec<u8> = cfb.iter().zip(raw.bytes()).map(|(a, b)| a ^ b).collect();
    Ok(base64::engine::general_purpose::STANDARD.encode(x))
}

impl Bluelink {
    pub fn new(b: &'static Brand) -> Self {
        Self { b, vehicle: None }
    }

    fn api(&self) -> String {
        format!("{}/api/v1/spa", self.b.uri)
    }

    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        let refresh = cx
            .state
            .str("refresh_token")
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if cx.cfg.refresh_token.is_empty() {
                    cx.cfg.password.clone()
                } else {
                    cx.cfg.refresh_token.clone()
                }
            });
        if refresh.is_empty() {
            return Err(Error::Config("refresh token missing".into()));
        }
        let mut form = vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh.as_str()),
        ];
        let mut req = Request::post(format!("{}{}", self.b.login_host, self.b.token_path));
        if self.b.use_basic {
            req = req
                .header("Authorization", format!("Basic {}", self.b.basic))
                .header("Stamp", stamp(self.b, cx.now * 1000)?)
                .header("User-Agent", "okhttp/3.12.0");
        } else {
            form.push(("client_id", self.b.service_id));
            form.push(("client_secret", self.b.service_secret));
        }
        let v = cx.json(req.form(&form)).await?;
        let mut v = v;
        if v["refresh_token"].as_str().is_none_or(str::is_empty) {
            v["refresh_token"] = refresh.into();
        }
        cx.state.store_tokens(&v, cx.now)
    }

    async fn device_id(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(d) = cx.state.str("device_id") {
            return Ok(d.to_owned());
        }
        let push: String = {
            use rand::Rng;
            let mut r = rand::thread_rng();
            (0..64)
                .map(|_| char::from(b"0123456789ABCDEF"[r.gen_range(0..16)]))
                .collect()
        };
        let uuid = super::web::random_string(32);
        let v = cx
            .json(
                Request::post(format!("{}/notifications/register", self.api()))
                    .header("ccsp-service-id", self.b.service_id)
                    .header("ccsp-application-id", self.b.app_id)
                    .header("User-Agent", "okhttp/3.10.0")
                    .header("Stamp", stamp(self.b, cx.now * 1000)?)
                    .json(
                        &serde_json::json!({"pushRegId": push, "pushType": self.b.push_type, "uuid": uuid}),
                    ),
            )
            .await?;
        let d = at(&v, "resMsg/deviceId")
            .as_str()
            .ok_or_else(|| Error::Protocol("no device id".into()))?
            .to_owned();
        cx.state.set("device_id", d.clone());
        cx.state.save();
        Ok(d)
    }

    async fn req(&mut self, cx: &mut Cx<'_>, r: Request) -> Result<Request> {
        let token = self.token(cx).await?;
        let dev = self.device_id(cx).await?;
        Ok(r.header("Authorization", format!("Bearer {token}"))
            .header("ccsp-device-id", dev)
            .header("ccsp-application-id", self.b.app_id)
            .header("offset", "1")
            .header("User-Agent", "okhttp/3.10.0")
            .header("Stamp", stamp(self.b, cx.now * 1000)?))
    }

    async fn vehicle(&mut self, cx: &mut Cx<'_>) -> Result<(String, i64, String)> {
        if let Some(v) = &self.vehicle {
            return Ok(v.clone());
        }
        let r = self
            .req(cx, Request::get(format!("{}/vehicles", self.api())))
            .await?;
        let v = cx.json(r).await?;
        let list = at(&v, "resMsg/vehicles").as_array().cloned().unwrap_or_default();
        let car = list
            .iter()
            .find(|c| cx.cfg.vin.is_empty() || at(c, "vin").as_str() == Some(cx.cfg.vin.as_str()))
            .ok_or_else(|| Error::Config("vehicle not found in the account".into()))?;
        let id = at(car, "vehicleId").as_str().unwrap_or("").to_owned();
        let ccs2 = num(at(car, "ccuCCS2ProtocolSupport")).unwrap_or(0.0) as i64;
        let name = at(car, "vehicleName").as_str().unwrap_or("").to_owned();
        self.vehicle = Some((id, ccs2, name));
        Ok(self.vehicle.clone().expect("set"))
    }
}

/// Status of an older car (`status/latest`).
pub fn parse_status(v: &serde_json::Value) -> VehicleStatus {
    let info = at(v, "resMsg/vehicleStatusInfo");
    let st = at(info, "vehicleStatus");
    let ev = at(st, "evStatus");
    let mut s = VehicleStatus {
        climate: at(st, "airCtrlOn").as_bool().or(at(st, "defrost").as_bool()),
        ..Default::default()
    };
    if !ev.is_null() {
        s.soc = num(at(ev, "batteryStatus"));
        s.charging = at(ev, "batteryCharge").as_bool();
        s.plugged = Some(
            num(at(ev, "batteryPlugin")).unwrap_or(0.0) > 0.0
                || num(at(ev, "chargePortDoorOpenStatus")) == Some(1.0),
        );
        if let Some(r) = at(ev, "drvDistance/0/rangeByFuel/evModeRange").as_object() {
            let x = r.get("value").and_then(num_ref);
            let miles = r.get("unit").and_then(num_ref) == Some(3.0);
            s.range_km = x.map(|x| if miles { x * 1.60934 } else { x });
        }
        s.limit_soc = at(ev, "reservChargeInfos/targetSOClist")
            .as_array()
            .into_iter()
            .flatten()
            .find(|t| num(at(t, "plugType")) == Some(1.0))
            .and_then(|t| num(at(t, "targetSOClevel")));
    }
    let c = at(info, "vehicleLocation/coord");
    s.position = num(at(c, "lat")).zip(num(at(c, "lon")));
    s
}

fn num_ref(v: &serde_json::Value) -> Option<f64> {
    num(v)
}

/// Status of a car with ccOS (`ccs2/carstatus/latest`).
pub fn parse_ccs2(v: &serde_json::Value) -> VehicleStatus {
    let car = at(v, "resMsg/state/Vehicle");
    let g = at(car, "Green");
    let mut s = VehicleStatus {
        range_km: num(at(car, "Drivetrain/FuelSystem/DTE/Total")),
        ..Default::default()
    };
    if !g.is_null() {
        s.soc = num(at(g, "BatteryManagement/BatteryRemain/Ratio"));
        let charging = num(at(g, "ChargingInformation/Charging/RemainTime")).unwrap_or(0.0) > 0.0;
        s.charging = Some(charging);
        s.plugged = Some(charging || num(at(g, "ChargingInformation/ConnectorFastening/State")) == Some(1.0));
        s.limit_soc = num(at(g, "ChargingInformation/TargetSoC/Standard"));
    }
    let c = at(car, "Location/GeoCoord");
    s.position = num(at(c, "Latitude")).zip(num(at(c, "Longitude")));
    s
}

#[async_trait]
impl CloudVehicle for Bluelink {
    fn vendor(&self) -> String {
        self.b.name.into()
    }

    fn model(&self) -> String {
        self.vehicle
            .as_ref()
            .map(|v| v.2.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Vehicle".into())
    }

    fn controls(&self) -> Vec<Control> {
        vec![Control::Start]
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        let (id, ccs2, _) = match self.vehicle(cx).await {
            Ok(v) => v,
            Err(e) => {
                // A refused token is not retried with the same value.
                cx.state.remove("access_token");
                return Err(e);
            }
        };
        if ccs2 != 0 {
            let r = self
                .req(
                    cx,
                    Request::get(format!("{}/vehicles/{id}/ccs2/carstatus/latest", self.api())),
                )
                .await?;
            return Ok(parse_ccs2(&cx.json(r).await?));
        }
        let r = self
            .req(
                cx,
                Request::get(format!("{}/vehicles/{id}/status/latest", self.api())),
            )
            .await?;
        let v = cx.json(r).await?;
        if at(&v, "resCode").as_str() == Some("5031") {
            let r = self
                .req(
                    cx,
                    Request::get(format!("{}/vehicles/{id}/ccs2/carstatus/latest", self.api())),
                )
                .await?;
            return Ok(parse_ccs2(&cx.json(r).await?));
        }
        Ok(parse_status(&v))
    }

    async fn charge(&mut self, cx: &mut Cx<'_>, on: bool) -> Result<()> {
        let (id, ccs2, _) = self.vehicle(cx).await?;
        let action = if on { "start" } else { "stop" };
        let r = if ccs2 != 0 {
            // Cars with ccOS want a control token from the PIN.
            let dev = self.device_id(cx).await?;
            let pin = cx.cfg.pin.clone();
            if pin.is_empty() {
                return Err(Error::Config("PIN needed for charging commands".into()));
            }
            let p = self
                .req(cx, Request::put(format!("{}/api/v1/user/pin?token=", self.b.uri)))
                .await?
                .json(&serde_json::json!({"deviceId": dev, "pin": pin}));
            let t = cx.json(p).await?;
            let ct = at(&t, "controlToken")
                .as_str()
                .ok_or_else(|| Error::Device("PIN refused".into()))?
                .to_owned();
            let mut r = self
                .req(
                    cx,
                    Request::post(format!(
                        "{}/api/v2/spa/vehicles/{id}/ccs2/control/charge",
                        self.b.uri
                    )),
                )
                .await?
                .json(&serde_json::json!({"command": action}));
            r.headers
                .retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
            r.header("Authorization", format!("Bearer {ct}"))
                .header("AuthorizationCCSP", format!("Bearer {ct}"))
                .header("Ccuccs2protocolsupport", ccs2.to_string())
        } else {
            let dev = self.device_id(cx).await?;
            self.req(
                cx,
                Request::post(format!("{}/vehicles/{id}/control/charge", self.api())),
            )
            .await?
            .json(&serde_json::json!({"action": action, "deviceId": dev}))
        };
        let v = cx.json(r).await?;
        match at(&v, "retCode").as_str() {
            Some("S") | None => Ok(()),
            Some(c) => Err(Error::Device(format!("charge command: {c}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_and_both_status_formats() {
        let s = stamp(&KIA, 1_700_000_000_000).unwrap();
        let raw = base64::engine::general_purpose::STANDARD.decode(s).unwrap();
        let cfb = base64::engine::general_purpose::STANDARD.decode(KIA.cfb).unwrap();
        let back: Vec<u8> = raw.iter().zip(cfb).map(|(a, b)| a ^ b).collect();
        assert_eq!(
            String::from_utf8(back).unwrap(),
            format!("{}:1700000000000", KIA.app_id)
        );

        let old = serde_json::json!({"resMsg": {"vehicleStatusInfo": {
            "vehicleStatus": {"airCtrlOn": false, "evStatus": {"batteryCharge": true, "batteryStatus": 64, "batteryPlugin": 1,
              "drvDistance": [{"rangeByFuel": {"evModeRange": {"value": 200, "unit": 1}}}],
              "reservChargeInfos": {"targetSOClist": [{"plugType": 0, "targetSOClevel": 90}, {"plugType": 1, "targetSOClevel": 80}]}}},
            "vehicleLocation": {"coord": {"lat": 52.5, "lon": 13.4}}}}});
        let s = parse_status(&old);
        assert_eq!(
            (s.soc, s.charging, s.plugged, s.range_km, s.limit_soc),
            (Some(64.0), Some(true), Some(true), Some(200.0), Some(80.0))
        );
        assert_eq!(s.position, Some((52.5, 13.4)));

        let new = serde_json::json!({"resMsg": {"state": {"Vehicle": {
            "Green": {"BatteryManagement": {"BatteryRemain": {"Ratio": 71.5}},
                      "ChargingInformation": {"Charging": {"RemainTime": 0}, "ConnectorFastening": {"State": 1}, "TargetSoC": {"Standard": 90}}},
            "Drivetrain": {"FuelSystem": {"DTE": {"Total": 310}}}}}}});
        let s = parse_ccs2(&new);
        assert_eq!(
            (s.soc, s.charging, s.plugged, s.range_km, s.limit_soc),
            (Some(71.5), Some(false), Some(true), Some(310.0), Some(90.0))
        );
    }
}
