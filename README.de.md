<h1><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/openHEMS-reverse.svg"><img src="docs/assets/openHEMS-primary.svg" alt="openHEMS" width="288"></picture></h1>

**Deine Energie zu Hause, unter deiner Kontrolle.**

openHEMS plant Solaranlage, Hausspeicher, Wärmepumpe und Auto 36 Stunden im Voraus nach Strompreis und Wetter und schaltet sie nach diesem Plan. Du nutzt mehr eigenen Strom und kaufst den Rest, wenn er günstig ist.

Es läuft zu Hause auf einem Raspberry Pi oder jedem kleinen Rechner. Open Source, kein Cloud-Konto, kein Abo.

[Live-Demo](https://demo.openhems.net) | [openhems.net](https://openhems.net/de/) | [English](README.md) | **Deutsch**

![openHEMS](docs/screenshots/home.webp)

> **Stand: früh.** Die Geräte sind nach der Dokumentation der Hersteller umgesetzt und müssen noch an echter Hardware getestet werden. [Sag uns](https://github.com/frane/openhems/issues), was funktioniert. Wenn etwas nicht geht, [so schickst du uns, was wir brauchen](docs/bug-reports.de.md).

## Was du bekommst

- Woher dein Strom kommt und wohin er geht, live, mit einem Regler durch den Tag.
- Das Auto ist geladen, wenn du losfährst, mit Sonne wenn möglich, sonst in den günstigsten Stunden.
- Warmwasser und Speicher laufen in günstigen oder sonnigen Stunden.
- Kosten und Ersparnis pro Tag, Woche, Monat und Jahr.
- Vorgaben des Netzbetreibers und Einspeisegrenzen hält openHEMS von selbst ein.
- Komplett in der App eingerichtet, in 13 Sprachen.

![Die App auf dem Handy](docs/screenshots/phone.webp)

## Installieren

Lade das Programm für deinen Rechner aus dem [neuesten Release](https://github.com/frane/openhems/releases/latest) und starte es:

```bash
chmod +x openhems && ./openhems run
```

Oder mit Docker:

```bash
docker run -d --network host -v openhems:/data ghcr.io/frane/openhems
```

Dann http://localhost:8080 öffnen. Die Einrichtung fragt nach deinem Zuhause, deinen Geräten und deinem Strompreis oder startet ein simuliertes Haus, wenn du dich erst umsehen willst. Die [Installation](docs/install.md) beschreibt den Raspberry Pi, den Betrieb als Dienst und das Bauen aus dem Quellcode.

## Funktioniert mit

Die [Geräteliste](https://openhems.net/de/#devices) hat über 700 Einträge und eine Suche: Wechselrichter und Speicher (SMA, Fronius, Huawei, Sungrow, Sigenergy, Kostal und viele mehr), Wallboxen über OCPP, EEBUS oder Modbus, Wärmepumpen über EEBUS, eBUS, SG-Ready oder Modbus, Stromzähler, Shelly, FRITZ!DECT, KNX, Home Assistant und Autos über die Apps der Hersteller. Preise kommen von den Day-Ahead-Märkten in ganz Europa oder von Anbietern wie Tibber, Octopus, aWATTar und Nomos.

## Dokumentation

[Erste Schritte](docs/getting-started.md), [Installation](docs/install.md), [Geräte](docs/devices.de.md), [Fahrzeuge](docs/vehicles.de.md) und [alles Weitere](docs/README.md).

## Lizenz

[Apache License 2.0](LICENSE)
