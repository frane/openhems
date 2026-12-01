# Landen

[English](countries.md) | [Deutsch](countries.de.md) | **Nederlands** | [Français](countries.fr.md) | [Italiano](countries.it.md) | [Español](countries.es.md) | [Português](countries.pt.md) | [Polski](countries.pl.md) | [Čeština](countries.cs.md) | [Svenska](countries.sv.md) | [Norsk](countries.nb.md) | [Dansk](countries.da.md) | [Suomi](countries.fi.md)

Elektriciteit werkt in elk land anders: hoe de prijs is opgebouwd, waarvoor het net rekent, hoe teruglevering wordt verrekend, welke meterinterface het huis heeft en hoe de netbeheerder kan ingrijpen. Deze handleiding laat zien hoe je openHEMS per land instelt. Alles stel je in de app in onder **Instellingen**.

Begin met **Land**, in de installatie of onder Instellingen. Het stelt tijdzone, valuta, de marktprijs van je biedzone, de verrekening van teruglevering en de structuur van capaciteitskosten in waar de regels voor iedereen in het land of de regio gelden, en kiest de gebruikelijke meterinterface vooraf. Prijzen, kosten en de bedragen van capaciteitskosten verschillen per leverancier en netbeheerder, die vul je zelf in. De paragrafen hieronder zeggen wat het sjabloon doet en wat overblijft.

De bouwstenen zijn overal dezelfde:

| Bouwsteen | Waar in Instellingen | Wat het dekt |
|---|---|---|
| Stroomprijs | Stroomprijs | Vaste prijs, dag/nacht, dynamisch (marktprijs plus opslag, netbeheerkosten, heffingen en btw) of de eindprijs van de leverancier, en de prijsbron |
| Teruglevering | Stroomprijs | Vergoeding, geen vergoeding bij negatieve prijzen, kosten per teruggeleverde kWh |
| Verrekening | Stroomprijs | Elke kWh wanneer hij stroomt, salderen (teruglevering verrekent afname in een verhouding) of net billing (teruglevering levert tegoed op, begrensd tot de rekening, met optioneel uitbetaald deel) |
| Capaciteitskosten | Capaciteitskosten | Prijs per kW op de maandpiek of op het gemiddelde van de hoogste pieken, staffel naar piek, of gecontracteerd vermogen dat ook de afname begrenst |
| Netbeheerder | Netbeheerder | Terugleverlimiet, het toegestane vermogen tijdens een stuursignaal, blokkeersignalen die apparaten uit houden |
| Meter | Meter toevoegen | P1 (DSMR), HAN/DLMS (onversleuteld of versleuteld), SML, Linky TIC, D0 |

Dag/nachtprijzen (tarief **Dag/nacht**) en tijdsafhankelijke netbeheerkosten (bij een dynamisch contract) zijn rijen met een eigen prijs: van, tot, elke dag of alleen ma–vr of in het weekend, het hele jaar of alleen okt–mrt of apr–sep. Buiten alle rijen geldt de prijs op andere tijden.

## België

- **Prijs:** dynamische contracten volgen de BE-day-aheadprijs (Energy-Charts of ENTSO-E, zone `BE`).
- **Capaciteitskosten (Vlaanderen):** het capaciteitstarief rekent een prijs per kW en jaar op de hoogste kwartierpiek van elke maand, minstens 2,5 kW. Kies **Prijs per kW piek**, per **Jaar**, meetinterval **15 min**, minimaal **2,5**. openHEMS vermijdt dan nieuwe maandpieken als die meer kosten dan ze opleveren.
- **Teruglevering:** het injectietarief per kWh hoort in **Terugleverkosten**.
- **Meter:** de digitale meter heeft een P1-poort zodra de netbeheerder hem activeert. Voeg hem toe met **P1**.

## Denemarken

- **Prijs:** Energi Data Service, gebied `DK1` of `DK2`.
- **Netbeheerkosten:** de tijdsafhankelijke tarieven van de netbedrijven, met de avondpiek, zijn tijdvakken bij de netbeheerkosten.
- **Meter:** Kamstrup- en Aidon-meters sturen versleutelde DLMS-gegevens via de HAN-poort. De sleutel krijg je van het netbedrijf. Voeg de meter toe met **HAN / DLMS** en de sleutel.

## Duitsland

- **Prijs:** dynamische tarieven volgen de DE-LU-day-aheadprijs. Bronnen: Energy-Charts, aWATTar (land `de`), ENTSO-E, of de eindprijs van Tibber, Octopus of Nomos.
- **Netbeheerkosten:** tijdsafhankelijke netbeheerkosten volgens §14a (module 3) zijn tijdvakken bij de netbeheerkosten.
- **Netbeheerder:** stuurbare apparaten volgens §14a EnWG krijgen limieten van een stuurkast via EEBUS of een relaiscontact. Stel het toegestane vermogen tijdens het signaal in onder Netbeheerder. Terugleverstappen van een rimpelspanningsontvanger (0/30/60 %) worden ondersteund.
- **Meter:** slimme meters via SML op de optische info-interface, oudere meters via D0.

## Estland, Letland, Litouwen

- **Prijs:** Elering, land `ee`, `lv` of `lt`, of Nord Pool.

## Finland

- **Prijs:** Nord Pool (gebied `FI`) of Elering (land `fi`).
- **Capaciteitskosten:** sommige netbedrijven rekenen voor vermogen. Kies **Prijs per kW piek** met het interval en het aantal pieken van je netbedrijf.
- **Meter:** veel meters van de tweede generatie hebben een HAN-poort met P1-achtige gegevens. Voeg ze toe met **P1**. Meters die DLMS sturen gaan erin als **HAN / DLMS**.

## Frankrijk

- **Prijs:** Base- of piek/dalcontracten. Vul de daluren van je contract in als tijdvakken.
- **Capaciteitskosten:** het afgenomen vermogen (kVA) bepaalt het vaste tarief en de hoofdschakelaar. Kies **Gecontracteerd vermogen** met je vermogen in kW. openHEMS houdt het huis eronder zodat de schakelaar niet uitvalt.
- **Teruglevering:** verkoop van het overschot tegen een vaste prijs hoort onder Teruglevering.
- **Tempo:** kies het tarief **Tempo (dagkleuren)** en vul de zes prijzen in. De Linky-meter meldt in historische modus de kleur van vandaag en morgen, en openHEMS plant met de prijs van de kleur van elke dag. Dagen die nog niet zijn aangekondigd tellen als blauw.
- **Meter:** de TIC-uitgang van de Linky-meter in historische modus (1200 baud) of standaardmodus (9600 baud). Voeg hem toe met **Linky TIC** en stel voor de standaardmodus de baudrate in. Tempo- en EJP-telwerken worden gelezen.

## Italië

- **Prijs:** de tijdsbanden F1, F2 en F3 zijn tijdvakken. Dynamische contracten volgen de zonale day-aheadprijs (ENTSO-E, zone van je regio).
- **Capaciteitskosten:** het vastgelegde vermogen met zijn tolerantie is **Gecontracteerd vermogen**. openHEMS houdt het huis eronder.

## Nederland

- **Prijs:** dynamische contracten volgen de NL-day-aheadprijs (Energy-Charts of ENTSO-E, zone `NL`), of Tibber.
- **Verrekening:** salderen stopt op 1 januari 2027. Kies vanaf dan **Elke kWh wanneer hij stroomt**.
- **Teruglevering:** terugleverkosten van leveranciers per kWh horen in **Terugleverkosten**.
- **Meter:** de P1-poort van de slimme meter. Voeg hem toe met **P1**.

## Noorwegen

- **Prijs:** Nord Pool, gebieden `NO1` tot `NO5`.
- **Capaciteitskosten:** de capaciteitstrap hangt af van het gemiddelde van de drie hoogste uurpieken op verschillende dagen van de maand. Kies **Staffel naar piek**, vul de trappen in als `2=bedrag; 5=bedrag; 10=bedrag; =bedrag`, meetinterval **60 min**, gemiddelde van **3** pieken, **hoogstens één piek per dag**.
- **Meter:** de HAN-poort van Kaifa-, Aidon- en Kamstrup-meters, onversleuteld. Voeg hem toe met **HAN / DLMS** zonder sleutel.
- **Nog niet:** prijssteun van de overheid.

## Oostenrijk

- **Prijs:** dynamische tarieven volgen de AT-day-aheadprijs. Bronnen: aWATTar (land `at`), smartENERGY, Energy-Charts of ENTSO-E (zone `AT`).
- **Meter:** de klantinterface van de slimme meter stuurt versleutelde DLMS-gegevens via M-Bus. Vraag je netbeheerder om de sleutel en voeg de meter toe met **HAN / DLMS** en de sleutel.
- **Rimpelsignaal:** een blokkeersignaal voor warmtepompen of boilers hoort onder Netbeheerder als **Blokkeersignaal**.
- **Netbeheerder:** terugleverlimieten uit het aansluitcontract horen onder Netbeheerder.

## Polen

- **Prijs:** G11 is een vaste prijs, G12 en G12w zijn tijdvakken. Dynamische contracten volgen de PL-day-aheadprijs.
- **Verrekening:** prosumenten sinds april 2022 vallen onder net billing. Teruglevering wordt gewaardeerd tegen de marktprijs RCE: kies **PSE RCE (PL)** als prijsbron en teruglevering **Dynamisch**, verrekening **Net billing (tegoed)**, per **Jaar**, uitbetaling **0,2**. Oudere prosumenten salderen met een verhouding van 0,8 (tot 10 kW) of 0,7 (daarboven): kies **Salderen** met die verhouding, per **Jaar**.

## Portugal

- **Prijs:** de tijdcycli (bi-horário, tri-horário) zijn tijdvakken. Dynamische contracten volgen de PT-day-aheadprijs (ENTSO-E, zone `PT`).
- **Capaciteitskosten:** het gecontracteerde vermogen is **Gecontracteerd vermogen**.

## Spanje

- **Prijs:** PVPC van REE (ESIOS, token nodig) als eindprijs van de leverancier. De periodes van het tarief 2.0TD zijn tijdvakken.
- **Capaciteitskosten:** gecontracteerd vermogen, verschillend voor piek- en dalperiode. Kies **Gecontracteerd vermogen** met vermogen en uren van de hoofdperiode (P1, ma–vr 08:00 tot 00:00), dan **Tweede blok** met het vermogen van de dalperiode.
- **Verrekening:** de vereenvoudigde compensatie verrekent teruglevering elke maand met de energiekosten en betaalt daarboven niets uit. Kies **Net billing (tegoed)**, per **Maand**, uitbetaling **0**.

## Tsjechië

- **Prijs:** hoog en laag tarief volgens HDO-tijden. Vul de laagtariefuren van je HDO-code in als tijdvakken. Dynamische contracten volgen de CZ-day-aheadprijs (Energy-Charts of ENTSO-E, zone `CZ`).
- **Vaste kosten:** het tarief voor de grootte van de hoofdzekering is een vast maandbedrag.
- **HDO-relais:** als het relais van de HDO-ontvanger de verwarming buiten het laagtarief blokkeert, sluit je het contact aan op een ingang en voer je het onder Netbeheerder in als **Blokkeersignaal**, met de apparaten die uit moeten blijven. De laagtariefuren zelf gaan erin als tijdvakken.

## Zweden

- **Prijs:** Nord Pool, gebieden `SE1` tot `SE4`.
- **Capaciteitskosten:** netbedrijven met een vermogenstarief rekenen het gemiddelde van de hoogste uurpieken van de maand, sommige alleen op werkdagen overdag in de winter. Kies **Prijs per kW piek**, interval **60 min**, het aantal pieken en **hoogstens één piek per dag** zoals je netbedrijf het doet. Vul de uren die meetellen in onder **Alleen op deze tijden**, bijvoorbeeld 07:00 tot 21:00, ma–vr, okt–mrt.
- **Meter:** de HAN-poort is P1. Voeg hem toe met **P1**.

## Zwitserland

- **Prijs:** dynamische tarieven van EKZ (tariefnaam, bijv. `400D`) en Groupe E.
- **Rimpelsignaal:** energiebedrijven kunnen warmtepompen en boilers enkele uren per dag blokkeren. Sluit het contact van de ontvanger aan op een ingang en voer het onder Netbeheerder in als **Blokkeersignaal** met de apparaten die het blokkeert. openHEMS houdt ze uit zolang het signaal actief is.

## Ontbreekt jouw land?

De meeste landen passen in de bouwstenen hierboven. Als het jouwe iets nodig heeft dat ze niet kunnen uitdrukken, [open een issue](https://github.com/frane/openhems/issues) en beschrijf hoe tarief, netkosten en meter bij jou werken.
