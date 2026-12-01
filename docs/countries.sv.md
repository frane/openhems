# Länder

[English](countries.md) | [Deutsch](countries.de.md) | [Nederlands](countries.nl.md) | [Français](countries.fr.md) | [Italiano](countries.it.md) | [Español](countries.es.md) | [Português](countries.pt.md) | [Polski](countries.pl.md) | [Čeština](countries.cs.md) | **Svenska** | [Norsk](countries.nb.md) | [Dansk](countries.da.md) | [Suomi](countries.fi.md)

El fungerar olika i varje land: hur priset är uppbyggt, vad nätet tar betalt för, hur såld el avräknas, vilket gränssnitt elmätaren har och hur nätägaren kan gripa in. Den här guiden visar hur du ställer in openHEMS för varje land. Allt ställs in i appen under **Inställningar**.

Börja med **Land**, i installationen eller under Inställningar. Det ställer in tidszon, valuta, marknadspriset i ditt elområde, avräkningen av såld el och strukturen för effektavgifter där reglerna gäller alla i landet eller regionen, och förväljer det vanliga mätargränssnittet. Priser, avgifter och belopp för effektavgifter skiljer sig mellan elhandlare och nätägare, så dem fyller du i själv. Avsnitten nedan säger vad mallen gör och vad som återstår.

Byggstenarna är desamma överallt:

| Byggsten | Var i Inställningar | Vad den täcker |
|---|---|---|
| Elpris | Elpris | Fast pris, tidstariff, timpris (spotpris plus påslag, nätavgift, skatter och moms) eller elhandlarens slutpris, och priskällan |
| Såld el | Elpris | Ersättning, ingen ersättning vid negativa priser, kostnad per såld kWh |
| Avräkning | Elpris | Varje kWh när den flödar, nettodebitering (såld el kvittas mot köpt i ett förhållande) eller nettofakturering (såld el ger tillgodo, högst upp till fakturan, med valfri utbetald andel) |
| Effektavgifter | Effektavgifter | Pris per kW på månadens topp eller medel av de högsta topparna, steg efter topp, eller avtalad effekt som också begränsar köpt el |
| Nätägare | Nätägare | Inmatningsgräns, effekten som tillåts under en styrsignal, spärrsignaler som håller enheter avstängda |
| Elmätare | Lägg till elmätare | P1 (DSMR), HAN/DLMS (okrypterad eller krypterad), SML, Linky TIC, D0 |

Tidstariffer (tariff **Tidstariff**) och tidsberoende nätavgifter (med timpris) är rader med eget pris: från, till, varje dag eller bara mån–fre eller helger, hela året eller bara okt–mar eller apr–sep. Utanför alla rader gäller priset övriga tider.

## Belgien

- **Pris:** timprisavtal följer BE-dagen-före-priset (Energy-Charts eller ENTSO-E, zon `BE`).
- **Effektavgifter (Flandern):** kapacitetstariffen tar ett pris per kW och år på månadens högsta kvartstopp, minst 2,5 kW. Välj **Pris per kW topp**, per **År**, mätintervall **15 min**, minst **2,5**. openHEMS undviker då nya månadstoppar när de kostar mer än de sparar.
- **Såld el:** inmatningsavgiften per kWh hör till **Kostnad för såld el**.
- **Elmätare:** den digitala mätaren har en P1-port när nätägaren aktiverat den. Lägg till den med **P1**.

## Danmark

- **Pris:** Energi Data Service, område `DK1` eller `DK2`.
- **Nätavgifter:** nätbolagens tidstariffer med kvällstopp är tidsfönster för nätavgiften.
- **Elmätare:** Kamstrup- och Aidon-mätare skickar krypterad DLMS-data på HAN-porten. Nyckeln får du av nätbolaget. Lägg till mätaren med **HAN / DLMS** och nyckeln.

## Estland, Lettland, Litauen

- **Pris:** Elering, land `ee`, `lv` eller `lt`, eller Nord Pool.

## Finland

- **Pris:** Nord Pool (område `FI`) eller Elering (land `fi`).
- **Effektavgifter:** vissa nätbolag tar betalt för effekt. Välj **Pris per kW topp** med ditt nätbolags intervall och antal toppar.
- **Elmätare:** många mätare av andra generationen har en HAN-port med P1-liknande data. Lägg till dem med **P1**. Mätare som skickar DLMS läggs till som **HAN / DLMS**.

## Frankrike

- **Pris:** Base- eller hög/låglastavtal. Fyll i avtalets låglasttimmar som tidsfönster.
- **Effektavgifter:** den abonnerade effekten (kVA) styr fast avgift och huvudbrytare. Välj **Avtalad effekt** med din effekt i kW. openHEMS håller huset under den så att brytaren inte löser ut.
- **Såld el:** försäljning av överskott till fast pris hör till Såld el.
- **Tempo:** välj tariffen **Tempo (dagsfärger)** och fyll i de sex priserna. Linky-mätaren meddelar i historiskt läge dagens och morgondagens färg, och openHEMS planerar med priset för varje dags färg. Dagar som ännu inte annonserats räknas som blå.
- **Elmätare:** Linky-mätarens TIC-utgång i historiskt läge (1200 baud) eller standardläge (9600 baud). Lägg till den med **Linky TIC** och ställ in baudhastigheten för standardläget. Tempo- och EJP-register läses.

## Italien

- **Pris:** tidsbanden F1, F2 och F3 är tidsfönster. Timprisavtal följer det zonala dagen-före-priset (ENTSO-E, zonen för din region).
- **Effektavgifter:** den avtalade effekten med tolerans är **Avtalad effekt**. openHEMS håller huset under den.

## Nederländerna

- **Pris:** timprisavtal följer NL-dagen-före-priset (Energy-Charts eller ENTSO-E, zon `NL`), eller Tibber.
- **Avräkning:** nettodebiteringen (salderen) upphör den 1 januari 2027. Välj därefter **Varje kWh när den flödar**.
- **Såld el:** elhandlarnas avgifter per såld kWh hör till **Kostnad för såld el**.
- **Elmätare:** smarta mätarens P1-port. Lägg till den med **P1**.

## Norge

- **Pris:** Nord Pool, områden `NO1` till `NO5`.
- **Effektavgifter:** kapacitetssteget bestäms av medel av de tre högsta timtopparna på olika dagar i månaden. Välj **Steg efter topp**, fyll i stegen som `2=belopp; 5=belopp; 10=belopp; =belopp`, mätintervall **60 min**, medel av **3** toppar, **högst en topp per dag**.
- **Elmätare:** HAN-porten på Kaifa-, Aidon- och Kamstrup-mätare, okrypterad. Lägg till den med **HAN / DLMS** utan nyckel.
- **Inte än:** statliga prisstöd.

## Polen

- **Pris:** G11 är ett fast pris, G12 och G12w är tidsfönster. Timprisavtal följer PL-dagen-före-priset.
- **Avräkning:** prosumenter sedan april 2022 har nettofakturering. Såld el värderas till marknadspriset RCE: välj **PSE RCE (PL)** som priskälla och såld el **Timpris**, avräkning **Nettofakturering (tillgodo)**, per **År**, utbetalning **0,2**. Äldre prosumenter har nettodebitering med förhållandet 0,8 (upp till 10 kW) eller 0,7 (över): välj **Nettodebitering** med det förhållandet, per **År**.

## Portugal

- **Pris:** tidscyklerna (bi-horário, tri-horário) är tidsfönster. Timprisavtal följer PT-dagen-före-priset (ENTSO-E, zon `PT`).
- **Effektavgifter:** den avtalade effekten är **Avtalad effekt**.

## Schweiz

- **Pris:** timpristariffer från EKZ (tariffnamn, t.ex. `400D`) och Groupe E.
- **Rundstyrning:** elbolag kan spärra värmepumpar och varmvattenberedare några timmar om dagen. Anslut mottagarens kontakt till en ingång och fyll i den under Nätägare som **Spärrsignal** med enheterna den spärrar. openHEMS håller dem avstängda så länge signalen är aktiv.

## Spanien

- **Pris:** PVPC från REE (ESIOS, token krävs) som elhandlarens slutpris. Perioderna i tariffen 2.0TD är tidsfönster.
- **Effektavgifter:** avtalad effekt, olika för höglast och låglast. Välj **Avtalad effekt** med effekt och tider för huvudperioden (P1, mån–fre 08:00 till 00:00), sedan **Andra blocket** med effekten för låglastperioden.
- **Avräkning:** den förenklade kompensationen kvittar såld el varje månad mot energikostnaden och betalar inget utöver det. Välj **Nettofakturering (tillgodo)**, per **Månad**, utbetalning **0**.

## Sverige

- **Pris:** Nord Pool, elområden `SE1` till `SE4`.
- **Effektavgifter:** nätbolag med effekttariff tar betalt för medel av månadens högsta timtoppar, vissa bara vardagar dagtid på vintern. Välj **Pris per kW topp**, intervall **60 min**, antal toppar och **högst en topp per dag** som ditt nätbolag gör. Fyll i timmarna som räknas under **Bara dessa tider**, till exempel 07:00 till 21:00, mån–fre, okt–mar.
- **Elmätare:** HAN-porten är P1. Lägg till den med **P1**.

## Tjeckien

- **Pris:** hög- och lågtariff enligt HDO-tider. Fyll i lågtarifftimmarna för din HDO-kod som tidsfönster. Timprisavtal följer CZ-dagen-före-priset (Energy-Charts eller ENTSO-E, zon `CZ`).
- **Fasta avgifter:** avgiften för huvudsäkringens storlek är en fast månadsavgift.
- **HDO-relä:** om HDO-mottagarens relä spärrar värmen utanför lågtariffen, anslut dess kontakt till en ingång och fyll i den under Nätägare som **Spärrsignal** med enheterna som ska hållas avstängda. Lågtarifftimmarna själva läggs in som tidsfönster.

## Tyskland

- **Pris:** timpristariffer följer DE-LU-dagen-före-priset. Källor: Energy-Charts, aWATTar (land `de`), ENTSO-E, eller slutpriset från Tibber, Octopus eller Nomos.
- **Nätavgifter:** tidsberoende nätavgifter enligt §14a (modul 3) är tidsfönster för nätavgiften.
- **Nätägare:** styrbara enheter enligt §14a EnWG får gränser från en styrbox via EEBUS eller en reläkontakt. Ställ in effekten som tillåts under signalen under Nätägare. Inmatningssteg från en rundstyrningsmottagare (0/30/60 %) stöds.
- **Elmätare:** smarta mätare via SML på det optiska gränssnittet, äldre mätare via D0.

## Österrike

- **Pris:** timpristariffer följer AT-dagen-före-priset. Källor: aWATTar (land `at`), smartENERGY, Energy-Charts eller ENTSO-E (zon `AT`).
- **Elmätare:** den smarta mätarens kundgränssnitt skickar krypterad DLMS-data via M-Bus. Be nätägaren om nyckeln och lägg till mätaren med **HAN / DLMS** och nyckeln.
- **Rundstyrning:** en spärrsignal för värmepumpar eller varmvattenberedare läggs in under Nätägare som **Spärrsignal**.
- **Nätägare:** inmatningsgränser från anslutningsavtalet hör till Nätägare.

## Saknas ditt land?

De flesta länder ryms i byggstenarna ovan. Om ditt behöver något de inte kan uttrycka, [öppna en issue](https://github.com/frane/openhems/issues) och beskriv hur din tariff, dina nätavgifter och din mätare fungerar.
