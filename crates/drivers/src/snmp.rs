//! A small SNMP v1/v2c client (GET and SET of single values over UDP).
//!
//! Messages are BER: `SEQUENCE { INTEGER version (0 = v1, 1 = v2c), OCTET STRING community,
//! PDU }`, the PDU `[A0]` GetRequest, `[A3]` SetRequest or `[A2]` Response with request ID,
//! error status, error index and a sequence of `{ OID, value }` bindings.

use std::time::Duration;

use openhems_driver::{Error, Result};

/// A value in a response binding.
#[derive(Clone, Debug, PartialEq)]
pub enum SnmpValue {
    Int(i64),
    Unsigned(u64),
    Text(Vec<u8>),
    /// No such object or instance, or the end of the MIB.
    Missing,
    Other,
}

impl SnmpValue {
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(v) => Some(*v as f64),
            Self::Unsigned(v) => Some(*v as f64),
            Self::Text(t) => std::str::from_utf8(t).ok()?.trim().parse().ok(),
            _ => None,
        }
    }

    pub fn as_text(&self) -> Option<String> {
        match self {
            Self::Text(t) => Some(String::from_utf8_lossy(t).trim().to_owned()),
            _ => None,
        }
    }
}

fn len(n: usize) -> Vec<u8> {
    if n < 0x80 {
        return vec![n as u8];
    }
    let b: Vec<u8> = n.to_be_bytes().into_iter().skip_while(|x| *x == 0).collect();
    let mut out = vec![0x80 | b.len() as u8];
    out.extend(b);
    out
}

fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    out.extend(len(body.len()));
    out.extend_from_slice(body);
    out
}

fn int(v: i64) -> Vec<u8> {
    let b = v.to_be_bytes();
    let mut i = 0;
    while i < 7 && ((b[i] == 0 && b[i + 1] & 0x80 == 0) || (b[i] == 0xFF && b[i + 1] & 0x80 != 0)) {
        i += 1;
    }
    tlv(0x02, &b[i..])
}

fn oid(text: &str) -> Result<Vec<u8>> {
    let arcs: Vec<u64> = text
        .trim_start_matches('.')
        .split('.')
        .map(|a| a.parse::<u64>())
        .collect::<core::result::Result<_, _>>()
        .map_err(|_| Error::Config(format!("bad OID {text}")))?;
    if arcs.len() < 2 {
        return Err(Error::Config(format!("bad OID {text}")));
    }
    let mut body = vec![(arcs[0] * 40 + arcs[1]) as u8];
    for a in &arcs[2..] {
        let mut chunk = vec![(*a & 0x7F) as u8];
        let mut x = *a >> 7;
        while x > 0 {
            chunk.push(((x & 0x7F) as u8) | 0x80);
            x >>= 7;
        }
        chunk.reverse();
        body.extend(chunk);
    }
    Ok(tlv(0x06, &body))
}

/// A request message; `set` carries an integer for every OID.
pub fn request(version: u8, community: &str, id: i32, oids: &[&str], set: Option<i64>) -> Result<Vec<u8>> {
    let mut binds = Vec::new();
    for o in oids {
        let mut b = oid(o)?;
        b.extend(match set {
            Some(v) => int(v),
            None => vec![0x05, 0x00],
        });
        binds.extend(tlv(0x30, &b));
    }
    let mut pdu = int(i64::from(id));
    pdu.extend(int(0));
    pdu.extend(int(0));
    pdu.extend(tlv(0x30, &binds));
    let mut msg = int(i64::from(version));
    msg.extend(tlv(0x04, community.as_bytes()));
    msg.extend(tlv(if set.is_some() { 0xA3 } else { 0xA0 }, &pdu));
    Ok(tlv(0x30, &msg))
}

/// Reads one TLV at `b[*i..]`: (tag, body).
fn read<'a>(b: &'a [u8], i: &mut usize) -> Option<(u8, &'a [u8])> {
    let tag = *b.get(*i)?;
    let first = *b.get(*i + 1)?;
    *i += 2;
    let n = if first & 0x80 == 0 {
        usize::from(first)
    } else {
        let k = usize::from(first & 0x7F);
        let v = b
            .get(*i..*i + k)?
            .iter()
            .fold(0usize, |a, x| (a << 8) | usize::from(*x));
        *i += k;
        v
    };
    let body = b.get(*i..*i + n)?;
    *i += n;
    Some((tag, body))
}

fn signed(b: &[u8]) -> i64 {
    let init = if b.first().is_some_and(|x| x & 0x80 != 0) {
        -1
    } else {
        0
    };
    b.iter().fold(init, |a, x| (a << 8) | i64::from(*x))
}

/// The request ID, error status and bound values of a response.
pub fn response(b: &[u8]) -> Option<(i32, i64, Vec<SnmpValue>)> {
    let mut i = 0;
    let (_, msg) = read(b, &mut i)?;
    let mut j = 0;
    read(msg, &mut j)?; // version
    read(msg, &mut j)?; // community
    let (tag, pdu) = read(msg, &mut j)?;
    if tag != 0xA2 {
        return None;
    }
    let mut k = 0;
    let id = signed(read(pdu, &mut k)?.1) as i32;
    let status = signed(read(pdu, &mut k)?.1);
    read(pdu, &mut k)?;
    let (_, binds) = read(pdu, &mut k)?;
    let mut out = Vec::new();
    let mut m = 0;
    while m < binds.len() {
        let (_, bind) = read(binds, &mut m)?;
        let mut n = 0;
        read(bind, &mut n)?; // OID
        let (t, v) = read(bind, &mut n)?;
        out.push(match t {
            0x02 => SnmpValue::Int(signed(v)),
            0x41 | 0x42 | 0x43 | 0x46 => {
                SnmpValue::Unsigned(v.iter().fold(0u64, |a, x| (a << 8) | u64::from(*x)))
            }
            0x04 => SnmpValue::Text(v.to_vec()),
            0x80..=0x82 | 0x05 => SnmpValue::Missing,
            _ => SnmpValue::Other,
        });
    }
    Some((id, status, out))
}

/// One SNMP agent.
#[derive(Clone, Debug)]
pub struct Agent {
    pub host: String,
    pub port: u16,
    pub community: String,
    /// 0 = v1, 1 = v2c.
    pub version: u8,
}

impl Agent {
    async fn exchange(&self, oids: &[&str], set: Option<i64>) -> Result<Vec<SnmpValue>> {
        let io = |e: std::io::Error| Error::Connect(e.to_string());
        let sock = tokio::net::UdpSocket::bind(("0.0.0.0", 0)).await.map_err(io)?;
        sock.connect((self.host.trim(), self.port)).await.map_err(io)?;
        let id = rand::random::<i32>() & 0x7FFF_FFFF;
        let msg = request(self.version, &self.community, id, oids, set)?;
        for _ in 0..3 {
            sock.send(&msg).await.map_err(io)?;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            let mut buf = vec![0u8; 65535];
            while let Ok(r) = tokio::time::timeout_at(deadline, sock.recv(&mut buf)).await {
                let n = r.map_err(io)?;
                if let Some((rid, status, values)) = response(&buf[..n])
                    && rid == id
                {
                    if status != 0 {
                        return Err(Error::Protocol(format!("SNMP error status {status}")));
                    }
                    return Ok(values);
                }
            }
        }
        Err(Error::Timeout)
    }

    /// Reads values, a few OIDs per request.
    pub async fn get(&self, oids: &[&str]) -> Result<Vec<SnmpValue>> {
        let mut out = Vec::new();
        for chunk in oids.chunks(8) {
            out.extend(self.exchange(chunk, None).await?);
        }
        Ok(out)
    }

    pub async fn set_int(&self, oid: &str, value: i64) -> Result<()> {
        self.exchange(&[oid], Some(value)).await.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoding() {
        let m = request(1, "public", 1, &["1.3.6.1.2.1.1.5.0"], None).unwrap();
        assert_eq!(
            m,
            vec![
                0x30, 0x26, 0x02, 0x01, 0x01, 0x04, 0x06, b'p', b'u', b'b', b'l', b'i', b'c', 0xA0, 0x19,
                0x02, 0x01, 0x01, 0x02, 0x01, 0x00, 0x02, 0x01, 0x00, 0x30, 0x0E, 0x30, 0x0C, 0x06, 0x08,
                0x2B, 0x06, 0x01, 0x02, 0x01, 0x01, 0x05, 0x00, 0x05, 0x00
            ]
        );
        assert_eq!(
            oid("1.3.6.1.4.1.3808").unwrap(),
            vec![0x06, 0x07, 0x2B, 6, 1, 4, 1, 0x9D, 0x60]
        );
        assert_eq!(int(128), vec![0x02, 0x02, 0x00, 0x80]);
        assert_eq!(int(-1), vec![0x02, 0x01, 0xFF]);
        // A response with an integer, a gauge and a missing instance.
        let mut binds = Vec::new();
        for v in [int(230), tlv(0x42, &[0x01, 0x00]), vec![0x81, 0x00]] {
            let mut b = oid("1.3.6.1.4.1.3808.1").unwrap();
            b.extend(v);
            binds.extend(tlv(0x30, &b));
        }
        let mut pdu = int(7);
        pdu.extend(int(0));
        pdu.extend(int(0));
        pdu.extend(tlv(0x30, &binds));
        let mut msg = int(1);
        msg.extend(tlv(0x04, b"public"));
        msg.extend(tlv(0xA2, &pdu));
        let r = response(&tlv(0x30, &msg)).unwrap();
        assert_eq!(r.0, 7);
        assert_eq!(
            r.2,
            vec![SnmpValue::Int(230), SnmpValue::Unsigned(256), SnmpValue::Missing]
        );
    }
}
