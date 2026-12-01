//! Texts in every supported language. The texts live in `locales/<code>.toml`, one file
//! per language with sections (`[ui]`, `[app]`, `[code]`, `[reason]`, `[finding]`,
//! `[comparison]`); a missing text falls back to English.

use std::collections::HashMap;
use std::sync::LazyLock;

use openhems_model::Reason;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lang {
    En,
    De,
    Nl,
    Fr,
    It,
    Es,
    Pt,
    Pl,
    Cs,
    Sv,
    Nb,
    Da,
    Fi,
}

impl Lang {
    pub const ALL: [Lang; 13] = [
        Lang::En,
        Lang::De,
        Lang::Nl,
        Lang::Fr,
        Lang::It,
        Lang::Es,
        Lang::Pt,
        Lang::Pl,
        Lang::Cs,
        Lang::Sv,
        Lang::Nb,
        Lang::Da,
        Lang::Fi,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::De => "de",
            Lang::Nl => "nl",
            Lang::Fr => "fr",
            Lang::It => "it",
            Lang::Es => "es",
            Lang::Pt => "pt",
            Lang::Pl => "pl",
            Lang::Cs => "cs",
            Lang::Sv => "sv",
            Lang::Nb => "nb",
            Lang::Da => "da",
            Lang::Fi => "fi",
        }
    }

    /// Name of the language in itself, for the language menu.
    pub fn name(self) -> &'static str {
        match self {
            Lang::En => "English",
            Lang::De => "Deutsch",
            Lang::Nl => "Nederlands",
            Lang::Fr => "Français",
            Lang::It => "Italiano",
            Lang::Es => "Español",
            Lang::Pt => "Português",
            Lang::Pl => "Polski",
            Lang::Cs => "Čeština",
            Lang::Sv => "Svenska",
            Lang::Nb => "Norsk",
            Lang::Da => "Dansk",
            Lang::Fi => "Suomi",
        }
    }

    pub fn from_code(c: &str) -> Option<Lang> {
        let c = c.trim().to_ascii_lowercase();
        let base = c.split(['-', '_']).next().unwrap_or("");
        // Norwegian Bokmål is also sent as `no`.
        let base = if base == "no" || base == "nn" { "nb" } else { base };
        Lang::ALL.into_iter().find(|l| l.code() == base)
    }

    /// The first supported language of an `Accept-Language` header; English otherwise.
    pub fn from_header(accept: Option<&str>) -> Self {
        accept
            .into_iter()
            .flat_map(|a| a.split(','))
            .filter_map(|part| Lang::from_code(part.split(';').next().unwrap_or("")))
            .next()
            .unwrap_or(Lang::En)
    }

    /// The language of a request: the `lang` cookie set by the language menu, then the
    /// browser's `Accept-Language`.
    pub fn from_request(cookie: Option<&str>, accept: Option<&str>) -> Self {
        cookie
            .into_iter()
            .flat_map(|c| c.split(';'))
            .filter_map(|kv| kv.trim().strip_prefix("lang="))
            .find_map(Lang::from_code)
            .unwrap_or_else(|| Lang::from_header(accept))
    }

    /// Decimal comma instead of point.
    pub fn decimal_comma(self) -> bool {
        self != Lang::En
    }
}

fn source(l: Lang) -> &'static str {
    match l {
        Lang::En => include_str!("../../../locales/en.toml"),
        Lang::De => include_str!("../../../locales/de.toml"),
        Lang::Nl => include_str!("../../../locales/nl.toml"),
        Lang::Fr => include_str!("../../../locales/fr.toml"),
        Lang::It => include_str!("../../../locales/it.toml"),
        Lang::Es => include_str!("../../../locales/es.toml"),
        Lang::Pt => include_str!("../../../locales/pt.toml"),
        Lang::Pl => include_str!("../../../locales/pl.toml"),
        Lang::Cs => include_str!("../../../locales/cs.toml"),
        Lang::Sv => include_str!("../../../locales/sv.toml"),
        Lang::Nb => include_str!("../../../locales/nb.toml"),
        Lang::Da => include_str!("../../../locales/da.toml"),
        Lang::Fi => include_str!("../../../locales/fi.toml"),
    }
}

type Table = HashMap<String, &'static str>;

static TEXTS: LazyLock<HashMap<Lang, Table>> = LazyLock::new(|| {
    Lang::ALL
        .into_iter()
        .map(|l| {
            let mut t = Table::new();
            if let Ok(toml::Value::Table(root)) = source(l).parse::<toml::Value>() {
                for (section, v) in root {
                    let toml::Value::Table(entries) = v else { continue };
                    for (k, v) in entries {
                        if let toml::Value::String(s) = v {
                            t.insert(format!("{section}.{k}"), Box::leak(s.into_boxed_str()));
                        }
                    }
                }
            }
            (l, t)
        })
        .collect()
});

/// A text by `section.key`, in the language or else in English; `""` when unknown.
pub fn tr(l: Lang, key: &str) -> &'static str {
    TEXTS
        .get(&l)
        .and_then(|t| t.get(key))
        .or_else(|| TEXTS.get(&Lang::En).and_then(|t| t.get(key)))
        .copied()
        .unwrap_or("")
}

/// Texts of the classic interface.
pub fn t(l: Lang, key: &str) -> &'static str {
    match tr(l, &format!("ui.{key}")) {
        "" => "?",
        s => s,
    }
}

fn p<'a>(r: &'a Reason, k: &str) -> &'a str {
    r.param(k).unwrap_or("")
}

/// Fills `{name}` placeholders; values of time parameters go through `time`.
pub fn fill(template: &str, value: &dyn Fn(&str) -> String) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find('}') {
            Some(j) if after[..j].chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => {
                out.push_str(&value(&after[..j]));
                rest = &after[j + 1..];
            }
            _ => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

const TIME_PARAMS: [&str; 5] = ["from", "to", "at", "latest_end", "until"];

/// Human text for a reason code.
pub fn reason(l: Lang, r: &Reason, time: &dyn Fn(&str) -> String) -> String {
    let template = tr(l, &format!("reason.{}", r.code));
    if template.is_empty() {
        return r.to_string();
    }
    fill(template, &|k| match k {
        "title" => {
            let (title, _) = finding(l, p(r, "code"));
            if title.is_empty() {
                p(r, "code").to_owned()
            } else {
                title.to_owned()
            }
        }
        k if TIME_PARAMS.contains(&k) => time(p(r, k)),
        k => p(r, k).to_owned(),
    })
}

/// Title and suggested action of a diagnostic finding.
pub fn finding(l: Lang, code: &str) -> (&'static str, &'static str) {
    let title = tr(l, &format!("finding.{code}.title"));
    if title.is_empty() {
        return (tr(l, "ui.notice"), "");
    }
    (title, tr(l, &format!("finding.{code}.body")))
}

/// Label of a comparison row.
pub fn comparison(l: Lang, label: &str) -> String {
    match tr(l, &format!("comparison.{label}")) {
        "" => label
            .replace("tariff: ", tr(l, "comparison.tariff: "))
            .replace("battery ", tr(l, "comparison.battery ")),
        s => s.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages() {
        assert_eq!(Lang::from_header(Some("de-DE,de;q=0.9")), Lang::De);
        assert_eq!(Lang::from_header(Some("xx, nl-BE;q=0.8, en")), Lang::Nl);
        assert_eq!(Lang::from_header(Some("no")), Lang::Nb);
        assert_eq!(Lang::from_header(None), Lang::En);
        assert_eq!(Lang::from_request(Some("sid=1; lang=fi"), Some("de")), Lang::Fi);
        assert_eq!(Lang::from_request(Some("sid=1"), Some("de")), Lang::De);
        assert_eq!(Lang::from_request(Some("lang=xx"), Some("pl")), Lang::Pl);
        assert_eq!(t(Lang::De, "battery"), "Batterie");
        let r = Reason::new("pv_curtailed")
            .with("from", "a")
            .with("to", "b")
            .with("export_ct", "-1.0");
        let s = reason(Lang::En, &r, &|s| format!("<{s}>"));
        assert!(s.contains("-1.0") && s.contains("<a>"), "{s}");
    }

    #[test]
    fn every_language_parses_and_covers_english() {
        let en = &TEXTS[&Lang::En];
        assert!(en.len() > 400);
        for l in Lang::ALL {
            let t = &TEXTS[&l];
            let mut missing: Vec<&String> = en.keys().filter(|k| !t.contains_key(*k)).collect();
            missing.sort();
            assert!(missing.is_empty(), "{} lacks {missing:?}", l.code());
            for (k, v) in t {
                assert!(en.contains_key(k), "{}: `{k}` is not an English key", l.code());
                // Placeholders must match the English text (date formats may order and
                // choose their parts freely).
                if k.starts_with("app.fmt_") {
                    continue;
                }
                let ph = |s: &str| {
                    let mut v: Vec<String> = s
                        .split('{')
                        .skip(1)
                        .filter_map(|x| x.split('}').next().map(str::to_owned))
                        .collect();
                    v.sort();
                    v
                };
                assert_eq!(ph(v), ph(en[k]), "{}: placeholders of `{k}`", l.code());
            }
        }
    }

    #[test]
    fn fill_keeps_unknown_braces() {
        assert_eq!(
            fill("a {x} {not valid} }", &|k| k.to_uppercase()),
            "a X {not valid} }"
        );
    }
}
