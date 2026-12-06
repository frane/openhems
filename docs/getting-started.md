# Getting started

This takes about ten minutes. Everything happens in the app.

## 1. Install and start

You need [Rust](https://rustup.rs). Then:

```bash
cargo install --git https://github.com/frane/openhems openhems
mkdir openhems && cd openhems
openhems run
```

The first build takes a few minutes. [Installation](install.md) has other ways, including a Raspberry Pi.

On its first start openHEMS writes a settings file, `openhems.toml`, into the current folder and keeps its data in a database next to it. Open **http://localhost:8080**.

## 2. The setup

The app opens with a short setup in four steps.

**Your home.** Name, location, time zone, currency and the grid connection: single- or three-phase and the main fuse per phase. The location drives the solar forecast. Any map app shows the coordinates. The main fuse is the limit for everything together.

**Devices.** openHEMS searches your network for inverters, batteries, wallboxes, heat pumps and meters. Tap **Add** next to each one and choose what it is used as. You can skip this and add devices later.

**Electricity price.** A fixed price, a dynamic tariff with the market price of your bidding zone plus your supplier's markup and VAT, or a supplier that publishes the final price. Feed-in remuneration goes here too.

**Done.** openHEMS restarts once to apply everything and starts planning.

### Just looking?

On the first step you can start the **simulated house** instead: a 10 kWp roof, a 10 kWh battery, a heat pump with a hot-water tank, a wallbox with a car and a pool pump. Drag the slider under the house to see earlier today or what the plan does later. Switch the car between *Smart*, *Solar only* and *Fast* and watch the plan change.

The devices of the simulated house are real products (a Fronius inverter, a go-e wallbox, a Stiebel Eltron heat pump, a Shelly plug and a Renault) set to `simulate` in the configuration: they run in the simulated house and connect to nothing. A device added from the catalog with `simulate = true` joins the simulated house the same way.

## 3. Settings

Everything from the setup can be changed under **Settings**:

- **Find devices** and **Your devices**: add, rename, assign or remove devices.
- **Home**, **Electricity price**, **Grid operator**: the same fields as in the setup, plus the feed-in cap and the power that stays allowed while your grid operator's control signal is active.
- **Network**: the address and port of the app, OCPP for charge points, EEBUS.
- **MQTT and Home Assistant**: broker, login and discovery, so every device shows up in Home Assistant by itself.
- **Data and logs**: how long openHEMS keeps what.
- **Language**: the language of the app on this device.

Changes to the network or MQTT restart openHEMS. The app reloads by itself when it is back.

## 4. Try it without risk

Start openHEMS with `openhems dry-run` instead of `openhems run`. It measures, plans and decides as usual, but never writes to a device. Leave it running for a day and look at **Activity** in the app to see what it would have done and why.

Before openHEMS controls a device, `openhems probe <device>` reads it once and prints what it reports. Use it to check that the values and their signs are right.

## 5. Keep it running

When everything works, run openHEMS [as a service](install.md#run-as-a-service) so it starts with the computer.
