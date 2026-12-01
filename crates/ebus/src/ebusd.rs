//! A client for a running ebusd daemon (text protocol, default port 8888). Useful where
//! ebusd already owns the adapter.

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use crate::telegram::{Request, Response};
use crate::{Error, Result};

pub struct Ebusd {
    stream: BufReader<TcpStream>,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

impl Ebusd {
    pub async fn connect(addr: &str) -> Result<Self> {
        Ok(Self {
            stream: BufReader::new(TcpStream::connect(addr).await?),
        })
    }

    /// Sends one command line and returns the answer (lines until an empty line).
    pub async fn command(&mut self, line: &str) -> Result<String> {
        self.stream
            .get_mut()
            .write_all(format!("{line}\n").as_bytes())
            .await?;
        let mut out = String::new();
        loop {
            let mut l = String::new();
            if self.stream.read_line(&mut l).await? == 0 {
                return Err(Error::Adapter("ebusd closed the connection".into()));
            }
            if l.trim().is_empty() {
                break;
            }
            out.push_str(&l);
        }
        let out = out.trim().to_owned();
        if let Some(e) = out.strip_prefix("ERR:") {
            return Err(Error::Adapter(e.trim().to_owned()));
        }
        Ok(out)
    }

    /// Sends a raw request through ebusd (`hex` command).
    pub async fn transact(&mut self, req: &Request) -> Result<Option<Response>> {
        let s = req.symbols();
        let line = format!("hex -s {:02x} {}", s[0], hex(&s[1..]));
        let out = self.command(&line).await?;
        if !req.expects_response() {
            return Ok(None);
        }
        let b = unhex(&out).ok_or_else(|| Error::Adapter(format!("unexpected answer {out}")))?;
        let n = *b.first().ok_or(Error::Short)? as usize;
        let data = b.get(1..=n).ok_or(Error::Short)?.to_vec();
        Ok(Some(Response { data }))
    }

    /// Reads a named message from ebusd's own configuration (`read -c circuit name`).
    pub async fn read(&mut self, circuit: &str, name: &str) -> Result<String> {
        self.command(&format!("read -c {circuit} {name}")).await
    }

    /// Writes a named message (`write -c circuit name value`).
    pub async fn write(&mut self, circuit: &str, name: &str, value: &str) -> Result<String> {
        self.command(&format!("write -c {circuit} {name} {value}")).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn hex_round_trip() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut buf = vec![0u8; 128];
            let n = s.read(&mut buf).await.unwrap();
            let line = String::from_utf8_lossy(&buf[..n]).to_string();
            assert_eq!(line.trim(), "hex -s 31 08070400");
            s.write_all(b"0ab5424149303001237403\n\n").await.unwrap();
        });
        let mut c = Ebusd::connect(&addr.to_string()).await.unwrap();
        let req = crate::ident::request(0x31, 0x08).unwrap();
        let r = c.transact(&req).await.unwrap().unwrap();
        assert_eq!(crate::ident::parse(&r.data).unwrap().device, "BAI00");
    }
}
