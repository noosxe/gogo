//! Source values, built field by field from typed data (design 26 §3): nothing from
//! gogo-core is serialised as it is.

use std::collections::BTreeMap;

use gogo::gog::catalog::Os;
use gogo_contract::{ContractVersion, FieldType, Value, shapes};

use super::text;

pub(crate) fn str(s: impl Into<String>) -> Value {
    Value::str(s)
}

/// Server text on one line.
pub(crate) fn line(s: &str) -> Value {
    Value::Str(text::line(s))
}

pub(crate) fn num(n: u64) -> Value {
    Value::Num(n as f64)
}

pub(crate) fn opt(v: Option<Value>) -> Value {
    v.unwrap_or(Value::Null)
}

pub(crate) fn list(items: impl IntoIterator<Item = Value>) -> Value {
    Value::List(items.into_iter().collect())
}

pub(crate) fn map<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Map(BTreeMap::from(fields.map(|(k, v)| (k.to_string(), v))))
}

pub(crate) fn os_word(os: Os) -> Value {
    str(match os {
        Os::Windows => "windows",
        Os::Mac => "mac",
        Os::Linux => "linux",
    })
}

/// The art of a product: handles into the app's cover store, never addresses (S3). Two
/// of the fields say nothing yet (design 26 §2): `colors` is empty, and `logo` is a
/// handle the store holds no picture for.
pub(crate) fn art(id: u64) -> Value {
    map([
        ("cover", str(format!("art:{id}:cover"))),
        ("background", str(format!("art:{id}:background"))),
        ("logo", str(format!("art:{id}:logo"))),
        ("colors", list([])),
    ])
}

/// The `account` source.
pub(crate) fn account(signed_in: bool, username: Option<&str>) -> Value {
    map([
        ("signed_in", Value::Bool(signed_in)),
        ("username", opt(username.map(line))),
        ("avatar", Value::Null),
    ])
}

/// The `app` source.
pub(crate) fn app() -> Value {
    map([
        ("version", str(env!("CARGO_PKG_VERSION"))),
        ("contract", str(ContractVersion::CURRENT.to_string())),
        (
            "os",
            os_word(if cfg!(target_os = "macos") {
                Os::Mac
            } else {
                Os::Linux
            }),
        ),
        ("reduced_motion", Value::Bool(false)),
        ("high_contrast", Value::Bool(false)),
        ("big_screen", Value::Bool(false)),
        // The window puts the size of its own page here (`Data::offer_area`).
        ("width", Value::Num(1280.0)),
        ("height", Value::Num(800.0)),
        ("locale", str(locale())),
    ])
}

/// The language the session asks for, as a BCP 47 tag: the first of `LC_ALL`,
/// `LC_MESSAGES` and `LANG` that is set, else `en-US`. Read once, as the app starts.
fn locale() -> String {
    let var = |name| std::env::var(name).ok();
    locale_of([var("LC_ALL"), var("LC_MESSAGES"), var("LANG")])
}

/// `de_DE.UTF-8@euro` is `de-DE`. The `C` and `POSIX` locales name no language, and
/// neither does a value that is not a language tag.
fn locale_of(vars: [Option<String>; 3]) -> String {
    const FALLBACK: &str = "en-US";
    let Some(raw) = vars.into_iter().flatten().find(|v| !v.is_empty()) else {
        return FALLBACK.to_owned();
    };
    let tag = raw
        .split(['.', '@'])
        .next()
        .unwrap_or_default()
        .replace('_', "-");
    let parts: Vec<&str> = tag.split('-').collect();
    let language = parts.first().copied().unwrap_or_default();
    let plain = parts
        .iter()
        .all(|p| (1..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()));
    let letters =
        (2..=3).contains(&language.len()) && language.bytes().all(|b| b.is_ascii_alphabetic());
    if plain && letters && !matches!(language, "C" | "POSIX") {
        // The language in lower case, the region of two letters in upper case.
        let mut parts = parts.into_iter();
        let mut out = parts.next().unwrap_or_default().to_ascii_lowercase();
        for part in parts {
            out.push('-');
            if part.len() == 2 && part.bytes().all(|b| b.is_ascii_alphabetic()) {
                out.push_str(&part.to_ascii_uppercase());
            } else {
                out.push_str(part);
            }
        }
        out
    } else {
        FALLBACK.to_owned()
    }
}

/// A well-shaped value that says nothing, for a source with no data: empty lists and
/// text, zeroes, no optionals.
pub(crate) fn empty(ty: &FieldType) -> Value {
    match ty {
        FieldType::Bool => Value::Bool(false),
        FieldType::Number
        | FieldType::Bytes
        | FieldType::Time
        | FieldType::Duration
        | FieldType::Fraction => Value::Num(0.0),
        FieldType::OneOf(words) => str(words.first().copied().unwrap_or_default()),
        FieldType::Status => str("not_installed"),
        FieldType::Os => str("linux"),
        FieldType::Color => str("#000000"),
        FieldType::List(_) => Value::List(Vec::new()),
        FieldType::Record(shape) => Value::Map(
            shape
                .all_fields()
                .into_iter()
                .map(|f| (f.name.to_string(), empty(&f.ty)))
                .collect(),
        ),
        FieldType::Option(_) | FieldType::ActionRef | FieldType::Opaque(_) | FieldType::Ui => {
            Value::Null
        }
        _ => Value::Str(String::new()),
    }
}

/// What `source` says when there is nothing to say. Where a first word would claim
/// something ("in sync", "signed in"), the careful one is given instead, and a time of
/// a check that never ran is null.
pub(crate) fn nothing(source: &str) -> Value {
    let mut value = shapes::source_shape(source).map_or(Value::Null, |t| empty(&t));
    if let Value::Map(fields) = &mut value {
        match source {
            "game.saves" => {
                fields.insert("state".to_string(), str("unchecked"));
                fields.insert("checked_at".to_string(), Value::Null);
            }
            "game.runner" => {
                let platform = if cfg!(target_os = "macos") {
                    "mac"
                } else {
                    "linux"
                };
                fields.insert("platform".to_string(), str(platform));
                fields.insert(
                    "display".to_string(),
                    map([
                        ("mode", str("x11")),
                        ("hdr", Value::Bool(false)),
                        ("monitor", Value::Null),
                    ]),
                );
                fields.insert(
                    "galaxy".to_string(),
                    map([
                        ("setting", str("default")),
                        ("state", str("not_installed")),
                        ("on", Value::Bool(false)),
                    ]),
                );
            }
            "game.doctor" | "game.compat" => {
                fields.insert("checked_at".to_string(), Value::Null);
            }
            _ => {}
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::locale_of;

    fn of(lc_all: Option<&str>, lc_messages: Option<&str>, lang: Option<&str>) -> String {
        locale_of([lc_all, lc_messages, lang].map(|v| v.map(str::to_owned)))
    }

    #[test]
    fn the_locale_is_the_first_variable_set_as_a_tag() {
        assert_eq!(of(None, None, Some("de_DE.UTF-8")), "de-DE");
        assert_eq!(of(Some("fr_CA.UTF-8@x"), None, Some("de_DE")), "fr-CA");
        assert_eq!(of(Some(""), Some("pt_BR"), Some("de_DE")), "pt-BR");
        assert_eq!(of(None, None, Some("sv")), "sv");
        assert_eq!(of(None, None, None), "en-US");
        assert_eq!(of(None, None, Some("EN_us.utf8")), "en-US");
        assert_eq!(of(None, None, Some("DE")), "de");
    }

    #[test]
    fn a_locale_that_names_no_language_reads_as_the_fallback() {
        for word in [
            "C",
            "POSIX",
            "C.UTF-8",
            "",
            "1234",
            "de_DE;x",
            "e",
            "toolonglang",
        ] {
            assert_eq!(of(None, None, Some(word)), "en-US", "{word}");
        }
    }
}
