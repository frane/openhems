<h1><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/openHEMS-reverse.svg"><img src="docs/assets/openHEMS-primary.svg" alt="openHEMS" width="288"></picture></h1>

**Your home energy, under your control.**

openHEMS plans your solar panels, home battery, heat pump and car 36 hours ahead against the electricity price and the weather, then switches them by that plan. You use more of your own power and buy the rest when it is cheap.

It runs at home on a Raspberry Pi or any small computer. Open source, no cloud account, no subscription.

[Live demo](https://demo.openhems.net) | [openhems.net](https://openhems.net) | **English** | [Deutsch](README.de.md)

![openHEMS](docs/screenshots/home.webp)

> **Status: early.** Devices are built from their manufacturers' documentation and still need testing on real hardware. [Tell us](https://github.com/frane/openhems/issues) what works. If something does not, [this is how to send us what we need](docs/bug-reports.md).

## What you get

- Where your power comes from and where it goes, live, with a slider to move through the day.
- The car charged by the time you leave, from the sun if possible, otherwise in the cheapest hours.
- Hot water and the battery timed to cheap or sunny hours.
- Costs and savings per day, week, month and year.
- Grid operator limits and feed-in caps handled on their own.
- Set up entirely in the app, in 13 languages.

![The app on a phone](docs/screenshots/phone.webp)

## Install

Download the program for your computer from the [latest release](https://github.com/frane/openhems/releases/latest) and start it:

```bash
chmod +x openhems && ./openhems run
```

Or with Docker:

```bash
docker run -d --network host -v openhems:/data ghcr.io/frane/openhems
```

Then open http://localhost:8080. The setup asks for your home, your devices and your electricity price, or starts a simulated house if you want to look around first. [Installation](docs/install.md) covers the Raspberry Pi, running as a service and building from source.

## Works with

The [device list](https://openhems.net/#devices) has more than 700 entries and a search: inverters and batteries (SMA, Fronius, Huawei, Sungrow, Sigenergy, Kostal and many more), wallboxes over OCPP, EEBUS or Modbus, heat pumps over EEBUS, eBUS, SG-Ready or Modbus, smart meters, Shelly, FRITZ!DECT, KNX, Home Assistant and cars through their makers' apps. Prices come from day-ahead markets across Europe or from suppliers such as Tibber, Octopus, aWATTar and Nomos.

## Documentation

[Getting started](docs/getting-started.md), [installation](docs/install.md), [devices](docs/devices.md), [vehicles](docs/vehicles.md) and [everything else](docs/README.md).

## License

[Apache License 2.0](LICENSE)
