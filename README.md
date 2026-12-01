# OpenHEMS

An open-source home energy management system written in Rust. It measures, plans and controls PV, batteries, heat pumps, wallboxes, cars and appliances against your tariff, the weather and the grid operator's rules — locally, as a single program.

- **Plans ahead.** Every five minutes an optimiser (mixed-integer linear program) works out what each device should do over the next 36 hours: when to charge the car and the battery, when to heat water, when to run the dishwasher, when to curtail PV — at the lowest cost, with your goals ("80 % by 07:00") and the comfort band kept.
- **Controls in real time.** Every second the controller follows the plan and corrects for reality: a passing cloud, the kettle, the fuse. Surplus goes to consumers by priority; fuses and the grid connection are never overloaded.
- **Explains itself.** Every decision is logged with its reason ("charging 01:00–04:30: cheapest hours before 07:00, avg 21.4 ct/kWh"), every write is read back, and a device that does not follow is reported.
- **Knows the grid rules.** §14a EnWG (controllable consumers) and feed-in control via EEBUS (LPC and LPP) from the control box or a relay contact, with heartbeat, failsafe and a compliance log for the grid operator; feed-in caps in steps (e.g. 60/30/0 %), no export at negative prices, peak shaving with the battery.
- **Talks to your devices.** Modbus (TCP, RTU, UDP), SunSpec, EEBUS (LPC, LPP, OPEV, OSCEV, MPC, MGCP, EVCEM, EVSOC, OHPCF), OCPP 1.6J and 2.0.1, SEMP, KNXnet/IP, SG-Ready, GPIO relays and contacts, smart meter interfaces (SML, DSMR P1, D0, SMA Speedwire), HTTP and MQTT devices, Home Assistant entities, vehicle clouds; more than 85 declarative device profiles.
- **Charges cars properly.** Solar, min + solar, fast and boost modes; 1/3-phase switching with settle times; welcome charge; cheap-price and clean-grid charging; battery hold or drain for the car; vehicle minimum and limit SoC; circuit and fuse limits for groups of chargers; charging sessions with energy, own-PV share, cost and CO₂ per session (CSV export).
- **Knows your prices.** Dynamic tariffs from the day-ahead market (aWATTar, Energy-Charts, ENTSO-E, Nord Pool, Energi Data Service, Elering, ESIOS) or from your supplier (Nomos, Tibber, Octopus, smartENERGY, Amber, EKZ, Groupe E), any JSON price feed, time-of-use and fixed tariffs, time-variable grid fees, levies, VAT, base fees; costs per day and month with projection; invoices.
- **Forecasts and learns.** PV from weather (Open-Meteo, DWD) with a physical model that calibrates itself on your roof, or from Forecast.Solar and Solcast, anchored to what the roof produces right now and hedged with a configurable risk; household load from your history; the building's heat demand per degree below its balance point, learned from the heat pump; battery capacity and efficiency learned from operation; grid CO₂ intensity (Energy-Charts, Electricity Maps, Carbon Intensity API, Corrently).
- **Tells you what it sees.** Diagnostics from the recorded data (short-cycling heat pump, PV below expectation, devices not following commands, battery capacity or efficiency below rating, PV reported with the wrong sign) with evidence and what to check; what the last 30 days would have cost without the battery, without PV, under other tariffs or with another battery size; notifications via ntfy or webhooks.
- **Keeps the lights on.** During a grid outage (reported by the inverter, a contact or a dead meter) the plan is suspended and the battery keeps a reserve for the house; flexible consumers only get surplus.
- **Is pleasant to use.** A light, friendly app: today's power at a glance, where the energy flows right now, your car with its charge, target and planned charging, how self-sufficient today was and what it saved, when power is cheap, what happens next, one tap to change a device's mode. Statistics per day, week, month and year; the plan with its reasons; an activity feed in plain words. Simple by default, with an expert mode for raw readings, logs and the configuration file. Finds devices on the network by itself.
- **Keeps good records.** Logs, events, decisions and measurements with retention per kind, configurable in the app.
- **Runs anywhere.** One static binary for Linux (x86-64, ARM64, ARMv7) and macOS, SQLite storage, app built in (also buildable as a native desktop/mobile app), classic no-JavaScript interface, REST and WebSocket API with OpenAPI description, MQTT with Home Assistant discovery, Prometheus metrics.

## Quick start

```sh
# A complete example against the built-in simulated household:
openhems init                 # writes openhems.toml (simulation)
openhems run                  # app on http://localhost:8080
```

`openhems simulate --start 2026-06-21T04:00:00Z` runs the same household from a given start time. `examples/hemslab.toml` connects to [hemslab](https://github.com/frane/hemslab)'s simulated EEBUS heat pump and wallbox and its simulated hybrid inverter over Modbus TCP.

Build from source with `cargo build --release -p openhems`.

## Commands

| Command | |
|---|---|
| `openhems run` | Run. |
| `openhems dry-run` | Measure, plan and decide, but never write to a device. |
| `openhems check` | Validate the configuration; every problem with field and reason. |
| `openhems discover` | Find devices (mDNS, SMA Speedwire, Modbus scan of the local subnet with SunSpec and vendor detection) and print configuration for them; the app does the same under Settings. |
| `openhems probe <device>` | Read one configured device once and print what it reports. |
| `openhems user <name>` / `openhems token <name>` | Create a login or an API token for the configuration. |
| `openhems backup <file>` | Copy the database while running. |
| `openhems compliance` | Export the grid-operator compliance log as CSV. |
| `openhems report` | Commissioning report (Markdown): every device, what it reports and controls, the grid-operator signal path and its last record. |
| `openhems sessions --days 30 --out sessions.csv` | Charging sessions with energy, own-PV share, cost and CO₂. |
| `openhems compare --days 30 --tariff other=other.toml --battery 10:5` | What the recorded days cost, and would have cost without the battery, without PV and battery, under other tariffs and with other battery sizes. |

## Configuration

One file, `openhems.toml`; secrets (API keys, passwords) in `secrets.toml` and referenced as `"secret:name"`.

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
grid_controllable = true          # §14a controllable consumer
params = { type = "charger", min_current = 6.0, max_current = 16.0, phases = 3 }

[tariff]
vat = 0.19
energy = { type = "spot", markup = 0.0238 }
grid_fee = { default = 0.119, windows = [{ price = 0.03, from = "22:00", to = "06:00" }] }
levies = 0.0595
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
```

Notifications and comparisons:

```toml
[[notify]]
kind = "ntfy"
url = "https://ntfy.sh"
topic = "secret:ntfy_topic"
min_severity = "warning"

[analysis]
batteries = [{ capacity_kwh = 10.0, power_kw = 5.0 }]
tariffs = [{ name = "Fixed", tariff = { vat = 0.19, energy = { type = "fixed", price = 0.30 } } }]
```

Devices through Home Assistant, a Tesla, and the grid's CO₂ intensity:

```toml
[[device]]
id = "car"
driver = "http"
profile = "homeassistant-vehicle"
base_url = "http://homeassistant.local:8123"
secret = "secret:ha_token"
params = { soc = "sensor.id4_battery_level", plugged = "binary_sensor.id4_plug", tracker = "device_tracker.id4" }

[[device]]
id = "tesla"
driver = "tesla"
vin = "secret:tesla_vin"
client_id = "secret:tesla_client_id"
refresh_token = "secret:tesla_refresh_token"

[forecast]
co2 = { provider = "uk_carbon_intensity", postcode = "RG10" }
```

Logs and retention (days, 0 = forever):

```toml
[logging]
level = "info"                   # what is stored; the console follows RUST_LOG

[store.retention]
samples = 14
minute_rollups = 90
logs = 30
events = 365
```

`examples/simulation.toml` is a complete, commented configuration. The web interface edits the same file; every save is validated and versioned.

## Devices

Support is organised by protocol and device class; vendors plug in as drivers or as declarative profiles (`profiles/*.toml`).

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

Bundled profiles (`profiles/`):

| Class | Devices |
|---|---|
| Hybrid inverters and batteries | Sungrow SH, Deye/Sunsynk hybrid, Growatt hybrid, E3/DC, Alpha ESS SMILE, Fox ESS H3, Solis hybrid, GoodWe ET, SolaX hybrid, Sofar HYD, VARTA, SMA battery inverters, SolarEdge StorEdge, Huawei SUN2000, KOSTAL PLENTICORE / PIKO IQ, Victron GX, sonnenBatterie, SENEC, Tesla Powerwall |
| PV | APsystems EZ1, AhoyDTU (Hoymiles), Enphase IQ Gateway, KOSTAL PIKO |
| Meters | Eastron SDM630/SDM120, Carlo Gavazzi EM24/EM340, ABB B2x, Chint DTSU666, Janitza B23, Siemens PAC2200, Schneider iEM3000, Socomec COUNTIS, Finder 7M, B+G DS100, ORNO, Eltako DSZ15DM, Inepro PRO380, HomeWizard P1 and kWh, powerfox (cloud and local), Volkszähler, YouLess, SMARTFOX |
| Wallboxes | Alfen Eve, Bender CC612/613 (Mennekes, Webasto Live and others), Mennekes Amtron 4You/4Business and Compact, Webasto Next/Unite, Vestel EVC04 (and OEM versions), Schneider EVlink Pro AC and Charge Pro, KEBA P30/P40 (Modbus), Phoenix Contact EV-ETH and CHARX, Wallbe, Heidelberg Energy Control (Amperfied), Peblar, ABB Terra AC, Etrel INCH, Siemens VersiCharge, Sungrow AC charger, SolaX EVC, EM2GO, cFos Power Brain, Tinkerforge WARP, OpenEVSE, SmartEVSE |
| Heating | my-PV AC ELWA 2, AC ELWA-E, AC THOR; ASKOHEAT+; iDM; Lambda; NIBE S-series; Stiebel Eltron (ISG); LG Therma V |
| Other | Tasmota (HTTP and MQTT), TeslaMate (MQTT), 8-channel Modbus relay boards |

Profiles describe registers or JSON paths, scaling, signs and units, status texts, firmware-dependent registers, block reads, write functions, enable registers, keepalives and setpoint refresh, login sessions and documented quirks; a profile in your own directory overrides a bundled one.

Every write is verified by reading back; device watchdogs and failsafe values are used where the device has them; on shutdown every device is handed back to its own control.

## How it works

```
devices ⇄ drivers ⇄ live state ─▶ controller (1 s) ─▶ arbitration ─▶ write policy ─▶ devices
                         │              ▲
     prices, weather ─▶ planner (5 min, 36 h, MILP) ─▶ plan + explanation
                         │
                    SQLite: samples, rollups, prices, plans, decisions, events, compliance
```

Details: [requirements](docs/requirements.md), [architecture](docs/architecture.md).

## Status

Early, and complete in its structure: all layers run end to end against the simulated household and against hemslab (EEBUS LPC/LPP/OPEV, Modbus). Drivers and profiles for real hardware are written against the manufacturers' documentation and need testing on the devices; please report what works.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.
