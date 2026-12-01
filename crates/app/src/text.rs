//! Texts of the app; the words themselves live in `locales/`.

use openhems_model::Reason;
use openhems_ui::i18n::{self, Lang};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Locale(pub Lang);

impl Locale {
    pub fn t(self, key: &str) -> &'static str {
        i18n::tr(self.0, &format!("app.{key}"))
    }

    pub fn lang(self) -> Lang {
        self.0
    }

    pub fn reason(self, r: &Reason, time: &dyn Fn(&str) -> String) -> String {
        i18n::reason(self.0, r, time)
    }

    pub fn finding(self, code: &str) -> (&'static str, &'static str) {
        i18n::finding(self.0, code)
    }
}

/// Words for machine codes in the activity feed: decision reasons, event types, control
/// points and values. Unknown codes are shown readably as they are.
pub fn code(l: Locale, c: &str) -> String {
    match i18n::tr(l.0, &format!("code.{c}")) {
        "" => c.replace('_', " "),
        s => s.to_owned(),
    }
}
