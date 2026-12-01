# openHEMS — Architecture

How openHEMS meets [requirements.md](requirements.md). References like R-7.1 and L5 point
there.

## 1. Principles

1. **Sans-I/O cores.** Protocols, the controller and the planner are pure state machines:
   input (measurements, messages, the current time) → output (commands, messages, the next
   deadline). Sockets, serial ports, clocks and files live at the edges. Every rule can be
   tested against a virtual clock. (L22)
2. **Typed units, one sign convention, UTC intervals.** Mistakes in units, signs and time
   become compile errors or are impossible to express. (L12)
3. **Plan and execute are separate layers of one system.** The planner decides *what
   should happen per interval*; the controller makes it happen *each cycle* and corrects
   for reality. (L2)
4. **Every command has an owner, a reason and a lifetime.** (L3, L4, L6)
5. **Devices are capabilities, not types.** (L1)
6. **Facts carry provenance.** Every value knows when, where from and how reliable. (L13)
7. **Small core, many drivers.** The core never mentions a vendor. (L22)

## 2. Workspace layout

```
openhems/
├── crates/
│   ├── http/         HTTP abstraction: real client, scripted test double, OAuth tokens
│   ├── units/        quantities (Power, Energy, Current, Voltage, Temperature, Soc, Price, Money),
│   │                 intervals, time series with quality flags
│   ├── model/        site, assets, capabilities, topology, channels, commands, goals, events
│   ├── tariff/       tariff model (energy, grid fee windows, levies, VAT, fixed fees, feed-in,
│   │                 §14a modules), cost engine, invoice reconciliation, price providers
│   ├── forecast/     weather client, PV model and self-calibration, load and price forecasts
│   ├── planner/      MILP formulation, solver adapter, heuristic fallback, plan explanation
│   ├── control/      real-time controller: arbitration, surplus distribution, load management,
│   │                 grid-operator limits, write policy, failsafe
│   ├── grid/         §14a and EEG rules: limits, minimum power, compliance log
│   ├── driver/       driver SDK: traits, transports (Modbus TCP/RTU, HTTP, MQTT, WebSocket),
│   │                 declarative profiles, quirks, capture and replay
│   ├── drivers/      protocol drivers (sunspec, eebus CS/CEM, ocpp, sg-ready, semp, knx, gpio,
│   │                 meters, generic modbus/http/mqtt) and vendor drivers per device class
│   ├── store/        SQLite storage: samples, rollups, decisions, plans, config history
│   ├── api/          HTTP server: REST, WebSocket, auth, MQTT bridge, HA discovery, metrics
│   ├── ui/           classic web interface rendered on the server (HTML, inline SVG, forms)
│   ├── app/          the app: Dioxus components (home, devices, stats, plan, activity,
│   │                 settings), served live over a WebSocket; buildable as desktop/mobile
│   ├── sim/          simulated devices for every driver kind, scenario runner
│   └── openhems/     the binary: config, runtime wiring, CLI, learning (heat model),
│                     diagnostics, what-if analysis, commissioning report, notifications
├── profiles/         declarative device profiles (TOML)
├── docs/
└── tests/            end-to-end scenarios
```

## 3. Runtime

```
             ┌──────────── drivers (one task per device) ────────────┐
 devices ⇄   │ transport ⇄ protocol core ⇄ driver ⇄ channel updates  │
             └───────────────┬──────────────────────▲─────────────────┘
                             │ measurements          │ commands
                             ▼                       │
                      ┌─────────────┐         ┌──────────────┐
                      │ state store │────────▶│  controller  │◀── grid limits (EEBUS LPC/LPP, relay)
                      │ (live site) │         │  (≤ 2 s)     │◀── owner overrides
                      └──────┬──────┘         └──────▲───────┘
                             │                       │ current plan step
          forecasts, tariffs │                ┌──────┴───────┐
          ───────────────────┴───────────────▶│   planner    │ every 5 min + on events
                                              └──────────────┘
                             │
                     store (SQLite) · API (REST/WS/MQTT) · UI
```

- **Tokio**, one task per device driver, one for the controller, one for the planner, one
  per external data source, one for storage, the HTTP server.
- **State store**: the live site — the latest value of every channel with timestamp and
  quality — behind a `watch` channel; consumers read consistent snapshots.
- **Event bus**: `broadcast` of typed events (value changed, command issued/applied/failed,
  plan updated, limit received, fault) consumed by storage, API and notifications.
- Supervision: a driver task that fails is restarted with backoff; its assets go
  `unavailable`, the controller treats them as absent, and the UI shows why.

## 4. Domain model (`model`)

- **Site**: time zone, location, grid connection (fuse per phase, import and export
  limits, export cap), meters with their hierarchy (R-1.6), assets, circuits.
- **Asset**: id, name, area, kind (defaults only), parent (topology), capabilities,
  priority, read-only flag.
- **Capability**: a typed channel (read) or control (write):
  `Power`, `Energy{import,export}`, `Soc`, `Temperature{role}`, `PowerSetpoint`,
  `PowerLimit{direction}`, `CurrentLimit{phases}`, `Switch`, `SgReady`,
  `TemperatureSetpoint{role}`, `Mode{enum}`, `Phases`. A driver declares which it has.
- **Channel value**: `Sample<T> { value, at, source, quality }`.
- **Command**: `{ asset, control, value, valid_until, origin: Safety|Grid|Owner|Plan|Default,
  reason: Reason, id }`. `Reason` is structured (template + parameters) so it can be
  shown in any language.
- **Goal**: owner intent with a deadline — vehicle `target_soc by time`, hot water
  `ready by time`, appliance `done by time`, room `comfort band`.
- **Grid limit**: `{ direction, power, valid_until, source: Lpc|Lpp|Relay, failsafe }`.

## 5. Control (`control`, `grid`)

### 5.1 Cycle

Every cycle (default 1 s, at most 2 s):

1. Take a snapshot of the live site.
2. Compute the energy balance and the margins: fuses, grid import/export limits, active
   grid-operator limits.
3. Take the plan's targets for the current interval.
4. Correct for reality: surplus or deficit against the plan is distributed by priority;
   the battery absorbs short-term deviations within its plan band.
5. Produce desired control values per asset.
6. **Arbitrate** per control point: the command with the highest-precedence origin wins
   (R-7.1). Safety and grid limits are constraints applied after arbitration and can only
   lower values.
7. Hand the winning commands to the **write policy**.

### 5.2 Write policy (per control point)

- Deadband and hysteresis (no write for changes below a threshold).
- Minimum interval between writes; daily write budget for flash-backed registers (L5).
- Read-back verification; up to two retries; then the command is marked `ignored` with
  the device's answer (L7, R-3.3).
- Foreign-write detection: a read-back that differs from what openHEMS last wrote, without
  openHEMS writing, raises a conflict event and pauses writing to that point (L4).
- Every command has a lifetime; a device-side watchdog/failsafe is configured when
  available (Modbus watchdog registers, EEBUS failsafe values, OCPP charging profile
  validity) (L6).
- Release on shutdown: commands are withdrawn in reverse order; devices return to their
  default behaviour (R-7.5).

### 5.3 Surplus, priorities and modes

Surplus = export + battery charging that the plan did not ask for. It is distributed over
consumers in priority order, each with its own start threshold, stop threshold and delays
(hysteresis), minimum power (car: 6 A × phases × voltage), phase switching rules, and
minimum on/off times. Modes per asset (R-4.1, R-4.12) select which of these rules apply.

**Charging.** Modes: off, solar, min + solar, fast, and boost (solar, plus the home battery
down to `control.boost_floor`). Per charger and vehicle:

- Start and stop thresholds with enable/disable delays; a solar share below 100 % lets
  the car draw part of its minimum from the grid.
- 1/3-phase switching: phases are chosen just before a start; a running session drops
  to one phase only if one phase is sustainable, and goes back to three after the enable
  delay; after a switch the current is held through a settle window; with switching, the
  stop threshold is judged on one phase.
- Welcome charge (some cars only wake their charger with a short start), vehicle minimum
  SoC (charged fast up to it), vehicle limit SoC, coarse-current vehicles (1 A steps).
- Fast charging below a price (`cheap_below`) or CO₂ intensity (`clean_below`); export
  priority (`export_above`): the car takes export only above a level.
- Home battery: held while the car charges from the grid, or released for the car above
  `buffer_soc` / `buffer_start_soc`.
- Circuits: a charger's current is capped by the headroom of every circuit it sits in
  (nested fuses or power caps), with measured phase currents and a 2 A margin.
- Sessions: plug-in to plug-out, with energy, own-PV share, cost, CO₂ and peak power;
  stored and exported (`openhems sessions`).

**Peak shaving.** Above `control.peak_limit_w`, or when a phase current reaches the fuse,
the battery is switched to self-consumption at full discharge power, overriding a hold.

**Pass-through.** Switches named in `grid.passthrough` follow the grid operator's contact
directly (e.g. a heat pump's EVU-lock input).

**Off grid.** When a device reports `off_grid`, or the grid meter reports no voltage on any
phase, the controller ignores the plan (made for grid prices) and raises the battery's
priority threshold to the configured reserve (`control.off_grid_reserve`, default 60 %):
flexible consumers only get what the battery would store above it. The runtime logs
`grid_lost` / `grid_restored` and re-plans when the grid is back.

### 5.4 Grid operator limits (`grid`)

- EEBUS LPC (consumption) and LPP (production) through the Controllable System role;
  relay input through a GPIO, Modbus digital input or any relay/IO module input.
- Feed-in steps (`grid.feed_in_steps`): contacts that cap production at a percentage of
  the rated power (e.g. 60/30/0 %), applied like an LPP limit. During a production limit
  the battery stores instead of exporting; during a consumption limit it is not charged
  from the grid.
- A consumption limit is applied to the sum of controllable consumers (EMS mode): the
  controller allocates the allowed power by priority, never below each device's legal
  minimum; non-controllable load is measured and accounted for.
- Heartbeat loss → failsafe limit for the failsafe duration, as the use case defines.
- Every received, applied and released limit goes to the compliance log with the power
  actually drawn (R-9.2).

## 6. Planning (`planner`)

### 6.1 Formulation

Mixed-integer linear program over `T` intervals (15 min, horizon up to 48 h):

- **Variables per interval** `t`: grid import `g⁺ₜ`, export `g⁻ₜ`; battery charge `b⁺ₜ`,
  discharge `b⁻ₜ`, energy `Eₜ`; per flexible load power `pᵢₜ` and on/off `uᵢₜ` (binary
  where minimum power or run times apply); per heat store temperature `θₜ`; PV
  curtailment `cₜ`.
- **Balance**: `PVₜ − cₜ + g⁺ₜ − g⁻ₜ + b⁻ₜ − b⁺ₜ = baseₜ + Σᵢ pᵢₜ`.
- **Battery**: `Eₜ₊₁ = Eₜ + Δ(η_c b⁺ₜ − b⁻ₜ/η_d)`, SoC bounds, power bounds, end-of-horizon
  value of stored energy (not a forced final SoC).
- **Car**: energy delivered by the deadline ≥ requirement; power 0 or within
  `[Pmin, Pmax]` (semi-continuous).
- **Heat**: `θₜ₊₁ = θₜ + Δ(COP(flow, outdoor)ₜ · pₜ − lossₜ(θₜ, outdoor))/C`, comfort band,
  minimum run/pause times via binaries; COP linearised per interval from the forecast.
- **Appliances**: one start within the window, fixed profile.
- **Grid**: import/export limits per interval (fuse, §14a windows, EEG cap), no export at
  negative prices when it earns nothing.
- **Hybrid inverters**: a battery whose parent is a PV inverter is DC-coupled; the AC
  output `PV − curtailment + Σ(discharge − charge)` is bounded by the inverter's AC limit,
  so PV above the limit can still go into the battery instead of being clipped.
- **Objective**: `Σ price⁺ₜ g⁺ₜ − price⁻ₜ g⁻ₜ + wear · b⁻ₜ + comfort penalties + peak penalty
  − value(E_T)`.

### 6.2 Solver

- Pure Rust MILP solver behind a trait; time limit per solve; warm start from the last plan.
- Fallback: a greedy heuristic (cheapest-intervals allocation per goal) when the solver
  fails or exceeds its limit (R-5.5).
- Receding horizon: re-plan every 5 minutes and on events; the controller executes only
  the current interval (R-5.3).

### 6.3 Explanation

The planner returns, besides the schedule, the binding constraints and the price
differences that drove each decision. The explanation module turns them into reasons:
"Charging the car 01:00–04:30: cheapest 3.5 hours before 07:00 (avg 21.4 ct/kWh)".

## 7. Forecasts (`forecast`)

- **Sources**: pluggable providers for prices, weather/solar, carbon intensity, metering
  data, vehicles and invoices (requirements §4.14); credentials in `secrets.toml`; each
  provider declares its resolution, horizon, update times and rate limits.
- **Weather**: irradiance (GHI, DNI, DHI), temperature, cloud cover from several
  providers; cached; last known forecast reused offline; providers blended by their
  measured accuracy per site.
- **PV**: per array (tilt, azimuth, kWp, losses): plane-of-array irradiance, temperature
  derating, inverter clipping. **Self-calibration**: a per-hour-of-day correction learned
  from measured production (shading, soiling, misconfigured orientation).
- **Base load**: robust profile by weekday and time of day from history, excluding
  controllable loads; blended with the last hours.
- **Heat demand**: degree-day model per heat pump (balance point, energy per kelvin-day,
  base), fitted daily on the last 60 days of electrical power × COP at the hour's outdoor
  temperature; the outdoor temperature comes from the heat pump's sensor or, without one,
  from the recorded weather forecast. Accepted when r² > 0.3; fed to the planner as the
  space-heating demand (hot water is modelled separately).
- **Prices**: published day-ahead prices; beyond them, supplier forecasts where offered,
  else a statistical forecast, marked `forecast` (R-8.3). Providers: aWATTar,
  Energy-Charts, ENTSO-E, Nord Pool, Energi Data Service, Elering (spot); Tibber, Octopus,
  Nomos, smartENERGY, Amber (supplier); ESIOS/PVPC (Spain), EKZ and Groupe E (Swiss
  dynamic tariffs). Any other JSON price feed through a declarative series spec (URL with
  date placeholders, item path, filter, time and value fields, scale, step).
- **Anchoring and risk**: the PV forecast for the next hours is scaled towards what the
  roof produces now (fading out over a few hours); `planner.risk` (0–1) plans with a
  lower quantile of PV, so a cloudy surprise costs less.
- **Carbon**: Energy-Charts, Electricity Maps, Carbon Intensity API (Great Britain,
  regional), Corrently (Germany, by postcode), Energinet (Denmark, 5 min), GreenGridCompass,
  or any JSON feed through a series spec.
- **PV services**: Forecast.Solar, Solcast, pvnode, or any JSON feed through a series spec.
- **PV self-calibration** learns from each completed quarter hour exactly once; the
  corrected and anchored forecast never exceeds the inverter limit (or peak power).
- **Learning**: battery usable capacity and round-trip efficiency from operation;
  findings when they fall below the rating.

## 8. Drivers (`driver`, `drivers`)

```rust
#[async_trait]
pub trait Driver: Send {
    /// Describe the assets and capabilities this device provides.
    fn describe(&self) -> DeviceDescription;
    /// Read the device; called at the driver's own interval.
    async fn poll(&mut self, cx: &mut DriverCx) -> Result<Vec<ChannelUpdate>>;
    /// Apply a control value; must read back and report what the device accepted.
    async fn apply(&mut self, cx: &mut DriverCx, cmd: &Command) -> Result<ApplyOutcome>;
    /// Release all controls to the device's own behaviour.
    async fn release(&mut self, cx: &mut DriverCx) -> Result<()>;
}
```

- **Transports**: Modbus TCP, Modbus RTU (serial), Modbus RTU over TCP, Modbus UDP,
  HTTP(S), MQTT, WebSocket server (OCPP), EEBUS (SHIP/SPINE via the `eebus` crate),
  mDNS, and an authenticated cloud client (OAuth2, API keys, token refresh, rate
  limiting, backoff).
- **Local and cloud paths** for one device are two transports of the same driver; the
  driver prefers the local one and marks each value with the path it came from.
- **Declarative profiles** (`profiles/*.toml`) describe register maps: address, type,
  scale, sign, unit, read interval, write policy (flash-backed, minimum interval). The
  generic Modbus driver executes them; first-class drivers use them too where it fits.
- **Quirks**: per-driver, named, documented deviations (e.g. "limit writes with a
  duration are ignored; write without duration and refresh").
- **Capture/replay**: transports can tee traffic to a file; `sim` replays it.
- **SEMP**: `Device2EM` documents (device info, status, planning requests) are polled;
  `EM2Device` switches devices and sets a recommended power for modulating ones.
- **KNX**: one KNXnet/IP tunnel connection (NAT mode, heartbeat every 60 s); group objects
  map a group address and DPT to a channel or control; writes are read back from the
  status address.
- **GPIO**: Linux GPIO character device (uAPI v2); output lines are relays, input lines
  contacts (grid operator) or off-grid signals; outputs return to their idle level on
  release.
- **EEBUS**: one node (SHIP over TLS, mDNS, trust by SKI). Towards the control box: LPC
  and LPP as Controllable System with heartbeat and failsafe. Towards devices: LPC and
  OHPCF (compressor start) for heat pumps, OPEV/OSCEV as energy guard for wallboxes,
  monitoring (MPC, MGCP, EVCEM, EVSOC) for power, currents, grid values and vehicle SoC.
- **Speedwire**: SMA energy meter datagrams from the multicast group, filtered by serial.
- **Vehicles**: Tesla Fleet API natively (reads never wake the car; a wake-up only for a
  command or a plugged-in car at home with stale data, at most every 30 minutes; rotating
  refresh tokens kept next to the database with owner-only permissions; commands through
  a signing proxy); any other brand through its Home Assistant entities or TeslaMate.

### 8.3 Profiles

The generic drivers execute declarative profiles; vendor knowledge stays in data.

- **Modbus**: registers (table, address, type including strings, word order), scale,
  offset, sign, status labels by number or text, flags by values or texts, "not
  available" markers, per-register firmware ranges, values summed from several registers,
  magnitude plus direction bit; block reads (gaps up to 8 registers, refused blocks fall
  back to single reads); registers a device refuses are skipped for 100 polls instead of
  failing the device; standby noise suppressed. Controls: scale and limits, enumerated
  values, a zero threshold, direction registers written before the magnitude, an enable
  register that pauses without touching the current, mirrored registers, preparation
  writes, release values, flash budget. Init writes, keepalive writes (also faster than
  the poll), and setpoint refresh for devices that fall back when not refreshed.
- **HTTP/JSON**: GET or POST reads, JSON pointers with array selection by field and
  counting from the end, numbers with units and hex-typed values, text and flags; controls
  with enumerated values, separate pause and negative-direction requests, one-time
  preparation requests, release requests and setpoint refresh; session logins (token and
  cookies, re-login on 401), headers with secrets, parameters for entity ids, devices
  with self-signed certificates.
- **MQTT**: topics with a device placeholder, JSON pointers, payload templates.

### 8.4 Robustness

- Energy counters pass a guard: spurious zeros, impossible jumps (more than 1 MW in an
  interval) and resets are caught; a reset continues the total with an offset.
- Write policy per protocol (e.g. EEBUS limit writes at most every five minutes, as the
  use case requires); writes by others are detected only after a settle time.

### 8.2 Findings and comparisons

Every hour the runtime derives findings from the last 24 hours (heat pump short cycling,
PV below the calibrated model, writes not followed), each with evidence and a suggested
action; new findings become events and notifications. Once a day it recomputes what the
last 30 days cost under the configured tariff, without the battery, without PV and
battery, under the tariffs in `[analysis]` and with the battery sizes there (simulated for
self-consumption from the recorded net load).

### 8.1 Device class contracts

Each class defines what a driver must provide and how control is applied safely,
independent of the vendor.

| Class | Must read | May control | Safety net the driver must use |
|---|---|---|---|
| Grid meter | power per phase, energy import/export | — | — |
| PV inverter | power, energy, state | power limit (%, W), curtailment | revert timeout of the limit |
| Hybrid inverter + battery | grid, PV, battery power, SoC, limits | battery power setpoint or charge/discharge limits, export/import limits, remote mode | release remote mode on shutdown; limits re-asserted within their lifetime |
| Wallbox | state, current/power per phase, energy, vehicle connected | max current, phases, start/stop | device watchdog + failsafe current; profile validity |
| Vehicle | SoC, target, plugged in, location | target SoC, start/stop (cloud) | rate limits; never wake the car needlessly |
| Heat pump | mode, temperatures (flow, return, tank, outdoor), power or energy, faults | SG-Ready state, setpoints, operating mode, power limit (EEBUS) | no setpoint spam; release to the device's own schedule |
| Heating rod | power, temperature | stepped or continuous power, switch | thermostat stays hardware-side |
| Relay / plug | state, power | switch | minimum on/off, switching-cycle budget, device auto-off |
| Appliance | state, power, program | start, delay (SEMP, Matter, vendor API, relay) | never interrupt a running program |
| Control box input | contact state or EEBUS limit | — | failsafe on signal loss |

Vendor knowledge (register maps, control modes, quirks) lives in the driver or profile;
the class contract is all the controller and planner see.

## 8a. Input journal and replay

All inputs to the decision cores — measurements, prices, forecasts, limits, owner
actions, the clock — are appended to an input journal. Because controller and planner
are sans-I/O and deterministic (seeded where randomness is used), replaying the journal
reproduces every decision. The same mechanism drives what-if simulations: replay
recorded inputs with a changed configuration (tariff, battery size, heating curve) and
compare outcomes (requirements §4.16).

## 9. Storage (`store`)

SQLite in WAL mode, one file:

- `samples`: raw channel values (2–10 s).
- `rollups`: 1 min, 15 min, 1 h, 1 day aggregates (min/max/avg power, energy deltas).
- Balance series per cycle (`_pv`, `_consumption`, `_grid_import`, `_grid_export`,
  `_battery_charge`, `_battery_discharge`) feed the statistics; daily costs in `kv`.
- `logs`: the program's own log records (level, target, message, fields), written in
  batches by a tracing layer; the stored level is set at runtime (`[logging] level`).
- `costs`: per interval and asset, recomputed when prices or data are corrected.
- `decisions`, `commands`, `limits` (compliance log), `plans`, `events`, `sessions`
  (charging sessions).
- `config_history`: every configuration version.

Retention per table (`[store.retention]`, days, 0 = forever; defaults samples 14,
minute rollups 90, logs 30, journal 30, plans 30, events and decisions 365; coarser
rollups and the compliance log are kept) is applied hourly and editable in the app.

Corrections (late meter data, final prices) trigger recomputation of the affected
rollups and costs (R-1.5).

## 10. API, UI, integration (`api`, `ui`)

- **HTTP** (axum): REST resources for site, assets, values, plans, decisions, costs,
  config; WebSocket stream of live values and events; session auth (argon2 password
  hashes) and API tokens with scopes; optional TLS.
- **API views** for clients: `/api/overview` (flows, today's totals, money, upcoming,
  alerts, price hint, sky with sunrise/sunset and today's solar curve, vehicles with
  charging plan, source→use flow links, next 24 hours), `/api/stats?period=day|week|month|year&date=` (energy balance,
  self-sufficiency, self-consumption, money, buckets, previous period),
  `/api/activities` (decisions that changed something, events, charging sessions),
  `/api/logs`, `/api/discovery`, `/api/config/devices|assets`, `/api/settings/storage`;
  described in `/api/openapi.json` (OpenAPI 3.1).
- **App** (`app`, at `/`): components written with Dioxus, rendered on the server and
  patched in the browser over one WebSocket (LiveView), so the device needs no build
  step and no JavaScript bundle; the same components build as a native desktop or
  mobile app against the API. The home screen opens with the house as a scene: an
  isometric drawing projected from world coordinates (roof with panels, battery with its
  charge, heat pump, grid connection, inverter, charger, car), power moving along the
  cables in the colour of its source, live values on glass labels, a time slider to replay
  every quarter hour of today (measured) or look ahead (planned), a sky that follows the
  sun's elevation and windows that light up at night. One typeface (Mona Sans, OFL,
  served by the binary), one brand colour (violet, also for consumption), colour
  otherwise only for data: solar, battery, grid. Below: today, this week and this month
  (own-energy share with trend, savings, cost), each car with its charge
  gauge, target, expected finish and charging plan, battery and hot water as gauges, the
  next 24 hours as price columns with cheap hours, sun and planned runs per device; one-tap modes per device;
  statistics with drill-down; the plan with its reasons; an activity feed in plain words.
  **Simple by default**, an **expert mode** (per installation) adds raw readings,
  drivers, all modes, logs and the configuration editor. Discovery (mDNS, Speedwire,
  Modbus scan with SunSpec and vendor fingerprints, unconfigured OCPP charge points)
  suggests devices that are added with one tap; the configuration file keeps its
  comments.
- **Classic UI** (`ui`, at `/classic`): HTML rendered on the server, plain forms, no
  JavaScript; for small hardware and old browsers.
- **MQTT**: publishes channels and plan, accepts commands; Home Assistant discovery.
- **Metrics**: Prometheus text format.

## 11. Configuration (`openhems`)

- `openhems.toml`: site, meters, assets, drivers, tariffs, goals, priorities, UI users.
- `secrets.toml`: passwords, API keys, tokens (never logged, never exported unasked).
- The UI edits the same file; each save is validated (`openhems check`), versioned and
  hot-applied; failing configurations are rejected with the exact field and reason.
- CLI: `openhems run`, `check`, `discover`, `capture`, `simulate`, `dry-run`,
  `backup`, `restore`, `user`.

## 12. Time

- `jiff` for time zones and calendar arithmetic; intervals `[start, end)` in UTC.
- Tariff windows, days and months are computed in the site's time zone, so 23- and
  25-hour days come out right (L12).
- openHEMS checks the host clock (NTP sync status) and reports device clock drift (L20).

## 13. Security

- Web UI and API behind login; first-run creates the owner account.
- EEBUS: own certificate and SKI, explicit trust per peer (pairing in the UI).
- Modbus and other unauthenticated protocols: read-only mode per device; warning when
  a device is reachable from outside the local network.
- Secrets separated from configuration; backups encrypted on request.

## 14. Testing

- Unit tests on every sans-I/O core with a virtual clock.
- Driver tests against simulators speaking the real protocol (Modbus server, HTTP mock,
  OCPP client, EEBUS peer) and against captured traffic.
- hemslab as the test bench: its simulated heat pumps, inverters, batteries and
  wallboxes (EEBUS, Modbus/SunSpec, OCPP) run next to openHEMS in CI and in local
  development; `openhems simulate` can start a hemslab site from a scenario file.
- Scenario tests: a simulated home over a day (sun, clouds, prices, car arrival, limit
  from the grid operator) asserting costs, goals met and limits honoured.
- Planner property tests: plans respect every constraint; cost never worse than the
  heuristic.

## 15. Build and delivery

- Cargo workspace, Rust 2024 edition, stable toolchain.
- Release builds: static musl binaries for x86_64, aarch64, armv7; macOS universal;
  optional container image; systemd unit and an install script.
- CI: format, clippy (deny warnings), tests, UI build, cross builds.
