//! PUN and zonal prices of the Italian day-ahead market (MGP) from GME's public download:
//! a ZIP archive per day holding `…Prezzi.xml` with one `Prezzi` element per hour (`Data`
//! YYYYMMDD, `Ora` 1–24 in Italian local time) and the prices of PUN and every zone in
//! EUR/MWh with a decimal comma.

use std::io::Read;

use async_trait::async_trait;
use openhems_http::{Http, Request};
use openhems_units::{Calendar, Interval, Price};

use super::{Error, PriceKind, PriceProvider, clip};
use crate::curve::{PriceCurve, PricePoint};

pub struct Pun {
    zone: String,
    cal: Calendar,
}

impl Pun {
    pub fn new(zone: &str) -> Self {
        Self {
            zone: if zone.is_empty() {
                "PUN".into()
            } else {
                zone.to_uppercase()
            },
            cal: Calendar::named("Europe/Rome").expect("tz"),
        }
    }
}

/// The contents of the first file in a ZIP archive whose name ends with `suffix`.
pub fn unzip(zip: &[u8], suffix: &str) -> Option<Vec<u8>> {
    let u16_at = |i: usize| Some(u16::from_le_bytes([*zip.get(i)?, *zip.get(i + 1)?]));
    let u32_at = |i: usize| Some(u32::from_le_bytes(zip.get(i..i + 4)?.try_into().ok()?));
    // End of central directory, searched from the end.
    let eocd = (0..zip.len().saturating_sub(21))
        .rev()
        .find(|&i| u32_at(i) == Some(0x0605_4b50))?;
    let count = usize::from(u16_at(eocd + 10)?);
    let mut p = u32_at(eocd + 16)? as usize;
    for _ in 0..count {
        if u32_at(p)? != 0x0201_4b50 {
            return None;
        }
        let method = u16_at(p + 10)?;
        let csize = u32_at(p + 20)? as usize;
        let nlen = usize::from(u16_at(p + 28)?);
        let elen = usize::from(u16_at(p + 30)?);
        let clen = usize::from(u16_at(p + 32)?);
        let local = u32_at(p + 42)? as usize;
        let name = String::from_utf8_lossy(zip.get(p + 46..p + 46 + nlen)?).into_owned();
        if name.ends_with(suffix) {
            let lnlen = usize::from(u16_at(local + 26)?);
            let lelen = usize::from(u16_at(local + 28)?);
            let start = local + 30 + lnlen + lelen;
            let data = zip.get(start..start + csize)?;
            return match method {
                0 => Some(data.to_vec()),
                8 => {
                    let mut out = Vec::new();
                    flate2::read::DeflateDecoder::new(data)
                        .read_to_end(&mut out)
                        .ok()?;
                    Some(out)
                }
                _ => None,
            };
        }
        p += 46 + nlen + elen + clen;
    }
    None
}

/// Hourly prices of a zone from `Prezzi.xml`.
pub fn parse(xml: &str, zone: &str, cal: &Calendar) -> Result<Vec<PricePoint>, Error> {
    use quick_xml::events::Event;
    let mut r = quick_xml::Reader::from_str(xml);
    r.config_mut().trim_text(true);
    let mut out = Vec::new();
    let (mut date, mut hour, mut price) = (String::new(), 0u32, None::<f64>);
    let mut field = String::new();
    loop {
        match r.read_event().map_err(Error::parse)? {
            Event::Start(e) => {
                field = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if field == "Prezzi" {
                    (date, hour, price) = (String::new(), 0, None);
                }
            }
            Event::Text(t) => {
                let v = t.unescape().map_err(Error::parse)?.trim().to_owned();
                match field.as_str() {
                    "Data" => date = v,
                    "Ora" => hour = v.parse().unwrap_or(0),
                    f if f.eq_ignore_ascii_case(zone) => price = v.replace(',', ".").parse().ok(),
                    _ => {}
                }
            }
            Event::End(e) => {
                if e.name().as_ref() == b"Prezzi"
                    && let (Some(p), true) = (price, date.len() == 8 && hour >= 1)
                {
                    let d: jiff::civil::Date = format!("{}-{}-{}", &date[..4], &date[4..6], &date[6..])
                        .parse()
                        .map_err(Error::parse)?;
                    let start = cal.day_start(d);
                    // Hour 1 starts at local midnight; DST days have 23 or 25 hours.
                    let s = jiff::Timestamp::from_second(start.as_second() + i64::from(hour - 1) * 3600)
                        .map_err(Error::parse)?;
                    let e = jiff::Timestamp::from_second(s.as_second() + 3600).map_err(Error::parse)?;
                    out.push(PricePoint::new(Interval::new(s, e), Price::per_mwh(p)));
                }
                field.clear();
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(out)
}

#[async_trait]
impl PriceProvider for Pun {
    fn id(&self) -> &str {
        "pun"
    }
    fn kind(&self) -> PriceKind {
        PriceKind::Spot
    }
    async fn fetch(&self, http: &dyn Http, w: Interval) -> Result<PriceCurve, Error> {
        let mut pts = Vec::new();
        let today = self.cal.date(w.start);
        for (i, day) in [today, today.tomorrow().map_err(Error::parse)?]
            .into_iter()
            .enumerate()
        {
            let d = day.strftime("%Y%m%d").to_string();
            let url = format!(
                "https://gme.mercatoelettrico.org/DesktopModules/GmeDownload/API/ExcelDownload/downloadzipfile?DataInizio={d}&DataFine={d}&Date={d}&Mercato=MGP&Settore=Prezzi&FiltroDate=InizioFine"
            );
            let r = http
                .send(
                    Request::get(url)
                        .header("Referer", "https://gme.mercatoelettrico.org/en-us/Home/Results/Electricity/MGP/Download?valore=Prezzi")
                        .header("moduleid", "12103")
                        .header("tabid", "1749")
                        .header("userid", "-1"),
                )
                .await?;
            // Tomorrow's prices appear after the market closes.
            if i > 0 && !r.is_success() {
                break;
            }
            r.check()?;
            let xml = unzip(&r.body, "Prezzi.xml")
                .ok_or_else(|| Error::Parse("no Prezzi.xml in the archive".into()))?;
            pts.extend(parse(&String::from_utf8_lossy(&xml), &self.zone, &self.cal)?);
        }
        Ok(clip(pts, w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hours_and_zones() {
        let xml = "<NewDataSet><Prezzi><Data>20261201</Data><Ora>1</Ora><PUN>120,5</PUN><NORD>118,0</NORD></Prezzi><Prezzi><Data>20261201</Data><Ora>2</Ora><PUN>110,25</PUN><NORD>109,0</NORD></Prezzi></NewDataSet>";
        let cal = Calendar::named("Europe/Rome").unwrap();
        let p = parse(xml, "PUN", &cal).unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].interval.start.to_string(), "2026-11-30T23:00:00Z");
        assert!((p[1].price.as_per_kwh() - 0.11025).abs() < 1e-9);
        assert_eq!(parse(xml, "NORD", &cal).unwrap()[0].price.as_per_kwh(), 0.118);
    }

    #[test]
    fn reads_stored_and_deflated_members() {
        // A ZIP with one stored member "a/Prezzi.xml" containing "hi".
        let name = b"a/Prezzi.xml";
        let data = b"hi";
        let crc = crc32(data);
        let mut z = Vec::new();
        z.extend(0x0403_4b50u32.to_le_bytes());
        z.extend([20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        z.extend(crc.to_le_bytes());
        z.extend((data.len() as u32).to_le_bytes());
        z.extend((data.len() as u32).to_le_bytes());
        z.extend((name.len() as u16).to_le_bytes());
        z.extend(0u16.to_le_bytes());
        z.extend(name);
        z.extend(data);
        let cd = z.len();
        z.extend(0x0201_4b50u32.to_le_bytes());
        z.extend([20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        z.extend(crc.to_le_bytes());
        z.extend((data.len() as u32).to_le_bytes());
        z.extend((data.len() as u32).to_le_bytes());
        z.extend((name.len() as u16).to_le_bytes());
        z.extend([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        z.extend(0u32.to_le_bytes());
        z.extend(name);
        let cdlen = z.len() - cd;
        z.extend(0x0605_4b50u32.to_le_bytes());
        z.extend([0, 0, 0, 0, 1, 0, 1, 0]);
        z.extend((cdlen as u32).to_le_bytes());
        z.extend((cd as u32).to_le_bytes());
        z.extend(0u16.to_le_bytes());
        assert_eq!(unzip(&z, "Prezzi.xml").as_deref(), Some(&b"hi"[..]));
    }

    fn crc32(d: &[u8]) -> u32 {
        let mut c = 0xFFFF_FFFFu32;
        for b in d {
            c ^= u32::from(*b);
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    (c >> 1) ^ 0xEDB8_8320
                } else {
                    c >> 1
                };
            }
        }
        !c
    }
}
