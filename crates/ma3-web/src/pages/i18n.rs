//! Message catalogs for the server-rendered pages.

use std::collections::BTreeMap;

use axum::http::HeaderMap;
use serde::Deserialize;

const ZH_CN: &str = include_str!("../../i18n/zh-CN.json");
const EN_US: &str = include_str!("../../i18n/en-US.json");

/// Supported interface locales.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locale {
    ZhCn,
    EnUs,
}

impl Locale {
    /// The locale tag used in `<html lang>` and `?lang=`.
    pub fn code(self) -> &'static str {
        match self {
            Locale::ZhCn => "zh-CN",
            Locale::EnUs => "en-US",
        }
    }

    /// Parse a locale tag, accepting short forms such as `en` / `zh`.
    pub fn parse(raw: &str) -> Option<Self> {
        let tag = raw.trim().to_ascii_lowercase();
        if tag.starts_with("zh") {
            Some(Locale::ZhCn)
        } else if tag.starts_with("en") {
            Some(Locale::EnUs)
        } else {
            None
        }
    }

    /// Best match from an `Accept-Language` header (defaults to `en-US` when absent or unmatched).
    pub fn from_accept_language(headers: &HeaderMap) -> Self {
        let Some(value) = headers
            .get(axum::http::header::ACCEPT_LANGUAGE)
            .and_then(|value| value.to_str().ok())
        else {
            return Locale::EnUs;
        };
        for part in value.split(',') {
            let tag = part.split(';').next().unwrap_or_default().trim();
            if let Some(locale) = Locale::parse(tag) {
                return locale;
            }
        }
        Locale::EnUs
    }

    /// The locale reached by the header language switch.
    pub fn other(self) -> Self {
        match self {
            Locale::ZhCn => Locale::EnUs,
            Locale::EnUs => Locale::ZhCn,
        }
    }
}

type Catalog = BTreeMap<String, String>;

/// A loaded message catalog.
#[derive(Debug, Clone)]
pub struct I18n {
    locale: Locale,
    messages: Catalog,
}

impl I18n {
    /// Load the catalog for `locale` from the embedded JSON files.
    pub fn load(locale: Locale) -> Self {
        let raw = match locale {
            Locale::ZhCn => ZH_CN,
            Locale::EnUs => EN_US,
        };
        let messages = serde_json::from_str::<Catalog>(raw).unwrap_or_default();
        Self { locale, messages }
    }

    /// The active locale.
    pub fn locale(&self) -> Locale {
        self.locale
    }

    /// Look up a message, falling back to the key so missing strings are visible.
    pub fn t(&self, key: &str) -> String {
        self.messages
            .get(key)
            .cloned()
            .unwrap_or_else(|| key.to_owned())
    }

    /// Look up a message and replace `{name}` placeholders.
    pub fn format(&self, key: &str, values: &[(&str, &str)]) -> String {
        let mut out = self.t(key);
        for (name, value) in values {
            out = out.replace(&format!("{{{name}}}"), value);
        }
        out
    }

    /// Message for an application error code.
    pub fn error(&self, code: &str) -> String {
        let key = format!("error.{code}");
        if self.messages.contains_key(&key) {
            self.t(&key)
        } else {
            self.t("error.generic")
        }
    }

    /// Number of loaded messages (used by the parity test).
    pub fn len(&self) -> usize {
        self.messages.len()
    }

    /// Whether the catalog is empty (a parse failure).
    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    /// All keys in the catalog (used by the parity test).
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.messages.keys().map(String::as_str)
    }
}

/// Parse one embedded catalog (tests).
#[derive(Debug, Deserialize)]
#[serde(transparent)]
pub struct RawCatalog(pub Catalog);

/// The raw JSON for `locale` (tests).
pub fn raw_catalog(locale: Locale) -> &'static str {
    match locale {
        Locale::ZhCn => ZH_CN,
        Locale::EnUs => EN_US,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogs_have_the_same_keys() {
        let zh = I18n::load(Locale::ZhCn);
        let en = I18n::load(Locale::EnUs);
        let zh_keys: Vec<&str> = zh.keys().collect();
        let en_keys: Vec<&str> = en.keys().collect();
        assert_eq!(zh_keys, en_keys, "i18n catalogs must have identical keys");
        assert!(!zh.is_empty());
    }

    #[test]
    fn parses_accept_language() {
        let mut headers = HeaderMap::new();
        assert_eq!(Locale::from_accept_language(&headers), Locale::EnUs);
        headers.insert("accept-language", "fr-FR, en-US;q=0.9".parse().unwrap());
        assert_eq!(Locale::from_accept_language(&headers), Locale::EnUs);
        headers.insert(
            "accept-language",
            "zh-CN,zh;q=0.9,en;q=0.8".parse().unwrap(),
        );
        assert_eq!(Locale::from_accept_language(&headers), Locale::ZhCn);
    }
}
