# Países

[English](countries.md) | [Deutsch](countries.de.md) | [Nederlands](countries.nl.md) | [Français](countries.fr.md) | [Italiano](countries.it.md) | [Español](countries.es.md) | **Português** | [Polski](countries.pl.md) | [Čeština](countries.cs.md) | [Svenska](countries.sv.md) | [Norsk](countries.nb.md) | [Dansk](countries.da.md) | [Suomi](countries.fi.md)

A eletricidade funciona de forma diferente em cada país: como se compõe o preço, o que a rede cobra, como se liquida a injeção, que interface tem o contador e como o operador de rede pode intervir. Este guia mostra como configurar o OpenHEMS em cada país. Tudo se define na app, em **Definições**.

Comece por **País**, na configuração inicial ou em Definições. Define o fuso horário, a moeda, o preço de mercado da sua zona, a liquidação da injeção e a estrutura dos custos de potência onde as regras são iguais para todos no país ou região, e pré-seleciona a interface de contador habitual. Preços, taxas e valores dos custos de potência variam com o comercializador e o operador de rede, por isso introduz-os você. As secções abaixo dizem o que o modelo faz e o que fica por fazer.

As peças são as mesmas em todo o lado:

| Peça | Onde nas Definições | O que cobre |
|---|---|---|
| Preço da eletricidade | Preço da eletricidade | Preço fixo, bi/tri-horário, dinâmico (preço de mercado mais acréscimo, tarifa de acesso às redes, taxas e IVA) ou preço final do comercializador, e a fonte de preços |
| Injeção | Preço da eletricidade | Remuneração, sem remuneração com preços negativos, custos por kWh injetado |
| Faturação | Preço da eletricidade | Cada kWh quando flui, medição líquida (a injeção compensa o consumo num rácio) ou faturação líquida (a injeção gera crédito, limitado à fatura, com uma parte paga opcional) |
| Custos de potência | Custos de potência | Preço por kW sobre o pico do mês ou a média dos picos mais altos, escalões por pico, ou potência contratada que também limita o consumo |
| Operador de rede | Operador de rede | Limite de injeção, potência permitida durante um sinal de controlo, sinais de bloqueio que mantêm dispositivos desligados |
| Contador | Adicionar um contador | P1 (DSMR), HAN/DLMS (sem cifra ou cifrado), SML, Linky TIC, D0 |

Os preços bi/tri-horários (tarifa **Bi/tri-horário**) e as tarifas de rede variáveis (com tarifa dinâmica) são linhas com preço próprio: de, até, todos os dias ou só seg–sex ou ao fim de semana, todo o ano ou só out–mar ou abr–set. Fora de todas as linhas aplica-se o preço nas outras horas.

## Alemanha

- **Preço:** as tarifas dinâmicas seguem o preço day-ahead DE-LU. Fontes: Energy-Charts, aWATTar (país `de`), ENTSO-E, ou o preço final da Tibber, Octopus ou Nomos.
- **Tarifas de rede:** as tarifas de rede variáveis do §14a (módulo 3) são períodos da tarifa de rede.
- **Operador de rede:** os dispositivos controláveis segundo o §14a EnWG recebem limites de uma caixa de controlo por EEBUS ou um contacto de relé. Defina a potência permitida durante o sinal em Operador de rede. São suportados os escalões de injeção de um recetor de telecomando centralizado (0/30/60 %).
- **Contador:** contadores inteligentes por SML na interface ótica, contadores mais antigos por D0.

## Áustria

- **Preço:** as tarifas dinâmicas seguem o preço day-ahead AT. Fontes: aWATTar (país `at`), smartENERGY, Energy-Charts ou ENTSO-E (zona `AT`).
- **Contador:** a interface de cliente do contador inteligente envia dados DLMS cifrados por M-Bus. Peça a chave ao operador de rede e adicione o contador com **HAN / DLMS** e a chave.
- **Telecomando centralizado:** um sinal de bloqueio para bombas de calor ou termoacumuladores vai em Operador de rede como **Sinal de bloqueio**.
- **Operador de rede:** os limites de injeção do contrato de ligação vão em Operador de rede.

## Bélgica

- **Preço:** os contratos dinâmicos seguem o preço day-ahead BE (Energy-Charts ou ENTSO-E, zona `BE`).
- **Custos de potência (Flandres):** a tarifa de capacidade cobra um preço por kW e ano sobre o pico quarto-horário mais alto de cada mês, no mínimo 2,5 kW. Escolha **Preço por kW de pico**, por **Ano**, intervalo de medição **15 min**, mínimo **2,5**. O OpenHEMS evita então novos picos mensais quando custam mais do que poupam.
- **Injeção:** a tarifa de injeção por kWh vai em **Custos de injeção**.
- **Contador:** o contador digital tem uma porta P1 depois de ativada pelo operador. Adicione-o com **P1**.

## Chéquia

- **Preço:** tarifa alta e baixa segundo os horários HDO. Introduza as horas de tarifa baixa do seu código HDO como períodos. Os contratos dinâmicos seguem o preço day-ahead CZ (Energy-Charts ou ENTSO-E, zona `CZ`).
- **Taxas fixas:** a taxa pelo calibre do disjuntor geral é um valor mensal fixo.
- **Relé HDO:** se o relé do recetor HDO bloqueia o aquecimento fora da tarifa baixa, ligue o seu contacto a uma entrada e introduza-o em Operador de rede como **Sinal de bloqueio**, com os dispositivos a manter desligados. As horas de tarifa baixa entram como períodos.

## Dinamarca

- **Preço:** Energi Data Service, zona `DK1` ou `DK2`.
- **Tarifas de rede:** as tarifas horárias dos operadores de rede, com o pico da noite, são períodos da tarifa de rede.
- **Contador:** os contadores Kamstrup e Aidon enviam dados DLMS cifrados na porta HAN. A chave é dada pelo operador de rede. Adicione o contador com **HAN / DLMS** e a chave.

## Espanha

- **Preço:** PVPC da REE (ESIOS, requer token) como preço final do comercializador. Os períodos da tarifa 2.0TD são períodos horários.
- **Custos de potência:** potência contratada, diferente em ponta e vazio. Escolha **Potência contratada** com a potência e o horário do período principal (P1, seg–sex das 08:00 às 00:00), e depois **Segundo período** com a potência do período de vazio.
- **Faturação:** a compensação simplificada liquida a injeção todos os meses contra o custo da energia e não paga nada além disso. Escolha **Faturação líquida (crédito)**, por **Mês**, pagamento **0**.

## Estónia, Letónia, Lituânia

- **Preço:** Elering, país `ee`, `lv` ou `lt`, ou Nord Pool.

## Finlândia

- **Preço:** Nord Pool (zona `FI`) ou Elering (país `fi`).
- **Custos de potência:** alguns operadores cobram pela potência. Escolha **Preço por kW de pico** com o intervalo e o número de picos do seu operador.
- **Contador:** muitos contadores de segunda geração têm uma porta HAN com dados tipo P1. Adicione-os com **P1**. Os que enviam DLMS entram como **HAN / DLMS**.

## França

- **Preço:** contratos Base ou horas cheias / vazias. Introduza as horas de vazio do contrato como períodos.
- **Custos de potência:** a potência subscrita (kVA) define a taxa fixa e o disjuntor. Escolha **Potência contratada** com a sua potência em kW. O OpenHEMS mantém a casa abaixo dela para o disjuntor não disparar.
- **Injeção:** a venda do excedente a preço fixo vai em Injeção.
- **Tempo:** escolha a tarifa **Tempo (cores dos dias)** e introduza os seis preços. O contador Linky anuncia em modo histórico a cor de hoje e de amanhã, e o OpenHEMS planeia com o preço da cor de cada dia. Os dias ainda não anunciados contam como azuis.
- **Contador:** a saída TIC do Linky em modo histórico (1200 baud) ou padrão (9600 baud). Adicione-o com **Linky TIC** e defina o baud rate para o modo padrão. Os registos Tempo e EJP são lidos.

## Itália

- **Preço:** as faixas F1, F2 e F3 são períodos horários. Os contratos dinâmicos seguem o preço day-ahead zonal (ENTSO-E, zona da sua região).
- **Custos de potência:** a potência comprometida com a sua tolerância é **Potência contratada**. O OpenHEMS mantém a casa abaixo dela.

## Noruega

- **Preço:** Nord Pool, zonas `NO1` a `NO5`.
- **Custos de potência:** o escalão de capacidade depende da média dos três picos horários mais altos em dias diferentes do mês. Escolha **Escalões por pico**, introduza os escalões como `2=valor; 5=valor; 10=valor; =valor`, intervalo **60 min**, média de **3** picos, **no máximo um pico por dia**.
- **Contador:** a porta HAN dos contadores Kaifa, Aidon e Kamstrup, sem cifra. Adicione-a com **HAN / DLMS** sem chave.
- **Ainda não:** os apoios públicos ao preço.

## Países Baixos

- **Preço:** os contratos dinâmicos seguem o preço day-ahead NL (Energy-Charts ou ENTSO-E, zona `NL`), ou Tibber.
- **Faturação:** a medição líquida (salderen) termina a 1 de janeiro de 2027. A partir daí escolha **Cada kWh quando flui**.
- **Injeção:** os custos dos comercializadores por kWh injetado vão em **Custos de injeção**.
- **Contador:** a porta P1 do contador inteligente. Adicione-a com **P1**.

## Polónia

- **Preço:** G11 é um preço fixo, G12 e G12w são períodos horários. Os contratos dinâmicos seguem o preço day-ahead PL.
- **Faturação:** os prosumidores desde abril de 2022 estão em net billing. A injeção é valorizada ao preço de mercado RCE: escolha **PSE RCE (PL)** como fonte e injeção **Dinâmica**, faturação **Faturação líquida (crédito)**, por **Ano**, pagamento **0,2**. Os prosumidores anteriores estão em medição líquida com um rácio de 0,8 (até 10 kW) ou 0,7 (acima): escolha **Medição líquida** com esse rácio, por **Ano**.

## Portugal

- **Preço:** os ciclos bi-horário e tri-horário são períodos horários. Os contratos dinâmicos seguem o preço day-ahead PT (ENTSO-E, zona `PT`).
- **Custos de potência:** a potência contratada é **Potência contratada**.

## Suécia

- **Preço:** Nord Pool, zonas `SE1` a `SE4`.
- **Custos de potência:** os operadores com tarifa de potência cobram a média dos picos horários mais altos do mês, alguns só em dias úteis de dia no inverno. Escolha **Preço por kW de pico**, intervalo **60 min**, o número de picos e **no máximo um pico por dia** como o seu operador. Introduza as horas que contam em **Só nestas horas**, por exemplo das 07:00 às 21:00, seg–sex, out–mar.
- **Contador:** a porta HAN é P1. Adicione-a com **P1**.

## Suíça

- **Preço:** tarifas dinâmicas da EKZ (nome da tarifa, p. ex. `400D`) e da Groupe E.
- **Telecomando centralizado:** as distribuidoras podem bloquear bombas de calor e termoacumuladores algumas horas por dia. Ligue o contacto do recetor a uma entrada e introduza-o em Operador de rede como **Sinal de bloqueio** com os dispositivos que bloqueia. O OpenHEMS mantém-nos desligados enquanto o sinal estiver ativo.

## Falta o seu país?

A maioria dos países cabe nas peças acima. Se o seu precisa de algo que elas não exprimem, [abra uma issue](https://github.com/frane/openhems/issues) e descreva a sua tarifa, as tarifas de rede e o contador.
