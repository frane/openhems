# Paesi

[English](countries.md) | [Deutsch](countries.de.md) | [Nederlands](countries.nl.md) | [Français](countries.fr.md) | **Italiano** | [Español](countries.es.md) | [Português](countries.pt.md) | [Polski](countries.pl.md) | [Čeština](countries.cs.md) | [Svenska](countries.sv.md) | [Norsk](countries.nb.md) | [Dansk](countries.da.md) | [Suomi](countries.fi.md)

L'elettricità funziona in modo diverso in ogni paese: come si compone il prezzo, cosa fa pagare la rete, come si regola l'immissione, quale interfaccia ha il contatore e come può intervenire il gestore di rete. Questa guida mostra come configurare openHEMS per ogni paese. Tutto si imposta nell'app sotto **Impostazioni**.

Inizia da **Paese**, nella configurazione iniziale o sotto Impostazioni. Imposta fuso orario, valuta, il prezzo di mercato della tua zona, la regolazione dell'immissione e la struttura dei corrispettivi di potenza dove le regole valgono per tutti nel paese o nella regione, e preseleziona l'interfaccia del contatore abituale. Prezzi, oneri e importi dei corrispettivi di potenza cambiano da fornitore a fornitore e da gestore a gestore, quindi li inserisci tu. Le sezioni qui sotto dicono cosa fa il modello e cosa resta da fare.

Gli elementi sono ovunque gli stessi:

| Elemento | Dove nelle impostazioni | Cosa copre |
|---|---|---|
| Prezzo dell'elettricità | Prezzo dell'elettricità | Prezzo fisso, fasce orarie, dinamico (prezzo di mercato più maggiorazione, oneri di rete, imposte e IVA) o prezzo finale del fornitore, e la fonte del prezzo |
| Immissione | Prezzo dell'elettricità | Remunerazione, nessuna remunerazione con prezzi negativi, costi per kWh immesso |
| Regolazione | Prezzo dell'elettricità | Ogni kWh quando scorre, scambio sul posto (l'immissione compensa il prelievo con un rapporto) o net billing (l'immissione genera un credito, limitato alla bolletta, con quota pagata opzionale) |
| Corrispettivi di potenza | Corrispettivi di potenza | Prezzo per kW sul picco del mese o sulla media dei picchi più alti, scaglioni per picco, o potenza impegnata che limita anche il prelievo |
| Gestore di rete | Gestore di rete | Limite di immissione, potenza consentita durante un segnale di controllo, segnali di blocco che tengono spenti i dispositivi |
| Contatore | Aggiungi un contatore | P1 (DSMR), HAN/DLMS (in chiaro o cifrato), SML, Linky TIC, D0 |

I prezzi a fasce (tariffa **Fasce orarie**) e gli oneri di rete variabili (con tariffa dinamica) sono righe con un prezzo proprio: da, a, ogni giorno o solo lun–ven o nel weekend, tutto l'anno o solo ott–mar o apr–set. Fuori da tutte le righe vale il prezzo nelle altre ore.

## Austria

- **Prezzo:** le tariffe dinamiche seguono il prezzo day-ahead AT. Fonti: aWATTar (paese `at`), smartENERGY, Energy-Charts o ENTSO-E (zona `AT`).
- **Contatore:** l'interfaccia cliente del contatore intelligente invia dati DLMS cifrati via M-Bus. Chiedi la chiave al gestore di rete e aggiungi il contatore con **HAN / DLMS** e la chiave.
- **Telecomando centralizzato:** un segnale di blocco per pompe di calore o boiler va sotto Gestore di rete come **Segnale di blocco**.
- **Gestore di rete:** i limiti di immissione del contratto di allacciamento vanno sotto Gestore di rete.

## Belgio

- **Prezzo:** i contratti dinamici seguono il prezzo day-ahead BE (Energy-Charts o ENTSO-E, zona `BE`).
- **Corrispettivi di potenza (Fiandre):** la tariffa di capacità fa pagare un prezzo per kW e anno sul picco quartorario più alto di ogni mese, almeno 2,5 kW. Scegli **Prezzo per kW di picco**, per **Anno**, intervallo di misura **15 min**, minimo **2,5**. openHEMS evita allora nuovi picchi mensili quando costano più di quanto fanno risparmiare.
- **Immissione:** la tariffa di immissione per kWh va in **Costi di immissione**.
- **Contatore:** il contatore digitale ha una porta P1 una volta attivata dal gestore. Aggiungilo con **P1**.

## Cechia

- **Prezzo:** tariffa alta e bassa secondo gli orari HDO. Inserisci le ore di tariffa bassa del tuo codice HDO come fasce. I contratti dinamici seguono il prezzo day-ahead CZ (Energy-Charts o ENTSO-E, zona `CZ`).
- **Oneri fissi:** il corrispettivo per la taglia dell'interruttore generale è un importo mensile fisso.
- **Relè HDO:** se il relè del ricevitore HDO blocca il riscaldamento fuori dalla tariffa bassa, collega il suo contatto a un ingresso e inseriscilo sotto Gestore di rete come **Segnale di blocco**, con i dispositivi da tenere spenti. Le ore di tariffa bassa vanno inserite come fasce.

## Danimarca

- **Prezzo:** Energi Data Service, zona `DK1` o `DK2`.
- **Oneri di rete:** le tariffe orarie delle società di rete, con il picco serale, sono fasce degli oneri di rete.
- **Contatore:** i contatori Kamstrup e Aidon inviano dati DLMS cifrati sulla porta HAN. La chiave te la dà la società di rete. Aggiungi il contatore con **HAN / DLMS** e la chiave.

## Estonia, Lettonia, Lituania

- **Prezzo:** Elering, paese `ee`, `lv` o `lt`, oppure Nord Pool.

## Finlandia

- **Prezzo:** Nord Pool (zona `FI`) o Elering (paese `fi`).
- **Corrispettivi di potenza:** alcune società di rete fanno pagare la potenza. Scegli **Prezzo per kW di picco** con l'intervallo e il numero di picchi della tua società.
- **Contatore:** molti contatori di seconda generazione hanno una porta HAN con dati in stile P1. Aggiungili con **P1**. I contatori che inviano DLMS vanno come **HAN / DLMS**.

## Francia

- **Prezzo:** contratti Base o ore piene / ore vuote. Inserisci le ore vuote del contratto come fasce.
- **Corrispettivi di potenza:** la potenza sottoscritta (kVA) determina la quota fissa e l'interruttore. Scegli **Potenza impegnata** con la tua potenza in kW. openHEMS tiene la casa sotto quel valore perché l'interruttore non scatti.
- **Immissione:** la vendita dell'eccedenza a prezzo fisso va sotto Immissione.
- **Tempo:** scegli la tariffa **Tempo (colori dei giorni)** e inserisci i sei prezzi. Il contatore Linky annuncia in modalità storica il colore di oggi e di domani, e openHEMS pianifica con il prezzo del colore di ogni giorno. I giorni non ancora annunciati contano come blu.
- **Contatore:** l'uscita TIC del Linky in modalità storica (1200 baud) o standard (9600 baud). Aggiungilo con **Linky TIC** e imposta il baud rate per la modalità standard. Vengono letti i registri Tempo ed EJP.

## Germania

- **Prezzo:** le tariffe dinamiche seguono il prezzo day-ahead DE-LU. Fonti: Energy-Charts, aWATTar (paese `de`), ENTSO-E, o il prezzo finale di Tibber, Octopus o Nomos.
- **Oneri di rete:** gli oneri di rete variabili secondo il §14a (modulo 3) sono fasce degli oneri di rete.
- **Gestore di rete:** i dispositivi controllabili secondo il §14a EnWG ricevono limiti da un box di controllo via EEBUS o da un contatto relè. Imposta la potenza consentita durante il segnale sotto Gestore di rete. Sono supportati i gradini di immissione di un ricevitore di telecomando centralizzato (0/30/60 %).
- **Contatore:** contatori intelligenti via SML sull'interfaccia ottica, contatori più vecchi via D0.

## Italia

- **Prezzo:** le fasce F1, F2 e F3 sono fasce orarie. I contratti dinamici seguono il prezzo day-ahead zonale (ENTSO-E, zona della tua regione).
- **Corrispettivi di potenza:** la potenza impegnata con la sua tolleranza è **Potenza impegnata**. openHEMS tiene la casa sotto quel valore.

## Norvegia

- **Prezzo:** Nord Pool, zone da `NO1` a `NO5`.
- **Corrispettivi di potenza:** lo scaglione di capacità dipende dalla media dei tre picchi orari più alti in giorni diversi del mese. Scegli **Scaglioni per picco**, inserisci gli scaglioni come `2=importo; 5=importo; 10=importo; =importo`, intervallo **60 min**, media di **3** picchi, **al massimo un picco al giorno**.
- **Contatore:** la porta HAN dei contatori Kaifa, Aidon e Kamstrup, non cifrata. Aggiungila con **HAN / DLMS** senza chiave.
- **Non ancora:** gli aiuti pubblici sul prezzo.

## Paesi Bassi

- **Prezzo:** i contratti dinamici seguono il prezzo day-ahead NL (Energy-Charts o ENTSO-E, zona `NL`), o Tibber.
- **Regolazione:** lo scambio (salderen) termina il 1° gennaio 2027. Da allora scegli **Ogni kWh quando scorre**.
- **Immissione:** i costi dei fornitori per kWh immesso vanno in **Costi di immissione**.
- **Contatore:** la porta P1 del contatore intelligente. Aggiungila con **P1**.

## Polonia

- **Prezzo:** G11 è un prezzo fisso, G12 e G12w sono fasce orarie. I contratti dinamici seguono il prezzo day-ahead PL.
- **Regolazione:** i prosumer da aprile 2022 sono in net billing. L'immissione è valorizzata al prezzo di mercato RCE: scegli **PSE RCE (PL)** come fonte e immissione **Dinamica**, regolazione **Net billing (credito)**, per **Anno**, pagamento **0,2**. I prosumer precedenti sono in scambio con un rapporto di 0,8 (fino a 10 kW) o 0,7 (oltre): scegli **Scambio sul posto** con quel rapporto, per **Anno**.

## Portogallo

- **Prezzo:** i cicli orari (bi-horário, tri-horário) sono fasce orarie. I contratti dinamici seguono il prezzo day-ahead PT (ENTSO-E, zona `PT`).
- **Corrispettivi di potenza:** la potenza contrattuale è **Potenza impegnata**.

## Spagna

- **Prezzo:** PVPC di REE (ESIOS, serve un token) come prezzo finale del fornitore. I periodi della tariffa 2.0TD sono fasce orarie.
- **Corrispettivi di potenza:** potenza contrattata, diversa tra punta e valle. Scegli **Potenza impegnata** con potenza e orari del periodo principale (P1, lun–ven dalle 08:00 alle 00:00), poi **Seconda fascia** con la potenza del periodo di valle.
- **Regolazione:** la compensazione semplificata regola l'immissione ogni mese con il costo dell'energia e non paga nulla oltre. Scegli **Net billing (credito)**, per **Mese**, pagamento **0**.

## Svezia

- **Prezzo:** Nord Pool, zone da `SE1` a `SE4`.
- **Corrispettivi di potenza:** le società di rete con tariffa di potenza fanno pagare la media dei picchi orari più alti del mese, alcune solo nei giorni feriali di giorno in inverno. Scegli **Prezzo per kW di picco**, intervallo **60 min**, il numero di picchi e **al massimo un picco al giorno** come la tua società. Inserisci le ore che contano sotto **Solo in questi orari**, per esempio dalle 07:00 alle 21:00, lun–ven, ott–mar.
- **Contatore:** la porta HAN è P1. Aggiungila con **P1**.

## Svizzera

- **Prezzo:** tariffe dinamiche di EKZ (nome della tariffa, ad es. `400D`) e Groupe E.
- **Telecomando centralizzato:** le aziende elettriche possono bloccare pompe di calore e boiler per alcune ore al giorno. Collega il contatto del ricevitore a un ingresso e inseriscilo sotto Gestore di rete come **Segnale di blocco** con i dispositivi che blocca. openHEMS li tiene spenti finché il segnale è attivo.

## Manca il tuo paese?

La maggior parte dei paesi rientra negli elementi qui sopra. Se il tuo ha bisogno di qualcosa che non sanno esprimere, [apri una issue](https://github.com/frane/openhems/issues) descrivendo tariffa, oneri di rete e contatore.
