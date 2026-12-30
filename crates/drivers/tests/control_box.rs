//! A simulated control box (Energy Guard for LPC and LPP) talking to OpenHEMS's EEBUS node
//! over a real SHIP connection on localhost.

use std::time::Duration;

use eebus::model::{DeviceType, EntityType};
use eebus::runtime::{Hub, HubEvent, Node, TrustStore, TrustedPeer};
use eebus::spine::{Engine, LocalDevice, LocalEntity};
use eebus::tls::ShipTls;
use eebus::usecases::limitation::{self, EnergyGuardActor, FailsafeValues, GuardEvent, LimitWrite};
use eebus::usecases::{lpc, lpp};
use openhems_drivers::eebus::{self as node, EebusConfig, EebusPeer, normalize_ski};

#[tokio::test(flavor = "multi_thread")]
async fn control_box_limits_consumption_and_feed_in() {
    let dir = std::env::temp_dir().join(format!("openhems-box-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    // The box: its own identity, both guards on one entity.
    let id = eebus::cert::self_signed(eebus::cert::CertParams::new("test-box")).unwrap();
    let box_trust = TrustStore::new();
    let n = Node::new("test-box", ShipTls::new(id), box_trust.clone());
    let box_ski = n.ski();
    let mut device = LocalDevice::new("n:testbox", "box", DeviceType::ElectricitySupplySystem).unwrap();
    device
        .add_entity(
            LocalEntity::new([1], EntityType::GridGuard)
                .with_feature(limitation::client_feature(1))
                .with_feature(limitation::device_diagnosis_feature(2)),
        )
        .unwrap();
    let client = device.address_of(&[1], 1);
    let diagnosis = device.address_of(&[1], 2);
    let mut engine = Engine::new(device);
    engine.add_use_case([1], 1, &lpc::ENERGY_GUARD);
    engine.add_use_case([1], 1, &lpp::ENERGY_GUARD);

    // OpenHEMS trusts the box.
    let service = node::start(EebusConfig {
        port: 0,
        state_dir: dir.clone(),
        controllable_system: true,
        failsafe_w: 4200.0,
        device_failsafe_w: 4200.0,
        nominal_max_w: Some(30_000.0),
        production_limit: true,
        production_failsafe_w: None,
        production_nominal_max_w: Some(10_000.0),
        peers: vec![EebusPeer {
            ski: box_ski.to_string(),
            address: None,
        }],
        mdns: false,
        name: "OpenHEMS-box-test".into(),
    })
    .await
    .unwrap();
    let st = service.status();
    let hems_ski: eebus::ship::Ski = normalize_ski(&st.ski).parse().unwrap();
    box_trust.remember(TrustedPeer::new(hems_ski));
    let mut hub = Hub::new(n, engine);
    hub.remember(
        hems_ski,
        std::net::SocketAddr::from(([127, 0, 0, 1], st.port.unwrap())),
    );

    let now = hub.now();
    let mut guard = EnergyGuardActor::new(
        client,
        diagnosis,
        FailsafeValues::new(Duration::from_secs(2 * 3600))
            .consumption(4200)
            .production(0),
        now,
    )
    .unwrap();
    let mut peer = None;
    let mut ready = (false, false);
    let mut asked = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let mut seen = (None, None);
    while tokio::time::Instant::now() < deadline {
        hub.wake_at(guard.poll_timeout());
        hub.wake_at(hub.now() + Duration::from_millis(200));
        let ev = tokio::time::timeout(Duration::from_secs(2), hub.next()).await;
        let now = hub.now();
        let mut reports = Vec::new();
        match ev {
            Ok(Ok(HubEvent::PeerDiscovered { device, .. })) => peer = Some(device),
            Ok(Ok(HubEvent::Spine(e))) => {
                reports.extend(guard.handle_event(hub.engine_mut(), &e, now));
            }
            Ok(Ok(_)) | Err(_) => {
                reports.extend(guard.handle_timeout(hub.engine_mut(), now));
            }
            Ok(Err(e)) => panic!("{e}"),
        }
        for r in reports {
            if let GuardEvent::Ready { direction, .. } = r {
                if direction == lpc::DIRECTION {
                    ready.0 = true;
                } else {
                    ready.1 = true;
                }
            }
        }
        if ready.0 && ready.1 && !asked {
            let d = peer.clone().expect("discovered");
            guard
                .require(&d, lpc::DIRECTION, Some(LimitWrite::active(6000.0)))
                .unwrap();
            guard
                .require(&d, lpp::DIRECTION, Some(LimitWrite::active(3000.0)))
                .unwrap();
            asked = true;
        }
        seen = (service.grid_limit(), service.production_limit());
        if seen.0.is_some_and(|(w, fs)| w == 6000.0 && !fs)
            && seen.1.is_some_and(|(w, fs)| w == 3000.0 && !fs)
        {
            break;
        }
    }
    assert_eq!(
        seen.0,
        Some((6000.0, false)),
        "LPC limit in force; ready {ready:?}"
    );
    assert_eq!(seen.1, Some((3000.0, false)), "LPP limit in force");
    let _ = std::fs::remove_dir_all(dir);
}
