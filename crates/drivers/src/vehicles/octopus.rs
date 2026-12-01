//! Vehicles and chargers controlled by Octopus Energy's Intelligent tariffs (Germany,
//! Italy): state of charge and charge limit from the Kraken API.

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;

use super::{CloudVehicle, Cx, VehicleStatus, at, num};

const DE: &str = "https://api.oeg-kraken.energy/v1/graphql/";
const IT: &str = "https://api.oeit-kraken.energy/v1/graphql/";

pub struct Octopus {
    api: &'static str,
    device: Option<String>,
}

const DEVICES: &str = "query($accountNumber:String!){devices(accountNumber:$accountNumber){id name deviceType status{... on SmartFlexVehicleStatus{stateOfCharge{value} stateOfChargeLimit{upperSocLimit}} ... on SmartFlexChargePointStatus{stateOfCharge{value} stateOfChargeLimit{upperSocLimit}}}}}";

impl Octopus {
    pub fn new(italy: bool) -> Self {
        Self {
            api: if italy { IT } else { DE },
            device: None,
        }
    }

    async fn gql(
        &mut self,
        cx: &mut Cx<'_>,
        token: Option<&str>,
        query: &str,
        vars: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let mut r = Request::post(self.api).json(&serde_json::json!({"query": query, "variables": vars}));
        if let Some(t) = token {
            r = r.header("Authorization", t.to_owned());
        }
        let v = cx.json(r).await?;
        if let Some(e) = v["errors"].as_array().and_then(|e| e.first()) {
            return Err(Error::Device(e["message"].as_str().unwrap_or("error").to_owned()));
        }
        Ok(v["data"].clone())
    }

    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        let (u, p) = (cx.cfg.user.clone(), cx.cfg.password.clone());
        let d = self
            .gql(
                cx,
                None,
                "mutation($email:String!,$password:String!){obtainKrakenToken(input:{email:$email,password:$password}){token}}",
                serde_json::json!({"email": u, "password": p}),
            )
            .await?;
        let t = d["obtainKrakenToken"]["token"]
            .as_str()
            .ok_or_else(|| Error::Device("sign-in refused".into()))?
            .to_owned();
        let exp = super::web::jwt_claims(&t)
            .and_then(|c| c["exp"].as_i64())
            .unwrap_or(cx.now + 3600);
        cx.state.set("access_token", t.clone());
        cx.state.set("expires_at", exp);
        cx.state.save();
        Ok(t)
    }
}

pub fn parse(d: &serde_json::Value) -> VehicleStatus {
    let st = at(d, "status");
    VehicleStatus {
        soc: num(at(st, "stateOfCharge/value")),
        limit_soc: num(at(st, "stateOfChargeLimit/upperSocLimit")),
        ..Default::default()
    }
}

#[async_trait]
impl CloudVehicle for Octopus {
    fn vendor(&self) -> String {
        "Octopus Energy".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        let t = self.token(cx).await?;
        let account = if cx.cfg.account.is_empty() {
            let a = self
                .gql(
                    cx,
                    Some(&t),
                    "query{viewer{accounts{number}}}",
                    serde_json::json!({}),
                )
                .await?;
            at(&a, "viewer/accounts/0/number")
                .as_str()
                .ok_or_else(|| Error::Config("no Octopus account".into()))?
                .to_owned()
        } else {
            cx.cfg.account.clone()
        };
        let d = self
            .gql(
                cx,
                Some(&t),
                DEVICES,
                serde_json::json!({"accountNumber": account}),
            )
            .await?;
        let list = at(&d, "devices").as_array().cloned().unwrap_or_default();
        let known = self
            .device
            .as_deref()
            .and_then(|id| list.iter().find(|x| at(x, "id").as_str() == Some(id)));
        let dev = known
            .or_else(|| list.iter().find(|x| !at(x, "status/stateOfCharge").is_null()))
            .or(list.first())
            .ok_or_else(|| Error::Config("no Intelligent Octopus device".into()))?;
        self.device = at(dev, "id").as_str().map(str::to_owned);
        Ok(parse(dev))
    }
}
