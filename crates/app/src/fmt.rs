//! Numbers, units and times as people read them.

use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::text::Locale;

fn sep(l: Locale, s: String) -> String {
    if l.de() { s.replace('.', ",") } else { s }
}

/// Power: "820 W", "3,4 kW".
pub fn power(l: Locale, w: f64) -> (String, &'static str) {
    let a = w.abs();
    if a < 1000.0 {
        (format!("{:.0}", w), "W")
    } else if a < 100_000.0 {
        (sep(l, format!("{:.1}", w / 1000.0)), "kW")
    } else {
        (format!("{:.0}", w / 1000.0), "kW")
    }
}

pub fn power_str(l: Locale, w: f64) -> String {
    let (v, u) = power(l, w);
    format!("{v} {u}")
}

/// Energy in kWh with sensible precision.
pub fn kwh(l: Locale, v: f64) -> String {
    let a = v.abs();
    let s = if a < 10.0 {
        format!("{v:.1}")
    } else if a < 1000.0 {
        format!("{v:.0}")
    } else {
        format!("{:.1}k", v / 1000.0)
    };
    sep(l, s)
}

pub fn pct(v: f64) -> String {
    format!("{:.0}", (v * 100.0).clamp(0.0, 100.0))
}

/// Money: "1,23 €" / "€1.23".
pub fn money(l: Locale, v: f64, currency: &str) -> String {
    let sym = match currency {
        "EUR" | "" => "€",
        "CHF" => "CHF",
        "GBP" => "£",
        "USD" => "$",
        "SEK" | "NOK" | "DKK" => "kr",
        "AUD" => "A$",
        c => c,
    };
    if l.de() {
        format!("{} {sym}", sep(l, format!("{v:.2}")))
    } else {
        format!("{sym}{v:.2}")
    }
}

/// Price per kWh in cents: "28,4 ct".
pub fn ct(l: Locale, per_kwh: f64) -> String {
    sep(l, format!("{:.1} ct", per_kwh * 100.0))
}

pub fn tz(name: &str) -> TimeZone {
    TimeZone::get(name).unwrap_or(TimeZone::UTC)
}

pub fn hm(t: Timestamp, z: &TimeZone) -> String {
    t.to_zoned_datetime(z.clone()).strftime("%H:%M").to_string()
}

pub fn day_label(l: Locale, t: Timestamp, z: &TimeZone, now: Timestamp) -> String {
    let d = t.to_zoned_datetime(z.clone()).date();
    let today = now.to_zoned_datetime(z.clone()).date();
    if d == today {
        return l.t("today").into();
    }
    if today.yesterday().ok() == Some(d) {
        return l.t("yesterday").into();
    }
    let wd = d.weekday().to_monday_one_offset() as usize - 1;
    let names_de = [
        "Montag",
        "Dienstag",
        "Mittwoch",
        "Donnerstag",
        "Freitag",
        "Samstag",
        "Sonntag",
    ];
    let names_en = [
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
    ];
    if l.de() {
        format!("{}, {}.{}.", names_de[wd], d.day(), d.month())
    } else {
        format!(
            "{}, {} {}",
            names_en[wd],
            month_short(l, d.month() as u8),
            d.day()
        )
    }
}

pub fn month_short(l: Locale, m: u8) -> &'static str {
    let de = [
        "Jan", "Feb", "Mär", "Apr", "Mai", "Jun", "Jul", "Aug", "Sep", "Okt", "Nov", "Dez",
    ];
    let en = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let i = usize::from(m.clamp(1, 12) - 1);
    if l.de() { de[i] } else { en[i] }
}

pub fn month_long(l: Locale, m: u8) -> &'static str {
    let de = [
        "Januar",
        "Februar",
        "März",
        "April",
        "Mai",
        "Juni",
        "Juli",
        "August",
        "September",
        "Oktober",
        "November",
        "Dezember",
    ];
    let en = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let i = usize::from(m.clamp(1, 12) - 1);
    if l.de() { de[i] } else { en[i] }
}

/// "vor 3 Min." / "3 min ago".
pub fn ago(l: Locale, t: Timestamp, now: Timestamp) -> String {
    let s = (now.as_second() - t.as_second()).max(0);
    let (n, de, en) = if s < 60 {
        return l.t("just_now").into();
    } else if s < 3600 {
        (s / 60, "Min.", "min")
    } else if s < 86_400 {
        (s / 3600, "Std.", "h")
    } else {
        (s / 86_400, "Tg.", "d")
    };
    if l.de() {
        format!("vor {n} {de}")
    } else {
        format!("{n} {en} ago")
    }
}
