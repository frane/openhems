# OpenHEMS

**Your house runs on its own sun.** OpenHEMS is an open-source home energy manager. It watches your solar roof, battery, heat pump, wallbox and car, plans the next 36 hours against your tariff and the weather, and controls every device second by second. It runs locally as one small Rust program, with no cloud and no subscription.

![OpenHEMS: the house as a live scene, today, this week and this month](docs/screenshots/home.webp)

The app shows your house as it is right now: power runs along the cables in the colour of its source, the sky follows the sun over your roof, and the windows light up at night. Below it you see how much of today, this week and this month came from your own energy, and what that saved.

## Move through your day

Drag the time slider under the house to replay any quarter hour of today, as it was measured, or to look ahead at what the plan will do. Here it is 15:30: the car is expected to charge from the sun at 6.6 kW and reach 61 %, while nothing is drawn from the grid.

![Scrubbing through the day, and the app on a phone](docs/screenshots/scrub-and-phone.webp)

## What it does

- **Plans ahead.** Every five minutes an optimiser (a mixed-integer linear program) decides what each device does over the next 36 hours. It chooses when to charge the car and the battery, heat water, run the dishwasher or curtail PV, at the lowest cost and within your goals ("80 % by 07:00") and comfort limits.
- **Controls in real time.** Every second it follows the plan and corrects for reality: a passing cloud, the kettle, the fuse. Fuses and the grid connection are never overloaded.
- **Explains itself.** Every decision comes with its reason, for example "charging 01:00–04:30: cheapest hours before 07:00, 21.4 ct/kWh". Every write is read back, and a device that doesn't follow is reported.
- **Charges cars properly.** Solar only, smart and fast modes, a target and deadline, 1/3-phase switching and circuit limits for several chargers. Every session is recorded with its energy, own-solar share, cost and CO₂.
- **Knows your prices.** It reads day-ahead markets across Europe and supplier tariffs (aWATTar, Tibber, Octopus, Nomos, Amber, EKZ and more) or any JSON price feed. Grid fees, levies and VAT are included, and costs are tracked per day and month with a projection.
- **Forecasts and learns.** A physical PV model calibrates itself on your roof. It also learns your household load, your building's heat demand and your battery's real capacity and efficiency.
- **Follows the grid operator.** It handles controllable-consumer and feed-in limits via EEBUS (LPC/LPP) or a relay contact, with failsafe and a compliance log. Examples are §14a EnWG in Germany and stepped feed-in caps.
- **Keeps the lights on.** In a grid outage the plan pauses, the battery keeps a reserve for the house, and flexible loads only get surplus.
- **Simple, with an expert mode.** One tap changes a device's mode. Expert mode shows raw readings, logs with configurable retention, and the configuration editor. Devices on your network are found automatically.

## Quick start

```sh
cargo build --release -p openhems
./target/release/openhems init      # writes openhems.toml for a simulated household
./target/release/openhems run       # open http://localhost:8080
```

The simulated household has a 10 kWp roof, a 10 kWh battery, a heat pump with a hot-water tank, a wallbox with a car and a pool pump. `openhems simulate --start 2026-06-21T04:00:00Z` runs it from a chosen time. For your own house, run `openhems discover` and it prints the configuration for what it finds on your network.

## Talks to your devices

Support is organised by protocol and device class. More than 85 bundled profiles cover specific vendors, and you can add your own as a declarative file.

- **Protocols:** Modbus (TCP, RTU, UDP), SunSpec, EEBUS (LPC, LPP, OPEV, OSCEV, MPC, MGCP, EVCEM, EVSOC, OHPCF), OCPP 1.6J and 2.0.1, SEMP, KNXnet/IP, SG-Ready, GPIO.
- **Meters:** SML, DSMR P1, D0 and SMA Speedwire.
- **Integrations:** HTTP and MQTT devices, Home Assistant entities, and vehicle clouds.

<details>
<summary><b>Devices and profiles</b></summary>

| | Read | Control |
|---|---|---|
| **SunSpec** (inverters, meters, storage: models 1, 101–103, 111–113, 120, 123, 124, 201–204, 211–214) | ✓ | PV limit, battery charge/discharge limits |
| **Sigenergy** hybrid systems (Modbus TCP) | ✓ | remote EMS modes, battery setpoint and limits, PV limit |
| **EEBUS** (SHIP/SPINE): LPC and LPP towards the control box; LPC, MPC and MGCP towards heat pumps and other devices; OPEV, OSCEV, EVCEM and EVSOC towards wallboxes; OHPCF towards heat pump compressors | ✓ | consumption and production limits, charging current, compressor start |
| **OCPP 1.6J / 2.0.1** central system | ✓ | charging current, phases (charging profiles) |
| **KEBA** P20/P30 (UDP), **go-e** (HTTP) | ✓ | current, phases, start/stop |
| **Shelly** Gen1 and Gen2+ (switches, plugs, Pro 3EM, EM) | ✓ | switch |
| **SG-Ready** via any two relays, Modbus relay boards or Modbus-emulated contacts | ✓ | four states with dwell times and block limits |
| **Fronius** Solar API, **OpenDTU** | ✓ | OpenDTU power limit |
| **Smart meters**: SML, DSMR P1, IEC 62056-21 D0 (serial or TCP bridge), SMA Energy Meter / Sunny Home Manager (Speedwire multicast) | ✓ | |
| **SEMP** appliances and gateways | ✓ | on/off, start, recommended power |
| **KNX** group objects via KNXnet/IP tunnelling (DPT 1, 5, 9, 13, 14) | ✓ | as configured (switch, setpoints, SG-Ready) |
| **GPIO** of the host (Linux character device) | contacts, off-grid signal | relays (loads, SG-Ready) |
| **Tesla** vehicles (Fleet API) | SoC, range, plugged in, at home, climate | charge limit, start/stop, current (with a signing proxy) |
| **Home Assistant** entities (vehicles of any brand, meters, switches) | ✓ | switch |
| **Generic** Modbus, HTTP/JSON and MQTT profiles | ✓ | as the profile defines |

| Class | Bundled profiles |
|---|---|
| Hybrid inverters and batteries | Sungrow SH, Deye/Sunsynk hybrid, Growatt hybrid, E3/DC, Alpha ESS SMILE, Fox ESS H3, Solis hybrid, GoodWe ET, SolaX hybrid, Sofar HYD, VARTA, SMA battery inverters, SolarEdge StorEdge, Huawei SUN2000, KOSTAL PLENTICORE / PIKO IQ, Victron GX, sonnenBatterie, SENEC, Tesla Powerwall |
| PV | APsystems EZ1, AhoyDTU (Hoymiles), Enphase IQ Gateway, KOSTAL PIKO |
| Meters | Eastron SDM630/SDM120, Carlo Gavazzi EM24/EM340, ABB B2x, Chint DTSU666, Janitza B23, Siemens PAC2200, Schneider iEM3000, Socomec COUNTIS, Finder 7M, B+G DS100, ORNO, Eltako DSZ15DM, Inepro PRO380, HomeWizard P1 and kWh, powerfox (cloud and local), Volkszähler, YouLess, SMARTFOX |
| Wallboxes | Alfen Eve, Bender CC612/613 (Mennekes, Webasto Live and others), Mennekes Amtron 4You/4Business and Compact, Webasto Next/Unite, Vestel EVC04 (and OEM versions), Schneider EVlink Pro AC and Charge Pro, KEBA P30/P40 (Modbus), Phoenix Contact EV-ETH and CHARX, Wallbe, Heidelberg Energy Control (Amperfied), Peblar, ABB Terra AC, Etrel INCH, Siemens VersiCharge, Sungrow AC charger, SolaX EVC, EM2GO, cFos Power Brain, Tinkerforge WARP, OpenEVSE, SmartEVSE |
| Heating | my-PV AC ELWA 2, AC ELWA-E, AC THOR; ASKOHEAT+; iDM; Lambda; NIBE S-series; Stiebel Eltron (ISG); LG Therma V |
| Other | Tasmota (HTTP and MQTT), TeslaMate (MQTT), 8-channel Modbus relay boards |

Profiles describe registers or JSON paths, scaling, signs and units, status texts, firmware-dependent registers, block reads, write functions, keepalives, login sessions and documented quirks. A profile in your own directory overrides a bundled one. Every write is verified by reading it back, and on shutdown every device is handed back to its own control.

</details>

## Configuration

One file, `openhems.toml`; secrets live in `secrets.toml` and are referenced as `"secret:name"`. The app edits the same file and keeps your comments.

<details>
<summary><b>Example</b></summary>

```toml
[site]
name = "Home"
timezone = "Europe/Berlin"
location = { latitude = 52.52, longitude = 13.40 }
[site.grid]
fuse = 35.0                      # A per phase

[[device]]                        # how to reach a device
id = "inverter"
driver = "sunspec"
transport = "tcp"
host = "192.168.1.50"

[[device]]
id = "wallbox"
driver = "ocpp"
charge_point = "CP-GARAGE"        # connects to ws://<openhems>:8887/ocpp/CP-GARAGE

[[asset]]                         # what the device is, in the house
id = "pv"
name = "Roof"
kind = "pv"
device = "inverter"
key = "inverter"
params = { type = "pv", arrays = [{ name = "South", peak_power = 9800.0, tilt = 35.0, azimuth = 180.0 }] }

[[asset]]
id = "charger"
name = "Garage"
kind = "wallbox"
device = "wallbox"
key = "charger"
grid_controllable = true          # controllable consumer for the grid operator
params = { type = "charger", min_current = 6.0, max_current = 16.0, phases = 3 }

[tariff]
vat = 0.19
energy = { type = "spot", markup = 0.0238 }
grid_fee = { default = 0.119, windows = [{ price = 0.03, from = "22:00", to = "06:00" }] }
fees = [{ name = "Base fee", amount = 12.0, per = "month" }]
export = { type = "fixed", price = 0.0794, zero_when_spot_negative = true }

[[prices]]
provider = "energy_charts"
zone = "DE-LU"

[forecast]
weather = [{ provider = "open_meteo" }]

[[goal]]
id = "car"
asset = "charger"
target = { kind = "soc", soc = 0.8 }
weekdays = [1, 2, 3, 4, 5]
at = "07:00"

[logging]
level = "info"

[store.retention]                 # days, 0 = forever
samples = 14
logs = 30
events = 365
```

`examples/simulation.toml` is a complete, commented configuration.

</details>

<details>
<summary><b>Commands</b></summary>

| Command | |
|---|---|
| `openhems run` | Run. |
| `openhems dry-run` | Measure, plan and decide, but never write to a device. |
| `openhems check` | Validate the configuration; every problem with field and reason. |
| `openhems discover` | Find devices (mDNS, SMA Speedwire, Modbus scan with SunSpec and vendor detection) and print configuration for them. |
| `openhems probe <device>` | Read one configured device once and print what it reports. |
| `openhems user <name>` / `openhems token <name>` | Create a login or an API token. |
| `openhems backup <file>` | Copy the database while running. |
| `openhems compliance` | Export the grid-operator compliance log as CSV. |
| `openhems report` | Commissioning report: every device, what it reports and controls, the grid-operator signal path. |
| `openhems sessions --days 30 --out sessions.csv` | Charging sessions with energy, own-PV share, cost and CO₂. |
| `openhems compare --days 30 --tariff other=other.toml --battery 10:5` | What the recorded days cost, and would have cost without the battery, without PV, under other tariffs and with other battery sizes. |

</details>

## How it works

```
devices ⇄ drivers ⇄ live state ─▶ controller (1 s) ─▶ arbitration ─▶ write policy ─▶ devices
                         │              ▲
     prices, weather ─▶ planner (5 min, 36 h, MILP) ─▶ plan + explanation
                         │
                    SQLite: samples, rollups, prices, plans, decisions, events, logs
```

It is one static binary for Linux (x86-64, ARM64, ARMv7) and macOS, with SQLite storage.

- **The app:** written in Rust with Dioxus and served live over one WebSocket, so the same components can also be built as a native desktop or mobile app. A classic no-JavaScript interface sits at `/classic`.
- **The API:** REST and WebSocket, described in OpenAPI at `/api/openapi.json`.
- **Integrations:** MQTT with Home Assistant discovery, and Prometheus metrics.
- **More detail:** [requirements](docs/requirements.md) and [architecture](docs/architecture.md).

## Status

The structure is complete, but the project is early. All layers run end to end against the simulated household and against [hemslab](https://github.com/frane/hemslab) (EEBUS LPC/LPP/OPEV, Modbus). Drivers and profiles for real hardware are written from the manufacturers' documentation and still need testing on the devices, so please report what works.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.
