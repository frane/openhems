//! The enhanced adapter protocol: the adapter does the timing-critical arbitration and
//! the host exchanges two-byte frames with it.
//!
//! A frame is `11cccc dd` `10dddddd`: a four-bit command and an eight-bit data byte. Bytes
//! the adapter received from the bus may also arrive unframed when below `0x80`.

/// Host → adapter commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Reset the adapter; data: feature bits (0 = none).
    Init(u8),
    /// Send one byte to the bus.
    Send(u8),
    /// Start arbitration with this master address (`SYN` cancels).
    Start(u8),
    /// Request adapter information; data: info id.
    Info(u8),
}

/// Adapter → host messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Message {
    Resetted(u8),
    /// A byte seen on the bus (including our own echo).
    Received(u8),
    /// Arbitration won; the address byte is already on the bus.
    Started(u8),
    Info(u8),
    /// Arbitration lost to the given master.
    Failed(u8),
    /// Bus error (framing, collision).
    ErrorEbus(u8),
    /// Host protocol error.
    ErrorHost(u8),
}

fn frame(cmd: u8, data: u8) -> [u8; 2] {
    [0xC0 | (cmd << 2) | (data >> 6), 0x80 | (data & 0x3F)]
}

impl Command {
    pub fn encode(self) -> [u8; 2] {
        match self {
            Self::Init(d) => frame(0x0, d),
            Self::Send(d) => frame(0x1, d),
            Self::Start(d) => frame(0x2, d),
            Self::Info(d) => frame(0x3, d),
        }
    }
}

/// Splits the adapter byte stream into messages.
#[derive(Debug, Default)]
pub struct Parser {
    first: Option<u8>,
}

impl Parser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one byte; returns a message when complete.
    pub fn push(&mut self, b: u8) -> Option<Message> {
        if let Some(f) = self.first.take() {
            if b & 0xC0 != 0x80 {
                // Broken frame: start over with this byte.
                return self.push(b);
            }
            let cmd = (f >> 2) & 0x0F;
            let data = ((f & 0x03) << 6) | (b & 0x3F);
            return Some(match cmd {
                0x0 => Message::Resetted(data),
                0x1 => Message::Received(data),
                0x2 => Message::Started(data),
                0x3 => Message::Info(data),
                0xA => Message::Failed(data),
                0xB => Message::ErrorEbus(data),
                0xC => Message::ErrorHost(data),
                _ => Message::ErrorHost(data),
            });
        }
        match b {
            b if b & 0x80 == 0 => Some(Message::Received(b)),
            b if b & 0xC0 == 0xC0 => {
                self.first = Some(b);
                None
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        for (c, m) in [
            (Command::Send(0xAA), Message::Received(0xAA)),
            (Command::Start(0x10), Message::Started(0x10)),
            (Command::Init(0x01), Message::Resetted(0x01)),
            (Command::Info(0xFF), Message::Info(0xFF)),
        ] {
            let [a, b] = c.encode();
            let mut p = Parser::new();
            assert_eq!(p.push(a), None);
            assert_eq!(p.push(b), Some(m));
        }
    }

    #[test]
    fn short_bytes_and_failures() {
        let mut p = Parser::new();
        assert_eq!(p.push(0x15), Some(Message::Received(0x15)));
        let [a, b] = frame(0xA, 0x03);
        assert_eq!(p.push(a), None);
        assert_eq!(p.push(b), Some(Message::Failed(0x03)));
    }
}
