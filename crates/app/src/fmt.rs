//! Numbers, units and times as people read them.

use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::text::Locale;

fn sep(l: Locale, s: String) -> String {
    if l.lang().decimal_comma() {
        s.replace('.', ",")
    } else {
        s
    }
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
    if l.lang().decimal_comma() {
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
    openhems_ui::i18n::fill(l.t("fmt_day"), &|k| match k {
        "weekday" => l.t(WEEKDAYS[wd]).to_owned(),
        "day" => d.day().to_string(),
        "month" => d.month().to_string(),
        "month_short" => month_short(l, d.month() as u8).to_owned(),
        _ => String::new(),
    })
}

/// The date with its weekday, always written out ("Wednesday, 2 Dec").
pub fn date(l: Locale, t: Timestamp, z: &TimeZone) -> String {
    let d = t.to_zoned_datetime(z.clone()).date();
    let wd = d.weekday().to_monday_one_offset() as usize - 1;
    openhems_ui::i18n::fill(l.t("fmt_day"), &|k| match k {
        "weekday" => l.t(WEEKDAYS[wd]).to_owned(),
        "day" => d.day().to_string(),
        "month" => d.month().to_string(),
        "month_short" => month_short(l, d.month() as u8).to_owned(),
        _ => String::new(),
    })
}

const WEEKDAYS: [&str; 7] = ["wd_1", "wd_2", "wd_3", "wd_4", "wd_5", "wd_6", "wd_7"];
const WEEKDAYS_SHORT: [&str; 7] = ["wds_1", "wds_2", "wds_3", "wds_4", "wds_5", "wds_6", "wds_7"];

/// Short weekday name, Monday = 0.
pub fn weekday_short(l: Locale, i: usize) -> &'static str {
    l.t(WEEKDAYS_SHORT[i.min(6)])
}

pub fn month_short(l: Locale, m: u8) -> &'static str {
    const K: [&str; 12] = [
        "ms_1", "ms_2", "ms_3", "ms_4", "ms_5", "ms_6", "ms_7", "ms_8", "ms_9", "ms_10", "ms_11", "ms_12",
    ];
    l.t(K[usize::from(m.clamp(1, 12) - 1)])
}

pub fn month_long(l: Locale, m: u8) -> &'static str {
    const K: [&str; 12] = [
        "m_1", "m_2", "m_3", "m_4", "m_5", "m_6", "m_7", "m_8", "m_9", "m_10", "m_11", "m_12",
    ];
    l.t(K[usize::from(m.clamp(1, 12) - 1)])
}

/// "vor 3 Min." / "3 min ago".
pub fn ago(l: Locale, t: Timestamp, now: Timestamp) -> String {
    let s = (now.as_second() - t.as_second()).max(0);
    let (n, key) = if s < 60 {
        return l.t("just_now").into();
    } else if s < 3600 {
        (s / 60, "ago_min")
    } else if s < 86_400 {
        (s / 3600, "ago_h")
    } else {
        (s / 86_400, "ago_d")
    };
    openhems_ui::i18n::fill(l.t(key), &|_| n.to_string())
}
