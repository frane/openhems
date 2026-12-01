# Länder

[English](countries.md) | **Deutsch** | [Nederlands](countries.nl.md) | [Français](countries.fr.md) | [Italiano](countries.it.md) | [Español](countries.es.md) | [Português](countries.pt.md) | [Polski](countries.pl.md) | [Čeština](countries.cs.md) | [Svenska](countries.sv.md) | [Norsk](countries.nb.md) | [Dansk](countries.da.md) | [Suomi](countries.fi.md)

Strom funktioniert in jedem Land anders: wie sich der Preis zusammensetzt, wofür das Netz Geld nimmt, wie Einspeisung abgerechnet wird, welche Zählerschnittstelle das Haus hat und wie der Netzbetreiber eingreifen kann. Diese Anleitung zeigt, wie du openHEMS für jedes Land einrichtest. Alles wird in der App unter **Einstellungen** gesetzt.

Fang mit **Land** an, in der Einrichtung oder unter Einstellungen. Es setzt Zeitzone, Währung, den Marktpreis deiner Preiszone, die Abrechnung der Einspeisung und die Struktur der Leistungspreise, wo die Regeln für alle im Land oder in der Region gleich sind, und wählt die übliche Zählerschnittstelle vor. Preise, Gebühren und die Beträge der Leistungspreise unterscheiden sich je nach Anbieter und Netzbetreiber, die trägst du selbst ein. Die Abschnitte unten sagen, was die Vorlage setzt und was bleibt.

Die Bausteine sind überall dieselben:

| Baustein | Wo in den Einstellungen | Was er abdeckt |
|---|---|---|
| Strompreis | Strompreis | Fester Preis, zeitabhängig (HT/NT), dynamisch (Marktpreis plus Aufschlag, Netzentgelt, Umlagen und MwSt.) oder der Endpreis des Anbieters, und die Preisquelle |
| Einspeisung | Strompreis | Vergütung, keine Vergütung bei negativen Preisen, Kosten pro eingespeister kWh |
| Abrechnung | Strompreis | Jede kWh, wenn sie fließt, Net-Metering (Einspeisung verrechnet Bezug in einem Verhältnis) oder Net-Billing (Einspeisung bringt Guthaben, gedeckelt auf die Rechnung, mit optionalem Auszahlungsanteil) |
| Leistungspreise | Leistungspreise | Preis pro kW auf die Monatsspitze oder auf das Mittel der höchsten Spitzen, Stufen nach Spitze, oder vereinbarte Leistung, die auch den Bezug deckelt |
| Netzbetreiber | Netzbetreiber | Einspeisegrenze, die erlaubte Leistung während eines Steuersignals, Sperrsignale, die Geräte aus halten |
| Zähler | Zähler hinzufügen | P1 (DSMR), HAN/DLMS (unverschlüsselt oder verschlüsselt), SML, Linky TIC, D0 |

Zeitabhängige Preise (Tarif **Zeitabhängig (HT/NT)**) und zeitvariable Netzentgelte (bei dynamischem Tarif) sind Zeilen mit eigenem Preis: von, bis, jeden Tag oder nur Mo–Fr oder am Wochenende, ganzjährig oder nur Okt–Mär oder Apr–Sep. Außerhalb aller Zeilen gilt der Preis zu anderen Zeiten.

## Belgien

- **Preis:** dynamische Verträge folgen dem BE-Day-Ahead-Preis (Energy-Charts oder ENTSO-E, Zone `BE`).
- **Leistungspreise (Flandern):** der Kapazitätstarif kostet einen Preis pro kW und Jahr auf die höchste Viertelstundenspitze jedes Monats, mindestens 2,5 kW. Wähle **Preis pro kW der Spitze**, pro **Jahr**, Messintervall **15 min**, mindestens **2,5**. openHEMS vermeidet dann neue Monatsspitzen, wenn sie mehr kosten, als sie sparen.
- **Einspeisung:** die Einspeisegebühr pro kWh gehört in **Einspeisekosten**.
- **Zähler:** der digitale Zähler hat einen P1-Port, sobald der Netzbetreiber ihn freischaltet. Füge ihn mit **P1** hinzu.

## Dänemark

- **Preis:** Energi Data Service, Gebiet `DK1` oder `DK2`.
- **Netzentgelte:** die zeitabhängigen Tarife der Netzgesellschaften mit der Abendspitze sind Zeitfenster beim Netzentgelt.
- **Zähler:** Kamstrup- und Aidon-Zähler senden verschlüsselte DLMS-Daten am HAN-Port. Den Schlüssel gibt dir die Netzgesellschaft. Füge den Zähler mit **HAN / DLMS** und dem Schlüssel hinzu.

## Deutschland

- **Preis:** dynamische Tarife folgen dem DE-LU-Day-Ahead-Preis. Quellen: Energy-Charts, aWATTar (Land `de`), ENTSO-E, oder der Endpreis des Anbieters von Tibber, Octopus oder Nomos.
- **Netzentgelte:** zeitvariable Netzentgelte nach §14a (Modul 3) sind Zeitfenster beim Netzentgelt.
- **Netzbetreiber:** steuerbare Verbrauchseinrichtungen nach §14a EnWG bekommen Grenzen von einer Steuerbox über EEBUS oder einen Relaiskontakt. Die erlaubte Leistung während des Signals stellst du unter Netzbetreiber ein. Einspeisestufen eines Rundsteuerempfängers (0/30/60 %) werden unterstützt.
- **Zähler:** Smart Meter über SML an der optischen Info-Schnittstelle, ältere Zähler über D0.

## Estland, Lettland, Litauen

- **Preis:** Elering, Land `ee`, `lv` oder `lt`, oder Nord Pool.

## Finnland

- **Preis:** Nord Pool (Gebiet `FI`) oder Elering (Land `fi`).
- **Leistungspreise:** manche Netzgesellschaften berechnen Leistung. Wähle **Preis pro kW der Spitze** mit dem Intervall und der Zahl der Spitzen deiner Netzgesellschaft.
- **Zähler:** viele Zähler der zweiten Generation haben einen HAN-Port mit P1-artigen Daten. Füge sie mit **P1** hinzu. Zähler, die DLMS senden, kommen als **HAN / DLMS** dazu.

## Frankreich

- **Preis:** Base- oder HP/HC-Verträge. Trage die Nebenzeiten deines Vertrags als Zeitfenster ein.
- **Leistungspreise:** die abonnierte Leistung (kVA) bestimmt Grundgebühr und Sicherung. Wähle **Vereinbarte Leistung** mit deiner Leistung in kW. openHEMS hält das Haus darunter, damit die Sicherung nicht auslöst.
- **Einspeisung:** Überschussverkauf zum Festpreis gehört unter Einspeisung.
- **Tempo:** wähle den Tarif **Tempo (Tagesfarben)** und trage die sechs Preise ein. Der Linky-Zähler meldet im historischen Modus die Farbe von heute und morgen, und openHEMS plant mit dem Preis der Farbe jedes Tages. Noch nicht angekündigte Tage zählen als blau.
- **Zähler:** der TIC-Ausgang des Linky-Zählers im historischen Modus (1200 Baud) oder Standardmodus (9600 Baud). Füge ihn mit **Linky TIC** hinzu und setze für den Standardmodus die Baudrate. Tempo- und EJP-Zählwerke werden gelesen.

## Italien

- **Preis:** die Zeitbänder F1, F2 und F3 sind Zeitfenster. Dynamische Verträge folgen dem zonalen Day-Ahead-Preis (ENTSO-E, Zone deiner Region).
- **Leistungspreise:** die vereinbarte Leistung mit ihrer Toleranz ist **Vereinbarte Leistung**. openHEMS hält das Haus darunter.

## Niederlande

- **Preis:** dynamische Verträge folgen dem NL-Day-Ahead-Preis (Energy-Charts oder ENTSO-E, Zone `NL`), oder Tibber.
- **Abrechnung:** die Saldierung (salderen) endet am 1. Januar 2027. Ab dann wähle **Jede kWh, wenn sie fließt**.
- **Einspeisung:** Kosten der Anbieter pro eingespeister kWh gehören in **Einspeisekosten**.
- **Zähler:** der P1-Port des Smart Meters. Füge ihn mit **P1** hinzu.

## Norwegen

- **Preis:** Nord Pool, Gebiete `NO1` bis `NO5`.
- **Leistungspreise:** die Kapazitätsstufe richtet sich nach dem Mittel der drei höchsten Stundenspitzen an verschiedenen Tagen des Monats. Wähle **Stufen nach Spitze**, trage die Stufen als `2=Betrag; 5=Betrag; 10=Betrag; =Betrag` ein, Messintervall **60 min**, Mittel aus **3** Spitzen, **höchstens eine Spitze pro Tag**.
- **Zähler:** der HAN-Port von Kaifa-, Aidon- und Kamstrup-Zählern, unverschlüsselt. Füge ihn mit **HAN / DLMS** ohne Schlüssel hinzu.
- **Noch nicht:** staatliche Preisstützungen.

## Österreich

- **Preis:** dynamische Tarife folgen dem AT-Day-Ahead-Preis. Quellen: aWATTar (Land `at`), smartENERGY, Energy-Charts oder ENTSO-E (Zone `AT`).
- **Zähler:** die Kundenschnittstelle des Smart Meters sendet verschlüsselte DLMS-Daten über M-Bus. Frag deinen Netzbetreiber nach dem Schlüssel und füge den Zähler mit **HAN / DLMS** und dem Schlüssel hinzu.
- **Rundsteuerung:** ein Sperrsignal für Wärmepumpen oder Boiler kommt unter Netzbetreiber als **Sperrsignal**.
- **Netzbetreiber:** Einspeisegrenzen aus dem Netzanschlussvertrag gehören unter Netzbetreiber.

## Polen

- **Preis:** G11 ist ein fester Preis, G12 und G12w sind Zeitfenster. Dynamische Verträge folgen dem PL-Day-Ahead-Preis.
- **Abrechnung:** Prosumenten seit April 2022 sind im Net-Billing. Einspeisung wird zum Marktpreis RCE bewertet: wähle **PSE RCE (PL)** als Preisquelle und Einspeisung **Dynamisch**, Abrechnung **Net-Billing**, pro **Jahr**, Auszahlung **0,2**. Ältere Prosumenten sind im Net-Metering mit einem Verhältnis von 0,8 (bis 10 kW) oder 0,7 (darüber): wähle **Net-Metering** mit diesem Verhältnis, pro **Jahr**.

## Portugal

- **Preis:** die Zeitzyklen (bi-horário, tri-horário) sind Zeitfenster. Dynamische Verträge folgen dem PT-Day-Ahead-Preis (ENTSO-E, Zone `PT`).
- **Leistungspreise:** die vertragliche Leistung ist **Vereinbarte Leistung**.

## Schweden

- **Preis:** Nord Pool, Gebiete `SE1` bis `SE4`.
- **Leistungspreise:** Netzgesellschaften mit Leistungstarif berechnen das Mittel der höchsten Stundenspitzen im Monat, manche nur werktags tagsüber im Winter. Wähle **Preis pro kW der Spitze**, Intervall **60 min**, die Zahl der Spitzen und **höchstens eine Spitze pro Tag** wie deine Netzgesellschaft. Trage die zählenden Stunden unter **Nur zu diesen Zeiten** ein, zum Beispiel 07:00 bis 21:00, Mo–Fr, Okt–Mär.
- **Zähler:** der HAN-Port ist P1. Füge ihn mit **P1** hinzu.

## Schweiz

- **Preis:** dynamische Tarife von EKZ (Tarifname, z. B. `400D`) und Groupe E.
- **Rundsteuerung:** Versorger können Wärmepumpen und Boiler einige Stunden am Tag sperren. Schließ den Kontakt des Empfängers an einen Eingang an und trag ihn unter Netzbetreiber als **Sperrsignal** mit den gesperrten Geräten ein. openHEMS hält sie aus, solange das Signal aktiv ist.

## Spanien

- **Preis:** PVPC von REE (ESIOS, Token nötig) als Endpreis des Anbieters. Die Perioden des Tarifs 2.0TD sind Zeitfenster.
- **Leistungspreise:** vereinbarte Leistung, verschieden für Spitzen- und Talperiode. Wähle **Vereinbarte Leistung** mit Leistung und Zeiten der Hauptperiode (P1, Mo–Fr 08:00 bis 00:00), dann **Zweiter Block** mit der Leistung der Talperiode.
- **Abrechnung:** die vereinfachte Kompensation verrechnet die Einspeisung jeden Monat mit den Energiekosten und zahlt darüber hinaus nichts aus. Wähle **Net-Billing**, pro **Monat**, Auszahlung **0**.

## Tschechien

- **Preis:** Hoch- und Niedertarif nach HDO-Zeiten. Trage die Niedertarifstunden deines HDO-Codes als Zeitfenster ein. Dynamische Verträge folgen dem CZ-Day-Ahead-Preis (Energy-Charts oder ENTSO-E, Zone `CZ`).
- **Feste Gebühren:** die Gebühr für die Größe der Hauptsicherung ist eine feste Monatsgebühr.
- **HDO-Relais:** wenn das Relais des HDO-Empfängers die Heizung außerhalb des Niedertarifs sperrt, schließ seinen Kontakt an einen Eingang an und trag ihn unter Netzbetreiber als **Sperrsignal** mit den Geräten ein, die aus bleiben sollen. Die Niedertarifstunden selbst kommen als Zeitfenster hinein.

## Dein Land fehlt?

Die meisten Länder passen in die Bausteine oben. Wenn deines etwas braucht, das sie nicht abbilden, [eröffne ein Issue](https://github.com/frane/openhems/issues) und beschreib, wie Tarif, Netzentgelte und Zähler bei dir funktionieren.
