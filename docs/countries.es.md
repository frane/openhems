# Países

[English](countries.md) | [Deutsch](countries.de.md) | [Nederlands](countries.nl.md) | [Français](countries.fr.md) | [Italiano](countries.it.md) | **Español** | [Português](countries.pt.md) | [Polski](countries.pl.md) | [Čeština](countries.cs.md) | [Svenska](countries.sv.md) | [Norsk](countries.nb.md) | [Dansk](countries.da.md) | [Suomi](countries.fi.md)

La electricidad funciona distinto en cada país: cómo se compone el precio, qué cobra la red, cómo se liquida el vertido, qué interfaz tiene el contador y cómo puede intervenir la distribuidora. Esta guía muestra cómo configurar openHEMS en cada país. Todo se ajusta en la app, en **Ajustes**.

Empieza por **País**, en la configuración inicial o en Ajustes. Fija la zona horaria, la moneda, el precio de mercado de tu zona, la liquidación del vertido y la estructura del término de potencia donde las reglas son iguales para todos en el país o la región, y preselecciona la interfaz de contador habitual. Precios, cargos e importes del término de potencia dependen de la comercializadora y la distribuidora, así que los introduces tú. Las secciones de abajo dicen qué hace la plantilla y qué queda por hacer.

Las piezas son las mismas en todas partes:

| Pieza | Dónde en Ajustes | Qué cubre |
|---|---|---|
| Precio de la electricidad | Precio de la electricidad | Precio fijo, por periodos, dinámico (precio de mercado más recargo, peajes de red, cargos e IVA) o precio final de la comercializadora, y la fuente de precios |
| Vertido | Precio de la electricidad | Compensación, sin compensación con precios negativos, costes por kWh vertido |
| Liquidación | Precio de la electricidad | Cada kWh cuando fluye, balance neto (el vertido compensa el consumo con un ratio) o compensación (el vertido genera un crédito, limitado a la factura, con una parte pagada opcional) |
| Término de potencia | Término de potencia | Precio por kW sobre el pico del mes o la media de los picos más altos, tramos por pico, o potencia contratada que también limita el consumo |
| Distribuidora | Distribuidora | Límite de vertido, potencia permitida durante una señal de control, señales de bloqueo que mantienen apagados los dispositivos |
| Contador | Añadir un contador | P1 (DSMR), HAN/DLMS (sin cifrar o cifrado), SML, Linky TIC, D0 |

Los precios por periodos (tarifa **Por periodos**) y los peajes de red variables (con tarifa dinámica) son filas con su propio precio: desde, hasta, todos los días o solo lun–vie o fines de semana, todo el año o solo oct–mar o abr–sep. Fuera de todas las filas se aplica el precio en otras horas.

## Alemania

- **Precio:** las tarifas dinámicas siguen el precio day-ahead DE-LU. Fuentes: Energy-Charts, aWATTar (país `de`), ENTSO-E, o el precio final de Tibber, Octopus o Nomos.
- **Peajes de red:** los peajes variables del §14a (módulo 3) son franjas de peaje de red.
- **Distribuidora:** los dispositivos controlables según el §14a EnWG reciben límites de una caja de control por EEBUS o un contacto de relé. Fija la potencia permitida durante la señal en Distribuidora. Se admiten los escalones de vertido de un receptor de telemando centralizado (0/30/60 %).
- **Contador:** contadores inteligentes por SML en la interfaz óptica, contadores antiguos por D0.

## Austria

- **Precio:** las tarifas dinámicas siguen el precio day-ahead AT. Fuentes: aWATTar (país `at`), smartENERGY, Energy-Charts o ENTSO-E (zona `AT`).
- **Contador:** la interfaz de cliente del contador inteligente envía datos DLMS cifrados por M-Bus. Pide la clave a tu distribuidora y añade el contador con **HAN / DLMS** y la clave.
- **Telemando centralizado:** una señal de bloqueo para bombas de calor o termos va en Distribuidora como **Señal de bloqueo**.
- **Distribuidora:** los límites de vertido del contrato de conexión van en Distribuidora.

## Bélgica

- **Precio:** los contratos dinámicos siguen el precio day-ahead BE (Energy-Charts o ENTSO-E, zona `BE`).
- **Término de potencia (Flandes):** la tarifa de capacidad cobra un precio por kW y año sobre el pico cuartohorario más alto de cada mes, con un mínimo de 2,5 kW. Elige **Precio por kW de pico**, por **Año**, intervalo de medida **15 min**, mínimo **2,5**. openHEMS evita entonces nuevos picos mensuales cuando cuestan más de lo que ahorran.
- **Vertido:** la tarifa de inyección por kWh va en **Costes de vertido**.
- **Contador:** el contador digital tiene un puerto P1 cuando la distribuidora lo activa. Añádelo con **P1**.

## Chequia

- **Precio:** tarifa alta y baja según los horarios HDO. Introduce las horas de tarifa baja de tu código HDO como franjas. Los contratos dinámicos siguen el precio day-ahead CZ (Energy-Charts o ENTSO-E, zona `CZ`).
- **Cargos fijos:** el cargo por el tamaño del interruptor general es una cuota mensual fija.
- **Relé HDO:** si el relé del receptor HDO bloquea la calefacción fuera de la tarifa baja, conecta su contacto a una entrada e introdúcelo en Distribuidora como **Señal de bloqueo**, con los dispositivos que deben seguir apagados. Las horas de tarifa baja se introducen como franjas.

## Dinamarca

- **Precio:** Energi Data Service, zona `DK1` o `DK2`.
- **Peajes de red:** las tarifas horarias de las distribuidoras, con el pico de la tarde, son franjas de peaje de red.
- **Contador:** los contadores Kamstrup y Aidon envían datos DLMS cifrados por el puerto HAN. La clave te la da la distribuidora. Añade el contador con **HAN / DLMS** y la clave.

## España

- **Precio:** PVPC de REE (ESIOS, requiere token) como precio final de la comercializadora. Los periodos de la tarifa 2.0TD son franjas.
- **Término de potencia:** potencia contratada, distinta en punta y valle. Elige **Potencia contratada** con la potencia y el horario del periodo principal (P1, lun–vie de 08:00 a 00:00), y después **Segundo periodo** con la potencia del periodo valle.
- **Liquidación:** la compensación simplificada liquida el vertido cada mes contra el coste de la energía y no paga nada más allá. Elige **Compensación (crédito)**, por **Mes**, pago **0**.

## Estonia, Letonia, Lituania

- **Precio:** Elering, país `ee`, `lv` o `lt`, o Nord Pool.

## Finlandia

- **Precio:** Nord Pool (zona `FI`) o Elering (país `fi`).
- **Término de potencia:** algunas distribuidoras cobran por potencia. Elige **Precio por kW de pico** con el intervalo y el número de picos de tu distribuidora.
- **Contador:** muchos contadores de segunda generación tienen un puerto HAN con datos tipo P1. Añádelos con **P1**. Los que envían DLMS van como **HAN / DLMS**.

## Francia

- **Precio:** contratos Base u horas punta / valle. Introduce las horas valle de tu contrato como franjas.
- **Término de potencia:** la potencia suscrita (kVA) fija la cuota fija y el interruptor. Elige **Potencia contratada** con tu potencia en kW. openHEMS mantiene la casa por debajo para que no salte el interruptor.
- **Vertido:** la venta del excedente a precio fijo va en Vertido.
- **Tempo:** elige la tarifa **Tempo (colores del día)** e introduce los seis precios. El contador Linky anuncia en modo histórico el color de hoy y de mañana, y openHEMS planifica con el precio del color de cada día. Los días aún no anunciados cuentan como azules.
- **Contador:** la salida TIC del Linky en modo histórico (1200 baudios) o estándar (9600 baudios). Añádelo con **Linky TIC** y fija los baudios para el modo estándar. Se leen los registros Tempo y EJP.

## Italia

- **Precio:** las franjas F1, F2 y F3 son franjas horarias. Los contratos dinámicos siguen el precio day-ahead zonal (ENTSO-E, zona de tu región).
- **Término de potencia:** la potencia comprometida con su tolerancia es **Potencia contratada**. openHEMS mantiene la casa por debajo.

## Noruega

- **Precio:** Nord Pool, zonas `NO1` a `NO5`.
- **Término de potencia:** el tramo de capacidad depende de la media de los tres picos horarios más altos en días distintos del mes. Elige **Tramos por pico**, introduce los tramos como `2=importe; 5=importe; 10=importe; =importe`, intervalo **60 min**, media de **3** picos, **como mucho un pico al día**.
- **Contador:** el puerto HAN de los contadores Kaifa, Aidon y Kamstrup, sin cifrar. Añádelo con **HAN / DLMS** sin clave.
- **Aún no:** las ayudas públicas al precio.

## Países Bajos

- **Precio:** los contratos dinámicos siguen el precio day-ahead NL (Energy-Charts o ENTSO-E, zona `NL`), o Tibber.
- **Liquidación:** el balance neto (salderen) termina el 1 de enero de 2027. Desde entonces elige **Cada kWh cuando fluye**.
- **Vertido:** los costes de las comercializadoras por kWh vertido van en **Costes de vertido**.
- **Contador:** el puerto P1 del contador inteligente. Añádelo con **P1**.

## Polonia

- **Precio:** G11 es un precio fijo, G12 y G12w son franjas. Los contratos dinámicos siguen el precio day-ahead PL.
- **Liquidación:** los prosumidores desde abril de 2022 están en net billing. El vertido se valora al precio de mercado RCE: elige **PSE RCE (PL)** como fuente y vertido **Dinámica**, liquidación **Compensación (crédito)**, por **Año**, pago **0,2**. Los prosumidores anteriores están en balance neto con un ratio de 0,8 (hasta 10 kW) o 0,7 (más): elige **Balance neto** con ese ratio, por **Año**.

## Portugal

- **Precio:** los ciclos horarios (bi-horário, tri-horário) son franjas. Los contratos dinámicos siguen el precio day-ahead PT (ENTSO-E, zona `PT`).
- **Término de potencia:** la potencia contratada es **Potencia contratada**.

## Suecia

- **Precio:** Nord Pool, zonas `SE1` a `SE4`.
- **Término de potencia:** las distribuidoras con tarifa de potencia cobran la media de los picos horarios más altos del mes, algunas solo en días laborables de día en invierno. Elige **Precio por kW de pico**, intervalo **60 min**, el número de picos y **como mucho un pico al día** como tu distribuidora. Introduce las horas que cuentan en **Solo en estas horas**, por ejemplo de 07:00 a 21:00, lun–vie, oct–mar.
- **Contador:** el puerto HAN es P1. Añádelo con **P1**.

## Suiza

- **Precio:** tarifas dinámicas de EKZ (nombre de tarifa, p. ej. `400D`) y Groupe E.
- **Telemando centralizado:** las eléctricas pueden bloquear bombas de calor y termos unas horas al día. Conecta el contacto del receptor a una entrada e introdúcelo en Distribuidora como **Señal de bloqueo** con los dispositivos que bloquea. openHEMS los mantiene apagados mientras la señal está activa.

## ¿Falta tu país?

La mayoría de los países encajan en las piezas de arriba. Si el tuyo necesita algo que no pueden expresar, [abre una issue](https://github.com/frane/openhems/issues) y describe tu tarifa, los peajes de red y el contador.
