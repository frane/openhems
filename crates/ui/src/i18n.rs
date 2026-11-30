//! German and English texts.

use openhems_model::Reason;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    De,
    En,
}

impl Lang {
    pub fn from_header(accept: Option<&str>) -> Self {
        match accept {
            Some(a) if a.trim_start().to_ascii_lowercase().starts_with("de") => Lang::De,
            _ => Lang::En,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Lang::De => "de",
            Lang::En => "en",
        }
    }
}

pub fn t(l: Lang, key: &str) -> &'static str {
    let (de, en): (&'static str, &'static str) = match key {
        "overview" => ("Übersicht", "Overview"),
        "plan" => ("Plan", "Plan"),
        "devices" => ("Geräte", "Devices"),
        "history" => ("Verlauf", "History"),
        "costs" => ("Kosten", "Costs"),
        "log" => ("Protokoll", "Log"),
        "grid_operator" => ("Netzbetreiber", "Grid operator"),
        "settings" => ("Einstellungen", "Settings"),
        "login" => ("Anmelden", "Log in"),
        "logout" => ("Abmelden", "Log out"),
        "name" => ("Name", "Name"),
        "password" => ("Passwort", "Password"),
        "grid" => ("Netz", "Grid"),
        "pv" => ("PV", "PV"),
        "battery" => ("Batterie", "Battery"),
        "house" => ("Haus", "House"),
        "surplus" => ("Überschuss", "Surplus"),
        "import" => ("Bezug", "Import"),
        "export" => ("Einspeisung", "Export"),
        "charging" => ("lädt", "charging"),
        "discharging" => ("entlädt", "discharging"),
        "idle" => ("Ruhe", "idle"),
        "price_now" => ("Preis jetzt", "Price now"),
        "today" => ("Heute", "Today"),
        "this_month" => ("Dieser Monat", "This month"),
        "compare_30" => ("Letzte 30 Tage: was wäre wenn", "Last 30 days: what if"),
        "difference" => ("Unterschied", "Difference"),
        "sessions" => ("Ladevorgänge", "Charging sessions"),
        "own_share" => ("Eigenanteil", "Own share"),
        "projected" => ("Hochrechnung", "Projected"),
        "cost" => ("Kosten", "Cost"),
        "avg_price" => ("Ø Preis", "Avg. price"),
        "cheapest" => ("Günstigste Stunden", "Cheapest hours"),
        "goals" => ("Ziele", "Goals"),
        "no_goals" => ("Keine Ziele", "No goals"),
        "warnings" => ("Hinweise", "Notices"),
        "offline" => ("nicht erreichbar", "offline"),
        "online" => ("erreichbar", "online"),
        "mode" => ("Modus", "Mode"),
        "set" => ("Setzen", "Set"),
        "until" => ("bis", "until"),
        "hours" => ("Stunden", "hours"),
        "override" => ("Vorübergehend", "Temporarily"),
        "clear" => ("Aufheben", "Clear"),
        "replan" => ("Neu planen", "Re-plan"),
        "why" => ("Warum", "Why"),
        "no_plan" => (
            "Noch kein Plan (es fehlen Preise oder Messwerte).",
            "No plan yet (prices or measurements missing).",
        ),
        "decisions" => ("Entscheidungen", "Decisions"),
        "events" => ("Ereignisse", "Events"),
        "time" => ("Zeit", "Time"),
        "asset" => ("Anlage", "Asset"),
        "value" => ("Wert", "Value"),
        "reason" => ("Grund", "Reason"),
        "outcome" => ("Ergebnis", "Outcome"),
        "invoices" => ("Rechnungen", "Invoices"),
        "period" => ("Zeitraum", "Period"),
        "energy" => ("Energie", "Energy"),
        "total" => ("Summe", "Total"),
        "status" => ("Status", "Status"),
        "limit" => ("Begrenzung", "Limit"),
        "no_limit" => ("Keine Begrenzung aktiv", "No limit in force"),
        "compliance" => ("Nachweis", "Compliance log"),
        "download_csv" => ("Als CSV herunterladen", "Download CSV"),
        "test_limit" => ("Begrenzung testen", "Test a limit"),
        "minutes" => ("Minuten", "minutes"),
        "release" => ("Freigeben", "Release"),
        "save" => ("Speichern", "Save"),
        "config_note" => (
            "Die Konfiguration wird vor dem Speichern geprüft. Fehler werden mit Feld und Grund gemeldet.",
            "The configuration is checked before it is saved. Errors are reported with field and reason.",
        ),
        "saved" => ("Gespeichert.", "Saved."),
        "error" => ("Fehler", "Error"),
        "soc" => ("Ladestand", "State of charge"),
        "target" => ("Ziel", "Target"),
        "by" => ("bis", "by"),
        "add_goal" => ("Ziel hinzufügen", "Add goal"),
        "delete" => ("Löschen", "Delete"),
        "power" => ("Leistung", "Power"),
        "last_24h" => ("Letzte 24 Stunden", "Last 24 hours"),
        "last_7d" => ("Letzte 7 Tage", "Last 7 days"),
        "daily_energy" => ("Energie pro Tag", "Energy per day"),
        "planned" => ("geplant", "planned"),
        "price" => ("Preis", "Price"),
        "shortfall" => ("Nicht erreichbar", "Cannot be met"),
        "read_only" => ("nur lesen", "read-only"),
        "channels" => ("Messwerte", "Values"),
        "controls" => ("Steuerung", "Control"),
        "open_mode" => (
            "Keine Benutzer eingerichtet: jeder im Netz hat vollen Zugriff. Benutzer mit `openhems user` anlegen.",
            "No users configured: everyone on the network has full access. Add users with `openhems user`.",
        ),
        _ => ("?", "?"),
    };
    match l {
        Lang::De => de,
        Lang::En => en,
    }
}

fn p<'a>(r: &'a Reason, k: &str) -> &'a str {
    r.param(k).unwrap_or("")
}

/// Human text for a reason code.
pub fn reason(l: Lang, r: &Reason, time: &dyn Fn(&str) -> String) -> String {
    let de = l == Lang::De;
    match r.code.as_str() {
        "vehicle_charging" => {
            let pv = p(r, "pv_share");
            if de {
                format!(
                    "Laden {}–{}: {} kWh zu Ø {} ct/kWh (Horizont Ø {} ct), {} % aus PV",
                    time(p(r, "from")),
                    time(p(r, "to")),
                    p(r, "kwh"),
                    p(r, "avg_ct"),
                    p(r, "horizon_avg_ct"),
                    pv
                )
            } else {
                format!(
                    "Charging {}–{}: {} kWh at avg {} ct/kWh (horizon avg {} ct), {} % from PV",
                    time(p(r, "from")),
                    time(p(r, "to")),
                    p(r, "kwh"),
                    p(r, "avg_ct"),
                    p(r, "horizon_avg_ct"),
                    pv
                )
            }
        }
        "battery_grid_charging" => {
            if de {
                format!(
                    "Batterie lädt aus dem Netz {}–{}: {} kWh zu Ø {} ct/kWh",
                    time(p(r, "from")),
                    time(p(r, "to")),
                    p(r, "kwh"),
                    p(r, "avg_ct")
                )
            } else {
                format!(
                    "Battery charges from the grid {}–{}: {} kWh at avg {} ct/kWh",
                    time(p(r, "from")),
                    time(p(r, "to")),
                    p(r, "kwh"),
                    p(r, "avg_ct")
                )
            }
        }
        "battery_holding" => {
            if de {
                format!(
                    "Batterie hält {}–{} ihre Ladung für teurere Zeiten ({} ct/kWh jetzt)",
                    time(p(r, "from")),
                    time(p(r, "to")),
                    p(r, "price_ct")
                )
            } else {
                format!(
                    "Battery holds its charge {}–{} for more expensive hours ({} ct/kWh now)",
                    time(p(r, "from")),
                    time(p(r, "to")),
                    p(r, "price_ct")
                )
            }
        }
        "heat_on_surplus" | "heat_on_cheap_power" | "heat_to_keep_comfort" => {
            let why = match (r.code.as_str(), de) {
                ("heat_on_surplus", true) => "mit PV-Überschuss",
                ("heat_on_surplus", false) => "on PV surplus",
                ("heat_on_cheap_power", true) => "mit günstigem Strom",
                ("heat_on_cheap_power", false) => "on cheap power",
                (_, true) => "um die Komfortgrenzen zu halten",
                (_, false) => "to stay within comfort limits",
            };
            if de {
                format!(
                    "Heizen {}–{} {why}: {} kWh, danach {} °C",
                    time(p(r, "from")),
                    time(p(r, "to")),
                    p(r, "kwh"),
                    p(r, "temp")
                )
            } else {
                format!(
                    "Heating {}–{} {why}: {} kWh, then {} °C",
                    time(p(r, "from")),
                    time(p(r, "to")),
                    p(r, "kwh"),
                    p(r, "temp")
                )
            }
        }
        "appliance_start" => {
            if de {
                format!(
                    "Gerät startet {} ({} kWh, Ø {} ct/kWh), fertig vor {}",
                    time(p(r, "at")),
                    p(r, "kwh"),
                    p(r, "avg_ct"),
                    time(p(r, "latest_end"))
                )
            } else {
                format!(
                    "Appliance starts {} ({} kWh, avg {} ct/kWh), done before {}",
                    time(p(r, "at")),
                    p(r, "kwh"),
                    p(r, "avg_ct"),
                    time(p(r, "latest_end"))
                )
            }
        }
        "pv_curtailed" => {
            if de {
                format!(
                    "PV wird {}–{} begrenzt: Einspeisung brächte {} ct/kWh",
                    time(p(r, "from")),
                    time(p(r, "to")),
                    p(r, "export_ct")
                )
            } else {
                format!(
                    "PV curtailed {}–{}: export would earn {} ct/kWh",
                    time(p(r, "from")),
                    time(p(r, "to")),
                    p(r, "export_ct")
                )
            }
        }
        "import_limit_binding" => {
            if de {
                format!(
                    "Bezugsgrenze {} W bestimmt {}–{}",
                    p(r, "limit_w"),
                    time(p(r, "from")),
                    time(p(r, "to"))
                )
            } else {
                format!(
                    "Import limit {} W binds {}–{}",
                    p(r, "limit_w"),
                    time(p(r, "from")),
                    time(p(r, "to"))
                )
            }
        }
        "goal_unreachable" => {
            if de {
                format!(
                    "{}: Ziel bis zur Frist nicht erreichbar, es fehlen {} kWh",
                    p(r, "asset"),
                    p(r, "missing_kwh")
                )
            } else {
                format!(
                    "{}: goal cannot be met by the deadline, {} kWh missing",
                    p(r, "asset"),
                    p(r, "missing_kwh")
                )
            }
        }
        "off_grid" | "grid_lost" => {
            if de {
                "Netzausfall: Haus läuft auf Speicher und PV, Plan ausgesetzt".into()
            } else {
                "Grid outage: the house runs on battery and PV, plan suspended".into()
            }
        }
        "grid_restored" => {
            if de {
                "Netz wieder da: Plan wird neu berechnet".into()
            } else {
                "Grid restored: re-planning".into()
            }
        }
        "finding" => format!(
            "{}: {} — {}",
            p(r, "asset"),
            finding(l, p(r, "code"))
                .0
                .replace("Hinweis", p(r, "code"))
                .replace("Notice", p(r, "code")),
            p(r, "evidence")
        ),
        _ => r.to_string(),
    }
}

/// Title and suggested action of a diagnostic finding.
pub fn finding(lang: Lang, code: &str) -> (&'static str, &'static str) {
    let (de, en) = match code {
        "short_cycling" => (
            (
                "Taktet häufig",
                "Heizkurve, Hysterese und Mindestlaufzeit prüfen; ein Puffer oder eine niedrigere Vorlauftemperatur hilft oft.",
            ),
            (
                "Short cycling",
                "Check the heating curve, the hysteresis and the minimum run time; a buffer or a lower flow temperature often helps.",
            ),
        ),
        "pv_underperformance" => (
            (
                "PV liefert weniger als erwartet",
                "Ausrichtung und Leistung in der Konfiguration, Verschattung, Verschmutzung und Fehler des Wechselrichters prüfen.",
            ),
            (
                "PV below expectation",
                "Check orientation and peak power in the configuration, shading, soiling and the inverter's errors.",
            ),
        ),
        "writes_not_followed" => (
            (
                "Befehle werden nicht befolgt",
                "Fernsteuerung am Gerät, Firmware und Verbindung prüfen.",
            ),
            (
                "Commands not followed",
                "Check the device's remote-control setting, its firmware and the connection.",
            ),
        ),
        "pv_sign" => (
            (
                "PV-Vorzeichen vertauscht",
                "Im Geräteprofil `negate = true` für die PV-Leistung setzen oder die Zählrichtung prüfen.",
            ),
            (
                "PV sign reversed",
                "Set `negate = true` for the PV power in the device profile, or check the meter direction.",
            ),
        ),
        "battery_capacity_low" => (
            (
                "Speicher hat weniger Kapazität",
                "Gesundheitszustand und SoC-Grenzen prüfen; ein Kapazitätstest des Installateurs schafft Klarheit.",
            ),
            (
                "Battery capacity low",
                "Check the battery's state of health and its SoC limits; a capacity test by the installer settles it.",
            ),
        ),
        "battery_efficiency_low" => (
            (
                "Speicher-Wirkungsgrad niedrig",
                "Hoher Standby-Verbrauch oder viele kleine Zyklen; Standby-Einstellungen des Wechselrichters prüfen.",
            ),
            (
                "Battery efficiency low",
                "High standby consumption or frequent small cycles; check the inverter's standby settings.",
            ),
        ),
        _ => (("Hinweis", ""), ("Notice", "")),
    };
    match lang {
        Lang::De => de,
        Lang::En => en,
    }
}

/// Label of a comparison row.
pub fn comparison(lang: Lang, label: &str) -> String {
    if lang == Lang::En {
        return label.to_owned();
    }
    match label {
        "actual" => "Tatsächlich".into(),
        "without battery" => "Ohne Speicher".into(),
        "without PV and battery" => "Ohne PV und Speicher".into(),
        l => l.replace("tariff: ", "Tarif: ").replace("battery ", "Speicher "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages() {
        assert_eq!(Lang::from_header(Some("de-DE,de;q=0.9")), Lang::De);
        assert_eq!(Lang::from_header(None), Lang::En);
        assert_eq!(t(Lang::De, "battery"), "Batterie");
        let r = Reason::new("pv_curtailed")
            .with("from", "a")
            .with("to", "b")
            .with("export_ct", "-1.0");
        assert!(reason(Lang::En, &r, &|s| s.to_string()).contains("-1.0"));
    }
}
