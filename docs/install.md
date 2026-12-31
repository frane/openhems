# Installation

openHEMS is one program. It stores everything in one SQLite file next to its settings file and needs no database server, container or cloud account.

Any computer that is always on works: a Raspberry Pi 4 or 5, a mini PC, a NAS that runs Linux programs, or a server. It needs to reach your devices on the local network.

## Download

Each release on [GitHub](https://github.com/frane/openhems/releases) has the program ready to run:

| Computer | File |
|---|---|
| Raspberry Pi 4 or 5 with a 64-bit system, other ARM boards | `openhems-<version>-aarch64-unknown-linux-musl` |
| Raspberry Pi 2 and 3, or a 32-bit system | `openhems-<version>-armv7-unknown-linux-musleabihf` |
| PC, mini PC, NAS or server (Intel or AMD) | `openhems-<version>-x86_64-unknown-linux-musl` |
| Mac with Apple silicon | `openhems-<version>-aarch64-apple-darwin` |

The Linux programs are static and run on any distribution. Save the file as `openhems`, make it executable with `chmod +x openhems` and start it with `./openhems run`. `SHA256SUMS` in the release lets you check the download.

## Docker

```bash
docker run -d --name openhems --restart unless-stopped --network host \
  -v openhems:/data ghcr.io/frane/openhems:latest
```

The image runs on amd64, arm64 and armv7. Settings, secrets and the database live in `/data`. On the first start openHEMS writes a starter configuration there, and the app on port 8080 takes you through the setup. `--network host` lets openHEMS find and reach devices on your network. Without it, map port 8080 and enter devices by address.

## Build


With [Rust](https://rustup.rs) installed:

```bash
cargo install --git https://github.com/frane/openhems openhems
```

Or from a clone:

```bash
git clone https://github.com/frane/openhems
cd openhems
cargo build --release -p openhems
# the program is target/release/openhems
```

Older Samsung air conditioners (DPLUG, port 2878) only speak TLS 1.0, which needs OpenSSL. Their driver is left out of the downloads and the default build. To include it, install the OpenSSL development files (`libssl-dev` on Debian and Ubuntu) and build with `cargo build --release -p openhems --features dplug`.

Building on a Raspberry Pi works but takes a while. Building for the Pi on a faster machine is quicker with [cross](https://github.com/cross-rs/cross): `cross build --release --target aarch64-unknown-linux-musl -p openhems`. The result is a static program that runs on any Linux, including Raspberry Pi OS.

## Run as a service

On Linux with systemd, create a user with its own folder:

```bash
sudo useradd --system --home /var/lib/openhems --create-home openhems
sudo cp openhems /usr/local/bin/
```

Create `/etc/systemd/system/openhems.service`:

```ini
[Unit]
Description=openHEMS
After=network-online.target
Wants=network-online.target

[Service]
User=openhems
WorkingDirectory=/var/lib/openhems
ExecStart=/usr/local/bin/openhems run
Restart=always

[Install]
WantedBy=multi-user.target
```

Then:

```bash
sudo systemctl enable --now openhems
journalctl -u openhems -f
```

The app is at `http://<computer>:8080` and starts with the setup. openHEMS writes its settings file and database into `/var/lib/openhems`.

Devices on a serial port (Modbus RTU, smart meter readers, eBUS adapters) need the `openhems` user in the `dialout` group: `sudo usermod -aG dialout openhems`. GPIO relays and contacts need the `gpio` group. Bluetooth chargers go through BlueZ: the `openhems` user needs the `bluetooth` group, and in Docker the host's D-Bus socket is mounted with `-v /run/dbus:/run/dbus:ro`.

## Network ports

| Port | What | Set under |
|---|---|---|
| 8080 | The app and the API | Settings, Network |
| 8887 | OCPP, if charge points connect to openHEMS | Settings, Network |
| 4712 | EEBUS, if a control box or EEBUS devices talk to openHEMS | Settings, Network |

The app can also be switched off there, so openHEMS serves only the API.

For EEBUS, restrict network access to trusted devices. Versions older than openHEMS 0.1.15
use a vulnerable EEBUS dependency (see [GHSA-44c5-r4fp-h9f4](https://github.com/hupe1980/eebus/security/advisories/GHSA-44c5-r4fp-h9f4)).
When upgrading to the fixed library, the LPC guard now commissions each downstream
device with explicit failsafe values. `[eebus].device_failsafe_w` defaults to 4200 W
with a two-hour failsafe duration; it is separate from the household's `failsafe_w`.
Check that the configured value is appropriate for the connected devices before enabling EEBUS control.


## Log in

Without users, the app is open to everyone on your network. Add users in the app under **Settings, Users**: a name, a password and a role. Roles are *views only*, *modes and targets* and *everything, including settings*. From the first user on, everyone has to log in. For scripts, `openhems token <name> --role <role>` creates an API token.

## Updates

Replace the program and restart the service. The database and the settings stay as they are. openHEMS migrates the database on start if needed.

```bash
sudo systemctl restart openhems
```

## Backups

```bash
openhems backup /path/to/openhems-backup.sqlite
```

This copies the database while openHEMS runs. Together with `openhems.toml` and `secrets.toml` it is everything you need to restore an installation.
