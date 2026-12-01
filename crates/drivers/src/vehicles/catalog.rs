//! The cloud vehicles as the device form offers them.

use crate::{NativeField, f};

const USER: NativeField = f("user", "text", true, None);
const PASSWORD: NativeField = f("password", "password", true, None);
const VIN: NativeField = f("vin", "text", false, None);
const VIN_REQ: NativeField = f("vin", "text", true, None);
const PIN: NativeField = f("pin", "password", false, None);
const REGION: NativeField = f("region", "text", false, None);
const CLIENT_ID: NativeField = f("client_id", "text", true, None);
const SECRET: NativeField = f("token", "password", true, None);
const REDIRECT: NativeField = f("redirect_uri", "text", true, None);
const REFRESH: NativeField = f("refresh_token", "password", true, None);
/// Filled by the browser sign-in.
const SIGNED_IN: NativeField = f("refresh_token", "hidden", false, None);
const INTERVAL: NativeField = f("interval_min", "number", false, Some("5"));

const USER_PW: &[NativeField] = &[USER, PASSWORD, VIN, INTERVAL];

/// (brand, vendor, model, products, fields).
pub const CATALOG: &[(&str, &str, &str, &[&str], &[NativeField])] = &[
    (
        "renault",
        "Renault",
        "My Renault",
        &[
            "Renault Zoe",
            "Renault Megane E-Tech",
            "Renault Scenic E-Tech",
            "Renault 5 E-Tech",
            "Renault Twingo",
        ],
        &[
            USER,
            PASSWORD,
            VIN,
            f("region", "text", false, Some("de_DE")),
            INTERVAL,
        ],
    ),
    (
        "dacia",
        "Dacia",
        "My Dacia",
        &["Dacia Spring"],
        &[
            USER,
            PASSWORD,
            VIN,
            f("region", "text", false, Some("de_DE")),
            INTERVAL,
        ],
    ),
    (
        "alpine",
        "Alpine",
        "My Alpine",
        &["Alpine A290"],
        &[
            USER,
            PASSWORD,
            VIN,
            f("region", "text", false, Some("de_DE")),
            INTERVAL,
        ],
    ),
    (
        "kia",
        "Kia",
        "Kia Connect (Europe)",
        &["Kia EV6", "Kia EV9", "Kia Niro EV", "Kia EV3", "Kia Soul EV"],
        &[USER, REFRESH, PIN, VIN, INTERVAL],
    ),
    (
        "hyundai",
        "Hyundai",
        "Bluelink (Europe, Australia)",
        &[
            "Hyundai Ioniq 5",
            "Hyundai Ioniq 6",
            "Hyundai Kona Elektro",
            "Hyundai Inster",
        ],
        &[USER, REFRESH, PIN, VIN, REGION, INTERVAL],
    ),
    (
        "genesis",
        "Genesis",
        "Genesis Connected Services (Europe)",
        &["Genesis GV60", "Genesis Electrified GV70"],
        &[USER, REFRESH, PIN, VIN, INTERVAL],
    ),
    (
        "peugeot",
        "Peugeot",
        "MyPeugeot",
        &[
            "Peugeot e-208",
            "Peugeot e-2008",
            "Peugeot e-308",
            "Peugeot e-3008",
        ],
        &[VIN, REGION, SIGNED_IN, INTERVAL],
    ),
    (
        "citroen",
        "Citroën",
        "MyCitroën",
        &["Citroën ë-C4", "Citroën ë-C3", "Citroën ë-Berlingo"],
        &[VIN, REGION, SIGNED_IN, INTERVAL],
    ),
    (
        "ds",
        "DS",
        "MyDS",
        &["DS 3 E-Tense"],
        &[VIN, REGION, SIGNED_IN, INTERVAL],
    ),
    (
        "opel",
        "Opel",
        "myOpel",
        &[
            "Opel Corsa Electric",
            "Opel Mokka Electric",
            "Opel Astra Electric",
        ],
        &[VIN, REGION, SIGNED_IN, INTERVAL],
    ),
    (
        "vauxhall",
        "Vauxhall",
        "MyVauxhall",
        &["Vauxhall Corsa Electric", "Vauxhall Mokka Electric"],
        &[VIN, REGION, SIGNED_IN, INTERVAL],
    ),
    (
        "vw",
        "Volkswagen",
        "EU Data Act portal",
        &[
            "Volkswagen ID.3",
            "Volkswagen ID.4",
            "Volkswagen ID.7",
            "Volkswagen ID. Buzz",
            "Volkswagen e-Golf",
            "Volkswagen e-up!",
        ],
        USER_PW,
    ),
    (
        "audi",
        "Audi",
        "EU Data Act portal",
        &[
            "Audi Q4 e-tron",
            "Audi Q6 e-tron",
            "Audi e-tron GT",
            "Audi Q8 e-tron",
        ],
        USER_PW,
    ),
    (
        "seat",
        "SEAT",
        "EU Data Act portal",
        &["SEAT Mii electric"],
        USER_PW,
    ),
    (
        "cupra",
        "Cupra",
        "EU Data Act portal",
        &["Cupra Born", "Cupra Tavascan"],
        USER_PW,
    ),
    (
        "skoda",
        "Škoda",
        "MyŠkoda app",
        &["Škoda Enyaq", "Škoda Elroq", "Škoda Citigo e iV"],
        USER_PW,
    ),
    (
        "skoda_dataact",
        "Škoda",
        "EU Data Act portal",
        &["Škoda Enyaq", "Škoda Elroq"],
        USER_PW,
    ),
    (
        "myskoda",
        "Škoda",
        "MyŠkoda public API",
        &["Škoda Enyaq", "Škoda Elroq"],
        &[f("token", "password", true, None), VIN_REQ, INTERVAL],
    ),
    (
        "bmw",
        "BMW",
        "BMW CarData",
        &[
            "BMW i3", "BMW i4", "BMW i5", "BMW i7", "BMW iX", "BMW iX1", "BMW iX2", "BMW iX3",
        ],
        &[CLIENT_ID, VIN, SIGNED_IN, INTERVAL],
    ),
    (
        "mini",
        "Mini",
        "Mini CarData",
        &["Mini Cooper SE", "Mini Countryman SE", "Mini Aceman"],
        &[CLIENT_ID, VIN, SIGNED_IN, INTERVAL],
    ),
    (
        "mercedes",
        "Mercedes-Benz",
        "Mercedes me",
        &[
            "Mercedes-Benz EQA",
            "Mercedes-Benz EQB",
            "Mercedes-Benz EQC",
            "Mercedes-Benz EQE",
            "Mercedes-Benz EQS",
        ],
        &[REFRESH, VIN, REGION, INTERVAL],
    ),
    (
        "smart",
        "smart",
        "smart EQ (Mercedes me)",
        &["smart EQ fortwo", "smart EQ forfour"],
        &[REFRESH, VIN, REGION, INTERVAL],
    ),
    (
        "smart_hello",
        "smart",
        "Hello smart",
        &["smart #1", "smart #3", "smart #5"],
        USER_PW,
    ),
    (
        "volvo",
        "Volvo",
        "Connected Vehicle API",
        &[
            "Volvo EX30",
            "Volvo EX40",
            "Volvo EC40",
            "Volvo EX90",
            "Volvo XC40 Recharge",
        ],
        &[
            CLIENT_ID,
            SECRET,
            f("api_key", "password", true, None),
            REDIRECT,
            VIN,
            SIGNED_IN,
            INTERVAL,
        ],
    ),
    (
        "polestar",
        "Polestar",
        "Polestar Data Portal",
        &["Polestar 2", "Polestar 3", "Polestar 4"],
        &[CLIENT_ID, SECRET, f("account", "text", true, None), VIN, INTERVAL],
    ),
    (
        "nissan",
        "Nissan",
        "NissanConnect (Leaf)",
        &["Nissan Leaf"],
        USER_PW,
    ),
    (
        "nissan_ariya",
        "Nissan",
        "NissanConnect (Ariya, Micra)",
        &["Nissan Ariya", "Nissan Micra"],
        USER_PW,
    ),
    (
        "toyota",
        "Toyota",
        "MyToyota (Europe)",
        &["Toyota bZ4X", "Toyota C-HR+", "Toyota Proace Electric"],
        USER_PW,
    ),
    (
        "lexus",
        "Lexus",
        "Lexus Link (Europe)",
        &["Lexus UX 300e", "Lexus RZ"],
        USER_PW,
    ),
    (
        "ford",
        "Ford",
        "FordConnect Query",
        &[
            "Ford Mustang Mach-E",
            "Ford Explorer EV",
            "Ford E-Transit",
            "Ford F-150 Lightning",
        ],
        &[CLIENT_ID, SECRET, REDIRECT, SIGNED_IN, INTERVAL],
    ),
    (
        "ford_connect",
        "Ford",
        "FordConnect (older API)",
        &["Ford Mustang Mach-E"],
        &[CLIENT_ID, SECRET, VIN, SIGNED_IN, INTERVAL],
    ),
    (
        "mg",
        "MG",
        "iSMART",
        &[
            "MG4 Electric",
            "MG5 Electric",
            "MG ZS EV",
            "MG Marvel R",
            "MG Cyberster",
        ],
        &[USER, PASSWORD, VIN_REQ, REGION, INTERVAL],
    ),
    (
        "aiways",
        "Aiways",
        "Aiways app",
        &["Aiways U5", "Aiways U6"],
        &[USER, PASSWORD, VIN_REQ, INTERVAL],
    ),
    (
        "niu",
        "NIU",
        "NIU app",
        &["NIU NQi", "NIU MQi", "NIU UQi"],
        &[USER, PASSWORD, f("vin", "text", true, None), INTERVAL],
    ),
    (
        "zero",
        "Zero Motorcycles",
        "Zero app",
        &["Zero SR/F", "Zero SR/S", "Zero FX"],
        USER_PW,
    ),
    (
        "tronity",
        "TRONITY",
        "TRONITY API",
        &["TRONITY (many makes)"],
        &[CLIENT_ID, SECRET, VIN, INTERVAL],
    ),
    (
        "tibber",
        "Tibber",
        "Tibber Data API",
        &["Vehicles linked in the Tibber app"],
        &[CLIENT_ID, SECRET, REDIRECT, VIN, SIGNED_IN, INTERVAL],
    ),
    (
        "octopus_de",
        "Octopus Energy",
        "Intelligent Octopus (Germany)",
        &["Vehicles under Intelligent Octopus"],
        &[USER, PASSWORD, f("account", "text", false, None), INTERVAL],
    ),
    (
        "octopus_it",
        "Octopus Energy",
        "Intelligent Octopus (Italy)",
        &["Vehicles under Intelligent Octopus"],
        &[USER, PASSWORD, f("account", "text", false, None), INTERVAL],
    ),
    (
        "ovms",
        "OVMS",
        "Open Vehicle Monitoring System",
        &["Renault Twizy", "Nissan Leaf (OVMS)", "Smart ED (OVMS)"],
        &[
            USER,
            PASSWORD,
            VIN_REQ,
            f("server", "text", false, Some("api.openvehicles.com")),
            INTERVAL,
        ],
    ),
    (
        "connected_cars",
        "connectedcars.io",
        "Connected Cars",
        &["Volkswagen Australia app"],
        &[
            f("token", "password", true, None),
            VIN,
            f("server", "text", false, Some("au1.connectedcars.io")),
            f("account", "text", false, Some("vwaustralia:app")),
            INTERVAL,
        ],
    ),
];
