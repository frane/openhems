//! eBUS, the two-wire bus of many heating systems (Vaillant, Saunier Duval, Bulex, AWB,
//! Wolf, Kromschröder and others).
//!
//! - [`symbol`]: CRC and byte stuffing.
//! - [`telegram`]: building and parsing master/slave telegrams.
//! - [`types`]: the standard data types (BCD, DATA1b, DATA1c, DATA2b, DATA2c, …).
//! - [`decoder`]: a passive decoder that turns the raw symbol stream into telegrams.
//! - [`enhanced`]: the enhanced adapter protocol (arbitration done by the adapter).
//! - [`ebusd`]: a client for a running ebusd daemon.
//! - [`ident`]: device identification (service 07 04).
//!
//! The crate has no dependency on any home energy software.

pub mod decoder;
#[cfg(feature = "tokio")]
pub mod ebusd;
pub mod enhanced;
pub mod ident;
pub mod message;
pub mod symbol;
pub mod telegram;
pub mod types;

#[cfg(feature = "tokio")]
pub mod client;

pub use telegram::{Address, Request, Response, Telegram};

/// Synchronisation symbol: marks the gap between telegrams.
pub const SYN: u8 = 0xAA;
/// Escape symbol for byte stuffing.
pub const ESC: u8 = 0xA9;
/// Positive acknowledge.
pub const ACK: u8 = 0x00;
/// Negative acknowledge.
pub const NAK: u8 = 0xFF;
/// Broadcast destination.
pub const BROADCAST: u8 = 0xFE;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("CRC mismatch: got {got:#04x}, expected {want:#04x}")]
    Crc { got: u8, want: u8 },
    #[error("telegram too short")]
    Short,
    #[error("invalid address {0:#04x}")]
    Address(u8),
    #[error("data too long: {0} bytes (16 at most)")]
    TooLong(usize),
    #[error("negative acknowledge")]
    Nak,
    #[error("arbitration lost")]
    Arbitration,
    #[error("no answer")]
    Timeout,
    #[error("adapter: {0}")]
    Adapter(String),
    #[error("value out of range for {0}")]
    Range(&'static str),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T> = core::result::Result<T, Error>;
