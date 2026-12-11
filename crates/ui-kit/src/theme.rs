//! Role-based theme tokens.
//!
//! Views never write color constants: they ask [`UiTheme::color`] for a
//! [`Token`]. Light and Dark palettes both exist from day one; M1 only
//! switches the UI to Light. Values approximate the WPF client's
//! HandyControl-based Light/Dark resources so #18 can calibrate them without
//! changing any call site.

use gpui::{App, Global, Hsla, rgb, rgba};
use gpui_component::theme::Theme as ComponentTheme;

/// Interface font family. Not bundled; the system is expected to provide it.
pub const UI_FONT_FAMILY: &str = "Noto Sans CJK SC";
/// Log panel font family. `monospace` is resolved by the platform.
pub const MONO_FONT_FAMILY: &str = "monospace";

/// One visual role. Token names are the contract between `ui-kit` and views.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Token {
    WindowBg,
    PanelBg,
    CardBg,
    InputBg,
    Border,
    TextPrimary,
    TextSecondary,
    TextTertiary,
    Accent,
    AccentHover,
    Success,
    Warning,
    Error,
    LogInfo,
    LogWarn,
    LogError,
    LogDebug,
    SwitchOn,
    SwitchOff,
    TabActiveBg,
    TabActiveText,
    TabInactiveBg,
    TabInactiveText,
    TitlebarBg,
    TitlebarText,
    TitlebarButtonHover,
    TitlebarCloseHover,
    TitlebarCloseText,
}

impl Token {
    /// Every token, in palette order.
    pub const ALL: [Token; 28] = [
        Token::WindowBg,
        Token::PanelBg,
        Token::CardBg,
        Token::InputBg,
        Token::Border,
        Token::TextPrimary,
        Token::TextSecondary,
        Token::TextTertiary,
        Token::Accent,
        Token::AccentHover,
        Token::Success,
        Token::Warning,
        Token::Error,
        Token::LogInfo,
        Token::LogWarn,
        Token::LogError,
        Token::LogDebug,
        Token::SwitchOn,
        Token::SwitchOff,
        Token::TabActiveBg,
        Token::TabActiveText,
        Token::TabInactiveBg,
        Token::TabInactiveText,
        Token::TitlebarBg,
        Token::TitlebarText,
        Token::TitlebarButtonHover,
        Token::TitlebarCloseHover,
        Token::TitlebarCloseText,
    ];

    /// Number of roles; kept beside [`Token::ALL`].
    pub const COUNT: usize = Self::ALL.len();

    /// Stable human-readable name, useful for diagnostics and tests.
    pub const fn name(self) -> &'static str {
        match self {
            Token::WindowBg => "window.bg",
            Token::PanelBg => "panel.bg",
            Token::CardBg => "card.bg",
            Token::InputBg => "input.bg",
            Token::Border => "border",
            Token::TextPrimary => "text.primary",
            Token::TextSecondary => "text.secondary",
            Token::TextTertiary => "text.tertiary",
            Token::Accent => "accent",
            Token::AccentHover => "accent.hover",
            Token::Success => "success",
            Token::Warning => "warning",
            Token::Error => "error",
            Token::LogInfo => "log.info",
            Token::LogWarn => "log.warn",
            Token::LogError => "log.error",
            Token::LogDebug => "log.debug",
            Token::SwitchOn => "switch.on",
            Token::SwitchOff => "switch.off",
            Token::TabActiveBg => "tab.active.bg",
            Token::TabActiveText => "tab.active.text",
            Token::TabInactiveBg => "tab.inactive.bg",
            Token::TabInactiveText => "tab.inactive.text",
            Token::TitlebarBg => "titlebar.bg",
            Token::TitlebarText => "titlebar.text",
            Token::TitlebarButtonHover => "titlebar.button.hover",
            Token::TitlebarCloseHover => "titlebar.close.hover",
            Token::TitlebarCloseText => "titlebar.close.text",
        }
    }
}

/// A full set of role colors.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    colors: [Hsla; Token::COUNT],
}

impl Palette {
    fn new(colors: [Hsla; Token::COUNT]) -> Self {
        Self { colors }
    }

    /// WPF Light baseline: white regions, dark text, MAA blue accent.
    pub fn light() -> Self {
        Self::new([
            rgb(0xFFFFFF).into(),    // WindowBg
            rgb(0xF3F3F3).into(),    // PanelBg
            rgb(0xFFFFFF).into(),    // CardBg
            rgb(0xFFFFFF).into(),    // InputBg
            rgb(0xE0E0E0).into(),    // Border
            rgb(0x000000).into(),    // TextPrimary
            rgba(0x00000099).into(), // TextSecondary
            rgba(0x0000007F).into(), // TextTertiary
            rgb(0x326CF3).into(),    // Accent
            rgb(0x2B5FD9).into(),    // AccentHover
            rgb(0x228B22).into(),    // Success
            rgb(0xB8860B).into(),    // Warning
            rgb(0x8B0000).into(),    // Error
            rgb(0x008B8B).into(),    // LogInfo
            rgb(0xB8860B).into(),    // LogWarn
            rgb(0x8B0000).into(),    // LogError
            rgba(0x0000007F).into(), // LogDebug
            rgb(0x326CF3).into(),    // SwitchOn
            rgb(0xCCCCCC).into(),    // SwitchOff
            rgb(0x326CF3).into(),    // TabActiveBg
            rgb(0xFFFFFF).into(),    // TabActiveText
            rgb(0xFFFFFF).into(),    // TabInactiveBg
            rgba(0x0000007F).into(), // TabInactiveText
            rgb(0xF3F3F3).into(),    // TitlebarBg
            rgb(0x000000).into(),    // TitlebarText
            rgb(0xE5E5E5).into(),    // TitlebarButtonHover
            rgb(0xE81123).into(),    // TitlebarCloseHover
            rgb(0xFFFFFF).into(),    // TitlebarCloseText
        ])
    }

    /// WPF Dark baseline.
    pub fn dark() -> Self {
        Self::new([
            rgb(0x1C1C1C).into(),    // WindowBg
            rgb(0x252525).into(),    // PanelBg
            rgb(0x2B2B30).into(),    // CardBg
            rgb(0x1C1C1C).into(),    // InputBg
            rgb(0x3A3A3A).into(),    // Border
            rgb(0xE6E6E6).into(),    // TextPrimary
            rgba(0xE6E6E6B3).into(), // TextSecondary
            rgba(0xE6E6E67F).into(), // TextTertiary
            rgb(0x326CF3).into(),    // Accent
            rgb(0x5B8CFF).into(),    // AccentHover
            rgb(0x90EE90).into(),    // Success
            rgb(0xDAA520).into(),    // Warning
            rgb(0xFF4040).into(),    // Error
            rgb(0x00C8C8).into(),    // LogInfo
            rgb(0xDAA520).into(),    // LogWarn
            rgb(0xFF4040).into(),    // LogError
            rgba(0xE6E6E67F).into(), // LogDebug
            rgb(0x326CF3).into(),    // SwitchOn
            rgb(0x4A4A4A).into(),    // SwitchOff
            rgb(0x326CF3).into(),    // TabActiveBg
            rgb(0xFFFFFF).into(),    // TabActiveText
            rgb(0x1C1C1C).into(),    // TabInactiveBg
            rgba(0xE6E6E6B3).into(), // TabInactiveText
            rgb(0x252525).into(),    // TitlebarBg
            rgb(0xE6E6E6).into(),    // TitlebarText
            rgb(0x3A3A3A).into(),    // TitlebarButtonHover
            rgb(0xE81123).into(),    // TitlebarCloseHover
            rgb(0xFFFFFF).into(),    // TitlebarCloseText
        ])
    }

    /// Color for one role.
    pub fn get(&self, token: Token) -> Hsla {
        self.colors[token as usize]
    }

    /// Iterate every role and its color.
    pub fn iter(&self) -> impl Iterator<Item = (Token, Hsla)> + '_ {
        Token::ALL.into_iter().map(|token| (token, self.get(token)))
    }
}

/// Light or Dark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Light,
    Dark,
}

impl Mode {
    /// Parse `light` / `dark` (case-insensitive); anything else is Light.
    pub fn parse(value: &str) -> Self {
        if value.trim().eq_ignore_ascii_case("dark") {
            Self::Dark
        } else {
            Self::Light
        }
    }
}

/// Global theme state. Views read it with `cx.global::<UiTheme>()`.
#[derive(Debug, Clone, PartialEq)]
pub struct UiTheme {
    mode: Mode,
    light: Palette,
    dark: Palette,
}

impl Default for UiTheme {
    fn default() -> Self {
        Self::new(Mode::Light)
    }
}

impl Global for UiTheme {}

impl UiTheme {
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            light: Palette::light(),
            dark: Palette::dark(),
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
    }

    pub fn palette(&self) -> &Palette {
        match self.mode {
            Mode::Light => &self.light,
            Mode::Dark => &self.dark,
        }
    }

    /// Color of one role in the active mode.
    pub fn color(&self, token: Token) -> Hsla {
        self.palette().get(token)
    }
}

/// Install the global theme and project it onto gpui-component's palette.
pub fn install(cx: &mut App, mode: Mode) {
    cx.set_global(UiTheme::new(mode));
    sync_component_theme(cx);
}

/// Switch mode and repaint every window.
pub fn set_mode(cx: &mut App, mode: Mode) {
    cx.global_mut::<UiTheme>().set_mode(mode);
    sync_component_theme(cx);
}

fn sync_component_theme(cx: &mut App) {
    let ui = cx.global::<UiTheme>().clone();
    let color = |token| ui.color(token);
    ComponentTheme::update(cx, move |theme| {
        theme.background = color(Token::WindowBg);
        theme.foreground = color(Token::TextPrimary);
        theme.border = color(Token::Border);
        theme.input = color(Token::InputBg);
        theme.primary = color(Token::Accent);
        theme.primary_hover = color(Token::AccentHover);
        theme.primary_active = color(Token::AccentHover);
        theme.primary_foreground = color(Token::TabActiveText);
        theme.secondary = color(Token::PanelBg);
        theme.secondary_hover = color(Token::TitlebarButtonHover);
        theme.secondary_foreground = color(Token::TextPrimary);
        theme.muted = color(Token::PanelBg);
        theme.muted_foreground = color(Token::TextSecondary);
        theme.accent = color(Token::PanelBg);
        theme.accent_foreground = color(Token::TextPrimary);
        theme.button = color(Token::PanelBg);
        theme.button_hover = color(Token::TitlebarButtonHover);
        theme.button_active = color(Token::Border);
        theme.button_foreground = color(Token::TextPrimary);
        theme.danger = color(Token::Error);
        theme.warning = color(Token::Warning);
        theme.success = color(Token::Success);
        theme.popover = color(Token::CardBg);
        theme.popover_foreground = color(Token::TextPrimary);
        theme.title_bar = color(Token::TitlebarBg);
        theme.title_bar_border = color(Token::Border);
        theme.tab = color(Token::TabInactiveBg);
        theme.tab_active = color(Token::TabActiveBg);
        theme.tab_active_foreground = color(Token::TabActiveText);
        theme.tab_foreground = color(Token::TabInactiveText);
        theme.tab_bar = color(Token::PanelBg);
        theme.switch = color(Token::SwitchOff);
        theme.switch_thumb = color(Token::TabActiveText);
        theme.selection = color(Token::Accent);
        theme.scrollbar_thumb = color(Token::Border);
        theme.font_family = UI_FONT_FAMILY.into();
        theme.mono_font_family = MONO_FONT_FAMILY.into();
        theme.font_size = gpui::px(14.);
        theme.mono_font_size = gpui::px(13.);
        theme.radius = gpui::px(4.);
        theme.radius_lg = gpui::px(8.);
    });
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn every_token_is_visible_in_both_modes() {
        for palette in [Palette::light(), Palette::dark()] {
            for token in Token::ALL {
                assert!(
                    palette.get(token).a > 0.0,
                    "{} is fully transparent",
                    token.name()
                );
            }
        }
    }

    #[test]
    fn every_token_has_a_distinct_name() {
        let names: HashSet<_> = Token::ALL.iter().map(|token| token.name()).collect();
        assert_eq!(names.len(), Token::COUNT);
    }

    #[test]
    fn light_palette_matches_wpf_baseline() {
        let light = Palette::light();
        assert_eq!(light.get(Token::WindowBg), Hsla::from(rgb(0xFFFFFF)));
        assert_eq!(light.get(Token::PanelBg), Hsla::from(rgb(0xF3F3F3)));
        assert_eq!(light.get(Token::TextPrimary), Hsla::from(rgb(0x000000)));
        assert_eq!(light.get(Token::Accent), Hsla::from(rgb(0x326CF3)));
        assert_eq!(light.get(Token::LogInfo), Hsla::from(rgb(0x008B8B)));
        assert_eq!(light.get(Token::LogWarn), Hsla::from(rgb(0xB8860B)));
        assert_eq!(light.get(Token::LogError), Hsla::from(rgb(0x8B0000)));
    }

    #[test]
    fn dark_palette_is_not_a_copy_of_light() {
        let light = Palette::light();
        let dark = Palette::dark();
        assert_ne!(light.get(Token::WindowBg), dark.get(Token::WindowBg));
        assert_eq!(dark.get(Token::WindowBg), Hsla::from(rgb(0x1C1C1C)));
        assert_ne!(light.get(Token::TextPrimary), dark.get(Token::TextPrimary));
    }

    #[test]
    fn mode_switch_changes_lookup_without_rebuilding_palettes() {
        let mut theme = UiTheme::new(Mode::Light);
        assert_eq!(theme.color(Token::WindowBg), Hsla::from(rgb(0xFFFFFF)));
        theme.set_mode(Mode::Dark);
        assert_eq!(theme.color(Token::WindowBg), Hsla::from(rgb(0x1C1C1C)));
        assert_eq!(theme.mode(), Mode::Dark);
    }

    #[test]
    fn mode_parse_accepts_only_dark_as_dark() {
        assert_eq!(Mode::parse("dark"), Mode::Dark);
        assert_eq!(Mode::parse(" DARK "), Mode::Dark);
        assert_eq!(Mode::parse("light"), Mode::Light);
        assert_eq!(Mode::parse("system"), Mode::Light);
    }

    /// WCAG 2.x relative luminance of an sRGB color.
    fn luminance(color: gpui::Rgba) -> f32 {
        let channel = |value: f32| {
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b)
    }

    /// Alpha-composite `foreground` over an opaque `background`, then return
    /// the WCAG contrast ratio. Semi-transparent TextSecondary/Tertiary rely on
    /// this to stay readable.
    fn contrast_ratio(foreground: Hsla, background: Hsla) -> f32 {
        let foreground = foreground.to_rgb();
        let background_color = background.to_rgb();
        let alpha = foreground.a;
        let blend =
            |front: f32, back: f32| ((front * alpha + back * (1.0 - alpha)) * 255.0).round() as u8;
        let blended = gpui::rgba(u32::from_be_bytes([
            blend(foreground.r, background_color.r),
            blend(foreground.g, background_color.g),
            blend(foreground.b, background_color.b),
            255,
        ]));
        let first = luminance(blended);
        let second = luminance(background.to_rgb());
        let (lighter, darker) = if first >= second {
            (first, second)
        } else {
            (second, first)
        };
        (lighter + 0.05) / (darker + 0.05)
    }

    fn assert_contrast(palette: &Palette, foreground: Token, background: Token, minimum: f32) {
        let ratio = contrast_ratio(palette.get(foreground), palette.get(background));
        assert!(
            ratio >= minimum,
            "{} on {} is {ratio:.2}:1, below {minimum}:1",
            foreground.name(),
            background.name()
        );
    }

    #[test]
    fn text_is_readable_on_every_surface_in_both_modes() {
        for palette in [Palette::light(), Palette::dark()] {
            for surface in [
                Token::WindowBg,
                Token::PanelBg,
                Token::CardBg,
                Token::InputBg,
                Token::TitlebarBg,
            ] {
                assert_contrast(&palette, Token::TextPrimary, surface, 7.0);
                assert_contrast(&palette, Token::TextSecondary, surface, 5.5);
                assert_contrast(&palette, Token::TextTertiary, surface, 3.8);
            }

            // Status and log colors are text on the window or a card.
            for surface in [Token::WindowBg, Token::CardBg] {
                for foreground in [
                    Token::Accent,
                    Token::Success,
                    Token::Warning,
                    Token::Error,
                    Token::LogInfo,
                    Token::LogWarn,
                    Token::LogError,
                    Token::LogDebug,
                ] {
                    assert_contrast(&palette, foreground, surface, 3.0);
                }
            }

            assert_contrast(&palette, Token::TabActiveText, Token::TabActiveBg, 4.5);
            assert_contrast(&palette, Token::TabInactiveText, Token::TabInactiveBg, 3.8);
            assert_contrast(&palette, Token::TitlebarText, Token::TitlebarBg, 7.0);
            assert_contrast(
                &palette,
                Token::TitlebarCloseText,
                Token::TitlebarCloseHover,
                4.5,
            );
            assert_contrast(&palette, Token::TabActiveText, Token::SwitchOn, 4.5);
        }
    }
}
