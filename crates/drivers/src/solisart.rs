//! SolisArt solar heating controllers over their local web interface.
//!
//! `GET /XML/status.xml` (no sign-in) answers one element per value: probes `t1` to `t16`
//! as `53.4 dC` (`Dsc` when disconnected), circulators `triac<n>` as `100pC`, flow meters
//! `fl<n>` as `0.0 l/mn`, relays `On` / `Off`. What each probe measures depends on the
//! installation, so the probes are mapped in the configuration.
//!
//! Settings go through the User page `/param.htm` (basic authentication, ISO-8859-1) as in
//! a browser: the form `frm_params` is read, sent back whole with the changed field
//! (`POST /param.htm`, URL-encoded), and the page is read again to confirm the value. The
//! page's scripts decide what a browser sends: `FillUtilModeChauff('U06_<z>', '<mode>')`
//! fills the mode lists (0 off, 1 solar, 2 solar and backup), a checkbox copies 1 or 0
//! into the hidden field named in its `onclick`, a zone switched off does not send
//! `U07`, `U09`, `U10` and `U11`, a zone flagged absent by `EnableZoneDftParamsInputs` does
//! not send `U06`, and with the box `cb02` cleared the frost fields are not sent.
//! `U09_<z>` is the comfort temperature of zone z (6 is hot water), bounded by the
//! `CIV(min, max, ...)` of its `onchange`, with the decimals of `CIC(event, n, ...)`.

use std::collections::BTreeMap;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};

const HOT_WATER_ZONE: u8 = 6;
const FROST: [&str; 9] = ["U03", "U14", "U13", "U04", "U15", "U17", "U16", "U05", "U18"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SolisartConfig {
    pub host: String,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    /// Probe numbers (1 to 16) as shown on the controller's Visualisation page.
    #[serde(default)]
    pub probe_hot_water: Option<u8>,
    #[serde(default)]
    pub probe_buffer: Option<u8>,
    #[serde(default)]
    pub probe_outdoor: Option<u8>,
    #[serde(default)]
    pub probe_room: Option<u8>,
    #[serde(default)]
    pub probe_flow: Option<u8>,
    /// Heating zone (0 to 5) whose comfort temperature follows the room set point.
    #[serde(default)]
    pub heating_zone: Option<u8>,
}

/// Probe temperatures of status.xml (`t<n>` → °C); disconnected probes are left out.
pub fn probes(xml: &str) -> BTreeMap<u8, f64> {
    let mut out = BTreeMap::new();
    let mut rest = xml;
    while let Some(i) = rest.find("<t") {
        rest = &rest[i + 2..];
        let Some(end) = rest.find('>') else { break };
        let Ok(n) = rest[..end].parse::<u8>() else {
            continue;
        };
        let body = &rest[end + 1..];
        let Some(close) = body.find('<') else { break };
        let text = body[..close].trim();
        if let Some(v) = text.strip_suffix("dC").and_then(|v| v.trim().parse().ok()) {
            out.insert(n, v);
        }
    }
    out
}

/// One form element: tag, attributes (lower-case names, unescaped values), textarea text.
#[derive(Debug, Clone)]
struct Element {
    tag: String,
    attrs: Vec<(String, Option<String>)>,
    text: String,
}

impl Element {
    fn attr(&self, k: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_deref().unwrap_or(""))
    }
    fn has(&self, k: &str) -> bool {
        self.attrs.iter().any(|(n, _)| n == k)
    }
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';').filter(|&e| e <= 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let c = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            _ => ent
                .strip_prefix("#x")
                .or_else(|| ent.strip_prefix("#X"))
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match c {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Attributes of a start tag body (after the tag name).
fn attributes(s: &str) -> Vec<(String, Option<String>)> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        let start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'=' && b[i] != b'/' {
            i += 1;
        }
        if start == i {
            break;
        }
        let name = s[start..i].to_ascii_lowercase();
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            let value = if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                let vs = i + 1;
                let ve = s[vs..].bytes().position(|c| c == q).map_or(b.len(), |p| vs + p);
                i = (ve + 1).min(b.len());
                &s[vs..ve]
            } else {
                let vs = i;
                while i < b.len() && !b[i].is_ascii_whitespace() {
                    i += 1;
                }
                s[vs..i].trim_end_matches('/')
            };
            out.push((name, Some(unescape(value))));
        } else {
            out.push((name, None));
        }
    }
    out
}

/// End of a start tag, skipping `>` inside quoted attribute values.
fn tag_end(s: &str) -> Option<usize> {
    let mut q: Option<u8> = None;
    for (i, c) in s.bytes().enumerate() {
        match (q, c) {
            (Some(x), c) if c == x => q = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => q = Some(c),
            (None, b'>') => return Some(i),
            _ => {}
        }
    }
    None
}

/// The page: elements of `frm_params` in order, and the text of the inline scripts.
pub struct Page {
    elements: Vec<Element>,
    scripts: String,
}

pub fn parse(html: &str) -> Option<Page> {
    let lower = html.to_ascii_lowercase();
    let mut elements = Vec::new();
    let mut scripts = String::new();
    let mut in_form = false;
    let mut seen = false;
    let mut i = 0;
    while let Some(p) = lower[i..].find('<') {
        let at = i + p;
        let rest = &lower[at + 1..];
        if rest.starts_with("!--") {
            i = lower[at..].find("-->").map_or(lower.len(), |e| at + e + 3);
            continue;
        }
        if rest.starts_with("/form") {
            in_form = false;
            i = at + 6;
            continue;
        }
        let name_len = rest.bytes().take_while(|c| c.is_ascii_alphanumeric()).count();
        let tag = &rest[..name_len];
        let Some(end) = tag_end(&html[at..]).map(|e| at + e) else {
            break;
        };
        if name_len == 0 {
            i = at + 1;
            continue;
        }
        let attrs = attributes(&html[at + 1 + name_len..end]);
        i = end + 1;
        let get = |k: &str| attrs.iter().find(|(n, _)| n == k).and_then(|(_, v)| v.clone());
        match tag {
            "script" => {
                let close = lower[i..].find("</script").map_or(lower.len(), |e| i + e);
                if get("src").is_none() {
                    scripts.push_str(&html[i..close]);
                    scripts.push('\n');
                }
                i = close;
            }
            "form" => {
                in_form = get("name").as_deref() == Some("frm_params");
                seen |= in_form;
            }
            "input" | "select" | "textarea" if in_form => {
                let mut text = String::new();
                if tag == "textarea" {
                    let close = lower[i..].find("</textarea").map_or(lower.len(), |e| i + e);
                    text = unescape(&html[i..close]);
                    i = close;
                }
                elements.push(Element {
                    tag: tag.to_owned(),
                    attrs,
                    text,
                });
            }
            _ => {}
        }
    }
    seen.then_some(Page { elements, scripts })
}

/// Calls `name('a', 'b', ...)` in the scripts, with their quoted arguments.
fn calls<'a>(scripts: &'a str, name: &str) -> Vec<Vec<&'a str>> {
    let mut out = Vec::new();
    let mut rest = scripts;
    while let Some(i) = rest.find(name) {
        rest = &rest[i + name.len()..];
        let Some(args) = rest.trim_start().strip_prefix('(') else {
            continue;
        };
        let Some(close) = args.find(')') else { break };
        out.push(args[..close].split(',').map(|a| a.trim()).collect::<Vec<_>>());
    }
    out
}

fn quoted(a: &str) -> Option<&str> {
    a.strip_prefix('\'')?.strip_suffix('\'')
}

impl Page {
    /// Mode lists as the page fills them; an unknown mode reads as off.
    pub fn modes(&self) -> BTreeMap<String, String> {
        calls(&self.scripts, "FillUtilModeChauff")
            .into_iter()
            .filter_map(|a| {
                let n = quoted(a.first()?)?.to_owned();
                let v = quoted(a.get(1)?)?;
                Some((n, if ["0", "1", "2"].contains(&v) { v } else { "0" }.to_owned()))
            })
            .collect()
    }

    /// (zone, presence flag) of `EnableZoneDftParamsInputs('<z>', document..., '<flag>')`.
    fn zones(&self) -> Vec<(String, Option<String>)> {
        calls(&self.scripts, "EnableZoneDftParamsInputs")
            .into_iter()
            .filter(|a| a.get(1).is_some_and(|x| x.starts_with("document")))
            .filter_map(|a| {
                let z = quoted(a.first()?)?.to_owned();
                Some((z, a.get(2).and_then(|f| quoted(f)).map(str::to_owned)))
            })
            .collect()
    }

    fn field(&self, name: &str) -> Option<&Element> {
        self.elements.iter().find(|e| e.attr("name") == Some(name))
    }

    /// Current value, bounds and decimals of a temperature field.
    pub fn setpoint(&self, name: &str) -> Option<(Option<f64>, f64, f64, usize)> {
        let e = self.field(name)?;
        let civ = calls(e.attr("onchange")?, "CIV").into_iter().next()?;
        let lo = civ.first()?.parse().ok()?;
        let hi = civ.get(1)?.parse().ok()?;
        let dec = e
            .attr("onkeypress")
            .and_then(|k| calls(k, "CIC").into_iter().next())
            .and_then(|c| c.get(1)?.parse().ok())
            .unwrap_or(1);
        let v = e.attr("value").and_then(|v| v.trim().parse().ok());
        Some((v, lo, hi, dec))
    }

    /// The body a browser sends after `changes`.
    pub fn body(&self, changes: &[(&str, String)]) -> Vec<(String, String)> {
        let mut modes = self.modes();
        for (k, v) in changes {
            if modes.contains_key(*k) {
                modes.insert((*k).to_owned(), v.clone());
            }
        }
        let mut body: Vec<(String, String)> = Vec::new();
        let set = |body: &mut Vec<(String, String)>, k: &str, v: String, overwrite: bool| match body
            .iter_mut()
            .find(|(n, _)| n == k)
        {
            Some(e) if overwrite => e.1 = v,
            Some(_) => {}
            None => body.push((k.to_owned(), v)),
        };
        let mut boxes = BTreeMap::new();
        for e in &self.elements {
            let Some(name) = e.attr("name").filter(|n| !n.is_empty()) else {
                continue;
            };
            if e.has("disabled") {
                continue;
            }
            match e.tag.as_str() {
                "select" => {
                    let v = modes.get(name).cloned().unwrap_or_else(|| "0".into());
                    set(&mut body, name, v, true);
                }
                "textarea" => set(&mut body, name, e.text.clone(), true),
                _ => {
                    let ty = e.attr("type").unwrap_or("text").to_ascii_lowercase();
                    if ["submit", "button", "reset", "image"].contains(&ty.as_str()) {
                        continue;
                    }
                    if ty == "checkbox" {
                        let on = e.has("checked");
                        boxes.insert(name.to_owned(), on);
                        if on {
                            set(&mut body, name, "on".into(), true);
                        }
                        if let Some(target) = e.attr("onclick").and_then(|c| {
                            let i = c.find("elements['")? + 10;
                            Some(&c[i..i + c[i..].find('\'')?])
                        }) {
                            set(&mut body, target, if on { "1" } else { "0" }.into(), true);
                        }
                        continue;
                    }
                    let v = changes
                        .iter()
                        .find(|(k, _)| *k == name)
                        .map(|(_, v)| v.clone())
                        .unwrap_or_else(|| e.attr("value").unwrap_or("").to_owned());
                    set(&mut body, name, v, false);
                }
            }
        }
        let mut off: Vec<String> = Vec::new();
        for (z, flag) in self.zones() {
            if flag.as_deref() == Some("0") {
                off.push(format!("U06_{z}"));
            }
            if modes.get(&format!("U06_{z}")).map(String::as_str) == Some("0") {
                off.extend(["07", "09", "10", "11"].map(|p| format!("U{p}_{z}")));
            }
        }
        if !boxes.get("cb02").copied().unwrap_or(false) {
            off.extend(FROST.map(str::to_owned));
        }
        body.retain(|(k, _)| !off.contains(k));
        body
    }
}

fn to_latin1(s: &str) -> std::borrow::Cow<'_, [u8]> {
    s.chars()
        .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
        .collect::<Vec<u8>>()
        .into()
}

/// URL-encodes in ISO-8859-1, the encoding of the controller's pages.
pub fn encode(body: &[(String, String)]) -> Vec<u8> {
    url::form_urlencoded::Serializer::new(String::new())
        .encoding_override(Some(&to_latin1))
        .extend_pairs(body.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .finish()
        .into_bytes()
}

fn latin1(b: &[u8]) -> String {
    b.iter().map(|&c| char::from(c)).collect()
}

pub struct Solisart {
    cfg: SolisartConfig,
}

impl Solisart {
    pub fn new(cfg: SolisartConfig) -> Self {
        Self { cfg }
    }

    fn base(&self) -> String {
        let h = self.cfg.host.trim().trim_end_matches('/');
        if h.contains("://") {
            h.to_owned()
        } else {
            format!("http://{h}")
        }
    }

    fn auth(&self, r: Request) -> Request {
        // Basic authentication in ISO-8859-1, as the browser sends it.
        let pair = format!(
            "{}:{}",
            self.cfg.username.as_deref().unwrap_or("").trim(),
            self.cfg.password.as_deref().unwrap_or("")
        );
        let bytes: Vec<u8> = if pair.chars().all(|c| u32::from(c) <= 0xFF) {
            pair.chars().map(|c| u32::from(c) as u8).collect()
        } else {
            pair.into_bytes()
        };
        use base64::Engine;
        r.header(
            "Authorization",
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(bytes)
            ),
        )
    }

    async fn page(&self, cx: &DriverCx) -> Result<Page> {
        let r = cx
            .http
            .send(self.auth(Request::get(format!("{}/param.htm", self.base()))))
            .await?;
        if r.status == 401 {
            return Err(Error::Config("SolisArt refused the sign-in".into()));
        }
        r.check()?;
        parse(&latin1(&r.body)).ok_or_else(|| Error::Protocol("SolisArt: no settings form".into()))
    }

    async fn write(&self, cx: &DriverCx, field: &str, t: f64) -> Result<()> {
        let page = self.page(cx).await?;
        let (_, lo, hi, dec) = page
            .setpoint(field)
            .ok_or_else(|| Error::Device(format!("SolisArt: no bounds for {field}")))?;
        if !(lo..=hi).contains(&t) {
            return Err(Error::Device(format!("SolisArt: {t} outside {lo} to {hi}")));
        }
        let value = format!("{t:.dec$}");
        let body = page.body(&[(field, value.clone())]);
        if body.iter().find(|(k, _)| k == field).map(|(_, v)| v) != Some(&value) {
            return Err(Error::Device(format!(
                "SolisArt: {field} is disabled (zone off?)"
            )));
        }
        let url = format!("{}/param.htm", self.base());
        let mut req = self
            .auth(Request::post(url.clone()))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("Referer", url)
            .no_redirect();
        req.body = Some(encode(&body));
        let r = cx.http.send(req).await?;
        if ![200, 302, 303].contains(&r.status) {
            return Err(Error::Device(format!("SolisArt answered {}", r.status)));
        }
        let back = self.page(cx).await?;
        match back.setpoint(field).and_then(|s| s.0) {
            Some(v) if (v - t).abs() < 0.05 => Ok(()),
            _ => Err(Error::Device(format!("SolisArt did not keep {field}"))),
        }
    }

    fn mapped(&self) -> Vec<(u8, TempRole)> {
        let c = &self.cfg;
        [
            (c.probe_hot_water, TempRole::HotWater),
            (c.probe_buffer, TempRole::Buffer),
            (c.probe_outdoor, TempRole::Outdoor),
            (c.probe_room, TempRole::Room),
            (c.probe_flow, TempRole::Flow),
        ]
        .into_iter()
        .filter_map(|(p, r)| Some((p.filter(|p| (1..=16).contains(p))?, r)))
        .collect()
    }
}

#[async_trait]
impl Driver for Solisart {
    fn describe(&self) -> DeviceDescription {
        let mut capabilities: Vec<Capability> = self
            .mapped()
            .into_iter()
            .map(|(_, r)| Capability::Reads(Channel::Temperature(r)))
            .collect();
        capabilities.push(Capability::Accepts(Control::TemperatureSetpoint(
            TempRole::HotWater,
        )));
        if self.cfg.heating_zone.is_some() {
            capabilities.push(Capability::Accepts(Control::TemperatureSetpoint(TempRole::Room)));
        }
        DeviceDescription {
            vendor: "SolisArt".into(),
            model: "Solar heating controller".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "heating".into(),
                kind: AssetKind::HeatPump,
                capabilities,
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.poll(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let r = cx
            .http
            .send(Request::get(format!("{}/XML/status.xml", self.base())))
            .await?;
        r.check()?;
        let p = probes(&latin1(&r.body));
        let now = cx.now();
        Ok(self
            .mapped()
            .into_iter()
            .filter_map(|(n, role)| {
                Some(ChannelUpdate::new(
                    "heating",
                    Channel::Temperature(role),
                    Value::Temperature(Temperature::celsius(*p.get(&n)?)),
                    now,
                ))
            })
            .collect())
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let zone = match c {
            Control::TemperatureSetpoint(TempRole::HotWater) => HOT_WATER_ZONE,
            Control::TemperatureSetpoint(TempRole::Room) => self
                .cfg
                .heating_zone
                .filter(|z| *z <= 5)
                .ok_or_else(|| Error::Config("no heating zone configured".into()))?,
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        let t = v
            .as_temperature()
            .map(|t| t.c())
            .or_else(|| v.as_f64())
            .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
        self.write(cx, &format!("U09_{zone}"), t).await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status() {
        let x =
            "<response>\n<t1>53.4 dC</t1>\n<t5>Dsc</t5>\n<t12>-3.5 dC</t12>\n<triac1>0pC</triac1></response>";
        let p = probes(x);
        assert_eq!(p.get(&1), Some(&53.4));
        assert_eq!(p.get(&5), None);
        assert_eq!(p.get(&12), Some(&-3.5));
    }

    #[test]
    fn form_replay() {
        let html = r#"<html><script>
FillUtilModeChauff('U06_0','2');
FillUtilModeChauff('U06_1','');
EnableZoneDftParamsInputs('0',document.forms.frm_params.elements['U06_0'].value,'1');
EnableZoneDftParamsInputs('1',document.forms.frm_params.elements['U06_1'].value,'0');
FillUtilModeChauff('U06_6','1');
EnableZoneDftParamsInputs('6',document.forms.frm_params.elements['U06_6'].value);
</script>
<form action='param.htm' method='post' name='frm_params'>
<input name='UUs' value='Utilisateur'/>
<input name='U03' value='8'/>
<input type="checkbox" name="cb02" id="cb02" onclick="EnableHorsGel(); CheckboxVal(this,document.forms.frm_params.elements['U02']);"/>
<input type='hidden' name='U02' value='0'/>
<select name='U06_0'></select><select name='U06_1'></select>
<input class='t_i' name='U09_0' value='18.5' onchange="CIV(10,40,this,0);" onKeyPress="return CIC(event,1,0);"/>
<input class='t_i' name='U09_1' value='' onchange="CIV(10,40,this,0);"/>
<input type="checkbox" name="cb07_0" checked onclick="CheckboxVal(this,document.forms.frm_params.elements['U07_0']);">
<input type='hidden' name='U07_0' value='0'/>
<select name='U06_6'></select>
<input name='U09_6' value='50.0' onchange="CIV(20,65,this,0);" onKeyPress="return CIC(event,1,0);"/>
<input type='submit' value='OK'/>
</form></html>"#;
        let p = parse(html).unwrap();
        assert_eq!(p.setpoint("U09_6"), Some((Some(50.0), 20.0, 65.0, 1)));
        let body = p.body(&[("U09_6", "55.0".into())]);
        let get = |k: &str| body.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("U09_6"), Some("55.0"));
        assert_eq!(get("U06_0"), Some("2"));
        assert_eq!(get("U06_1"), None);
        assert_eq!(get("U09_1"), None);
        assert_eq!(get("U02"), Some("0"));
        assert_eq!(get("U03"), None);
        assert_eq!(get("cb07_0"), Some("on"));
        assert_eq!(get("U07_0"), Some("1"));
        assert_eq!(get("UUs"), Some("Utilisateur"));
        assert_eq!(encode(&[("a".into(), "é ü".into())]), b"a=%E9+%FC".to_vec());
    }
}
