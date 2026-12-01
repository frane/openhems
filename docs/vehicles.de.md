# Fahrzeuge

openHEMS plant das Laden mit dem Ladestand des Autos, wenn es ihn lesen kann. Ohne ihn plant es mit der Akkugröße und dem, was der Ladepunkt misst. Ein Fahrzeug legst du unter **Einstellungen → Fahrzeuge** an: Name, Akkugröße, Ladepunkt und woher seine Daten kommen.

## Woher die Fahrzeugdaten kommen

| Quelle | So fügst du sie hinzu |
| --- | --- |
| Cloud des Herstellers | **Einstellungen → Gerät hinzufügen**, nach der Marke suchen. Das Formular fragt, was die Marke braucht (siehe unten). |
| Der Ladepunkt (ISO 15118, OCPP) | Nichts zu tun: Das Fahrzeug nutzt die Werte des Ladepunkts. |
| Eine eigene Brücke | Nach der Brücke suchen: TeslaMate, Teslalogger, TeslaFi, psa_car_controller, mazda2mqtt, mz2mqtt, SAIC MQTT gateway, volvo2mqtt, phev2mqtt, ioBroker BMW, EVNotify, OVMS, Home Assistant. |
| Keine | Datenquelle leer lassen. |

Ein Auto, das seinen Ladestrom selbst einstellt (Tesla über die Fleet API mit Befehls-Proxy, Tessie oder TeslaBleHttpProxy), kann als Ladepunkt dienen, wenn es an einer Steckdose oder einer Wallbox ohne Schnittstelle lädt: **Einstellungen → Deine Geräte → Als Ladepunkt nutzen**.

## Anmeldung je Marke

| Marke | Was das Formular fragt |
| --- | --- |
| Renault, Dacia, Alpine | E-Mail und Passwort der App; Region als Sprach- und Ländercode (`de_DE`). |
| Volkswagen, Audi, SEAT, Cupra, Škoda (EU Data Act) | E-Mail und Passwort. Öffne einmal das EU-Data-Act-Portal des Konzerns im Browser, bestätige die Einwilligung und gib die Daten des Autos frei. Das Portal liefert etwa alle 15 Minuten neue Daten. |
| Škoda (MyŠkoda-App) | E-Mail und Passwort der App. |
| Škoda (öffentliche API) | API-Schlüssel aus dem Škoda-Entwicklerportal und die FIN. |
| Kia, Hyundai, Genesis | E-Mail und ein Refresh-Token. Die Anmeldeseite der Hersteller fragt nach einem Captcha; melde dich einmal im Browser an und kopiere das Refresh-Token, das die Anmeldung zurückgibt. Für Start und Stopp des Ladens brauchen neuere Autos die PIN. Hyundai in Australien: Region `au`. |
| Peugeot, Citroën, DS, Opel, Vauxhall | **Beim Konto anmelden** öffnet die Anmeldeseite des Herstellers. Der Browser endet auf einer Adresse, die mit `mymap://`, `mymacsdk://`, `mymdssdk://`, `mymopsdk://` oder `mymvxsdk://` beginnt; kopiere sie ins Formular. Region ist der Ländercode (`de`, `fr`, `gb`). |
| BMW, Mini | Lege im BMW- oder Mini-Kundenportal einen CarData-Client an, trage seine Client-ID ein, drücke **Beim Konto anmelden**, bestätige den Code im Browser und drücke dann **Adresse übernehmen**. |
| Mercedes-Benz, smart EQ | Ein Refresh-Token aus einer Anmeldung im Browser (die Anmeldung fragt nach einem Captcha). Region `EMEA`, `APAC` oder `NORAM`. |
| smart #1, #3, #5 | E-Mail und Passwort der Hello-smart-App. |
| Volvo | Eine Anwendung im Volvo-Entwicklerportal: Client-ID, Client-Secret, VCC-API-Schlüssel und ihre Weiterleitungsadresse. **Beim Konto anmelden**, dann die Adresse, auf der der Browser endet, ins Formular kopieren. |
| Polestar | Client-ID, Client-Secret und Konto-ID eines Polestar-Data-Portal-Clients. |
| Nissan | E-Mail und Passwort von NissanConnect. Leaf ab 2019 sowie Ariya oder Micra sind getrennte Einträge. Ein Leaf oder e-NV200 bis 2018 nutzt den Eintrag NissanConnect EV, mit Region `NE` (Europa), `NNA` (USA), `NCI` (Kanada), `NMA` (Australien) oder `NML` (Japan). Ist der letzte Bericht älter als 15 Minuten, fordert openHEMS beim Auto einen neuen an; das Auto antwortet innerhalb weniger Minuten. Laden lässt sich starten, aber nicht beenden. |
| Mazda 6e, CX-6e | E-Mail und Passwort der Mazda-App. Bei der ersten Anmeldung schickt Mazda einen Bestätigungscode per E-Mail. Trage ihn innerhalb von zehn Minuten unter **Einstellungen → Deine Geräte → Bearbeiten** als Bestätigungscode ein. Die Anmeldung kann die App auf dem Handy abmelden, daher eignet sich ein zweites Mazda-Konto, für das das Auto freigegeben ist. |
| Toyota, Lexus | E-Mail und Passwort von MyToyota oder Lexus Link (Europa). |
| Ford | Eine Anwendung für FordConnect Query: Client-ID, Client-Secret, Weiterleitungsadresse, dann **Beim Konto anmelden**. |
| MG | E-Mail, Passwort und FIN der iSMART-App; Region `au` für Australien. |
| Aiways, NIU, Zero | E-Mail und Passwort der App; bei NIU die Seriennummer des Rollers. |
| TRONITY | Client-ID und Secret einer TRONITY-Anwendung. |
| Tibber | In der Tibber-App verknüpfte Fahrzeuge: Client-ID, Secret und Weiterleitungsadresse eines Tibber-Data-API-Clients, dann **Beim Konto anmelden**. |
| Intelligent Octopus | E-Mail und Passwort von Octopus Energy Deutschland oder Italien. |
| Tesla | Client-ID und Refresh-Token der Fleet API; für Ladebefehle ein Befehls-Proxy. |

Tokens, die sich selbst erneuern, liegen in einer kleinen Datei neben der Datenbank, die nur openHEMS lesen kann.

## Wie oft

Clouds werden standardmäßig alle fünf Minuten gelesen (**Abfrage alle**). Manche Hersteller begrenzen die Abfragen oder wecken das Auto bei jeder; erhöhe den Abstand, wenn die App gesperrten Zugriff meldet. BMW CarData schickt Werte, sobald das Auto sie meldet, und wird über seine REST-Schnittstelle höchstens alle 30 Minuten gelesen.

## Wenn es nicht klappt

Drücke **Einstellungen → Problem melden → 1 Stunde aufzeichnen**, versuche es erneut und hänge die Diagnosedatei an die Meldung ([Problem melden](bug-reports.de.md)). Passwörter und Tokens sind daraus entfernt.
