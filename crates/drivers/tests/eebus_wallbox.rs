//! A simulated EEBUS wallbox (OPEV, EV side) driven by OpenHEMS's EEBUS node over a real
//! SHIP connection on localhost.

use std::time::Duration;

use eebus::model::{DeviceType, EntityType};
use eebus::runtime::{Hub, HubEvent, Node, TrustStore, TrustedPeer};
use eebus::spine::{Engine, LocalDevice, LocalEntity};
use eebus::tls::ShipTls;
use eebus::usecases::emobility::charging::{self, ChargingCurrents, EvActor, EvCharging};
use eebus::usecases::emobility::{evcc, opev};
use openhems_drivers::eebus::{self as node, EebusConfig, EebusPeer, normalize_ski};

#[tokio::test(flavor = "multi_thread")]
async fn opev_current_reaches_the_car() {
    let dir = std::env::temp_dir().join(format!("openhems-wb-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    let id = eebus::cert::self_signed(eebus::cert::CertParams::new("test-wallbox")).unwrap();
    let trust = TrustStore::new();
    let n = Node::new("test-wallbox", ShipTls::new(id), trust.clone());
    let wb_ski = n.ski();
    let mut device = LocalDevice::new("n:testwb", "wallbox", DeviceType::ChargingStation).unwrap();
    device
        .add_entity(LocalEntity::new([1], EntityType::EVSE))
        .unwrap();
    device
        .add_entity(
            LocalEntity::new([1, 1], EntityType::EV)
                .with_feature(charging::load_control_feature(1))
                .with_feature(charging::electrical_connection_feature(2))
                .with_feature(evcc::device_configuration_feature(3))
                .with_feature(evcc::identification_feature(4)),
        )
        .unwrap();
    let load_control = device.address_of(&[1, 1], 1);
    let electrical = device.address_of(&[1, 1], 2);
    // What the car says about itself (EVCC): ISO 15118 and its MAC address.
    let car = evcc::EvProfile::new()
        .communication_standard(evcc::CommunicationStandard::Iso15118Ed2)
        .identification(evcc::EvIdentification::eui48("AA-BB-CC-DD-EE-FF"));
    for (feature, payload) in [
        (3, car.key_descriptions()),
        (3, car.key_values()),
        (4, car.identification_data()),
    ] {
        let a = device.address_of(&[1, 1], feature);
        device.resolve_mut(&a).unwrap().set_data(payload).unwrap();
    }
    let mut engine = Engine::new(device);
    engine.add_use_case([1, 1], 1, &opev::EV);
    engine.add_use_case([1, 1], 1, &evcc::EV);
    let mut hub = Hub::new(n, engine);
    let now = hub.now();
    let mut ev = EvActor::new(
        opev::PURPOSE,
        EvCharging::new(ChargingCurrents::same(6.0), now).with_range(6.0, 16.0),
        load_control,
        electrical,
        charging::PHASES,
        (6.0, 16.0),
    );
    ev.publish(hub.engine_mut(), now);
    let listener = hub.listen(("127.0.0.1", 0)).await.unwrap();

    let service = node::start(EebusConfig {
        port: 0,
        state_dir: dir.clone(),
        controllable_system: false,
        failsafe_w: 4200.0,
        nominal_max_w: None,
        production_limit: false,
        production_failsafe_w: None,
        production_nominal_max_w: None,
        peers: vec![EebusPeer {
            ski: wb_ski.to_string(),
            address: Some(format!("127.0.0.1:{}", listener.port())),
        }],
        mdns: false,
        name: "OpenHEMS-wb-test".into(),
    })
    .await
    .unwrap();
    let hems_ski: eebus::ship::Ski = normalize_ski(&service.status().ski).parse().unwrap();
    trust.remember(TrustedPeer::new(hems_ski));
    let ski = wb_ski.to_string();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let mut asked = false;
    let mut got = None;
    while tokio::time::Instant::now() < deadline {
        if let Some(t) = ev.poll_timeout() {
            hub.wake_at(t);
        }
        hub.wake_at(hub.now() + Duration::from_millis(200));
        let e = tokio::time::timeout(Duration::from_secs(2), hub.next()).await;
        let now = hub.now();
        match e {
            Ok(Ok(HubEvent::PeerDiscovered { device, .. })) => {
                if let Some(g) = hub
                    .engine()
                    .peer(&device)
                    .and_then(|r| charging::locate_guard(r, opev::PURPOSE))
                {
                    ev.watch(hub.engine_mut(), g, now);
                }
            }
            Ok(Ok(HubEvent::Spine(event))) => {
                let _ = ev.handle_event(hub.engine_mut(), &event, now);
            }
            Ok(Ok(_)) | Err(_) => {
                let _ = ev.handle_timeout(hub.engine_mut(), now);
            }
            Ok(Err(e)) => panic!("{e}"),
        }
        let p = service.peer(&ski).unwrap_or_default();
        if p.ev && p.connected && !asked {
            service.current(&ski, Some(10.0)).await.unwrap();
            asked = true;
        }
        got = ev.charging().limit().and_then(|c| c.smallest());
        if got == Some(10.0) && p.ev_id.is_some() {
            break;
        }
    }
    assert_eq!(got, Some(10.0), "the car follows 10 A; asked {asked}");
    let p = service.peer(&ski).unwrap_or_default();
    assert_eq!(p.ev_id.as_deref(), Some("AA-BB-CC-DD-EE-FF"));
    assert_eq!(p.ev_standard.as_deref(), Some("iso15118-2ed2"));
    let _ = std::fs::remove_dir_all(dir);
}
