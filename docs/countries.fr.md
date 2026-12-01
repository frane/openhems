# Pays

[English](countries.md) | [Deutsch](countries.de.md) | [Nederlands](countries.nl.md) | **Français** | [Italiano](countries.it.md) | [Español](countries.es.md) | [Português](countries.pt.md) | [Polski](countries.pl.md) | [Čeština](countries.cs.md) | [Svenska](countries.sv.md) | [Norsk](countries.nb.md) | [Dansk](countries.da.md) | [Suomi](countries.fi.md)

L'électricité fonctionne différemment dans chaque pays : la composition du prix, ce que le réseau facture, le règlement de l'injection, l'interface du compteur et la façon dont le gestionnaire de réseau peut intervenir. Ce guide montre comment configurer OpenHEMS pour chaque pays. Tout se règle dans l'application, sous **Réglages**.

Commencez par **Pays**, dans la mise en route ou sous Réglages. Il règle le fuseau horaire, la devise, le prix de marché de votre zone, le règlement de l'injection et la structure des tarifs de puissance quand les règles sont les mêmes pour tous dans le pays ou la région, et présélectionne l'interface de compteur habituelle. Les prix, frais et montants des tarifs de puissance dépendent du fournisseur et du gestionnaire de réseau, vous les saisissez vous-même. Les sections ci-dessous disent ce que fait le modèle et ce qu'il reste à faire.

Les éléments sont partout les mêmes :

| Élément | Où dans les réglages | Ce qu'il couvre |
|---|---|---|
| Prix de l'électricité | Prix de l'électricité | Prix fixe, heures pleines / creuses, dynamique (prix de marché plus majoration, tarif d'acheminement, taxes et TVA) ou prix final du fournisseur, et la source de prix |
| Injection | Prix de l'électricité | Rémunération, pas de rémunération à prix négatif, frais par kWh injecté |
| Facturation | Prix de l'électricité | Chaque kWh au moment où il circule, compteur qui tourne à l'envers (l'injection compense le soutirage selon un ratio) ou facturation nette (l'injection crée un crédit, plafonné à la facture, avec une part versée en option) |
| Tarifs de puissance | Tarifs de puissance | Prix par kW sur la pointe du mois ou sur la moyenne des pointes les plus hautes, paliers selon la pointe, ou puissance souscrite qui plafonne aussi le soutirage |
| Gestionnaire de réseau | Gestionnaire de réseau | Plafond d'injection, puissance autorisée pendant un signal de pilotage, signaux de blocage qui maintiennent des appareils éteints |
| Compteur | Ajouter un compteur | P1 (DSMR), HAN/DLMS (en clair ou chiffré), SML, Linky TIC, D0 |

Les prix heures pleines / creuses (tarif **Heures pleines / creuses**) et les tarifs d'acheminement variables (avec une offre dynamique) sont des lignes avec leur propre prix : de, à, tous les jours ou seulement lun–ven ou le week-end, toute l'année ou seulement oct–mars ou avr–sept. En dehors de toutes les lignes s'applique le prix aux autres heures.

## Allemagne

- **Prix :** les offres dynamiques suivent le prix day-ahead DE-LU. Sources : Energy-Charts, aWATTar (pays `de`), ENTSO-E, ou le prix final de Tibber, Octopus ou Nomos.
- **Acheminement :** les tarifs d'acheminement variables du §14a (module 3) sont des plages d'acheminement.
- **Gestionnaire de réseau :** les appareils pilotables selon le §14a EnWG reçoivent des limites d'un boîtier de pilotage via EEBUS ou un contact relais. Réglez la puissance autorisée pendant le signal sous Gestionnaire de réseau. Les paliers d'injection d'un récepteur de télécommande centralisée (0/30/60 %) sont pris en charge.
- **Compteur :** compteurs communicants en SML sur l'interface optique, compteurs plus anciens en D0.

## Autriche

- **Prix :** les offres dynamiques suivent le prix day-ahead AT. Sources : aWATTar (pays `at`), smartENERGY, Energy-Charts ou ENTSO-E (zone `AT`).
- **Compteur :** l'interface client du compteur communicant envoie des données DLMS chiffrées via M-Bus. Demandez la clé à votre gestionnaire de réseau et ajoutez le compteur avec **HAN / DLMS** et la clé.
- **Télécommande centralisée :** un signal de blocage pour pompes à chaleur ou chauffe-eau va sous Gestionnaire de réseau comme **Signal de blocage**.
- **Gestionnaire de réseau :** les plafonds d'injection du contrat de raccordement vont sous Gestionnaire de réseau.

## Belgique

- **Prix :** les contrats dynamiques suivent le prix day-ahead BE (Energy-Charts ou ENTSO-E, zone `BE`).
- **Tarifs de puissance (Flandre) :** le tarif capacitaire facture un prix par kW et par an sur la pointe quart-horaire la plus haute de chaque mois, au minimum 2,5 kW. Choisissez **Prix par kW de pointe**, par **Année**, intervalle de mesure **15 min**, minimum **2,5**. OpenHEMS évite alors de nouvelles pointes mensuelles quand elles coûtent plus qu'elles ne rapportent.
- **Injection :** le tarif d'injection par kWh va dans **Frais d'injection**.
- **Compteur :** le compteur numérique a un port P1 une fois activé par le gestionnaire de réseau. Ajoutez-le avec **P1**.

## Danemark

- **Prix :** Energi Data Service, zone `DK1` ou `DK2`.
- **Acheminement :** les tarifs horaires des gestionnaires de réseau, avec la pointe du soir, sont des plages d'acheminement.
- **Compteur :** les compteurs Kamstrup et Aidon envoient des données DLMS chiffrées sur le port HAN. Le gestionnaire de réseau vous donne la clé. Ajoutez le compteur avec **HAN / DLMS** et la clé.

## Espagne

- **Prix :** PVPC de REE (ESIOS, jeton requis) comme prix final du fournisseur. Les périodes du tarif 2.0TD sont des plages horaires.
- **Tarifs de puissance :** puissance souscrite, différente en période pleine et creuse. Choisissez **Puissance souscrite** avec la puissance et les heures de la période principale (P1, lun–ven 08:00 à 00:00), puis **Deuxième plage** avec la puissance de la période creuse.
- **Facturation :** la compensation simplifiée règle l'injection chaque mois avec le coût de l'énergie et ne verse rien au-delà. Choisissez **Facturation nette (crédit)**, par **Mois**, versement **0**.

## Estonie, Lettonie, Lituanie

- **Prix :** Elering, pays `ee`, `lv` ou `lt`, ou Nord Pool.

## Finlande

- **Prix :** Nord Pool (zone `FI`) ou Elering (pays `fi`).
- **Tarifs de puissance :** certains gestionnaires facturent la puissance. Choisissez **Prix par kW de pointe** avec l'intervalle et le nombre de pointes de votre gestionnaire.
- **Compteur :** beaucoup de compteurs de deuxième génération ont un port HAN avec des données de type P1. Ajoutez-les avec **P1**. Les compteurs qui envoient du DLMS vont en **HAN / DLMS**.

## France

- **Prix :** offres Base ou heures pleines / creuses. Saisissez les heures creuses de votre contrat comme plages horaires.
- **Tarifs de puissance :** la puissance souscrite (kVA) fixe l'abonnement et le disjoncteur. Choisissez **Puissance souscrite** avec votre puissance en kW. OpenHEMS maintient la maison en dessous pour que le disjoncteur ne saute pas.
- **Injection :** la vente du surplus à prix fixe va sous Injection.
- **Tempo :** choisissez le tarif **Tempo (couleurs des jours)** et saisissez les six prix. Le compteur Linky annonce en mode historique la couleur du jour et du lendemain, et OpenHEMS planifie avec le prix de la couleur de chaque jour. Les jours pas encore annoncés comptent comme bleus.
- **Compteur :** la sortie TIC du Linky en mode historique (1200 bauds) ou standard (9600 bauds). Ajoutez-le avec **Linky TIC** et réglez le débit pour le mode standard. Les index Tempo et EJP sont lus.

## Italie

- **Prix :** les plages F1, F2 et F3 sont des plages horaires. Les offres dynamiques suivent le prix day-ahead zonal (ENTSO-E, zone de votre région).
- **Tarifs de puissance :** la puissance engagée avec sa tolérance est **Puissance souscrite**. OpenHEMS maintient la maison en dessous.

## Norvège

- **Prix :** Nord Pool, zones `NO1` à `NO5`.
- **Tarifs de puissance :** le palier de capacité dépend de la moyenne des trois pointes horaires les plus hautes sur des jours différents du mois. Choisissez **Paliers selon la pointe**, saisissez les paliers sous la forme `2=montant; 5=montant; 10=montant; =montant`, intervalle **60 min**, moyenne de **3** pointes, **au plus une pointe par jour**.
- **Compteur :** le port HAN des compteurs Kaifa, Aidon et Kamstrup, non chiffré. Ajoutez-le avec **HAN / DLMS** sans clé.
- **Pas encore :** les aides publiques sur le prix.

## Pays-Bas

- **Prix :** les contrats dynamiques suivent le prix day-ahead NL (Energy-Charts ou ENTSO-E, zone `NL`), ou Tibber.
- **Facturation :** la compensation (salderen) prend fin le 1er janvier 2027. Choisissez ensuite **Chaque kWh au moment où il circule**.
- **Injection :** les frais des fournisseurs par kWh injecté vont dans **Frais d'injection**.
- **Compteur :** le port P1 du compteur communicant. Ajoutez-le avec **P1**.

## Pologne

- **Prix :** G11 est un prix fixe, G12 et G12w sont des plages horaires. Les offres dynamiques suivent le prix day-ahead PL.
- **Facturation :** les prosommateurs depuis avril 2022 sont en net-billing. L'injection est valorisée au prix de marché RCE : choisissez **PSE RCE (PL)** comme source de prix et injection **Dynamique**, facturation **Facturation nette (crédit)**, par **Année**, versement **0,2**. Les prosommateurs plus anciens sont en compensation avec un ratio de 0,8 (jusqu'à 10 kW) ou 0,7 (au-delà) : choisissez **Compteur qui tourne à l'envers** avec ce ratio, par **Année**.

## Portugal

- **Prix :** les cycles horaires (bi-horário, tri-horário) sont des plages horaires. Les offres dynamiques suivent le prix day-ahead PT (ENTSO-E, zone `PT`).
- **Tarifs de puissance :** la puissance contractée est **Puissance souscrite**.

## Suède

- **Prix :** Nord Pool, zones `SE1` à `SE4`.
- **Tarifs de puissance :** les gestionnaires avec un tarif de puissance facturent la moyenne des pointes horaires les plus hautes du mois, certains seulement en semaine en journée l'hiver. Choisissez **Prix par kW de pointe**, intervalle **60 min**, le nombre de pointes et **au plus une pointe par jour** comme votre gestionnaire. Saisissez les heures qui comptent sous **Seulement à ces heures**, par exemple 07:00 à 21:00, lun–ven, oct–mars.
- **Compteur :** le port HAN est un P1. Ajoutez-le avec **P1**.

## Suisse

- **Prix :** offres dynamiques d'EKZ (nom du tarif, p. ex. `400D`) et de Groupe E.
- **Télécommande centralisée :** les distributeurs peuvent bloquer pompes à chaleur et chauffe-eau quelques heures par jour. Raccordez le contact du récepteur à une entrée et saisissez-le sous Gestionnaire de réseau comme **Signal de blocage** avec les appareils qu'il bloque. OpenHEMS les maintient éteints tant que le signal est actif.

## Tchéquie

- **Prix :** tarif haut et bas selon les horaires HDO. Saisissez les heures de tarif bas de votre code HDO comme plages horaires. Les offres dynamiques suivent le prix day-ahead CZ (Energy-Charts ou ENTSO-E, zone `CZ`).
- **Frais fixes :** le tarif selon la taille du disjoncteur principal est un montant mensuel fixe.
- **Relais HDO :** si le relais du récepteur HDO bloque le chauffage hors tarif bas, raccordez son contact à une entrée et saisissez-le sous Gestionnaire de réseau comme **Signal de blocage**, avec les appareils à maintenir éteints. Les heures de tarif bas elles-mêmes se saisissent comme plages horaires.

## Votre pays manque ?

La plupart des pays entrent dans les éléments ci-dessus. Si le vôtre a besoin de quelque chose qu'ils ne savent pas exprimer, [ouvrez une issue](https://github.com/frane/openhems/issues) en décrivant votre tarif, vos frais de réseau et votre compteur.
