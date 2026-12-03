//! DLMS/COSEM push data from utility meters: the HAN ports in Norway, Sweden, Denmark and
//! Finland, the customer interface of Austrian smart meters and other IDIS meters.
//!
//! Meters push a data notification every few seconds, framed in HDLC (most HAN ports) or
//! wired M-Bus long frames (Austria), plain or encrypted with AES-128-GCM
//! (general-glo-ciphering) under a key from the grid operator. The data is an A-XDR tree:
//! OBIS codes next to their values, optionally with scaler and unit, or a fixed list
//! without codes (Kaifa).
//!
//! Everything here is sans-I/O: feed bytes, get readings.

use aes::Aes128;
use ctr::cipher::{KeyIvInit, StreamCipher};

use crate::meters::Reading;

// ---------------------------------------------------------------- framing

/// CRC-16/X-25 (HDLC frame and header check sequence).
pub fn crc16_x25(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xffff;
    for &b in data {
        crc ^= u16::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x8408
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Splits HDLC frames (`7E A0 LL … FCS 7E`) off `buf`: the information fields of complete,
/// valid frames (segments joined) and how many bytes were consumed.
pub fn hdlc_frames(buf: &[u8]) -> (Vec<Vec<u8>>, usize) {
    let mut out = Vec::new();
    let mut pending: Vec<u8> = Vec::new();
    let mut i = 0;
    let mut used = 0;
    while i + 3 <= buf.len() {
        if buf[i] != 0x7e || buf[i + 1] & 0xf0 != 0xa0 {
            i += 1;
            used = i;
            continue;
        }
        let len = (usize::from(buf[i + 1] & 0x07) << 8) | usize::from(buf[i + 2]);
        if len < 7 {
            i += 1;
            used = i;
            continue;
        }
        let end = i + 1 + len;
        if end >= buf.len() {
            break; // incomplete
        }
        if buf[end] != 0x7e {
            i += 1;
            used = i;
            continue;
        }
        let frame = &buf[i + 1..end];
        let fcs = u16::from_le_bytes([frame[len - 2], frame[len - 1]]);
        if crc16_x25(&frame[..len - 2]) != fcs {
            i += 1;
            used = i;
            continue;
        }
        let segmented = frame[0] & 0x08 != 0;
        // Format (2), destination and source addresses (each until a byte with bit 0 set),
        // control (1), header check (2).
        let mut p = 2;
        for _ in 0..2 {
            while p < frame.len() && frame[p] & 1 == 0 {
                p += 1;
            }
            p += 1;
        }
        p += 1 + 2;
        if p <= len - 2 {
            let mut info = &frame[p..len - 2];
            // LLC header of the first segment.
            if pending.is_empty() && info.starts_with(&[0xe6, 0xe7, 0x00]) {
                info = &info[3..];
            }
            pending.extend_from_slice(info);
            if !segmented {
                out.push(core::mem::take(&mut pending));
            }
        }
        // The closing flag may open the next frame.
        i = end;
        used = if pending.is_empty() { end } else { used };
    }
    (out, used.min(buf.len()))
}

/// Splits wired M-Bus long frames (`68 L L 68 C A CI … CS 16`) off `buf` and joins the
/// user data of consecutive segments (CI 0x00, 0x01 … with 0x10 set on the last).
pub fn mbus_frames(buf: &[u8]) -> (Vec<Vec<u8>>, usize) {
    let mut out = Vec::new();
    let mut pending: Vec<u8> = Vec::new();
    let mut i = 0;
    let mut used = 0;
    while i + 6 <= buf.len() {
        if buf[i] != 0x68 || buf[i + 3] != 0x68 || buf[i + 1] != buf[i + 2] {
            i += 1;
            if pending.is_empty() {
                used = i;
            }
            continue;
        }
        let len = usize::from(buf[i + 1]);
        let end = i + 4 + len + 2;
        if end > buf.len() {
            break;
        }
        let body = &buf[i + 4..i + 4 + len];
        let cs = body.iter().fold(0u8, |a, b| a.wrapping_add(*b));
        if cs != buf[end - 2] || buf[end - 1] != 0x16 || len < 5 {
            i += 1;
            continue;
        }
        let ci = body[2];
        // C, A, CI, then the transport SAPs.
        pending.extend_from_slice(&body[5..]);
        if ci & 0x10 != 0 || (ci == 0x00 && !looks_segmented(&pending)) {
            out.push(core::mem::take(&mut pending));
            used = end;
        }
        i = end;
    }
    (out, used.min(buf.len()))
}

/// Whether an APDU is still missing bytes (its declared length is longer than what we have).
fn looks_segmented(apdu: &[u8]) -> bool {
    if apdu.first() != Some(&0xdb) || apdu.len() < 11 {
        return false;
    }
    let mut p = 10;
    match axdr_len(apdu, &mut p) {
        Some(n) => apdu.len() < p + n,
        None => true,
    }
}

// ---------------------------------------------------------------- APDU

fn axdr_len(b: &[u8], p: &mut usize) -> Option<usize> {
    let first = *b.get(*p)?;
    *p += 1;
    if first & 0x80 == 0 {
        return Some(usize::from(first));
    }
    let n = usize::from(first & 0x7f);
    let mut len = 0usize;
    for _ in 0..n {
        len = (len << 8) | usize::from(*b.get(*p)?);
        *p += 1;
    }
    Some(len)
}

/// Decrypts AES-128-GCM ciphertext without checking the tag (we only read): counter mode
/// from IV ‖ 00000002.
pub fn gcm_decrypt(key: &[u8; 16], iv: &[u8; 12], data: &mut [u8]) {
    let mut ctr = [0u8; 16];
    ctr[..12].copy_from_slice(iv);
    ctr[15] = 2;
    let mut c = ctr::Ctr32BE::<Aes128>::new(key.into(), &ctr.into());
    c.apply_keystream(data);
}

/// Parses a hex key (`00112233…`, spaces allowed).
pub fn parse_key(s: &str) -> Option<[u8; 16]> {
    let h: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if h.len() != 32 {
        return None;
    }
    let mut k = [0u8; 16];
    for (i, b) in k.iter_mut().enumerate() {
        *b = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(k)
}

/// The data of an APDU: data-notification (plain) or general-glo-ciphering (decrypted
/// with `key`). Returns the notification body after invoke id and date-time.
pub fn apdu_data(apdu: &[u8], key: Option<&[u8; 16]>) -> Option<Vec<u8>> {
    match *apdu.first()? {
        0x0f => {
            // Invoke id and priority (4), then an optional date-time as octet string.
            let mut p = 5;
            match *apdu.get(p)? {
                0x00 => p += 1,
                0x09 => {
                    let n = usize::from(*apdu.get(p + 1)?);
                    p += 2 + n;
                }
                0x0c => p += 13,
                _ => {}
            }
            apdu.get(p..).map(<[u8]>::to_vec)
        }
        0xdb => {
            let key = key?;
            let mut p = 1;
            let st_len = usize::from(*apdu.get(p)?);
            p += 1;
            let system_title = apdu.get(p..p + st_len)?;
            p += st_len;
            let len = axdr_len(apdu, &mut p)?;
            let body = apdu.get(p..p + len)?;
            let sc = *body.first()?;
            let fc = body.get(1..5)?;
            let mut iv = [0u8; 12];
            iv[..8].copy_from_slice(system_title.get(..8)?);
            iv[8..].copy_from_slice(fc);
            // With authentication the last 12 bytes are the tag.
            let end = if sc & 0x10 != 0 {
                body.len().checked_sub(12)?
            } else {
                body.len()
            };
            let mut plain = body.get(5..end)?.to_vec();
            gcm_decrypt(key, &iv, &mut plain);
            apdu_data(&plain, None)
        }
        _ => None,
    }
}

// ---------------------------------------------------------------- A-XDR data

#[derive(Clone, Debug, PartialEq)]
pub enum Data {
    Null,
    List(Vec<Data>),
    Int(i64),
    UInt(u64),
    Float(f64),
    Bytes(Vec<u8>),
    Text(String),
    Bool(bool),
    Enum(u8),
}

/// Decodes one A-XDR value.
pub fn decode(b: &[u8], p: &mut usize) -> Option<Data> {
    let tag = *b.get(*p)?;
    *p += 1;
    let take = |p: &mut usize, n: usize| -> Option<&[u8]> {
        let s = b.get(*p..*p + n)?;
        *p += n;
        Some(s)
    };
    Some(match tag {
        0x00 => Data::Null,
        0x01 | 0x02 => {
            let n = axdr_len(b, p)?;
            let mut v = Vec::with_capacity(n.min(256));
            for _ in 0..n {
                v.push(decode(b, p)?);
            }
            Data::List(v)
        }
        0x03 => Data::Bool(*take(p, 1)?.first()? != 0),
        0x05 => Data::Int(i64::from(i32::from_be_bytes(take(p, 4)?.try_into().ok()?))),
        0x06 => Data::UInt(u64::from(u32::from_be_bytes(take(p, 4)?.try_into().ok()?))),
        0x09 => {
            let n = axdr_len(b, p)?;
            Data::Bytes(take(p, n)?.to_vec())
        }
        0x0a | 0x0c => {
            let n = axdr_len(b, p)?;
            Data::Text(String::from_utf8_lossy(take(p, n)?).into_owned())
        }
        0x0f => Data::Int(i64::from(take(p, 1)?[0] as i8)),
        0x10 => Data::Int(i64::from(i16::from_be_bytes(take(p, 2)?.try_into().ok()?))),
        0x11 => Data::UInt(u64::from(take(p, 1)?[0])),
        0x12 => Data::UInt(u64::from(u16::from_be_bytes(take(p, 2)?.try_into().ok()?))),
        0x14 => Data::Int(i64::from_be_bytes(take(p, 8)?.try_into().ok()?)),
        0x15 => Data::UInt(u64::from_be_bytes(take(p, 8)?.try_into().ok()?)),
        0x16 => Data::Enum(take(p, 1)?[0]),
        0x17 => Data::Float(f64::from(f32::from_be_bytes(take(p, 4)?.try_into().ok()?))),
        0x18 => Data::Float(f64::from_be_bytes(take(p, 8)?.try_into().ok()?)),
        0x19 => Data::Bytes(take(p, 12)?.to_vec()),
        0x1a => Data::Bytes(take(p, 5)?.to_vec()),
        0x1b => Data::Bytes(take(p, 4)?.to_vec()),
        _ => return None,
    })
}

impl Data {
    fn number(&self) -> Option<f64> {
        match self {
            Data::Int(i) => Some(*i as f64),
            Data::UInt(u) => Some(*u as f64),
            Data::Float(f) => Some(*f),
            _ => None,
        }
    }
}

/// Depth-first leaves of the tree, with each scaler-unit pair kept as one item.
fn flatten<'a>(d: &'a Data, out: &mut Vec<&'a Data>) {
    match d {
        Data::List(v) if v.len() == 2 && matches!(v[0], Data::Int(_)) && matches!(v[1], Data::Enum(_)) => {
            out.push(d)
        }
        Data::List(v) => v.iter().for_each(|x| flatten(x, out)),
        x => out.push(x),
    }
}

/// OBIS C.D.E (ignoring medium and channel) to a reading field, in base units after scaling.
fn assign(r: &mut Reading, obis: &[u8], v: f64) {
    match (obis[2], obis[3], obis[4]) {
        (1, 7, 0) => r.power_w = Some(r.power_w.unwrap_or(0.0) + v),
        (2, 7, 0) => r.power_w = Some(r.power_w.unwrap_or(0.0) - v),
        (1, 8, 0) => r.import_wh = Some(v),
        (2, 8, 0) => r.export_wh = Some(v),
        (31, 7, 0) => r.phase_current_a[0] = Some(v),
        (51, 7, 0) => r.phase_current_a[1] = Some(v),
        (71, 7, 0) => r.phase_current_a[2] = Some(v),
        (32, 7, 0) => r.phase_voltage_v[0] = Some(v),
        (52, 7, 0) => r.phase_voltage_v[1] = Some(v),
        (72, 7, 0) => r.phase_voltage_v[2] = Some(v),
        (21, 7, 0) => r.phase_power_w[0] = Some(r.phase_power_w[0].unwrap_or(0.0) + v),
        (41, 7, 0) => r.phase_power_w[1] = Some(r.phase_power_w[1].unwrap_or(0.0) + v),
        (61, 7, 0) => r.phase_power_w[2] = Some(r.phase_power_w[2].unwrap_or(0.0) + v),
        (22, 7, 0) => r.phase_power_w[0] = Some(r.phase_power_w[0].unwrap_or(0.0) - v),
        (42, 7, 0) => r.phase_power_w[1] = Some(r.phase_power_w[1].unwrap_or(0.0) - v),
        (62, 7, 0) => r.phase_power_w[2] = Some(r.phase_power_w[2].unwrap_or(0.0) - v),
        _ => {}
    }
}

/// Unit scale without a scaler-unit pair, for the meters that send none.
fn implied_scale(kamstrup: bool, obis: &[u8]) -> f64 {
    if !kamstrup {
        return 1.0;
    }
    // Kamstrup HAN lists: currents in 0.01 A, energies in 0.01 kWh, the rest in base units.
    match (obis[2], obis[3]) {
        (31 | 51 | 71, 7) => 0.01,
        (1..=4, 8) => 10.0,
        _ => 1.0,
    }
}

/// A reading from the notification data.
pub fn reading(data: &Data) -> Reading {
    let mut items = Vec::new();
    flatten(data, &mut items);
    let mut r = Reading::default();
    let obis_at = |i: usize| match items.get(i) {
        Some(Data::Bytes(b)) if b.len() == 6 => Some(b.as_slice()),
        _ => None,
    };
    let kamstrup = items
        .iter()
        .any(|d| matches!(d, Data::Text(t) if t.starts_with("Kamstrup")));
    let mut any_obis = false;
    for i in 0..items.len() {
        let Some(obis) = obis_at(i) else {
            continue;
        };
        any_obis = true;
        if obis[2..5] == [96, 1, 0] {
            r.meter_id = match items.get(i + 1) {
                Some(Data::Text(t)) => Some(t.clone()),
                Some(Data::Bytes(b)) => Some(String::from_utf8_lossy(b).into_owned()),
                _ => None,
            };
            continue;
        }
        let Some(v) = items.get(i + 1).and_then(|d| d.number()) else {
            continue;
        };
        let scale = match items.get(i + 2) {
            Some(Data::List(su)) if su.len() == 2 => match su[0] {
                Data::Int(s) => 10f64.powi(s as i32),
                _ => 1.0,
            },
            _ => implied_scale(kamstrup, obis),
        };
        assign(&mut r, obis, v * scale);
    }
    if !any_obis {
        if items.first().is_some_and(|d| d.number().is_some()) {
            positional(&items, &mut r);
        } else {
            kaifa(&items, &mut r);
        }
    }
    r
}

/// Lists without OBIS codes that start with the values (Landis+Gyr E450 at Netz
/// Burgenland): U1-3 (V), I1-3 (0.01 A), P+ P− (W), A+ A− (Wh), then phase angles and the
/// meter id.
fn positional(items: &[&Data], r: &mut Reading) {
    let n: Vec<f64> = items.iter().filter_map(|d| d.number()).collect();
    if n.len() < 10 {
        return;
    }
    for k in 0..3 {
        r.phase_voltage_v[k] = Some(n[k]);
        r.phase_current_a[k] = Some(n[3 + k] / 100.0);
    }
    r.power_w = Some(n[6] - n[7]);
    r.import_wh = Some(n[8]);
    r.export_wh = Some(n[9]);
    r.meter_id = items.iter().find_map(|d| match d {
        Data::Bytes(b) if !b.is_empty() && b.iter().all(u8::is_ascii_graphic) => {
            Some(String::from_utf8_lossy(b).into_owned())
        }
        _ => None,
    });
}

/// Kaifa lists without OBIS codes: version, meter id, type, then P+ P− Q+ Q− (W, var),
/// currents (mA), voltages (0.1 V), and in the hourly list a clock and A+ A− R+ R− (Wh).
fn kaifa(items: &[&Data], r: &mut Reading) {
    let n: Vec<f64> = items.iter().filter_map(|d| d.number()).collect();
    let mut id = items.iter().filter_map(|d| match d {
        Data::Text(t) => Some(t.clone()),
        Data::Bytes(b) if b.len() > 6 && b.iter().all(u8::is_ascii_graphic) => {
            Some(String::from_utf8_lossy(b).into_owned())
        }
        _ => None,
    });
    // The hourly list carries a clock and the energy registers.
    let clock = items.iter().any(|d| matches!(d, Data::Bytes(b) if b.len() == 12));
    // Wiener Netze customer interface: [serial], clock, A+ A− R+ R− (Wh, varh), P+ P− Q+ Q−.
    if n.len() == 8 && clock {
        r.import_wh = Some(n[0]);
        r.export_wh = Some(n[1]);
        r.power_w = Some(n[4] - n[5]);
        r.meter_id = id.next();
        return;
    }
    let (phases, energy) = match (n.len(), clock) {
        (6, false) => (1, false),
        (10, true) => (1, true),
        (10, false) => (3, false),
        (14, true) => (3, true),
        _ => return,
    };
    // Single-phase: 4 powers, I, U (+4 energies); three-phase: 4 powers, 3 I, 3 U (+4).
    let (cur, volt) = if phases == 1 { (4, 5) } else { (4, 7) };
    r.meter_id = id.nth(1);
    r.power_w = Some(n[0] - n[1]);
    for k in 0..phases {
        r.phase_current_a[k] = Some(n[cur + k] / 1000.0);
        r.phase_voltage_v[k] = Some(n[volt + k] / 10.0);
    }
    if energy {
        let e = volt + phases;
        r.import_wh = n.get(e).copied();
        r.export_wh = n.get(e + 1).copied();
    }
}

/// Everything in one step: an APDU from HDLC or M-Bus to a reading.
pub fn apdu_reading(apdu: &[u8], key: Option<&[u8; 16]>) -> Option<Reading> {
    let body = apdu_data(apdu, key)?;
    let mut p = 0;
    let d = decode(&body, &mut p)?;
    let r = reading(&d);
    (r.power_w.is_some() || r.import_wh.is_some()).then_some(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        let h: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
        (0..h.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn gcm_counter_mode_matches_nist() {
        // NIST GCM test case 3 (96-bit IV): the ciphertext decrypts to the plaintext.
        let key: [u8; 16] = hex("feffe9928665731c6d6a8f9467308308").try_into().unwrap();
        let iv: [u8; 12] = hex("cafebabefacedbaddecaf888").try_into().unwrap();
        let mut data = hex(
            "42831ec2217774244b7221b784d0d49ce3aa212f2c02a4e035c17e2329aca12e21d514b25466931c7d8f6a5aac84aa051ba30b396a0aac973d58e091473f5985",
        );
        gcm_decrypt(&key, &iv, &mut data);
        assert_eq!(
            data,
            hex(
                "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b391aafd255"
            )
        );
    }

    /// Builds an HDLC frame around an information field.
    fn hdlc(info: &[u8], segmented: bool) -> Vec<u8> {
        let mut f = vec![0xa0 | if segmented { 0x08 } else { 0 }, 0, 0x41, 0x08, 0x83, 0x13];
        let hcs_at = f.len();
        f.extend_from_slice(&[0, 0]);
        f.extend_from_slice(info);
        f.extend_from_slice(&[0, 0]);
        let len = f.len();
        f[0] |= ((len >> 8) & 0x07) as u8;
        f[1] = (len & 0xff) as u8;
        let hcs = crc16_x25(&f[..hcs_at]).to_le_bytes();
        f[hcs_at..hcs_at + 2].copy_from_slice(&hcs);
        let fcs = crc16_x25(&f[..len - 2]).to_le_bytes();
        f[len - 2..].copy_from_slice(&fcs);
        let mut out = vec![0x7e];
        out.extend(f);
        out.push(0x7e);
        out
    }

    fn obis(c: u8, d: u8) -> Vec<u8> {
        vec![0x09, 0x06, 1, 0, c, d, 0, 255]
    }

    /// Data notification with OBIS, value and scaler-unit, as Aidon and many IDIS meters.
    fn aidon_like() -> Vec<u8> {
        let mut d = vec![0x0f, 0x40, 0, 0, 0, 0x00, 0x01, 0x04];
        // P+ 1234 W
        d.extend([0x02, 0x03]);
        d.extend(obis(1, 7));
        d.extend([0x06, 0, 0, 0x04, 0xd2, 0x02, 0x02, 0x0f, 0x00, 0x16, 0x1b]);
        // A+ 12345678 Wh with scaler 0 → as is
        d.extend([0x02, 0x03]);
        d.extend(obis(1, 8));
        d.extend([0x06, 0x00, 0xbc, 0x61, 0x4e, 0x02, 0x02, 0x0f, 0x00, 0x16, 0x1e]);
        // I L1 = 123 × 10^-1 A
        d.extend([0x02, 0x03]);
        d.extend(obis(31, 7));
        d.extend([0x10, 0x00, 0x7b, 0x02, 0x02, 0x0f, 0xff, 0x16, 0x21]);
        // U L1 = 2301 × 10^-1 V
        d.extend([0x02, 0x03]);
        d.extend(obis(32, 7));
        d.extend([0x12, 0x08, 0xfd, 0x02, 0x02, 0x0f, 0xff, 0x16, 0x23]);
        d
    }

    #[test]
    fn hdlc_with_obis_and_scalers() {
        let mut info = vec![0xe6, 0xe7, 0x00];
        info.extend(aidon_like());
        let mut stream = vec![0x00, 0x11];
        stream.extend(hdlc(&info, false));
        let (frames, used) = hdlc_frames(&stream);
        assert_eq!(frames.len(), 1);
        assert!(used > 0);
        let r = apdu_reading(&frames[0], None).unwrap();
        assert_eq!(r.power_w, Some(1234.0));
        assert_eq!(r.import_wh, Some(12_345_678.0));
        assert!((r.phase_current_a[0].unwrap() - 12.3).abs() < 1e-9);
        assert!((r.phase_voltage_v[0].unwrap() - 230.1).abs() < 1e-9);
    }

    #[test]
    fn segmented_hdlc_is_joined() {
        let mut info = vec![0xe6, 0xe7, 0x00];
        info.extend(aidon_like());
        let (a, b) = info.split_at(20);
        let mut stream = hdlc(a, true);
        stream.extend(hdlc(b, false));
        let (frames, _) = hdlc_frames(&stream);
        assert_eq!(frames.len(), 1);
        assert_eq!(apdu_reading(&frames[0], None).unwrap().power_w, Some(1234.0));
    }

    #[test]
    fn encrypted_mbus_segments() {
        // Austrian style: general-glo-ciphering in two M-Bus long frames.
        let key = parse_key("00112233445566778899AABBCCDDEEFF").unwrap();
        let system_title = hex("4b464d1020000000");
        let fc = [0, 0, 0, 7];
        let mut iv = [0u8; 12];
        iv[..8].copy_from_slice(&system_title);
        iv[8..].copy_from_slice(&fc);
        let mut cipher = aidon_like();
        // Counter mode is its own inverse.
        gcm_decrypt(&key, &iv, &mut cipher);
        let mut body = vec![0x20];
        body.extend(fc);
        body.extend(&cipher);
        let mut apdu = vec![0xdb, 0x08];
        apdu.extend(&system_title);
        apdu.extend([0x81, body.len() as u8]);
        apdu.extend(&body);
        let mbus = |ci: u8, part: &[u8]| {
            let mut b = vec![0x53, 0xff, ci, 0x01, 0x67];
            b.extend(part);
            let cs = b.iter().fold(0u8, |a, x| a.wrapping_add(*x));
            let mut f = vec![0x68, b.len() as u8, b.len() as u8, 0x68];
            f.extend(b);
            f.extend([cs, 0x16]);
            f
        };
        let (a, b) = apdu.split_at(40);
        let mut stream = mbus(0x00, a);
        stream.extend(mbus(0x11, b));
        let (frames, used) = mbus_frames(&stream);
        assert_eq!(used, stream.len());
        assert_eq!(frames.len(), 1);
        let r = apdu_reading(&frames[0], Some(&key)).unwrap();
        assert_eq!(r.power_w, Some(1234.0));
        assert!(apdu_reading(&frames[0], None).is_none());
    }

    #[test]
    fn burgenland_positional_list() {
        let mut d = vec![0x0f, 0x40, 0, 0, 0, 0x00, 0x02, 0x0e];
        for v in [231u32, 232, 230, 150, 0, 25, 345, 0, 1_234_567, 89, 10, 20, 30] {
            d.push(0x06);
            d.extend(v.to_be_bytes());
        }
        d.extend([0x09, 0x04]);
        d.extend(b"1ESY");
        let r = apdu_reading(&d, None).unwrap();
        assert_eq!(r.power_w, Some(345.0));
        assert_eq!(r.phase_current_a[0], Some(1.5));
        assert_eq!(r.phase_voltage_v[1], Some(232.0));
        assert_eq!(r.export_wh, Some(89.0));
        assert_eq!(r.meter_id.as_deref(), Some("1ESY"));
    }

    #[test]
    fn wiener_netze_list() {
        let mut d = vec![0x0f, 0x40, 0, 0, 0, 0x00, 0x02, 0x09];
        d.extend([0x09, 0x0c]);
        d.extend([0x07, 0xe8, 11, 12, 2, 10, 0, 0, 0, 0xff, 0xc4, 0]);
        for v in [5_000_000u32, 1_000, 10, 20, 1_200, 0, 5, 0] {
            d.push(0x06);
            d.extend(v.to_be_bytes());
        }
        let r = apdu_reading(&d, None).unwrap();
        assert_eq!(r.import_wh, Some(5_000_000.0));
        assert_eq!(r.power_w, Some(1200.0));
    }

    #[test]
    fn kaifa_list_without_obis() {
        // Three-phase hourly list: version, id, type, P+ P− Q+ Q−, I1-3 (mA), U1-3 (0.1 V),
        // clock, A+ A− R+ R−.
        let mut d = vec![0x0f, 0x40, 0, 0, 0, 0x00, 0x02, 0x12];
        for s in ["Kfm_001", "6970631400000000", "MA304H3E"] {
            d.extend([0x09, s.len() as u8]);
            d.extend(s.as_bytes());
        }
        let u32b = |v: u32| {
            let mut x = vec![0x06];
            x.extend(v.to_be_bytes());
            x
        };
        for v in [2500, 0, 100, 0, 3500, 4000, 4500, 2301, 2302, 2303] {
            d.extend(u32b(v));
        }
        d.extend([0x09, 0x0c]);
        d.extend([0; 12]);
        for v in [5_000_000, 100, 0, 0] {
            d.extend(u32b(v));
        }
        let r = apdu_reading(&d, None).unwrap();
        assert_eq!(r.power_w, Some(2500.0));
        assert_eq!(r.phase_current_a[2], Some(4.5));
        assert!((r.phase_voltage_v[0].unwrap() - 230.1).abs() < 1e-9);
        assert_eq!(r.import_wh, Some(5_000_000.0));
        assert_eq!(r.meter_id.as_deref(), Some("6970631400000000"));
    }
}
