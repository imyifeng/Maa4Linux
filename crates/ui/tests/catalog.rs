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
    "settings.connection.adb",
    "settings.connection.adb.placeholder",
    "settings.connection.detect",
    "settings.connection.detected",
    "settings.connection.not_detected",
    "settings.connection.address",
    "settings.connection.address.placeholder",
    "settings.connection.history",
    "settings.connection.history.clear",
    "settings.connection.history.empty",
    "settings.connection.touch",
    "settings.connection.touch.maatouch",
    "settings.connection.touch.minitouch",
    "settings.connection.touch.adb",
    "settings.connection.test",
    "settings.connection.test.running",
    "settings.connection.test.success",
    "settings.connection.test.success_no_resolution",
    "settings.connection.test.failure",
    "settings.connection.test.empty_address",
    "settings.connection.save_error",
    "settings.appearance",
    "settings.appearance.desc",
    "settings.appearance.light",
    "settings.appearance.dark",
    "settings.startup",
    "settings.startup.desc",
    "settings.startup.pending",
    "settings.runtime",
    "settings.runtime.desc",
    "settings.runtime.path",
    "settings.runtime.version",
    "settings.runtime.resources",
    "settings.runtime.resources.ok",
    "settings.runtime.resources.missing",
    "settings.runtime.recheck",
    "settings.section.pending",
    "runtime.checking",
    "runtime.blocked.title",
    "runtime.blocked.desc",
    "runtime.blocked.path",
    "runtime.blocked.reason",
    "runtime.blocked.install",
    "runtime.blocked.copy",
    "runtime.blocked.copied",
    "runtime.blocked.retry",
    "config.blocked.title",
    "config.blocked.desc",
    "config.blocked.path",
    "config.blocked.retry",
];

#[test]
fn shipped_catalog_parses_and_covers_the_shell() {
    let catalog = Catalog::from_json(ZH_CN).expect("zh-CN.json is a flat string object");
    for key in SHELL_KEYS {
        assert!(catalog.get(key).is_some(), "zh-CN.json is missing `{key}`");
    }
}
