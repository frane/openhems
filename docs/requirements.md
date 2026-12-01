# openHEMS — Requirements

openHEMS is a home energy management system: it measures, plans and controls every
energy device of a home — PV, battery, heat pump, wallbox and car, appliances, smart
plugs and meters — against the electricity tariff, the weather and the rules of the
grid operator. It runs locally as a single program, written entirely in Rust.

This document states what openHEMS must do and why. [architecture.md](architecture.md)
describes how.

## 1. Goals

1. **One system for the whole home.** Every device is an equal citizen. No device type
   (the car, the battery, the heat pump) shapes the model of all the others.
2. **Plan, then act, and show both.** openHEMS plans ahead (prices, weather, needs),
   executes the plan in real time against what actually happens, and explains every
   decision in plain words.
3. **Local first, cloud where it helps.** Measuring, planning and control run in the
   home. Cloud APIs are used where they are the best or only way to reach a device or
   a data source (vendor clouds, vehicles, tariffs, weather); losing them degrades plans
   gracefully and never breaks local control.
4. **Safe by construction.** Devices are never left in a forced state. Grid operator
   limits, fuses and device limits always win.
5. **Correct money.** Costs and savings match the invoice, including fixed fees, grid
   fee windows and feed-in rules.
6. **Easy to run, easy to extend.** One binary, small footprint, a setup wizard with
   discovery, and a driver interface that makes a new device a small, testable task.

## 2. Lessons that shape the requirements

Each lesson comes from how home energy management has gone wrong in practice. Each one
turns into requirements below (referenced as L1 … L24).

| # | What went wrong | What openHEMS does instead |
|---|---|---|
| L1 | Systems modelled around one device type (usually the charge point); a heat pump or a boiler becomes a fake charge point. | A generic asset model with capabilities (§4.2). |
| L2 | Either purely reactive threshold rules (no foresight), or optimisers that compute a plan but leave applying it to the user. | Planner and real-time controller as two layers of one system (§4.5, §4.6). |
| L3 | Opaque "intelligence": users cannot see what the system decided or why; the app reports a device as fine while it is in fault. | Every command carries a reason; plan, decisions and device health are visible (§4.10). |
| L4 | Two masters on one device or bus (the vendor's controller and the home system) overwrite each other; the HEMS fights the device's own logic. | Single writer per control point, detection of foreign writes, standard interfaces first (§4.7). |
| L5 | Setpoints written every second to registers stored in flash, wearing out the device. | Write only on change, deadband, minimum interval per register, write budget (§4.7). |
| L6 | After a crash or restart, devices stay forced (battery force-charging, car stopped, heat pump blocked). | Watchdog and failsafe values on the device, timed commands, clean release on shutdown (§4.7). |
| L7 | Interoperability bugs between vendors (a firmware ignores a limit with a duration, accepts a write but does not apply it); vendors blame each other. | Read-back verification of every write, per-device quirks, capture and replay of protocol traffic (§4.3, §4.13). |
| L8 | Core functions depend on a vendor cloud or a subscription; offline means no control. | Local paths first; cloud paths where appropriate, never as a single point of failure for control (§4.3, §4.14, §5). |
| L9 | Features gated behind license tokens or paid tiers. | No gating. All features for everyone. |
| L10 | Either hundreds of lines of hand-written configuration, or a closed UI with no export. | Discovery and a setup wizard that write a readable, versioned TOML file (§4.12). |
| L11 | Heavy runtimes (JVM, Python environments, mandatory containers) on small home hardware. | One static binary, low memory, optional container (§5). |
| L12 | Unit and sign mistakes (kW vs MW, W vs kW, battery power sign), daylight-saving days with 23/25 hours, hourly assumptions after markets moved to 15-minute intervals. | Typed units, one sign convention, interval-based time in UTC (§4.1). |
| L13 | Data arrives late or changes: meter data a day late, preliminary values later corrected, tomorrow's prices only in the afternoon, missing or null values. | Every value carries time, source and quality; late corrections replace earlier ones (§4.1). |
| L14 | Calculated costs never match the invoice because fixed fees, grid fee time windows, VAT or feed-in rules are missing. | A full tariff model and reconciliation against invoices (§4.8). |
| L15 | Battery arbitrage that ignores round-trip losses, wear, the buy/sell spread and rules for exporting grid-charged energy. | Economics with efficiency, cycle cost and regulatory flags (§4.5). |
| L16 | Heat pumps pushed to higher flow temperatures to "store" cheap energy, lowering efficiency; compressor short-cycling; slow floor heating treated like a switch. | A thermal model with efficiency over temperature, minimum run and pause times and comfort bands (§4.4.3). |
| L17 | Charging with current below the minimum, frequent phase switching wearing contactors, unknown vehicle state of charge. | Charging rules with hysteresis, switch limits and plans by target and deadline (§4.4.4). |
| L18 | Grid-operator control (§14a EnWG) exists on paper only: registrations without a working signal path, no record of what was limited. | Signal paths via EEBUS or relay input, guaranteed minimum power, compliance log (§4.9). |
| L19 | PV feeding in at negative prices without remuneration; static feed-in caps ignored. | Feed-in limits and negative-price handling (§4.9). |
| L20 | Device clocks drift (a heat pump controller running an hour off) and schedules on the device fire at the wrong time. | openHEMS is the time authority; device schedules are not relied on (§4.7). |
| L21 | Industrial protocols without authentication exposed on the home network; web UIs without login. | Authentication, TLS, per-device read-only mode, trust management (§5). |
| L22 | Open projects that stall: monolithic code, no simulator, no tests, contributions too hard. | Small core, driver SDK, simulators for every driver, tests at every layer (§4.13, §5). |
| L23 | Dated or developer-only user interfaces. | A modern, fast, mobile-first UI for owners, with an expert view for installers (§4.11). |
| L24 | Smart meter data, the device meters and the home's own meters disagree and nobody knows which to trust. | Explicit meter hierarchy and continuous plausibility checks between sources (§4.1). |

## 3. Users

- **Owner**: sees what happens, sets goals (car ready by 7:00 at 80 %, warm water by
  18:00, room temperatures), sees costs and savings.
- **Installer**: sets up devices, verifies wiring and protocols, documents grid
  operator compliance.
- **Developer**: adds drivers, tariffs, forecasts; integrates openHEMS with other
  systems.
- **Grid operator** (indirectly): sends limits through the control box.
- **Supplier** (indirectly): provides prices and invoices.

## 4. Functional requirements

### 4.1 Measurement and data

- R-1.1 Typed physical quantities: power (W), energy (Wh), current (A), voltage (V),
  temperature (°C), state of charge (fraction), price (currency per kWh), money. Conversions
  only at the edges (drivers, UI). (L12)
- R-1.2 One sign convention everywhere: positive = power flowing **into** the thing
  measured (grid import, battery charging, consumption); negative = out of it (export,
  discharge, production). Drivers convert. (L12)
- R-1.3 All timestamps in UTC; calendars (days, months, tariff windows) computed in the
  site's time zone, correct on 23- and 25-hour days. (L12)
- R-1.4 Time series are intervals `[start, end)` with arbitrary resolution (15 min is the
  default planning step; 1 h and 1 min supported). (L12)
- R-1.5 Every value carries timestamp, source, and quality (`measured`, `estimated`,
  `preliminary`, `final`, `forecast`, `substituted`). Corrections replace earlier values
  and recompute everything derived. (L13)
- R-1.6 Meter hierarchy per site: utility meter (billing), grid-point meter (real time),
  device meters. Continuous plausibility checks between them; deviations shown with the
  amount and the likely cause. (L24)
- R-1.7 Energy balance computed every cycle: PV, battery, grid, each consumer, and the
  unmeasured rest of the house.
- R-1.8 Real-time update interval ≤ 2 s for grid point, PV and battery when the device
  allows it; slower devices at their own pace.

### 4.2 Asset model

- R-2.1 An asset is any device or group of devices with **capabilities**, for example:
  measure power, measure energy, state of charge, temperature, set power, limit power,
  limit current, switch, SG-Ready state, temperature setpoint, operating mode. (L1)
- R-2.2 Asset kinds: grid connection, PV generator, inverter, battery, wallbox
  (charge point), vehicle, heat pump (space heating, hot water, cooling), heating rod,
  generic deferrable load (washing machine, dishwasher, dryer, pool pump), switchable
  load, meter, sensor. A kind is a set of defaults, not a code path.
- R-2.3 Topology: assets can sit behind others (PV and battery behind a hybrid inverter,
  a car on a wallbox, circuits with their own fuse).
- R-2.4 Each asset has an owner-facing name, an area, an icon, and a priority.
- R-2.5 Vehicles are assets that move: they attach to a wallbox when plugged in,
  identified automatically where the wallbox or car reports it, or by choice.

### 4.3 Devices and protocols

- R-3.1 Device support is organised by **device class** and **protocol**, never around a
  particular installation:
  - **Protocol drivers** that work with any compliant device: SunSpec (inverters,
    meters, batteries), EEBUS (wallboxes, heat pumps, inverters, control boxes), OCPP
    (wallboxes), SG-Ready (heat pumps), Matter and SEMP (appliances), meter protocols
    (SML, DLMS, DSMR, M-Bus, D0), generic Modbus, HTTP/JSON and MQTT.
  - **Vendor drivers** where a vendor's own interface is the better or only way: a
    library covering the major manufacturers of each class (hybrid inverters and
    batteries, PV inverters and microinverter gateways, wallboxes, heat pumps, energy
    meters, smart plugs and relays, vehicles). Simple ones are declarative profiles;
    complex ones (remote battery control modes, watchdogs, quirks) are Rust drivers.
  - **Device class contracts**: every driver maps to the class contract (what a battery,
    a wallbox, a heat pump must expose and accept), so the core and the planner never
    see a vendor.
- R-3.1c **Relays and digital I/O** are first-class actuators and inputs: smart relays
  and plugs, Modbus relay and I/O modules, KNX actuators, the host's GPIO, ESPHome and
  similar firmware. Uses: switching loads and heating rods, SG-Ready (two contacts, four
  states), heat pump utility blocking, reading control box and ripple-control contacts,
  pulse (S0) meters. Relays have switching-cycle limits and minimum on/off times like
  any other control (R-7.3).
- R-3.1a Every relevant protocol of the home energy domain (full list in §4.15), local
  over Ethernet, Wi-Fi, serial and radio gateways, and vendor cloud APIs.
- R-3.1b Cloud drivers where they are the best or only path: vendor clouds of heat pumps,
  wallboxes and inverters, and vehicle APIs for state of charge, charge limit and
  location (home or away). Credentials or API keys entered by the user; tokens refreshed
  automatically; rate limits respected; the asset shows whether a value came over the
  local or the cloud path. (L8)
- R-3.2 Discovery: mDNS/DNS-SD (EEBUS, IoT devices), Modbus TCP scan of the local
  subnet for SunSpec and known register signatures, OCPP connection, MQTT topics.
- R-3.3 Every write is read back and verified; a write the device ignores is reported
  as such, with the device's answer. (L7)
- R-3.4 Per-device quirks are data, not scattered `if`s: known firmware deviations live
  with the driver and are documented. (L7)
- R-3.5 Capture: any driver can record its protocol traffic to a file; the simulator can
  replay it. (L7, L22)
- R-3.6 Read-only mode per device: openHEMS measures but never writes. (L4, L21)

### 4.4 Control behaviour per asset kind

#### 4.4.1 Battery
- R-4.1 Modes: automatic (follow the plan), self-consumption, hold (no discharge),
  charge to target, discharge to target, off.
- R-4.2 Protect against discharging the battery into the car or heat pump when the plan
  says the energy is worth more later.
- R-4.3 Grid charging only when the plan's economics say so, including round-trip
  efficiency, cycle cost and the buy/sell spread. (L15)
- R-4.4 Respect the inverter's own limits, reserve SoC for backup, and regulatory flags
  (whether grid-charged energy may be exported). (L15)

#### 4.4.2 PV
- R-4.5 Curtail feed-in to the site's export limit and at negative prices without
  remuneration; prefer absorbing the energy (battery, car, heat pump, heating rod) over
  curtailing. (L19)

#### 4.4.3 Heat pump and heating rod
- R-4.6 Control paths, best first: EEBUS, documented setpoints over Modbus, SG-Ready
  states via two relays, on/off. Each path has its own semantics; openHEMS never pretends
  an SG-Ready "recommendation" is a power setpoint. (L4, L16)
- R-4.6a **SG-Ready** as a full protocol, not a switch: two contacts, four states with
  their defined meanings — 1 *blocked* (1:0; utility block, limited in duration and
  frequency, the heat pump's own frost protection stays active), 2 *normal* (0:0),
  3 *recommended on* (0:1; raises setpoints, uses surplus), 4 *forced on* (1:1; starts
  the compressor and/or rods to the limit temperatures). Driven by relays, by Modbus
  registers that emulate the contacts, or by the SG-Ready successor over EEBUS where the
  heat pump supports it. openHEMS enforces the duration and frequency limits of state 1,
  minimum dwell times per state, and returns to state 2 when it releases control. The
  heat pump's response (power, temperatures) is measured to learn what each state
  actually does on this device.
- R-4.7 Thermal model per heat circuit and hot water tank: heat demand from outdoor
  temperature and history, efficiency as a function of flow and outdoor temperature,
  comfort band (minimum and maximum room or tank temperature). (L16)
- R-4.8 Minimum run time, minimum pause, maximum starts per hour, defrost awareness.
- R-4.9 Shift heat in time only inside the comfort band and only when the efficiency
  loss is smaller than the price gain. (L16)
- R-4.10 Hot water hygiene: a regular high-temperature cycle, preferably in cheap or
  sunny hours.
- R-4.11 Detect device faults (error codes, communication loss) and show them prominently.

#### 4.4.4 Wallbox and vehicle
- R-4.12 Modes: off, now (full power), solar only, minimum plus solar, plan (target SoC or
  energy by a deadline at the lowest cost).
- R-4.13 Current between the charger's and the car's minimum and maximum; never below
  the minimum while charging; hysteresis and delays for start and stop.
- R-4.14 Phase switching (1/3 phases) where supported, with a minimum interval and
  waiting times for the contactor and the car. (L17)
- R-4.15 Vehicle state of charge from the wallbox (EEBUS, OCPP), a vehicle API, or
  estimated from energy charged when unknown.
- R-4.16 Several charge points share limits (fuse, §14a).

#### 4.4.5 Appliances and generic loads
- R-4.17 Deferrable runs: energy and duration profile, earliest start, latest end; start
  via smart plug, relay, or the appliance's interface.
- R-4.18 Switchable loads with minimum on/off times and daily run targets.

### 4.5 Planning

- R-5.1 The planner computes, for a horizon of up to 48 hours in 15-minute steps, a plan
  for every controllable asset that minimises total cost: energy bought minus energy
  sold, battery wear, comfort penalties, peak penalties.
- R-5.2 Inputs: tariffs and their forecast, PV forecast, base load forecast, device
  constraints, owner goals, grid operator windows.
- R-5.3 Re-planning every 5 minutes and on events (new prices, plug-in, goal change,
  large forecast error); only the current step is executed (receding horizon).
- R-5.4 The plan is feasible or explains why not (goal cannot be met by the deadline,
  limit too low) and proposes the closest alternative.
- R-5.5 A deterministic fallback when the solver fails or times out.
- R-5.6 Plans are stored and comparable with what actually happened.

### 4.6 Real-time control

- R-6.1 Control cycle ≤ 2 s. The controller executes the plan's current step and
  corrects deviations (cloud passing, kettle switched on) using live measurements.
- R-6.2 Priorities between consumers for surplus, configurable and visible.
- R-6.3 Load management: keep every fuse and the grid connection within limits with a
  margin, reacting within one cycle.
- R-6.4 Owner overrides with an end time ("charge now until 18:00", "boost hot water
  once"), after which the plan resumes.

### 4.7 Commanding devices safely

- R-7.1 Exactly one writer per control point inside openHEMS; arbitration by precedence:
  safety > grid operator > owner override > plan > default. (L4)
- R-7.2 Detect foreign writes (another controller changed the setpoint) and report the
  conflict instead of fighting it. (L4)
- R-7.3 Write only on change beyond a deadband, with a minimum interval and a daily
  write budget per register; flash-backed registers declared as such. (L5)
- R-7.4 Every command has a time to live. Device-side watchdogs and failsafe values are
  configured wherever the device offers them. (L6)
- R-7.5 On shutdown, restart and crash recovery, all forced states are released to the
  device's default behaviour. (L6)
- R-7.6 openHEMS keeps time; device clocks are checked and their drift reported;
  schedules are executed by openHEMS, not stored in devices. (L20)

### 4.8 Tariffs, costs and invoices

- R-8.1 Tariff model: energy price (fixed, time of use, dynamic per interval), grid fee
  (including time-variable grid fees such as §14a module 3 windows), taxes and levies,
  VAT, monthly fixed fees (supplier, grid operator, metering), feed-in remuneration
  (fixed or market-based, none at negative prices where the law says so), §14a module 1
  reduction. (L14)
- R-8.2 Price sources: supplier APIs (e.g. Nomos-based tariffs), Tibber, aWATTar,
  day-ahead market data with a configurable formula, manual tables.
- R-8.3 Price forecast beyond the published day-ahead prices, clearly marked as such.
- R-8.4 Costs per interval, per day, month and year, per asset and for the whole site,
  with average price paid.
- R-8.5 Savings against configurable baselines (no HEMS, fixed tariff, no battery).
- R-8.6 Invoice reconciliation: import invoices where the supplier provides them,
  compare with computed costs, derive fixed costs, show the difference. (L14)
- R-8.7 Forecast of this month's invoice.

### 4.9 Grid operator rules

- R-9.1 §14a EnWG: receive limits via EEBUS LPC/LPP from the control box or via a relay
  input; apply them across all controllable consumers (EMS mode) while guaranteeing the
  legal minimum power; honour heartbeat, failsafe limit and failsafe duration. (L18)
- R-9.2 Compliance log: every limit received, applied and released, with timestamps and
  the resulting power; exportable as proof for the grid operator. (L18)
- R-9.3 EEG feed-in: static export cap (percentage of PV peak or absolute), dynamic
  limits via LPP, and no feed-in at negative prices where it earns nothing. (L19)
- R-9.4 Status page per controllable device: registered, signal path, last test.

### 4.10 Transparency

- R-10.1 Decision log: every command with the asset, the value, the reason in plain
  language, the rule or plan step that caused it, and the outcome (applied, ignored,
  failed). (L3)
- R-10.2 Plan view: what will happen in the next 48 hours, why, and what it costs.
- R-10.3 Device health: online, last value, errors, write failures, conflicts, clock drift.
- R-10.4 Notifications (UI, push via ntfy/webhook, e-mail): device faults, goals at
  risk, limits received, high costs.

### 4.11 User interface

- R-11.1 Web app, mobile-first, installable as a PWA, German and English.
- R-11.2 Views: live power flow, plan timeline, devices, history and statistics, costs
  and invoices, settings, setup wizard, installer/expert view, compliance.
- R-11.3 Quick actions for the owner: car ready by …, boost hot water, pause, away mode.
- R-11.4 Accessible (keyboard, contrast), light and dark theme, fast on a phone.

### 4.12 Configuration and operation

- R-12.1 Setup wizard: discover, identify, test read, test write (with confirmation),
  assign roles and areas. (L10)
- R-12.2 The configuration is one readable TOML file plus a separate secrets file;
  UI changes write back to it; every change is versioned and can be rolled back. (L10)
- R-12.3 Validation with precise errors; `openhems check` before applying.
- R-12.4 Dry-run mode: plan and decide, but do not write to devices.
- R-12.5 Backup and restore of configuration, history and trust store.

### 4.13 Integration and extension

- R-13.1 REST API and WebSocket stream for everything the UI shows and does.
- R-13.2 MQTT: publish all values and accept commands; Home Assistant MQTT discovery.
- R-13.3 Prometheus metrics endpoint.
- R-13.4 Driver SDK: a driver is a Rust type implementing a small trait; simple devices
  need only a declarative profile. (L22)
- R-13.5 Simulator for every driver kind; scenario tests with a virtual clock. (L22)
- R-13.6 hemslab (simulated EEBUS, Modbus/SunSpec and OCPP devices with real behaviour)
  is the reference test bench: openHEMS runs against it in CI, and devices openHEMS
  needs are added to hemslab.

### 4.14 Data sources

Every good source is supported; where a source needs an account or API key, the user
enters it in the setup and openHEMS uses it. Sources are pluggable, can be combined and
are compared against measurements so the best one wins per site.

- R-14.1 **Prices**: supplier APIs (Nomos-based tariffs, Tibber, Octopus, others as
  they appear), aWATTar, day-ahead market prices (ENTSO-E transparency platform with API
  key, EPEX-based public feeds), with a configurable formula to turn market prices into
  the end-customer price; price forecasts beyond the published day where available.
- R-14.2 **Weather and solar**: Open-Meteo (several models), DWD (MOSMIX/ICON), Solcast,
  Forecast.Solar, and others; irradiance, temperature, cloud cover; multiple sources
  blended by measured accuracy.
- R-14.3 **Grid and carbon**: CO₂ intensity of the grid (e.g. Electricity Maps with API
  key, national open data), for a carbon-aware objective as an option.
- R-14.4 **Metering**: utility meter readings and interval data from the supplier or
  metering operator where offered (late and preliminary values handled per R-1.5).
- R-14.5 **Vehicles**: manufacturer APIs for state of charge, target, range, plugged-in
  and location.
- R-14.6 **Invoices and contract**: supplier APIs for invoices, fixed fees, grid fee
  reductions.
- R-14.7 Every source records its own accuracy (forecast vs. actual) and freshness,
  visible in the UI.

### 4.15 Protocols

| Area | Protocols |
|---|---|
| Fieldbus | Modbus TCP, Modbus RTU and ASCII (RS-485, USB adapters), Modbus RTU over TCP, Modbus UDP; SunSpec on top of Modbus |
| Energy device interop | EEBUS (SHIP/SPINE; LPC, LPP, MPC, MGCP, e-mobility, HVAC and heat pump use cases), SG-Ready (relay contacts and Modbus), SEMP (appliance energy management over UPnP/HTTP), Matter (electrical power/energy measurement, device energy management) |
| E-mobility | OCPP 1.6J, 2.0.1, 2.1 (openHEMS as central system); ISO 15118 data where the charger passes it on; vendor local APIs (HTTP, UDP); vehicle cloud APIs (OAuth2) |
| Grid operator | §14a and EEG signals via EEBUS (LPC/LPP) from the control box, via relay or digital input (FNN control box, ripple control receiver), smart meter gateway CLS channel |
| Metering | SML (smart meter optical/RS-485 interface), IEC 62056-21 (D0 optical), DLMS/COSEM, DSMR/P1, M-Bus and wireless M-Bus, S0 pulse inputs, OBIS codes |
| Home and building | KNX (KNXnet/IP tunnelling and routing), BACnet/IP, eBUS and EMS heating buses through their network gateways, Zigbee and Z-Wave through their MQTT gateways, Thread/Matter, BLE where devices offer nothing else |
| IP / IoT | HTTP/REST/JSON, WebSocket, MQTT 3.1.1 and 5, CoAP, mDNS/DNS-SD, UPnP/SSDP, vendor local APIs of smart relays, inverters and batteries, ESPHome native API |
| Demand response | OpenADR 2.0b and 3.0, IEEE 2030.5 |
| Cloud | vendor REST/MQTT clouds for heat pumps, wallboxes, inverters, batteries and vehicles; OAuth2, API keys, token refresh, rate limits |
| Integration out | REST, WebSocket, MQTT (Home Assistant discovery), Prometheus, Modbus TCP server (openHEMS as a meter/controller for other systems), EEBUS (openHEMS as energy manager) |

Each protocol has a transport crate with a sans-I/O core and a simulator (R-13.5).

Depth follows relevance: protocols that control energy (Modbus/SunSpec, EEBUS, OCPP,
SG-Ready, vendor APIs of inverters, batteries, wallboxes and heat pumps, meters) get
full drivers with control and quirks; building and radio protocols (KNX, BACnet, Zigbee,
Z-Wave, BLE) start with measuring and switching through their gateways; demand-response
protocols are implemented when a supplier or grid operator offers them to households.

### 4.16 Beyond control

What a home energy system can do once it measures everything and plans ahead:

- R-16.1 **Replay.** Every input (measurements, prices, forecasts, limits, owner actions)
  is recorded so that any past decision can be replayed exactly: "why did the battery
  charge from the grid last night at 03:00?" has a reproducible answer.
- R-16.2 **What-if on your own data.** Simulate a past period or a full year with
  changes: another tariff (dynamic vs. fixed vs. time-of-use), a bigger battery, more
  PV, a different heating curve, a second car, §14a module 1 vs. 3. Result: costs,
  self-sufficiency, CO₂, comfort. Answers tariff and investment questions with
  measured data instead of brochures.
- R-16.3 **Counterfactual savings.** "What would the same days have cost without
  openHEMS?" computed from the recorded data, not estimated.
- R-16.4 **Diagnostics.** Detect device problems from data: heat pump short-cycling,
  falling efficiency, defrost anomalies, pressure or flow problems where measured,
  recurring fault codes with their time pattern, PV underperformance against the
  calibrated forecast, battery capacity fade, meters drifting apart. Each finding with
  evidence and a suggested action.
- R-16.5 **Learn the house.** Identify the building's thermal behaviour (heat loss,
  thermal mass, heating curve) from data, so heat-pump planning needs no manual
  modelling.
- R-16.6 **Uncertainty.** Forecasts carry ranges; plans keep headroom where it is cheap
  (e.g. battery space for a sunnier-than-forecast afternoon) instead of betting on the
  median.
- R-16.7 **Objectives the owner chooses.** Cost, CO₂, self-sufficiency, comfort and
  battery health as weighted objectives; presets ("cheapest", "greenest", "most
  independent").
- R-16.8 **Bidirectional charging ready.** A car is modelled as a battery that can also
  discharge (vehicle-to-home, vehicle-to-grid) when the charger and car support it.
- R-16.9 **Backup operation.** When the grid fails and the system runs on battery
  backup, shed non-essential loads and stretch the battery.
- R-16.10 **Shared energy.** Sites with several households or meters (multi-family
  houses, tenant electricity, energy sharing) as a later extension of the site model.
- R-16.11 **Remote access without a vendor cloud.** Reachable from the phone away from
  home through a self-hosted path (VPN, own relay) or an optional end-to-end encrypted
  relay; never required.
- R-16.12 **Commissioning reports.** For installers: device list, protocol tests, write
  tests, §14a signal test, exported as a document.

## 5. Non-functional requirements

- **Footprint**: one static binary; idle memory below 50 MB with ten devices; runs on a
  Raspberry Pi 3 or newer, NAS, x86 mini PC, macOS. Optional container image. (L11)
- **Platforms**: Linux x86_64, aarch64, armv7 (musl, static); macOS aarch64/x86_64.
- **Offline**: local control and measurement without internet; cloud-only devices go
  `unavailable` and are planned around; planning continues with the last known prices
  and a persistence forecast. (L8)
- **Reliability**: restart in under 5 s with state restored; no history loss on power
  failure (WAL); watchdog-friendly (systemd notify).
- **Security**: login with sessions, optional TLS, API tokens with scopes, EEBUS trust
  store with explicit pairing, per-device read-only mode, secrets never logged. (L21)
- **Testability**: protocol and decision cores are sans-I/O with injectable time;
  simulators for all drivers; planner property tests. (L22)
- **Observability**: structured logs, metrics, decision log.
- **Internationalisation**: German and English from day one; units and number formats
  per locale.
- **Licence**: Apache License 2.0. All code is written for this project in Rust.
