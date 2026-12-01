//! Country templates: the settings that follow from where the house is.
//!
//! A template fills in time zone, currency, the market price source of the bidding zone,
//! how export is settled and the structure of power charges where the rules are the same
//! for everyone in the country or region. Amounts that differ by supplier or grid
//! operator (prices, fees, capacity brackets) are left to the household.

use serde_json::{Value as Json, json};

pub struct Country {
    /// ISO 3166 code, with a region suffix where rules differ inside the country.
    pub code: &'static str,
    /// The name in the country's own language.
    pub name: &'static str,
    pub timezone: &'static str,
    pub currency: &'static str,
    /// The usual meter interface for the "Add a meter" form.
    pub meter: &'static str,
    /// Price source of the bidding zone, if a free one exists.
    pub prices: Option<&'static [(&'static str, &'static str)]>,
    extra: fn() -> Vec<(&'static str, Json)>,
}

fn none() -> Vec<(&'static str, Json)> {
    Vec::new()
}

pub const COUNTRIES: &[Country] = &[
    Country {
        code: "AT",
        name: "Österreich",
        timezone: "Europe/Vienna",
        currency: "EUR",
        meter: "dlms",
        prices: Some(&[("provider", "awattar"), ("country", "at")]),
        extra: none,
    },
    Country {
        code: "BE-VLG",
        name: "België (Vlaanderen)",
        timezone: "Europe/Brussels",
        currency: "EUR",
        meter: "p1",
        prices: Some(&[("provider", "energy_charts"), ("zone", "BE")]),
        // Capacity tariff: price per kW and year on the monthly quarter-hour peak, at
        // least 2.5 kW. The price itself is the grid operator's.
        extra: || {
            vec![(
                "tariff.capacity",
                json!([{ "name": "Capaciteitstarief", "type": "peak", "price": 0.0, "per": "year",
                         "interval_minutes": 15, "min_kw": 2.5 }]),
            )]
        },
    },
    Country {
        code: "BE",
        name: "Belgique (Wallonie, Bruxelles)",
        timezone: "Europe/Brussels",
        currency: "EUR",
        meter: "p1",
        prices: Some(&[("provider", "energy_charts"), ("zone", "BE")]),
        extra: none,
    },
    Country {
        code: "CH",
        name: "Schweiz",
        timezone: "Europe/Zurich",
        currency: "CHF",
        meter: "p1",
        prices: None,
        extra: none,
    },
    Country {
        code: "CZ",
        name: "Česko",
        timezone: "Europe/Prague",
        currency: "CZK",
        meter: "d0",
        prices: Some(&[("provider", "energy_charts"), ("zone", "CZ")]),
        extra: none,
    },
    Country {
        code: "DE",
        name: "Deutschland",
        timezone: "Europe/Berlin",
        currency: "EUR",
        meter: "sml",
        prices: Some(&[("provider", "energy_charts"), ("zone", "DE-LU")]),
        extra: none,
    },
    Country {
        code: "DK-1",
        name: "Danmark (Vest, DK1)",
        timezone: "Europe/Copenhagen",
        currency: "DKK",
        meter: "dlms",
        prices: Some(&[("provider", "energi_data_service"), ("area", "DK1")]),
        extra: none,
    },
    Country {
        code: "DK-2",
        name: "Danmark (Øst, DK2)",
        timezone: "Europe/Copenhagen",
        currency: "DKK",
        meter: "dlms",
        prices: Some(&[("provider", "energi_data_service"), ("area", "DK2")]),
        extra: none,
    },
    Country {
        code: "EE",
        name: "Eesti",
        timezone: "Europe/Tallinn",
        currency: "EUR",
        meter: "p1",
        prices: Some(&[("provider", "elering"), ("country", "ee")]),
        extra: none,
    },
    Country {
        code: "ES",
        name: "España",
        timezone: "Europe/Madrid",
        currency: "EUR",
        meter: "p1",
        prices: None,
        // Simplified compensation: export credited monthly up to the energy cost.
        extra: || {
            vec![(
                "tariff.settlement",
                json!({ "type": "net_billing", "period": "month", "refund": 0.0 }),
            )]
        },
    },
    Country {
        code: "FI",
        name: "Suomi",
        timezone: "Europe/Helsinki",
        currency: "EUR",
        meter: "p1",
        prices: Some(&[("provider", "elering"), ("country", "fi")]),
        extra: none,
    },
    Country {
        code: "FR",
        name: "France",
        timezone: "Europe/Paris",
        currency: "EUR",
        meter: "tic",
        prices: None,
        extra: none,
    },
    Country {
        code: "HU",
        name: "Magyarország",
        timezone: "Europe/Budapest",
        currency: "HUF",
        meter: "p1",
        prices: Some(&[("provider", "energy_charts"), ("zone", "HU")]),
        extra: none,
    },
    Country {
        code: "IT",
        name: "Italia",
        timezone: "Europe/Rome",
        currency: "EUR",
        meter: "p1",
        prices: None,
        extra: none,
    },
    Country {
        code: "LT",
        name: "Lietuva",
        timezone: "Europe/Vilnius",
        currency: "EUR",
        meter: "p1",
        prices: Some(&[("provider", "elering"), ("country", "lt")]),
        extra: none,
    },
    Country {
        code: "LU",
        name: "Lëtzebuerg",
        timezone: "Europe/Luxembourg",
        currency: "EUR",
        meter: "p1",
        prices: Some(&[("provider", "energy_charts"), ("zone", "DE-LU")]),
        extra: none,
    },
    Country {
        code: "LV",
        name: "Latvija",
        timezone: "Europe/Riga",
        currency: "EUR",
        meter: "p1",
        prices: Some(&[("provider", "elering"), ("country", "lv")]),
        extra: none,
    },
    Country {
        code: "NL",
        name: "Nederland",
        timezone: "Europe/Amsterdam",
        currency: "EUR",
        meter: "p1",
        prices: Some(&[("provider", "energy_charts"), ("zone", "NL")]),
        extra: none,
    },
    Country {
        code: "NO",
        name: "Norge",
        timezone: "Europe/Oslo",
        currency: "NOK",
        meter: "dlms",
        prices: Some(&[("provider", "nord_pool"), ("area", "NO1"), ("currency", "NOK")]),
        extra: none,
    },
    Country {
        code: "PL",
        name: "Polska",
        timezone: "Europe/Warsaw",
        currency: "PLN",
        meter: "p1",
        prices: Some(&[("provider", "pse_rce")]),
        // Net billing: export valued at RCE, credited against the bill, 20 % of what is
        // left after twelve months paid out.
        extra: || {
            vec![
                ("tariff.export", json!({ "type": "spot", "factor": 1.0 })),
                (
                    "tariff.settlement",
                    json!({ "type": "net_billing", "period": "year", "refund": 0.2 }),
                ),
            ]
        },
    },
    Country {
        code: "PT",
        name: "Portugal",
        timezone: "Europe/Lisbon",
        currency: "EUR",
        meter: "p1",
        prices: None,
        extra: none,
    },
    Country {
        code: "SE",
        name: "Sverige",
        timezone: "Europe/Stockholm",
        currency: "SEK",
        meter: "p1",
        prices: Some(&[("provider", "nord_pool"), ("area", "SE3"), ("currency", "SEK")]),
        extra: none,
    },
    Country {
        code: "SI",
        name: "Slovenija",
        timezone: "Europe/Ljubljana",
        currency: "EUR",
        meter: "p1",
        prices: Some(&[("provider", "energy_charts"), ("zone", "SI")]),
        extra: none,
    },
    Country {
        code: "GB",
        name: "United Kingdom",
        timezone: "Europe/London",
        currency: "GBP",
        meter: "p1",
        prices: None,
        extra: none,
    },
    Country {
        code: "GR",
        name: "Ελλάδα",
        timezone: "Europe/Athens",
        currency: "EUR",
        meter: "p1",
        prices: None,
        extra: none,
    },
    Country {
        code: "HR",
        name: "Hrvatska",
        timezone: "Europe/Zagreb",
        currency: "EUR",
        meter: "p1",
        prices: None,
        extra: none,
    },
    Country {
        code: "IE",
        name: "Éire / Ireland",
        timezone: "Europe/Dublin",
        currency: "EUR",
        meter: "p1",
        prices: None,
        extra: none,
    },
    Country {
        code: "RO",
        name: "România",
        timezone: "Europe/Bucharest",
        currency: "RON",
        meter: "p1",
        prices: None,
        extra: none,
    },
    Country {
        code: "SK",
        name: "Slovensko",
        timezone: "Europe/Bratislava",
        currency: "EUR",
        meter: "d0",
        prices: None,
        extra: none,
    },
];

pub fn find(code: &str) -> Option<&'static Country> {
    COUNTRIES.iter().find(|c| c.code.eq_ignore_ascii_case(code))
}

impl Country {
    /// Paths and values to set, in order. Settlement and power charges of an earlier
    /// country are cleared first; the price source is replaced.
    pub fn settings(&self) -> Vec<(String, Json)> {
        let mut v: Vec<(String, Json)> = vec![
            ("site.country".into(), json!(self.code)),
            ("site.timezone".into(), json!(self.timezone)),
            ("site.currency".into(), json!(self.currency)),
            ("tariff.currency".into(), json!(self.currency)),
            ("tariff.settlement".into(), Json::Null),
            ("tariff.capacity".into(), Json::Null),
        ];
        if let Some(p) = self.prices {
            v.push(("prices".into(), Json::Null));
            for (k, val) in p {
                v.push((format!("prices.0.{k}"), json!(val)));
            }
        }
        for (k, val) in (self.extra)() {
            v.push((k.to_owned(), val));
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STARTER: &str = "[site]\nname = \"Home\"\ntimezone = \"Europe/Berlin\"\nlocation = { latitude = 52.5, longitude = 13.4 }\ncurrency = \"EUR\"\n\n[site.grid]\nfuse = 35.0\n\n[tariff]\nenergy = { type = \"fixed\", price = 0.30 }\nexport = { type = \"fixed\", price = 0.08 }\n\n[[prices]]\nprovider = \"entsoe\"\ntoken = \"x\"\nzone = \"DE-LU\"\n";

    #[test]
    fn every_template_gives_a_valid_tariff_and_price_source() {
        for c in COUNTRIES {
            let mut cfg = STARTER.to_owned();
            for (p, v) in c.settings() {
                cfg =
                    crate::config_edit::set(&cfg, &p, &v).unwrap_or_else(|e| panic!("{}: {p}: {e}", c.code));
            }
            let v: toml::Value = toml::from_str(&cfg).unwrap_or_else(|e| panic!("{}: {e}\n{cfg}", c.code));
            let t: openhems_tariff::Tariff = v["tariff"]
                .clone()
                .try_into()
                .unwrap_or_else(|e| panic!("{}: {e}\n{cfg}", c.code));
            // Capacity prices are left at zero for the household to fill in; structure only.
            assert!(t.validate().is_empty(), "{}: {:?}", c.code, t.validate());
            for p in v.get("prices").and_then(|p| p.as_array()).into_iter().flatten() {
                let pc: openhems_tariff::ProviderConfig = p
                    .clone()
                    .try_into()
                    .unwrap_or_else(|e| panic!("{}: {e}\n{cfg}", c.code));
                pc.build().unwrap_or_else(|e| panic!("{}: {e}", c.code));
            }
            assert_eq!(v["site"]["currency"].as_str(), Some(c.currency));
            assert!(jiff::tz::TimeZone::get(c.timezone).is_ok(), "{}", c.timezone);
        }
    }

    #[test]
    fn switching_country_clears_rules() {
        let mut cfg = STARTER.to_owned();
        for code in ["PL", "NL"] {
            for (p, v) in find(code).unwrap().settings() {
                cfg = crate::config_edit::set(&cfg, &p, &v).unwrap();
            }
        }
        let v: toml::Value = toml::from_str(&cfg).unwrap();
        assert!(v["tariff"].get("settlement").is_none(), "{cfg}");
        assert_eq!(v["prices"][0]["provider"].as_str(), Some("energy_charts"));
        assert!(v["prices"][0].get("token").is_none());
    }
}
