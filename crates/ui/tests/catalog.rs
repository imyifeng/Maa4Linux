//! Guards the shipped zh-CN catalog against parse errors and missing shell keys.

use ui_kit::i18n::Catalog;

const ZH_CN: &str = include_str!("../i18n/zh-CN.json");

const SHELL_KEYS: &[&str] = &[
    "app.title",
    "tab.one_key",
    "tab.copilot",
    "tab.tools",
    "tab.settings",
    "onekey.title",
    "onekey.empty",
    "copilot.title",
    "copilot.coming",
    "copilot.desc",
    "tools.title",
    "tools.coming",
    "tools.desc",
    "settings.title",
    "settings.connection",
    "settings.connection.desc",
    "settings.appearance",
    "settings.appearance.desc",
    "settings.startup",
    "settings.startup.desc",
    "settings.runtime",
    "settings.runtime.desc",
    "settings.section.pending",
];

#[test]
fn shipped_catalog_parses_and_covers_the_shell() {
    let catalog = Catalog::from_json(ZH_CN).expect("zh-CN.json is a flat string object");
    for key in SHELL_KEYS {
        assert!(catalog.get(key).is_some(), "zh-CN.json is missing `{key}`");
    }
}
