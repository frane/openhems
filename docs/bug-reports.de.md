# Einen Fehler melden

Wenn ein Gerät nicht tut, was es soll, hilft uns ein guter Bericht, die Ursache ohne Rückfragen zu finden. Dafür braucht es drei Dinge: was du erwartet hast, was passiert ist, und eine Diagnosedatei aus dem Moment, in dem es schiefging.

## 1. Aufzeichnen

Öffne **Einstellungen → Problem melden** und tippe auf **1 Stunde aufzeichnen**. openHEMS hält dann alles fest: jede Anfrage an deine Geräte und jede Antwort, jeden gelesenen Wert, jede Entscheidung und jeden gesendeten Befehl. Die Aufzeichnung endet nach einer Stunde von selbst oder mit **Aufzeichnung beenden**.

## 2. Den Fehler nachstellen

Mach während der Aufzeichnung, was schiefgeht: Auto anstecken, Wärmepumpe starten, warten, bis der Speicher lädt. Merk dir die Uhrzeit.

## 3. Datei herunterladen

Tippe auf **Diagnosedatei herunterladen**. Du bekommst eine Datei, `openhems-diagnostics-<Datum>.json`. Darin stehen:

- die openHEMS-Version und das Betriebssystem,
- deine Konfiguration,
- deine Geräte: Hersteller, Modell, Firmware, was sie melden und ihre letzten Fehler,
- die aktuellen Messwerte und Hinweise,
- die Logs der letzten 24 Stunden.

Bevor die Datei entsteht, entfernt openHEMS Passwörter, Tokens, Schlüssel, Benutzernamen, E-Mail-Adressen, Fahrgestellnummern (VIN), Zählernummern und Straßenadressen und rundet den Standort auf etwa 10 km. Die Adressen der Geräte in deinem Heimnetz (etwa `192.168.1.20`) bleiben drin, weil sie Verbindungsprobleme oft erklären. Öffne die Datei in einem Texteditor, wenn du sie vor dem Senden prüfen willst.

## 4. Issue anlegen

Leg ein [neues Issue](https://github.com/frane/openhems/issues/new?template=bug.yml) an, füll das Formular aus und zieh die Datei hinein. Nenne das Gerät bitte genau (Hersteller, Modell, Firmware) und die Uhrzeit, zu der du den Fehler nachgestellt hast.

## Ohne die App

Wenn die App nicht startet, starte openHEMS im Terminal und lass alles mitschreiben:

```
openhems run --log openhems=trace 2> openhems.log
```

und häng `openhems.log` an. Der Geräteverkehr wird ohne Geheimnisse geschrieben, lies die Datei aber vor dem Teilen durch.

Zwei weitere Befehle helfen bei Geräten:

- `openhems probe <Gerät>` liest ein Gerät einmal und zeigt alles, was es meldet. Füg die Ausgabe ins Issue ein.
- `openhems report` schreibt einen Inbetriebnahmebericht aller Geräte als Markdown.
