//! Tests against hemslab's simulated devices. They need a running hemslab:
//!
//! ```sh
//! hemslab run heat-pump wallbox sigenergy --no-mdns --ui 127.0.0.1:8081 --port 4812 --modbus-port 1602
//! HEMSLAB_UI=127.0.0.1:8081 HEMSLAB_HP=<ski>@127.0.0.1:4812 HEMSLAB_SIGEN=127.0.0.1:1602 \
//!   cargo test -p openhems-drivers --test hemslab -- --ignored --nocapture
//! ```

use std::sync::Arc;
use std::time::Duration;

use openhems_driver::{Driver, DriverCx, SystemClock};
use openhems_drivers::eebus::{self, EebusConfig, EebusDevice, EebusPeer};
use openhems_model::{AssetKind, Channel, Control, Direction, Value};
use openhems_units::Power;

fn cx() -> DriverCx {
    DriverCx::new(Arc::new(SystemClock), Arc::new(openhems_http::Client::new()))
}

async fn hemslab_state() -> serde_json::Value {
    let ui = std::env::var("HEMSLAB_UI").unwrap_or_else(|_| "127.0.0.1:8081".into());
    let r = openhems_http::Client::new();
    use openhems_http::Http;
    r.send(openhems_http::Request::get(format!("http://{ui}/api/state")))
        .await
        .unwrap()
        .json()
        .unwrap()
}

fn device_view<'a>(state: &'a serde_json::Value, instance: &str) -> &'a serde_json::Value {
    state["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["instance"] == instance)
        .map(|d| &d["view"])
        .unwrap()
}

#[tokio::test]
#[ignore]
async fn sigenergy_over_modbus() {
    let addr = std::env::var("HEMSLAB_SIGEN").expect("HEMSLAB_SIGEN=host:port");
    let (host, port) = addr.rsplit_once(':').unwrap();
    let cfg = openhems_drivers::DriverConfig::Sigenergy {
        host: host.into(),
        port: port.parse().unwrap(),
        unit: None,
    };
    let mut d = openhems_drivers::build(&cfg, None).unwrap();
    let cx = cx();
    d.connect(&cx).await.unwrap();
    let u = d.poll(&cx).await.unwrap();
    for x in &u {
        println!("{:<8} {:<24} {}", x.asset, x.channel.to_string(), x.value);
    }
    assert!(
        u.iter()
            .any(|x| x.asset == "battery" && x.channel == Channel::Soc)
    );
    let o = d
        .apply(
            &cx,
            "battery",
            Control::PowerSetpoint,
            &Value::Power(Power::watts(2000.0)),
        )
        .await
        .unwrap();
    assert!(o.is_applied(), "{o:?}");
    tokio::time::sleep(Duration::from_secs(3)).await;
    let u = d.poll(&cx).await.unwrap();
    let bat = u
        .iter()
        .find(|x| x.asset == "battery" && x.channel == Channel::Power)
        .unwrap()
        .value
        .as_power()
        .unwrap();
    println!("battery after setpoint: {bat}");
    assert!(bat.w() > 1000.0, "battery charges after the setpoint: {bat}");
    d.release(&cx).await.unwrap();
}

#[tokio::test]
#[ignore]
async fn eebus_limits_a_heat_pump() {
    let hp = std::env::var("HEMSLAB_HP").expect("HEMSLAB_HP=ski@host:port");
    let (ski, addr) = hp.split_once('@').unwrap();
    let dir = std::env::temp_dir().join(format!("openhems-eebus-it-{}", std::process::id()));
    let service = eebus::start(EebusConfig {
        port: 0,
        state_dir: dir.clone(),
        controllable_system: true,
        failsafe_w: 4200.0,
        device_failsafe_w: 4200.0,
        nominal_max_w: None,
        production_limit: false,
        production_failsafe_w: None,
        production_nominal_max_w: None,
        peers: vec![EebusPeer {
            ski: ski.into(),
            address: Some(addr.into()),
        }],
        mdns: false,
        name: "OpenHEMS-IT".into(),
    })
    .await
    .unwrap();
    // Wait for the connection, discovery and the guard to be ready.
    let mut ready = false;
    for _ in 0..60 {
        if service.peer(ski).is_some_and(|p| p.ready) {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    println!("{:?}", service.peer(ski));
    assert!(ready, "Energy Guard ready on the heat pump");
    let mut drv = EebusDevice {
        service: service.clone(),
        ski: ski.into(),
        kind: AssetKind::HeatPump,
    };
    let cx = cx();
    drv.connect(&cx).await.unwrap();
    drv.apply(
        &cx,
        "device",
        Control::PowerLimit(Direction::In),
        &Value::Power(Power::watts(3000.0)),
    )
    .await
    .unwrap();
    let mut limited = false;
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let s = hemslab_state().await;
        let v = device_view(&s, "heat-pump-1");
        if v["limit_watts"].as_f64() == Some(3000.0) {
            limited = true;
            println!(
                "heat pump: state {} · {} W under {} W",
                v["state"], v["watts"], v["limit_watts"]
            );
            break;
        }
    }
    assert!(limited, "the heat pump took the 3 kW limit");
    let u = drv.poll(&cx).await.unwrap();
    println!("{u:?}");
    drv.release(&cx).await.unwrap();
    // The release is the next ordinary write; the guard spaces those five minutes apart
    // (LPC implementation guide), so it is queued, not yet on the wire.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        service.peer(ski).and_then(|p| p.required_w),
        Some(None),
        "release queued"
    );
    let _ = std::fs::remove_dir_all(dir);
}
