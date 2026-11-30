//! Day-ahead prices from the ENTSO-E Transparency Platform (all European bidding zones; the
//! user requests a free security token).

use core::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::{Http, Request};
use openhems_units::{Interval, Price};
use quick_xml::events::Event;

use super::{Error, PriceKind, PriceProvider, clip};
use crate::curve::{PriceCurve, PricePoint};

/// EIC codes of bidding zones by short name.
pub const ZONES: &[(&str, &str)] = &[
    ("DE-LU", "10Y1001A1001A82H"),
    ("AT", "10YAT-APG------L"),
    ("BE", "10YBE----------2"),
    ("CH", "10YCH-SWISSGRIDZ"),
    ("CZ", "10YCZ-CEPS-----N"),
    ("DK1", "10YDK-1--------W"),
    ("DK2", "10YDK-2--------M"),
    ("EE", "10Y1001A1001A39I"),
    ("ES", "10YES-REE------0"),
    ("FI", "10YFI-1--------U"),
    ("FR", "10YFR-RTE------C"),
    ("HU", "10YHU-MAVIR----U"),
    ("IT-NORTH", "10Y1001A1001A73I"),
    ("LT", "10YLT-1001A0008Q"),
    ("LV", "10YLV-1001A00074"),
    ("NL", "10YNL----------L"),
    ("NO1", "10YNO-1--------2"),
    ("NO2", "10YNO-2--------T"),
    ("NO3", "10YNO-3--------J"),
    ("NO4", "10YNO-4--------9"),
    ("NO5", "10Y1001A1001A48H"),
    ("PL", "10YPL-AREA-----S"),
    ("PT", "10YPT-REN------W"),
    ("SE1", "10Y1001A1001A44P"),
    ("SE2", "10Y1001A1001A45N"),
    ("SE3", "10Y1001A1001A46L"),
    ("SE4", "10Y1001A1001A47J"),
    ("SI", "10YSI-ELES-----O"),
    ("SK", "10YSK-SEPS-----K"),
];

pub struct Entsoe {
    token: String,
    eic: String,
}

impl Entsoe {
    pub fn new(token: &str, zone: &str) -> Result<Self, Error> {
        let eic = ZONES
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(zone))
            .map(|(_, e)| (*e).to_owned())
            .or_else(|| (zone.len() == 16 && zone.starts_with("10Y")).then(|| zone.to_owned()))
            .ok_or_else(|| Error::Config(format!("unknown bidding zone `{zone}`")))?;
        Ok(Self {
            token: token.into(),
            eic,
        })
    }

    pub fn request(&self, w: Interval) -> Request {
        let fmt = |t: Timestamp| t.strftime("%Y%m%d%H%M").to_string();
        Request::get("https://web-api.tp.entsoe.eu/api").query(&[
            ("securityToken", &self.token),
            ("documentType", "A44"),
            ("in_Domain", &self.eic),
            ("out_Domain", &self.eic),
            ("periodStart", &fmt(w.start)),
            ("periodEnd", &fmt(w.end)),
        ])
    }
}

fn parse_time(s: &str) -> Result<Timestamp, Error> {
    let s = s.trim();
    // ENTSO-E writes minutes without seconds: 2026-01-01T23:00Z
    let fixed = if s.len() == 17 && s.ends_with('Z') {
        format!("{}:00Z", &s[..16])
    } else {
        s.to_owned()
    };
    fixed.parse().map_err(Error::parse)
}

fn parse_resolution(s: &str) -> Result<Duration, Error> {
    Ok(match s.trim() {
        "PT15M" => Duration::from_secs(900),
        "PT30M" => Duration::from_secs(1800),
        "PT60M" | "PT1H" => Duration::from_secs(3600),
        other => return Err(Error::Parse(format!("resolution {other}"))),
    })
}

#[derive(Default)]
struct Period {
    start: Option<Timestamp>,
    end: Option<Timestamp>,
    resolution: Option<Duration>,
    points: Vec<(u32, f64)>,
}

impl Period {
    fn finish(self, out: &mut Vec<PricePoint>) -> Result<(), Error> {
        let (Some(start), Some(end), Some(res)) = (self.start, self.end, self.resolution) else {
            return Err(Error::Parse("incomplete period".into()));
        };
        let steps = Interval::new(start, end).steps(res);
        let mut points = self.points;
        points.sort_by_key(|p| p.0);
        // Curve type A03: a missing position repeats the previous price.
        let mut idx = 0;
        let mut last: Option<f64> = None;
        for (n, step) in steps.into_iter().enumerate() {
            let pos = n as u32 + 1;
            while idx < points.len() && points[idx].0 <= pos {
                last = Some(points[idx].1);
                idx += 1;
            }
            if let Some(p) = last {
                out.push(PricePoint::new(step, Price::per_mwh(p)));
            }
        }
        Ok(())
    }
}

/// Parses a Publication_MarketDocument. An acknowledgement ("no matching data") is empty.
pub fn parse(body: &[u8]) -> Result<Vec<PricePoint>, Error> {
    let mut reader = quick_xml::Reader::from_reader(body);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut path: Vec<String> = Vec::new();
    let mut out = Vec::new();
    let mut period: Option<Period> = None;
    let mut point: (Option<u32>, Option<f64>) = (None, None);
    let mut ack_reason: Option<String> = None;
    loop {
        match reader.read_event_into(&mut buf).map_err(Error::parse)? {
            Event::Start(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                match name.as_str() {
                    "Period" => period = Some(Period::default()),
                    "Point" => point = (None, None),
                    _ => {}
                }
                path.push(name);
            }
            Event::End(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                match name.as_str() {
                    "Period" => {
                        if let Some(p) = period.take() {
                            p.finish(&mut out)?;
                        }
                    }
                    "Point" => {
                        if let (Some(p), (Some(pos), Some(v))) = (period.as_mut(), point) {
                            p.points.push((pos, v));
                        }
                    }
                    _ => {}
                }
                path.pop();
            }
            Event::Text(t) => {
                let text = t.unescape().map_err(Error::parse)?.into_owned();
                let last = path.last().map(String::as_str).unwrap_or("");
                let parent = path
                    .len()
                    .checked_sub(2)
                    .and_then(|i| path.get(i))
                    .map(String::as_str)
                    .unwrap_or("");
                match (parent, last) {
                    ("timeInterval", "start") => {
                        if let Some(p) = period.as_mut() {
                            p.start = Some(parse_time(&text)?);
                        }
                    }
                    ("timeInterval", "end") => {
                        if let Some(p) = period.as_mut() {
                            p.end = Some(parse_time(&text)?);
                        }
                    }
                    ("Period", "resolution") => {
                        if let Some(p) = period.as_mut() {
                            p.resolution = Some(parse_resolution(&text)?);
                        }
                    }
                    ("Point", "position") => point.0 = Some(text.trim().parse().map_err(Error::parse)?),
                    ("Point", "price.amount") => point.1 = Some(text.trim().parse().map_err(Error::parse)?),
                    ("Reason", "text") => ack_reason = Some(text),
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    if out.is_empty()
        && let Some(r) = ack_reason
        && !r.to_ascii_lowercase().contains("no matching data")
    {
        return Err(Error::Parse(r));
    }
    Ok(out)
}

#[async_trait]
impl PriceProvider for Entsoe {
    fn id(&self) -> &str {
        "entsoe"
    }
    fn kind(&self) -> PriceKind {
        PriceKind::Spot
    }
    async fn fetch(&self, http: &dyn Http, w: Interval) -> Result<PriceCurve, Error> {
        let r = http.send(self.request(w)).await?;
        // ENTSO-E answers errors with an XML acknowledgement and 400.
        if r.status == 400 {
            return Ok(clip(parse(&r.body)?, w));
        }
        r.check()?;
        Ok(clip(parse(&r.body)?, w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<Publication_MarketDocument xmlns="urn:iec62325.351:tc57wg16:451-3:publicationdocument:7:3">
  <mRID>abc</mRID>
  <TimeSeries>
    <mRID>1</mRID>
    <curveType>A03</curveType>
    <Period>
      <timeInterval><start>2026-01-01T23:00Z</start><end>2026-01-02T00:00Z</end></timeInterval>
      <resolution>PT15M</resolution>
      <Point><position>1</position><price.amount>80.10</price.amount></Point>
      <Point><position>2</position><price.amount>-5.00</price.amount></Point>
      <Point><position>4</position><price.amount>60.00</price.amount></Point>
    </Period>
  </TimeSeries>
</Publication_MarketDocument>"#;

    #[test]
    fn parses_a03_curve() {
        let p = parse(DOC.as_bytes()).unwrap();
        assert_eq!(p.len(), 4);
        assert_eq!(
            p[0].interval.start,
            "2026-01-01T23:00:00Z".parse::<Timestamp>().unwrap()
        );
        // Position 3 repeats position 2.
        assert_eq!(p[2].price, Price::per_mwh(-5.0));
        assert_eq!(p[3].price, Price::per_mwh(60.0));
    }

    #[test]
    fn acknowledgement() {
        let ack = r#"<Acknowledgement_MarketDocument><Reason><code>999</code>
            <text>No matching data found for Data item Day-ahead Prices</text></Reason></Acknowledgement_MarketDocument>"#;
        assert!(parse(ack.as_bytes()).unwrap().is_empty());
        let bad = r#"<Acknowledgement_MarketDocument><Reason><code>999</code><text>Invalid token</text></Reason></Acknowledgement_MarketDocument>"#;
        assert!(parse(bad.as_bytes()).is_err());
    }

    #[test]
    fn request_format() {
        let e = Entsoe::new("tok", "de-lu").unwrap();
        let w = Interval::new(
            "2026-01-01T23:00:00Z".parse().unwrap(),
            "2026-01-02T23:00:00Z".parse().unwrap(),
        );
        let r = e.request(w);
        assert!(r.url.contains("periodStart=202601012300"));
        assert!(r.url.contains("in_Domain=10Y1001A1001A82H"));
    }
}
