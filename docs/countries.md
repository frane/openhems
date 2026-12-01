# Countries

**English** | [Deutsch](countries.de.md) | [Nederlands](countries.nl.md) | [Français](countries.fr.md) | [Italiano](countries.it.md) | [Español](countries.es.md) | [Português](countries.pt.md) | [Polski](countries.pl.md) | [Čeština](countries.cs.md) | [Svenska](countries.sv.md) | [Norsk](countries.nb.md) | [Dansk](countries.da.md) | [Suomi](countries.fi.md)

Electricity works differently in every country: how the price is made up, what the grid charges for, how export is settled, which meter interface the house has and how the grid operator can step in. This guide shows how to set up openHEMS for each country. Everything is set in the app under **Settings**.

Start with **Country**, in the setup or under Settings. It sets the time zone, the currency, the market price of your bidding zone, how export is settled and the structure of power charges where the rules are the same for everyone in the country or region, and it preselects the usual meter interface. Prices, fees and the amounts of power charges differ by supplier and grid operator, so you enter them yourself. The sections below say what the template does and what is left.

The building blocks are the same everywhere:

| Building block | Where in Settings | What it covers |
|---|---|---|
| Electricity price | Electricity price | Fixed price, time of use, dynamic (market price plus markup, grid fee, levies and VAT) or the supplier's final price, and the price source |
| Feed-in | Electricity price | Remuneration, no remuneration at negative prices, costs per kWh fed in |
| Settlement | Electricity price | Every kWh as it flows, net metering (export cancels import at a ratio) or net billing (export earns a credit, capped at the bill, with an optional payout share) |
| Power charges | Power charges | A price per kW on the monthly peak or on the average of the highest peaks, stepped charges by peak, or contracted power that also caps the import |
| Grid operator | Grid operator | Feed-in cap, the power allowed while a control signal is active, blocking signals that keep devices off |
| Meter | Add a meter | P1 (DSMR), HAN/DLMS (plain or encrypted), SML, Linky TIC, D0 |

Time-of-use prices (tariff **Time of use**) and time-variable grid fees (with a dynamic tariff) are rows of times with their own price: from, to, every day or only Monday to Friday or weekends, all year or only October to March or April to September. Outside all rows the price at other times applies.

## Austria

- **Price:** dynamic tariffs follow the AT day-ahead price. Sources: aWATTar (country `at`), smartENERGY, Energy-Charts or ENTSO-E (zone `AT`).
- **Meter:** the customer interface of the smart meter sends encrypted DLMS data over M-Bus. Ask your grid operator for the key, then add the meter with **HAN / DLMS** and the key.
- **Ripple control:** a blocking signal for heat pumps or boilers goes under Grid operator as **Blocking signal**.
- **Grid operator:** feed-in caps from the connection contract go under Grid operator.

## Belgium

- **Price:** dynamic contracts follow the BE day-ahead price (Energy-Charts or ENTSO-E, zone `BE`).
- **Power charges (Flanders):** the capacity tariff charges a price per kW and year on the highest quarter-hour peak of each month, with a minimum of 2.5 kW. Choose **Price per kW of the peak**, per **Year**, measuring interval **15 min**, minimum **2.5**. openHEMS then avoids new monthly peaks when they cost more than they save.
- **Feed-in:** the injection charge per kWh goes into **Feed-in costs**.
- **Meter:** the digital meter has a P1 port once activated with the grid operator. Add it with **P1**.

## Czechia

- **Price:** low and high tariff by HDO times. Enter the low-tariff hours of your HDO code as time-of-use windows. Dynamic contracts follow the CZ day-ahead price (Energy-Charts or ENTSO-E, zone `CZ`).
- **Fixed fees:** the charge for the main breaker size is a fixed monthly fee.
- **HDO relay:** when the HDO receiver's relay blocks heating outside the low tariff, connect its contact to an input and enter it under Grid operator as **Blocking signal**, with the devices to keep off. The low-tariff hours themselves go in as time windows.

## Denmark

- **Price:** Energi Data Service, area `DK1` or `DK2`.
- **Grid fees:** the grid companies' time-of-use tariffs, with the evening peak, are time-variable grid fee windows.
- **Meter:** Kamstrup and Aidon meters send encrypted DLMS data on the HAN port. The grid company gives you the key. Add the meter with **HAN / DLMS** and the key.

## Finland

- **Price:** Nord Pool (area `FI`) or Elering (country `fi`).
- **Power charges:** some grid companies charge for power. Choose **Price per kW of the peak** with the interval and number of peaks your grid company uses.
- **Meter:** many second-generation meters have a HAN port with P1-style data. Add it with **P1**. Meters that send DLMS go in as **HAN / DLMS**.

## France

- **Price:** Base or peak/off-peak contracts. Enter the off-peak hours of your contract as time-of-use windows.
- **Power charges:** the subscribed power (kVA) sets the fixed fee and the breaker. Choose **Contracted power** with your subscribed power in kW. openHEMS keeps the house below it so the breaker does not trip.
- **Feed-in:** surplus sale at a fixed price goes under Feed-in.
- **Tempo:** choose the tariff **Tempo** and enter the six prices. The Linky meter announces today's and tomorrow's colour in historic mode, and openHEMS plans with the price of each day's colour. Days not announced yet count as blue.
- **Meter:** the Linky meter's TIC output, in historic mode (1200 baud) or standard mode (9600 baud). Add it with **Linky TIC** and set the baud rate for standard mode. Tempo and EJP registers are read.

## Germany

- **Price:** dynamic tariffs follow the DE-LU day-ahead price. Sources: Energy-Charts, aWATTar (country `de`), ENTSO-E, or the supplier's final price from Tibber, Octopus or Nomos.
- **Grid fees:** time-variable grid fees under §14a (module 3) are grid fee windows.
- **Grid operator:** controllable devices under §14a EnWG take limits from a control box over EEBUS or a relay contact. Set the power allowed while the signal is active under Grid operator. Feed-in steps from a ripple control receiver (0/30/60 %) are supported.
- **Meter:** smart meters over SML on the optical info interface, older meters over D0.

## Italy

- **Price:** time bands F1, F2 and F3 are time-of-use windows. Dynamic contracts follow the zonal day-ahead price (ENTSO-E, zone of your region).
- **Power charges:** the committed power with its tolerance is **Contracted power**. openHEMS keeps the house below it.

## Netherlands

- **Price:** dynamic contracts follow the NL day-ahead price (Energy-Charts or ENTSO-E, zone `NL`), or Tibber.
- **Settlement:** net metering (salderen) ends on 1 January 2027. From then on choose **Every kWh when it flows**.
- **Feed-in:** suppliers' charges per kWh fed in go into **Feed-in costs**.
- **Meter:** the P1 port of the smart meter. Add it with **P1**.

## Norway

- **Price:** Nord Pool, areas `NO1` to `NO5`.
- **Power charges:** the capacity step is chosen by the average of the three highest hourly peaks on different days of the month. Choose **Steps by peak**, enter the brackets as `2=amount; 5=amount; 10=amount; =amount`, measuring interval **60 min**, average of **3** peaks, **one peak per day**.
- **Meter:** the HAN port of Kaifa, Aidon and Kamstrup meters, unencrypted. Add it with **HAN / DLMS** without a key.
- **Not yet:** state price support schemes.

## Poland

- **Price:** G11 is a fixed price, G12 and G12w are time-of-use windows. Dynamic contracts follow the PL day-ahead price.
- **Settlement:** prosumers since April 2022 are on net billing. Export is valued at the market price RCE: choose **PSE RCE (PL)** as price source and feed-in **Dynamic**, settlement **Net billing**, per **Year**, payout **0.2**. Prosumers from before that are on net metering with a ratio of 0.8 (up to 10 kW) or 0.7 (above): choose **Net metering** with that ratio, per **Year**.

## Portugal

- **Price:** time cycles (bi-hourly, tri-hourly) are time-of-use windows. Dynamic contracts follow the PT day-ahead price (ENTSO-E, zone `PT`).
- **Power charges:** the contracted power is **Contracted power**.

## Spain

- **Price:** PVPC from REE (ESIOS, token required) as the supplier's final price. The periods of the 2.0TD tariff are time-of-use windows.
- **Power charges:** contracted power, different for peak and valley periods. Choose **Contracted power** with the power and hours of the main period (P1, Monday to Friday 08:00 to 00:00), then **Second block** with the power of the valley period.
- **Settlement:** simplified compensation settles export each month against the energy cost and pays nothing beyond it. Choose **Net billing**, per **Month**, payout **0**.

## Sweden

- **Price:** Nord Pool, areas `SE1` to `SE4`.
- **Power charges:** grid companies with a power tariff charge for the average of the highest hourly peaks of the month, some only on weekday daytime in winter. Choose **Price per kW of the peak**, interval **60 min**, the number of peaks and **one peak per day** as your grid company does it. Add the hours that count under **Only at these times**, for example 07:00 to 21:00, Monday to Friday, October to March.
- **Meter:** the HAN port is P1. Add it with **P1**.

## Switzerland

- **Price:** dynamic tariffs from EKZ (tariff name, e.g. `400D`) and Groupe E.
- **Ripple control:** utilities can block heat pumps and boilers for a few hours a day. Connect the receiver's contact to an input and enter it under Grid operator as **Blocking signal** with the devices it blocks. openHEMS keeps them off while the signal is active and plans again when it ends.

## Estonia, Latvia, Lithuania

- **Price:** Elering, country `ee`, `lv` or `lt`, or Nord Pool.

## Your country is missing?

Most countries fit the building blocks above. If yours needs something they cannot express, [open an issue](https://github.com/frane/openhems/issues) with how your tariff, grid charges and meter work.
