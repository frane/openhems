//! A vehicle that controls its own charging, used as the charger: for a car on a plain
//! socket or a wallbox without its own interface.
//!
//! Wraps the vehicle's driver and presents its vehicle asset as a wallbox: the readings are
//! passed on, the charge current and start/stop go to the car. With `home_only` the
//! wallbox counts as connected only while the car reports being at home.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};

pub struct VehicleCharger {
    inner: Box<dyn Driver>,
    home_only: bool,
    vehicle_key: String,
    at_home: Option<bool>,
}

impl VehicleCharger {
    pub fn new(inner: Box<dyn Driver>, home_only: bool) -> Self {
        let vehicle_key = inner
            .describe()
            .assets
            .iter()
            .find(|a| a.kind == AssetKind::Vehicle)
            .map_or_else(|| "vehicle".to_owned(), |a| a.key.clone());
        Self {
            inner,
            home_only,
            vehicle_key,
            at_home: None,
        }
    }
}

#[async_trait]
impl Driver for VehicleCharger {
    fn describe(&self) -> DeviceDescription {
        let mut d = self.inner.describe();
        let caps = d
            .assets
            .iter()
            .find(|a| a.key == self.vehicle_key)
            .map(|a| a.capabilities.clone())
            .unwrap_or_default();
        d.model = format!("{} as charger", d.model);
        d.assets = vec![AssetDescription {
            key: "charger".into(),
            kind: AssetKind::Wallbox,
            capabilities: caps,
        }];
        d
    }

    fn poll_interval(&self) -> Duration {
        self.inner.poll_interval()
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.inner.connect(cx).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let mut out: Vec<ChannelUpdate> = self
            .inner
            .poll(cx)
            .await?
            .into_iter()
            .filter(|u| u.asset == self.vehicle_key)
            .map(|mut u| {
                u.asset = "charger".into();
                u
            })
            .collect();
        if let Some(h) = out
            .iter()
            .find(|u| u.channel == Channel::AtHome)
            .and_then(|u| u.value.as_bool())
        {
            self.at_home = Some(h);
        }
        if self.home_only && self.at_home != Some(true) {
            for u in &mut out {
                if matches!(u.channel, Channel::VehicleConnected | Channel::Active) {
                    u.value = Value::Bool(false);
                }
            }
        }
        Ok(out)
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        if self.home_only && self.at_home != Some(true) {
            return Err(Error::Device("the car is not at home".into()));
        }
        let caps = self.describe().assets[0].capabilities.clone();
        let key = self.vehicle_key.clone();
        match control {
            // Without a current control, a zero stops and anything else starts charging.
            Control::CurrentLimit if !caps.contains(&Capability::Accepts(Control::CurrentLimit)) => {
                let on = value.as_current().is_some_and(|c| c.a() > 0.0);
                self.inner.apply(cx, &key, Control::Start, &Value::Bool(on)).await
            }
            Control::CurrentLimit => {
                let a = value.as_current().map_or(0.0, |c| c.a());
                if a <= 0.0 && caps.contains(&Capability::Accepts(Control::Start)) {
                    self.inner
                        .apply(cx, &key, Control::Start, &Value::Bool(false))
                        .await
                } else {
                    let r = self.inner.apply(cx, &key, Control::CurrentLimit, value).await?;
                    if caps.contains(&Capability::Accepts(Control::Start)) {
                        self.inner
                            .apply(cx, &key, Control::Start, &Value::Bool(true))
                            .await?;
                    }
                    Ok(r)
                }
            }
            c => self.inner.apply(cx, &key, c, value).await,
        }
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        self.inner.release(cx).await
    }

    async fn keepalive(&mut self, cx: &DriverCx) -> Result<()> {
        self.inner.keepalive(cx).await
    }

    fn keepalive_interval(&self) -> Option<Duration> {
        self.inner.keepalive_interval()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openhems_driver::DeviceDescription;

    struct Car;

    #[async_trait]
    impl Driver for Car {
        fn describe(&self) -> DeviceDescription {
            DeviceDescription {
                vendor: "x".into(),
                model: "car".into(),
                serial: None,
                firmware: None,
                assets: vec![AssetDescription {
                    key: "vehicle".into(),
                    kind: AssetKind::Vehicle,
                    capabilities: vec![
                        Capability::Reads(Channel::VehicleConnected),
                        Capability::Accepts(Control::Start),
                    ],
                }],
            }
        }
        async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
            Ok(())
        }
        async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
            Ok(vec![
                ChannelUpdate::new("vehicle", Channel::VehicleConnected, Value::Bool(true), cx.now()),
                ChannelUpdate::new("vehicle", Channel::AtHome, Value::Bool(false), cx.now()),
            ])
        }
        async fn apply(&mut self, _cx: &DriverCx, _a: &str, _c: Control, _v: &Value) -> Result<ApplyOutcome> {
            Ok(ApplyOutcome::Applied { read_back: None })
        }
        async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn presents_the_car_as_a_wallbox() {
        struct C;
        impl openhems_driver::Clock for C {
            fn now(&self) -> jiff::Timestamp {
                "2026-12-01T10:00:00Z".parse().unwrap()
            }
        }
        let cx = DriverCx::new(
            std::sync::Arc::new(C),
            std::sync::Arc::new(openhems_http::ScriptedHttp::new()),
        );
        let mut v = VehicleCharger::new(Box::new(Car), true);
        assert_eq!(v.describe().assets[0].kind, AssetKind::Wallbox);
        let u = v.poll(&cx).await.unwrap();
        // Away from home: not connected here.
        assert!(u.iter().any(|x| x.asset == "charger"
            && x.channel == Channel::VehicleConnected
            && x.value == Value::Bool(false)));
        assert!(
            v.apply(
                &cx,
                "charger",
                Control::CurrentLimit,
                &Value::Current(openhems_units::Current::amps(10.0))
            )
            .await
            .is_err()
        );
    }
}
