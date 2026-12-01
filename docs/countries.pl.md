# Kraje

[English](countries.md) | [Deutsch](countries.de.md) | [Nederlands](countries.nl.md) | [Français](countries.fr.md) | [Italiano](countries.it.md) | [Español](countries.es.md) | [Português](countries.pt.md) | **Polski** | [Čeština](countries.cs.md) | [Svenska](countries.sv.md) | [Norsk](countries.nb.md) | [Dansk](countries.da.md) | [Suomi](countries.fi.md)

Prąd działa w każdym kraju inaczej: z czego składa się cena, za co płaci się sieci, jak rozlicza się oddawanie energii, jaki interfejs ma licznik i jak może interweniować operator sieci. Ten przewodnik pokazuje, jak ustawić OpenHEMS w każdym kraju. Wszystko ustawia się w aplikacji, w **Ustawieniach**.

Zacznij od **Kraj**, w konfiguracji startowej lub w Ustawieniach. Ustawia strefę czasową, walutę, cenę rynkową Twojej strefy, rozliczanie oddawanej energii i strukturę opłat mocowych tam, gdzie zasady są wspólne dla wszystkich w kraju lub regionie, oraz wstępnie wybiera typowy interfejs licznika. Ceny, opłaty i kwoty opłat mocowych zależą od sprzedawcy i operatora sieci, więc wpisujesz je sam. Poniższe sekcje mówią, co robi szablon i co zostaje do zrobienia.

Elementy są wszędzie te same:

| Element | Gdzie w Ustawieniach | Co obejmuje |
|---|---|---|
| Cena prądu | Cena prądu | Cena stała, strefowa (G12), dynamiczna (cena rynkowa plus marża, opłata dystrybucyjna, podatki i VAT) lub cena końcowa sprzedawcy, oraz źródło cen |
| Oddawanie | Cena prądu | Wynagrodzenie, brak wynagrodzenia przy ujemnych cenach, koszty za oddaną kWh |
| Rozliczenie | Cena prądu | Każda kWh w chwili przepływu, net-metering (oddana energia kompensuje pobór w proporcji) lub net-billing (oddana energia tworzy depozyt, ograniczony do rachunku, z opcjonalną wypłatą części) |
| Opłaty mocowe | Opłaty mocowe | Cena za kW szczytu miesiąca lub średniej najwyższych szczytów, progi według szczytu, lub moc umowna, która też ogranicza pobór |
| Operator sieci | Operator sieci | Limit oddawania, moc dozwolona przy sygnale sterującym, sygnały blokady wyłączające urządzenia |
| Licznik | Dodaj licznik | P1 (DSMR), HAN/DLMS (jawny lub szyfrowany), SML, Linky TIC, D0 |

Ceny strefowe (taryfa **Strefowa (G12)**) i zmienne opłaty dystrybucyjne (przy taryfie dynamicznej) to wiersze z własną ceną: od, do, codziennie albo tylko pon–pt lub w weekend, cały rok albo tylko paź–mar lub kwi–wrz. Poza wszystkimi wierszami obowiązuje cena w pozostałych godzinach.

## Austria

- **Cena:** taryfy dynamiczne podążają za ceną day-ahead AT. Źródła: aWATTar (kraj `at`), smartENERGY, Energy-Charts lub ENTSO-E (strefa `AT`).
- **Licznik:** interfejs klienta inteligentnego licznika wysyła szyfrowane dane DLMS przez M-Bus. Poproś operatora sieci o klucz i dodaj licznik jako **HAN / DLMS** z kluczem.
- **Sterowanie centralne:** sygnał blokady dla pomp ciepła lub bojlerów wpisz w Operator sieci jako **Sygnał blokady**.
- **Operator sieci:** limity oddawania z umowy przyłączeniowej wpisz w Operator sieci.

## Belgia

- **Cena:** umowy dynamiczne podążają za ceną day-ahead BE (Energy-Charts lub ENTSO-E, strefa `BE`).
- **Opłaty mocowe (Flandria):** taryfa mocowa to cena za kW i rok od najwyższego szczytu kwadransowego w każdym miesiącu, co najmniej 2,5 kW. Wybierz **Cena za kW szczytu**, za **Rok**, okres pomiaru **15 min**, minimum **2,5**. OpenHEMS unika wtedy nowych szczytów miesięcznych, gdy kosztują więcej, niż oszczędzają.
- **Oddawanie:** opłatę za oddaną kWh wpisz w **Koszty oddawania**.
- **Licznik:** licznik cyfrowy ma port P1 po aktywacji przez operatora. Dodaj go jako **P1**.

## Czechy

- **Cena:** taryfa wysoka i niska według godzin HDO. Wpisz godziny niskiej taryfy swojego kodu HDO jako przedziały. Umowy dynamiczne podążają za ceną day-ahead CZ (Energy-Charts lub ENTSO-E, strefa `CZ`).
- **Opłaty stałe:** opłata za wielkość zabezpieczenia głównego to stała kwota miesięczna.
- **Przekaźnik HDO:** gdy przekaźnik odbiornika HDO blokuje ogrzewanie poza niską taryfą, podłącz jego styk do wejścia i wpisz go w Operator sieci jako **Sygnał blokady** z urządzeniami, które mają pozostać wyłączone. Same godziny niskiej taryfy wpisz jako przedziały.

## Dania

- **Cena:** Energi Data Service, obszar `DK1` lub `DK2`.
- **Opłaty dystrybucyjne:** taryfy czasowe operatorów sieci z wieczornym szczytem to przedziały opłaty dystrybucyjnej.
- **Licznik:** liczniki Kamstrup i Aidon wysyłają szyfrowane dane DLMS przez port HAN. Klucz daje operator sieci. Dodaj licznik jako **HAN / DLMS** z kluczem.

## Estonia, Łotwa, Litwa

- **Cena:** Elering, kraj `ee`, `lv` lub `lt`, albo Nord Pool.

## Finlandia

- **Cena:** Nord Pool (obszar `FI`) lub Elering (kraj `fi`).
- **Opłaty mocowe:** niektórzy operatorzy pobierają opłatę za moc. Wybierz **Cena za kW szczytu** z okresem i liczbą szczytów Twojego operatora.
- **Licznik:** wiele liczników drugiej generacji ma port HAN z danymi typu P1. Dodaj je jako **P1**. Liczniki wysyłające DLMS dodaj jako **HAN / DLMS**.

## Francja

- **Cena:** umowy Base lub szczyt/poza szczytem. Wpisz godziny poza szczytem z umowy jako przedziały.
- **Opłaty mocowe:** moc umowna (kVA) wyznacza opłatę stałą i wyłącznik. Wybierz **Moc umowna** z mocą w kW. OpenHEMS utrzymuje dom poniżej niej, żeby wyłącznik nie zadziałał.
- **Oddawanie:** sprzedaż nadwyżki po stałej cenie wpisz w Oddawanie.
- **Tempo:** wybierz taryfę **Tempo (kolory dni)** i wpisz sześć cen. Licznik Linky w trybie historycznym podaje kolor dzisiejszego i jutrzejszego dnia, a OpenHEMS planuje z ceną koloru każdego dnia. Dni jeszcze nieogłoszone liczą się jako niebieskie.
- **Licznik:** wyjście TIC licznika Linky w trybie historycznym (1200 bodów) lub standardowym (9600 bodów). Dodaj go jako **Linky TIC** i ustaw prędkość dla trybu standardowego. Odczytywane są rejestry Tempo i EJP.

## Hiszpania

- **Cena:** PVPC od REE (ESIOS, wymagany token) jako cena końcowa sprzedawcy. Okresy taryfy 2.0TD to przedziały.
- **Opłaty mocowe:** moc umowna, inna w szczycie i poza nim. Wybierz **Moc umowna** z mocą i godzinami głównego okresu (P1, pon–pt 08:00 do 00:00), a potem **Drugi blok** z mocą okresu poza szczytem.
- **Rozliczenie:** uproszczona kompensacja rozlicza oddaną energię co miesiąc z kosztem energii i nie wypłaca nic ponad to. Wybierz **Net-billing (depozyt)**, za **Miesiąc**, wypłata **0**.

## Holandia

- **Cena:** umowy dynamiczne podążają za ceną day-ahead NL (Energy-Charts lub ENTSO-E, strefa `NL`), albo Tibber.
- **Rozliczenie:** saldowanie (salderen) kończy się 1 stycznia 2027. Od tego dnia wybierz **Każda kWh w chwili przepływu**.
- **Oddawanie:** opłaty sprzedawców za oddaną kWh wpisz w **Koszty oddawania**.
- **Licznik:** port P1 licznika inteligentnego. Dodaj go jako **P1**.

## Niemcy

- **Cena:** taryfy dynamiczne podążają za ceną day-ahead DE-LU. Źródła: Energy-Charts, aWATTar (kraj `de`), ENTSO-E, albo cena końcowa Tibber, Octopus lub Nomos.
- **Opłaty dystrybucyjne:** zmienne opłaty według §14a (moduł 3) to przedziały opłaty dystrybucyjnej.
- **Operator sieci:** urządzenia sterowalne według §14a EnWG dostają limity ze skrzynki sterującej przez EEBUS lub styk przekaźnika. Moc dozwoloną przy sygnale ustaw w Operator sieci. Obsługiwane są stopnie oddawania z odbiornika sterowania centralnego (0/30/60 %).
- **Licznik:** liczniki inteligentne przez SML na interfejsie optycznym, starsze przez D0.

## Norwegia

- **Cena:** Nord Pool, obszary `NO1` do `NO5`.
- **Opłaty mocowe:** próg mocowy zależy od średniej trzech najwyższych szczytów godzinowych w różnych dniach miesiąca. Wybierz **Progi według szczytu**, wpisz progi jako `2=kwota; 5=kwota; 10=kwota; =kwota`, okres **60 min**, średnia z **3** szczytów, **najwyżej jeden szczyt dziennie**.
- **Licznik:** port HAN liczników Kaifa, Aidon i Kamstrup, nieszyfrowany. Dodaj go jako **HAN / DLMS** bez klucza.
- **Jeszcze nie:** państwowe dopłaty do cen.

## Polska

- **Cena:** G11 to cena stała, G12 i G12w to przedziały. Umowy dynamiczne podążają za ceną day-ahead PL.
- **Rozliczenie:** prosumenci od kwietnia 2022 są w net-billingu. Oddana energia jest wyceniana po cenie rynkowej RCE: wybierz **PSE RCE (PL)** jako źródło cen i oddawanie **Dynamiczna**, rozliczenie **Net-billing (depozyt)**, za **Rok**, wypłata **0,2**. Wcześniejsi prosumenci są w net-meteringu ze współczynnikiem 0,8 (do 10 kW) lub 0,7 (powyżej): wybierz **Net-metering (opusty)** z tym współczynnikiem, za **Rok**.

## Portugalia

- **Cena:** cykle czasowe (bi-horário, tri-horário) to przedziały. Umowy dynamiczne podążają za ceną day-ahead PT (ENTSO-E, strefa `PT`).
- **Opłaty mocowe:** moc umowna to **Moc umowna**.

## Szwajcaria

- **Cena:** taryfy dynamiczne EKZ (nazwa taryfy, np. `400D`) i Groupe E.
- **Sterowanie centralne:** zakłady energetyczne mogą blokować pompy ciepła i bojlery na kilka godzin dziennie. Podłącz styk odbiornika do wejścia i wpisz go w Operator sieci jako **Sygnał blokady** z blokowanymi urządzeniami. OpenHEMS trzyma je wyłączone, dopóki sygnał jest aktywny.

## Szwecja

- **Cena:** Nord Pool, obszary `SE1` do `SE4`.
- **Opłaty mocowe:** operatorzy z taryfą mocową liczą średnią najwyższych szczytów godzinowych w miesiącu, niektórzy tylko w dni robocze w ciągu dnia zimą. Wybierz **Cena za kW szczytu**, okres **60 min**, liczbę szczytów i **najwyżej jeden szczyt dziennie** jak Twój operator. Godziny, które się liczą, wpisz w **Tylko w tych godzinach**, na przykład 07:00 do 21:00, pon–pt, paź–mar.
- **Licznik:** port HAN to P1. Dodaj go jako **P1**.

## Włochy

- **Cena:** pasma F1, F2 i F3 to przedziały. Umowy dynamiczne podążają za strefową ceną day-ahead (ENTSO-E, strefa Twojego regionu).
- **Opłaty mocowe:** moc umowna z tolerancją to **Moc umowna**. OpenHEMS utrzymuje dom poniżej niej.

## Brakuje Twojego kraju?

Większość krajów mieści się w powyższych elementach. Jeśli Twój potrzebuje czegoś, czego nie da się nimi wyrazić, [otwórz zgłoszenie](https://github.com/frane/openhems/issues) i opisz taryfę, opłaty sieciowe i licznik.
