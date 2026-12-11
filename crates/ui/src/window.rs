//! Window decoration choice for the desktop shell.
//!
//! Client decorations draw our own 32px titlebar. `MAA4LINUX_DECORATIONS=server`
//! is the compositor-compatibility escape hatch described in the M1 spec.

use gpui::WindowDecorations;

/// Which side draws the titlebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decorations {
    /// Our 32px titlebar (`WindowDecorations::Client`).
    Client,
    /// The compositor's titlebar (`WindowDecorations::Server`).
    Server,
}

impl Decorations {
    /// Read `MAA4LINUX_DECORATIONS`; `server` selects server decorations,
    /// everything else (including absence) keeps the custom titlebar.
    pub fn from_env() -> Self {
        let value = std::env::var("MAA4LINUX_DECORATIONS").ok();
        Self::from_value(value.as_deref())
    }

    /// Pure form used by [`Self::from_env`] and unit tests.
    pub fn from_value(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some(value) if value.eq_ignore_ascii_case("server") => Self::Server,
            _ => Self::Client,
        }
    }

    pub fn gpui(self) -> WindowDecorations {
        match self {
            Self::Client => WindowDecorations::Client,
            Self::Server => WindowDecorations::Server,
        }
    }

    pub fn draws_custom_titlebar(self) -> bool {
        matches!(self, Self::Client)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_is_the_only_escape_value() {
        assert_eq!(Decorations::from_value(Some("server")), Decorations::Server);
        assert_eq!(
            Decorations::from_value(Some(" SERVER ")),
            Decorations::Server
        );
        assert_eq!(Decorations::from_value(Some("client")), Decorations::Client);
        assert_eq!(
            Decorations::from_value(Some("garbage")),
            Decorations::Client
        );
        assert_eq!(Decorations::from_value(None), Decorations::Client);
    }

    #[test]
    fn maps_to_gpui_decorations() {
        assert_eq!(Decorations::Client.gpui(), WindowDecorations::Client);
        assert_eq!(Decorations::Server.gpui(), WindowDecorations::Server);
        assert!(Decorations::Client.draws_custom_titlebar());
        assert!(!Decorations::Server.draws_custom_titlebar());
    }
}
