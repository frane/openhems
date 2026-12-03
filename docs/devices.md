# Devices

The [device list](https://openhems.net/#devices) and the search under **Devices → Add a device** and in the setup show every device openHEMS knows. This page covers how to find one and the few devices that need more than an address.

## Finding a device

Type the brand, the model or the kind of device. The search ignores case, accents and hyphens ("goe" finds go-e, "hassfurt" finds Haßfurt) and forgives one typo in words of five letters or more. The buttons under the search field list every device of one kind, for example all wallboxes. On the website, **Local only** hides devices that need the maker's cloud.

If nothing fits, [ask for the device on GitHub](https://github.com/frane/openhems/issues/new) with its exact model name and, if you have it, the manufacturer's Modbus or API documentation.

## Battery inverter with a separate BMS

Commercial and self-built storage often pairs a battery inverter with a battery management system (BMS) from another maker. Choose **Battery inverter + BMS** and enter both:

| Setting | Values |
| --- | --- |
| BMS | `byd_c130` (BYD Battery-Box Commercial C130), `soltaro_a`, `soltaro_b`, `soltaro_c` (Soltaro single rack), `soltaro_cluster_b`, `soltaro_cluster_c` (Soltaro cluster), `bmw` (BMW i3 rack) |
| Inverter | `kaco_gridsave` (KACO blueplanet gridsave), `refu` (REFUstore 50K and 88K), `sinexcel` |

Both are reached over Modbus TCP. openHEMS starts the BMS first, passes its current and voltage limits to the inverter before every setpoint and keeps the power at zero while the BMS is not running or does not answer. Soltaro clusters also need the number of racks in use and the modules in series per rack. BMW racks need the login of the rack's web interface.

## Devices that use other devices' readings

- **Nilan CTS600** (VP18 and other units): openHEMS takes the place of the control panel on the RS-485 bus, through a TCP gateway. Disconnect the panel first. The panel carries the room sensor T15, so choose a device that reports the room temperature (a thermostat or sensor), and optionally a second one as a backup. Readings older than 15 minutes or outside 5 to 40 °C are not passed on, and the unit is not operated without one.
- **clever-PV**: openHEMS sends the site's grid, solar and battery figures to your clever-PV push address every 5 seconds. With **Allow remote control of the batteries** switched on, clever-PV can ask the batteries not to discharge or to charge from the grid. Your own mode settings for a battery take precedence.

## Samsung air conditioners (DPLUG)

Older Samsung split units with a SWL-Bxxx Wi-Fi module need a build with the `dplug` feature (see [Installation](install.md)). The module accepts only a client certificate signed by Samsung, which openHEMS does not ship. Paste it as PEM (private key and certificate chain) or enter the path of the file. Leave the token empty and switch the unit on within 40 seconds of adding it. openHEMS fetches the token then and keeps it.

## Grid operator portals

Portals such as Wiener Netze, Netz NÖ, ESB Networks, HEDNO, Energa or Leneda publish meter readings with a delay of a day or more. openHEMS stores them as history for statistics and bills. They are not live readings for control.
