//! Device drivers and the registry that builds them from configuration.

use std::path::Path;

use openhems_driver::Driver;
use openhems_driver::http_json::{HttpDriver, HttpProfile};
use openhems_driver::modbus::{Endpoint, open};
use openhems_driver::mqtt::{Broker, MqttDriver, MqttProfile};
use openhems_driver::profile::{Profile, ProfileDriver};
use serde::{Deserialize, Serialize};
use sha2::Digest;

pub mod allpowers_ble;
pub mod anker_solix;
pub mod apcupsd;
pub mod apsystems_ecu;
pub mod base_power;
pub mod battery_system;
pub mod beem;
pub mod besmart;
pub mod bluetti_ble;
pub mod bradford_white_connect;
pub mod bradford_white_wave;
pub mod braiins_os;
pub mod bromic;
pub mod centrometal;
pub mod charge_amps;
pub mod chargebig;
pub mod chargepoint;
pub mod chargeu;
pub mod clever_pv;
pub mod cognito;
pub mod comlynx;
pub mod composite;
pub mod cyberpower_pdu;
pub mod d3net;
pub mod daikin_hotwater;
pub mod defa;
pub mod denkovi;
pub mod dess;
pub mod dewarmte;
pub mod discovery;
pub mod dji_power_ble;
pub mod dkn_cloud;
pub mod dlms;
pub mod duepi_evo;
pub mod duosida;
pub mod e3dc_rscp;
pub mod e_redes;
pub mod earne;
pub mod ebus_bus;
pub mod ecoflow;
pub mod ecoflow_app;
pub mod ecoflow_usb;
pub mod eebus;
pub mod eleven_energy;
pub mod emporia;
pub mod energa;
pub mod energenie;
pub mod energyflip;
pub mod energytrak;
pub mod ep_cube;
pub mod esb_networks;
pub mod esphome;
pub mod eurevia;
pub mod evcnet;
pub mod evduty;
pub mod evnex;
pub mod evsemaster;
pub mod eybond_ascii;
pub mod felicity;
pub mod fhe_solar;
pub mod foxess_cloud;
pub mod fritz;
pub mod fronius;
pub mod fronius_solarweb;
pub mod fusionsolar;
pub mod ge_smarthq;
pub mod givenergy;
pub mod gne;
pub mod goe;
pub mod goodwe_sec1000;
pub mod gpio;
pub mod growatt_shiner;
pub mod haier_evo;
pub mod haier_smartair2;
pub mod haier_smartair2_cloud;
pub mod haipower;
pub mod haismart;
pub mod heat_meter;
pub mod heatmiser_v3;
pub mod hedno;
pub mod hinen;
pub mod hisense_ac;
pub mod homevolt;
pub mod homewizard_lite;
pub mod homewizard_v2;
pub mod hoymiles_cloud;
pub mod hoymiles_dtu;
pub mod hughes_watchdog;
pub mod hypervolt;
pub mod ingeteam;
pub mod intellicenter;
pub mod intellipool;
pub mod isypower;
pub mod kaco_hybrid10;
pub mod kaco_nh3;
pub mod kasa;
pub mod keba;
pub mod km200;
pub mod knx;
pub mod kraftplugg;
pub mod leneda;
pub mod lightwave;
pub mod lightwave_energy;
pub mod livisi;
pub mod loex;
pub mod madoka_ble;
pub mod maxsmart;
pub mod meter_macs;
pub mod meters;
pub mod miio;
pub mod miraie;
pub mod mqtt31;
pub mod myenergi;
pub mod naturela;
pub mod netz_noe;
pub mod neurio;
pub mod niko;
pub mod nilan_cts600;
pub mod nrgkick_ble;
pub mod nuheat;
pub mod obi_energy;
pub mod ocpp;
pub mod ohme;
pub mod onewire;
pub mod opendtu;
pub mod openwb_native;
pub mod optolink;
pub mod owl_cm160;
pub mod pace_bms;
pub mod panasonic_cc;
pub mod plugwise;
pub mod podpoint;
pub mod pool_lab;
pub mod portal;
pub mod powerni_keypad;
pub mod powerpal_ble;
pub mod powersensor;
pub mod powervault;
pub mod pulsatrix;
pub mod pylontech;
pub mod ratio;
pub mod ravelli;
pub mod rct;
pub mod rego;
pub mod renogy_ble;
pub mod revpi;
pub mod rijndael;
pub mod saj_ble;
pub mod saj_esolar;
pub mod samsung_dplug;
pub mod samsung_ess;
pub mod semp;
pub mod sense;
pub mod shelly;
pub mod sigenergy;
pub mod siseli;
pub mod sma_ennexos;
pub mod sma_speedwire;
pub mod smappee_ev;
pub mod smart_pv_router;
pub mod smartbox;
pub mod smartguard;
pub mod smgw;
pub mod snmp;
pub mod solarbuffer;
pub mod solaredge_optimizers;
pub mod solax_micro;
pub mod solisart;
pub mod sunology;
pub mod sunpower;
pub mod sunspec;
pub mod tapo;
pub mod tcl_ac;
pub mod tcl_heat_pump;
pub mod tcl_home;
pub mod tesla;
pub mod thermia;
pub mod tibber_pulse;
pub mod tolo;
pub mod toon;
pub mod tsmart;
pub mod tuya;
pub mod ugreen_ble;
pub mod vaillant_plus;
pub mod vaillant_vsmart;
pub mod vehicle_charger;
pub mod vehicles;
pub mod vestel;
pub mod victron_ble;
pub mod victron_mk3;
pub mod vistapool;
pub mod volkszaehler_ws;
pub mod voltronic;
pub mod wallbox_bapi;
pub mod waterkotte;
pub mod wattpilot;
pub mod weg_solar;
pub mod wf_rac;
pub mod wiener_netze;
pub mod wolf;
pub mod xcc;
pub mod zendure;
pub mod zinvolt;

mod generated {
    include!(concat!(env!("OUT_DIR"), "/profiles.rs"));
}

/// Modbus profiles shipped with OpenHEMS.
pub const MODBUS_PROFILES: &[(&str, &str)] = generated::MODBUS_PROFILES;

/// HTTP profiles shipped with OpenHEMS.
pub const HTTP_PROFILES: &[(&str, &str)] = generated::HTTP_PROFILES;

/// MQTT profiles shipped with OpenHEMS.
pub const MQTT_PROFILES: &[(&str, &str)] = generated::MQTT_PROFILES;

fn lookup(list: &[(&str, &str)], name: &str, dir: Option<&Path>) -> Result<String, String> {
    if let Some((_, s)) = list.iter().find(|(id, _)| *id == name) {
        return Ok((*s).to_owned());
    }
    let p = Path::new(name);
    let candidates = [Some(p.to_path_buf()), dir.map(|d| d.join(format!("{name}.toml")))];
    for c in candidates.into_iter().flatten() {
        if c.exists() {
            return std::fs::read_to_string(&c).map_err(|e| format!("{}: {e}", c.display()));
        }
    }
    Err(format!("unknown profile `{name}`"))
}

pub fn modbus_profile(name: &str, dir: Option<&Path>) -> Result<Profile, String> {
    Profile::parse(&lookup(MODBUS_PROFILES, name, dir)?).map_err(|e| e.to_string())
}

/// Driver configuration, one per device.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "driver", rename_all = "snake_case")]
pub enum DriverConfig {
    /// Any device described by a Modbus profile.
    Modbus {
        profile: String,
        #[serde(flatten)]
        endpoint: Endpoint,
        #[serde(default)]
        unit: Option<u8>,
        /// Circuit or connector of a multi-circuit device (1-based).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        circuit: Option<u16>,
        /// Nominal power in W, for devices that take limits in % of it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nominal_power: Option<f64>,
    },
    Sunspec {
        #[serde(flatten)]
        endpoint: Endpoint,
        #[serde(default = "unit1")]
        unit: u8,
        #[serde(default)]
        invert_meter: bool,
    },
    /// Hoymiles DTU-Pro over Modbus TCP.
    HoymilesDtu {
        host: String,
        #[serde(default = "port502")]
        port: u16,
        #[serde(default = "unit1")]
        unit: u8,
    },
    KacoNh3 {
        #[serde(flatten)]
        cfg: kaco_nh3::KacoNh3Config,
    },
    Sigenergy {
        host: String,
        #[serde(default = "port502")]
        port: u16,
        #[serde(default)]
        unit: Option<u8>,
    },
    Keba {
        host: String,
        /// Failsafe: seconds of silence and the current to fall back to.
        #[serde(default)]
        failsafe_s: Option<u32>,
        #[serde(default)]
        failsafe_a: Option<f64>,
    },
    GoE {
        host: String,
    },
    /// A car that controls its own charging, presented as the charger (plain socket or a
    /// wallbox without interface).
    VehicleCharger {
        /// The car's own driver configuration.
        vehicle: Box<DriverConfig>,
        /// Connected only while the car reports being at home.
        #[serde(default)]
        home_only: bool,
    },
    /// E3/DC wallboxes over RSCP.
    E3dcRscp(e3dc_rscp::E3dcConfig),
    /// openWB series 1/2 hardware driven directly on its Raspberry Pi.
    OpenwbNative(openwb_native::OpenWbNativeConfig),
    /// Niko Home Control smart plugs through the hub's hobby API.
    Niko(niko::NikoConfig),
    /// Chargers of the "EVSE Master" app over UDP.
    EvseMaster(evsemaster::EvseMasterConfig),
    /// EcoFlow PowerOcean / Stream through the EcoFlow developer API.
    EcoFlow(ecoflow::EcoFlowConfig),
    /// RCT Power inverters over their TCP protocol.
    Rct(rct::RctConfig),
    /// Danfoss TripleLynx over ComLynx (RS485).
    ComLynx(comlynx::ComLynxConfig),
    /// Zendure SolarFlow / Hyper through Zendure's developer MQTT broker.
    Zendure(zendure::ZendureConfig),
    /// SMA inverters over Speedwire (without Modbus).
    SmaSpeedwire(sma_speedwire::SmaSpeedwireConfig),
    /// Volkszähler push server over WebSocket.
    VolkszaehlerWs(volkszaehler_ws::VolkszaehlerWsConfig),
    /// Tibber Pulse through Tibber's live measurement subscription.
    TibberPulse(tibber_pulse::TibberPulseConfig),
    /// NRGkick (first generation) over Bluetooth LE.
    NrgkickBle(nrgkick_ble::NrgkickBleConfig),
    /// pulsatrix charge controllers over their WebSocket API.
    Pulsatrix {
        host: String,
    },
    /// Tuya plugs and chargers over the local protocol.
    Tuya(Box<tuya::TuyaConfig>),
    /// TP-Link Tapo plugs over the local KLAP protocol.
    Tapo(tapo::TapoConfig),
    /// Fronius Wattpilot over its WebSocket API.
    Wattpilot {
        host: String,
        password: String,
    },
    Shelly(shelly::ShellyConfig),
    /// Heating systems on eBUS (enhanced adapter or ebusd).
    Ebus(ebus_bus::EbusConfig),
    /// AVM FRITZ! smart home devices through the FRITZ!Box.
    Fritz(fritz::FritzConfig),
    /// EARN-E P1 meter readers (UDP broadcasts).
    EarnE(earne::EarnEConfig),
    /// myenergi zappi chargers through the myenergi cloud.
    Myenergi(myenergi::MyenergiConfig),
    /// GivEnergy inverters through the data adapter (TCP 8899).
    GivEnergy(givenergy::GivEnergyConfig),
    /// Homevolt batteries (local API).
    Homevolt(homevolt::HomevoltConfig),
    /// Ohme chargers through the Ohme cloud.
    Ohme(ohme::OhmeConfig),
    /// Hypervolt chargers through the Hypervolt cloud.
    Hypervolt(hypervolt::HypervoltConfig),
    /// CHARGEU charging stations (web interface).
    Chargeu(chargeu::ChargeuConfig),
    /// chargeBIG charge points through the chargeBIG cloud.
    Chargebig(chargebig::ChargebigConfig),
    /// Smappee EV chargers through the Smappee dashboard.
    SmappeeEv(smappee_ev::SmappeeEvConfig),
    Sunology(sunology::SunologyConfig),
    /// Energenie USB power strips (Linux hidraw).
    Energenie(energenie::EnergenieConfig),
    Energyflip(energyflip::EnergyflipConfig),
    EpCube(ep_cube::EpCubeConfig),
    Evduty(evduty::EvdutyConfig),
    /// Hisense air conditioners with the AEH-W4A1 module.
    HisenseAc(hisense_ac::HisenseAcConfig),
    /// LIVISI switch actuators through the local controller.
    Livisi(livisi::LivisiConfig),
    /// BLUETTI power stations of the first generation over Bluetooth LE.
    BluettiBle(bluetti_ble::BluettiBleConfig),
    /// DeWarmte heat pumps through the DeWarmte cloud.
    Dewarmte(dewarmte::DewarmteConfig),
    /// Waterkotte heat pumps through the EcoTouch web interface.
    Waterkotte(waterkotte::WaterkotteConfig),
    /// Duosida wallboxes over their local protocol.
    Dess(dess::DessConfig),
    Duosida(duosida::DuosidaConfig),
    /// Ingeteam INGECON SUN STORAGE 1Play TL M through its web interface.
    Ingeteam(ingeteam::IngeteamConfig),
    /// Bosch and Buderus appliances behind a KM200-family gateway.
    Km200(km200::Km200Config),
    /// Pylontech high-voltage batteries through the console.
    Optolink(optolink::OptolinkConfig),
    Pylontech(pylontech::PylontechConfig),
    BatterySystem(battery_system::BatterySystemConfig),
    NilanCts600(nilan_cts600::NilanCts600Config),
    CleverPv(clever_pv::CleverPvConfig),
    SamsungDplug(samsung_dplug::SamsungDplugConfig),
    BraiinsOs(braiins_os::BraiinsOsConfig),
    HeatmiserV3(heatmiser_v3::HeatmiserV3Config),
    Vistapool(vistapool::VistapoolConfig),
    Tolo(tolo::ToloConfig),
    Nuheat(nuheat::NuheatConfig),
    Apcupsd(apcupsd::ApcupsdConfig),
    Zinvolt(zinvolt::ZinvoltConfig),
    Haismart(haismart::HaismartConfig),
    TclHome(tcl_home::TclHomeConfig),
    HaierSmartAir2Cloud(haier_smartair2_cloud::HaierSmartAir2CloudConfig),
    MeterMacs(meter_macs::MeterMacsConfig),
    ERedes(e_redes::ERedesConfig),
    Leneda(leneda::LenedaConfig),
    Hedno(hedno::HednoConfig),
    EsbNetworks(esb_networks::EsbNetworksConfig),
    Energa(energa::EnergaConfig),
    NetzNoe(netz_noe::NetzNoeConfig),
    WienerNetze(wiener_netze::WienerNetzeConfig),
    CyberpowerPdu(cyberpower_pdu::CyberpowerPduConfig),
    Lightwave(lightwave::LightwaveConfig),
    PowerniKeypad(powerni_keypad::PowerniKeypadConfig),
    HughesWatchdog(hughes_watchdog::HughesWatchdogConfig),
    Miraie(miraie::MiraieConfig),
    PanasonicCc(panasonic_cc::PanasonicCcConfig),
    Vestel(vestel::VestelConfig),
    TclAc(tcl_ac::TclAcConfig),
    HaierSmartAir2(haier_smartair2::HaierSmartAir2Config),
    WfRac(wf_rac::WfRacConfig),
    PoolLab(pool_lab::PoolLabConfig),
    Intellipool(intellipool::IntellipoolConfig),
    IntelliCenter(intellicenter::IntelliCenterConfig),
    GeSmartHq(ge_smarthq::GeSmartHqConfig),
    HaierEvo(haier_evo::HaierEvoConfig),
    BradfordWhiteWave(bradford_white_wave::BradfordWhiteWaveConfig),
    BradfordWhiteConnect(bradford_white_connect::BradfordWhiteConnectConfig),
    Solisart(solisart::SolisartConfig),
    Ravelli(ravelli::RavelliConfig),
    Eurevia(eurevia::EureviaConfig),
    Naturela(naturela::NaturelaConfig),
    Loex(loex::LoexConfig),
    Besmart(besmart::BesmartConfig),
    DuepiEvo(duepi_evo::DuepiEvoConfig),
    VaillantPlus(vaillant_plus::VaillantPlusConfig),
    VaillantVsmart(vaillant_vsmart::VaillantVsmartConfig),
    Centrometal(centrometal::CentrometalConfig),
    MadokaBle(madoka_ble::MadokaBleConfig),
    DknCloud(dkn_cloud::DknCloudConfig),
    TclHeatPump(tcl_heat_pump::TclHeatPumpConfig),
    EcoflowApp(ecoflow_app::EcoflowAppConfig),
    AnkerSolix(anker_solix::AnkerSolixConfig),
    Energytrak(energytrak::EnergytrakConfig),
    DjiPowerBle(dji_power_ble::DjiPowerBleConfig),
    AllpowersBle(allpowers_ble::AllpowersBleConfig),
    UgreenBle(ugreen_ble::UgreenBleConfig),
    EcoflowUsb(ecoflow_usb::EcoflowUsbConfig),
    BasePower(base_power::BasePowerConfig),
    SolaredgeOptimizers(solaredge_optimizers::SolaredgeOptimizersConfig),
    Haipower(haipower::HaipowerConfig),
    EybondAscii(eybond_ascii::EybondAsciiConfig),
    Miio(miio::MiioConfig),
    HomewizardLite(homewizard_lite::HomewizardLiteConfig),
    Denkovi(denkovi::DenkoviConfig),
    Isypower(isypower::IsypowerConfig),
    Siseli(siseli::SiseliConfig),
    HoymilesCloud(hoymiles_cloud::HoymilesCloudConfig),
    GrowattShiner(growatt_shiner::GrowattShinerConfig),
    SajBle(saj_ble::SajBleConfig),
    SajEsolar(saj_esolar::SajEsolarConfig),
    FoxessCloud(foxess_cloud::FoxessCloudConfig),
    FroniusSolarweb(fronius_solarweb::FroniusSolarwebConfig),
    WegSolar(weg_solar::WegSolarConfig),
    Gne(gne::GneConfig),
    SmartPvRouter(smart_pv_router::SmartPvRouterConfig),
    Beem(beem::BeemConfig),
    ElevenEnergy(eleven_energy::ElevenEnergyConfig),
    Emporia(emporia::EmporiaConfig),
    ObiEnergy(obi_energy::ObiEnergyConfig),
    KraftPlugg(kraftplugg::KraftPluggConfig),
    SolarBuffer(solarbuffer::SolarBufferConfig),
    FheSolar(fhe_solar::FheSolarConfig),
    HomeWizardV2(homewizard_v2::HomeWizardV2Config),
    MaxSmart(maxsmart::MaxSmartConfig),
    Bromic(bromic::BromicConfig),
    Smartbox(smartbox::SmartboxConfig),
    TSmart(tsmart::TSmartConfig),
    Toon(toon::ToonConfig),
    D3net(d3net::D3netConfig),
    DaikinHotWater(daikin_hotwater::DaikinHotWaterConfig),
    SmartGuard(smartguard::SmartGuardConfig),
    Rego(rego::RegoConfig),
    EsphomeDevice(Box<esphome::EsphomeDeviceConfig>),
    EsphomeTesla(esphome::EsphomeTeslaConfig),
    WallboxGateway(wallbox_bapi::WallboxGatewayConfig),
    WallboxBle(wallbox_bapi::WallboxBleConfig),
    ChargePoint(chargepoint::ChargePointConfig),
    ChargeAmps(charge_amps::ChargeAmpsConfig),
    PaceBms(pace_bms::PaceBmsConfig),
    LightwaveEnergy(lightwave_energy::LightwaveEnergyConfig),
    OwlCm160(owl_cm160::OwlCm160Config),
    PowerpalBle(powerpal_ble::PowerpalBleConfig),
    GoodweSec1000(goodwe_sec1000::GoodweSec1000Config),
    SmaEnnexos(sma_ennexos::SmaEnnexosConfig),
    KacoHybrid10(kaco_hybrid10::KacoHybrid10Config),
    RevPi(revpi::RevPiConfig),
    OneWire(onewire::OneWireConfig),
    SamsungEss(samsung_ess::SamsungEssConfig),
    RenogyBle(renogy_ble::RenogyBleConfig),
    /// Victron VE.Bus devices through the MK3-USB interface.
    VictronBle(victron_ble::VictronBleConfig),
    VictronMk3(victron_mk3::VictronMk3Config),
    Xcc(xcc::XccConfig),
    /// Voltronic-protocol inverters (Axpert, MPP Solar, EASUN) over USB or RS232.
    Voltronic(voltronic::VoltronicConfig),
    /// Neurio home energy monitors through the Neurio cloud.
    Neurio(neurio::NeurioConfig),
    /// Sense home energy monitors through the Sense cloud.
    Sense(sense::SenseConfig),
    /// Charge points on EVC-net portals (50five and others).
    Evcnet(evcnet::EvcnetConfig),
    /// Evnex wallboxes through the Evnex cloud.
    Evnex(evnex::EvnexConfig),
    /// Ratio EV chargers through the Ratio cloud.
    Ratio(ratio::RatioConfig),
    /// DEFA Power chargers through the DEFA cloud.
    Defa(defa::DefaConfig),
    /// Wolf heat pumps through the Wolf SmartSet portal.
    Wolf(wolf::WolfConfig),
    /// Thermia heat pumps through Thermia Online.
    Thermia(thermia::ThermiaConfig),
    /// SolaX X1 Micro inverters (local).
    SolaxMicro(solax_micro::SolaxMicroConfig),
    /// Felicity Solar batteries (WiFi module, TCP 53970).
    Felicity(felicity::FelicityConfig),
    /// Huawei FusionSolar through the portal's Northbound API.
    FusionSolar(fusionsolar::FusionSolarConfig),
    /// Hinen inverters through the Hinen Open API.
    HeatMeter(heat_meter::HeatMeterConfig),
    Hinen(hinen::HinenConfig),
    /// Powervault batteries (local API or cloud).
    Powervault(powervault::PowervaultConfig),
    /// Plugwise Smile P1 gateways.
    Plugwise(plugwise::PlugwiseConfig),
    /// Smart meter gateways (Theben, EMH, PPC) through the HAN interface.
    Smgw(smgw::SmgwConfig),
    /// Pod Point chargers through the Pod Point cloud.
    PodPoint(podpoint::PodPointConfig),
    /// Powersensor plugs relaying their sensors.
    Powersensor(powersensor::PowersensorConfig),
    /// SunPower PV supervisors (PVS5, PVS6).
    SunPower(sunpower::SunPowerConfig),
    /// APsystems ECU gateways (TCP 8899).
    ApsystemsEcu(apsystems_ecu::ApsystemsEcuConfig),
    /// TP-Link Kasa plugs and strips (local protocol).
    Kasa(kasa::KasaConfig),
    /// SEMP appliances and gateways (HTTP/XML).
    Semp(semp::SempConfig),
    /// KNX group objects over a KNXnet/IP tunnel.
    Knx(knx::KnxConfig),
    /// GPIO lines of the host as relays and contacts.
    Gpio(gpio::GpioConfig),
    Fronius {
        host: String,
    },
    Opendtu {
        host: String,
        #[serde(default)]
        password: Option<String>,
    },
    Http {
        profile: String,
        /// Full base URL; when absent, the profile's default URL with `host` filled in.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        #[serde(default)]
        username: Option<String>,
        #[serde(default)]
        password: Option<String>,
        #[serde(default)]
        secret: Option<String>,
        /// Values for `{name}` placeholders in the profile's paths and bodies (e.g. the
        /// entity ids of a Home Assistant profile).
        #[serde(default)]
        params: std::collections::BTreeMap<String, String>,
    },
    Mqtt {
        profile: String,
        broker: Broker,
        #[serde(default)]
        prefix: String,
    },
    /// A utility meter interface: SML, DSMR P1, IEC 62056-21 D0, DLMS/COSEM or TIC.
    Meter {
        protocol: meters::Protocol,
        #[serde(flatten)]
        link: meters::Link,
        /// AES key (32 hex digits) for encrypted DLMS push data, from the grid operator.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
    },
    /// A charge point connecting to the OCPP central system.
    Ocpp {
        /// The charge point id (last part of its connection URL).
        charge_point: String,
        #[serde(default = "sixteen")]
        max_current: f64,
        /// Configuration key that takes a power limit in W (`ChangeConfiguration`), for
        /// chargers that do not follow charging profiles.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        power_limit_key: Option<String>,
    },
    /// A device speaking EEBUS (LPC Controllable System, MPC Monitored Unit).
    Eebus {
        ski: String,
        #[serde(default = "heat_pump")]
        kind: openhems_model::AssetKind,
    },
    /// A Tesla vehicle through the Fleet API.
    Tesla(tesla::TeslaConfig),
    /// A vehicle through its maker's cloud.
    Vehicle(Box<vehicles::VehicleConfig>),
    /// SG-Ready from two switch outputs of other devices.
    SgReadyRelays {
        a: Box<DriverConfig>,
        a_key: String,
        b: Box<DriverConfig>,
        b_key: String,
    },
}

fn heat_pump() -> openhems_model::AssetKind {
    openhems_model::AssetKind::HeatPump
}

fn sixteen() -> f64 {
    16.0
}

/// Services shared between drivers (one OCPP server for all charge points).
#[derive(Clone, Default)]
pub struct Shared {
    pub ocpp: ocpp::Server,
    pub eebus: Option<eebus::Eebus>,
    /// Directory for small driver state (rotating cloud tokens).
    pub state_dir: Option<std::path::PathBuf>,
}

fn unit1() -> u8 {
    1
}
fn port502() -> u16 {
    502
}

/// Builds a driver. `profiles` is an optional directory with user profiles.
pub fn build(cfg: &DriverConfig, profiles: Option<&Path>) -> Result<Box<dyn Driver>, String> {
    build_with(cfg, profiles, &Shared::default())
}

/// Builds a driver with shared services.
pub fn build_with(
    cfg: &DriverConfig,
    profiles: Option<&Path>,
    shared: &Shared,
) -> Result<Box<dyn Driver>, String> {
    Ok(match cfg {
        DriverConfig::Modbus {
            profile,
            endpoint,
            unit,
            circuit,
            nominal_power,
        } => Box::new(
            ProfileDriver::new(
                modbus_profile(profile, profiles)?
                    .for_circuit(circuit.unwrap_or(1))
                    .map_err(|e| e.to_string())?,
                open(endpoint),
                *unit,
            )
            .with_nominal(*nominal_power),
        ),
        DriverConfig::Sunspec {
            endpoint,
            unit,
            invert_meter,
        } => Box::new(sunspec::SunSpec::new(
            sunspec::SunSpecConfig {
                unit: *unit,
                invert_meter: *invert_meter,
                revert_s: 120,
            },
            open(endpoint),
        )),
        DriverConfig::HoymilesDtu { host, port, unit } => Box::new(hoymiles_dtu::HoymilesDtu::new(
            open(&Endpoint::Tcp {
                host: host.clone(),
                port: *port,
            }),
            *unit,
        )),
        DriverConfig::KacoNh3 { cfg } => Box::new(
            kaco_nh3::KacoNh3::new(
                cfg.clone(),
                open(&Endpoint::Tcp {
                    host: cfg.host.clone(),
                    port: 502,
                }),
            )
            .map_err(|e| e.to_string())?,
        ),
        DriverConfig::Sigenergy { host, port, unit } => Box::new(sigenergy::Sigenergy::new(
            open(&Endpoint::Tcp {
                host: host.clone(),
                port: *port,
            }),
            *unit,
        )),
        DriverConfig::Keba {
            host,
            failsafe_s,
            failsafe_a,
        } => Box::new(keba::Keba::new(
            host,
            failsafe_s.map(|s| (s, (failsafe_a.unwrap_or(0.0) * 1000.0) as u32)),
        )),
        DriverConfig::GoE { host } => Box::new(goe::GoE::new(host)),
        DriverConfig::VehicleCharger { vehicle, home_only } => Box::new(
            vehicle_charger::VehicleCharger::new(build_with(vehicle, profiles, shared)?, *home_only),
        ),
        DriverConfig::E3dcRscp(c) => Box::new(e3dc_rscp::E3dcWallbox::new(c.clone())),
        DriverConfig::OpenwbNative(c) => Box::new(openwb_native::OpenWbNative::new(
            c.clone(),
            modbus_profile("evse-din", profiles)?,
        )),
        DriverConfig::Niko(c) => Box::new(niko::Niko::new(c.clone())),
        DriverConfig::EvseMaster(c) => {
            Box::new(evsemaster::EvseMaster::new(c.clone()).map_err(|e| e.to_string())?)
        }
        DriverConfig::Pulsatrix { host } => Box::new(pulsatrix::Pulsatrix::new(host)),
        DriverConfig::TibberPulse(c) => Box::new(tibber_pulse::TibberPulse::new(c.clone())),
        DriverConfig::EcoFlow(c) => Box::new(ecoflow::EcoFlow::new(c.clone())),
        DriverConfig::Rct(c) => Box::new(rct::Rct::new(c.clone())),
        DriverConfig::ComLynx(c) => Box::new(comlynx::ComLynx::new(c.clone())),
        DriverConfig::Zendure(c) => Box::new(zendure::Zendure::new(c.clone())),
        DriverConfig::SmaSpeedwire(c) => Box::new(sma_speedwire::SmaSpeedwire::new(c.clone())),
        DriverConfig::VolkszaehlerWs(c) => Box::new(volkszaehler_ws::VolkszaehlerWs::new(c.clone())),
        DriverConfig::NrgkickBle(c) => {
            Box::new(nrgkick_ble::NrgkickBle::new(c.clone()).map_err(|e| e.to_string())?)
        }
        DriverConfig::Tuya(c) => Box::new(tuya::Tuya::new((**c).clone())),
        DriverConfig::Tapo(c) => Box::new(tapo::Tapo::new(c.clone())),
        DriverConfig::Wattpilot { host, password } => Box::new(wattpilot::Wattpilot::new(host, password)),
        DriverConfig::Tesla(c) => Box::new(tesla::Tesla::new(c.clone(), shared.state_dir.clone())),
        DriverConfig::Vehicle(c) => Box::new(vehicles::CloudDriver::new(
            vehicles::brand(c).map_err(|e| e.to_string())?,
            (**c).clone(),
            shared.state_dir.clone(),
        )),
        DriverConfig::Shelly(c) => Box::new(shelly::Shelly::new(c.clone())),
        DriverConfig::Semp(c) => Box::new(semp::Semp::new(c.clone())),
        DriverConfig::Knx(c) => Box::new(knx::Knx::new(c.clone()).map_err(|e| e.to_string())?),
        DriverConfig::Gpio(c) => Box::new(gpio::Gpio::new(c.clone())),
        DriverConfig::Fronius { host } => Box::new(fronius::Fronius::new(host)),
        DriverConfig::Opendtu { host, password } => Box::new(opendtu::OpenDtu::new(host, password.clone())),
        DriverConfig::Http {
            profile,
            base_url,
            host,
            username,
            password,
            secret,
            params,
        } => {
            let p =
                HttpProfile::parse(&lookup(HTTP_PROFILES, profile, profiles)?).map_err(|e| e.to_string())?;
            let base = match (base_url, host) {
                (Some(u), _) => u.clone(),
                (None, Some(h)) => p.url.as_deref().unwrap_or("http://{host}").replace("{host}", h),
                (None, None) => match p.url.as_deref() {
                    Some(u) if !u.contains("{host}") => u.to_owned(),
                    _ => return Err(format!("{profile}: needs `host` or `base_url`")),
                },
            };
            // Cloud addresses may name a parameter (a region).
            let base = params
                .iter()
                .fold(base, |b, (k, v)| b.replace(&format!("{{{k}}}"), v));
            let auth = username.clone().zip(password.clone());
            // A rotated OAuth refresh token lives next to the state; a new sign-in (new
            // secret) starts a new file.
            let token_file = (p.oauth.is_some())
                .then(|| {
                    let tag: String = sha2::Sha256::digest(secret.as_deref().unwrap_or("").as_bytes())[..4]
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect();
                    shared
                        .state_dir
                        .as_ref()
                        .map(|d| d.join(format!("oauth-{profile}-{tag}.token")))
                })
                .flatten();
            Box::new(
                HttpDriver::new(p, &base, auth, secret.clone())
                    .with_params(params.clone())
                    .with_token_file(token_file),
            )
        }
        DriverConfig::Mqtt {
            profile,
            broker,
            prefix,
        } => {
            let p: MqttProfile =
                toml::from_str(&lookup(MQTT_PROFILES, profile, profiles)?).map_err(|e| e.to_string())?;
            Box::new(MqttDriver::new(p, broker.clone(), prefix))
        }
        DriverConfig::Fritz(c) => Box::new(fritz::Fritz::new(c.clone())),
        DriverConfig::EarnE(c) => Box::new(earne::EarnE::new(c.clone())),
        DriverConfig::Myenergi(c) => Box::new(myenergi::Myenergi::new(c.clone())),
        DriverConfig::GivEnergy(c) => Box::new(givenergy::GivEnergy::new(c.clone())),
        DriverConfig::Homevolt(c) => Box::new(homevolt::Homevolt::new(c.clone())),
        DriverConfig::Ohme(c) => Box::new(ohme::Ohme::new(c.clone())),
        DriverConfig::Hypervolt(c) => Box::new(hypervolt::Hypervolt::new(c.clone())),
        DriverConfig::Chargeu(c) => Box::new(chargeu::Chargeu::new(c.clone())),
        DriverConfig::Chargebig(c) => Box::new(chargebig::Chargebig::new(c.clone())),
        DriverConfig::SmappeeEv(c) => Box::new(smappee_ev::SmappeeEv::new(c.clone())),
        DriverConfig::Sunology(c) => Box::new(sunology::Sunology::new(c.clone())),
        DriverConfig::Energenie(c) => Box::new(energenie::Energenie::new(c.clone())),
        DriverConfig::Energyflip(c) => Box::new(energyflip::Energyflip::new(c.clone())),
        DriverConfig::EpCube(c) => Box::new(ep_cube::EpCube::new(c.clone())),
        DriverConfig::Evduty(c) => Box::new(evduty::Evduty::new(c.clone())),
        DriverConfig::HisenseAc(c) => Box::new(hisense_ac::HisenseAc::new(c.clone())),
        DriverConfig::Livisi(c) => Box::new(livisi::Livisi::new(c.clone())),
        DriverConfig::BluettiBle(c) => Box::new(bluetti_ble::BluettiBle::new(c.clone())),
        DriverConfig::Dewarmte(c) => Box::new(dewarmte::Dewarmte::new(c.clone())),
        DriverConfig::Waterkotte(c) => Box::new(waterkotte::Waterkotte::new(c.clone())),
        DriverConfig::Dess(c) => Box::new(dess::Dess::new(c.clone())),
        DriverConfig::Duosida(c) => Box::new(duosida::Duosida::new(c.clone())),
        DriverConfig::Ingeteam(c) => Box::new(ingeteam::Ingeteam::new(c.clone())),
        DriverConfig::Km200(c) => Box::new(km200::Km200::new(c.clone())),
        DriverConfig::Optolink(c) => Box::new(optolink::Optolink::new(c.clone())),
        DriverConfig::Pylontech(c) => Box::new(pylontech::Pylontech::new(c.clone())),
        DriverConfig::BatterySystem(c) => Box::new(battery_system::BatterySystem::new(c.clone())),
        DriverConfig::NilanCts600(c) => Box::new(nilan_cts600::NilanCts600::new(c.clone())),
        DriverConfig::CleverPv(c) => Box::new(clever_pv::CleverPv::new(c.clone())),
        DriverConfig::SamsungDplug(c) => Box::new(samsung_dplug::SamsungDplug::new(
            c.clone(),
            shared.state_dir.clone(),
        )),
        DriverConfig::BraiinsOs(c) => Box::new(braiins_os::BraiinsOs::new(c.clone())),
        DriverConfig::HeatmiserV3(c) => Box::new(heatmiser_v3::HeatmiserV3::new(c.clone())),
        DriverConfig::Vistapool(c) => Box::new(vistapool::Vistapool::new(c.clone())),
        DriverConfig::Tolo(c) => Box::new(tolo::Tolo::new(c.clone())),
        DriverConfig::Nuheat(c) => Box::new(nuheat::Nuheat::new(c.clone())),
        DriverConfig::Apcupsd(c) => Box::new(apcupsd::Apcupsd::new(c.clone())),
        DriverConfig::Zinvolt(c) => Box::new(zinvolt::Zinvolt::new(c.clone())),
        DriverConfig::Haismart(c) => Box::new(haismart::Haismart::new(c.clone(), shared.state_dir.clone())),
        DriverConfig::TclHome(c) => Box::new(tcl_home::TclHome::new(c.clone(), shared.state_dir.clone())),
        DriverConfig::HaierSmartAir2Cloud(c) => Box::new(haier_smartair2_cloud::HaierSmartAir2Cloud::new(
            c.clone(),
            shared.state_dir.clone(),
        )),
        DriverConfig::MeterMacs(c) => Box::new(meter_macs::MeterMacs::new(c.clone())),
        DriverConfig::ERedes(c) => Box::new(e_redes::ERedes::new(c.clone())),
        DriverConfig::Leneda(c) => Box::new(leneda::Leneda::new(c.clone())),
        DriverConfig::Hedno(c) => Box::new(hedno::Hedno::new(c.clone())),
        DriverConfig::EsbNetworks(c) => Box::new(esb_networks::EsbNetworks::new(c.clone())),
        DriverConfig::Energa(c) => Box::new(energa::Energa::new(c.clone(), shared.state_dir.clone())),
        DriverConfig::NetzNoe(c) => Box::new(netz_noe::NetzNoe::new(c.clone())),
        DriverConfig::WienerNetze(c) => Box::new(wiener_netze::WienerNetze::new(c.clone())),
        DriverConfig::CyberpowerPdu(c) => Box::new(cyberpower_pdu::CyberpowerPdu::new(c.clone())),
        DriverConfig::Lightwave(c) => Box::new(lightwave::Lightwave::new(c.clone())),
        DriverConfig::PowerniKeypad(c) => Box::new(powerni_keypad::PowerniKeypad::new(c.clone())),
        DriverConfig::HughesWatchdog(c) => Box::new(hughes_watchdog::HughesWatchdog::new(c.clone())),
        DriverConfig::Miraie(c) => Box::new(miraie::Miraie::new(c.clone())),
        DriverConfig::PanasonicCc(c) => Box::new(panasonic_cc::PanasonicCc::new(
            c.clone(),
            shared.state_dir.clone(),
        )),
        DriverConfig::Vestel(c) => Box::new(vestel::Vestel::new(c.clone())),
        DriverConfig::TclAc(c) => Box::new(tcl_ac::TclAc::new(c.clone())),
        DriverConfig::HaierSmartAir2(c) => Box::new(haier_smartair2::HaierSmartAir2::new(c.clone())),
        DriverConfig::WfRac(c) => Box::new(wf_rac::WfRac::new(c.clone(), shared.state_dir.clone())),
        DriverConfig::PoolLab(c) => Box::new(pool_lab::PoolLab::new(c.clone())),
        DriverConfig::Intellipool(c) => Box::new(intellipool::Intellipool::new(c.clone())),
        DriverConfig::IntelliCenter(c) => Box::new(intellicenter::IntelliCenter::new(c.clone())),
        DriverConfig::GeSmartHq(c) => Box::new(ge_smarthq::GeSmartHq::new(c.clone())),
        DriverConfig::HaierEvo(c) => Box::new(haier_evo::HaierEvo::new(c.clone())),
        DriverConfig::BradfordWhiteWave(c) => {
            Box::new(bradford_white_wave::BradfordWhiteWave::new(c.clone()))
        }
        DriverConfig::BradfordWhiteConnect(c) => {
            Box::new(bradford_white_connect::BradfordWhiteConnect::new(c.clone()))
        }
        DriverConfig::Solisart(c) => Box::new(solisart::Solisart::new(c.clone())),
        DriverConfig::Ravelli(c) => Box::new(ravelli::Ravelli::new(c.clone())),
        DriverConfig::Eurevia(c) => Box::new(eurevia::Eurevia::new(c.clone())),
        DriverConfig::Naturela(c) => Box::new(naturela::Naturela::new(c.clone())),
        DriverConfig::Loex(c) => Box::new(loex::Loex::new(c.clone())),
        DriverConfig::Besmart(c) => Box::new(besmart::Besmart::new(c.clone())),
        DriverConfig::DuepiEvo(c) => Box::new(duepi_evo::DuepiEvo::new(c.clone())),
        DriverConfig::VaillantPlus(c) => Box::new(vaillant_plus::VaillantPlus::new(c.clone())),
        DriverConfig::VaillantVsmart(c) => Box::new(vaillant_vsmart::VaillantVsmart::new(c.clone())),
        DriverConfig::Centrometal(c) => Box::new(centrometal::Centrometal::new(c.clone())),
        DriverConfig::MadokaBle(c) => Box::new(madoka_ble::MadokaBle::new(c.clone())),
        DriverConfig::DknCloud(c) => Box::new(dkn_cloud::DknCloud::new(c.clone())),
        DriverConfig::TclHeatPump(c) => Box::new(tcl_heat_pump::TclHeatPump::new(c.clone())),
        DriverConfig::EcoflowApp(c) => Box::new(ecoflow_app::EcoflowApp::new(c.clone())),
        DriverConfig::AnkerSolix(c) => Box::new(anker_solix::AnkerSolix::new(c.clone())),
        DriverConfig::Energytrak(c) => {
            Box::new(energytrak::Energytrak::new(c.clone(), shared.state_dir.clone()))
        }
        DriverConfig::DjiPowerBle(c) => Box::new(dji_power_ble::DjiPowerBle::new(c.clone())),
        DriverConfig::AllpowersBle(c) => Box::new(allpowers_ble::AllpowersBle::new(c.clone())),
        DriverConfig::UgreenBle(c) => Box::new(ugreen_ble::UgreenBle::new(c.clone())),
        DriverConfig::EcoflowUsb(c) => Box::new(ecoflow_usb::EcoflowUsb::new(c.clone())),
        DriverConfig::BasePower(c) => {
            Box::new(base_power::BasePower::new(c.clone(), shared.state_dir.clone()))
        }
        DriverConfig::SolaredgeOptimizers(c) => {
            Box::new(solaredge_optimizers::SolaredgeOptimizers::new(c.clone()))
        }
        DriverConfig::Haipower(c) => Box::new(haipower::Haipower::new(c.clone())),
        DriverConfig::EybondAscii(c) => Box::new(eybond_ascii::EybondAscii::new(c.clone())),
        DriverConfig::Miio(c) => Box::new(miio::Miio::new(c.clone())),
        DriverConfig::HomewizardLite(c) => Box::new(homewizard_lite::HomewizardLite::new(c.clone())),
        DriverConfig::Denkovi(c) => Box::new(denkovi::Denkovi::new(c.clone())),
        DriverConfig::Isypower(c) => Box::new(isypower::Isypower::new(c.clone())),
        DriverConfig::Siseli(c) => Box::new(siseli::Siseli::new(c.clone())),
        DriverConfig::HoymilesCloud(c) => Box::new(hoymiles_cloud::HoymilesCloud::new(c.clone())),
        DriverConfig::GrowattShiner(c) => Box::new(growatt_shiner::GrowattShiner::new(c.clone())),
        DriverConfig::SajBle(c) => Box::new(saj_ble::SajBle::new(c.clone())),
        DriverConfig::SajEsolar(c) => Box::new(saj_esolar::SajEsolar::new(c.clone())),
        DriverConfig::FoxessCloud(c) => Box::new(foxess_cloud::FoxessCloud::new(c.clone())),
        DriverConfig::FroniusSolarweb(c) => Box::new(fronius_solarweb::FroniusSolarweb::new(c.clone())),
        DriverConfig::WegSolar(c) => Box::new(weg_solar::WegSolar::new(c.clone())),
        DriverConfig::Gne(c) => Box::new(gne::Gne::new(c.clone())),
        DriverConfig::SmartPvRouter(c) => Box::new(smart_pv_router::SmartPvRouter::new(c.clone())),
        DriverConfig::Beem(c) => Box::new(beem::Beem::new(c.clone())),
        DriverConfig::ElevenEnergy(c) => Box::new(eleven_energy::ElevenEnergy::new(c.clone())),
        DriverConfig::Emporia(c) => Box::new(emporia::Emporia::new(c.clone())),
        DriverConfig::ObiEnergy(c) => {
            Box::new(obi_energy::ObiEnergy::new(c.clone(), shared.state_dir.clone()))
        }
        DriverConfig::KraftPlugg(c) => {
            Box::new(kraftplugg::KraftPlugg::new(c.clone(), shared.state_dir.clone()))
        }
        DriverConfig::SolarBuffer(c) => Box::new(solarbuffer::SolarBuffer::new(c.clone())),
        DriverConfig::FheSolar(c) => Box::new(fhe_solar::FheSolar::new(c.clone())),
        DriverConfig::HomeWizardV2(c) => Box::new(homewizard_v2::HomeWizardV2::new(c.clone())),
        DriverConfig::MaxSmart(c) => Box::new(maxsmart::MaxSmart::new(c.clone())),
        DriverConfig::Bromic(c) => Box::new(bromic::Bromic::new(c.clone())),
        DriverConfig::Smartbox(c) => Box::new(smartbox::Smartbox::new(c.clone())),
        DriverConfig::TSmart(c) => Box::new(tsmart::TSmart::new(c.clone())),
        DriverConfig::Toon(c) => Box::new(toon::Toon::new(c.clone())),
        DriverConfig::D3net(c) => Box::new(d3net::D3net::new(c.clone())),
        DriverConfig::DaikinHotWater(c) => Box::new(daikin_hotwater::DaikinHotWater::new(c.clone())),
        DriverConfig::SmartGuard(c) => Box::new(smartguard::SmartGuard::new(c.clone())),
        DriverConfig::Rego(c) => Box::new(rego::Rego::new(c.clone())),
        DriverConfig::EsphomeDevice(c) => Box::new(esphome::EsphomeDevice::new((**c).clone())),
        DriverConfig::EsphomeTesla(c) => Box::new(esphome::EsphomeTesla::new(c.clone())),
        DriverConfig::WallboxGateway(c) => Box::new(wallbox_bapi::WallboxGateway::new(c.clone())),
        DriverConfig::WallboxBle(c) => Box::new(wallbox_bapi::WallboxBle::new(c.clone())),
        DriverConfig::ChargePoint(c) => Box::new(chargepoint::ChargePoint::new(c.clone())),
        DriverConfig::ChargeAmps(c) => Box::new(charge_amps::ChargeAmps::new(c.clone())),
        DriverConfig::PaceBms(c) => Box::new(pace_bms::PaceBms::new(c.clone())),
        DriverConfig::LightwaveEnergy(c) => Box::new(lightwave_energy::LightwaveEnergy::new(c.clone())),
        DriverConfig::OwlCm160(c) => Box::new(owl_cm160::OwlCm160::new(c.clone())),
        DriverConfig::PowerpalBle(c) => Box::new(powerpal_ble::PowerpalBle::new(c.clone())),
        DriverConfig::GoodweSec1000(c) => Box::new(goodwe_sec1000::GoodweSec1000::new(c.clone())),
        DriverConfig::SmaEnnexos(c) => Box::new(sma_ennexos::SmaEnnexos::new(c.clone())),
        DriverConfig::KacoHybrid10(c) => Box::new(kaco_hybrid10::KacoHybrid10::new(c.clone())),
        DriverConfig::RevPi(c) => Box::new(revpi::RevPi::new(c.clone())),
        DriverConfig::OneWire(c) => Box::new(onewire::OneWire::new(c.clone())),
        DriverConfig::SamsungEss(c) => Box::new(samsung_ess::SamsungEss::new(c.clone())),
        DriverConfig::RenogyBle(c) => Box::new(renogy_ble::RenogyBle::new(c.clone())),
        DriverConfig::VictronBle(c) => Box::new(victron_ble::VictronBle::new(c.clone())),
        DriverConfig::VictronMk3(c) => Box::new(victron_mk3::VictronMk3::new(c.clone())),
        DriverConfig::Xcc(c) => Box::new(xcc::Xcc::new(c.clone())),
        DriverConfig::Voltronic(c) => Box::new(voltronic::Voltronic::new(c.clone())),
        DriverConfig::Neurio(c) => Box::new(neurio::Neurio::new(c.clone())),
        DriverConfig::Sense(c) => Box::new(sense::Sense::new(c.clone())),
        DriverConfig::Evcnet(c) => Box::new(evcnet::Evcnet::new(c.clone())),
        DriverConfig::Evnex(c) => Box::new(evnex::Evnex::new(c.clone())),
        DriverConfig::Ratio(c) => Box::new(ratio::Ratio::new(c.clone())),
        DriverConfig::Defa(c) => Box::new(defa::Defa::new(c.clone())),
        DriverConfig::Wolf(c) => Box::new(wolf::Wolf::new(c.clone())),
        DriverConfig::Thermia(c) => Box::new(thermia::Thermia::new(c.clone())),
        DriverConfig::SolaxMicro(c) => Box::new(solax_micro::SolaxMicro::new(c.clone())),
        DriverConfig::Felicity(c) => Box::new(felicity::Felicity::new(c.clone())),
        DriverConfig::FusionSolar(c) => Box::new(fusionsolar::FusionSolar::new(c.clone())),
        DriverConfig::HeatMeter(c) => Box::new(heat_meter::HeatMeter::new(c.clone())),
        DriverConfig::Hinen(c) => Box::new(hinen::Hinen::new(c.clone(), shared.state_dir.clone())),
        DriverConfig::Powervault(c) => Box::new(powervault::Powervault::new(c.clone())),
        DriverConfig::Plugwise(c) => Box::new(plugwise::Plugwise::new(c.clone())),
        DriverConfig::Smgw(c) => Box::new(smgw::Smgw::new(c.clone())),
        DriverConfig::PodPoint(c) => Box::new(podpoint::PodPoint::new(c.clone())),
        DriverConfig::Powersensor(c) => Box::new(powersensor::Powersensor::new(c.clone())),
        DriverConfig::SunPower(c) => Box::new(sunpower::SunPower::new(c.clone())),
        DriverConfig::ApsystemsEcu(c) => Box::new(apsystems_ecu::ApsystemsEcu::new(c.clone())),
        DriverConfig::Ebus(c) => Box::new(ebus_bus::EbusBus::new(c.clone())),
        DriverConfig::Kasa(c) => Box::new(kasa::Kasa::new(c.clone())),
        DriverConfig::Meter { protocol, link, key } => {
            Box::new(meters::MeterDriver::new(*protocol, link.clone()).with_key(key.as_deref()))
        }
        DriverConfig::Eebus { ski, kind } => {
            let service = shared
                .eebus
                .clone()
                .ok_or("EEBUS devices need an [eebus] section")?;
            Box::new(eebus::EebusDevice {
                service,
                ski: ski.clone(),
                kind: *kind,
            })
        }
        DriverConfig::Ocpp {
            charge_point,
            max_current,
            power_limit_key,
        } => Box::new(
            ocpp::OcppCharger::new(shared.ocpp.clone(), charge_point, *max_current)
                .with_power_limit_key(power_limit_key.clone()),
        ),
        DriverConfig::SgReadyRelays { a, a_key, b, b_key } => Box::new(composite::SgReadyRelays::new(
            build_with(a, profiles, shared)?,
            a_key,
            build_with(b, profiles, shared)?,
            b_key,
        )),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bundled_modbus_profiles_poll_an_empty_device() {
        use openhems_driver::Driver;
        use openhems_driver::modbus::Bank;
        let cx = openhems_driver::DriverCx::new(
            std::sync::Arc::new(openhems_driver::SystemClock),
            std::sync::Arc::new(openhems_http::ScriptedHttp::new()),
        );
        for (id, s) in MODBUS_PROFILES {
            let Ok(p) = Profile::parse(s) else { continue };
            let bank = Bank::new();
            let mut d = ProfileDriver::new(p, Box::new(bank.client()), None);
            d.connect(&cx).await.unwrap_or_else(|e| panic!("{id}: {e}"));
            d.poll(&cx).await.unwrap_or_else(|e| panic!("{id}: {e}"));
            assert!(!d.describe().assets.is_empty(), "{id}");
        }
    }

    #[tokio::test]
    async fn solarmanager_local_derives_grid_power() {
        use openhems_driver::Driver;
        use openhems_http::{Response, ScriptedHttp};
        use openhems_model::Channel;
        let http = std::sync::Arc::new(ScriptedHttp::new());
        let point = r#"{"bcW":0,"bdW":3930,"cW":3978,"pW":120,"soc":60,"devices":[]}"#;
        for _ in 0..8 {
            http.on("/v2/point", Response::ok(point));
        }
        let cx =
            openhems_driver::DriverCx::new(std::sync::Arc::new(openhems_driver::SystemClock), http.clone());
        let p = HttpProfile::parse(
            HTTP_PROFILES
                .iter()
                .find(|(k, _)| *k == "solarmanager-local")
                .unwrap()
                .1,
        )
        .unwrap();
        let mut d = HttpDriver::new(p, "http://192.0.2.7", None, Some("k3y".into()));
        let ups = d.poll(&cx).await.unwrap();
        let w = |asset: &str| {
            ups.iter()
                .rev()
                .find(|u| u.asset == asset && u.channel == Channel::Power)
                .and_then(|u| u.value.as_power())
                .map(|p| p.w())
        };
        // 3978 − 120 − 3930 + 0 = −72 W (a little feed-in).
        assert_eq!(w("grid"), Some(-72.0));
        assert_eq!(w("pv"), Some(-120.0));
        assert_eq!(w("battery"), Some(-3930.0));
        assert!(
            http.sent()
                .iter()
                .all(|r| r.headers.iter().any(|(k, v)| k == "X-API-Key" && v == "k3y"))
        );
    }

    #[tokio::test]
    async fn http_profiles_split_directions_and_pause() {
        use openhems_driver::Driver;
        use openhems_http::{Response, ScriptedHttp};
        use openhems_model::{Control, Value};
        use openhems_units::{Current, Power};
        let http = std::sync::Arc::new(ScriptedHttp::new());
        for _ in 0..5 {
            http.on("", Response::ok("{}"));
        }
        let cx =
            openhems_driver::DriverCx::new(std::sync::Arc::new(openhems_driver::SystemClock), http.clone());
        let get =
            |id: &str| HttpProfile::parse(HTTP_PROFILES.iter().find(|(k, _)| *k == id).unwrap().1).unwrap();
        let mut sonnen = HttpDriver::new(get("sonnen"), "http://192.0.2.9", None, Some("t0ken".into()));
        sonnen
            .apply(
                &cx,
                "battery",
                Control::PowerSetpoint,
                &Value::Power(Power::watts(-2000.0)),
            )
            .await
            .unwrap();
        let sent = http.sent();
        assert_eq!(sent[0].url, "http://192.0.2.9/api/v2/configurations");
        assert_eq!(sent[1].url, "http://192.0.2.9/api/v2/setpoint/discharge/2000");
        assert!(
            sent[1]
                .headers
                .iter()
                .any(|(k, v)| k == "Auth-Token" && v == "t0ken")
        );
        let mut evse = HttpDriver::new(get("smartevse"), "http://192.0.2.10", None, None);
        evse.apply(
            &cx,
            "charger",
            Control::CurrentLimit,
            &Value::Current(Current::amps(3.0)),
        )
        .await
        .unwrap();
        assert_eq!(http.sent()[2].url, "http://192.0.2.10/settings?mode=4");
        evse.apply(
            &cx,
            "charger",
            Control::CurrentLimit,
            &Value::Current(Current::amps(10.0)),
        )
        .await
        .unwrap();
        assert_eq!(
            http.sent()[3].url,
            "http://192.0.2.10/settings?mode=1&override_current=100"
        );
        // Parameters fill entity ids; reads without a configured entity are left out.
        let mut ha = HttpDriver::new(
            get("homeassistant-switch"),
            "http://192.0.2.11:8123",
            None,
            Some("tok".into()),
        )
        .with_params([("switch".to_string(), "switch.boiler".to_string())].into());
        let caps = &ha.describe().assets[0].capabilities;
        assert_eq!(caps.len(), 2, "{caps:?}");
        ha.apply(&cx, "load", Control::Switch, &Value::Bool(true))
            .await
            .unwrap();
        let last = http.sent().pop().unwrap();
        assert_eq!(
            last.url,
            "http://192.0.2.11:8123/api/services/homeassistant/turn_on"
        );
        assert_eq!(
            last.body.as_deref(),
            Some(br#"{"entity_id":"switch.boiler"}"#.as_slice())
        );
    }

    #[tokio::test]
    async fn http_login_post_reads_and_typed_values() {
        use openhems_driver::Driver;
        use openhems_http::{Response, ScriptedHttp};
        use openhems_model::{Channel, Value};
        let http = std::sync::Arc::new(ScriptedHttp::new());
        let get =
            |id: &str| HttpProfile::parse(HTTP_PROFILES.iter().find(|(k, _)| *k == id).unwrap().1).unwrap();
        let cx =
            openhems_driver::DriverCx::new(std::sync::Arc::new(openhems_driver::SystemClock), http.clone());
        // Session login, then the token as bearer.
        http.on(
            "/api/login/Basic",
            Response::ok(r#"{"email":"a@b.c","token":"T0K","loginTime":"x"}"#),
        );
        http.on("aggregates", Response::ok(r#"{"site":{"instant_power":512.0},"battery":{"instant_power":-1000.0},"solar":{"instant_power":1600.0}}"#));
        http.on("soe", Response::ok(r#"{"percentage":52.5}"#));
        let mut pw = HttpDriver::new(
            get("tesla-powerwall"),
            "https://192.0.2.20",
            Some(("a@b.c".into(), "pw".into())),
            None,
        )
        .with_client(None);
        let u = pw.poll(&cx).await.unwrap();
        let sent = http.sent();
        assert!(String::from_utf8_lossy(sent[0].body.as_deref().unwrap()).contains(r#""password":"pw""#));
        assert!(
            sent[1]
                .headers
                .iter()
                .any(|(k, v)| k == "Authorization" && v == "Bearer T0K")
        );
        assert_eq!(
            u[0].value,
            Value::Power(openhems_units::Power::watts(1000.0)),
            "charging is positive"
        );
        assert!((u[1].value.as_soc().unwrap().as_percent() - 50.0).abs() < 1e-3);
        // POST reads with hex-typed values.
        http.on("lala.cgi", Response::ok(r#"{"ENERGY":{"GUI_BAT_DATA_FUEL_CHARGE":"fl_42480000","GUI_BAT_DATA_POWER":"fl_C3480000","GUI_GRID_POW":"fl_00000000","GUI_INVERTER_POWER":"fl_44960000"}}"#));
        let mut senec = HttpDriver::new(get("senec"), "https://192.0.2.21", None, None).with_client(None);
        let u = senec.poll(&cx).await.unwrap();
        assert_eq!(http.sent().last().unwrap().method, openhems_http::Method::Post);
        let soc = u.iter().find(|x| x.channel == Channel::Soc).unwrap();
        assert!((soc.value.as_soc().unwrap().as_percent() - 50.0).abs() < 1e-9);
        let pv = u.iter().find(|x| x.asset == "pv").unwrap();
        assert_eq!(pv.value, Value::Power(openhems_units::Power::watts(-1200.0)));
    }

    #[test]
    fn ebus_config_parses() {
        let c: DriverConfig = toml::from_str(
            r#"
            driver = "ebus"
            adapter = "ebusd"
            address = "127.0.0.1:8888"
            [[read]]
            channel = "temperature"
            of = "flow"
            dest = 8
            primary = 0xB5
            secondary = 0x09
            request = [0x0D, 0x01, 0x00]
            type = "data2c"
            [[control]]
            control = "temperature_setpoint"
            of = "hot_water"
            dest = 8
            primary = 0xB5
            secondary = 0x09
            request = [0x0E, 0x02, 0x00]
            type = "data2c"
            min = 35.0
            max = 60.0
            "#,
        )
        .unwrap();
        assert!(build(&c, None).is_ok());
    }

    #[test]
    fn bundled_profiles_parse() {
        let mut errs = Vec::new();
        for (id, s) in MODBUS_PROFILES {
            match Profile::parse(s) {
                Ok(p) if &p.id != id => errs.push(format!("{id}: id {} differs from file name", p.id)),
                Ok(_) => {}
                Err(e) => errs.push(format!("{id}: {e}")),
            }
        }
        for (id, s) in HTTP_PROFILES {
            match HttpProfile::parse(s) {
                Ok(p) if &p.id != id => errs.push(format!("{id}: id {} differs from file name", p.id)),
                Ok(_) => {}
                Err(e) => errs.push(format!("{id}: {e}")),
            }
        }
        for (id, s) in MQTT_PROFILES {
            if let Err(e) = toml::from_str::<MqttProfile>(s) {
                errs.push(format!("{id}: {e}"));
            }
        }
        assert!(errs.is_empty(), "{}", errs.join("\n"));
    }

    #[test]
    fn vehicle_and_parameter_configs() {
        let c: DriverConfig = toml::from_str(
            r#"
            driver = "tesla"
            vin = "VIN1"
            client_id = "cid"
            refresh_token = "rt"
            "#,
        )
        .unwrap();
        assert!(matches!(c, DriverConfig::Tesla(ref t) if t.region == "eu" && t.wake_interval_min == 30));
        let c: DriverConfig = toml::from_str(
            r#"
            driver = "http"
            profile = "homeassistant-vehicle"
            base_url = "http://ha:8123"
            params = { soc = "sensor.soc" }
            "#,
        )
        .unwrap();
        assert!(build(&c, None).is_ok());
    }

    #[test]
    fn speedwire_config() {
        let c: DriverConfig = toml::from_str(
            r#"
            driver = "meter"
            protocol = "speedwire"
            transport = "multicast"
            serial = 1900000001
            "#,
        )
        .unwrap();
        assert!(matches!(
            c,
            DriverConfig::Meter {
                protocol: meters::Protocol::Speedwire,
                link: meters::Link::Multicast {
                    serial: Some(1_900_000_001),
                    ..
                },
                ..
            }
        ));
    }

    #[test]
    fn config_builds() {
        let c: DriverConfig = toml::from_str(
            r#"
            driver = "modbus"
            profile = "heidelberg-energy-control"
            transport = "rtu"
            device = "/dev/ttyUSB0"
            baud = 19200
            parity = "even"
            "#,
        )
        .unwrap();
        assert!(build(&c, None).is_ok());
        let c: DriverConfig = toml::from_str(
            r#"
            driver = "sunspec"
            transport = "tcp"
            host = "192.0.2.10"
            "#,
        )
        .unwrap();
        assert!(build(&c, None).is_ok());
        let c: DriverConfig = toml::from_str(
            r#"
            driver = "sg_ready_relays"
            a_key = "switch"
            b_key = "switch"
            [a]
            driver = "shelly"
            host = "192.0.2.20"
            kind = "switch"
            [b]
            driver = "shelly"
            host = "192.0.2.21"
            kind = "switch"
            "#,
        )
        .unwrap();
        assert!(build(&c, None).is_ok());
    }
}

/// A bundled device profile, for choosing one by hand.
#[derive(Clone, Debug, PartialEq)]
pub struct CatalogEntry {
    pub id: &'static str,
    /// `modbus`, `http` or `mqtt`.
    pub driver: &'static str,
    pub vendor: String,
    pub model: String,
    pub products: Vec<String>,
    /// Default Modbus unit id, TCP port and serial settings of the profile.
    pub unit: u8,
    pub defaults: std::collections::BTreeMap<String, toml::Value>,
    /// The HTTP profile uses a secret (API key, token).
    pub secret: bool,
    /// The HTTP profile signs in with a user name and password.
    pub login: bool,
    /// The HTTP profile talks to a fixed cloud address: no host to enter.
    pub cloud: bool,
    /// Other `{name}` placeholders of the HTTP profile (charger id, entity ids, connector).
    pub params: Vec<String>,
    /// Those of `params` that may stay empty.
    pub optional: Vec<String>,
    /// The HTTP profile signs in through OAuth: the form offers "Sign in" and keeps the
    /// refresh token as secret.
    pub oauth: bool,
    /// For built-in drivers: the settings the form asks for, written as they are into
    /// the driver configuration.
    pub fields: Vec<NativeField>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NativeField {
    pub key: &'static str,
    /// `text`, `password`, `number`, `bool`, or `fixed` (not asked; `default` is written).
    pub kind: &'static str,
    pub required: bool,
    pub default: Option<&'static str>,
}

pub(crate) const fn f(
    key: &'static str,
    kind: &'static str,
    required: bool,
    default: Option<&'static str>,
) -> NativeField {
    NativeField {
        key,
        kind,
        required,
        default,
    }
}

const HOST: NativeField = f("host", "text", true, None);

/// Built-in drivers for devices with their own protocol: (driver, vendor, model, products,
/// fields).
#[allow(clippy::type_complexity)]
const NATIVE: &[(&str, &str, &str, &[&str], &[NativeField])] = &[
    (
        "tesla",
        "Tesla",
        "Fleet API",
        &[
            "Tesla Model 3",
            "Tesla Model Y",
            "Tesla Model S",
            "Tesla Model X",
            "Tesla Cybertruck",
        ],
        &[
            f("vin", "text", true, None),
            f("client_id", "text", true, None),
            f("refresh_token", "password", true, None),
            f("region", "text", false, Some("eu")),
            f("command_proxy", "text", false, None),
            f("wake_interval_min", "number", false, Some("30")),
            f("max_age_min", "number", false, Some("360")),
        ],
    ),
    (
        "go_e",
        "go-e",
        "Charger (HTTP API v2)",
        &[
            "go-e Charger Gemini",
            "go-e Charger HOMEfix",
            "go-e Charger HOME+",
        ],
        &[HOST],
    ),
    (
        "keba",
        "KEBA",
        "KeContact P20 / P30 / P40 (UDP)",
        &[
            "KEBA KeContact P30",
            "KEBA KeContact P40",
            "BMW Wallbox",
            "Audi Wallbox",
        ],
        &[HOST],
    ),
    (
        "fronius",
        "Fronius",
        "Solar API (inverters, Smart Meter, battery)",
        &["Fronius Symo", "Fronius Primo", "Fronius GEN24"],
        &[HOST],
    ),
    (
        "opendtu",
        "OpenDTU",
        "Hoymiles / TSUN micro-inverters",
        &["OpenDTU", "OpenDTU-OnBattery"],
        &[HOST, f("password", "password", false, None)],
    ),
    (
        "wattpilot",
        "Fronius",
        "Wattpilot",
        &["Fronius Wattpilot Home", "Fronius Wattpilot Go"],
        &[HOST, f("password", "password", true, None)],
    ),
    (
        "e3dc_rscp",
        "E3/DC",
        "Wallbox behind an E3/DC system (RSCP)",
        &["E3/DC Multi Connect II", "E3/DC Easy Connect", "E3/DC wallbox"],
        &[
            HOST,
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("key", "password", true, None),
            f("wallbox", "number", false, Some("0")),
        ],
    ),
    (
        "openwb_native",
        "openWB",
        "series 1 / 2 hardware, run on the wallbox itself",
        &["openWB series 1", "openWB series 2", "openWB Duo"],
        &[
            f("connector", "number", true, Some("1")),
            f("phases1p3p", "bool", false, Some("false")),
        ],
    ),
    (
        "niko",
        "Niko",
        "Home Control smart plugs (hobby API)",
        &[
            "Niko smart plug 552-80698",
            "Niko smart plug 552-80699",
            "Niko smart plug flush-mounted",
        ],
        &[
            HOST,
            f("token", "password", true, None),
            f("device", "text", true, None),
        ],
    ),
    (
        "evse_master",
        "EVSE Master",
        "Wallboxes for the EVSE Master app (UDP)",
        &["EVSE Master"],
        &[
            f("serial", "text", true, None),
            f("password", "password", true, None),
            f("host", "text", false, None),
        ],
    ),
    (
        "eco_flow",
        "EcoFlow",
        "PowerOcean (developer API)",
        &[
            "EcoFlow PowerOcean",
            "EcoFlow PowerOcean DC Fit",
            "EcoFlow PowerOcean Plus",
        ],
        &[
            f("access_key", "password", true, None),
            f("secret_key", "password", true, None),
            f("serial", "text", true, None),
            f("region", "text", false, Some("auto")),
            f("kind", "fixed", true, Some("powerocean")),
        ],
    ),
    (
        "eco_flow",
        "EcoFlow",
        "Stream (developer API, backup reserve control)",
        &["EcoFlow Stream", "EcoFlow Stream Ultra", "EcoFlow Stream AC Pro"],
        &[
            f("access_key", "password", true, None),
            f("secret_key", "password", true, None),
            f("serial", "text", true, None),
            f("region", "text", false, Some("auto")),
            f("min_soc", "number", false, Some("10")),
            f("max_soc", "number", false, Some("100")),
            f("kind", "fixed", true, Some("stream")),
        ],
    ),
    (
        "eco_flow",
        "EcoFlow",
        "Delta 2 and River 2 series (developer API)",
        &[
            "EcoFlow Delta 2",
            "EcoFlow River 2",
            "EcoFlow River 2 Max",
            "EcoFlow River 2 Pro",
        ],
        &[
            f("access_key", "password", true, None),
            f("secret_key", "password", true, None),
            f("serial", "text", true, None),
            f("region", "text", false, Some("auto")),
            f("kind", "fixed", true, Some("delta2")),
        ],
    ),
    (
        "eco_flow",
        "EcoFlow",
        "Delta 2 Max (developer API)",
        &["EcoFlow Delta 2 Max"],
        &[
            f("access_key", "password", true, None),
            f("secret_key", "password", true, None),
            f("serial", "text", true, None),
            f("region", "text", false, Some("auto")),
            f("kind", "fixed", true, Some("delta2max")),
        ],
    ),
    (
        "eco_flow",
        "EcoFlow",
        "Delta Pro, Delta Max, Delta Mini (developer API)",
        &["EcoFlow Delta Pro", "EcoFlow Delta Max", "EcoFlow Delta Mini"],
        &[
            f("access_key", "password", true, None),
            f("secret_key", "password", true, None),
            f("serial", "text", true, None),
            f("region", "text", false, Some("auto")),
            f("kind", "fixed", true, Some("delta_gen1")),
        ],
    ),
    (
        "eco_flow",
        "EcoFlow",
        "River Max, River Pro (developer API)",
        &["EcoFlow River Max", "EcoFlow River Pro"],
        &[
            f("access_key", "password", true, None),
            f("secret_key", "password", true, None),
            f("serial", "text", true, None),
            f("region", "text", false, Some("auto")),
            f("kind", "fixed", true, Some("river_gen1")),
        ],
    ),
    (
        "eco_flow",
        "EcoFlow",
        "River Mini (developer API)",
        &["EcoFlow River Mini"],
        &[
            f("access_key", "password", true, None),
            f("secret_key", "password", true, None),
            f("serial", "text", true, None),
            f("region", "text", false, Some("auto")),
            f("kind", "fixed", true, Some("river_mini")),
        ],
    ),
    (
        "eco_flow",
        "EcoFlow",
        "Delta 3 Max, Delta 3 Max Plus, Delta Pro 3 (developer API)",
        &[
            "EcoFlow Delta 3 Max",
            "EcoFlow Delta 3 Max Plus",
            "EcoFlow Delta Pro 3",
        ],
        &[
            f("access_key", "password", true, None),
            f("secret_key", "password", true, None),
            f("serial", "text", true, None),
            f("region", "text", false, Some("auto")),
            f("kind", "fixed", true, Some("delta3")),
        ],
    ),
    (
        "eco_flow",
        "EcoFlow",
        "Delta Pro Ultra (developer API)",
        &["EcoFlow Delta Pro Ultra"],
        &[
            f("access_key", "password", true, None),
            f("secret_key", "password", true, None),
            f("serial", "text", true, None),
            f("region", "text", false, Some("auto")),
            f("kind", "fixed", true, Some("delta_pro_ultra")),
        ],
    ),
    (
        "eco_flow",
        "EcoFlow",
        "PowerStream micro-inverter (developer API)",
        &["EcoFlow PowerStream 600W", "EcoFlow PowerStream 800W"],
        &[
            f("access_key", "password", true, None),
            f("secret_key", "password", true, None),
            f("serial", "text", true, None),
            f("region", "text", false, Some("auto")),
            f("kind", "fixed", true, Some("powerstream")),
        ],
    ),
    (
        "eco_flow",
        "EcoFlow",
        "Smart Plug (developer API)",
        &["EcoFlow Smart Plug"],
        &[
            f("access_key", "password", true, None),
            f("secret_key", "password", true, None),
            f("serial", "text", true, None),
            f("region", "text", false, Some("auto")),
            f("kind", "fixed", true, Some("smart_plug")),
        ],
    ),
    (
        "rct",
        "RCT Power",
        "Power Storage DC / AC (TCP 8899)",
        &[
            "RCT Power Storage DC",
            "RCT Power Storage AC",
            "RCT Power Inverter",
        ],
        &[
            HOST,
            f("port", "number", false, Some("8899")),
            f("min_soc", "number", false, Some("10")),
            f("max_soc", "number", false, Some("100")),
            f("charge_w", "number", false, Some("5000")),
        ],
    ),
    (
        "com_lynx",
        "Danfoss",
        "TripleLynx TLX over ComLynx (RS485)",
        &[
            "Danfoss TripleLynx TLX",
            "Danfoss TripleLynx TLX+",
            "IBC ServeMaster TLX",
        ],
        &[
            f("device", "text", false, Some("/dev/ttyUSB0")),
            f("host", "text", false, None),
            f("port", "number", false, None),
            f("node", "text", false, None),
        ],
    ),
    (
        "zendure",
        "Zendure",
        "SolarFlow / Hyper (Zendure developer access)",
        &[
            "Zendure Hyper 2000",
            "Zendure SolarFlow Hub 1200",
            "Zendure SolarFlow Hub 2000",
        ],
        &[
            f("account", "text", true, None),
            f("serial", "text", true, None),
            f("region", "text", false, Some("EU")),
        ],
    ),
    (
        "sma_speedwire",
        "SMA",
        "Inverter over Speedwire (without Modbus)",
        &[
            "SMA Inverter (Speedwire)",
            "SMA Sunny Boy (Speedwire)",
            "SMA Sunny Tripower (Speedwire)",
            "SMA Smart Energy Hybrid Inverter (Speedwire)",
        ],
        &[
            HOST,
            f("password", "password", false, Some("0000")),
            f("dc", "bool", false, Some("false")),
        ],
    ),
    (
        "volkszaehler_ws",
        "Volkszähler",
        "Push server (WebSocket)",
        &["Volkszähler WebSocket API"],
        &[
            HOST,
            f("port", "number", false, Some("8082")),
            f("uuid", "text", true, None),
        ],
    ),
    (
        "tibber_pulse",
        "Tibber",
        "Pulse (live data through the Tibber API)",
        &["Tibber Pulse", "Tibber Pulse IR", "Tibber Pulse P1"],
        &[f("token", "password", true, None), f("home", "text", false, None)],
    ),
    (
        "kaco_nh3",
        "KACO",
        "blueplanet hybrid NH3",
        &["KACO blueplanet hybrid NH3"],
        &[
            HOST,
            f("battery", "number", false, Some("1")),
            f("serial", "text", false, None),
            f("charge_w", "number", false, Some("5000")),
        ],
    ),
    (
        "hoymiles_dtu",
        "Hoymiles",
        "DTU-Pro / DTU-Pro-S (Modbus TCP)",
        &[
            "Hoymiles HMT Series with DTU PRO S",
            "Hoymiles HMS Series with DTU PRO S",
            "Hoymiles DTU-Pro",
        ],
        &[
            HOST,
            f("port", "number", false, Some("502")),
            f("unit", "number", false, Some("1")),
        ],
    ),
    (
        "sunspec",
        "SunSpec",
        "Inverters, meters and storage over SunSpec Modbus TCP",
        &[
            "SunSpec inverter",
            "SunSpec meter",
            "SunSpec hybrid inverter",
            "Enphase IQ Gateway (Modbus)",
            "Fronius Argeno",
            "Fronius Verto Plus (meter unit 200)",
            "KEBA KeContact E10",
            "Kostal Smart Energy Meter (unit 71)",
            "SolarEdge Inverter (port 1502)",
        ],
        &[
            f("transport", "fixed", true, Some("tcp")),
            HOST,
            f("port", "number", false, Some("502")),
            f("unit", "number", false, Some("1")),
            f("invert_meter", "bool", false, Some("false")),
        ],
    ),
    (
        "nrgkick_ble",
        "NRGkick",
        "first generation over Bluetooth (Linux with BlueZ)",
        &["NRGkick 16A", "NRGkick 32A", "NRGkick Bluetooth"],
        &[
            f("mac", "text", true, None),
            f("pin", "password", true, None),
            f("adapter", "text", false, Some("hci0")),
        ],
    ),
    (
        "bluetti_ble",
        "BLUETTI",
        "Power stations over Bluetooth (first generation, Linux with BlueZ)",
        &[
            "BLUETTI AC200M",
            "BLUETTI AC300",
            "BLUETTI EB3A",
            "BLUETTI EP500",
            "BLUETTI EP500Pro",
        ],
        &[
            f("mac", "text", true, None),
            f("adapter", "text", false, Some("hci0")),
        ],
    ),
    (
        "renogy_ble",
        "Renogy",
        "Charge controllers with BT-1 or BT-2 module (Bluetooth, Linux with BlueZ)",
        &["Renogy Rover", "Renogy Wanderer", "Renogy BT-1", "Renogy BT-2"],
        &[
            f("kind", "fixed", true, Some("controller")),
            f("mac", "text", true, None),
            f("unit_id", "number", false, Some("255")),
            f("adapter", "text", false, Some("hci0")),
        ],
    ),
    (
        "renogy_ble",
        "Renogy",
        "DC-DC chargers with BT-1 or BT-2 module (Bluetooth, Linux with BlueZ)",
        &["Renogy DCC", "Renogy RBC"],
        &[
            f("kind", "fixed", true, Some("dcc")),
            f("mac", "text", true, None),
            f("unit_id", "number", false, Some("255")),
            f("adapter", "text", false, Some("hci0")),
        ],
    ),
    (
        "renogy_ble",
        "Renogy",
        "Smart Shunt 300 (Bluetooth, Linux with BlueZ)",
        &["Renogy Smart Shunt 300"],
        &[
            f("kind", "fixed", true, Some("shunt")),
            f("mac", "text", true, None),
            f("adapter", "text", false, Some("hci0")),
        ],
    ),
    (
        "pulsatrix",
        "pulsatrix",
        "SECC charge controller",
        &["pulsatrix SECC", "Wallboxes with pulsatrix controller"],
        &[HOST],
    ),
    (
        "tuya",
        "Tuya",
        "Smart plugs (local protocol)",
        &[
            "Tuya Smart Plug",
            "Smart Life plug",
            "Nedis SmartLife plug",
            "Blitzwolf plug",
        ],
        &[
            HOST,
            f("device_id", "text", true, None),
            f("local_key", "password", true, None),
            f("kind", "fixed", true, Some("plug")),
        ],
    ),
    (
        "tuya",
        "Tuya",
        "Heat pumps, mostly pool heat pumps (local protocol)",
        &[
            "Fairland Inverter Plus",
            "Poolex Dreamline",
            "Adlar Castra",
            "Tuya pool heat pump",
        ],
        &[
            HOST,
            f("device_id", "text", true, None),
            f("local_key", "password", true, None),
            f("kind", "fixed", true, Some("heat_pump")),
            f("switch_dp", "text", false, Some("1")),
            f("water_dp", "text", false, None),
            f("outdoor_dp", "text", false, None),
            f("setpoint_dp", "text", false, None),
            f("power_dp", "text", false, None),
            f("temp_scale", "number", false, Some("1")),
        ],
    ),
    (
        "tuya",
        "dé",
        "Wallbox / mobile charger (Tuya)",
        &[
            "dé Mobile Wallbox",
            "dé Portable EV Charger",
            "dé Wallbox 7 kW",
            "dé Wallbox 11 kW",
            "dé Wallbox 22 kW",
        ],
        &[
            HOST,
            f("device_id", "text", true, None),
            f("local_key", "password", true, None),
            f("kind", "fixed", true, Some("depow")),
        ],
    ),
    (
        "tuya",
        "Feyree",
        "Wallbox / portable charger (Tuya)",
        &[
            "Feyree Wallbox",
            "Feyree Portable EV Charger",
            "Absina Wallbox",
            "Goodcell EV Charger",
            "Kolan EV Charger",
        ],
        &[
            HOST,
            f("device_id", "text", true, None),
            f("local_key", "password", true, None),
            f("kind", "fixed", true, Some("feyree")),
        ],
    ),
    (
        "tuya",
        "Powerness",
        "Balcony battery (Tuya, local protocol 3.4)",
        &["Powerness M01", "EPP BES 1.5 kWh", "DMEGC balcony battery"],
        &[
            HOST,
            f("device_id", "text", true, None),
            f("local_key", "password", true, None),
            f("kind", "fixed", true, Some("powerness")),
        ],
    ),
    (
        "tapo",
        "TP-Link",
        "Tapo smart plugs (KLAP)",
        &[
            "TP-Link Tapo P100",
            "TP-Link Tapo P110",
            "TP-Link Tapo P115",
            "TP-Link Tapo P300",
        ],
        &[
            HOST,
            f("username", "text", true, None),
            f("password", "password", true, None),
        ],
    ),
    (
        "kasa",
        "TP-Link",
        "Kasa smart plugs and strips",
        &["TP-Link HS100", "TP-Link HS110", "TP-Link KP115", "TP-Link HS300"],
        &[HOST, f("outlet", "number", false, None)],
    ),
    (
        "shelly",
        "Shelly",
        "Switches and plugs, Gen2 and later",
        &[
            "Shelly Plus 1",
            "Shelly Plus 1PM",
            "Shelly Plus 2PM",
            "Shelly Pro 1",
            "Shelly Pro 1PM",
            "Shelly Pro 2PM",
            "Shelly Pro 4PM",
            "Shelly 1PM Mini",
            "Shelly PM Mini",
            "Shelly 1 Gen3",
            "Shelly 1PM Gen3",
            "Shelly 1PM Gen4",
            "Shelly Plus Plug S",
            "Shelly Plug S Gen3",
            "Shelly Plug M",
            "Shelly Outdoor Plug S",
        ],
        &[
            HOST,
            f("username", "text", false, None),
            f("password", "password", false, None),
            f("kind", "fixed", true, Some("switch")),
        ],
    ),
    (
        "shelly",
        "Shelly",
        "Three-phase energy meter",
        &["Shelly Pro 3EM", "Shelly 3EM-63T Gen3", "Shelly 3EM-63W Gen3"],
        &[
            HOST,
            f("username", "text", false, None),
            f("password", "password", false, None),
            f("invert", "bool", false, None),
            f("kind", "fixed", true, Some("three_phase_meter")),
        ],
    ),
    (
        "shelly",
        "Shelly",
        "Relays and plugs, first generation",
        &[
            "Shelly 1",
            "Shelly 1PM",
            "Shelly 2.5",
            "Shelly Plug",
            "Shelly Plug S",
        ],
        &[
            HOST,
            f("username", "text", false, None),
            f("password", "password", false, None),
            f("kind", "fixed", true, Some("gen1_relay")),
        ],
    ),
    (
        "shelly",
        "Shelly",
        "Energy meters, first generation",
        &["Shelly EM", "Shelly 3EM"],
        &[
            HOST,
            f("username", "text", false, None),
            f("password", "password", false, None),
            f("invert", "bool", false, None),
            f("kind", "fixed", true, Some("gen1_meter")),
        ],
    ),
    (
        "sigenergy",
        "Sigenergy",
        "SigenStor, Sigen Hybrid and PV inverters",
        &[
            "Sigenergy SigenStor",
            "Sigenergy SigenStor EC",
            "Sigenergy Sigen Hybrid",
            "Sigenergy Sigen PV Max",
            "Sigenergy EVAC",
        ],
        &[
            HOST,
            f("port", "number", false, Some("502")),
            f("unit", "number", false, None),
        ],
    ),
    (
        "meter",
        "SMA",
        "Energy Meter and Sunny Home Manager (Speedwire)",
        &[
            "SMA Energy Meter",
            "SMA Energy Meter 2.0",
            "SMA Sunny Home Manager 2.0",
        ],
        &[
            f("protocol", "fixed", true, Some("speedwire")),
            f("transport", "fixed", true, Some("multicast")),
            f("serial", "number", false, None),
        ],
    ),
    (
        "ocpp",
        "OCPP",
        "Charge points with OCPP 1.6J or 2.0.1",
        &[
            "Any OCPP charge point",
            "Growatt THOR 7AS",
            "Growatt THOR 11AS",
            "Growatt THOR 22AS",
            "Growatt THOR",
            "GivEnergy EV Charger",
        ],
        &[
            f("charge_point", "text", true, None),
            f("max_current", "number", false, Some("16")),
        ],
    ),
    (
        "ocpp",
        "IES",
        "Keywatt DC charger (OCPP 1.6, power limit by configuration key)",
        &["IES Keywatt Single CCS"],
        &[
            f("charge_point", "text", true, None),
            f("max_current", "number", false, Some("16")),
            f("power_limit_key", "fixed", true, Some("PowerLimit")),
        ],
    ),
    (
        "semp",
        "SMA",
        "SEMP devices (Sunny Home Manager protocol)",
        &["SEMP compatible", "SMA Sunny Home Manager devices"],
        &[f("url", "text", true, None)],
    ),
    (
        "apsystems_ecu",
        "APsystems",
        "ECU gateway for micro inverters",
        &[
            "APsystems ECU-R",
            "APsystems ECU-B",
            "APsystems ECU-C",
            "APsystems DS3",
            "APsystems QS1",
            "APsystems YC600",
        ],
        &[HOST],
    ),
    ("earn_e", "EARN-E", "P1 Meter", &["EARN-E P1 Meter"], &[HOST]),
    (
        "fusion_solar",
        "Huawei",
        "FusionSolar (Northbound API of the portal)",
        &[
            "Huawei SUN2000",
            "Huawei SUN2000 M1",
            "Huawei LUNA2000",
            "Huawei FusionSolar",
            "Huawei Smart Power Sensor DTSU666-H",
        ],
        &[
            f("host", "text", true, Some("https://eu5.fusionsolar.huawei.com")),
            f("user", "text", true, None),
            f("system_code", "password", true, None),
            f("station_code", "text", false, None),
        ],
    ),
    (
        "hinen",
        "Hinen",
        "Inverters and batteries (Hinen Open API)",
        &["Hinen hybrid inverter", "Hinen battery storage", "Hinen inverter"],
        &[
            f("client_id", "text", true, None),
            f("client_secret", "password", true, None),
            f("redirect_uri", "text", true, None),
            f("device_id", "text", false, None),
            f("credentials", "hidden", false, None),
        ],
    ),
    (
        "powervault",
        "Powervault",
        "Batteries (local API or Powervault cloud)",
        &[
            "Powervault P3",
            "Powervault P4",
            "Powervault P5",
            "Powervault battery",
        ],
        &[
            f("host", "text", false, None),
            f("api_key", "password", false, None),
            f("unit_id", "text", false, None),
        ],
    ),
    (
        "felicity",
        "Felicity Solar",
        "Batteries with WiFi module (local)",
        &[
            "Felicity Solar FLA48300",
            "Felicity Solar FLB48314",
            "Felicity Solar LUX-Y",
            "Felicity Solar battery",
        ],
        &[HOST],
    ),
    (
        "solax_micro",
        "SolaX",
        "X1 Micro (local)",
        &[
            "SolaX X1-Micro 2 in 1",
            "SolaX X1 Micro",
            "SolaX X1-Micro 600",
            "SolaX X1-Micro 800",
        ],
        &[
            HOST,
            f("serial", "text", true, None),
            f("rated_power", "number", false, Some("800")),
        ],
    ),
    (
        "chargeu",
        "CHARGEU",
        "Charging stations (web interface)",
        &["CHARGEU base 32A", "CHARGEU base", "CHARGEU portable"],
        &[HOST],
    ),
    (
        "homevolt",
        "Homevolt",
        "Battery (local API)",
        &["Tibber Homevolt", "Homevolt Battery", "Homevolt EMS"],
        &[HOST, f("password", "password", false, None)],
    ),
    (
        "smgw",
        "Theben",
        "Conexa smart meter gateway (HAN)",
        &["Theben Conexa 3.0", "Theben Conexa", "Theben SMGW"],
        &[
            f("vendor", "fixed", true, Some("theben")),
            f("host", "text", true, None),
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("gateway_id", "text", true, None),
        ],
    ),
    (
        "smgw",
        "EMH",
        "CASA smart meter gateway (HAN)",
        &["EMH CASA 1.1", "EMH CASA", "EMH SMGW"],
        &[
            f("vendor", "fixed", true, Some("emh")),
            f("host", "text", true, None),
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("meter_id", "text", false, None),
        ],
    ),
    (
        "smgw",
        "PPC",
        "Smart meter gateway (HAN)",
        &[
            "PPC LTE Smart Meter Gateway",
            "PPC SMGW",
            "Power Plus Communications SMGW",
        ],
        &[
            f("vendor", "fixed", true, Some("ppc")),
            f("host", "text", true, None),
            f("username", "text", true, None),
            f("password", "password", true, None),
        ],
    ),
    (
        "sun_power",
        "SunPower",
        "PV Supervisor (PVS5, PVS6)",
        &[
            "SunPower PVS6",
            "SunPower PVS5",
            "SunPower SunVault",
            "SunStrong PVS6",
        ],
        &[HOST, f("pvs_password", "password", true, None)],
    ),
    (
        "giv_energy",
        "GivEnergy",
        "Hybrid and AC-coupled inverters (single phase, data adapter)",
        &[
            "GivEnergy Hybrid Gen 1",
            "GivEnergy Hybrid Gen 2",
            "GivEnergy Hybrid Gen 3",
            "GivEnergy AC Coupled",
            "GivEnergy All in One",
            "GivEnergy Giv-HY",
            "GivEnergy Giv-AC",
        ],
        &[HOST],
    ),
    (
        "powersensor",
        "Powersensor",
        "Plug with mains and solar sensors",
        &["Powersensor plug", "Powersensor sensor", "Powersensor"],
        &[HOST],
    ),
    (
        "plugwise",
        "Plugwise",
        "Smile P1",
        &["Plugwise Smile P1", "Plugwise P1"],
        &[HOST, f("smile_id", "password", true, None)],
    ),
    (
        "myenergi",
        "myenergi",
        "zappi (myenergi cloud)",
        &["myenergi zappi", "zappi v2", "zappi 2.1"],
        &[
            f("hub", "text", true, None),
            f("api_key", "password", true, None),
            f("zappi", "text", true, None),
        ],
    ),
    (
        "pod_point",
        "Pod Point",
        "Solo, Solo 3, Solo 3S (Pod Point cloud)",
        &["Pod Point Solo", "Pod Point Solo 3", "Pod Point Solo 3S"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
        ],
    ),
    (
        "hypervolt",
        "Hypervolt",
        "Home 2.0, Home 3, Home 3 Pro (Hypervolt cloud)",
        &[
            "Hypervolt Home 2.0",
            "Hypervolt Home 3",
            "Hypervolt Home 3 Pro",
            "Hypervolt",
        ],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("client_id", "text", true, None),
            f("charger_id", "text", false, None),
        ],
    ),
    (
        "chargebig",
        "chargeBIG",
        "Charge points (chargeBIG cloud)",
        &["chargeBIG", "chargeBIG carica"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("charge_point", "text", false, None),
        ],
    ),
    (
        "smappee_ev",
        "Smappee",
        "EV chargers and site measurement (Smappee dashboard)",
        &[
            "Smappee EV Wall",
            "Smappee EV Wall Home",
            "Smappee EV One",
            "Smappee EV Base",
            "Smappee Infinity",
        ],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("station_serial", "text", false, None),
        ],
    ),
    (
        "ep_cube",
        "Canadian Solar",
        "EP Cube home batteries (EP Cube cloud; region eu, jp or us; access token from the app)",
        &[
            "EP Cube",
            "EP Cube 1.0",
            "EP Cube 2.0",
            "Canadian Solar EP Cube",
            "EP Cube (North America)",
        ],
        &[
            f("region", "text", false, Some("eu")),
            f("sg_sn", "text", true, None),
            f("token", "password", true, None),
        ],
    ),
    (
        "evduty",
        "EVduty",
        "Wallboxes (EVduty cloud)",
        &[
            "EVduty Smart-30",
            "EVduty Smart-40",
            "EVduty Smart-Pro",
            "EVduty wallbox",
        ],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("station", "text", false, None),
            f("terminal", "text", false, None),
        ],
    ),
    (
        "sunology",
        "Sunology",
        "STREAM Connect hub (local WebSocket)",
        &[
            "Sunology STREAM Connect",
            "Sunology PLAY Max",
            "Sunology STOREY",
            "Sunology KYP",
        ],
        &[HOST, f("port", "number", false, Some("20199"))],
    ),
    (
        "xcc",
        "AC Heating",
        "XCC heat pump controller with photovoltaics manager (web interface)",
        &["AC Heating XCC"],
        &[
            HOST,
            f("username", "text", false, Some("xcc")),
            f("password", "password", false, Some("xcc")),
        ],
    ),
    (
        "dess",
        "DESS Monitor",
        "Inverters with Eybond and similar data collectors (DESS Monitor, SmartESS or ShineMonitor cloud)",
        &[
            "EASUN hybrid inverter",
            "ANENJI hybrid inverter",
            "PowMr hybrid inverter",
            "MUST PH18",
            "SRNE SR-EOV24",
            "Axpert MKS IV",
            "iSolar SMH-III",
            "WKS Evo MAX II",
            "Eybond data collector",
        ],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("service", "text", false, Some("dessmonitor")),
            f("serial", "text", false, None),
        ],
    ),
    (
        "energyflip",
        "EnergyFlip",
        "Meter readers (EnergyFlip cloud, formerly Huisbaasje)",
        &["EnergyFlip", "Huisbaasje"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
        ],
    ),
    (
        "heat_meter",
        "Landis+Gyr",
        "Ultraheat heat meters (optical probe on a serial port)",
        &["Landis+Gyr Ultraheat T550", "Landis+Gyr Ultraheat UH50"],
        &[
            f("kind", "fixed", true, Some("ultraheat")),
            f("device_path", "text", true, Some("/dev/ttyUSB0")),
        ],
    ),
    (
        "heat_meter",
        "Kamstrup",
        "403 heat meters (optical probe on a serial port)",
        &["Kamstrup MULTICAL 403", "Kamstrup 403"],
        &[
            f("kind", "fixed", true, Some("kamstrup")),
            f("device_path", "text", true, Some("/dev/ttyUSB0")),
        ],
    ),
    (
        "optolink",
        "Viessmann",
        "Vitotronic 100 KC2 boiler controllers through an Optolink adapter (serial port)",
        &["Viessmann Vitotronic 100 KC2", "Viessmann Optolink"],
        &[f("device_path", "text", true, Some("/dev/ttyUSB0"))],
    ),
    (
        "samsung_ess",
        "Samsung SDI",
        "Home storage (local web interface)",
        &["Samsung SDI ESS"],
        &[HOST],
    ),
    (
        "one_wire",
        "1-Wire",
        "Temperature sensors through the Linux w1 subsystem (GPIO or USB adapter)",
        &["DS18B20", "DS18S20", "DS1822", "MAX31850"],
        &[
            f("sensor", "text", true, None),
            f("role", "text", false, Some("room")),
        ],
    ),
    (
        "rev_pi",
        "KUNBUS",
        "Revolution Pi digital outputs and inputs (process image, on the device itself)",
        &[
            "Revolution Pi Connect",
            "Revolution Pi Core",
            "Revolution Pi DIO",
            "Revolution Pi DO",
            "Revolution Pi DI",
        ],
        &[
            f("output", "text", true, Some("O_1")),
            f("input", "text", false, None),
        ],
    ),
    (
        "kaco_hybrid10",
        "KACO",
        "blueplanet hybrid 10.0 TL3 (EDCOM, local network)",
        &["KACO blueplanet hybrid 10.0 TL3"],
        &[
            HOST,
            f("password", "password", false, Some("user")),
            f("ident_key", "password", false, None),
            f("external_sensor", "bool", false, Some("false")),
        ],
    ),
    (
        "sma_ennexos",
        "SMA",
        "ennexOS devices (local web API)",
        &[
            "SMA Sunny Tripower X15",
            "SMA Sunny Tripower X25",
            "SMA Sunny Tripower X60",
            "SMA Sunny Tripower Hybrid X",
            "SMA Data Manager M",
        ],
        &[
            HOST,
            f("username", "text", true, None),
            f("password", "password", true, None),
        ],
    ),
    (
        "goodwe_sec1000",
        "GoodWe",
        "Smart Energy Controller (TCP, port 1234)",
        &["GoodWe SEC1000", "GoodWe SEC1000S"],
        &[HOST, f("port", "number", false, Some("1234"))],
    ),
    (
        "powerpal_ble",
        "Powerpal",
        "Energy monitor on the meter's pulse LED (Bluetooth, Linux with BlueZ)",
        &["Powerpal"],
        &[
            f("mac", "text", true, None),
            f("pairing_code", "number", true, None),
            f("pulses_per_kwh", "number", false, Some("1000")),
            f("adapter", "text", false, Some("hci0")),
        ],
    ),
    (
        "owl_cm160",
        "OWL",
        "Energy monitor with USB receiver (current clamp)",
        &["OWL CM160"],
        &[
            f("device_path", "text", true, Some("/dev/ttyUSB0")),
            f("voltage", "number", false, Some("230")),
        ],
    ),
    (
        "lightwave_energy",
        "LightwaveRF",
        "Energy monitor through the Link hub (UDP broadcast)",
        &["LightwaveRF energy monitor", "LightwaveRF Link"],
        &[f("host", "text", false, None)],
    ),
    (
        "pace_bms",
        "Pace",
        "Battery packs with Pace BMS (RS232, direct or through a serial-to-network converter)",
        &["Pace BMS", "Gobel Power battery (Pace BMS)"],
        &[
            f("host", "text", false, None),
            f("port", "number", false, Some("8899")),
            f("device_path", "text", false, None),
            f("baud", "number", false, Some("115200")),
        ],
    ),
    (
        "charge_amps",
        "Charge Amps",
        "Chargers (Charge Amps cloud API)",
        &["Charge Amps Halo", "Charge Amps Aura"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("api_key", "password", true, None),
            f("charger", "text", false, None),
            f("connector", "number", false, Some("1")),
        ],
    ),
    (
        "charge_point",
        "ChargePoint",
        "Home Flex (ChargePoint cloud)",
        &["ChargePoint Home Flex"],
        &[
            f("username", "text", true, None),
            f("password", "password", false, None),
            f("token", "password", false, None),
            f("charger", "text", false, None),
        ],
    ),
    (
        "wallbox_ble",
        "Wallbox",
        "Pulsar over Bluetooth (Linux with BlueZ)",
        &["Wallbox Pulsar", "Wallbox Pulsar Plus"],
        &[
            f("mac", "text", true, None),
            f("adapter", "text", false, Some("hci0")),
        ],
    ),
    (
        "wallbox_gateway",
        "Wallbox",
        "Pulsar through an ESP32 BLE gateway",
        &["Wallbox Pulsar", "Wallbox Pulsar Plus"],
        &[
            HOST,
            f("username", "text", false, None),
            f("password", "password", false, None),
        ],
    ),
    (
        "esphome_tesla",
        "Tesla",
        "Vehicle over Bluetooth through an ESP32 with ESPHome Tesla BLE",
        &["ESPHome Tesla BLE (Tesla vehicles)"],
        &[
            HOST,
            f("port", "number", false, Some("6053")),
            f("api_key", "password", false, None),
            f("password", "password", false, None),
        ],
    ),
    (
        "esphome_device",
        "ESPHome",
        "Any device with ESPHome (native API)",
        &[
            "ESPHome devices",
            "CircuitSetup Expandable 6 Channel ESP32 Energy Meter",
        ],
        &[
            HOST,
            f("port", "number", false, Some("6053")),
            f("api_key", "password", false, None),
            f("password", "password", false, None),
            f("asset_kind", "text", false, Some("grid")),
            f("power_entity", "text", false, None),
            f("power_unit", "text", false, Some("W")),
            f("negate", "bool", false, None),
            f("soc_entity", "text", false, None),
            f("energy_in_entity", "text", false, None),
            f("energy_out_entity", "text", false, None),
            f("switch_entity", "text", false, None),
        ],
    ),
    (
        "rego",
        "Rego",
        "Rego 6xx heat pump controller (serial)",
        &["Rego 600", "Rego 636", "Rego 637"],
        &[
            f("host", "text", false, None),
            f("port", "number", false, Some("9500")),
            f("device_path", "text", false, None),
        ],
    ),
    (
        "smart_guard",
        "Meier Tobler",
        "SmartGuard 2.0 (local API)",
        &["Meier Tobler SmartGuard 2.0"],
        &[HOST],
    ),
    (
        "daikin_hot_water",
        "Daikin",
        "Heat pump hot water with AirBase controller (local)",
        &["Daikin AirBase hot water", "Daikin BRP15B61"],
        &[HOST],
    ),
    (
        "d3net",
        "Daikin",
        "VRV / Sky Air indoor units through the DIII-Net Modbus adapter",
        &["Daikin DTA116A51", "Daikin VRV"],
        &[
            HOST,
            f("port", "number", false, Some("502")),
            f("unit_id", "number", false, Some("1")),
            f("indoor_unit", "number", false, Some("0")),
        ],
    ),
    (
        "toon",
        "Eneco",
        "Toon with meter adapter (local)",
        &["Eneco Toon"],
        &[HOST],
    ),
    (
        "t_smart",
        "T-Smart",
        "Immersion heater thermostat (local)",
        &["T-Smart thermostat"],
        &[HOST],
    ),
    (
        "smartbox",
        "Helki",
        "Electric heaters with Smartbox (cloud)",
        &[
            "Haverland Smartbox",
            "Ducasa Smartbox",
            "Elnur Smartbox",
            "Climastar Smartbox",
            "Lucht LHZ Smartbox",
            "Technotherm Smartbox",
        ],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("server", "text", false, Some("api")),
            f("client", "password", false, None),
        ],
    ),
    (
        "bromic",
        "Bromic",
        "Outdoor heaters through the Smart Heat Link (RS232)",
        &["Bromic Smart Heat Link"],
        &[
            f("device_path", "text", true, None),
            f("id_location", "number", true, Some("1")),
            f("controller", "text", false, Some("onoff")),
            f("rated_power", "number", false, None),
        ],
    ),
    (
        "max_smart",
        "Max Hauri",
        "MaxSmart power strips and plugs (local)",
        &["Max Hauri MaxSmart"],
        &[
            HOST,
            f("outlet", "number", false, Some("0")),
            f("serial", "text", false, None),
        ],
    ),
    (
        "home_wizard_v2",
        "HomeWizard",
        "P1 meter, kWh meter, Plug-In Battery and Energy Socket (local API v2)",
        &[
            "HomeWizard P1 meter",
            "HomeWizard kWh meter",
            "HomeWizard Plug-In Battery",
            "HomeWizard Energy Socket",
        ],
        &[HOST, f("token", "password", false, None)],
    ),
    (
        "fhe_solar",
        "FHE",
        "Micro inverters through the FHE cloud",
        &["FHE Master 1000"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
        ],
    ),
    (
        "solar_buffer",
        "SolarBuffer",
        "Hot water boilers through the SolarBuffer hub (local)",
        &["SolarBuffer"],
        &[
            HOST,
            f("port", "number", false, Some("5001")),
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("device_id", "text", false, None),
        ],
    ),
    (
        "kraft_plugg",
        "Haugaland Kraft",
        "KraftPlugg HAN reader through Mitt Hjem (cloud, import only)",
        &["KraftPlugg"],
        &[
            f("phone", "text", true, None),
            f("sms_code", "text", false, None),
            f("device_id", "text", false, None),
        ],
    ),
    (
        "obi_energy",
        "OBI",
        "ENERGY TRACKER sensors and outlets (cloud)",
        &["OBI ENERGY TRACKER Sensor", "OBI ENERGY TRACKER Outlet"],
        &[
            f("device_id", "text", false, None),
            f("credentials", "hidden", false, None),
        ],
    ),
    (
        "emporia",
        "Emporia",
        "Energy monitors (cloud)",
        &["Emporia Vue 2", "Emporia Vue 3"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("kind", "fixed", true, Some("monitor")),
            f("device_id", "text", false, None),
        ],
    ),
    (
        "emporia",
        "Emporia",
        "EV chargers (cloud)",
        &["Emporia EV Charger"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("kind", "fixed", true, Some("charger")),
            f("device_id", "text", false, None),
        ],
    ),
    (
        "emporia",
        "Emporia",
        "Smart outlets (cloud)",
        &["Emporia Smart Plug"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("kind", "fixed", true, Some("outlet")),
            f("device_id", "text", false, None),
        ],
    ),
    (
        "emporia",
        "Emporia",
        "Vehicles linked in the Emporia app (cloud)",
        &[],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("kind", "fixed", true, Some("vehicle")),
            f("device_id", "text", false, None),
        ],
    ),
    (
        "eleven_energy",
        "Eleven Energy",
        "Hybrid inverters with battery (cloud API key)",
        &["Eleven Energy hybrid inverter"],
        &[
            f("token", "password", true, None),
            f("device_id", "text", false, None),
        ],
    ),
    (
        "beem",
        "Beem",
        "Beem Battery with solar panels (cloud)",
        &["Beem Battery"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("serial", "text", false, None),
        ],
    ),
    (
        "smart_pv_router",
        "Smart Electromation",
        "Smart PV-Router solar diverter (local)",
        &["Smart PV-Router", "Smart PV-Router Hybride"],
        &[
            HOST,
            f("outlet", "number", false, Some("1")),
            f("rated_power", "number", false, None),
        ],
    ),
    (
        "gne",
        "GNE",
        "Micro inverters through the GNE open API (cloud)",
        &["GNE micro inverter"],
        &[
            f("client_id", "text", true, None),
            f("client_secret", "password", true, None),
            f("device_id", "text", true, None),
        ],
    ),
    (
        "weg_solar",
        "WEG",
        "Solar inverters through the WEG Solar Portal API (cloud)",
        &["WEG Solar Portal"],
        &[
            f("api_key", "password", true, None),
            f("client_secret", "password", true, None),
            f("device_id", "text", false, None),
        ],
    ),
    (
        "fronius_solarweb",
        "Fronius",
        "Systems through the Solar.web Query API (cloud)",
        &["Fronius Solar.web"],
        &[
            f("client_id", "text", true, None),
            f("client_secret", "password", true, None),
            f("username", "text", false, None),
            f("password", "password", false, None),
            f("device_id", "text", false, None),
        ],
    ),
    (
        "foxess_cloud",
        "FoxESS",
        "Inverters through the FoxESS Cloud OpenAPI (also Waaree Digital)",
        &["FoxESS Cloud", "Waaree Digital"],
        &[
            f("api_key", "password", true, None),
            f("serial", "text", false, None),
            f("server", "text", false, Some("https://www.foxesscloud.com")),
        ],
    ),
    (
        "saj_esolar",
        "SAJ",
        "Inverters and H1 storage through the eSolar portal (cloud)",
        &["SAJ eSolar", "Greenheiss eSolar"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("device_id", "text", false, None),
            f("server", "text", false, Some("fop.saj-electric.com/saj")),
        ],
    ),
    (
        "saj_ble",
        "SAJ",
        "Inverters with the MC20 Bluetooth module (local)",
        &["SAJ MC20"],
        &[
            f("mac", "text", true, None),
            f("adapter", "text", false, Some("hci0")),
        ],
    ),
    (
        "growatt_shiner",
        "Growatt",
        "Inverters on the Growatt Shiner cloud",
        &["Growatt Shiner"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("server", "text", false, Some("https://shiner-us.growatt.com")),
            f("serial", "text", false, None),
            f("credentials", "hidden", false, None),
        ],
    ),
    (
        "hoymiles_cloud",
        "Hoymiles",
        "Installations through the S-Miles Home cloud",
        &["Hoymiles S-Miles Home"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("device_id", "text", false, None),
        ],
    ),
    (
        "siseli",
        "Siseli",
        "Inverters on the Solar of Things cloud",
        &["Solar of Things"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("device_id", "text", true, None),
        ],
    ),
    (
        "isypower",
        "Materfrance",
        "Isypower installations through Isypower Cloud",
        &["Isypower"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("device_id", "text", false, None),
        ],
    ),
    (
        "denkovi",
        "Denkovi",
        "Relay boards over the JSON API (local)",
        &["Denkovi smartDEN IP", "Denkovi DAEnetIP4"],
        &[
            HOST,
            f("password", "password", false, None),
            f("outlet", "number", false, Some("1")),
            f("rated_power", "number", false, None),
        ],
    ),
    (
        "homewizard_lite",
        "HomeWizard",
        "Lite smart plugs (cloud, switching only)",
        &["HomeWizard Lite"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("device_id", "text", false, None),
            f("rated_power", "number", false, None),
        ],
    ),
    (
        "miio",
        "Xiaomi",
        "Smart plugs and power strips over miIO (local)",
        &[
            "Xiaomi plug chuangmi.plug.v3",
            "Xiaomi power strip zimi.powerstrip.v2",
            "Xiaomi power strip qmi.powerstrip.v1",
        ],
        &[HOST, f("token", "password", true, None)],
    ),
    (
        "eybond_ascii",
        "EyeBond",
        "Inverters on a serial ASCII dialect behind the EyeBond Wi-Fi collector",
        &[
            "LVYUAN TY-SIC-3.6KBE-W1",
            "Gootu GT-H2436M14P5",
            "ZL Power GSIII 12 kW",
            "Panda VS10048AMN",
            "V-Series VPHB inverters",
            "URTU1920 short-ASCII inverters",
        ],
        &[
            f("collector", "text", false, Some("192.168.1.60")),
            f("collector_port", "number", false, Some("8899")),
            f("dialect", "text", true, Some("g_ascii")),
            f("address", "number", false, Some("1")),
            f("rated_power", "number", false, None),
        ],
    ),
    (
        "haipower",
        "Aohai",
        "HaiPower / Sandisolar hybrid inverters through the HaiPower cloud",
        &[
            "Sandisolar SD-PRO-EU",
            "Sandisolar SD-HYM-4862HWP",
            "Aohai AO-6KSL-G3",
            "Aohai GSA-6.2K1P-BL",
            "Aohai HSC-5K1P-BL",
            "Aohai AH-6KSL-G2",
            "Aohai FSA-4K1P-BL",
            "Aohai FSC-10K1P-BL",
            "Aohai HSA-12K1P-BL",
            "Aohai HUA three-phase",
        ],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("serial", "text", false, None),
            f("credentials", "hidden", false, None),
        ],
    ),
    (
        "solaredge_optimizers",
        "SolarEdge",
        "Power optimizers (panel level) through the monitoring portal",
        &[
            "SolarEdge power optimizers",
            "SolarEdge P-series optimizers",
            "SolarEdge S-series optimizers",
        ],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("site_id", "text", true, None),
        ],
    ),
    (
        "base_power",
        "Base Power",
        "Home batteries through the Base app (sign-in code by e-mail)",
        &["Base Power home battery"],
        &[
            f("email", "text", true, None),
            f("address_id", "text", false, None),
            f("credentials", "hidden", false, None),
        ],
    ),
    (
        "ecoflow_usb",
        "EcoFlow",
        "River 3 on USB (serial port and HID)",
        &[
            "EcoFlow River 3",
            "EcoFlow River 3 Plus",
            "EcoFlow River 3 Plus Wireless",
        ],
        &[
            f("device_path", "text", true, Some("/dev/ttyACM0")),
            f("hid_path", "text", false, Some("/dev/hidraw0")),
        ],
    ),
    (
        "ugreen_ble",
        "UGREEN",
        "PowerRoam power stations over Bluetooth",
        &["UGREEN PowerRoam GS1200", "UGREEN PowerRoam 1200"],
        &[
            f("mac", "text", true, None),
            f("capacity_wh", "number", false, Some("1024")),
            f("adapter", "text", false, Some("hci0")),
        ],
    ),
    (
        "allpowers_ble",
        "ALLPOWERS",
        "Power stations over Bluetooth",
        &[
            "ALLPOWERS R600",
            "ALLPOWERS VOLIX P1800",
            "ALLPOWERS R1500 LITE",
            "ALLPOWERS S300",
        ],
        &[
            f("mac", "text", true, None),
            f("adapter", "text", false, Some("hci0")),
        ],
    ),
    (
        "dji_power_ble",
        "DJI",
        "Power stations over Bluetooth (pair key from the DJI account)",
        &[
            "DJI Power 1000 V2",
            "DJI Power 1000 Mini",
            "DJI Power 2000",
            "DJI Power Auro 2000 Elite",
        ],
        &[
            f("mac", "text", true, None),
            f("pair_key", "password", false, None),
            f("username", "text", false, None),
            f("password", "password", false, None),
            f("credentials", "hidden", false, None),
            f("adapter", "text", false, Some("hci0")),
        ],
    ),
    (
        "dji_power_ble",
        "DJI",
        "Power 1000 over Bluetooth (pair key from the DJI account)",
        &["DJI Power 1000"],
        &[
            f("mac", "text", true, None),
            f("pair_key", "password", false, None),
            f("username", "text", false, None),
            f("password", "password", false, None),
            f("credentials", "hidden", false, None),
            f("model", "fixed", true, Some("power1000")),
            f("adapter", "text", false, Some("hci0")),
        ],
    ),
    (
        "energytrak",
        "Briggs & Stratton",
        "Standby generators through EnergyTrak (paste the sign-in link from the e-mail)",
        &["Briggs & Stratton standby generator"],
        &[
            f("email", "text", true, None),
            f("site_id", "text", false, None),
            f("credentials", "hidden", false, None),
        ],
    ),
    (
        "anker_solix",
        "Anker",
        "SOLIX Solarbank systems through the Anker cloud",
        &[
            "Anker SOLIX Solarbank E1600",
            "Anker SOLIX Solarbank 2 E1600 Pro",
            "Anker SOLIX Solarbank 2 E1600 Plus",
            "Anker SOLIX Solarbank 2 E1600 AC",
            "Anker SOLIX Solarbank 3 E2700 Pro",
            "Anker SOLIX Smart Meter",
        ],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("country", "text", false, Some("DE")),
            f("site_id", "text", false, None),
        ],
    ),
    (
        "ecoflow_app",
        "EcoFlow",
        "Delta 3 and River 3 series through the EcoFlow app connection (account)",
        &[
            "EcoFlow River 3",
            "EcoFlow River 3 Plus",
            "EcoFlow River 3 Plus Wireless",
            "EcoFlow Delta 3",
            "EcoFlow Delta 3 Plus",
            "EcoFlow Delta 3 Max Plus",
        ],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("serial", "text", true, None),
            f("family", "fixed", true, Some("delta3")),
        ],
    ),
    (
        "ecoflow_app",
        "EcoFlow",
        "Stream series through the EcoFlow app connection (account)",
        &[
            "EcoFlow Stream Micro",
            "EcoFlow Stream Pro",
            "EcoFlow Stream AC Pro",
            "EcoFlow Stream Ultra",
            "EcoFlow Stream AC",
        ],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("serial", "text", true, None),
            f("family", "fixed", true, Some("stream")),
        ],
    ),
    (
        "ecoflow_app",
        "EcoFlow",
        "OCEAN Pro and Smart Panel 40 through the EcoFlow app connection (account)",
        &["EcoFlow OCEAN Pro", "EcoFlow OCEAN Smart Electrical Panel 40"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("serial", "text", true, None),
            f("family", "fixed", true, Some("cms")),
        ],
    ),
    (
        "ecoflow_app",
        "EcoFlow",
        "Ocean 2 through the EcoFlow app connection (account)",
        &["EcoFlow Ocean 2"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("serial", "text", true, None),
            f("family", "fixed", true, Some("ocean2")),
        ],
    ),
    (
        "ecoflow_app",
        "EcoFlow",
        "STREAM AC 5000 and STREAM 5000 through the EcoFlow app connection (account)",
        &["EcoFlow STREAM AC 5000", "EcoFlow STREAM 5000"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("serial", "text", true, None),
            f("family", "fixed", true, Some("stream5000")),
        ],
    ),
    (
        "ecoflow_app",
        "EcoFlow",
        "PowerPulse 2 wallbox through the EcoFlow app connection (account)",
        &["EcoFlow PowerPulse 2"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("serial", "text", true, None),
            f("family", "fixed", true, Some("powerpulse")),
        ],
    ),
    (
        "tcl_heat_pump",
        "TCL",
        "Air-to-water heat pumps through the TCL Home cloud",
        &["TCL air-to-water heat pump", "TCL ATW R290 heat pump"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("device_id", "text", false, None),
        ],
    ),
    (
        "dkn_cloud",
        "Daikin",
        "Units behind the DKN Cloud NA interface (Airzone ES.DKNWSERVER)",
        &["Daikin DKN Cloud NA", "Airzone ES.DKNWSERVER"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("mac", "text", false, None),
        ],
    ),
    (
        "madoka_ble",
        "Daikin",
        "Madoka thermostat (BRC1H) over Bluetooth (paired once with the host)",
        &[
            "Daikin Madoka BRC1H",
            "Daikin BRC1HHDW",
            "Daikin BRC1HHDS",
            "Daikin BRC1HHDK",
        ],
        &[
            f("mac", "text", true, None),
            f("adapter", "text", false, Some("hci0")),
        ],
    ),
    (
        "centrometal",
        "Centrometal",
        "Pellet and wood boilers through the web-boiler portal (CM WiFi box)",
        &[
            "Centrometal PelTec",
            "Centrometal PelTec-lambda",
            "Centrometal BioTec-L",
            "Centrometal BioTec-Plus",
            "Centrometal Cm Pelet-set",
            "Centrometal EKO-CK P with Cm Pelet-set",
        ],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("serial", "text", false, None),
        ],
    ),
    (
        "vaillant_vsmart",
        "Vaillant",
        "vSMART thermostats through the Netatmo cloud (client secret of the app)",
        &["Vaillant vSMART", "Vaillant vSMART Control"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("client_secret", "password", true, None),
            f("client_id", "text", false, Some("na_client_android_vaillant")),
            f("user_prefix", "text", false, Some("vaillant")),
            f("app_version", "text", false, Some("1.0.4.0")),
        ],
    ),
    (
        "vaillant_vsmart",
        "Saunier Duval",
        "MiGo thermostats through the Netatmo cloud (client secret of the app)",
        &["Saunier Duval MiGo"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("client_secret", "password", true, None),
            f("client_id", "text", false, Some("na_client_android_sdbg")),
            f("user_prefix", "text", false, Some("sdbg")),
            f("app_version", "text", false, Some("1.3.0.4")),
        ],
    ),
    (
        "vaillant_plus",
        "Vaillant",
        "Boilers on the Vaillant Plus app (China)",
        &["Vaillant boiler on Vaillant Plus"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("device_id", "text", false, None),
        ],
    ),
    (
        "duepi_evo",
        "Duepi",
        "Pellet stoves with the Duepi EVO board, through a serial-to-network bridge",
        &["Duepi EVO pellet stove"],
        &[
            HOST,
            f("port", "number", false, Some("23")),
            f("power_level", "number", false, Some("1")),
        ],
    ),
    (
        "besmart",
        "Riello",
        "Boilers with the BeSMART thermostat and Wi-Fi box (cloud)",
        &["Riello BeSMART", "Beretta BeSMART"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
        ],
    ),
    (
        "loex",
        "Loex",
        "Radiant heating and cooling with the Xsmart controller (cloud)",
        &["Loex Xsmart"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("device_id", "text", true, None),
            f("plant", "text", true, None),
        ],
    ),
    (
        "naturela",
        "Naturela",
        "Pellet burner controller BurnerTouch (cloud)",
        &["Naturela BurnerTouch NPBC_V6T_2"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("device_id", "text", true, None),
            f("controller", "fixed", true, Some("burnertouch")),
        ],
    ),
    (
        "naturela",
        "Naturela",
        "Pellet burner controller NPBC-V3C-1 (cloud)",
        &["Naturela NPBC-V3C-1"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("device_id", "text", true, None),
            f("controller", "fixed", true, Some("burner")),
        ],
    ),
    (
        "eurevia",
        "Eurevia",
        "reGATE (rSmart) zone thermostat (local MQTT)",
        &["Eurevia reGATE (rSmart)", "Eurevia reSENS"],
        &[
            f("host", "text", true, None),
            f("port", "number", false, Some("1883")),
            f("username", "text", false, None),
            f("password", "password", false, None),
            f("prefix", "text", false, Some("local")),
            f("zone", "text", false, None),
        ],
    ),
    (
        "ravelli",
        "Ravelli",
        "Pellet stoves with the Smart Wi-Fi module (local)",
        &[
            "Ravelli AIR-TOUCH",
            "Ravelli KTR-AIR",
            "Ravelli KTR-HYDRO",
            "Ravelli AIR-RDS",
            "Ravelli KTR-AIR BLDC",
            "Ravelli HYDRO-RDS",
            "Ravelli ECO-RDS",
            "Ravelli STILO",
        ],
        &[f("host", "text", true, None)],
    ),
    (
        "solisart",
        "SolisArt",
        "Solar heating controller (local web interface)",
        &["SolisArt controller"],
        &[
            f("host", "text", true, None),
            f("username", "text", false, None),
            f("password", "password", false, None),
            f("probe_hot_water", "number", false, None),
            f("probe_buffer", "number", false, None),
            f("probe_outdoor", "number", false, None),
            f("probe_room", "number", false, None),
            f("probe_flow", "number", false, None),
            f("heating_zone", "number", false, None),
        ],
    ),
    (
        "bradford_white_connect",
        "Bradford White",
        "Heat pump water heaters on the BWConnect app (cloud)",
        &["Bradford White AeroTherm"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("serial", "text", false, None),
        ],
    ),
    (
        "bradford_white_wave",
        "Bradford White",
        "Water heaters on the Wave app (cloud)",
        &["Bradford White Wave"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("serial", "text", false, None),
        ],
    ),
    (
        "haier_evo",
        "Haier",
        "Air conditioners and water heaters on the Haier Evo app, Russia (cloud)",
        &[
            "Haier ES50V-F7",
            "Haier ES80V-F7",
            "Haier ES100V-F7",
            "Haier ES50V-TF7P(R)",
            "Haier AS20HPL1HRA",
            "Haier AS20HPL2HRA",
            "Haier AS20HQJ1HRA",
            "Haier AS25PHP2HRA",
            "Haier AS25PS1HRA",
            "Haier AS25S2SF2FA",
            "Haier AS35S2SF2FA",
            "Haier AS50HPL2HRA",
            "Haier AS50S2SF2FA",
            "Haier CAS25CX1R3W",
            "Haier CASWD129C1CU",
            "Haier HEC07HRC03R",
            "Haier HEC09HRC03R",
            "Haier HSU07HPL203",
            "Haier HSU07HPL303",
            "Haier HSU07HRM203",
            "Haier HSU09HPL203",
            "Haier HSU09HPL303",
            "Haier HSU09HTT103",
            "Haier HSU12HPL203",
        ],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("region", "fixed", true, Some("ru")),
            f("mac_address", "text", false, None),
        ],
    ),
    (
        "haier_evo",
        "Haier",
        "Air conditioners and water heaters on the Haier Evo app, Kazakhstan (cloud)",
        &[
            "Haier ES50V-F7",
            "Haier ES80V-F7",
            "Haier ES100V-F7",
            "Haier ES50V-TF7P(R)",
            "Haier AS20HPL1HRA",
            "Haier AS20HPL2HRA",
            "Haier AS20HQJ1HRA",
            "Haier AS25PHP2HRA",
            "Haier AS25PS1HRA",
            "Haier AS25S2SF2FA",
            "Haier AS35S2SF2FA",
            "Haier AS50HPL2HRA",
            "Haier AS50S2SF2FA",
            "Haier CAS25CX1R3W",
            "Haier CASWD129C1CU",
            "Haier HEC07HRC03R",
            "Haier HEC09HRC03R",
            "Haier HSU07HPL203",
            "Haier HSU07HPL303",
            "Haier HSU07HRM203",
            "Haier HSU09HPL203",
            "Haier HSU09HPL303",
            "Haier HSU09HTT103",
            "Haier HSU12HPL203",
        ],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("region", "fixed", true, Some("kz")),
            f("mac_address", "text", false, None),
        ],
    ),
    (
        "haier_evo",
        "Haier",
        "Air conditioners and water heaters on the Haier Evo app, Belarus (cloud)",
        &[
            "Haier ES50V-F7",
            "Haier ES80V-F7",
            "Haier ES100V-F7",
            "Haier ES50V-TF7P(R)",
            "Haier AS20HPL1HRA",
            "Haier AS20HPL2HRA",
            "Haier AS20HQJ1HRA",
            "Haier AS25PHP2HRA",
            "Haier AS25PS1HRA",
            "Haier AS25S2SF2FA",
            "Haier AS35S2SF2FA",
            "Haier AS50HPL2HRA",
            "Haier AS50S2SF2FA",
            "Haier CAS25CX1R3W",
            "Haier CASWD129C1CU",
            "Haier HEC07HRC03R",
            "Haier HEC09HRC03R",
            "Haier HSU07HPL203",
            "Haier HSU07HPL303",
            "Haier HSU07HRM203",
            "Haier HSU09HPL203",
            "Haier HSU09HPL303",
            "Haier HSU09HTT103",
            "Haier HSU12HPL203",
        ],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("region", "fixed", true, Some("by")),
            f("mac_address", "text", false, None),
        ],
    ),
    (
        "ge_smart_hq",
        "GE Appliances",
        "Water heaters and air conditioners on SmartHQ, US accounts (cloud)",
        &[
            "GE whole home water heater",
            "GE portable air conditioner",
            "GE split air conditioner",
            "GE window air conditioner",
            "GE built-in air conditioner",
        ],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("region", "fixed", true, Some("US")),
            f("appliance", "text", false, None),
        ],
    ),
    (
        "ge_smart_hq",
        "GE Appliances",
        "Water heaters and air conditioners on SmartHQ, EU accounts (cloud)",
        &[
            "GE GeoSpring heat pump water heater",
            "GE air conditioners (SmartHQ)",
        ],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("region", "fixed", true, Some("EU")),
            f("appliance", "text", false, None),
        ],
    ),
    (
        "intelli_center",
        "Pentair",
        "IntelliCenter pool controller (local)",
        &["Pentair IntelliCenter"],
        &[
            f("host", "text", true, None),
            f("port", "number", false, Some("6681")),
            f("circuit_name", "text", false, None),
        ],
    ),
    (
        "intellipool",
        "Pentair",
        "Intellipool pool controller (cloud)",
        &["Pentair Intellipool INTP-1010B"],
        &[
            f("api_key", "password", true, None),
            f("installation_id", "text", true, None),
            f("username", "text", false, None),
            f("password", "password", false, None),
        ],
    ),
    (
        "pool_lab",
        "Pool Lab",
        "PL MAX pool controller (local)",
        &["Pool Lab PL25 MAX", "Pool Lab PL35 MAX", "Pool Lab PL45 MAX"],
        &[
            f("host", "text", true, None),
            f("port", "number", false, Some("8080")),
        ],
    ),
    (
        "wf_rac",
        "Mitsubishi Heavy Industries",
        "Air conditioners with the WF-RAC Wi-Fi module (local)",
        &[
            "Mitsubishi Heavy Industries SRK20ZS-WF",
            "Mitsubishi Heavy Industries SRK35ZS-WF",
            "Mitsubishi Heavy Industries WF-RAC Wi-Fi module",
        ],
        &[f("host", "text", true, None)],
    ),
    (
        "haier_smart_air2",
        "Haier",
        "SmartAir2 air conditioner with a byte-layout module (local)",
        &["Haier air conditioners (SmartAir2 app)"],
        &[
            f("host", "text", true, None),
            f("mac_address", "text", true, None),
            f("generation", "fixed", true, Some("v3")),
        ],
    ),
    (
        "haier_smart_air2",
        "Haier",
        "SmartAir2 air conditioner with a word-layout module (local)",
        &["Haier air conditioners (SmartAir2 app)"],
        &[
            f("host", "text", true, None),
            f("mac_address", "text", true, None),
            f("generation", "fixed", true, Some("v2")),
        ],
    ),
    (
        "tcl_ac",
        "TCL",
        "Air conditioners on the Intelligent AC app (local)",
        &["TCL XA71I", "Star-Light ACT-12EAWF"],
        &[
            f("host", "text", true, None),
            f("mac_address", "text", true, None),
        ],
    ),
    (
        "vestel",
        "Vestel",
        "Air conditioners on the Akıllı Yaşam / Evin Aklı app (cloud)",
        &["Vestel air conditioners (Akıllı Yaşam app)"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
        ],
    ),
    (
        "panasonic_cc",
        "Panasonic",
        "Air conditioners on Comfort Cloud (cloud, browser sign-in)",
        &["Panasonic air conditioners (Comfort Cloud app)"],
        &[
            f("credentials", "hidden", false, None),
            f("app_version", "text", false, Some("1.21.0")),
            f("device_id", "text", false, None),
        ],
    ),
    (
        "miraie",
        "Panasonic",
        "Air conditioners on the MirAIe app, India (cloud, or the local network with the address set)",
        &[
            "Panasonic CS/CU-EZ18BKYXFM",
            "Panasonic CS/CU-EU18CKY5XFM",
            "Panasonic CS/CU-NU18BKY5WX",
            "Panasonic CS/CU-NU18ZKY5W",
            "Panasonic CS/CU-EU24CKY5FM",
        ],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("device_id", "text", false, None),
            f("host", "text", false, None),
        ],
    ),
    (
        "hughes_watchdog",
        "Hughes",
        "Power Watchdog, Bluetooth only (names PMD, PWS, PMS)",
        &[
            "Hughes PWD30-EPO",
            "Hughes PWD50-EPO",
            "Hughes PWD50-EPD",
            "Hughes PWD-VM-30A",
        ],
        &[
            f("mac", "text", true, None),
            f("adapter", "text", false, Some("hci0")),
            f("generation", "fixed", true, Some("v1")),
        ],
    ),
    (
        "hughes_watchdog",
        "Hughes",
        "Power Watchdog, Wi-Fi and Bluetooth (names WD_…), over Bluetooth",
        &[
            "Hughes PWD30EPOW",
            "Hughes PWD50-EPOW",
            "Hughes PWD50EPOHW",
            "Hughes PWD30EPOHW",
        ],
        &[
            f("mac", "text", true, None),
            f("adapter", "text", false, Some("hci0")),
            f("generation", "fixed", true, Some("v2")),
        ],
    ),
    (
        "powerni_keypad",
        "Power NI",
        "Keypad+ prepayment meters over Bluetooth, paired once with the keypad PIN",
        &["Power NI Keypad+"],
        &[
            f("mac", "text", true, None),
            f("adapter", "text", false, Some("hci0")),
        ],
    ),
    (
        "lightwave",
        "Lightwave",
        "Lightwave Smart sockets and switches (cloud)",
        &["Lightwave L42"],
        &[
            f("email", "text", true, None),
            f("password", "password", true, None),
            f("device_name", "text", false, None),
            f("role", "fixed", true, Some("switch")),
        ],
    ),
    (
        "lightwave",
        "Lightwave",
        "Lightwave Smart energy monitors (cloud)",
        &[],
        &[
            f("email", "text", true, None),
            f("password", "password", true, None),
            f("device_name", "text", false, None),
            f("role", "fixed", true, Some("energy")),
        ],
    ),
    (
        "lightwave",
        "Lightwave",
        "Lightwave Smart thermostats and radiator valves (cloud)",
        &[],
        &[
            f("email", "text", true, None),
            f("password", "password", true, None),
            f("device_name", "text", false, None),
            f("role", "fixed", true, Some("thermostat")),
        ],
    ),
    (
        "cyberpower_pdu",
        "CyberPower",
        "Switched PDUs over SNMP v1/v2c (power, energy, one outlet switched)",
        &["CyberPower PDU41001"],
        &[
            f("host", "text", true, None),
            f("community", "text", false, Some("private")),
            f("port", "number", false, Some("161")),
            f("snmp_version", "text", false, Some("v2c")),
            f("outlet", "number", false, None),
        ],
    ),
    (
        "wiener_netze",
        "Wiener Netze",
        "Smart meter readings from the Wiener Netze portal (daily, next day)",
        &[],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("metering_point", "text", false, None),
        ],
    ),
    (
        "netz_noe",
        "Netz Niederösterreich",
        "Smart meter 15-minute values from the Netz NÖ portal (next day)",
        &[],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("meter_point", "text", true, None),
        ],
    ),
    (
        "energa",
        "Energa Operator",
        "Smart meter readings and hourly values from Mój Licznik (Poland)",
        &[],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("metering_point", "text", false, None),
        ],
    ),
    (
        "esb_networks",
        "ESB Networks",
        "Smart meter half-hourly values from the ESB Networks portal (Ireland, delayed)",
        &[],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("mprn", "text", true, None),
        ],
    ),
    (
        "hedno",
        "HEDNO",
        "Smart meter hourly values through the HEDNO (ΔΕΔΔΗΕ) API with a personal token (Greece, delayed)",
        &[],
        &[
            f("token", "password", true, None),
            f("supply_number", "text", true, None),
            f("tax_number", "text", true, None),
        ],
    ),
    (
        "leneda",
        "Leneda",
        "Smart meter 15-minute values through the Leneda API (Luxembourg, delayed)",
        &[],
        &[
            f("api_key", "password", true, None),
            f("energy_id", "text", true, None),
            f("meter_point", "text", true, None),
        ],
    ),
    (
        "e_redes",
        "E-REDES",
        "Smart Metering Plus: meter readings pushed by E-REDES to a local port (Portugal)",
        &[],
        &[
            f("cpe", "text", true, None),
            f("listen_port", "number", false, Some("8095")),
            f("token", "password", false, None),
        ],
    ),
    (
        "meter_macs",
        "Meter MACS",
        "Prepaid electricity bollards: meter reading from the Meter MACS portal (browser session cookie)",
        &[],
        &[
            f("session_cookie", "password", true, None),
            f("asset_id", "text", false, None),
        ],
    ),
    (
        "haier_smart_air2_cloud",
        "Haier",
        "Air conditioners on the SmartAir2 app through the Haier cloud (region eu, us or sg)",
        &[],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("region", "text", false, Some("eu")),
            f("device_id", "text", false, None),
        ],
    ),
    (
        "tcl_home",
        "TCL",
        "Air conditioners on the TCL Home app (cloud; sign in by scanning a code with the app)",
        &[],
        &[
            f("country", "text", true, Some("DE")),
            f("credentials", "hidden", false, None),
            f("device_id", "text", false, None),
        ],
    ),
    (
        "haismart",
        "Haier",
        "Air conditioners on the Haier / Haismart app, over the local network with the unit's key",
        &[],
        &[
            f("host", "text", true, None),
            f("username", "text", false, None),
            f("password", "password", false, None),
            f("dial_code", "text", false, None),
            f("device_id", "text", false, None),
            f("local_key", "password", false, None),
        ],
    ),
    (
        "zinvolt",
        "Zinvolt",
        "Home batteries through the Zinvolt cloud",
        &[],
        &[
            f("email", "text", true, None),
            f("password", "password", true, None),
            f("battery_id", "text", false, None),
        ],
    ),
    (
        "apcupsd",
        "APC",
        "UPS through the apcupsd network information server (load power, battery charge)",
        &[],
        &[
            f("host", "text", true, None),
            f("port", "number", false, Some("3551")),
            f("nominal_power", "number", false, None),
        ],
    ),
    (
        "nuheat",
        "NuHeat",
        "Floor heating thermostats through the MyNuHeat cloud",
        &["nVent Signature"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("serial", "text", true, None),
        ],
    ),
    (
        "tolo",
        "TOLO",
        "Steam bath and sauna controllers (TOLO App Box) on the local network",
        &[],
        &[
            f("host", "text", true, None),
            f("port", "number", false, Some("51500")),
        ],
    ),
    (
        "vistapool",
        "Hayward Vistapool",
        "Pool controllers (Hayward / Sugar Valley Aquarite) through the Vistapool cloud: filtration pump and water temperature",
        &[],
        &[
            f("email", "text", true, None),
            f("password", "password", true, None),
            f("pool_id", "text", false, None),
        ],
    ),
    (
        "heatmiser_v3",
        "Heatmiser PRT (V3)",
        "Heatmiser PRT thermostats (protocol V3) on the RS-485 bus behind a TCP serial gateway (UH1)",
        &[],
        &[
            f("host", "text", true, None),
            f("port", "number", true, None),
            f("addresses", "text", true, Some("1")),
        ],
    ),
    (
        "braiins_os",
        "Braiins OS",
        "Bitcoin miners running Braiins OS as a switchable load (pause and resume mining)",
        &[],
        &[
            f("host", "text", true, None),
            f("username", "text", false, Some("root")),
            f("password", "password", false, None),
        ],
    ),
    (
        "samsung_dplug",
        "Samsung air conditioner (DPLUG)",
        "Older Samsung split air conditioners (AR..HSFS, Wi-Fi module SWL-Bxxx) over the local DPLUG protocol on port 2878",
        &[],
        &[
            f("host", "text", true, None),
            f("port", "number", false, Some("2878")),
            f("token", "password", false, None),
            f("client_certificate", "password", true, None),
        ],
    ),
    (
        "clever_pv",
        "clever-PV",
        "Sends the site's figures to clever-PV; with remote control, clever-PV can hold the batteries or charge them from the grid",
        &[],
        &[
            f("url", "text", true, None),
            f("remote_control", "bool", false, Some("false")),
            f("max_charge_power", "number", false, None),
        ],
    ),
    (
        "nilan_cts600",
        "Nilan CTS600 (panel emulation)",
        "Nilan VP18 and other CTS600 units through a TCP-RS485 gateway in place of the control panel; the room temperature comes from another device",
        &[],
        &[
            f("host", "text", true, None),
            f("port", "number", true, None),
            f("room_sensor", "text", true, None),
            f("room_sensor_backup", "text", false, None),
        ],
    ),
    (
        "battery_system",
        "Battery inverter + BMS",
        "Storage from a battery inverter (KACO blueplanet gridsave, REFU REFUstore, Sinexcel) and a separate BMS (BYD Battery-Box Commercial C130, Soltaro single rack A/B/C and cluster B/C, BMW i3 rack): limits passed on before every setpoint",
        &[],
        &[
            f("bms", "text", true, Some("byd_c130")),
            f("bms_host", "text", true, None),
            f("bms_port", "number", false, Some("502")),
            f("bms_unit", "number", false, None),
            f("inverter", "text", true, Some("kaco_gridsave")),
            f("inverter_host", "text", true, None),
            f("inverter_port", "number", false, Some("502")),
            f("inverter_unit", "number", false, None),
            f("racks", "number", false, None),
            f("modules", "number", false, None),
            f("bms_username", "text", false, None),
            f("bms_password", "password", false, None),
            f("battery_index", "number", false, None),
        ],
    ),
    (
        "energenie",
        "Energenie",
        "USB power strip (Linux)",
        &[
            "Energenie EG-PMS2",
            "Energenie EG-PM2",
            "Energenie EG-PMS",
            "Gembird SIS-PMS",
        ],
        &[
            f("hidraw", "text", true, Some("/dev/hidraw0")),
            f("socket", "number", true, Some("1")),
        ],
    ),
    (
        "hisense_ac",
        "Hisense",
        "Air conditioner (AEH-W4A1 Wi-Fi module)",
        &["Hisense AEH-W4A1", "Hisense air conditioner"],
        &[HOST],
    ),
    (
        "livisi",
        "LIVISI",
        "Switch actuators (local controller)",
        &[
            "LIVISI SmartHome",
            "LIVISI adapter plug",
            "innogy SmartHome",
            "RWE SmartHome",
        ],
        &[
            HOST,
            f("password", "password", true, None),
            f("device_name", "text", true, None),
        ],
    ),
    (
        "dewarmte",
        "DeWarmte",
        "Heat pumps (DeWarmte cloud)",
        &["DeWarmte Ao", "DeWarmte Pomp T", "DeWarmte heat pump"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("device_id", "text", false, None),
        ],
    ),
    (
        "waterkotte",
        "Waterkotte",
        "Heat pumps (EcoTouch web interface, from 2020)",
        &[
            "Waterkotte EcoTouch",
            "Waterkotte EcoTouch Ai1 Geo",
            "Waterkotte heat pump",
        ],
        &[
            HOST,
            f("username", "text", false, Some("waterkotte")),
            f("password", "password", false, Some("waterkotte")),
        ],
    ),
    (
        "duosida",
        "Duosida",
        "Wallbox (local protocol, TCP 9988)",
        &["Duosida Mode3", "UCHEN wallbox", "Duosida wallbox"],
        &[HOST],
    ),
    (
        "ingeteam",
        "Ingeteam",
        "Hybrid inverter (local web interface)",
        &["Ingeteam INGECON SUN STORAGE 1Play TL M", "Ingeteam 6TL M"],
        &[
            HOST,
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("port", "number", false, Some("80")),
        ],
    ),
    (
        "km200",
        "Bosch / Buderus",
        "Heat pumps behind a KM200-family or iCom gateway",
        &["Bosch Compress 6000", "Buderus KM200", "Bosch iCom gateway"],
        &[
            HOST,
            f("gateway_password", "password", true, None),
            f("password", "password", true, None),
        ],
    ),
    (
        "pylontech",
        "Pylontech",
        "High-voltage batteries (console over TCP)",
        &[
            "Pylontech Force H1",
            "Pylontech Force H2",
            "Pylontech Force H3",
            "Pylontech HV BMS",
            "SOK HV battery",
        ],
        &[HOST, f("port", "number", false, Some("1234"))],
    ),
    (
        "victron_ble",
        "Victron Energy",
        "Battery monitors (Bluetooth instant readout, Linux with BlueZ)",
        &["Victron SmartShunt", "Victron BMV-712 Smart"],
        &[
            f("kind", "fixed", true, Some("battery_monitor")),
            f("mac", "text", true, None),
            f("encryption_key", "password", true, None),
            f("adapter", "text", false, Some("hci0")),
        ],
    ),
    (
        "victron_ble",
        "Victron Energy",
        "Solar chargers (Bluetooth instant readout, Linux with BlueZ)",
        &["Victron SmartSolar MPPT"],
        &[
            f("kind", "fixed", true, Some("solar_charger")),
            f("mac", "text", true, None),
            f("encryption_key", "password", true, None),
            f("adapter", "text", false, Some("hci0")),
        ],
    ),
    (
        "victron_ble",
        "Victron Energy",
        "Lynx Smart BMS (Bluetooth instant readout, Linux with BlueZ)",
        &["Victron Lynx Smart BMS"],
        &[
            f("kind", "fixed", true, Some("lynx_bms")),
            f("mac", "text", true, None),
            f("encryption_key", "password", true, None),
            f("adapter", "text", false, Some("hci0")),
        ],
    ),
    (
        "victron_ble",
        "Victron Energy",
        "Multi RS (Bluetooth instant readout, Linux with BlueZ)",
        &["Victron Multi RS Solar"],
        &[
            f("kind", "fixed", true, Some("multi_rs")),
            f("mac", "text", true, None),
            f("encryption_key", "password", true, None),
            f("adapter", "text", false, Some("hci0")),
        ],
    ),
    (
        "victron_ble",
        "Victron Energy",
        "VE.Bus inverter/chargers (Bluetooth instant readout, Linux with BlueZ)",
        &[
            "Victron MultiPlus-II with VE.Bus Smart dongle",
            "Victron Quattro with VE.Bus Smart dongle",
        ],
        &[
            f("kind", "fixed", true, Some("ve_bus")),
            f("mac", "text", true, None),
            f("encryption_key", "password", true, None),
            f("adapter", "text", false, Some("hci0")),
        ],
    ),
    (
        "victron_mk3",
        "Victron Energy",
        "VE.Bus inverter/charger (MK3-USB interface)",
        &[
            "Victron MultiPlus",
            "Victron MultiPlus-II",
            "Victron Quattro",
            "Victron Phoenix Inverter VE.Bus",
            "Victron MK3-USB",
        ],
        &[f("device_path", "text", true, Some("/dev/ttyUSB0"))],
    ),
    (
        "voltronic",
        "Voltronic",
        "Off-grid and hybrid inverters (USB, RS232 or Wi-Fi collector)",
        &[
            "Axpert King",
            "Axpert VM III",
            "Axpert MKS",
            "MPP Solar PIP",
            "MPP Solar LV5048",
            "EASUN ISolar",
            "PowMr inverter",
            "Voltronic Power inverter",
            "PowMr 6.2 kW (Wi-Fi, PI30)",
            "Yingfa YF6.2K-LEL-1B",
            "Victor NM-PRO-6.2KW",
        ],
        &[
            f("device_path", "text", false, Some("/dev/hidraw0")),
            f("collector", "text", false, Some("192.168.1.60")),
            f("collector_port", "number", false, Some("8899")),
            f("protocol", "text", false, Some("pi30")),
        ],
    ),
    (
        "neurio",
        "Neurio",
        "Home energy monitor (Neurio cloud)",
        &["Neurio W1", "Neurio home energy monitor", "Generac PWRview"],
        &[
            f("api_key", "text", true, None),
            f("api_secret", "password", true, None),
            f("sensor_id", "text", true, None),
        ],
    ),
    (
        "sense",
        "Sense",
        "Home energy monitor (Sense cloud)",
        &["Sense Energy Monitor", "Sense Flex", "Sense Solar"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
        ],
    ),
    (
        "evcnet",
        "EVC-net",
        "Charge points on EVC-net portals (50five and others)",
        &["50five wallbox", "EVC-net charge point"],
        &[
            f("url", "text", true, Some("https://50five-sbelux.evc-net.com")),
            f("username", "text", true, None),
            f("password", "password", true, None),
            f("spot_id", "text", true, None),
            f("channel", "number", false, Some("1")),
            f("customer_id", "text", false, None),
            f("card_id", "text", false, None),
        ],
    ),
    (
        "evnex",
        "Evnex",
        "Wallboxes (Evnex cloud)",
        &["Evnex E2 Plus", "Evnex E7 Plus", "Evnex wallbox"],
        &[
            f("user", "text", true, None),
            f("password", "password", true, None),
            f("charger_id", "text", false, None),
            f("client_id", "text", false, Some("rol3lsv2vg41783550i18r7vi")),
            f("user_pool_id", "text", false, Some("ap-southeast-2_zWnqo6ASv")),
        ],
    ),
    (
        "ratio",
        "Ratio",
        "EV chargers (Ratio cloud)",
        &["Ratio io6", "Ratio io7", "Ratio EV charger"],
        &[
            f("user", "text", true, None),
            f("password", "password", true, None),
            f("charger_id", "text", false, None),
            f("vehicle_id", "text", false, None),
            f("client_id", "text", false, Some("78cs05mc0hc5ibqv1tui22n962")),
            f("user_pool_id", "text", false, Some("eu-west-1_mH4sFjLoF")),
        ],
    ),
    (
        "defa",
        "DEFA",
        "Power (DEFA cloud, sign-in by SMS)",
        &["DEFA Power", "DEFA eRange"],
        &[
            f("phone", "text", true, None),
            f("credentials", "hidden", false, None),
        ],
    ),
    (
        "wolf",
        "Wolf",
        "Heat pumps (Wolf SmartSet)",
        &[
            "Wolf CHA",
            "Wolf CHA-Monoblock",
            "Wolf Link home",
            "Wolf ISM7",
            "Wolf SmartSet",
        ],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
        ],
    ),
    (
        "thermia",
        "Thermia",
        "Heat pumps (Thermia Online)",
        &[
            "Thermia Atec",
            "Thermia Calibra",
            "Thermia Diplomat",
            "Thermia Legend",
            "Thermia iTec",
            "Thermia Atlas",
            "Thermia Online",
        ],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
        ],
    ),
    (
        "ohme",
        "Ohme",
        "Home Pro, ePod, Go (Ohme cloud)",
        &["Ohme Home Pro", "Ohme ePod", "Ohme Home", "Ohme Go"],
        &[
            f("username", "text", true, None),
            f("password", "password", true, None),
        ],
    ),
    (
        "fritz",
        "AVM",
        "FRITZ!DECT smart plugs and thermostats",
        &["FRITZ!DECT 200", "FRITZ!DECT 210", "FRITZ!Smart Energy 200"],
        &[
            f("host", "text", true, Some("fritz.box")),
            f("username", "text", false, None),
            f("password", "password", true, None),
            f("ain", "text", true, None),
        ],
    ),
];

/// Native drivers that reach the device through the maker's cloud.
const CLOUD_NATIVE: &[&str] = &[
    "myenergi",
    "hinen",
    "fusion_solar",
    "ohme",
    "pod_point",
    "hypervolt",
    "ratio",
    "evnex",
    "evcnet",
    "dewarmte",
    "smappee_ev",
    "neurio",
    "sense",
    "chargebig",
    "defa",
    "wolf",
    "ep_cube",
    "evduty",
    "dess",
    "energyflip",
    "charge_amps",
];

/// What [`oauth_start`] returns instead of an address when the sign-in code arrives by
/// SMS or e-mail and is typed into the form.
pub const CODE_SIGN_IN: &str = "code:";

/// The address to sign in at for an OAuth profile, and the PKCE verifier to keep for
/// [`oauth_finish`].
pub async fn oauth_start(
    profile: &str,
    params: &std::collections::BTreeMap<String, String>,
) -> Result<(String, String), String> {
    if profile == "defa" {
        // No browser: the code comes by SMS and is typed into the form.
        let phone = params.get("phone").map(|p| p.trim()).unwrap_or_default();
        if phone.is_empty() {
            return Err("phone number missing".into());
        }
        defa::send_code(phone).await?;
        return Ok((CODE_SIGN_IN.into(), String::new()));
    }
    if profile == "hinen" {
        let get = |k: &str| params.get(k).map(|v| v.trim()).unwrap_or_default();
        if get("client_id").is_empty() || get("redirect_uri").is_empty() {
            return Err("client ID and redirect address first".into());
        }
        let state: String = (0..8).map(|_| format!("{:02x}", rand::random::<u8>())).collect();
        return Ok((
            hinen::authorize_url(get("client_id"), get("redirect_uri"), &state),
            String::new(),
        ));
    }
    if profile == "growatt_shiner" {
        let server = params
            .get("server")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("https://shiner-us.growatt.com");
        let http = openhems_http::Client::new();
        return growatt_shiner::sign_in_start(&http, server)
            .await
            .map_err(|e| e.to_string());
    }
    if profile == "haipower" {
        let http = openhems_http::Client::new();
        return haipower::sign_in_start(&http).await.map_err(|e| e.to_string());
    }
    if profile == "dji_power_ble" {
        let http = openhems_http::Client::new();
        return dji_power_ble::sign_in_start(&http)
            .await
            .map_err(|e| e.to_string());
    }
    if profile == "energytrak" {
        // The link arrives by e-mail from the EnergyTrak app and is pasted into the form.
        return Ok((CODE_SIGN_IN.into(), String::new()));
    }
    if profile == "base_power" {
        let email = params.get("email").map(|p| p.trim()).unwrap_or_default();
        if email.is_empty() {
            return Err("e-mail address missing".into());
        }
        let http = openhems_http::Client::new();
        let state = base_power::sign_in_start(&http, email)
            .await
            .map_err(|e| e.to_string())?;
        return Ok((CODE_SIGN_IN.into(), state));
    }
    if profile == "panasonic_cc" {
        // The browser ends at the app's address; it is pasted back into the form.
        return Ok(panasonic_cc::sign_in_start());
    }
    if profile == "tcl_home" {
        // The address shows the code to scan with the TCL Home app; afterwards the
        // address (or anything) is pasted back to finish.
        let country = params.get("country").map(|p| p.trim()).unwrap_or_default();
        let http = openhems_http::Client::new();
        return tcl_home::sign_in_start(&http, country)
            .await
            .map_err(|e| e.to_string());
    }
    if profile == "obi_energy" {
        let (verifier, challenge) = openhems_driver::http_json::pkce();
        let state: String = (0..8).map(|_| format!("{:02x}", rand::random::<u8>())).collect();
        return Ok((
            obi_energy::oauth().authorize_url(params, &state, &challenge),
            verifier,
        ));
    }
    if profile.starts_with("vehicle-") {
        let http = openhems_http::Client::new();
        return vehicles::sign_in_start(&http, &vehicle_config(params))
            .await
            .map_err(|e| e.to_string());
    }
    let p = HttpProfile::parse(&lookup(HTTP_PROFILES, profile, None)?).map_err(|e| e.to_string())?;
    let o = p
        .oauth
        .ok_or_else(|| format!("{profile} does not sign in with OAuth"))?;
    let (verifier, challenge) = openhems_driver::http_json::pkce();
    let state: String = (0..8).map(|_| format!("{:02x}", rand::random::<u8>())).collect();
    Ok((o.authorize_url(params, &state, &challenge), verifier))
}

/// The vehicle settings the sign-in needs, from the form.
fn vehicle_config(params: &std::collections::BTreeMap<String, String>) -> vehicles::VehicleConfig {
    let get = |k: &str| params.get(k).map(|v| v.trim().to_owned()).unwrap_or_default();
    vehicles::VehicleConfig {
        brand: get("brand"),
        client_id: get("client_id"),
        token: get("token"),
        redirect_uri: get("redirect_uri"),
        region: get("region"),
        ..Default::default()
    }
}

/// Exchanges the address the provider sent the browser back to for a refresh token.
pub async fn oauth_finish(
    profile: &str,
    params: &std::collections::BTreeMap<String, String>,
    returned: &str,
    verifier: &str,
) -> Result<String, String> {
    if profile == "defa" {
        let phone = params.get("phone").map(|p| p.trim()).unwrap_or_default();
        return defa::sign_in(phone, returned).await;
    }
    if profile == "hinen" {
        let secret = params.get("client_secret").map(|p| p.trim()).unwrap_or_default();
        return hinen::sign_in(secret, returned).await;
    }
    let http = openhems_http::Client::new();
    if profile == "growatt_shiner" {
        let get = |k: &str| params.get(k).map(|v| v.trim()).unwrap_or_default();
        let server = Some(get("server"))
            .filter(|s| !s.is_empty())
            .unwrap_or("https://shiner-us.growatt.com");
        let password = params.get("password").map(String::as_str).unwrap_or_default();
        return growatt_shiner::sign_in_finish(&http, server, get("username"), password, returned, verifier)
            .await
            .map_err(|e| e.to_string());
    }
    if profile == "energytrak" {
        let email = params.get("email").map(|p| p.trim()).unwrap_or_default();
        return energytrak::sign_in(&http, email, returned)
            .await
            .map_err(|e| e.to_string());
    }
    if profile == "base_power" {
        return base_power::sign_in_finish(&http, returned, verifier)
            .await
            .map_err(|e| e.to_string());
    }
    if profile == "dji_power_ble" {
        let get = |k: &str| params.get(k).map(|v| v.trim()).unwrap_or_default();
        let password = params.get("password").map(String::as_str).unwrap_or_default();
        return dji_power_ble::sign_in_finish(
            &http,
            get("username"),
            password,
            returned,
            verifier,
            get("mac"),
        )
        .await
        .map_err(|e| e.to_string());
    }
    if profile == "haipower" {
        let password = params.get("password").map(String::as_str).unwrap_or_default();
        let user = params.get("username").map(|v| v.trim()).unwrap_or_default();
        return haipower::sign_in_finish(&http, user, password, returned, verifier)
            .await
            .map_err(|e| e.to_string());
    }
    if profile == "panasonic_cc" {
        return panasonic_cc::sign_in_finish(&http, returned, verifier)
            .await
            .map_err(|e| e.to_string());
    }
    if profile == "tcl_home" {
        return tcl_home::sign_in_finish(&http, verifier)
            .await
            .map_err(|e| e.to_string());
    }
    if profile == "obi_energy" {
        return obi_energy::oauth()
            .exchange(&http, params, returned, verifier)
            .await
            .map_err(|e| e.to_string());
    }
    if profile.starts_with("vehicle-") {
        return vehicles::sign_in_finish(&http, &vehicle_config(params), returned, verifier)
            .await
            .map_err(|e| e.to_string());
    }
    let p = HttpProfile::parse(&lookup(HTTP_PROFILES, profile, None)?).map_err(|e| e.to_string())?;
    let o = p
        .oauth
        .ok_or_else(|| format!("{profile} does not sign in with OAuth"))?;
    o.exchange(&http, params, returned, verifier)
        .await
        .map_err(|e| e.to_string())
}

/// Placeholders of a profile text that the household fills in.
pub fn profile_params(text: &str) -> Vec<String> {
    const BUILTIN: &[&str] = &[
        "secret",
        "token",
        "username",
        "password",
        "host",
        "value",
        "int",
        "bool",
        "onoff",
        "ONOFF",
        "login_value",
    ];
    let mut out: Vec<String> = Vec::new();
    for rest in text.split('{').skip(1) {
        let Some((name, _)) = rest.split_once('}') else {
            continue;
        };
        // `{name-1}` asks for the same parameter, used as a 0-based index.
        let name = name.strip_suffix("-1").unwrap_or(name);
        if !name.is_empty()
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
            && !BUILTIN.contains(&name)
            && !out.iter().any(|o| o == name)
        {
            out.push(name.to_owned());
        }
    }
    out
}

impl CatalogEntry {
    /// Whether every word of `q` starts a word of the vendor, model, a product or the id
    /// ("elli" finds "Elli Charger", not "Intelligent").
    pub fn matches(&self, q: &str) -> bool {
        self.score(q).is_some()
    }

    /// How well `q` fits, lower is better; `None` when it does not. Every word of `q` must
    /// start a word of the vendor or model (best), of a product, the id or the kind of
    /// device; failing that, from five letters, be part of one or one typo away from one. Case, accents and separators do not matter ("go-e" and
    /// "goe", "Haßfurt" and "hassfurt").
    pub fn score(&self, q: &str) -> Option<u32> {
        let (head, rest) = self.search_index();
        score_words(&head, &rest, q)
    }

    /// Words of the vendor and model, and the other words a search looks at.
    fn search_index(&self) -> (Vec<String>, Vec<String>) {
        let mut head = search_words(&format!("{} {}", self.vendor, self.model));
        head.extend(joined(&head));
        let mut rest = search_words(&format!(
            "{} {}",
            self.products.join(" "),
            self.id.replace(['-', '_'], " ")
        ));
        rest.extend(joined(&rest));
        for k in catalog_kinds(self) {
            rest.extend(kind_words(&k).iter().flat_map(|w| search_words(w)));
        }
        (head, rest)
    }

    /// The words a search looks at, as one text (for the website's search).
    pub fn search_text(&self) -> String {
        let mut v = search_words(&format!(
            "{} {} {} {}",
            self.vendor,
            self.model,
            self.products.join(" "),
            self.id.replace(['-', '_'], " ")
        ));
        v.extend(joined(&search_words(&format!("{} {}", self.vendor, self.model))));
        for k in catalog_kinds(self) {
            v.extend(kind_words(&k).iter().flat_map(|w| search_words(w)));
        }
        v.sort();
        v.dedup();
        v.join(" ")
    }
}

fn score_words(head: &[String], rest: &[String], q: &str) -> Option<u32> {
    let mut score = 0;
    let mut any = false;
    for w in search_words(q) {
        any = true;
        if head.iter().any(|h| h.starts_with(&w)) {
            continue;
        }
        if rest.iter().any(|h| h.starts_with(&w)) {
            score += 1;
            continue;
        }
        let long = w.chars().count() >= 5;
        if long && head.iter().chain(rest).any(|h| h.contains(&w)) {
            score += 2;
            continue;
        }
        if long && head.iter().chain(rest).any(|h| near(&w, h)) {
            score += 3;
            continue;
        }
        return None;
    }
    any.then_some(score)
}

/// Lower case without accents (ß as ss, æ as ae).
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().flat_map(char::to_lowercase) {
        match c {
            'ß' => out.push_str("ss"),
            'æ' => out.push_str("ae"),
            'ø' => out.push('o'),
            'œ' => out.push_str("oe"),
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ą' => out.push('a'),
            'ç' | 'č' | 'ć' => out.push('c'),
            'ď' => out.push('d'),
            'è' | 'é' | 'ê' | 'ë' | 'ě' | 'ę' | 'ē' => out.push('e'),
            'ì' | 'í' | 'î' | 'ï' => out.push('i'),
            'ł' => out.push('l'),
            'ñ' | 'ň' | 'ń' => out.push('n'),
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ő' => out.push('o'),
            'ř' => out.push('r'),
            'š' | 'ś' => out.push('s'),
            'ť' => out.push('t'),
            'ù' | 'ú' | 'û' | 'ü' | 'ů' | 'ű' => out.push('u'),
            'ý' | 'ÿ' => out.push('y'),
            'ž' | 'ź' | 'ż' => out.push('z'),
            c => out.push(c),
        }
    }
    out
}

/// The words of a text for searching.
pub fn search_words(s: &str) -> Vec<String> {
    fold(s)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Neighbouring words written together ("go e" as "goe", "smart fox" as "smartfox").
fn joined(w: &[String]) -> Vec<String> {
    let mut v: Vec<String> = w.windows(2).map(|p| format!("{}{}", p[0], p[1])).collect();
    if w.len() > 2 {
        v.push(w.concat());
    }
    v
}

/// Whether `w` is one edit (insert, delete, replace, swap) from `h` or from its start.
fn near(w: &str, h: &str) -> bool {
    let a: Vec<char> = w.chars().collect();
    let b: Vec<char> = h.chars().collect();
    if b.len() + 1 < a.len() {
        return false;
    }
    // Compare against the whole word and against its start of about the same length.
    let cands = [b.len(), a.len().saturating_sub(1), a.len(), a.len() + 1];
    cands
        .iter()
        .filter(|n| **n <= b.len() && **n >= 4)
        .any(|n| edit1(&a, &b[..*n]))
}

fn edit1(a: &[char], b: &[char]) -> bool {
    if a == b {
        return true;
    }
    let (la, lb) = (a.len(), b.len());
    if la.abs_diff(lb) > 1 {
        return false;
    }
    let mut i = 0;
    while i < la.min(lb) && a[i] == b[i] {
        i += 1;
    }
    if la == lb {
        // One replacement, or two neighbours swapped.
        a[i + 1..] == b[i + 1..]
            || (i + 1 < la && a[i] == b[i + 1] && a[i + 1] == b[i] && a[i + 2..] == b[i + 2..])
    } else if la > lb {
        a[i + 1..] == b[i..]
    } else {
        a[i..] == b[i + 1..]
    }
}

/// Words people use for a kind of device, in English and German.
pub fn kind_words(kind: &str) -> &'static [&'static str] {
    match kind {
        "battery" => &[
            "battery",
            "storage",
            "home battery",
            "speicher",
            "batterie",
            "akku",
            "stromspeicher",
        ],
        "pv" => &["pv", "solar", "photovoltaics", "photovoltaik", "solaranlage"],
        "inverter" => &["inverter", "wechselrichter", "hybrid"],
        "wallbox" => &[
            "wallbox",
            "charger",
            "charging station",
            "evse",
            "ladestation",
            "ladepunkt",
            "ladegeraet",
        ],
        "vehicle" => &[
            "vehicle",
            "car",
            "ev",
            "electric car",
            "auto",
            "fahrzeug",
            "elektroauto",
        ],
        "heat_pump" => &[
            "heat pump",
            "heatpump",
            "waermepumpe",
            "heating",
            "heizung",
            "air conditioner",
            "klimaanlage",
        ],
        "heating_rod" => &[
            "heating rod",
            "immersion heater",
            "heizstab",
            "hot water",
            "warmwasser",
        ],
        "appliance" => &["appliance", "geraet", "haushaltsgeraet"],
        "load" => &[
            "load",
            "consumer",
            "verbraucher",
            "plug",
            "steckdose",
            "relay",
            "relais",
            "switch",
            "schalter",
            "air conditioner",
            "klimaanlage",
            "klima",
        ],
        "meter" => &["meter", "energy meter", "zaehler", "stromzaehler", "smart meter"],
        "grid" => &[
            "grid",
            "grid meter",
            "netz",
            "netzanschluss",
            "smart meter",
            "smartmeter",
            "zaehler",
        ],
        "sensor" => &["sensor", "temperature", "temperatur", "fuehler"],
        "control_input" => &["control box", "steuerbox", "ripple control", "rundsteuer", "14a"],
        _ => &[],
    }
}

/// The ways a Modbus profile's device can be reached, the usual one first: devices with a
/// serial (RS-485) interface through a gateway in the network or a USB adapter, network
/// devices over TCP, data loggers over their own protocol.
pub fn modbus_transports(e: &CatalogEntry) -> Vec<&'static str> {
    if e.driver != "modbus" {
        return Vec::new();
    }
    let text = MODBUS_PROFILES
        .iter()
        .find(|(id, _)| *id == e.id)
        .map_or("", |(_, t)| *t)
        .to_ascii_lowercase();
    let serial = e.defaults.contains_key("baud");
    let network = e.defaults.contains_key("port");
    let mut v: Vec<&'static str> = Vec::new();
    match e.defaults.get("transport").and_then(|t| t.as_str()) {
        Some("aa55") => v.push("aa55"),
        Some("eybond") => v.push("eybond"),
        Some("ascii") => v.extend(["ascii_over_tcp", "ascii"]),
        _ => {}
    }
    if network || !serial {
        v.push("tcp");
    }
    if serial {
        // A gateway in Modbus TCP mode first: the common way to reach an RS-485 port.
        if !v.contains(&"tcp") {
            v.push("tcp");
        }
        v.extend(["rtu_over_tcp", "rtu"]);
    }
    if text.contains("solarman") {
        v.push("solarman");
    }
    if text.contains("aa55") && !v.contains(&"aa55") {
        v.push("aa55");
    }
    if text.contains("eybond") && !v.contains(&"eybond") {
        v.push("eybond");
    }
    v
}

/// Catalog entries for a search, best first.
pub fn search(q: &str) -> Vec<(usize, &'static CatalogEntry)> {
    static INDEX: std::sync::LazyLock<Vec<(Vec<String>, Vec<String>)>> =
        std::sync::LazyLock::new(|| catalog().iter().map(CatalogEntry::search_index).collect());
    let mut v: Vec<(u32, usize, &'static CatalogEntry)> = catalog()
        .iter()
        .enumerate()
        .filter_map(|(i, e)| score_words(&INDEX[i].0, &INDEX[i].1, q).map(|s| (s, i, e)))
        .collect();
    v.sort_by_key(|(s, i, _)| (*s, *i));
    v.into_iter().map(|(_, i, e)| (i, e)).collect()
}

/// Settings a Modbus profile asks for beyond the connection: the circuit of a
/// multi-circuit device, the nominal power for limits in % of it.
fn modbus_params(
    circuits: &Option<openhems_driver::profile::Circuits>,
    control: &[openhems_driver::profile::ControlDef],
    read: &[openhems_driver::profile::Read],
) -> Vec<String> {
    let mut v = Vec::new();
    if circuits.is_some() {
        v.push("circuit".to_owned());
    }
    if control.iter().any(|c| c.percent_of_nominal) || read.iter().any(|r| r.percent_of_nominal) {
        v.push("nominal_power".to_owned());
    }
    v
}

/// All bundled Modbus and HTTP profiles, sorted by vendor and model.
/// What kinds of assets a catalog entry brings into the house (`pv`, `battery`, `wallbox`,
/// …), for lists of supported devices.
pub fn catalog_kinds(e: &CatalogEntry) -> Vec<String> {
    if e.id.starts_with("vehicle-") {
        return vec!["vehicle".into()];
    }
    // Entries that name their kind as a fixed setting (EEBUS devices).
    if let Some(k) = e
        .fields
        .iter()
        .find(|f| f.key == "kind" && f.kind == "fixed")
        .and_then(|f| f.default)
        && e.driver == "eebus"
    {
        return vec![k.into()];
    }
    if e.driver == "ecoflow_app"
        && e.fields
            .iter()
            .any(|f| f.key == "family" && f.default == Some("powerpulse"))
    {
        return vec!["wallbox".into()];
    }
    // EcoFlow portable families: a station brings a battery (and solar inputs), the plug a
    // load.
    if e.driver == "eco_flow"
        && let Some(k) = e
            .fields
            .iter()
            .find(|f| f.key == "kind" && f.kind == "fixed")
            .and_then(|f| f.default)
        && let Some(f) = ecoflow::family(k)
    {
        return if f.plug.is_some() {
            vec!["load".into()]
        } else if f.pv.is_empty() {
            vec!["battery".into()]
        } else {
            vec!["battery".into(), "pv".into()]
        };
    }
    let text = [MODBUS_PROFILES, HTTP_PROFILES, MQTT_PROFILES]
        .iter()
        .flat_map(|l| l.iter())
        .find(|(id, _)| *id == e.id)
        .map(|(_, t)| *t);
    if let Some(t) = text {
        let mut k: Vec<String> = toml::from_str::<toml::Value>(t)
            .ok()
            .and_then(|v| v.get("assets").and_then(|a| a.as_array()).cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|a| a.get("kind").and_then(|k| k.as_str()).map(str::to_owned))
            .collect();
        k.dedup();
        if k.is_empty() {
            k.push("meter".into());
        }
        return k;
    }
    let native: &[&str] = match e.id.split('-').next().unwrap_or(e.id) {
        "tesla" => &["vehicle"],
        "go_e" | "keba" | "wattpilot" | "e3dc_rscp" | "openwb_native" | "evse_master" | "nrgkick_ble"
        | "pulsatrix" => &["wallbox"],
        "fronius" | "rct" | "kaco_nh3" | "sunspec" | "eco_flow" | "zendure" => &["pv", "battery", "grid"],
        "opendtu" | "hoymiles_dtu" | "com_lynx" | "sma_speedwire" | "apsystems_ecu" | "solax_micro" => {
            &["pv"]
        }
        "earn_e" | "plugwise" | "meter" | "smgw" => &["meter"],
        "powersensor" => &["meter", "pv"],
        "homevolt" => &["battery", "grid"],
        "felicity" => &["battery"],
        "powervault" | "fusion_solar" | "hinen" | "ingeteam" => &["battery", "grid", "pv"],
        "wolf" | "thermia" => &["heat_pump"],
        "ocpp" | "myenergi" | "ohme" | "pod_point" | "hypervolt" | "chargeu" | "chargebig" | "defa"
        | "ratio" | "evnex" | "evcnet" | "evduty" => &["wallbox"],
        "smappee_ev" => &["wallbox", "grid", "pv"],
        "neurio" | "energyflip" | "heat_meter" => &["meter"],
        "optolink" => &["sensor"],
        "voltronic" | "ep_cube" | "sunology" => &["battery", "pv"],
        "xcc" => &["heat_pump", "battery", "pv"],
        "battery_system" => &["battery"],
        "nilan_cts600" => &["heat_pump"],
        "clever_pv" => &["control_input"],
        "samsung_dplug" => &["load"],
        "braiins_os" => &["load"],
        "heatmiser_v3" => &["load"],
        "vistapool" => &["load"],
        "tolo" => &["load"],
        "nuheat" => &["load"],
        "apcupsd" => &["load", "battery"],
        "zinvolt" => &["battery", "pv"],
        "haismart" => &["heat_pump"],
        "tcl_home" => &["heat_pump"],
        "haier_smart_air2_cloud" => &["heat_pump"],
        "meter_macs" => &["grid"],
        "e_redes" => &["grid"],
        "leneda" => &["grid"],
        "hedno" => &["grid"],
        "esb_networks" => &["grid"],
        "energa" => &["grid"],
        "netz_noe" => &["grid"],
        "wiener_netze" => &["grid"],
        "cyberpower_pdu" => &["load"],
        "lightwave" => &["load"],
        "powerni_keypad" => &["grid"],
        "hughes_watchdog" => &["load"],
        "miraie" => &["heat_pump"],
        "panasonic_cc" => &["heat_pump"],
        "vestel" => &["heat_pump"],
        "tcl_ac" => &["heat_pump"],
        "haier_smart_air2" => &["heat_pump"],
        "wf_rac" => &["heat_pump"],
        "pool_lab" => &["load"],
        "intellipool" => &["load"],
        "intelli_center" => &["load"],
        "ge_smart_hq" => &["heat_pump"],
        "haier_evo" => &["heat_pump"],
        "bradford_white_wave" => &["heat_pump"],
        "bradford_white_connect" => &["heat_pump"],
        "solisart" => &["heat_pump"],
        "ravelli" => &["heat_pump"],
        "eurevia" => &["heat_pump"],
        "naturela" => &["heat_pump"],
        "loex" => &["sensor"],
        "besmart" => &["heat_pump"],
        "duepi_evo" => &["heat_pump"],
        "vaillant_plus" => &["heat_pump"],
        "vaillant_vsmart" => &["heat_pump"],
        "centrometal" => &["heat_pump"],
        "madoka_ble" => &["heat_pump"],
        "dkn_cloud" => &["heat_pump"],
        "tcl_heat_pump" => &["heat_pump"],
        "ecoflow_app" => &["battery", "pv", "grid", "load"],
        "anker_solix" => &["battery", "pv", "grid", "load"],
        "energytrak" => &["meter"],
        "dji_power_ble" => &["battery"],
        "allpowers_ble" => &["battery"],
        "ugreen_ble" => &["battery"],
        "ecoflow_usb" => &["battery", "pv"],
        "base_power" => &["battery", "pv", "grid", "load"],
        "solaredge_optimizers" => &["pv"],
        "haipower" => &["pv", "battery", "load"],
        "eybond_ascii" => &["load", "pv", "battery"],
        "miio" => &["load"],
        "homewizard_lite" => &["load"],
        "denkovi" => &["load"],
        "isypower" => &["pv", "battery"],
        "siseli" => &["pv", "battery"],
        "hoymiles_cloud" => &["pv", "battery"],
        "growatt_shiner" => &["pv", "grid", "battery"],
        "saj_ble" => &["pv"],
        "saj_esolar" => &["pv", "battery", "grid"],
        "foxess_cloud" => &["pv", "grid", "battery"],
        "fronius_solarweb" => &["pv", "grid", "battery"],
        "weg_solar" => &["pv"],
        "gne" => &["pv"],
        "smart_pv_router" => &["heating_rod", "grid", "pv", "battery"],
        "beem" => &["battery", "pv", "grid"],
        "eleven_energy" => &["pv", "battery"],
        "emporia" if e.id == "emporia-monitor" => &["grid"],
        "emporia" if e.id == "emporia-charger" => &["wallbox"],
        "emporia" if e.id == "emporia-vehicle" => &["vehicle"],
        "emporia" => &["load"],
        "obi_energy" => &["meter", "load"],
        "kraft_plugg" => &["meter"],
        "solar_buffer" => &["heating_rod"],
        "fhe_solar" => &["pv"],
        "home_wizard_v2" => &["meter", "battery", "load"],
        "max_smart" => &["load"],
        "bromic" => &["load"],
        "smartbox" => &["load"],
        "t_smart" => &["heating_rod"],
        "toon" => &["grid", "pv"],
        "d3net" => &["heat_pump"],
        "daikin_hot_water" => &["heat_pump"],
        "smart_guard" => &["heat_pump"],
        "rego" => &["heat_pump"],
        "esphome_device" => &["grid", "pv", "battery", "load"],
        "esphome_tesla" => &["wallbox"],
        "wallbox_gateway" => &["wallbox"],
        "wallbox_ble" => &["wallbox"],
        "charge_point" => &["wallbox"],
        "charge_amps" => &["wallbox"],
        "pace_bms" => &["battery"],
        "lightwave_energy" => &["meter"],
        "owl_cm160" => &["meter"],
        "powerpal_ble" => &["meter"],
        "goodwe_sec1000" => &["grid", "inverter"],
        "sma_ennexos" => &["grid", "pv", "battery"],
        "kaco_hybrid10" => &["battery", "pv", "grid"],
        "rev_pi" => &["load", "control_input"],
        "one_wire" => &["sensor"],
        "samsung_ess" => &["battery", "pv"],
        "dess" => &["battery", "pv"],
        "victron_mk3" | "pylontech" | "victron_ble" => &["battery"],
        "duosida" => &["wallbox"],
        "km200" | "waterkotte" | "dewarmte" => &["heat_pump"],
        "bluetti_ble" | "renogy_ble" => &["battery", "pv"],
        "energenie" | "hisense_ac" | "livisi" => &["load"],
        "sense" => &["meter", "pv"],
        "shelly" if e.id.contains("meter") => &["meter"],
        "shelly" => &["load"],
        "sigenergy" | "giv_energy" | "sun_power" => &["pv", "battery", "grid"],
        "volkszaehler_ws" | "tibber_pulse" => &["grid"],
        "niko" | "tapo" | "kasa" | "fritz" => &["load"],
        "tuya" if e.id == "tuya-powerness" => &["battery", "pv"],
        "tuya" if e.id == "tuya-heat_pump" => &["heat_pump"],
        "tuya" if e.id != "tuya-plug" => &["wallbox"],
        "tuya" => &["load"],
        _ => &[],
    };
    native.iter().map(|s| (*s).to_owned()).collect()
}

/// The catalog entry a device configuration was made from: by `catalog` (the entry id the
/// app records), by profile, or by driver and fixed settings.
pub fn catalog_entry_for(cfg: &DriverConfig, catalog_id: Option<&str>) -> Option<&'static CatalogEntry> {
    let all = catalog();
    if let Some(id) = catalog_id
        && let Some(e) = all.iter().find(|e| e.id == id)
    {
        return Some(e);
    }
    let v = serde_json::to_value(cfg).ok()?;
    let driver = v.get("driver")?.as_str()?;
    if let Some(p) = v.get("profile").and_then(|p| p.as_str()) {
        return all.iter().find(|e| e.id == p);
    }
    let text = |x: &serde_json::Value| match x {
        serde_json::Value::String(s) => s.clone(),
        o => o.to_string(),
    };
    all.iter()
        .filter(|e| e.driver == driver)
        .filter(|e| {
            e.fields
                .iter()
                .filter(|f| f.kind == "fixed")
                .all(|f| v.get(f.key).map(text).as_deref() == f.default)
        })
        .max_by_key(|e| e.fields.iter().filter(|f| f.kind == "fixed").count())
}

/// Vendor, model and asset kinds of a configured device as the catalog names them, for a
/// simulated stand-in. The model is the first product name when the entry lists products.
pub fn identity(
    cfg: &DriverConfig,
    catalog_id: Option<&str>,
) -> (String, String, Vec<openhems_model::AssetKind>) {
    let driver = serde_json::to_value(cfg)
        .ok()
        .and_then(|v| v.get("driver").and_then(|d| d.as_str()).map(str::to_owned))
        .unwrap_or_default();
    let Some(e) = catalog_entry_for(cfg, catalog_id) else {
        return (driver, String::new(), vec![openhems_model::AssetKind::Meter]);
    };
    let model = e
        .products
        .first()
        .map(|p| p.strip_prefix(&format!("{} ", e.vendor)).unwrap_or(p).to_owned())
        .unwrap_or_else(|| e.model.clone());
    let mut kinds: Vec<openhems_model::AssetKind> = catalog_kinds(e)
        .iter()
        .filter_map(|k| serde_json::from_value(serde_json::Value::String(k.clone())).ok())
        .collect();
    if kinds.is_empty() {
        kinds.push(openhems_model::AssetKind::Meter);
    }
    (e.vendor.clone(), model, kinds)
}

/// A configuration of a catalog entry that needs no real connection: placeholders where
/// the entry asks for an address, account or key. For simulated devices (the demo).
pub fn demo_config(e: &CatalogEntry) -> serde_json::Value {
    let mut c = serde_json::json!({ "driver": e.driver });
    if e.fields.is_empty() {
        c["profile"] = e.id.into();
        match e.driver {
            "mqtt" => {
                c["broker"] = serde_json::json!({ "host": "192.168.1.10", "port": 1883 });
                if e.params.iter().any(|p| p == "prefix") {
                    c["prefix"] = "demo".into();
                }
            }
            "http" => {
                if !e.cloud {
                    c["host"] = "192.168.1.50".into();
                }
                let ps: serde_json::Map<String, serde_json::Value> =
                    e.params.iter().map(|p| (p.clone(), "demo".into())).collect();
                if !ps.is_empty() {
                    c["params"] = ps.into();
                }
            }
            _ => {
                c["transport"] = "tcp".into();
                c["host"] = "192.168.1.50".into();
                c["port"] = 502.into();
                c["unit"] = e.unit.into();
                if e.params.iter().any(|p| p == "nominal_power") {
                    c["nominal_power"] = 10_000.0.into();
                }
            }
        }
        return c;
    }
    for f in &e.fields {
        let v: serde_json::Value = match (f.kind, f.default) {
            ("fixed", d) => d.unwrap_or_default().into(),
            ("number", Some(d)) => d.parse::<f64>().map_or(d.into(), |n| {
                if n.fract() == 0.0 {
                    serde_json::json!(n as i64)
                } else {
                    serde_json::json!(n)
                }
            }),
            ("bool", Some(d)) => (d == "true").into(),
            (_, Some(d)) => d.into(),
            _ if !f.required && f.kind != "hidden" => continue,
            ("number", None) => 1.into(),
            ("bool", None) => false.into(),
            (_, None) if f.key == "host" => "192.168.1.50".into(),
            (_, None) => "demo".into(),
        };
        c[f.key] = v;
    }
    c
}

/// Product names of the catalog entries beyond those of the profiles and drivers.
const ALIASES: &str = include_str!("../../../profiles/aliases.toml");

/// Bundled profiles whose devices a built-in driver serves in full.
const SUPERSEDED: &[&str] = &["kaco-nh3"];

pub fn catalog() -> &'static [CatalogEntry] {
    static C: std::sync::LazyLock<Vec<CatalogEntry>> = std::sync::LazyLock::new(|| {
        let mut v: Vec<CatalogEntry> = Vec::new();
        for (id, text) in MODBUS_PROFILES {
            // Profiles a built-in driver extends: the driver is the entry.
            if SUPERSEDED.contains(id) {
                continue;
            }
            if let Ok(p) = openhems_driver::profile::Profile::parse(text) {
                v.push(CatalogEntry {
                    id,
                    driver: "modbus",
                    vendor: p.vendor,
                    model: p.model,
                    products: p.products,
                    unit: p.unit,
                    defaults: p.defaults,
                    secret: false,
                    login: false,
                    cloud: false,
                    oauth: false,
                    params: modbus_params(&p.circuits, &p.control, &p.read),
                    optional: if p.circuits.is_some() {
                        vec!["circuit".into()]
                    } else {
                        Vec::new()
                    },
                    fields: Vec::new(),
                });
            }
        }
        for (id, text) in HTTP_PROFILES {
            if let Ok(p) = HttpProfile::parse(text) {
                let secret = text.contains("{secret}");
                let login = text.contains("{username}") || text.contains("{password}") || p.basic_auth;
                let cloud = p.url.as_deref().is_some_and(|u| !u.contains("{host}"));
                let oauth = p.oauth.is_some();
                let secret = secret && !oauth;
                let params = profile_params(text);
                v.push(CatalogEntry {
                    id,
                    driver: "http",
                    vendor: p.vendor,
                    model: p.model,
                    products: p.products,
                    unit: 1,
                    defaults: Default::default(),
                    secret,
                    login,
                    cloud,
                    oauth,
                    params,
                    optional: p.optional,
                    fields: Vec::new(),
                });
            }
        }
        for (id, text) in MQTT_PROFILES {
            if let Ok(p) = toml::from_str::<MqttProfile>(text) {
                v.push(CatalogEntry {
                    id,
                    driver: "mqtt",
                    vendor: p.vendor,
                    model: p.model,
                    products: p.products,
                    unit: 1,
                    defaults: [("port".to_owned(), toml::Value::Integer(1883))].into(),
                    secret: false,
                    login: true,
                    cloud: false,
                    oauth: false,
                    params: if p.prefix_placeholder.is_some() {
                        vec!["prefix".to_owned()]
                    } else {
                        Vec::new()
                    },
                    optional: Vec::new(),
                    fields: Vec::new(),
                });
            }
        }
        for (driver, vendor, model, products, fields) in NATIVE {
            // Entries that share a driver differ by their fixed setting (e.g. Tuya kinds).
            let id: &'static str = match fields.iter().find(|f| f.kind == "fixed") {
                Some(f) => Box::leak(format!("{driver}-{}", f.default.unwrap_or_default()).into_boxed_str()),
                None => driver,
            };
            v.push(CatalogEntry {
                id,
                driver,
                vendor: (*vendor).to_owned(),
                model: (*model).to_owned(),
                products: products.iter().map(|p| (*p).to_owned()).collect(),
                unit: 1,
                defaults: Default::default(),
                secret: false,
                login: false,
                cloud: CLOUD_NATIVE.contains(driver),
                oauth: fields.iter().any(|f| f.kind == "hidden"),
                params: Vec::new(),
                optional: Vec::new(),
                fields: fields.to_vec(),
            });
        }
        for (id, vendor, model, products, kind) in eebus::CATALOG {
            v.push(CatalogEntry {
                id,
                driver: "eebus",
                vendor: (*vendor).to_owned(),
                model: (*model).to_owned(),
                products: products.iter().map(|p| (*p).to_owned()).collect(),
                unit: 1,
                defaults: Default::default(),
                secret: false,
                login: false,
                cloud: false,
                oauth: false,
                params: Vec::new(),
                optional: Vec::new(),
                fields: vec![f("ski", "text", true, None), f("kind", "fixed", true, Some(kind))],
            });
        }
        for (brand, vendor, model, products, fields) in vehicles::catalog::CATALOG {
            let mut all = vec![f("brand", "fixed", true, Some(brand))];
            all.extend_from_slice(fields);
            v.push(CatalogEntry {
                id: Box::leak(format!("vehicle-{brand}").into_boxed_str()),
                driver: "vehicle",
                vendor: (*vendor).to_owned(),
                model: (*model).to_owned(),
                products: products.iter().map(|p| (*p).to_owned()).collect(),
                unit: 1,
                defaults: Default::default(),
                secret: false,
                login: false,
                cloud: true,
                oauth: vehicles::browser_sign_in(brand),
                params: Vec::new(),
                optional: Vec::new(),
                fields: all,
            });
        }
        // More product names per entry, so a search finds each device by its own name.
        if let Ok(toml::Value::Table(t)) = ALIASES.parse::<toml::Value>() {
            for e in &mut v {
                let more = t
                    .get(e.id)
                    .and_then(|x| x.get("products"))
                    .and_then(|p| p.as_array());
                for p in more.into_iter().flatten().filter_map(|p| p.as_str()) {
                    if !e.products.iter().any(|x| x.eq_ignore_ascii_case(p)) {
                        e.products.push(p.to_owned());
                    }
                }
            }
        }
        v.sort_by(|a, b| (a.vendor.to_lowercase(), &a.model).cmp(&(b.vendor.to_lowercase(), &b.model)));
        v
    });
    &C
}

#[cfg(test)]
mod catalog_tests {
    #[test]
    fn placeholders_use_braces() {
        // `<name>` is not a placeholder: it would reach the device as it stands.
        let re = regex::Regex::new(r#"(?m)^(path|url|topic|pointer) = "[^"]*<[a-z_]+>"#).unwrap();
        for (id, text) in super::HTTP_PROFILES.iter().chain(super::MQTT_PROFILES) {
            assert!(!re.is_match(text), "{id}");
        }
    }

    #[test]
    fn daikin_onecta_pointers_find_the_tank() {
        let p = openhems_driver::http_json::HttpProfile::parse(
            &super::lookup(super::HTTP_PROFILES, "daikin-onecta", None).unwrap(),
        )
        .unwrap();
        let doc = serde_json::json!([{
            "id": "gw-1",
            "managementPoints": [
                {"embeddedId": "gateway", "managementPointType": "gateway"},
                {"embeddedId": "domesticHotWaterTank", "managementPointType": "domesticHotWaterTank",
                 "isPowerfulModeActive": {"settable": false, "value": true},
                 "sensoryData": {"value": {"tankTemperature": {"value": 48}}}}
            ]
        }]);
        let e = super::catalog().iter().find(|e| e.id == "daikin-onecta").unwrap();
        assert!(e.oauth && e.params.contains(&"client_secret".to_owned()));
        for r in &p.read {
            let ptr = r
                .pointer
                .replace("{device_id}", "gw-1")
                .replace("{dhw_point}", "domesticHotWaterTank");
            assert!(
                openhems_driver::http_json::pointer_number(&doc, &ptr).is_some(),
                "{ptr}"
            );
        }
    }

    #[test]
    fn every_native_entry_forms_a_configuration() {
        for (driver, _, model, _, fields) in super::NATIVE {
            let mut m = serde_json::Map::new();
            m.insert("driver".into(), (*driver).into());
            for f in *fields {
                let v: serde_json::Value = match (f.kind, f.default) {
                    ("number", d) => match d.map(|d| (d.parse::<i64>(), d.parse::<f64>())) {
                        Some((Ok(i), _)) => i.into(),
                        Some((_, Ok(x))) => x.into(),
                        _ => 1.into(),
                    },
                    ("bool", d) => (d == Some("true")).into(),
                    (_, Some(d)) => d.into(),
                    _ => "1".into(),
                };
                m.insert(f.key.into(), v);
            }
            let r = serde_json::from_value::<super::DriverConfig>(serde_json::Value::Object(m.clone()));
            assert!(r.is_ok(), "{driver} {model}: {r:?} from {m:?}");
        }
    }

    #[test]
    fn search_folds_joins_and_forgives() {
        let has = |q: &str, id: &str| crate::search(q).iter().any(|(_, e)| e.id == id);
        assert!(has("goe", "go_e"));
        assert!(has("go-e", "go_e"));
        assert!(has("braiins", "braiins_os"));
        assert!(has("brains os", "braiins_os"));
        assert!(has("ladestation zappi", "myenergi") || has("zappi", "myenergi"));
        assert!(has("wärmepumpe nilan", "nilan_cts600"));
        assert!(has("samsung klimaanlage", "samsung_dplug"));
        assert!(super::search_words("Haßfurt Göteborg") == ["hassfurt", "goteborg"]);
        assert!(super::edit1(
            &['s', 'o', 'l', 'a', 'x'],
            &['s', 'o', 'l', 'x', 'a']
        ));
    }

    #[test]
    fn every_catalog_entry_can_be_simulated() {
        use crate::{DriverConfig, catalog, catalog_entry_for, demo_config, identity};
        let mut bad = Vec::new();
        for e in catalog() {
            let c = demo_config(e);
            match serde_json::from_value::<DriverConfig>(c.clone()) {
                Ok(cfg) => {
                    assert_eq!(catalog_entry_for(&cfg, Some(e.id)).map(|x| x.id), Some(e.id));
                    let (_, _, kinds) = identity(&cfg, Some(e.id));
                    assert!(!kinds.is_empty(), "{}", e.id);
                }
                Err(err) => bad.push(format!("{}: {err} in {c}", e.id)),
            }
        }
        assert!(bad.is_empty(), "{} entries:\n{}", bad.len(), bad.join("\n"));
        let go_e = serde_json::from_value::<DriverConfig>(serde_json::json!({"driver": "go_e", "host": "x"}))
            .unwrap();
        let (v, m, k) = identity(&go_e, None);
        assert_eq!((v.as_str(), m.as_str()), ("go-e", "Charger Gemini"));
        assert_eq!(k, vec![openhems_model::AssetKind::Wallbox]);
    }

    #[test]
    fn catalog_lists_profiles() {
        let c = super::catalog();
        assert!(c.len() > 100, "{}", c.len());
        assert!(c.iter().any(|e| e.id == "solarmanager-local" && e.secret));
        assert!(c.iter().any(|e| e.matches("thermondo")));
        // Word starts for short words: "elli" is not "intelligent".
        assert!(
            !crate::search("elli")
                .iter()
                .any(|(_, e)| e.model.contains("Intelligent"))
        );
        for (q, driver) in [
            ("zappi", "myenergi"),
            ("ohme", "ohme"),
            ("pod point", "pod_point"),
            ("altherma 3", "http"),
            ("nibe f730", "http"),
            ("aquarea l series", "mqtt"),
            ("heishamon", "mqtt"),
            ("qube heat pump", "modbus"),
            ("conexa", "smgw"),
            ("silla prism", "mqtt"),
            ("oncharger", "http"),
            ("omnik", "http"),
            ("growatt thor", "ocpp"),
            ("hypervolt", "hypervolt"),
            ("homevolt", "homevolt"),
            ("chargeu", "chargeu"),
            ("chargebig", "chargebig"),
            ("ratio io6", "ratio"),
            ("evnex", "evnex"),
            ("evc-net charge point", "evcnet"),
            ("monta", "http"),
            ("50five home charger", "http"),
            ("powerness m01", "tuya"),
            ("smappee ev wall", "smappee_ev"),
            ("neurio", "neurio"),
            ("axpert king", "voltronic"),
            ("mk3-usb", "victron_mk3"),
            ("duosida", "duosida"),
            ("waterkotte", "waterkotte"),
            ("dewarmte", "dewarmte"),
            ("ingecon sun storage", "ingeteam"),
            ("mastertherm", "http"),
            ("compress 6000", "km200"),
            ("force h2", "pylontech"),
            ("heliotherm", "modbus"),
            ("evduty smart", "evduty"),
            ("resu16h prime", "http"),
            ("bluetti eb3a", "bluetti_ble"),
            ("renogy rover", "renogy_ble"),
            ("victron smartshunt", "victron_ble"),
            ("canadian solar ep cube", "ep_cube"),
            ("sunology stream", "sunology"),
            ("ac heating xcc", "xcc"),
            ("soltaro", "battery_system"),
            ("nilan cts600", "nilan_cts600"),
            ("clever-pv", "clever_pv"),
            ("samsung dplug", "samsung_dplug"),
            ("braiins", "braiins_os"),
            ("heatmiser prt", "heatmiser_v3"),
            ("vistapool", "vistapool"),
            ("tolo sauna", "tolo"),
            ("nuheat", "nuheat"),
            ("apcupsd", "apcupsd"),
            ("zinvolt", "zinvolt"),
            ("haismart", "haismart"),
            ("tcl home", "tcl_home"),
            ("haier smartair2 cloud", "haier_smart_air2_cloud"),
            ("meter macs", "meter_macs"),
            ("e-redes", "e_redes"),
            ("leneda", "leneda"),
            ("hedno", "hedno"),
            ("esb networks", "esb_networks"),
            ("energa", "energa"),
            ("netz noe", "netz_noe"),
            ("wiener netze", "wiener_netze"),
            ("cyberpower pdu", "cyberpower_pdu"),
            ("lightwave", "lightwave"),
            ("power ni", "powerni_keypad"),
            ("power watchdog", "hughes_watchdog"),
            ("panasonic miraie", "miraie"),
            ("panasonic comfort cloud", "panasonic_cc"),
            ("vestel air conditioners", "vestel"),
            ("tcl intelligent ac", "tcl_ac"),
            ("haier smartair2 local", "haier_smart_air2"),
            ("mitsubishi heavy wf-rac", "wf_rac"),
            ("pool lab pl35", "pool_lab"),
            ("pentair intellipool", "intellipool"),
            ("pentair intellicenter", "intelli_center"),
            ("ge appliances smarthq", "ge_smart_hq"),
            ("haier evo", "haier_evo"),
            ("bradford white wave", "bradford_white_wave"),
            ("bradford white aerotherm", "bradford_white_connect"),
            ("solisart", "solisart"),
            ("ravelli", "ravelli"),
            ("eurevia regate", "eurevia"),
            ("naturela", "naturela"),
            ("loex xsmart", "loex"),
            ("riello besmart boiler", "besmart"),
            ("duepi evo pellet stove", "duepi_evo"),
            ("vaillant plus china", "vaillant_plus"),
            ("vaillant vsmart netatmo", "vaillant_vsmart"),
            ("centrometal web boiler", "centrometal"),
            ("daikin madoka bluetooth", "madoka_ble"),
            ("daikin dkn cloud", "dkn_cloud"),
            ("tcl heat pump cloud", "tcl_heat_pump"),
            ("ecoflow river 3 app account", "ecoflow_app"),
            ("anker solix solarbank cloud", "anker_solix"),
            ("briggs stratton generator energytrak", "energytrak"),
            ("dji power bluetooth", "dji_power_ble"),
            ("allpowers bluetooth", "allpowers_ble"),
            ("ugreen powerroam bluetooth", "ugreen_ble"),
            ("ecoflow river 3 usb", "ecoflow_usb"),
            ("base power battery", "base_power"),
            ("solaredge optimizers panel", "solaredge_optimizers"),
            ("haipower sandisolar cloud", "haipower"),
            ("zl power gsiii eybond", "eybond_ascii"),
            ("xiaomi chuangmi plug miio", "miio"),
            ("homewizard lite plug", "homewizard_lite"),
            ("denkovi smartden relay", "denkovi"),
            ("isypower materfrance", "isypower"),
            ("solar of things siseli", "siseli"),
            ("hoymiles s-miles home cloud", "hoymiles_cloud"),
            ("growatt shiner cloud", "growatt_shiner"),
            ("saj mc20 bluetooth", "saj_ble"),
            ("saj esolar portal", "saj_esolar"),
            ("foxess cloud openapi", "foxess_cloud"),
            ("fronius solar.web query", "fronius_solarweb"),
            ("weg solar portal", "weg_solar"),
            ("gne micro inverter", "gne"),
            ("smart electromation", "smart_pv_router"),
            ("beem battery", "beem"),
            ("eleven energy hybrid", "eleven_energy"),
            ("emporia vue", "emporia"),
            ("obi energy tracker", "obi_energy"),
            ("kraftplugg haugaland", "kraft_plugg"),
            ("solarbuffer hub boiler", "solar_buffer"),
            ("fhe master 1000", "fhe_solar"),
            ("homewizard api v2 plug-in battery", "home_wizard_v2"),
            ("max hauri maxsmart", "max_smart"),
            ("bromic smart heat link", "bromic"),
            ("helki smartbox heaters", "smartbox"),
            ("t-smart immersion thermostat", "t_smart"),
            ("eneco toon meter", "toon"),
            ("daikin diii-net dta116a51", "d3net"),
            ("daikin airbase hot water", "daikin_hot_water"),
            ("meier tobler smartguard", "smart_guard"),
            ("rego 600 heat pump", "rego"),
            ("esphome native api", "esphome_device"),
            ("tesla esphome bluetooth", "esphome_tesla"),
            ("wallbox pulsar gateway", "wallbox_gateway"),
            ("wallbox pulsar bluetooth", "wallbox_ble"),
            ("chargepoint home flex", "charge_point"),
            ("charge amps", "charge_amps"),
            ("pace bms gobel", "pace_bms"),
            ("lightwaverf energy", "lightwave_energy"),
            ("owl cm160", "owl_cm160"),
            ("powerpal", "powerpal_ble"),
            ("goodwe sec1000", "goodwe_sec1000"),
            ("sma tripower x", "sma_ennexos"),
            ("kaco blueplanet hybrid 10", "kaco_hybrid10"),
            ("revolution pi", "rev_pi"),
            ("1-wire ds18b20", "one_wire"),
            ("samsung sdi", "samsung_ess"),
            ("dess monitor", "dess"),
            ("huisbaasje", "energyflip"),
            ("ultraheat", "heat_meter"),
            ("vitotronic 100 kc2", "optolink"),
            ("energenie", "energenie"),
            ("aeh-w4a1", "hisense_ac"),
            ("livisi", "livisi"),
            ("sense flex", "sense"),
            ("smappee genius", "mqtt"),
            ("defa power", "defa"),
            ("envertech", "http"),
            ("wolf cha", "wolf"),
            ("thermia calibra", "thermia"),
            ("x1 micro", "solax_micro"),
            ("felicity", "felicity"),
            ("eg4 18kpv", "modbus"),
            ("bluetti ep2000", "modbus"),
            ("bluetti ac300", "modbus"),
            ("bluetti apex 300", "modbus"),
            ("powervault", "powervault"),
            ("fusionsolar", "fusion_solar"),
            ("hinen", "hinen"),
            ("oso energy", "http"),
            ("volt time source", "http"),
            ("qvantum", "modbus"),
            ("m-tec", "modbus"),
            ("emh casa", "smgw"),
            ("ppc smgw", "smgw"),
            ("smile p1", "plugwise"),
            ("powersensor", "powersensor"),
            ("givenergy", "giv_energy"),
            ("pvs6", "sun_power"),
            ("apsystems ecu", "apsystems_ecu"),
        ] {
            let hits = crate::search(q);
            assert!(hits.first().is_some_and(|(_, e)| e.driver == driver), "{q}");
        }
        assert!(c.iter().any(|e| e.driver == "ohme" && e.cloud));
        let easee = c.iter().find(|e| e.id == "easee").unwrap();
        assert!(
            easee.login && easee.cloud && easee.params == ["charger"],
            "{:?}",
            easee.params
        );
    }
}
