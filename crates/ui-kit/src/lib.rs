//! Small, shared UI foundation for Maa4Linux.
//!
//! - [`theme`] owns role-based color tokens and projects them onto
//!   gpui-component.
//! - [`i18n`] owns the `t!` catalog.
//! - [`widgets`] is the only place pages reach for gpui-component primitives.

pub mod i18n;
pub mod theme;
pub mod widgets;

pub use theme::{MONO_FONT_FAMILY, Mode, Token, UI_FONT_FAMILY, UiTheme};

/// Initialize gpui-component and apply the Maa4Linux theme.
pub fn install(cx: &mut gpui::App, mode: Mode) {
    gpui_component::init(cx);
    theme::install(cx, mode);
}

/// Shortcut for reading the active global theme.
pub fn theme(cx: &gpui::App) -> &UiTheme {
    cx.global::<UiTheme>()
}
