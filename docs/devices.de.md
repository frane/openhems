# Geräte

Die [Geräteliste](https://openhems.net/de/#devices) und die Suche unter **Geräte → Gerät hinzufügen** und in der Einrichtung zeigen jedes Gerät, das openHEMS kennt. Diese Seite beschreibt, wie man eines findet, und die wenigen Geräte, die mehr als eine Adresse brauchen.

## Ein Gerät finden

Marke, Modell oder Geräteart eingeben. Die Suche ignoriert Groß- und Kleinschreibung, Akzente und Bindestriche („goe“ findet go-e, „hassfurt“ findet Haßfurt) und verzeiht einen Tippfehler in Wörtern ab fünf Buchstaben. Die Schaltflächen unter dem Suchfeld listen alle Geräte einer Art, zum Beispiel alle Wallboxen. Auf der Website blendet **Nur lokal** Geräte aus, die die Cloud des Herstellers brauchen.

Passt nichts, [das Gerät auf GitHub anfragen](https://github.com/frane/openhems/issues/new), mit dem genauen Modellnamen und, falls vorhanden, der Modbus- oder API-Dokumentation des Herstellers.

## Batteriewechselrichter mit eigenem BMS

Gewerbliche und selbst gebaute Speicher kombinieren oft einen Batteriewechselrichter mit einem Batteriemanagementsystem (BMS) eines anderen Herstellers. **Battery inverter + BMS** wählen und beide eintragen:

| Einstellung | Werte |
| --- | --- |
| BMS | `byd_c130` (BYD Battery-Box Commercial C130), `soltaro_a`, `soltaro_b`, `soltaro_c` (Soltaro Single Rack), `soltaro_cluster_b`, `soltaro_cluster_c` (Soltaro Cluster), `bmw` (BMW-i3-Rack) |
| Wechselrichter | `kaco_gridsave` (KACO blueplanet gridsave), `refu` (REFUstore 50K und 88K), `sinexcel` |

Beide werden über Modbus TCP erreicht. openHEMS startet zuerst das BMS, gibt vor jedem Sollwert dessen Strom- und Spannungsgrenzen an den Wechselrichter weiter und hält die Leistung auf null, solange das BMS nicht läuft oder nicht antwortet. Soltaro-Cluster brauchen zusätzlich die Zahl der genutzten Racks und der Module in Reihe pro Rack. BMW-Racks brauchen den Login der Weboberfläche des Racks.

## Geräte, die Messwerte anderer Geräte nutzen

- **Nilan CTS600** (VP18 und andere Geräte): openHEMS nimmt den Platz des Bedienteils am RS-485-Bus ein, über ein TCP-Gateway. Das Bedienteil vorher abklemmen. Am Bedienteil sitzt der Raumfühler T15, deshalb ein Gerät wählen, das die Raumtemperatur meldet (Thermostat oder Sensor), und auf Wunsch ein zweites als Ersatz. Werte älter als 15 Minuten oder außerhalb von 5 bis 40 °C werden nicht weitergegeben, und ohne gültigen Wert wird das Gerät nicht bedient.
- **clever-PV**: openHEMS schickt Netz-, Solar- und Speicherwerte alle 5 Sekunden an deine clever-PV-Push-Adresse. Mit **Fernsteuerung der Batterien erlauben** kann clever-PV die Batterien am Entladen hindern oder aus dem Netz laden lassen. Deine eigenen Moduseinstellungen für eine Batterie gehen vor.

## Samsung-Klimaanlagen (DPLUG)

Ältere Samsung-Split-Geräte mit WLAN-Modul SWL-Bxxx brauchen einen Build mit dem Feature `dplug` (siehe [Installation](install.md)). Das Modul akzeptiert nur ein von Samsung signiertes Client-Zertifikat, das openHEMS nicht mitliefert. Es als PEM einfügen (privater Schlüssel und Zertifikatskette) oder den Pfad der Datei angeben. Das Token leer lassen und das Gerät innerhalb von 40 Sekunden nach dem Hinzufügen einschalten. openHEMS holt sich dann das Token und behält es.

## Portale der Netzbetreiber

Portale wie Wiener Netze, Netz NÖ, ESB Networks, HEDNO, Energa oder Leneda veröffentlichen Zählerwerte mit einem Tag oder mehr Verzögerung. openHEMS speichert sie als Verlauf für Statistik und Rechnungen. Für die Steuerung sind es keine Live-Werte.
