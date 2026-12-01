# Lande

[English](countries.md) | [Deutsch](countries.de.md) | [Nederlands](countries.nl.md) | [Français](countries.fr.md) | [Italiano](countries.it.md) | [Español](countries.es.md) | [Português](countries.pt.md) | [Polski](countries.pl.md) | [Čeština](countries.cs.md) | [Svenska](countries.sv.md) | [Norsk](countries.nb.md) | **Dansk** | [Suomi](countries.fi.md)

Strøm fungerer forskelligt i hvert land: hvordan prisen er sammensat, hvad nettet tager betaling for, hvordan salg afregnes, hvilken grænseflade måleren har, og hvordan netselskabet kan gribe ind. Denne vejledning viser, hvordan du sætter openHEMS op i hvert land. Alt indstilles i appen under **Indstillinger**.

Begynd med **Land**, i opsætningen eller under Indstillinger. Det indstiller tidszone, valuta, markedsprisen i dit prisområde, afregningen af salg og strukturen for effektbetaling, hvor reglerne gælder for alle i landet eller regionen, og forvælger den sædvanlige målergrænseflade. Priser, gebyrer og beløb for effektbetaling varierer mellem elselskab og netselskab, så dem udfylder du selv. Afsnittene nedenfor siger, hvad skabelonen gør, og hvad der er tilbage.

Byggestenene er de samme overalt:

| Byggesten | Hvor i Indstillinger | Hvad den dækker |
|---|---|---|
| Elpris | Elpris | Fast pris, tidsafhængig, timepris (markedspris plus tillæg, nettarif, afgifter og moms) eller elselskabets slutpris, og priskilden |
| Salg | Elpris | Afregning, ingen afregning ved negative priser, omkostning pr. solgt kWh |
| Afregning | Elpris | Hver kWh når den flyder, nettoafregning (salg modregnes i køb i et forhold) eller nettofakturering (salg giver tilgodehavende, højst op til regningen, med valgfri udbetalt andel) |
| Effektbetaling | Effektbetaling | Pris pr. kW på månedens spids eller gennemsnit af de højeste spidser, trin efter spids, eller aftalt effekt, der også begrænser køb |
| Netselskab | Netselskab | Indfødningsgrænse, effekten der tillades under et styresignal, spærresignaler der holder enheder slukket |
| Måler | Tilføj måler | P1 (DSMR), HAN/DLMS (ukrypteret eller krypteret), SML, Linky TIC, D0 |

Tidsafhængige priser (tarif **Tidsafhængig**) og tidsafhængige nettariffer (med timepris) er rækker med egen pris: fra, til, hver dag eller kun man–fre eller weekend, hele året eller kun okt–mar eller apr–sep. Uden for alle rækker gælder prisen på andre tidspunkter.

## Belgien

- **Pris:** timeprisaftaler følger BE-day-ahead-prisen (Energy-Charts eller ENTSO-E, zone `BE`).
- **Effektbetaling (Flandern):** kapacitetstariffen tager en pris pr. kW og år på månedens højeste kvartersspids, mindst 2,5 kW. Vælg **Pris pr. kW spids**, pr. **År**, måleinterval **15 min**, mindst **2,5**. openHEMS undgår så nye månedsspidser, når de koster mere, end de sparer.
- **Salg:** indfødningsgebyret pr. kWh hører til **Omkostning ved salg**.
- **Måler:** den digitale måler har en P1-port, når netselskabet har aktiveret den. Tilføj den med **P1**.

## Danmark

- **Pris:** Energi Data Service, område `DK1` eller `DK2`.
- **Nettarif:** netselskabernes tidsafhængige tariffer med aftenspidsen er tidsvinduer for nettariffen.
- **Måler:** Kamstrup- og Aidon-målere sender krypterede DLMS-data på HAN-porten. Nøglen får du af netselskabet. Tilføj måleren med **HAN / DLMS** og nøglen.

## Estland, Letland, Litauen

- **Pris:** Elering, land `ee`, `lv` eller `lt`, eller Nord Pool.

## Finland

- **Pris:** Nord Pool (område `FI`) eller Elering (land `fi`).
- **Effektbetaling:** nogle netselskaber tager betaling for effekt. Vælg **Pris pr. kW spids** med dit netselskabs interval og antal spidser.
- **Måler:** mange målere af anden generation har en HAN-port med P1-lignende data. Tilføj dem med **P1**. Målere, der sender DLMS, tilføjes som **HAN / DLMS**.

## Frankrig

- **Pris:** Base- eller spids/lavlast-aftaler. Udfyld aftalens lavlasttimer som tidsvinduer.
- **Effektbetaling:** den abonnerede effekt (kVA) bestemmer fast afgift og hovedafbryder. Vælg **Aftalt effekt** med din effekt i kW. openHEMS holder huset under den, så afbryderen ikke slår fra.
- **Salg:** salg af overskud til fast pris hører under Salg.
- **Tempo:** vælg tariffen **Tempo (dagsfarver)** og udfyld de seks priser. Linky-måleren melder i historisk tilstand dagens og morgendagens farve, og openHEMS planlægger med prisen for hver dags farve. Dage, der endnu ikke er annonceret, tæller som blå.
- **Måler:** Linky-målerens TIC-udgang i historisk tilstand (1200 baud) eller standardtilstand (9600 baud). Tilføj den med **Linky TIC** og indstil baudraten for standardtilstand. Tempo- og EJP-registre aflæses.

## Holland

- **Pris:** timeprisaftaler følger NL-day-ahead-prisen (Energy-Charts eller ENTSO-E, zone `NL`), eller Tibber.
- **Afregning:** nettoafregningen (salderen) slutter 1. januar 2027. Vælg derefter **Hver kWh når den flyder**.
- **Salg:** elselskabernes omkostninger pr. solgt kWh hører til **Omkostning ved salg**.
- **Måler:** smartmålerens P1-port. Tilføj den med **P1**.

## Italien

- **Pris:** tidsbåndene F1, F2 og F3 er tidsvinduer. Timeprisaftaler følger den zonale day-ahead-pris (ENTSO-E, zonen for din region).
- **Effektbetaling:** den aftalte effekt med tolerance er **Aftalt effekt**. openHEMS holder huset under den.

## Norge

- **Pris:** Nord Pool, områderne `NO1` til `NO5`.
- **Effektbetaling:** kapacitetstrinnet afhænger af gennemsnittet af de tre højeste timespidser på forskellige dage i måneden. Vælg **Trin efter spids**, udfyld trinnene som `2=beløb; 5=beløb; 10=beløb; =beløb`, måleinterval **60 min**, gennemsnit af **3** spidser, **højst én spids pr. dag**.
- **Måler:** HAN-porten på Kaifa-, Aidon- og Kamstrup-målere, ukrypteret. Tilføj den med **HAN / DLMS** uden nøgle.
- **Ikke endnu:** statslige prisstøtteordninger.

## Polen

- **Pris:** G11 er en fast pris, G12 og G12w er tidsvinduer. Timeprisaftaler følger PL-day-ahead-prisen.
- **Afregning:** prosumere siden april 2022 har nettofakturering. Salg værdisættes til markedsprisen RCE: vælg **PSE RCE (PL)** som priskilde og salg **Timepris**, afregning **Nettofakturering (tilgodehavende)**, pr. **År**, udbetaling **0,2**. Ældre prosumere har nettoafregning med forholdet 0,8 (op til 10 kW) eller 0,7 (derover): vælg **Nettoafregning** med det forhold, pr. **År**.

## Portugal

- **Pris:** tidscyklusserne (bi-horário, tri-horário) er tidsvinduer. Timeprisaftaler følger PT-day-ahead-prisen (ENTSO-E, zone `PT`).
- **Effektbetaling:** den aftalte effekt er **Aftalt effekt**.

## Schweiz

- **Pris:** timepristariffer fra EKZ (tarifnavn, f.eks. `400D`) og Groupe E.
- **Fjernstyring:** elselskaber kan spærre varmepumper og varmtvandsbeholdere nogle timer om dagen. Forbind modtagerens kontakt til en indgang og udfyld den under Netselskab som **Spærresignal** med de enheder, den spærrer. openHEMS holder dem slukket, så længe signalet er aktivt.

## Spanien

- **Pris:** PVPC fra REE (ESIOS, token kræves) som elselskabets slutpris. Perioderne i tariffen 2.0TD er tidsvinduer.
- **Effektbetaling:** aftalt effekt, forskellig for spids og lavlast. Vælg **Aftalt effekt** med effekt og tider for hovedperioden (P1, man–fre 08:00 til 00:00), derefter **Anden blok** med effekten for lavlastperioden.
- **Afregning:** den forenklede kompensation modregner salg hver måned i energiomkostningen og udbetaler intet derudover. Vælg **Nettofakturering (tilgodehavende)**, pr. **Måned**, udbetaling **0**.

## Sverige

- **Pris:** Nord Pool, områderne `SE1` til `SE4`.
- **Effektbetaling:** netselskaber med effekttarif tager betaling for gennemsnittet af månedens højeste timespidser, nogle kun på hverdage i dagtimerne om vinteren. Vælg **Pris pr. kW spids**, interval **60 min**, antal spidser og **højst én spids pr. dag**, som dit netselskab gør. Udfyld de timer, der tæller, under **Kun på disse tider**, for eksempel 07:00 til 21:00, man–fre, okt–mar.
- **Måler:** HAN-porten er P1. Tilføj den med **P1**.

## Tjekkiet

- **Pris:** høj- og lavtarif efter HDO-tider. Udfyld lavtariftimerne for din HDO-kode som tidsvinduer. Timeprisaftaler følger CZ-day-ahead-prisen (Energy-Charts eller ENTSO-E, zone `CZ`).
- **Faste gebyrer:** gebyret for hovedsikringens størrelse er et fast månedsbeløb.
- **HDO-relæ:** når HDO-modtagerens relæ spærrer opvarmningen uden for lavtariffen, forbind dets kontakt til en indgang og udfyld den under Netselskab som **Spærresignal** med de enheder, der skal holdes slukket. Selve lavtariftimerne indtastes som tidsvinduer.

## Tyskland

- **Pris:** timepristariffer følger DE-LU-day-ahead-prisen. Kilder: Energy-Charts, aWATTar (land `de`), ENTSO-E, eller slutprisen fra Tibber, Octopus eller Nomos.
- **Nettarif:** tidsafhængige nettariffer efter §14a (modul 3) er tidsvinduer for nettariffen.
- **Netselskab:** styrbare enheder efter §14a EnWG får grænser fra en styreboks via EEBUS eller en relækontakt. Indstil effekten, der tillades under signalet, under Netselskab. Indfødningstrin fra en fjernstyringsmodtager (0/30/60 %) understøttes.
- **Måler:** smartmålere via SML på den optiske grænseflade, ældre målere via D0.

## Østrig

- **Pris:** timepristariffer følger AT-day-ahead-prisen. Kilder: aWATTar (land `at`), smartENERGY, Energy-Charts eller ENTSO-E (zone `AT`).
- **Måler:** smartmålerens kundegrænseflade sender krypterede DLMS-data via M-Bus. Bed netselskabet om nøglen og tilføj måleren med **HAN / DLMS** og nøglen.
- **Fjernstyring:** et spærresignal for varmepumper eller varmtvandsbeholdere indtastes under Netselskab som **Spærresignal**.
- **Netselskab:** indfødningsgrænser fra tilslutningsaftalen hører under Netselskab.

## Mangler dit land?

De fleste lande passer i byggestenene ovenfor. Hvis dit har brug for noget, de ikke kan udtrykke, [åbn en issue](https://github.com/frane/openhems/issues) og beskriv, hvordan din tarif, dine nettariffer og din måler fungerer.
