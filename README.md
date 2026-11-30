# OpenHEMS

An open-source home energy management system written in Rust. It measures, plans and controls PV, batteries, heat pumps, wallboxes, cars and appliances against your tariff, the weather and the grid operator's rules — locally, as a single program.

- **Plans ahead.** Every five minutes an optimiser (mixed-integer linear program) works out what each device should do over the next 36 hours: when to charge the car and the battery, when to heat water, when to run the dishwasher, when to curtail PV — at the lowest cost, with your goals ("80 % by 07:00") and the comfort band kept.
- **Controls in real time.** Every second the controller follows the plan and corrects for reality: a passing cloud, the kettle, the fuse. Surplus goes to consumers by priority; fuses and the grid connection are never overloaded.
- **Explains itself.** Every decision is logged with its reason ("charging 01:00–04:30: cheapest hours before 07:00, avg 21.4 ct/kWh"), every write is read back, and a device that does not follow is reported.
- **Knows the grid rules.** §14a EnWG (controllable consumers) via EEBUS from the control box or a relay contact, with heartbeat, failsafe and a compliance log for the grid operator; feed-in caps and no export at negative prices.
- **Talks to your devices.** Modbus (TCP, RTU, UDP), SunSpec, EEBUS, OCPP 1.6J and 2.0.1, SEMP, KNXnet/IP, SG-Ready, GPIO relays and contacts, smart meter interfaces (SML, DSMR P1, D0), HTTP and MQTT devices, declarative device profiles.
- **Knows your prices.** Dynamic tariffs from the day-ahead market (aWATTar, Energy-Charts, ENTSO-E) or from your supplier (Nomos, Tibber, Octopus), time-of-use and fixed tariffs, time-variable grid fees, levies, VAT, base fees; costs per day and month with projection; invoices.
- **Forecasts and learns.** PV from weather (Open-Meteo, DWD) with a physical model that calibrates itself on your roof, or from Forecast.Solar and Solcast; household load from your history; the building's heat demand per degree below its balance point, learned from the heat pump; grid CO₂ intensity.
- **Tells you what it sees.** Diagnostics from the recorded data (short-cycling heat pump, PV below expectation, devices not following commands) with evidence and what to check; what the last 30 days would have cost without the battery, without PV, under other tariffs or with another battery size; notifications via ntfy or webhooks.
- **Keeps the lights on.** During a grid outage (reported by the inverter, a contact or a dead meter) the plan is suspended and the battery keeps a reserve for the house; flexible consumers only get surplus.
- **Runs anywhere.** One static binary for Linux (x86-64, ARM64, ARMv7) and macOS, ~10 MB, SQLite storage, web interface built in (no JavaScript), REST and WebSocket API, MQTT with Home Assistant discovery, Prometheus metrics.

## Quick start

```sh
# A complete example against the built-in simulated household:
openhems init                 # writes openhems.toml (simulation)
openhems run                  # web interface on http://localhost:8080
```

`openhems simulate --start 2026-06-21T04:00:00Z` runs the same household from a given start time. `examples/hemslab.toml` connects to [hemslab](https://github.com/frane/hemslab)'s simulated EEBUS heat pump and wallbox and its simulated hybrid inverter over Modbus TCP.

Build from source with `cargo build --release -p openhems`.

## Commands

| Command | |
|---|---|
| `openhems run` | Run. |
| `openhems dry-run` | Measure, plan and decide, but never write to a device. |
| `openhems check` | Validate the configuration; every problem with field and reason. |
| `openhems discover --subnet 192.168.1.0/24` | Find EEBUS, Shelly and other devices via mDNS and SunSpec/Modbus devices on the subnet. |
| `openhems probe <device>` | Read one configured device once and print what it reports. |
| `openhems user <name>` / `openhems token <name>` | Create a login or an API token for the configuration. |
| `openhems backup <file>` | Copy the database while running. |
| `openhems compliance` | Export the grid-operator compliance log as CSV. |
| `openhems report` | Commissioning report (Markdown): every device, what it reports and controls, the grid-operator signal path and its last record. |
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

`examples/simulation.toml` is a complete, commented configuration. The web interface edits the same file; every save is validated and versioned.

## Devices

Support is organised by protocol and device class; vendors plug in as drivers or as declarative profiles (`profiles/*.toml`).

| | Read | Control |
|---|---|---|
| **SunSpec** (inverters, meters, storage: models 1, 101–103, 111–113, 120, 123, 124, 201–204, 211–214) | ✓ | PV limit, battery charge/discharge limits |
| **Sigenergy** hybrid systems (Modbus TCP) | ✓ | remote EMS modes, battery setpoint and limits, PV limit |
| **EEBUS** (SHIP/SPINE): LPC towards the control box; LPC + MPC towards heat pumps, wallboxes and other devices | ✓ | consumption limits |
| **OCPP 1.6J / 2.0.1** central system | ✓ | charging current, phases (charging profiles) |
| **KEBA** P20/P30 (UDP), **go-e** (HTTP) | ✓ | current, phases, start/stop |
| **Shelly** Gen1 and Gen2+ (switches, plugs, Pro 3EM, EM) | ✓ | switch |
| **SG-Ready** via any two relays, Modbus relay boards or Modbus-emulated contacts | ✓ | four states with dwell times and block limits |
| **Fronius** Solar API, **OpenDTU** | ✓ | OpenDTU power limit |
| **Smart meters**: SML, DSMR P1, IEC 62056-21 D0 (serial or TCP bridge) | ✓ | |
| **SEMP** appliances and gateways | ✓ | on/off, start, recommended power |
| **KNX** group objects via KNXnet/IP tunnelling (DPT 1, 5, 9, 13, 14) | ✓ | as configured (switch, setpoints, SG-Ready) |
| **GPIO** of the host (Linux character device) | contacts, off-grid signal | relays (loads, SG-Ready) |
| **Modbus profiles**: Heidelberg Energy Control (and chargers built on it), LG Therma V, Eastron SDM630/SDM120, Victron GX, Huawei SUN2000, 8-channel relay boards | ✓ | as the profile defines |
| **Generic** Modbus, HTTP/JSON and MQTT profiles (e.g. Tasmota) | ✓ | as the profile defines |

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

Early, and complete in its structure: all layers run end to end against the simulated household and against hemslab (EEBUS, Modbus). Drivers for real hardware are written against the manufacturers' documentation and need testing on the devices; please report what works.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.
