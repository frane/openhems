# Reporting a problem

When a device does not do what it should, a good report lets us find the cause without a round of questions. It takes three things: what you expected, what happened, and a diagnostics file from the moment it went wrong.

## 1. Record

Open **Settings → Report a problem** and press **Record for 1 hour**. openHEMS then keeps everything: every request to your devices and every answer, every value it read, every decision and every command it sent. The recording stops by itself after an hour, or when you press **Stop recording**.

## 2. Repeat the problem

Do what goes wrong while the recording runs: plug in the car, start the heat pump, wait for the battery to charge. Note the time.

## 3. Download the file

Press **Download diagnostics file**. You get one file, `openhems-diagnostics-<date>.json`. It holds:

- the openHEMS version and the operating system,
- your configuration,
- your devices: make, model, firmware, what they report and their last errors,
- the current readings and findings,
- the logs of the last 24 hours.

Before the file is written, openHEMS removes passwords, tokens, keys, user names, e-mail addresses, vehicle numbers (VIN), meter numbers and street addresses, and rounds the location to about 10 km. Device addresses in your home network (such as `192.168.1.20`) stay in, because they often explain connection problems. Open the file in a text editor if you want to check it before you send it.

## 4. Open an issue

Open a [new issue](https://github.com/frane/openhems/issues/new?template=bug.yml), fill in the form and drag the file into it. Please name the device exactly (make, model, firmware) and the time you repeated the problem.

## Without the app

If the app does not start, run openHEMS in a terminal with everything logged:

```
openhems run --log openhems=trace 2> openhems.log
```

and attach `openhems.log`. Device traffic is logged with secrets removed, but read the file through before you share it.

Two more commands help with devices:

- `openhems probe <device>` reads a device once and prints everything it reports. Paste the output into the issue.
- `openhems report` writes a commissioning report of all devices as Markdown.

## What the logs contain

| Target | Level | What |
|---|---|---|
| `openhems::runtime` | info | Device connects, commands with their result |
| `openhems::runtime` | debug / trace | Every poll, at trace with all values |
| `openhems::http` | debug | Every HTTP request: address, status, duration |
| `openhems::http` | trace | Request and response bodies, secrets removed |
| `openhems::modbus` | debug | Writes, failed reads, reconnects |
| `openhems::modbus` | trace | Every read with its registers and values |

Each entry carries the device it belongs to, so the logs in the app can be searched by device name.
