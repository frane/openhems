//! Device drivers and the registry that builds them from configuration.

use std::path::Path;

use openhems_driver::Driver;
use openhems_driver::http_json::{HttpDriver, HttpProfile};
use openhems_driver::modbus::{Endpoint, open};
use openhems_driver::mqtt::{Broker, MqttDriver, MqttProfile};
use openhems_driver::profile::{Profile, ProfileDriver};
use serde::{Deserialize, Serialize};

pub mod composite;
pub mod discovery;
pub mod eebus;
pub mod fronius;
pub mod goe;
pub mod gpio;
pub mod keba;
pub mod knx;
pub mod meters;
pub mod ocpp;
pub mod opendtu;
pub mod semp;
pub mod shelly;
pub mod sigenergy;
pub mod sunspec;
pub mod tesla;

/// Modbus profiles shipped with OpenHEMS.
pub const MODBUS_PROFILES: &[(&str, &str)] = &[
    ("abb-b2x", include_str!("../../../profiles/abb-b2x.toml")),
    (
        "abb-terra-ac",
        include_str!("../../../profiles/abb-terra-ac.toml"),
    ),
    ("alfen-eve", include_str!("../../../profiles/alfen-eve.toml")),
    (
        "alpha-ess-smile",
        include_str!("../../../profiles/alpha-ess-smile.toml"),
    ),
    (
        "askoheat-plus",
        include_str!("../../../profiles/askoheat-plus.toml"),
    ),
    ("bender-cc", include_str!("../../../profiles/bender-cc.toml")),
    ("bg-ds100", include_str!("../../../profiles/bg-ds100.toml")),
    (
        "carlo-gavazzi-em24",
        include_str!("../../../profiles/carlo-gavazzi-em24.toml"),
    ),
    (
        "carlo-gavazzi-em340",
        include_str!("../../../profiles/carlo-gavazzi-em340.toml"),
    ),
    (
        "cfos-power-brain",
        include_str!("../../../profiles/cfos-power-brain.toml"),
    ),
    (
        "chint-dtsu666",
        include_str!("../../../profiles/chint-dtsu666.toml"),
    ),
    (
        "deye-hybrid-3p",
        include_str!("../../../profiles/deye-hybrid-3p.toml"),
    ),
    ("e3dc", include_str!("../../../profiles/e3dc.toml")),
    (
        "eastron-sdm120",
        include_str!("../../../profiles/eastron-sdm120.toml"),
    ),
    (
        "eastron-sdm630",
        include_str!("../../../profiles/eastron-sdm630.toml"),
    ),
    (
        "eltako-dsz15dm",
        include_str!("../../../profiles/eltako-dsz15dm.toml"),
    ),
    ("em2go-home", include_str!("../../../profiles/em2go-home.toml")),
    ("etrel-inch", include_str!("../../../profiles/etrel-inch.toml")),
    ("finder-7m38", include_str!("../../../profiles/finder-7m38.toml")),
    ("fox-ess-h3", include_str!("../../../profiles/fox-ess-h3.toml")),
    ("goodwe-et", include_str!("../../../profiles/goodwe-et.toml")),
    (
        "growatt-hybrid",
        include_str!("../../../profiles/growatt-hybrid.toml"),
    ),
    (
        "heidelberg-energy-control",
        include_str!("../../../profiles/heidelberg-energy-control.toml"),
    ),
    (
        "huawei-sun2000",
        include_str!("../../../profiles/huawei-sun2000.toml"),
    ),
    (
        "idm-navigator",
        include_str!("../../../profiles/idm-navigator.toml"),
    ),
    (
        "inepro-pro380",
        include_str!("../../../profiles/inepro-pro380.toml"),
    ),
    ("janitza-b23", include_str!("../../../profiles/janitza-b23.toml")),
    (
        "keba-p30-modbus",
        include_str!("../../../profiles/keba-p30-modbus.toml"),
    ),
    (
        "keba-p40-modbus",
        include_str!("../../../profiles/keba-p40-modbus.toml"),
    ),
    (
        "kostal-plenticore",
        include_str!("../../../profiles/kostal-plenticore.toml"),
    ),
    (
        "lambda-heatpump",
        include_str!("../../../profiles/lambda-heatpump.toml"),
    ),
    ("lg-therma-v", include_str!("../../../profiles/lg-therma-v.toml")),
    (
        "mennekes-amtron-4you",
        include_str!("../../../profiles/mennekes-amtron-4you.toml"),
    ),
    (
        "mennekes-amtron-compact",
        include_str!("../../../profiles/mennekes-amtron-compact.toml"),
    ),
    (
        "modbus-relay-8",
        include_str!("../../../profiles/modbus-relay-8.toml"),
    ),
    (
        "mypv-ac-thor",
        include_str!("../../../profiles/mypv-ac-thor.toml"),
    ),
    ("mypv-elwa-2", include_str!("../../../profiles/mypv-elwa-2.toml")),
    ("mypv-elwa-e", include_str!("../../../profiles/mypv-elwa-e.toml")),
    (
        "nibe-s-series",
        include_str!("../../../profiles/nibe-s-series.toml"),
    ),
    (
        "orno-or-we-516",
        include_str!("../../../profiles/orno-or-we-516.toml"),
    ),
    ("peblar", include_str!("../../../profiles/peblar.toml")),
    (
        "phoenix-charx",
        include_str!("../../../profiles/phoenix-charx.toml"),
    ),
    (
        "phoenix-ev-eth",
        include_str!("../../../profiles/phoenix-ev-eth.toml"),
    ),
    (
        "schneider-charge-pro",
        include_str!("../../../profiles/schneider-charge-pro.toml"),
    ),
    (
        "schneider-evlink-pro",
        include_str!("../../../profiles/schneider-evlink-pro.toml"),
    ),
    (
        "schneider-iem3000",
        include_str!("../../../profiles/schneider-iem3000.toml"),
    ),
    (
        "siemens-pac2200",
        include_str!("../../../profiles/siemens-pac2200.toml"),
    ),
    (
        "siemens-versicharge",
        include_str!("../../../profiles/siemens-versicharge.toml"),
    ),
    ("sma-battery", include_str!("../../../profiles/sma-battery.toml")),
    (
        "socomec-countis",
        include_str!("../../../profiles/socomec-countis.toml"),
    ),
    (
        "sofar-hyd-g3",
        include_str!("../../../profiles/sofar-hyd-g3.toml"),
    ),
    (
        "solaredge-storage",
        include_str!("../../../profiles/solaredge-storage.toml"),
    ),
    (
        "solax-hybrid",
        include_str!("../../../profiles/solax-hybrid.toml"),
    ),
    (
        "solax-x3-evc",
        include_str!("../../../profiles/solax-x3-evc.toml"),
    ),
    (
        "solis-hybrid",
        include_str!("../../../profiles/solis-hybrid.toml"),
    ),
    (
        "stiebel-isg-wpm",
        include_str!("../../../profiles/stiebel-isg-wpm.toml"),
    ),
    (
        "sungrow-ac-charger",
        include_str!("../../../profiles/sungrow-ac-charger.toml"),
    ),
    ("sungrow-sh", include_str!("../../../profiles/sungrow-sh.toml")),
    ("varta", include_str!("../../../profiles/varta.toml")),
    (
        "vestel-evc04",
        include_str!("../../../profiles/vestel-evc04.toml"),
    ),
    ("victron-gx", include_str!("../../../profiles/victron-gx.toml")),
    (
        "wallbe-eco-pro",
        include_str!("../../../profiles/wallbe-eco-pro.toml"),
    ),
    (
        "webasto-next",
        include_str!("../../../profiles/webasto-next.toml"),
    ),
];

/// HTTP profiles shipped with OpenHEMS.
pub const HTTP_PROFILES: &[(&str, &str)] = &[
    ("ahoydtu", include_str!("../../../profiles/ahoydtu-http.toml")),
    (
        "apsystems-ez1",
        include_str!("../../../profiles/apsystems-ez1-http.toml"),
    ),
    (
        "enphase-envoy",
        include_str!("../../../profiles/enphase-envoy-http.toml"),
    ),
    (
        "homeassistant-meter",
        include_str!("../../../profiles/homeassistant-meter-http.toml"),
    ),
    (
        "homeassistant-switch",
        include_str!("../../../profiles/homeassistant-switch-http.toml"),
    ),
    (
        "homeassistant-vehicle",
        include_str!("../../../profiles/homeassistant-vehicle-http.toml"),
    ),
    (
        "homewizard-kwh",
        include_str!("../../../profiles/homewizard-kwh-http.toml"),
    ),
    (
        "homewizard-p1",
        include_str!("../../../profiles/homewizard-p1-http.toml"),
    ),
    (
        "kostal-piko",
        include_str!("../../../profiles/kostal-piko-http.toml"),
    ),
    ("openevse", include_str!("../../../profiles/openevse-http.toml")),
    (
        "powerfox-cloud",
        include_str!("../../../profiles/powerfox-cloud-http.toml"),
    ),
    (
        "powerfox-local",
        include_str!("../../../profiles/powerfox-local-http.toml"),
    ),
    ("senec", include_str!("../../../profiles/senec-http.toml")),
    ("smartevse", include_str!("../../../profiles/smartevse-http.toml")),
    ("smartfox", include_str!("../../../profiles/smartfox-http.toml")),
    ("sonnen", include_str!("../../../profiles/sonnen-http.toml")),
    ("tasmota", include_str!("../../../profiles/tasmota-http.toml")),
    (
        "tesla-powerwall",
        include_str!("../../../profiles/tesla-powerwall-http.toml"),
    ),
    (
        "volkszaehler",
        include_str!("../../../profiles/volkszaehler-http.toml"),
    ),
    ("warp", include_str!("../../../profiles/warp-http.toml")),
    ("youless", include_str!("../../../profiles/youless-http.toml")),
];

/// MQTT profiles shipped with OpenHEMS.
pub const MQTT_PROFILES: &[(&str, &str)] = &[
    ("tasmota", include_str!("../../../profiles/tasmota-mqtt.toml")),
    ("teslamate", include_str!("../../../profiles/teslamate-mqtt.toml")),
];

fn lookup(list: &[(&str, &str)], name: &str, dir: Option<&Path>) -> Result<String, String> {
    if let Some((_, s)) = list.iter().find(|(id, _)| *id == name) {
        return Ok((*s).to_owned());
    }
    let p = Path::new(name);
    let candidates = [Some(p.to_path_buf()), dir.map(|d| d.join(format!("{name}.toml")))];
    for c in candidates.into_iter().flatten() {
        if c.exists() {
            return std::fs::read_to_string(&c).map_err(|e| format!("{}: {e}", c.display()));
        }
    }
    Err(format!("unknown profile `{name}`"))
}

pub fn modbus_profile(name: &str, dir: Option<&Path>) -> Result<Profile, String> {
    Profile::parse(&lookup(MODBUS_PROFILES, name, dir)?).map_err(|e| e.to_string())
}

/// Driver configuration, one per device.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "driver", rename_all = "snake_case")]
pub enum DriverConfig {
    /// Any device described by a Modbus profile.
    Modbus {
        profile: String,
        #[serde(flatten)]
        endpoint: Endpoint,
        #[serde(default)]
        unit: Option<u8>,
    },
    Sunspec {
        #[serde(flatten)]
        endpoint: Endpoint,
        #[serde(default = "unit1")]
        unit: u8,
        #[serde(default)]
        invert_meter: bool,
    },
    Sigenergy {
        host: String,
        #[serde(default = "port502")]
        port: u16,
        #[serde(default)]
        unit: Option<u8>,
    },
    Keba {
        host: String,
        /// Failsafe: seconds of silence and the current to fall back to.
        #[serde(default)]
        failsafe_s: Option<u32>,
        #[serde(default)]
        failsafe_a: Option<f64>,
    },
    GoE {
        host: String,
    },
    Shelly(shelly::ShellyConfig),
    /// SEMP appliances and gateways (HTTP/XML).
    Semp(semp::SempConfig),
    /// KNX group objects over a KNXnet/IP tunnel.
    Knx(knx::KnxConfig),
    /// GPIO lines of the host as relays and contacts.
    Gpio(gpio::GpioConfig),
    Fronius {
        host: String,
    },
    Opendtu {
        host: String,
        #[serde(default)]
        password: Option<String>,
    },
    Http {
        profile: String,
        base_url: String,
        #[serde(default)]
        username: Option<String>,
        #[serde(default)]
        password: Option<String>,
        #[serde(default)]
        secret: Option<String>,
        /// Values for `{name}` placeholders in the profile's paths and bodies (e.g. the
        /// entity ids of a Home Assistant profile).
        #[serde(default)]
        params: std::collections::BTreeMap<String, String>,
    },
    Mqtt {
        profile: String,
        broker: Broker,
        #[serde(default)]
        prefix: String,
    },
    /// A utility meter interface: SML, DSMR P1 or IEC 62056-21 D0.
    Meter {
        protocol: meters::Protocol,
        #[serde(flatten)]
        link: meters::Link,
    },
    /// A charge point connecting to the OCPP central system.
    Ocpp {
        /// The charge point id (last part of its connection URL).
        charge_point: String,
        #[serde(default = "sixteen")]
        max_current: f64,
    },
    /// A device speaking EEBUS (LPC Controllable System, MPC Monitored Unit).
    Eebus {
        ski: String,
        #[serde(default = "heat_pump")]
        kind: openhems_model::AssetKind,
    },
    /// A Tesla vehicle through the Fleet API.
    Tesla(tesla::TeslaConfig),
    /// SG-Ready from two switch outputs of other devices.
    SgReadyRelays {
        a: Box<DriverConfig>,
        a_key: String,
        b: Box<DriverConfig>,
        b_key: String,
    },
}

fn heat_pump() -> openhems_model::AssetKind {
    openhems_model::AssetKind::HeatPump
}

fn sixteen() -> f64 {
    16.0
}

/// Services shared between drivers (one OCPP server for all charge points).
#[derive(Clone, Default)]
pub struct Shared {
    pub ocpp: ocpp::Server,
    pub eebus: Option<eebus::Eebus>,
    /// Directory for small driver state (rotating cloud tokens).
    pub state_dir: Option<std::path::PathBuf>,
}

fn unit1() -> u8 {
    1
}
fn port502() -> u16 {
    502
}

/// Builds a driver. `profiles` is an optional directory with user profiles.
pub fn build(cfg: &DriverConfig, profiles: Option<&Path>) -> Result<Box<dyn Driver>, String> {
    build_with(cfg, profiles, &Shared::default())
}

/// Builds a driver with shared services.
pub fn build_with(
    cfg: &DriverConfig,
    profiles: Option<&Path>,
    shared: &Shared,
) -> Result<Box<dyn Driver>, String> {
    Ok(match cfg {
        DriverConfig::Modbus {
            profile,
            endpoint,
            unit,
        } => Box::new(ProfileDriver::new(
            modbus_profile(profile, profiles)?,
            open(endpoint),
            *unit,
        )),
        DriverConfig::Sunspec {
            endpoint,
            unit,
            invert_meter,
        } => Box::new(sunspec::SunSpec::new(
            sunspec::SunSpecConfig {
                unit: *unit,
                invert_meter: *invert_meter,
                revert_s: 120,
            },
            open(endpoint),
        )),
        DriverConfig::Sigenergy { host, port, unit } => Box::new(sigenergy::Sigenergy::new(
            open(&Endpoint::Tcp {
                host: host.clone(),
                port: *port,
            }),
            *unit,
        )),
        DriverConfig::Keba {
            host,
            failsafe_s,
            failsafe_a,
        } => Box::new(keba::Keba::new(
            host,
            failsafe_s.map(|s| (s, (failsafe_a.unwrap_or(0.0) * 1000.0) as u32)),
        )),
        DriverConfig::GoE { host } => Box::new(goe::GoE::new(host)),
        DriverConfig::Tesla(c) => Box::new(tesla::Tesla::new(c.clone(), shared.state_dir.clone())),
        DriverConfig::Shelly(c) => Box::new(shelly::Shelly::new(c.clone())),
        DriverConfig::Semp(c) => Box::new(semp::Semp::new(c.clone())),
        DriverConfig::Knx(c) => Box::new(knx::Knx::new(c.clone()).map_err(|e| e.to_string())?),
        DriverConfig::Gpio(c) => Box::new(gpio::Gpio::new(c.clone())),
        DriverConfig::Fronius { host } => Box::new(fronius::Fronius::new(host)),
        DriverConfig::Opendtu { host, password } => Box::new(opendtu::OpenDtu::new(host, password.clone())),
        DriverConfig::Http {
            profile,
            base_url,
            username,
            password,
            secret,
            params,
        } => {
            let p =
                HttpProfile::parse(&lookup(HTTP_PROFILES, profile, profiles)?).map_err(|e| e.to_string())?;
            let auth = username.clone().zip(password.clone());
            Box::new(HttpDriver::new(p, base_url, auth, secret.clone()).with_params(params.clone()))
        }
        DriverConfig::Mqtt {
            profile,
            broker,
            prefix,
        } => {
            let p: MqttProfile =
                toml::from_str(&lookup(MQTT_PROFILES, profile, profiles)?).map_err(|e| e.to_string())?;
            Box::new(MqttDriver::new(p, broker.clone(), prefix))
        }
        DriverConfig::Meter { protocol, link } => Box::new(meters::MeterDriver::new(*protocol, link.clone())),
        DriverConfig::Eebus { ski, kind } => {
            let service = shared
                .eebus
                .clone()
                .ok_or("EEBUS devices need an [eebus] section")?;
            Box::new(eebus::EebusDevice {
                service,
                ski: ski.clone(),
                kind: *kind,
            })
        }
        DriverConfig::Ocpp {
            charge_point,
            max_current,
        } => Box::new(ocpp::OcppCharger::new(
            shared.ocpp.clone(),
            charge_point,
            *max_current,
        )),
        DriverConfig::SgReadyRelays { a, a_key, b, b_key } => Box::new(composite::SgReadyRelays::new(
            build_with(a, profiles, shared)?,
            a_key,
            build_with(b, profiles, shared)?,
            b_key,
        )),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bundled_modbus_profiles_poll_an_empty_device() {
        use openhems_driver::Driver;
        use openhems_driver::modbus::Bank;
        let cx = openhems_driver::DriverCx::new(
            std::sync::Arc::new(openhems_driver::SystemClock),
            std::sync::Arc::new(openhems_http::ScriptedHttp::new()),
        );
        for (id, s) in MODBUS_PROFILES {
            let p = Profile::parse(s).unwrap();
            let bank = Bank::new();
            let mut d = ProfileDriver::new(p, Box::new(bank.client()), None);
            d.connect(&cx).await.unwrap_or_else(|e| panic!("{id}: {e}"));
            d.poll(&cx).await.unwrap_or_else(|e| panic!("{id}: {e}"));
            assert!(!d.describe().assets.is_empty(), "{id}");
        }
    }

    #[tokio::test]
    async fn http_profiles_split_directions_and_pause() {
        use openhems_driver::Driver;
        use openhems_http::{Response, ScriptedHttp};
        use openhems_model::{Control, Value};
        use openhems_units::{Current, Power};
        let http = std::sync::Arc::new(ScriptedHttp::new());
        for _ in 0..5 {
            http.on("", Response::ok("{}"));
        }
        let cx =
            openhems_driver::DriverCx::new(std::sync::Arc::new(openhems_driver::SystemClock), http.clone());
        let get =
            |id: &str| HttpProfile::parse(HTTP_PROFILES.iter().find(|(k, _)| *k == id).unwrap().1).unwrap();
        let mut sonnen = HttpDriver::new(get("sonnen"), "http://192.0.2.9", None, Some("t0ken".into()));
        sonnen
            .apply(
                &cx,
                "battery",
                Control::PowerSetpoint,
                &Value::Power(Power::watts(-2000.0)),
            )
            .await
            .unwrap();
        let sent = http.sent();
        assert_eq!(sent[0].url, "http://192.0.2.9/api/v2/configurations");
        assert_eq!(sent[1].url, "http://192.0.2.9/api/v2/setpoint/discharge/2000");
        assert!(
            sent[1]
                .headers
                .iter()
                .any(|(k, v)| k == "Auth-Token" && v == "t0ken")
        );
        let mut evse = HttpDriver::new(get("smartevse"), "http://192.0.2.10", None, None);
        evse.apply(
            &cx,
            "charger",
            Control::CurrentLimit,
            &Value::Current(Current::amps(3.0)),
        )
        .await
        .unwrap();
        assert_eq!(http.sent()[2].url, "http://192.0.2.10/settings?mode=4");
        evse.apply(
            &cx,
            "charger",
            Control::CurrentLimit,
            &Value::Current(Current::amps(10.0)),
        )
        .await
        .unwrap();
        assert_eq!(
            http.sent()[3].url,
            "http://192.0.2.10/settings?mode=1&override_current=100"
        );
        // Parameters fill entity ids; reads without a configured entity are left out.
        let mut ha = HttpDriver::new(
            get("homeassistant-switch"),
            "http://192.0.2.11:8123",
            None,
            Some("tok".into()),
        )
        .with_params([("switch".to_string(), "switch.boiler".to_string())].into());
        let caps = &ha.describe().assets[0].capabilities;
        assert_eq!(caps.len(), 2, "{caps:?}");
        ha.apply(&cx, "load", Control::Switch, &Value::Bool(true))
            .await
            .unwrap();
        let last = http.sent().pop().unwrap();
        assert_eq!(
            last.url,
            "http://192.0.2.11:8123/api/services/homeassistant/turn_on"
        );
        assert_eq!(
            last.body.as_deref(),
            Some(br#"{"entity_id":"switch.boiler"}"#.as_slice())
        );
    }

    #[tokio::test]
    async fn http_login_post_reads_and_typed_values() {
        use openhems_driver::Driver;
        use openhems_http::{Response, ScriptedHttp};
        use openhems_model::{Channel, Value};
        let http = std::sync::Arc::new(ScriptedHttp::new());
        let get =
            |id: &str| HttpProfile::parse(HTTP_PROFILES.iter().find(|(k, _)| *k == id).unwrap().1).unwrap();
        let cx =
            openhems_driver::DriverCx::new(std::sync::Arc::new(openhems_driver::SystemClock), http.clone());
        // Session login, then the token as bearer.
        http.on(
            "/api/login/Basic",
            Response::ok(r#"{"email":"a@b.c","token":"T0K","loginTime":"x"}"#),
        );
        http.on("aggregates", Response::ok(r#"{"site":{"instant_power":512.0},"battery":{"instant_power":-1000.0},"solar":{"instant_power":1600.0}}"#));
        http.on("soe", Response::ok(r#"{"percentage":52.5}"#));
        let mut pw = HttpDriver::new(
            get("tesla-powerwall"),
            "https://192.0.2.20",
            Some(("a@b.c".into(), "pw".into())),
            None,
        )
        .with_client(None);
        let u = pw.poll(&cx).await.unwrap();
        let sent = http.sent();
        assert!(String::from_utf8_lossy(sent[0].body.as_deref().unwrap()).contains(r#""password":"pw""#));
        assert!(
            sent[1]
                .headers
                .iter()
                .any(|(k, v)| k == "Authorization" && v == "Bearer T0K")
        );
        assert_eq!(
            u[0].value,
            Value::Power(openhems_units::Power::watts(1000.0)),
            "charging is positive"
        );
        assert!((u[1].value.as_soc().unwrap().as_percent() - 50.0).abs() < 1e-3);
        // POST reads with hex-typed values.
        http.on("lala.cgi", Response::ok(r#"{"ENERGY":{"GUI_BAT_DATA_FUEL_CHARGE":"fl_42480000","GUI_BAT_DATA_POWER":"fl_C3480000","GUI_GRID_POW":"fl_00000000","GUI_INVERTER_POWER":"fl_44960000"}}"#));
        let mut senec = HttpDriver::new(get("senec"), "https://192.0.2.21", None, None).with_client(None);
        let u = senec.poll(&cx).await.unwrap();
        assert_eq!(http.sent().last().unwrap().method, openhems_http::Method::Post);
        let soc = u.iter().find(|x| x.channel == Channel::Soc).unwrap();
        assert!((soc.value.as_soc().unwrap().as_percent() - 50.0).abs() < 1e-9);
        let pv = u.iter().find(|x| x.asset == "pv").unwrap();
        assert_eq!(pv.value, Value::Power(openhems_units::Power::watts(-1200.0)));
    }

    #[test]
    fn bundled_profiles_parse() {
        for (id, s) in MODBUS_PROFILES {
            let p = Profile::parse(s).unwrap_or_else(|e| panic!("{id}: {e}"));
            assert_eq!(&p.id, id);
        }
        for (id, s) in HTTP_PROFILES {
            HttpProfile::parse(s).unwrap_or_else(|e| panic!("{id}: {e}"));
        }
        for (id, s) in MQTT_PROFILES {
            toml::from_str::<MqttProfile>(s).unwrap_or_else(|e| panic!("{id}: {e}"));
        }
    }

    #[test]
    fn vehicle_and_parameter_configs() {
        let c: DriverConfig = toml::from_str(
            r#"
            driver = "tesla"
            vin = "VIN1"
            client_id = "cid"
            refresh_token = "rt"
            "#,
        )
        .unwrap();
        assert!(matches!(c, DriverConfig::Tesla(ref t) if t.region == "eu" && t.wake_interval_min == 30));
        let c: DriverConfig = toml::from_str(
            r#"
            driver = "http"
            profile = "homeassistant-vehicle"
            base_url = "http://ha:8123"
            params = { soc = "sensor.soc" }
            "#,
        )
        .unwrap();
        assert!(build(&c, None).is_ok());
    }

    #[test]
    fn speedwire_config() {
        let c: DriverConfig = toml::from_str(
            r#"
            driver = "meter"
            protocol = "speedwire"
            transport = "multicast"
            serial = 1900000001
            "#,
        )
        .unwrap();
        assert!(matches!(
            c,
            DriverConfig::Meter {
                protocol: meters::Protocol::Speedwire,
                link: meters::Link::Multicast {
                    serial: Some(1_900_000_001),
                    ..
                }
            }
        ));
    }

    #[test]
    fn config_builds() {
        let c: DriverConfig = toml::from_str(
            r#"
            driver = "modbus"
            profile = "heidelberg-energy-control"
            transport = "rtu"
            device = "/dev/ttyUSB0"
            baud = 19200
            parity = "even"
            "#,
        )
        .unwrap();
        assert!(build(&c, None).is_ok());
        let c: DriverConfig = toml::from_str(
            r#"
            driver = "sunspec"
            transport = "tcp"
            host = "192.0.2.10"
            "#,
        )
        .unwrap();
        assert!(build(&c, None).is_ok());
        let c: DriverConfig = toml::from_str(
            r#"
            driver = "sg_ready_relays"
            a_key = "switch"
            b_key = "switch"
            [a]
            driver = "shelly"
            host = "192.0.2.20"
            kind = "switch"
            [b]
            driver = "shelly"
            host = "192.0.2.21"
            kind = "switch"
            "#,
        )
        .unwrap();
        assert!(build(&c, None).is_ok());
    }
}
