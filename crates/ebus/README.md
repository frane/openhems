# ebus

eBUS for Rust: the two-wire bus of many heating systems (Vaillant, Saunier Duval, Bulex,
Wolf and others).

- Telegrams with CRC and byte stuffing, master/slave, master/master and broadcast
- The standard data types (BCD, DATA1b, DATA1c, DATA2b, DATA2c, WORD, SINT, …)
- A passive decoder for the raw bus stream
- Enhanced adapters (arbitration in the adapter) over TCP or serial
- A client for an existing ebusd daemon
- Device identification (service 07 04) and message definitions as data

```rust
let mut bus = ebus::client::tcp("192.168.1.40:9999").await?;
let id = bus.transact(&ebus::ident::request(0x31, 0x08)?).await?;
```

The crate ships no manufacturer message definitions. Applications load them as data.

License: Apache-2.0
