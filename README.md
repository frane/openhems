<h1><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/openHEMS-reverse.svg"><img src="docs/assets/openHEMS-primary.svg" alt="openHEMS" width="288"></picture></h1>

openHEMS runs the energy in your house: solar panels, home battery, heat pump, wallbox and car. It plans the next 36 hours against your electricity price and the weather, then switches your devices so you use as much of your own power as possible and buy the rest when it is cheap.

It runs on a small computer at home. A Raspberry Pi is enough. No cloud account, no subscription.

**English** | [Deutsch](README.de.md)

![openHEMS](docs/screenshots/home.webp)

> **Status: early.** Everything runs against the built-in simulated house. Real devices are supported from their manufacturers' documentation and still need testing on the hardware. Please [tell us](https://github.com/frane/openhems/issues) what works. If something does not, [this is how to send us what we need](docs/bug-reports.md).

## What you get

- Your house as it is right now: where the power comes from and where it goes, live.
- A slider to go back through the day, or forward to see what is planned.
- The car charged by the time you need it, from the sun if possible, otherwise in the cheapest hours.
- Hot water and the battery timed to cheap or sunny hours.
- Savings and costs per day, week, month and year.
- Grid operator limits and feed-in caps handled automatically.
- The app in English, German, Dutch, French, Italian, Spanish, Portuguese, Polish, Czech, Swedish, Norwegian, Danish and Finnish.

![Moving through the day, and the app on a phone](docs/screenshots/scrub-and-phone.webp)

## Get started

You need [Rust](https://rustup.rs). Then:

```bash
cargo install --git https://github.com/frane/openhems openhems
openhems run
```

Open **http://localhost:8080**. A short setup asks for your home, your devices and your electricity price. If you only want to look around first, start the simulated house with solar panels, battery, heat pump and an electric car, and switch to your own later.

Everything is set in the app under **Settings**, from finding devices on your network to the price source and MQTT. openHEMS keeps the settings in a file next to it, so you never need to edit it by hand.

The [getting started guide](docs/getting-started.md) walks you through it, and [installation](docs/install.md) covers running openHEMS as a service on a Raspberry Pi.

## Works with

Inverters and batteries over SunSpec and Modbus (SMA, Fronius, Huawei, Sungrow, Sigenergy, Kostal and many more), wallboxes over OCPP, EEBUS or Modbus, heat pumps over EEBUS, eBUS, SG-Ready or Modbus, smart meters, Shelly, FRITZ!DECT, KNX, Home Assistant and Tesla. Prices come from day-ahead markets across Europe or from suppliers such as Tibber, Octopus, aWATTar and Nomos.

## Documentation

Everything else is in the [documentation](docs/README.md).

## License

[Apache License 2.0](LICENSE)
