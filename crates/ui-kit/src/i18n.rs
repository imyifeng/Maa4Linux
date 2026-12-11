//! Minimal, testable i18n for the desktop UI.
//!
//! The catalog is a flat JSON object of `区域.对象.动作` keys. Views use the
//! [`t!`] macro; a missing key renders as the key itself and goes through the
//! warn hook so later tickets can pipe it into the log panel.

use std::collections::HashMap;
use std::fmt::{self, Write as _};
use std::sync::OnceLock;

use serde_json::Value;

/// A parsed message catalog.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Catalog {
    entries: HashMap<String, String>,
}

impl Catalog {
    /// Parse a flat JSON object whose values are strings.
    pub fn from_json(json: &str) -> Result<Self, CatalogError> {
        let value: Value =
            serde_json::from_str(json).map_err(|error| CatalogError::Json(error.to_string()))?;
        let Value::Object(object) = value else {
            return Err(CatalogError::NotObject);
        };

        let mut entries = HashMap::with_capacity(object.len());
        for (key, value) in object {
            let Value::String(text) = value else {
                return Err(CatalogError::NotString(key));
            };
            entries.insert(key, text);
        }
        Ok(Self { entries })
    }

    /// Look up one key without interpolation.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(key).map(String::as_str)
    }

    /// Look up one key and substitute positional `{}` placeholders.
    pub fn render(&self, key: &str, args: &[&dyn fmt::Display]) -> Option<String> {
        self.get(key).map(|template| interpolate(template, args))
    }

    /// Number of messages.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Why a catalog could not be loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogError {
    Json(String),
    NotObject,
    NotString(String),
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(message) => write!(f, "invalid JSON: {message}"),
            Self::NotObject => write!(f, "catalog root must be a JSON object"),
            Self::NotString(key) => write!(f, "catalog value for `{key}` must be a string"),
        }
    }
}

impl std::error::Error for CatalogError {}

/// Substitute each `{}` with the next argument, in order.
///
/// Extra arguments are ignored; a placeholder without an argument stays `{}`.
pub fn interpolate(template: &str, args: &[&dyn fmt::Display]) -> String {
    let mut output = String::with_capacity(template.len());
    let mut rest = template;
    let mut next = 0;

    while let Some(position) = rest.find("{}") {
        output.push_str(&rest[..position]);
        if let Some(value) = args.get(next) {
            let _ = write!(output, "{value}");
        } else {
            output.push_str("{}");
        }
        next += 1;
        rest = &rest[position + 2..];
    }
    output.push_str(rest);
    output
}

static CATALOG: OnceLock<Catalog> = OnceLock::new();
static WARN_HOOK: OnceLock<fn(&str)> = OnceLock::new();

/// Parse and install the process-wide catalog.
///
/// The first successful install wins; later calls keep the existing catalog.
pub fn install(json: &str) -> Result<(), CatalogError> {
    let catalog = Catalog::from_json(json)?;
    let _ = CATALOG.set(catalog);
    Ok(())
}

/// Install a hook that receives one message per missing key.
pub fn set_warn_hook(hook: fn(&str)) {
    let _ = WARN_HOOK.set(hook);
}

/// Translate a key with no arguments.
pub fn translate(key: &str) -> String {
    translate_with(key, &[])
}

/// Translate a key and substitute positional `{}` placeholders.
pub fn translate_with(key: &str, args: &[&dyn fmt::Display]) -> String {
    if let Some(text) = CATALOG.get().and_then(|catalog| catalog.render(key, args)) {
        return text;
    }

    warn_missing_key(key);
    key.to_owned()
}

fn warn_missing_key(key: &str) {
    let message = format!("i18n: missing key `{key}`");
    match WARN_HOOK.get() {
        Some(hook) => hook(&message),
        None => {
            if cfg!(debug_assertions) {
                eprintln!("{message}");
            }
        }
    }
}

/// Translate a key, optionally with positional arguments.
///
/// ```ignore
/// let title = t!("app.title");
/// let label = t!("queue.card.fight.stage", "1-7");
/// ```
#[macro_export]
macro_rules! t {
    ($key:expr $(,)?) => {
        $crate::i18n::translate($key)
    };
    ($key:expr, $($arg:expr),+ $(,)?) => {{
        let args: &[&dyn ::std::fmt::Display] = &[$(&$arg as &dyn ::std::fmt::Display),+];
        $crate::i18n::translate_with($key, args)
    }};
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    const SAMPLE: &str = r#"{
        "app.title": "Maa4Linux",
        "queue.card.fight.stage": "关卡 {}",
        "queue.card.fight.limit": "限制 {} 次，当前 {} 次",
        "queue.card.startup.client": "客户端类型"
    }"#;

    fn catalog() -> Catalog {
        Catalog::from_json(SAMPLE).expect("sample catalog")
    }

    #[test]
    fn looks_up_flat_keys() {
        let catalog = catalog();
        assert_eq!(catalog.get("app.title"), Some("Maa4Linux"));
        assert_eq!(catalog.get("queue.card.startup.client"), Some("客户端类型"));
        assert_eq!(catalog.get("absent"), None);
    }

    #[test]
    fn interpolates_positional_placeholders() {
        let catalog = catalog();
        assert_eq!(
            catalog.render("queue.card.fight.stage", &[&"1-7"]),
            Some("关卡 1-7".to_owned())
        );
        assert_eq!(
            catalog.render("queue.card.fight.limit", &[&6, &2]),
            Some("限制 6 次，当前 2 次".to_owned())
        );
    }

    #[test]
    fn keeps_placeholders_without_arguments_and_ignores_extras() {
        let args: &[&dyn fmt::Display] = &[&1];
        assert_eq!(interpolate("{} / {}", args), "1 / {}");
        assert_eq!(interpolate("{}", &[&1, &2]), "1");
        assert_eq!(interpolate("no placeholder", &[&1]), "no placeholder");
    }

    #[test]
    fn rejects_non_object_and_non_string_entries() {
        assert_eq!(
            Catalog::from_json("[]").unwrap_err(),
            CatalogError::NotObject
        );
        assert_eq!(
            Catalog::from_json(r#"{"a": 1}"#).unwrap_err(),
            CatalogError::NotString("a".to_owned())
        );
        assert!(matches!(
            Catalog::from_json("{").unwrap_err(),
            CatalogError::Json(_)
        ));
    }

    #[test]
    fn missing_key_falls_back_to_the_key_and_notifies_the_hook() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        fn count(_: &str) {
            CALLS.fetch_add(1, Ordering::SeqCst);
        }

        install(SAMPLE).expect("install sample catalog");
        set_warn_hook(count);
        let missing = "__maa4linux.missing.key__";
        assert_eq!(translate(missing), missing);
        assert!(CALLS.load(Ordering::SeqCst) >= 1);
    }
}
