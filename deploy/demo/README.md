# Live demo

`openhems-demo` runs the public live demo. Every visitor gets an openHEMS of their own: the real app with its UI, API, control and planning, running the simulated house from `examples/simulation.toml`. Visitors never share a house.

## How it works

- **A house per visitor:** A visitor without a demo cookie gets a new openHEMS process with its own folder and database. The demo passes the visitor's requests and the app's WebSocket on to that process.
- **Start over:** `/_demo/reset` replaces the visitor's house with a fresh one. The bar at the top of the app links there.
- **Stopping houses:** A house stops after 20 minutes without traffic, or after 2 hours in any case. A house nobody came back to (the visitor left while it started) stops after 2 minutes. Its folder is removed with it.
- **Crawlers:** Only a page view (GET accepting HTML) starts a house. The demo answers `robots.txt` itself and turns crawlers away.
- **When it is full:** If all houses are in use, new visitors see a page that tries again by itself.
- **A month behind it:** A new house first runs through the last 30 days of the simulated household, so statistics, costs and savings are filled from the first visit. This takes about a second.
- **Add devices:** Settings, Devices, Add a device: any device of the catalog, without an address or account. A second wallbox brings its own car, more panels make more power, another battery shares the work.
- **Try it:** The bar at the top lets visitors bring clouds or sun, raise market prices for three hours or make the heat pump stop answering for ten minutes. openHEMS plans again and shows the change like it would at home.
- **Health check:** `/_demo/health` answers `ok <running>/<max>`, for a load balancer or uptime check.

The houses run with `OPENHEMS_DEMO=1`. In that mode every device runs in the simulated house and never connects anywhere. The house is made of real products (Fronius, go-e, Stiebel Eltron, Shelly, Renault), and a visitor can add any device of the catalog: it shows up under its real name, its parts join the house and openHEMS controls them. openHEMS also runs no network discovery and no cloud sign-in, and keeps visitors from changing the sections that reach other hosts or files: prices, forecast, MQTT, EEBUS, OCPP, notifications, API, database and logging.

## Run

```sh
docker build -f deploy/demo/Dockerfile -t openhems-demo .
docker run -p 8080:8080 -e DEMO_MAX=30 openhems-demo
```

Put a TLS proxy in front and pass `X-Forwarded-Proto: https`, so the demo cookie is marked secure.

| Setting | Default | Meaning |
|---|---|---|
| `DEMO_LISTEN` | `0.0.0.0:8080` | Address of the demo |
| `DEMO_OPENHEMS` | `openhems` | The openHEMS binary |
| `DEMO_DIR` | `/tmp/openhems-demo` | Folder for the houses (emptied at start) |
| `DEMO_MAX` | `20` | Houses at the same time |
| `DEMO_IDLE_MIN` | `20` | Minutes without traffic until a house stops |
| `DEMO_MAX_AGE_MIN` | `120` | Minutes until a house stops in any case |

A house needs about 60 MB of memory. Plan the memory for `DEMO_MAX` houses plus some headroom.

The houses need no outgoing connections: market prices and weather are simulated. Blocking outgoing traffic at the host or container firewall is a second line of defence next to the demo mode.
