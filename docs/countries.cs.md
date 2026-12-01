# Země

[English](countries.md) | [Deutsch](countries.de.md) | [Nederlands](countries.nl.md) | [Français](countries.fr.md) | [Italiano](countries.it.md) | [Español](countries.es.md) | [Português](countries.pt.md) | [Polski](countries.pl.md) | **Čeština** | [Svenska](countries.sv.md) | [Norsk](countries.nb.md) | [Dansk](countries.da.md) | [Suomi](countries.fi.md)

Elektřina funguje v každé zemi jinak: z čeho se skládá cena, za co si účtuje síť, jak se vyúčtují přetoky, jaké rozhraní má elektroměr a jak může zasáhnout distributor. Tento návod ukazuje, jak OpenHEMS nastavit pro každou zemi. Vše se nastavuje v aplikaci v **Nastavení**.

Začněte volbou **Země** při prvním nastavení nebo v Nastavení. Nastaví časové pásmo, měnu, tržní cenu vaší zóny, vyúčtování přetoků a strukturu plateb za výkon tam, kde jsou pravidla pro všechny v zemi nebo regionu stejná, a předvybere obvyklé rozhraní elektroměru. Ceny, poplatky a částky plateb za výkon se liší podle dodavatele a distributora, ty zadáte sami. Oddíly níže říkají, co šablona udělá a co zbývá.

Stavební bloky jsou všude stejné:

| Blok | Kde v Nastavení | Co pokrývá |
|---|---|---|
| Cena elektřiny | Cena elektřiny | Pevná cena, dvoutarif (NT/VT), dynamická (tržní cena plus přirážka, distribuční poplatek, daně a DPH) nebo koncová cena dodavatele, a zdroj cen |
| Přetoky | Cena elektřiny | Výkupní cena, bez výkupu při záporných cenách, poplatky za dodanou kWh |
| Vyúčtování | Cena elektřiny | Každá kWh, když teče, net metering (přetok se započte proti odběru v poměru) nebo net billing (přetok vytváří kredit omezený na fakturu, s volitelnou vyplacenou částí) |
| Platby za výkon | Platby za výkon | Cena za kW měsíční špičky nebo průměru nejvyšších špiček, stupně podle špičky, nebo rezervovaný výkon, který také omezuje odběr |
| Provozovatel distribuční soustavy | Provozovatel distribuční soustavy | Limit přetoků, výkon povolený při řídicím signálu, blokovací signály, které drží zařízení vypnutá |
| Elektroměr | Přidat elektroměr | P1 (DSMR), HAN/DLMS (nešifrovaný nebo šifrovaný), SML, Linky TIC, D0 |

Dvoutarifní ceny (tarif **Dvoutarif (NT/VT)**) a časově proměnné distribuční poplatky (u dynamického tarifu) jsou řádky s vlastní cenou: od, do, každý den nebo jen po–pá či o víkendu, celý rok nebo jen říj–bře či dub–zář. Mimo všechny řádky platí cena v ostatních hodinách.

## Belgie

- **Cena:** dynamické smlouvy sledují cenu day-ahead BE (Energy-Charts nebo ENTSO-E, zóna `BE`).
- **Platby za výkon (Flandry):** kapacitní tarif účtuje cenu za kW a rok z nejvyšší čtvrthodinové špičky každého měsíce, nejméně 2,5 kW. Zvolte **Cena za kW špičky**, za **Rok**, interval měření **15 min**, minimum **2,5**. OpenHEMS pak nové měsíční špičky nevytváří, když stojí víc, než ušetří.
- **Přetoky:** poplatek za dodanou kWh patří do **Poplatky za přetoky**.
- **Elektroměr:** digitální elektroměr má port P1, jakmile ho distributor aktivuje. Přidejte ho jako **P1**.

## Česko

- **Cena:** vysoký a nízký tarif podle časů HDO. Zadejte hodiny nízkého tarifu svého kódu HDO jako časová okna. Dynamické smlouvy sledují cenu day-ahead CZ (Energy-Charts nebo ENTSO-E, zóna `CZ`).
- **Pevné poplatky:** platba za velikost hlavního jističe je pevná měsíční částka.
- **Relé HDO:** když relé přijímače HDO blokuje topení mimo nízký tarif, připojte jeho kontakt na vstup a zadejte ho v Provozovatel distribuční soustavy jako **Blokovací signál** se zařízeními, která mají zůstat vypnutá. Samotné hodiny nízkého tarifu zadejte jako časová okna.

## Dánsko

- **Cena:** Energi Data Service, oblast `DK1` nebo `DK2`.
- **Distribuční poplatky:** časové tarify distributorů s večerní špičkou jsou časová okna distribučního poplatku.
- **Elektroměr:** elektroměry Kamstrup a Aidon posílají šifrovaná data DLMS na portu HAN. Klíč vám dá distributor. Přidejte elektroměr jako **HAN / DLMS** s klíčem.

## Estonsko, Lotyšsko, Litva

- **Cena:** Elering, země `ee`, `lv` nebo `lt`, nebo Nord Pool.

## Finsko

- **Cena:** Nord Pool (oblast `FI`) nebo Elering (země `fi`).
- **Platby za výkon:** někteří distributoři účtují výkon. Zvolte **Cena za kW špičky** s intervalem a počtem špiček vašeho distributora.
- **Elektroměr:** mnoho elektroměrů druhé generace má port HAN s daty typu P1. Přidejte je jako **P1**. Elektroměry posílající DLMS přidejte jako **HAN / DLMS**.

## Francie

- **Cena:** smlouvy Base nebo špička/mimo špičku. Zadejte hodiny mimo špičku jako časová okna.
- **Platby za výkon:** sjednaný výkon (kVA) určuje pevný poplatek a jistič. Zvolte **Rezervovaný výkon** s výkonem v kW. OpenHEMS drží dům pod ním, aby jistič nevypadl.
- **Přetoky:** prodej přebytku za pevnou cenu patří pod Přetoky.
- **Tempo:** zvolte tarif **Tempo (barvy dnů)** a zadejte šest cen. Elektroměr Linky v historickém režimu hlásí barvu dneška a zítřka a OpenHEMS plánuje s cenou barvy každého dne. Dny, které ještě nejsou ohlášené, se počítají jako modré.
- **Elektroměr:** výstup TIC elektroměru Linky v historickém režimu (1200 Bd) nebo standardním režimu (9600 Bd). Přidejte ho jako **Linky TIC** a pro standardní režim nastavte přenosovou rychlost. Čtou se registry Tempo a EJP.

## Itálie

- **Cena:** pásma F1, F2 a F3 jsou časová okna. Dynamické smlouvy sledují zonální cenu day-ahead (ENTSO-E, zóna vašeho regionu).
- **Platby za výkon:** sjednaný výkon s tolerancí je **Rezervovaný výkon**. OpenHEMS drží dům pod ním.

## Německo

- **Cena:** dynamické tarify sledují cenu day-ahead DE-LU. Zdroje: Energy-Charts, aWATTar (země `de`), ENTSO-E, nebo koncová cena od Tibber, Octopus či Nomos.
- **Distribuční poplatky:** časově proměnné poplatky podle §14a (modul 3) jsou časová okna distribučního poplatku.
- **Distributor:** řiditelná zařízení podle §14a EnWG dostávají limity z řídicí skříně přes EEBUS nebo reléový kontakt. Výkon povolený během signálu nastavte v Provozovatel distribuční soustavy. Podporovány jsou stupně přetoků z přijímače HDO (0/30/60 %).
- **Elektroměr:** chytré elektroměry přes SML na optickém rozhraní, starší přes D0.

## Nizozemsko

- **Cena:** dynamické smlouvy sledují cenu day-ahead NL (Energy-Charts nebo ENTSO-E, zóna `NL`), nebo Tibber.
- **Vyúčtování:** net metering (salderen) končí 1. ledna 2027. Od té doby zvolte **Každá kWh, když teče**.
- **Přetoky:** poplatky dodavatelů za dodanou kWh patří do **Poplatky za přetoky**.
- **Elektroměr:** port P1 chytrého elektroměru. Přidejte ho jako **P1**.

## Norsko

- **Cena:** Nord Pool, oblasti `NO1` až `NO5`.
- **Platby za výkon:** kapacitní stupeň se řídí průměrem tří nejvyšších hodinových špiček v různých dnech měsíce. Zvolte **Stupně podle špičky**, zadejte stupně jako `2=částka; 5=částka; 10=částka; =částka`, interval **60 min**, průměr **3** špiček, **nejvýše jedna špička denně**.
- **Elektroměr:** port HAN elektroměrů Kaifa, Aidon a Kamstrup, nešifrovaný. Přidejte ho jako **HAN / DLMS** bez klíče.
- **Zatím ne:** státní podpora cen.

## Polsko

- **Cena:** G11 je pevná cena, G12 a G12w jsou časová okna. Dynamické smlouvy sledují cenu day-ahead PL.
- **Vyúčtování:** prosumenti od dubna 2022 jsou v net billingu. Přetoky se oceňují tržní cenou RCE: zvolte **PSE RCE (PL)** jako zdroj cen a přetoky **Dynamický**, vyúčtování **Net billing (kredit)**, za **Rok**, výplata **0,2**. Starší prosumenti jsou v net meteringu s poměrem 0,8 (do 10 kW) nebo 0,7 (nad): zvolte **Net metering** s tímto poměrem, za **Rok**.

## Portugalsko

- **Cena:** časové cykly (bi-horário, tri-horário) jsou časová okna. Dynamické smlouvy sledují cenu day-ahead PT (ENTSO-E, zóna `PT`).
- **Platby za výkon:** smluvní výkon je **Rezervovaný výkon**.

## Rakousko

- **Cena:** dynamické tarify sledují cenu day-ahead AT. Zdroje: aWATTar (země `at`), smartENERGY, Energy-Charts nebo ENTSO-E (zóna `AT`).
- **Elektroměr:** zákaznické rozhraní chytrého elektroměru posílá šifrovaná data DLMS přes M-Bus. Požádejte distributora o klíč a přidejte elektroměr jako **HAN / DLMS** s klíčem.
- **HDO:** blokovací signál pro tepelná čerpadla nebo bojlery zadejte v Provozovatel distribuční soustavy jako **Blokovací signál**.
- **Distributor:** limity přetoků ze smlouvy o připojení patří do Provozovatel distribuční soustavy.

## Španělsko

- **Cena:** PVPC od REE (ESIOS, je potřeba token) jako koncová cena dodavatele. Periody tarifu 2.0TD jsou časová okna.
- **Platby za výkon:** sjednaný výkon, jiný ve špičce a mimo ni. Zvolte **Rezervovaný výkon** s výkonem a časy hlavní periody (P1, po–pá 08:00 až 00:00), pak **Druhý blok** s výkonem periody mimo špičku.
- **Vyúčtování:** zjednodušená kompenzace započte přetoky každý měsíc proti nákladům na energii a nad to nic nevyplácí. Zvolte **Net billing (kredit)**, za **Měsíc**, výplata **0**.

## Švédsko

- **Cena:** Nord Pool, oblasti `SE1` až `SE4`.
- **Platby za výkon:** distributoři s výkonovým tarifem účtují průměr nejvyšších hodinových špiček v měsíci, někteří jen v pracovní dny přes den v zimě. Zvolte **Cena za kW špičky**, interval **60 min**, počet špiček a **nejvýše jedna špička denně** podle vašeho distributora. Hodiny, které se počítají, zadejte v **Jen v tyto časy**, například 07:00 až 21:00, po–pá, říj–bře.
- **Elektroměr:** port HAN je P1. Přidejte ho jako **P1**.

## Švýcarsko

- **Cena:** dynamické tarify EKZ (název tarifu, např. `400D`) a Groupe E.
- **HDO:** dodavatelé mohou tepelná čerpadla a bojlery na několik hodin denně blokovat. Připojte kontakt přijímače na vstup a zadejte ho v Provozovatel distribuční soustavy jako **Blokovací signál** se zařízeními, která blokuje. OpenHEMS je drží vypnutá, dokud je signál aktivní.

## Chybí vaše země?

Většina zemí se vejde do bloků výše. Pokud ta vaše potřebuje něco, co jimi nejde vyjádřit, [založte issue](https://github.com/frane/openhems/issues) a popište svůj tarif, distribuční poplatky a elektroměr.
