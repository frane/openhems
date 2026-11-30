//! Texts of the app in German and English.

use openhems_model::Reason;
use openhems_ui::i18n::{self, Lang};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Locale(pub Lang);

impl Locale {
    pub fn de(self) -> bool {
        self.0 == Lang::De
    }

    pub fn t(self, key: &str) -> &'static str {
        let (de, en) = pair(key);
        if self.de() { de } else { en }
    }

    pub fn reason(self, r: &Reason, time: &dyn Fn(&str) -> String) -> String {
        i18n::reason(self.0, r, time)
    }

    pub fn finding(self, code: &str) -> (&'static str, &'static str) {
        i18n::finding(self.0, code)
    }
}

fn pair(key: &str) -> (&'static str, &'static str) {
    match key {
        // Navigation
        "nav_home" => ("Jetzt", "Now"),
        "nav_devices" => ("Geräte", "Devices"),
        "nav_stats" => ("Statistik", "Statistics"),
        "nav_plan" => ("Plan", "Plan"),
        "nav_activity" => ("Aktivität", "Activity"),
        "nav_settings" => ("Einstellungen", "Settings"),
        "expert_mode" => ("Expertenmodus", "Expert mode"),
        "classic_view" => ("Klassische Ansicht", "Classic view"),
        // Home
        "good_morning" => ("Guten Morgen", "Good morning"),
        "good_day" => ("Hallo", "Hello"),
        "good_evening" => ("Guten Abend", "Good evening"),
        "solar" => ("Sonne", "Solar"),
        "house" => ("Haus", "Home"),
        "battery" => ("Speicher", "Battery"),
        "grid" => ("Netz", "Grid"),
        "car" => ("Auto", "Car"),
        "heat" => ("Wärme", "Heat"),
        "devices_short" => ("Geräte", "Devices"),
        "today" => ("Heute", "Today"),
        "yesterday" => ("Gestern", "Yesterday"),
        "just_now" => ("gerade eben", "just now"),
        "self_sufficiency" => ("Autarkie", "Self-sufficiency"),
        "self_consumption" => ("Eigenverbrauch", "Self-consumption"),
        "produced" => ("Erzeugt", "Produced"),
        "consumed" => ("Verbraucht", "Consumed"),
        "from_grid" => ("Aus dem Netz", "From the grid"),
        "to_grid" => ("Eingespeist", "Fed in"),
        "charged" => ("Geladen", "Charged"),
        "discharged" => ("Entladen", "Discharged"),
        "saved" => ("Gespart", "Saved"),
        "saved_today" => ("heute gespart", "saved today"),
        "saved_30d" => ("in 30 Tagen gespart", "saved in 30 days"),
        "cost_today" => ("Kosten heute", "Cost today"),
        "month_forecast" => ("Monat voraussichtlich", "Month forecast"),
        "price" => ("Strompreis", "Electricity price"),
        "price_now" => ("jetzt", "now"),
        "cheapest" => ("am günstigsten", "cheapest"),
        "avg_24h" => ("Ø 24 h", "avg 24 h"),
        "next_up" => ("Als Nächstes", "Coming up"),
        "nothing_planned" => (
            "Nichts Besonderes geplant – OpenHEMS folgt der Sonne.",
            "Nothing special planned – OpenHEMS follows the sun.",
        ),
        "needs_look" => ("Bitte ansehen", "Needs a look"),
        "all_good" => ("Alles läuft.", "All good."),
        "grid_limit_active" => (
            "Netzbetreiber begrenzt gerade auf",
            "Grid operator limit in force:",
        ),
        "off_grid" => (
            "Inselbetrieb – das Haus läuft ohne Netz.",
            "Off grid – the house runs on its own.",
        ),
        "device_offline" => ("Gerät nicht erreichbar", "Device not reachable"),
        "goal_unreachable" => ("Ziel nicht erreichbar", "Goal out of reach"),
        "connected" => ("verbunden", "connected"),
        "not_connected" => ("nicht verbunden", "not connected"),
        "charging" => ("lädt", "charging"),
        "running" => ("läuft", "running"),
        "idle" => ("bereit", "idle"),
        "feeding_in" => ("speist ein", "feeding in"),
        "drawing" => ("bezieht", "drawing"),
        "discharging" => ("entlädt", "discharging"),
        // Headlines
        "hl_sun_covers" => ("Die Sonne deckt gerade", "The sun covers"),
        "hl_of_use" => ("deines Verbrauchs.", "of what you use."),
        "hl_sun_exports" => (
            "Mehr Sonne als Bedarf – der Überschuss geht",
            "More sun than you need – the surplus goes",
        ),
        "hl_into_battery" => ("in den Speicher.", "into the battery."),
        "hl_to_grid" => ("ins Netz.", "to the grid."),
        "hl_battery_night" => (
            "Dein Speicher versorgt gerade das Haus.",
            "Your battery is powering the house.",
        ),
        "hl_cheap_grid" => ("Strom ist gerade günstig", "Power is cheap right now"),
        "hl_grid" => (
            "Das Haus bezieht gerade Strom aus dem Netz.",
            "The house is drawing power from the grid.",
        ),
        "hl_quiet" => ("Ruhig im Haus.", "All quiet at home."),
        // Modes
        "mode" => ("Modus", "Mode"),
        "m_auto" => ("Automatisch", "Automatic"),
        "m_plan" => ("Smart", "Smart"),
        "m_solar" => ("Nur Sonne", "Solar only"),
        "m_minsolar" => ("Min + Sonne", "Min + solar"),
        "m_now" => ("Schnell", "Fast"),
        "m_off" => ("Aus", "Off"),
        "m_boost" => ("Boost", "Boost"),
        "m_hold" => ("Halten", "Hold"),
        "m_self" => ("Eigenverbrauch", "Self-consumption"),
        "m_device" => ("Gerät selbst", "Device"),
        "m_hotwater" => ("Warmwasser jetzt", "Hot water now"),
        "m_surplus" => ("Nur Überschuss", "Surplus only"),
        "m_on" => ("An", "On"),
        "m_manual" => ("Manuell", "Manual"),
        "mode_set" => ("Modus gesetzt", "Mode set"),
        "soc" => ("Ladestand", "State of charge"),
        "temperature" => ("Temperatur", "Temperature"),
        "online" => ("online", "online"),
        "offline" => ("offline", "offline"),
        "channels" => ("Messwerte", "Readings"),
        "device" => ("Gerät", "Device"),
        "driver" => ("Treiber", "Driver"),
        "last_error" => ("Letzter Fehler", "Last error"),
        "no_devices" => (
            "Noch keine Geräte. Unter Einstellungen findest du sie automatisch.",
            "No devices yet. Find them automatically under Settings.",
        ),
        // Stats
        "day" => ("Tag", "Day"),
        "week" => ("Woche", "Week"),
        "month" => ("Monat", "Month"),
        "year" => ("Jahr", "Year"),
        "energy_mix" => ("Woher dein Strom kam", "Where your power came from"),
        "direct_solar" => ("Sonne direkt", "Solar direct"),
        "from_battery" => ("Aus dem Speicher", "From the battery"),
        "production" => ("Erzeugung", "Production"),
        "vs_previous" => ("ggü. Vorperiode", "vs. previous"),
        "money" => ("Geld", "Money"),
        "cost" => ("Kosten", "Cost"),
        "export_revenue" => ("Einspeisung", "Feed-in revenue"),
        "no_data" => (
            "Für diesen Zeitraum gibt es noch keine Daten.",
            "No data for this period yet.",
        ),
        // Plan
        "plan_title" => ("Die nächsten Stunden", "The hours ahead"),
        "plan_sub" => (
            "So setzt OpenHEMS Sonne, Speicher und günstige Stunden ein.",
            "How OpenHEMS uses sun, battery and cheap hours.",
        ),
        "why" => ("Warum", "Why"),
        "replan" => ("Neu planen", "Plan again"),
        "planned_cost" => ("Geplante Kosten", "Planned cost"),
        "pv_forecast" => ("Sonnenprognose", "Solar forecast"),
        "battery_plan" => ("Speicher", "Battery"),
        "no_plan" => (
            "Noch kein Plan – er entsteht, sobald Preise oder Prognosen da sind.",
            "No plan yet – it appears once prices or forecasts arrive.",
        ),
        "goals" => ("Ziele", "Goals"),
        // Activity
        "activity_sub" => (
            "Was OpenHEMS entschieden hat und was passiert ist.",
            "What OpenHEMS decided and what happened.",
        ),
        "all" => ("Alle", "All"),
        "decisions" => ("Entscheidungen", "Decisions"),
        "events" => ("Ereignisse", "Events"),
        "sessions" => ("Ladevorgänge", "Charging"),
        "logs" => ("Logs", "Logs"),
        "nothing_yet" => ("Noch nichts passiert.", "Nothing happened yet."),
        "session_started" => ("Ladevorgang begonnen", "Charging started"),
        "session_ended" => ("Ladevorgang beendet", "Charging finished"),
        "set_to" => ("gesetzt auf", "set to"),
        "level" => ("Level", "Level"),
        "search" => ("Suchen", "Search"),
        "source" => ("Quelle", "Source"),
        "last_hours" => ("Zeitraum", "Period"),
        // Settings
        "settings_sub" => (
            "Geräte, Daten und alles für Profis.",
            "Devices, data and everything for experts.",
        ),
        "find_devices" => ("Geräte finden", "Find devices"),
        "find_devices_sub" => (
            "OpenHEMS sucht in deinem Netzwerk nach Wechselrichtern, Speichern, Wallboxen, Wärmepumpen und Zählern.",
            "OpenHEMS looks for inverters, batteries, wallboxes, heat pumps and meters in your network.",
        ),
        "scan" => ("Suchen", "Search"),
        "scanning" => ("Suche läuft …", "Searching …"),
        "found_n" => ("gefunden", "found"),
        "nothing_found" => (
            "Nichts Neues gefunden. Geräte mit Modbus TCP müssen im Netzwerk erreichbar sein.",
            "Nothing new found. Modbus TCP devices must be reachable in the network.",
        ),
        "add" => ("Hinzufügen", "Add"),
        "added" => ("Hinzugefügt", "Added"),
        "use_as" => ("Übernehmen als", "Use as"),
        "your_devices" => ("Deine Geräte", "Your devices"),
        "unassigned" => ("Noch nicht zugeordnet", "Not assigned yet"),
        "data_logs" => ("Daten & Logs", "Data & logs"),
        "data_logs_sub" => (
            "Wie lange OpenHEMS was aufbewahrt. Tageswerte und das Netzbetreiber-Protokoll bleiben immer.",
            "How long OpenHEMS keeps what. Daily values and the grid operator log are always kept.",
        ),
        "days" => ("Tage", "days"),
        "forever" => ("0 = für immer", "0 = forever"),
        "r_samples" => ("Rohwerte", "Raw values"),
        "r_minute" => ("Minutenwerte", "Minute values"),
        "r_logs" => ("Logs", "Logs"),
        "r_events" => ("Ereignisse", "Events"),
        "r_decisions" => ("Entscheidungen", "Decisions"),
        "r_journal" => ("Eingangsjournal", "Input journal"),
        "r_plans" => ("Pläne", "Plans"),
        "log_level" => ("Log-Level gespeichert ab", "Store logs from level"),
        "db_size" => ("Datenbank", "Database"),
        "save" => ("Speichern", "Save"),
        "saved_ok" => ("Gespeichert", "Saved"),
        "configuration" => ("Konfiguration", "Configuration"),
        "configuration_sub" => (
            "Die ganze Konfiguration als TOML. Jede Änderung wird geprüft und versioniert.",
            "The whole configuration as TOML. Every change is checked and versioned.",
        ),
        "about" => ("Über", "About"),
        "api" => ("API", "API"),
        "api_sub" => (
            "REST und WebSocket, beschrieben als OpenAPI.",
            "REST and WebSocket, described as OpenAPI.",
        ),
        "simple_mode_sub" => (
            "Zeigt alle Modi, Rohwerte, Logs und die Konfiguration.",
            "Shows all modes, raw values, logs and the configuration.",
        ),
        "read_only" => ("Nur ansehen", "View only"),
        _ => ("", ""),
    }
}

/// Words for machine codes in the activity feed: decision reasons, event types, control
/// points and values. Unknown codes are shown readably as they are.
pub fn code(l: Locale, c: &str) -> String {
    let (de, en) = match c {
        // Decision reasons
        "solar" => ("Sonnenüberschuss", "solar surplus"),
        "plan" => ("nach Plan", "following the plan"),
        "plan_idle" => ("Plan: gerade nichts zu tun", "plan: nothing to do now"),
        "plan_hold" => (
            "Plan: Ladung für teurere Zeiten halten",
            "plan: keeping charge for pricier hours",
        ),
        "plan_grid_charge" => (
            "Plan: günstig aus dem Netz laden",
            "plan: charging cheaply from the grid",
        ),
        "plan_discharge_export" => ("Plan: teuer einspeisen", "plan: exporting at a high price"),
        "plan_self_consumption" => ("Plan: Eigenverbrauch", "plan: self-consumption"),
        "plan_heat" => ("Plan: Wärme in günstigen Stunden", "plan: heat in cheap hours"),
        "plan_room" => ("Plan: Raumtemperatur", "plan: room temperature"),
        "plan_start" => ("Plan: Start", "plan: start"),
        "no_plan" => (
            "noch kein Plan – Eigenverbrauch",
            "no plan yet – self-consumption",
        ),
        "surplus_load" | "surplus_heat" => ("Sonnenüberschuss nutzen", "using solar surplus"),
        "surplus_gone" => ("kein Überschuss mehr", "surplus gone"),
        "waiting_for_surplus" => ("wartet auf Überschuss", "waiting for surplus"),
        "hot_water_normal" => ("Warmwasser normal", "hot water normal"),
        "sg_ready" => ("SG-Ready-Zustand", "SG-Ready state"),
        "sg_ready_held" => ("SG-Ready gehalten (Mindestdauer)", "SG-Ready held (minimum time)"),
        "no_curtailment" => ("keine Abregelung nötig", "no curtailment needed"),
        "phase_switch" => ("Phasen umgeschaltet", "phases switched"),
        "welcome_charge" => ("Begrüßungsladung", "welcome charge"),
        "battery_support" => ("Speicher unterstützt das Auto", "battery supports the car"),
        "climate" => ("Vorklimatisierung", "preconditioning"),
        "export_priority" => ("Einspeisung hat Vorrang", "feed-in has priority"),
        "fast" | "mode_now" => ("Schnellladen", "fast charging"),
        "min_plus_solar" => ("Minimum + Sonne", "minimum + solar"),
        "goal_reached" | "target_reached" => ("Ziel erreicht", "target reached"),
        "limit_below_minimum" => ("Grenze unter Mindeststrom", "limit below minimum current"),
        "not_connected" => ("kein Auto angesteckt", "no car connected"),
        "mode_off" => ("Modus aus", "mode off"),
        "mode_hold" => ("Modus halten", "mode hold"),
        "mode_self_consumption" => ("Modus Eigenverbrauch", "mode self-consumption"),
        "mode_charge_to" => ("lädt bis Ziel", "charging to target"),
        "mode_discharge_to" => ("entlädt bis Ziel", "discharging to target"),
        "grid_limit_active" | "grid_operator_limit" => ("Netzbetreiber begrenzt", "grid operator limit"),
        "grid_limit_no_export" => (
            "Einspeisebegrenzung: Speicher nimmt auf",
            "feed-in limit: battery absorbs",
        ),
        "grid_limit_no_grid_charge" => (
            "Netzbegrenzung: nicht aus dem Netz laden",
            "grid limit: no grid charging",
        ),
        "circuit_limit" => ("Stromkreis-Grenze", "circuit limit"),
        "fuse" => ("Sicherung schützen", "protecting the fuse"),
        "peak_shaving" => ("Lastspitze kappen", "peak shaving"),
        "load_shed" => ("Last abwerfen", "load shedding"),
        "off_grid" => ("Inselbetrieb", "off grid"),
        "owner" => ("von dir gesetzt", "set by you"),
        "override_ended" => ("Übersteuerung beendet", "override ended"),
        "release" => ("freigegeben", "released"),
        "session_ended" => ("Ladevorgang beendet", "charging finished"),
        // Event types
        "started" => ("OpenHEMS gestartet", "OpenHEMS started"),
        "stopping" => ("OpenHEMS wird beendet", "OpenHEMS stopping"),
        "device_online" => ("Gerät verbunden", "Device connected"),
        "device_offline" => ("Gerät nicht erreichbar", "Device not reachable"),
        "device_fault" => ("Gerätestörung", "Device fault"),
        "command_applied" => ("Befehl ausgeführt", "Command applied"),
        "foreign_write" => ("Fremder Schreibzugriff erkannt", "Write by someone else detected"),
        "grid_limit_started" => ("Netzbetreiber-Begrenzung beginnt", "Grid operator limit starts"),
        "grid_limit_ended" => ("Netzbetreiber-Begrenzung endet", "Grid operator limit ends"),
        "control_state_changed" => ("Steuerzustand geändert", "Control state changed"),
        "plan_updated" => ("Plan aktualisiert", "Plan updated"),
        "plan_failed" => ("Planung fehlgeschlagen", "Planning failed"),
        "goal_at_risk" => ("Ziel in Gefahr", "Goal at risk"),
        "goal_missed" => ("Ziel verfehlt", "Goal missed"),
        "owner_override" => ("Übersteuert", "Overridden"),
        "config_reloaded" => ("Konfiguration übernommen", "Configuration applied"),
        "data_source_failed" => ("Datenquelle nicht erreichbar", "Data source unavailable"),
        "grid_lost" => ("Netz weg – Inselbetrieb", "Grid lost – off grid"),
        "grid_restored" => ("Netz wieder da", "Grid restored"),
        // Control points
        "current limit" | "current_limit" => ("Ladestrom", "charging current"),
        "phases" => ("Phasen", "phases"),
        "power limit:out" => ("Abgabegrenze", "output limit"),
        "power limit:in" => ("Bezugsgrenze", "input limit"),
        "power setpoint" => ("Leistung", "power"),
        "mode" => ("Betriebsart", "operating mode"),
        "switch" => ("Schalter", "switch"),
        "start" => ("Start", "start"),
        "sg ready" => ("SG-Ready", "SG-Ready"),
        "temperature setpoint:hot water" => ("Warmwasser-Soll", "hot water setpoint"),
        "temperature setpoint:room" => ("Raum-Soll", "room setpoint"),
        "target soc" => ("Ziel-Ladestand", "target SoC"),
        // Values
        "on" | "true" => ("an", "on"),
        "off" | "false" => ("aus", "off"),
        "self_consumption" => ("Eigenverbrauch", "self-consumption"),
        "hold" => ("halten", "hold"),
        _ => return c.replace('_', " "),
    };
    (if l.de() { de } else { en }).into()
}
