# Vehicles

openHEMS plans charging with the state of charge of the car when it can read it. Without it, the planner works with the battery size and what the charger measures. Add a vehicle under **Settings → Vehicles**: name, battery size, the charger it uses, and where its data comes from.

## Where vehicle data comes from

| Source | How to add it |
| --- | --- |
| The maker's cloud | **Settings → Add a device**, search for the brand. The form asks for what that brand needs (see below). |
| The charger (ISO 15118, OCPP) | Nothing to add: the vehicle uses the values the charger reports. |
| A bridge you run yourself | Search for the bridge: TeslaMate, Teslalogger, TeslaFi, psa_car_controller, mazda2mqtt, mz2mqtt, SAIC MQTT gateway, volvo2mqtt, phev2mqtt, ioBroker BMW, EVNotify, OVMS, Home Assistant. |
| None | Leave the data source empty. |

A car that sets its own charge current (Tesla through the Fleet API with a command proxy, Tessie or TeslaBleHttpProxy) can act as the charger when it charges from a plain socket or a wallbox without interface: **Settings → Your devices → Use as charger**.

## Sign-in per brand

| Brand | What the form asks for |
| --- | --- |
| Renault, Dacia, Alpine | E-mail and password of the app; region as language and country code (`de_DE`). |
| Volkswagen, Audi, SEAT, Cupra, Škoda (EU Data Act) | E-mail and password. Open the group's EU Data Act portal once in the browser, confirm the consent and enable data sharing for the car. The portal delivers new data about every 15 minutes. |
| Škoda (MyŠkoda app) | E-mail and password of the app. |
| Škoda (public API) | API key from the Škoda developer portal and the VIN. |
| Kia, Hyundai, Genesis | E-mail and a refresh token. The makers' sign-in page asks for a captcha, so sign in once in the browser and copy the refresh token the sign-in returns. A PIN is needed to start and stop charging on newer cars. Hyundai in Australia: region `au`. |
| Peugeot, Citroën, DS, Opel, Vauxhall | **Sign in to the account** opens the maker's sign-in page. The browser ends on an address starting with `mymap://`, `mymacsdk://`, `mymdssdk://`, `mymopsdk://` or `mymvxsdk://`; copy that address back into the form. Region is the country code (`de`, `fr`, `gb`). |
| BMW, Mini | Create a CarData client in the BMW or Mini customer portal, enter its client id, press **Sign in to the account**, confirm the code in the browser, then press **Use this address**. |
| Mercedes-Benz, smart EQ | A refresh token from a browser sign-in (the sign-in asks for a captcha). Region `EMEA`, `APAC` or `NORAM`. |
| smart #1, #3, #5 | E-mail and password of the Hello smart app. |
| Volvo | An application on the Volvo developer portal: client id, client secret, VCC API key and its redirect address. **Sign in to the account**, then copy the address the browser ends on back into the form. |
| Polestar | Client id, client secret and account id of a Polestar Data Portal client. |
| Nissan | E-mail and password of NissanConnect. Leaf from 2019 and Ariya or Micra are separate entries. A Leaf or e-NV200 up to 2018 uses the entry NissanConnect EV, with region `NE` (Europe), `NNA` (USA), `NCI` (Canada), `NMA` (Australia) or `NML` (Japan). When its last report is older than 15 minutes, openHEMS asks the car for a fresh one; the car answers within a few minutes. Charging can be started but not stopped. |
| Mazda 6e, CX-6e | E-mail and password of the Mazda app. The first sign-in makes Mazda send a verification code by e-mail. Under **Settings → Your devices → Edit**, enter it as the verification code within ten minutes. The sign-in may sign out the app on the phone, so a second Mazda account shared with the car works best. |
| Toyota, Lexus | E-mail and password of MyToyota or Lexus Link (Europe). |
| Ford | An application for FordConnect Query: client id, client secret, redirect address, then **Sign in to the account**. |
| MG | E-mail, password and VIN of the iSMART app; region `au` for Australia. |
| Aiways, NIU, Zero | E-mail and password of the app; for NIU the scooter's serial number. |
| TRONITY | Client id and secret of a TRONITY application. |
| Tibber | Vehicles linked in the Tibber app: client id, secret and redirect address of a Tibber Data API client, then **Sign in to the account**. |
| Intelligent Octopus | E-mail and password of Octopus Energy Germany or Italy. |
| Tesla | Fleet API client id and refresh token; a command signing proxy for charging commands. |

Tokens that renew themselves are kept in a small file next to the database, readable only by openHEMS.

## How often

Clouds are read every five minutes by default (**Read every**). Some makers limit requests or wake the car for each one; raise the interval if the app reports blocked access. BMW CarData sends values as the car reports them and is read through its REST interface at most every 30 minutes.

## When it does not work

Press **Settings → Report a problem → Record for 1 hour**, try again and attach the diagnostics file to the report ([Reporting a problem](bug-reports.md)). Passwords and tokens are removed from it.
