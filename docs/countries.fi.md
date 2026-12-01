# Maat

[English](countries.md) | [Deutsch](countries.de.md) | [Nederlands](countries.nl.md) | [Français](countries.fr.md) | [Italiano](countries.it.md) | [Español](countries.es.md) | [Português](countries.pt.md) | [Polski](countries.pl.md) | [Čeština](countries.cs.md) | [Svenska](countries.sv.md) | [Norsk](countries.nb.md) | [Dansk](countries.da.md) | **Suomi**

Sähkö toimii joka maassa eri tavalla: miten hinta muodostuu, mistä verkko laskuttaa, miten myyty sähkö hyvitetään, mikä liitäntä mittarissa on ja miten verkkoyhtiö voi puuttua kulutukseen. Tämä ohje näyttää, miten OpenHEMS asetetaan kussakin maassa. Kaikki asetetaan sovelluksessa kohdassa **Asetukset**.

Aloita kohdasta **Maa**, käyttöönotossa tai Asetuksissa. Se asettaa aikavyöhykkeen, valuutan, hinta-alueesi markkinahinnan, myydyn sähkön hyvityksen ja tehomaksujen rakenteen silloin, kun säännöt ovat samat kaikille maassa tai alueella, ja esivalitsee tavallisen mittariliitännän. Hinnat, maksut ja tehomaksujen summat vaihtelevat myyjän ja verkkoyhtiön mukaan, joten syötät ne itse. Alla olevat osiot kertovat, mitä malli tekee ja mitä jää tehtäväksi.

Rakennuspalikat ovat kaikkialla samat:

| Palikka | Missä Asetuksissa | Mitä se kattaa |
|---|---|---|
| Sähkön hinta | Sähkön hinta | Kiinteä hinta, aikasidonnainen, pörssisähkö (markkinahinta plus marginaali, siirtomaksu, verot ja ALV) tai myyjän loppuhinta, ja hintalähde |
| Myynti | Sähkön hinta | Korvaus, ei korvausta negatiivisilla hinnoilla, kulut myytyä kWh:ta kohden |
| Laskutus | Sähkön hinta | Jokainen kWh virratessaan, nettomittaus (myynti hyvitetään ostoa vastaan suhteessa) tai nettolaskutus (myynti kerryttää hyvitystä laskun määrään asti, valinnaisella maksettavalla osuudella) |
| Tehomaksut | Tehomaksut | Hinta per kW kuukauden huipusta tai korkeimpien huippujen keskiarvosta, portaat huipun mukaan, tai sopimusteho, joka myös rajoittaa ostoa |
| Verkkoyhtiö | Verkkoyhtiö | Syöttöraja, ohjaussignaalin aikana sallittu teho, estosignaalit, jotka pitävät laitteet pois päältä |
| Mittari | Lisää mittari | P1 (DSMR), HAN/DLMS (salaamaton tai salattu), SML, Linky TIC, D0 |

Aikasidonnaiset hinnat (tariffi **Aikasidonnainen**) ja aikasidonnaiset siirtomaksut (pörssisähkössä) ovat rivejä omalla hinnallaan: mistä, mihin, joka päivä tai vain ma–pe tai viikonloppuna, koko vuoden tai vain loka–maalis tai huhti–syys. Rivien ulkopuolella pätee hinta muina aikoina.

## Alankomaat

- **Hinta:** pörssisähkösopimukset seuraavat NL:n day-ahead-hintaa (Energy-Charts tai ENTSO-E, alue `NL`), tai Tibber.
- **Laskutus:** nettomittaus (salderen) päättyy 1.1.2027. Valitse siitä lähtien **Jokainen kWh virratessaan**.
- **Myynti:** myyjien kulut myytyä kWh:ta kohden kuuluvat kohtaan **Myynnin kulut**.
- **Mittari:** älymittarin P1-portti. Lisää se valinnalla **P1**.

## Belgia

- **Hinta:** pörssisähkösopimukset seuraavat BE:n day-ahead-hintaa (Energy-Charts tai ENTSO-E, alue `BE`).
- **Tehomaksut (Flanderi):** kapasiteettitariffi laskuttaa hinnan per kW ja vuosi kunkin kuukauden korkeimmasta varttihuipusta, vähintään 2,5 kW. Valitse **Hinta per kW huippua**, per **Vuosi**, mittausväli **15 min**, vähintään **2,5**. OpenHEMS välttää silloin uusia kuukausihuippuja, kun ne maksavat enemmän kuin säästävät.
- **Myynti:** syöttömaksu per kWh kuuluu kohtaan **Myynnin kulut**.
- **Mittari:** digitaalisessa mittarissa on P1-portti, kun verkkoyhtiö on aktivoinut sen. Lisää se valinnalla **P1**.

## Espanja

- **Hinta:** REE:n PVPC (ESIOS, vaatii tunnisteen) myyjän loppuhintana. Tariffin 2.0TD jaksot ovat aikaikkunoita.
- **Tehomaksut:** sopimusteho, eri huippu- ja laaksojaksolle. Valitse **Sopimusteho** pääjakson teholla ja ajoilla (P1, ma–pe 08:00–00:00), sitten **Toinen jakso** laaksojakson teholla.
- **Laskutus:** yksinkertaistettu hyvitys kuittaa myynnin joka kuukausi energiakustannusta vastaan eikä maksa sen yli mitään. Valitse **Nettolaskutus (hyvitys)**, per **Kuukausi**, maksu **0**.

## Italia

- **Hinta:** aikavyöhykkeet F1, F2 ja F3 ovat aikaikkunoita. Pörssisähkösopimukset seuraavat alueellista day-ahead-hintaa (ENTSO-E, alueesi vyöhyke).
- **Tehomaksut:** sopimusteho toleransseineen on **Sopimusteho**. OpenHEMS pitää talon sen alla.

## Itävalta

- **Hinta:** pörssisähkötariffit seuraavat AT:n day-ahead-hintaa. Lähteet: aWATTar (maa `at`), smartENERGY, Energy-Charts tai ENTSO-E (alue `AT`).
- **Mittari:** älymittarin asiakasliitäntä lähettää salattua DLMS-dataa M-Busin kautta. Pyydä avain verkkoyhtiöltä ja lisää mittari valinnalla **HAN / DLMS** ja avaimella.
- **Kauko-ohjaus:** lämpöpumppujen tai lämminvesivaraajien estosignaali syötetään kohtaan Verkkoyhtiö nimellä **Estosignaali**.
- **Verkkoyhtiö:** liittymissopimuksen syöttörajat kuuluvat kohtaan Verkkoyhtiö.

## Norja

- **Hinta:** Nord Pool, alueet `NO1`–`NO5`.
- **Tehomaksut:** kapasiteettiporras määräytyy kuukauden eri päivien kolmen korkeimman tuntihuipun keskiarvosta. Valitse **Portaat huipun mukaan**, syötä portaat muodossa `2=summa; 5=summa; 10=summa; =summa`, mittausväli **60 min**, **3** huipun keskiarvo, **enintään yksi huippu päivässä**.
- **Mittari:** Kaifa-, Aidon- ja Kamstrup-mittareiden HAN-portti, salaamaton. Lisää se valinnalla **HAN / DLMS** ilman avainta.
- **Ei vielä:** valtion hintatuet.

## Portugali

- **Hinta:** aikasyklit (bi-horário, tri-horário) ovat aikaikkunoita. Pörssisähkösopimukset seuraavat PT:n day-ahead-hintaa (ENTSO-E, alue `PT`).
- **Tehomaksut:** sopimusteho on **Sopimusteho**.

## Puola

- **Hinta:** G11 on kiinteä hinta, G12 ja G12w ovat aikaikkunoita. Pörssisähkösopimukset seuraavat PL:n day-ahead-hintaa.
- **Laskutus:** huhtikuusta 2022 alkaen pientuottajilla on nettolaskutus. Myynti arvotetaan markkinahintaan RCE: valitse hintalähteeksi **PSE RCE (PL)** ja myynniksi **Pörssisähkö**, laskutus **Nettolaskutus (hyvitys)**, per **Vuosi**, maksu **0,2**. Vanhemmilla pientuottajilla on nettomittaus suhteella 0,8 (enintään 10 kW) tai 0,7 (yli): valitse **Nettomittaus** tällä suhteella, per **Vuosi**.

## Ranska

- **Hinta:** Base- tai huippu/yö-sopimukset. Syötä sopimuksen yötunnit aikaikkunoiksi.
- **Tehomaksut:** tilattu teho (kVA) määrää perusmaksun ja pääkatkaisijan. Valitse **Sopimusteho** tehollasi kW:na. OpenHEMS pitää talon sen alla, jotta katkaisija ei laukea.
- **Myynti:** ylijäämän myynti kiinteään hintaan kuuluu kohtaan Myynti.
- **Tempo:** valitse tariffi **Tempo (päivien värit)** ja syötä kuusi hintaa. Linky-mittari ilmoittaa historiallisessa tilassa tämän päivän ja huomisen värin, ja OpenHEMS suunnittelee kunkin päivän värin hinnalla. Päivät, joita ei ole vielä ilmoitettu, lasketaan sinisiksi.
- **Mittari:** Linky-mittarin TIC-lähtö historiallisessa tilassa (1200 baudia) tai vakiotilassa (9600 baudia). Lisää se valinnalla **Linky TIC** ja aseta vakiotilan siirtonopeus. Tempo- ja EJP-rekisterit luetaan.

## Ruotsi

- **Hinta:** Nord Pool, alueet `SE1`–`SE4`.
- **Tehomaksut:** tehotariffia käyttävät verkkoyhtiöt laskuttavat kuukauden korkeimpien tuntihuippujen keskiarvon, osa vain arkipäivisin päiväsaikaan talvella. Valitse **Hinta per kW huippua**, väli **60 min**, huippujen määrä ja **enintään yksi huippu päivässä** verkkoyhtiösi mukaan. Syötä laskettavat tunnit kohtaan **Vain näinä aikoina**, esimerkiksi 07:00–21:00, ma–pe, loka–maalis.
- **Mittari:** HAN-portti on P1. Lisää se valinnalla **P1**.

## Saksa

- **Hinta:** pörssisähkötariffit seuraavat DE-LU:n day-ahead-hintaa. Lähteet: Energy-Charts, aWATTar (maa `de`), ENTSO-E, tai Tibberin, Octopuksen tai Nomosin loppuhinta.
- **Siirtomaksut:** §14a:n (moduuli 3) mukaiset aikasidonnaiset siirtomaksut ovat siirtomaksun aikaikkunoita.
- **Verkkoyhtiö:** §14a EnWG:n mukaiset ohjattavat laitteet saavat rajat ohjausyksiköltä EEBUSin tai relekoskettimen kautta. Aseta signaalin aikana sallittu teho kohdassa Verkkoyhtiö. Kauko-ohjausvastaanottimen syöttöportaat (0/30/60 %) ovat tuettuja.
- **Mittari:** älymittarit SML:llä optisessa liitännässä, vanhemmat mittarit D0:lla.

## Suomi

- **Hinta:** Nord Pool (alue `FI`) tai Elering (maa `fi`).
- **Tehomaksut:** osa verkkoyhtiöistä laskuttaa tehosta. Valitse **Hinta per kW huippua** verkkoyhtiösi mittausvälillä ja huippujen määrällä.
- **Mittari:** monessa toisen sukupolven mittarissa on HAN-portti P1-tyyppisellä datalla. Lisää ne valinnalla **P1**. DLMS:ää lähettävät mittarit lisätään valinnalla **HAN / DLMS**.

## Sveitsi

- **Hinta:** EKZ:n (tariffin nimi, esim. `400D`) ja Groupe E:n pörssisähkötariffit.
- **Kauko-ohjaus:** sähköyhtiöt voivat estää lämpöpumput ja lämminvesivaraajat muutamaksi tunniksi päivässä. Kytke vastaanottimen kosketin tuloon ja syötä se kohtaan Verkkoyhtiö nimellä **Estosignaali** niiden laitteiden kanssa, jotka se estää. OpenHEMS pitää ne pois päältä niin kauan kuin signaali on aktiivinen.

## Tanska

- **Hinta:** Energi Data Service, alue `DK1` tai `DK2`.
- **Siirtomaksut:** verkkoyhtiöiden aikasidonnaiset tariffit iltahuippuineen ovat siirtomaksun aikaikkunoita.
- **Mittari:** Kamstrup- ja Aidon-mittarit lähettävät salattua DLMS-dataa HAN-portissa. Avaimen saat verkkoyhtiöltä. Lisää mittari valinnalla **HAN / DLMS** ja avaimella.

## Tšekki

- **Hinta:** korkea ja matala tariffi HDO-aikojen mukaan. Syötä HDO-koodisi matalan tariffin tunnit aikaikkunoiksi. Pörssisähkösopimukset seuraavat CZ:n day-ahead-hintaa (Energy-Charts tai ENTSO-E, alue `CZ`).
- **Kiinteät maksut:** pääsulakkeen koon mukainen maksu on kiinteä kuukausimaksu.
- **HDO-rele:** kun HDO-vastaanottimen rele estää lämmityksen matalan tariffin ulkopuolella, kytke sen kosketin tuloon ja syötä se kohtaan Verkkoyhtiö nimellä **Estosignaali** niiden laitteiden kanssa, joiden on pysyttävä pois päältä. Matalan tariffin tunnit syötetään aikaikkunoiksi.

## Viro, Latvia, Liettua

- **Hinta:** Elering, maa `ee`, `lv` tai `lt`, tai Nord Pool.

## Puuttuuko maasi?

Useimmat maat mahtuvat yllä oleviin palikoihin. Jos maasi tarvitsee jotain, mitä ne eivät pysty ilmaisemaan, [avaa issue](https://github.com/frane/openhems/issues) ja kuvaile tariffisi, siirtomaksusi ja mittarisi.
