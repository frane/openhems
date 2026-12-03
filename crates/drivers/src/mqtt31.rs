//! A small MQTT 3.1 client (protocol name `MQIsdp`, level 3) over TLS, for gateways that
//! do not speak 3.1.1. QoS 0 publishing, subscriptions and keep-alive pings.

use std::sync::Arc;
use std::time::Duration;

use openhems_driver::{Error, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

/// A TLS connection to `host:port` with the public web roots.
pub async fn tls(host: &str, port: u16) -> Result<TlsStream<tokio::net::TcpStream>> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| Error::Connect(e.to_string()))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = ServerName::try_from(host.to_owned()).map_err(|e| Error::Config(e.to_string()))?;
    let tcp = tokio::time::timeout(
        Duration::from_secs(15),
        tokio::net::TcpStream::connect((host, port)),
    )
    .await
    .map_err(|_| Error::Timeout)?
    .map_err(|e| Error::Connect(e.to_string()))?;
    tokio::time::timeout(
        Duration::from_secs(15),
        TlsConnector::from(Arc::new(cfg)).connect(name, tcp),
    )
    .await
    .map_err(|_| Error::Timeout)?
    .map_err(|e| Error::Connect(e.to_string()))
}

fn remaining(mut n: usize) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let mut b = (n % 128) as u8;
        n /= 128;
        if n > 0 {
            b |= 0x80;
        }
        out.push(b);
        if n == 0 {
            return out;
        }
    }
}

fn string(s: &[u8]) -> Vec<u8> {
    let mut v = (s.len() as u16).to_be_bytes().to_vec();
    v.extend_from_slice(s);
    v
}

fn packet(first: u8, body: &[u8]) -> Vec<u8> {
    let mut p = vec![first];
    p.extend(remaining(body.len()));
    p.extend_from_slice(body);
    p
}

/// CONNECT (MQTT 3.1) with a clean session, user name and password.
pub fn connect_packet(client_id: &str, user: &str, password: &str, keep_alive: u16) -> Vec<u8> {
    connect_packet_as(b"MQIsdp", 3, client_id, user, password, keep_alive)
}

/// CONNECT under a protocol name and level (`MQTT`, 4 for 3.1.1).
pub fn connect_packet_as(
    name: &[u8],
    level: u8,
    client_id: &str,
    user: &str,
    password: &str,
    keep_alive: u16,
) -> Vec<u8> {
    let mut b = string(name);
    b.push(level);
    b.push(0x80 | 0x40 | 0x02);
    b.extend(keep_alive.to_be_bytes());
    b.extend(string(client_id.as_bytes()));
    b.extend(string(user.as_bytes()));
    b.extend(string(password.as_bytes()));
    packet(0x10, &b)
}

pub fn subscribe_packet(id: u16, topics: &[&str]) -> Vec<u8> {
    let mut b = id.to_be_bytes().to_vec();
    for t in topics {
        b.extend(string(t.as_bytes()));
        b.push(0);
    }
    packet(0x82, &b)
}

pub fn publish_packet(topic: &str, payload: &[u8]) -> Vec<u8> {
    let mut b = string(topic.as_bytes());
    b.extend_from_slice(payload);
    packet(0x30, &b)
}

/// A received packet: (type nibble, flags, body).
pub type Packet = (u8, u8, Vec<u8>);

/// A PUBLISH body split into topic and payload.
pub fn publish_parts(flags: u8, body: &[u8]) -> Option<(String, Vec<u8>)> {
    let n = usize::from(u16::from_be_bytes([*body.first()?, *body.get(1)?]));
    let topic = String::from_utf8_lossy(body.get(2..2 + n)?).into_owned();
    let skip = if (flags >> 1) & 3 > 0 { 2 } else { 0 };
    Some((topic, body.get(2 + n + skip..)?.to_vec()))
}

pub struct Client {
    io: TlsStream<tokio::net::TcpStream>,
    next_id: u16,
}

impl Client {
    pub async fn connect(host: &str, port: u16, client_id: &str, user: &str, password: &str) -> Result<Self> {
        Self::connect_as(host, port, connect_packet(client_id, user, password, 120)).await
    }

    /// As [`Client::connect`], speaking MQTT 3.1.1.
    pub async fn connect_311(
        host: &str,
        port: u16,
        client_id: &str,
        user: &str,
        password: &str,
    ) -> Result<Self> {
        Self::connect_as(
            host,
            port,
            connect_packet_as(b"MQTT", 4, client_id, user, password, 120),
        )
        .await
    }

    async fn connect_as(host: &str, port: u16, packet: Vec<u8>) -> Result<Self> {
        let mut c = Self {
            io: tls(host, port).await?,
            next_id: 1,
        };
        c.send(&packet).await?;
        let (t, _, body) = c.read(Duration::from_secs(15)).await?;
        if t != 2 || body.get(1) != Some(&0) {
            return Err(Error::Connect(format!(
                "the MQTT gateway refused the connection ({})",
                body.get(1).copied().unwrap_or(0xFF)
            )));
        }
        Ok(c)
    }

    pub async fn send(&mut self, p: &[u8]) -> Result<()> {
        self.io
            .write_all(p)
            .await
            .map_err(|e| Error::Connect(e.to_string()))
    }

    pub async fn subscribe(&mut self, topics: &[&str]) -> Result<()> {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let p = subscribe_packet(self.next_id, topics);
        self.send(&p).await
    }

    pub async fn publish(&mut self, topic: &str, payload: &[u8]) -> Result<()> {
        self.send(&publish_packet(topic, payload)).await
    }

    pub async fn ping(&mut self) -> Result<()> {
        self.send(&[0xC0, 0x00]).await
    }

    /// The next packet, waiting at most `within`.
    pub async fn read(&mut self, within: Duration) -> Result<Packet> {
        let io = &mut self.io;
        tokio::time::timeout(within, async {
            let mut h = [0u8; 1];
            io.read_exact(&mut h).await?;
            let (mut n, mut mul) = (0usize, 1usize);
            loop {
                let mut b = [0u8; 1];
                io.read_exact(&mut b).await?;
                n += usize::from(b[0] & 0x7F) * mul;
                if b[0] & 0x80 == 0 || mul > 128 * 128 * 128 {
                    break;
                }
                mul *= 128;
            }
            let mut body = vec![0u8; n];
            io.read_exact(&mut body).await?;
            Ok::<_, std::io::Error>((h[0] >> 4, h[0] & 0x0F, body))
        })
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|e| Error::Connect(e.to_string()))
    }

    pub async fn close(mut self) {
        let _ = self.send(&[0xE0, 0x00]).await;
        let _ = self.io.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets() {
        let c = connect_packet("c", "u", "p", 60);
        assert_eq!(&c[..2], &[0x10, 21]);
        assert_eq!(&c[2..10], b"\x00\x06MQIsdp");
        assert_eq!(c[10], 3);
        assert_eq!(c[11], 0xC2);
        assert_eq!(remaining(321), vec![0xC1, 0x02]);
        let p = publish_packet("a/b", b"xy");
        assert_eq!(p, vec![0x30, 7, 0, 3, b'a', b'/', b'b', b'x', b'y']);
        assert_eq!(
            publish_parts(0, &p[2..]),
            Some(("a/b".to_owned(), b"xy".to_vec()))
        );
        assert_eq!(subscribe_packet(5, &["t"]), vec![0x82, 6, 0, 5, 0, 1, b't', 0]);
    }
}
