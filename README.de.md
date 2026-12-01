<h1><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/openHEMS-reverse.svg"><img src="docs/assets/openHEMS-primary.svg" alt="openHEMS" width="288"></picture></h1>

openHEMS steuert die Energie in deinem Haus: Solaranlage, Hausspeicher, Wärmepumpe, Wallbox und Auto. Es plant die nächsten 36 Stunden nach Strompreis und Wetter und schaltet deine Geräte so, dass du möglichst viel eigenen Strom nutzt und den Rest kaufst, wenn er günstig ist.

Es läuft auf einem kleinen Rechner zu Hause. Ein Raspberry Pi reicht. Kein Cloud-Konto, kein Abo.

[English](README.md) | **Deutsch**

![openHEMS](docs/screenshots/home.webp)

> **Stand: früh.** Alles läuft gegen das eingebaute simulierte Haus. Echte Geräte sind nach der Dokumentation der Hersteller umgesetzt und müssen noch an der Hardware getestet werden. [Sag uns](https://github.com/frane/openhems/issues) bitte, was funktioniert. Wenn etwas nicht geht, [so schickst du uns, was wir brauchen](docs/bug-reports.de.md).

## Was du bekommst

- Dein Haus, wie es gerade ist: woher der Strom kommt und wohin er fließt, live.
- Einen Regler, mit dem du durch den Tag zurückgehst oder nach vorn siehst, was geplant ist.
- Das Auto ist geladen, wenn du es brauchst, nach Möglichkeit mit Sonne, sonst in den günstigsten Stunden.
- Warmwasser und Speicher in günstigen oder sonnigen Stunden.
- Ersparnis und Kosten pro Tag, Woche, Monat und Jahr.
- Vorgaben des Netzbetreibers (in Deutschland §14a EnWG) und Einspeisegrenzen, automatisch eingehalten.
- Die App auf Deutsch, Englisch, Niederländisch, Französisch, Italienisch, Spanisch, Portugiesisch, Polnisch, Tschechisch, Schwedisch, Norwegisch, Dänisch und Finnisch.

![Durch den Tag gehen, und die App auf dem Handy](docs/screenshots/scrub-and-phone.webp)

## Loslegen

Du brauchst [Rust](https://rustup.rs). Dann:

```bash
cargo install --git https://github.com/frane/openhems openhems
openhems run
```

Öffne **http://localhost:8080**. Eine kurze Einrichtung fragt nach deinem Zuhause, deinen Geräten und deinem Strompreis. Wenn du dich erst umsehen willst, starte das simulierte Haus mit Solaranlage, Speicher, Wärmepumpe und E-Auto und wechsle später zu deinem eigenen.

Alles wird in der App unter **Einstellungen** gesetzt, von der Gerätesuche im Netzwerk bis zur Preisquelle und MQTT. openHEMS speichert die Einstellungen in einer Datei neben sich, du musst sie nie von Hand bearbeiten.

Die [Anleitung zum Einstieg](docs/getting-started.md) führt dich durch, die [Installation](docs/install.md) beschreibt den Betrieb als Dienst auf einem Raspberry Pi.

## Funktioniert mit

Wechselrichter und Speicher über SunSpec und Modbus (SMA, Fronius, Huawei, Sungrow, Sigenergy, Kostal und viele mehr), Wallboxen über OCPP, EEBUS oder Modbus, Wärmepumpen über EEBUS, eBUS, SG-Ready oder Modbus, Smart Meter, Shelly, FRITZ!DECT, KNX, Home Assistant und Tesla. Preise kommen von den Day-Ahead-Märkten in ganz Europa oder von Anbietern wie Tibber, Octopus, aWATTar und Nomos.

## Dokumentation

Alles Weitere steht in der [Dokumentation](docs/README.md) (Englisch).

## Lizenz

[Apache License 2.0](LICENSE)
