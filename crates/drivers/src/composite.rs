//! Composite devices built from other drivers' outputs: SG-Ready from any two switches
//! (relays, smart plugs, I/O modules), utility blocking from one switch.

use async_trait::async_trait;
use openhems_driver::{
    AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result, outcome,
};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, SgReady, Value};

/// SG-Ready over two switch outputs, each belonging to a driver.
pub struct SgReadyRelays {
    a: (Box<dyn Driver>, String),
    b: (Box<dyn Driver>, String),
    /// Heat pump measurements are taken elsewhere; this only drives the contacts.
    state: Option<SgReady>,
}

impl SgReadyRelays {
    pub fn new(a: Box<dyn Driver>, a_key: &str, b: Box<dyn Driver>, b_key: &str) -> Self {
        Self {
            a: (a, a_key.into()),
            b: (b, b_key.into()),
            state: None,
        }
    }
}

#[async_trait]
impl Driver for SgReadyRelays {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "OpenHEMS".into(),
            model: "SG-Ready via two contacts".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "sg_ready".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::SgReadyState),
                    Capability::Accepts(Control::SgReady),
                ],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.a.0.connect(cx).await?;
        self.b.0.connect(cx).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let ua = self.a.0.poll(cx).await?;
        let ub = self.b.0.poll(cx).await?;
        let state = |u: &[ChannelUpdate], k: &str| {
            u.iter()
                .find(|x| x.asset == k && x.channel == Channel::SwitchState)
                .and_then(|x| x.value.as_bool())
        };
        let mut out = Vec::new();
        if let (Some(c1), Some(c2)) = (state(&ua, &self.a.1), state(&ub, &self.b.1)) {
            let s = SgReady::from_contacts(c1, c2);
            self.state = Some(s);
            out.push(ChannelUpdate::new(
                "sg_ready",
                Channel::SgReadyState,
                Value::SgReady(s),
                cx.now(),
            ));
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
        if control != Control::SgReady {
            return Err(Error::Unsupported(format!("{control}")));
        }
        let s = value
            .as_sg_ready()
            .ok_or_else(|| Error::Unsupported(format!("{value}")))?;
        let (c1, c2) = s.contacts();
        // Never pass through state 1 (contact 1 closed, contact 2 open) on the way: close
        // contact 2 before contact 1, and open contact 1 before contact 2.
        let a_key = self.a.1.clone();
        let b_key = self.b.1.clone();
        let (r1, r2) = if c2 {
            let r2 = self
                .b
                .0
                .apply(cx, &b_key, Control::Switch, &Value::Bool(c2))
                .await?;
            let r1 = self
                .a
                .0
                .apply(cx, &a_key, Control::Switch, &Value::Bool(c1))
                .await?;
            (r1, r2)
        } else {
            let r1 = self
                .a
                .0
                .apply(cx, &a_key, Control::Switch, &Value::Bool(c1))
                .await?;
            let r2 = self
                .b
                .0
                .apply(cx, &b_key, Control::Switch, &Value::Bool(c2))
                .await?;
            (r1, r2)
        };
        if !r1.is_applied() || !r2.is_applied() {
            return Ok(ApplyOutcome::Failed {
                detail: format!("contacts: {r1:?} / {r2:?}"),
            });
        }
        self.state = Some(s);
        Ok(outcome(value, Some(Value::SgReady(s)), 0.0))
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        self.apply(cx, "sg_ready", Control::SgReady, &Value::SgReady(SgReady::Normal))
            .await
            .map(|_| ())
    }

    async fn keepalive(&mut self, cx: &DriverCx) -> Result<()> {
        self.a.0.keepalive(cx).await?;
        self.b.0.keepalive(cx).await
    }

    fn keepalive_interval(&self) -> Option<std::time::Duration> {
        match (self.a.0.keepalive_interval(), self.b.0.keepalive_interval()) {
            (Some(x), Some(y)) => Some(x.min(y)),
            (x, y) => x.or(y),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openhems_driver::modbus::{Bank, Table};
    use openhems_driver::profile::{Profile, ProfileDriver};
    use std::sync::Arc;

    #[tokio::test]
    async fn drives_two_relays() {
        let p = Profile::parse(include_str!("../../../profiles/modbus/modbus-relay-8.toml")).unwrap();
        let bank = Bank::new();
        let a = ProfileDriver::new(p.clone(), Box::new(bank.client()), None);
        let b = ProfileDriver::new(p, Box::new(bank.client()), None);
        let mut sg = SgReadyRelays::new(Box::new(a), "r1", Box::new(b), "r2");
        struct C;
        impl openhems_driver::Clock for C {
            fn now(&self) -> jiff::Timestamp {
                "2026-11-30T10:00:00Z".parse().unwrap()
            }
        }
        let cx = DriverCx::new(Arc::new(C), Arc::new(openhems_http::ScriptedHttp::new()));
        let r = sg
            .apply(
                &cx,
                "sg_ready",
                Control::SgReady,
                &Value::SgReady(SgReady::Forced),
            )
            .await
            .unwrap();
        assert!(r.is_applied());
        assert_eq!(bank.get(1, Table::Coil, 0, 2), vec![1, 1]);
        let u = sg.poll(&cx).await.unwrap();
        assert_eq!(u[0].value, Value::SgReady(SgReady::Forced));
        sg.apply(
            &cx,
            "sg_ready",
            Control::SgReady,
            &Value::SgReady(SgReady::Recommended),
        )
        .await
        .unwrap();
        assert_eq!(bank.get(1, Table::Coil, 0, 2), vec![0, 1]);
        sg.release(&cx).await.unwrap();
        assert_eq!(bank.get(1, Table::Coil, 0, 2), vec![0, 0]);
    }
}
