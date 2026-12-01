# Land

[English](countries.md) | [Deutsch](countries.de.md) | [Nederlands](countries.nl.md) | [Français](countries.fr.md) | [Italiano](countries.it.md) | [Español](countries.es.md) | [Português](countries.pt.md) | [Polski](countries.pl.md) | [Čeština](countries.cs.md) | [Svenska](countries.sv.md) | **Norsk** | [Dansk](countries.da.md) | [Suomi](countries.fi.md)

Strøm fungerer forskjellig i hvert land: hvordan prisen er satt sammen, hva nettet tar betalt for, hvordan salg avregnes, hvilket grensesnitt måleren har og hvordan nettselskapet kan gripe inn. Denne veiledningen viser hvordan du setter opp OpenHEMS for hvert land. Alt stilles inn i appen under **Innstillinger**.

Begynn med **Land**, i oppsettet eller under Innstillinger. Det stiller inn tidssone, valuta, markedsprisen i prisområdet ditt, avregningen av salg og strukturen for effektledd der reglene gjelder alle i landet eller regionen, og forhåndsvelger det vanlige målergrensesnittet. Priser, gebyrer og beløp for effektledd varierer mellom strømleverandør og nettselskap, så dem fyller du inn selv. Avsnittene under sier hva malen gjør og hva som gjenstår.

Byggeklossene er de samme overalt:

| Byggekloss | Hvor i Innstillinger | Hva den dekker |
|---|---|---|
| Strømpris | Strømpris | Fastpris, tidsavhengig, spotpris (markedspris pluss påslag, nettleie, avgifter og mva.) eller leverandørens sluttpris, og priskilden |
| Salg | Strømpris | Godtgjørelse, ingen godtgjørelse ved negative priser, kostnad per solgt kWh |
| Avregning | Strømpris | Hver kWh når den flyter, nettomåling (salg motregnes mot kjøp i et forhold) eller nettofakturering (salg gir kreditt, begrenset til regningen, med valgfri utbetalt andel) |
| Effektledd | Effektledd | Pris per kW på månedens topp eller snitt av de høyeste toppene, trinn etter topp, eller avtalt effekt som også begrenser kjøp |
| Nettselskap | Nettselskap | Innmatingsgrense, effekten som tillates under et styresignal, sperresignaler som holder enheter av |
| Måler | Legg til måler | P1 (DSMR), HAN/DLMS (ukryptert eller kryptert), SML, Linky TIC, D0 |

Tidsavhengige priser (tariff **Tidsavhengig**) og tidsavhengig nettleie (med spotpris) er rader med egen pris: fra, til, hver dag eller bare man–fre eller helg, hele året eller bare okt–mar eller apr–sep. Utenfor alle rader gjelder prisen til andre tider.

## Belgia

- **Pris:** spotprisavtaler følger BE-day-ahead-prisen (Energy-Charts eller ENTSO-E, sone `BE`).
- **Effektledd (Flandern):** kapasitetstariffen tar en pris per kW og år på månedens høyeste kvartertopp, minst 2,5 kW. Velg **Pris per kW topp**, per **År**, måleintervall **15 min**, minst **2,5**. OpenHEMS unngår da nye månedstopper når de koster mer enn de sparer.
- **Salg:** innmatingsgebyret per kWh hører til **Kostnad for salg**.
- **Måler:** den digitale måleren har en P1-port når nettselskapet har aktivert den. Legg den til med **P1**.

## Danmark

- **Pris:** Energi Data Service, område `DK1` eller `DK2`.
- **Nettleie:** nettselskapenes tidstariffer med kveldstopp er tidsvinduer for nettleien.
- **Måler:** Kamstrup- og Aidon-målere sender kryptert DLMS-data på HAN-porten. Nøkkelen får du av nettselskapet. Legg til måleren med **HAN / DLMS** og nøkkelen.

## Estland, Latvia, Litauen

- **Pris:** Elering, land `ee`, `lv` eller `lt`, eller Nord Pool.

## Finland

- **Pris:** Nord Pool (område `FI`) eller Elering (land `fi`).
- **Effektledd:** noen nettselskaper tar betalt for effekt. Velg **Pris per kW topp** med nettselskapets intervall og antall topper.
- **Måler:** mange målere av andre generasjon har en HAN-port med P1-lignende data. Legg dem til med **P1**. Målere som sender DLMS legges til som **HAN / DLMS**.

## Frankrike

- **Pris:** Base- eller høy/lavlast-avtaler. Fyll inn avtalens lavlasttimer som tidsvinduer.
- **Effektledd:** abonnert effekt (kVA) bestemmer fastledd og hovedsikring. Velg **Avtalt effekt** med effekten din i kW. OpenHEMS holder huset under den slik at sikringen ikke løser ut.
- **Salg:** salg av overskudd til fast pris hører under Salg.
- **Tempo:** velg tariffen **Tempo (dagfarger)** og fyll inn de seks prisene. Linky-måleren melder i historisk modus dagens og morgendagens farge, og OpenHEMS planlegger med prisen for fargen hver dag. Dager som ikke er annonsert ennå teller som blå.
- **Måler:** Linky-målerens TIC-utgang i historisk modus (1200 baud) eller standardmodus (9600 baud). Legg den til med **Linky TIC** og still inn baudraten for standardmodus. Tempo- og EJP-registre leses.

## Italia

- **Pris:** tidsbåndene F1, F2 og F3 er tidsvinduer. Spotprisavtaler følger den sonevise day-ahead-prisen (ENTSO-E, sonen for regionen din).
- **Effektledd:** avtalt effekt med toleranse er **Avtalt effekt**. OpenHEMS holder huset under den.

## Nederland

- **Pris:** spotprisavtaler følger NL-day-ahead-prisen (Energy-Charts eller ENTSO-E, sone `NL`), eller Tibber.
- **Avregning:** nettomålingen (salderen) avsluttes 1. januar 2027. Velg deretter **Hver kWh når den flyter**.
- **Salg:** leverandørenes kostnader per solgt kWh hører til **Kostnad for salg**.
- **Måler:** P1-porten på smartmåleren. Legg den til med **P1**.

## Norge

- **Pris:** Nord Pool, områdene `NO1` til `NO5`.
- **Effektledd:** kapasitetstrinnet bestemmes av snittet av de tre høyeste timetoppene på ulike dager i måneden. Velg **Trinn etter topp**, fyll inn trinnene som `2=beløp; 5=beløp; 10=beløp; =beløp`, måleintervall **60 min**, snitt av **3** topper, **høyst én topp per dag**.
- **Måler:** HAN-porten på Kaifa-, Aidon- og Kamstrup-målere, ukryptert. Legg den til med **HAN / DLMS** uten nøkkel.
- **Ikke ennå:** statlige prisstøtteordninger.

## Polen

- **Pris:** G11 er fastpris, G12 og G12w er tidsvinduer. Spotprisavtaler følger PL-day-ahead-prisen.
- **Avregning:** plusskunder siden april 2022 har nettofakturering. Salg verdsettes til markedsprisen RCE: velg **PSE RCE (PL)** som priskilde og salg **Spotpris**, avregning **Nettofakturering (kreditt)**, per **År**, utbetaling **0,2**. Eldre plusskunder har nettomåling med forholdet 0,8 (opptil 10 kW) eller 0,7 (over): velg **Nettomåling** med det forholdet, per **År**.

## Portugal

- **Pris:** tidssyklusene (bi-horário, tri-horário) er tidsvinduer. Spotprisavtaler følger PT-day-ahead-prisen (ENTSO-E, sone `PT`).
- **Effektledd:** den avtalte effekten er **Avtalt effekt**.

## Sveits

- **Pris:** spotpristariffer fra EKZ (tariffnavn, f.eks. `400D`) og Groupe E.
- **Fjernstyring:** energiselskaper kan sperre varmepumper og varmtvannsberedere noen timer om dagen. Koble mottakerens kontakt til en inngang og fyll den inn under Nettselskap som **Sperresignal** med enhetene den sperrer. OpenHEMS holder dem av så lenge signalet er aktivt.

## Spania

- **Pris:** PVPC fra REE (ESIOS, token kreves) som leverandørens sluttpris. Periodene i tariffen 2.0TD er tidsvinduer.
- **Effektledd:** avtalt effekt, ulik for høylast og lavlast. Velg **Avtalt effekt** med effekt og tider for hovedperioden (P1, man–fre 08:00 til 00:00), deretter **Andre blokk** med effekten for lavlastperioden.
- **Avregning:** den forenklede kompensasjonen motregner salg hver måned mot energikostnaden og betaler ikke ut mer. Velg **Nettofakturering (kreditt)**, per **Måned**, utbetaling **0**.

## Sverige

- **Pris:** Nord Pool, områdene `SE1` til `SE4`.
- **Effektledd:** nettselskaper med effekttariff tar betalt for snittet av månedens høyeste timetopper, noen bare hverdager på dagtid om vinteren. Velg **Pris per kW topp**, intervall **60 min**, antall topper og **høyst én topp per dag** slik nettselskapet gjør. Fyll inn timene som teller under **Bare på disse tidene**, for eksempel 07:00 til 21:00, man–fre, okt–mar.
- **Måler:** HAN-porten er P1. Legg den til med **P1**.

## Tsjekkia

- **Pris:** høy- og lavtariff etter HDO-tider. Fyll inn lavtarifftimene for HDO-koden din som tidsvinduer. Spotprisavtaler følger CZ-day-ahead-prisen (Energy-Charts eller ENTSO-E, sone `CZ`).
- **Faste gebyrer:** gebyret for størrelsen på hovedsikringen er et fast månedsbeløp.
- **HDO-relé:** når reléet i HDO-mottakeren sperrer oppvarmingen utenfor lavtariffen, koble kontakten til en inngang og fyll den inn under Nettselskap som **Sperresignal** med enhetene som skal holdes av. Selve lavtarifftimene legges inn som tidsvinduer.

## Tyskland

- **Pris:** spotpristariffer følger DE-LU-day-ahead-prisen. Kilder: Energy-Charts, aWATTar (land `de`), ENTSO-E, eller sluttprisen fra Tibber, Octopus eller Nomos.
- **Nettleie:** tidsavhengig nettleie etter §14a (modul 3) er tidsvinduer for nettleien.
- **Nettselskap:** styrbare enheter etter §14a EnWG får grenser fra en styreboks via EEBUS eller en relékontakt. Still inn effekten som tillates under signalet under Nettselskap. Innmatingstrinn fra en fjernstyringsmottaker (0/30/60 %) støttes.
- **Måler:** smartmålere via SML på det optiske grensesnittet, eldre målere via D0.

## Østerrike

- **Pris:** spotpristariffer følger AT-day-ahead-prisen. Kilder: aWATTar (land `at`), smartENERGY, Energy-Charts eller ENTSO-E (sone `AT`).
- **Måler:** smartmålerens kundegrensesnitt sender kryptert DLMS-data via M-Bus. Be nettselskapet om nøkkelen og legg til måleren med **HAN / DLMS** og nøkkelen.
- **Fjernstyring:** et sperresignal for varmepumper eller varmtvannsberedere legges inn under Nettselskap som **Sperresignal**.
- **Nettselskap:** innmatingsgrenser fra tilknytningsavtalen hører under Nettselskap.

## Mangler landet ditt?

De fleste land passer i byggeklossene over. Hvis ditt trenger noe de ikke kan uttrykke, [åpne en issue](https://github.com/frane/openhems/issues) og beskriv hvordan tariffen, nettleien og måleren din fungerer.
