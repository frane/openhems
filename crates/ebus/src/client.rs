//! An active client on an enhanced adapter, over TCP or a serial port.

use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::enhanced::{Command, Message, Parser};
use crate::symbol::{crc, stuff, unstuff};
use crate::telegram::{Request, Response};
use crate::{ACK, ESC, Error, NAK, Result, SYN};

/// Bytes take about 4.2 ms each at 2400 baud; a whole telegram fits well within this.
const STEP: Duration = Duration::from_millis(250);
const WAIT_SYN: Duration = Duration::from_secs(3);

pub struct EnhancedClient<T> {
    io: T,
    parser: Parser,
}

impl<T: AsyncRead + AsyncWrite + Unpin> EnhancedClient<T> {
    pub async fn new(mut io: T) -> Result<Self> {
        io.write_all(&Command::Init(0).encode()).await?;
        Ok(Self {
            io,
            parser: Parser::new(),
        })
    }

    async fn next(&mut self, within: Duration) -> Result<Message> {
        let mut b = [0u8; 1];
        loop {
            match tokio::time::timeout(within, self.io.read(&mut b)).await {
                Err(_) => return Err(Error::Timeout),
                Ok(Ok(0)) => return Err(Error::Adapter("connection closed".into())),
                Ok(Ok(_)) => {
                    if let Some(m) = self.parser.push(b[0]) {
                        return Ok(m);
                    }
                }
                Ok(Err(e)) => return Err(e.into()),
            }
        }
    }

    async fn received(&mut self) -> Result<u8> {
        loop {
            match self.next(STEP).await? {
                Message::Received(b) => return Ok(b),
                Message::ErrorEbus(e) => return Err(Error::Adapter(format!("bus error {e:#04x}"))),
                Message::ErrorHost(e) => return Err(Error::Adapter(format!("host error {e:#04x}"))),
                _ => {}
            }
        }
    }

    async fn send(&mut self, b: u8) -> Result<()> {
        self.io.write_all(&Command::Send(b).encode()).await?;
        let echo = self.received().await?;
        if echo != b {
            return Err(Error::Arbitration);
        }
        Ok(())
    }

    async fn release(&mut self) {
        let _ = self.io.write_all(&Command::Send(SYN).encode()).await;
    }

    /// Sends a request and returns the slave's answer (for slave destinations).
    pub async fn transact(&mut self, req: &Request) -> Result<Option<Response>> {
        // Arbitration starts after a SYN.
        let deadline = tokio::time::Instant::now() + WAIT_SYN;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                return Err(Error::Timeout);
            }
            if let Message::Received(SYN) = self.next(left).await? {
                break;
            }
        }
        self.io.write_all(&Command::Start(req.source.0).encode()).await?;
        loop {
            match self.next(STEP).await? {
                Message::Started(a) if a == req.source.0 => break,
                Message::Failed(_) => return Err(Error::Arbitration),
                Message::ErrorEbus(e) => return Err(Error::Adapter(format!("bus error {e:#04x}"))),
                _ => {}
            }
        }
        let result = self.after_arbitration(req).await;
        self.release().await;
        result
    }

    async fn after_arbitration(&mut self, req: &Request) -> Result<Option<Response>> {
        let symbols = req.with_crc();
        for b in stuff(&symbols[1..]) {
            self.send(b).await?;
        }
        if !req.expects_ack() {
            return Ok(None);
        }
        match self.received().await? {
            ACK => {}
            NAK => return Err(Error::Nak),
            b => return Err(Error::Adapter(format!("unexpected {b:#04x} instead of ACK"))),
        }
        if !req.expects_response() {
            return Ok(None);
        }
        // Slave part: NN, data, CRC — stuffed on the wire.
        let mut wire = Vec::new();
        let symbols = loop {
            let b = self.received().await?;
            wire.push(b);
            if b == ESC {
                continue;
            }
            let s = unstuff(&wire).ok_or(Error::Short)?;
            if let Some(&n) = s.first()
                && s.len() == n as usize + 2
            {
                break s;
            }
            if s.len() > 18 {
                return Err(Error::TooLong(s.len()));
            }
        };
        let n = symbols[0] as usize;
        let want = crc(&symbols[..=n]);
        if symbols[n + 1] != want {
            self.send(NAK).await?;
            return Err(Error::Crc {
                got: symbols[n + 1],
                want,
            });
        }
        self.send(ACK).await?;
        Ok(Some(Response {
            data: symbols[1..=n].to_vec(),
        }))
    }
}

/// Connects to an enhanced adapter over TCP (e.g. port 9999 of a network adapter).
pub async fn tcp(addr: &str) -> Result<EnhancedClient<tokio::net::TcpStream>> {
    let s = tokio::net::TcpStream::connect(addr).await?;
    s.set_nodelay(true)?;
    EnhancedClient::new(s).await
}

/// Opens an enhanced adapter on a serial port (115200 baud, as the adapters use).
#[cfg(feature = "serial")]
pub async fn serial(path: &str) -> Result<EnhancedClient<tokio_serial::SerialStream>> {
    use tokio_serial::SerialPortBuilderExt;
    let s = tokio_serial::new(path, 115_200)
        .open_native_async()
        .map_err(|e| Error::Adapter(e.to_string()))?;
    EnhancedClient::new(s).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enhanced::Command;

    /// A fake adapter: answers arbitration, echoes sends and plays a slave.
    async fn adapter(mut io: tokio::io::DuplexStream, answer: Vec<u8>) {
        let frame = |cmd: u8, d: u8| [0xC0 | (cmd << 2) | (d >> 6), 0x80 | (d & 0x3F)];
        let mut buf = [0u8; 2];
        // INIT
        io.read_exact(&mut buf).await.unwrap();
        io.write_all(&frame(0x1, SYN)).await.unwrap();
        // START
        io.read_exact(&mut buf).await.unwrap();
        let addr = ((buf[0] & 3) << 6) | (buf[1] & 0x3F);
        io.write_all(&frame(0x2, addr)).await.unwrap();
        let mut sent = 0;
        loop {
            if io.read_exact(&mut buf).await.is_err() {
                return;
            }
            let d = ((buf[0] & 3) << 6) | (buf[1] & 0x3F);
            io.write_all(&frame(0x1, d)).await.unwrap();
            sent += 1;
            // After the master part (ZZ PB SB NN CRC = 5 bytes) the slave answers.
            if sent == 5 {
                io.write_all(&frame(0x1, ACK)).await.unwrap();
                for b in stuff(&answer) {
                    io.write_all(&frame(0x1, b)).await.unwrap();
                }
            }
            if d == SYN {
                return;
            }
        }
    }

    #[tokio::test]
    async fn reads_a_slave_answer() {
        let (a, b) = tokio::io::duplex(256);
        let resp = Response {
            data: vec![0xB5, b'H', b'M', b'U', b'0', b'0', 0x02, 0x10, 0x01, 0x00],
        };
        tokio::spawn(adapter(b, resp.with_crc()));
        let mut c = EnhancedClient::new(a).await.unwrap();
        let req = crate::ident::request(0x31, 0x08).unwrap();
        let got = c.transact(&req).await.unwrap().unwrap();
        assert_eq!(got, resp);
        let id = crate::ident::parse(&got.data).unwrap();
        assert_eq!(id.device, "HMU00");
        let _ = Command::Info(0);
    }
}
