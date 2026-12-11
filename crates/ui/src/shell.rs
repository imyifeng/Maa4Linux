//! Main window shell: custom titlebar, four tabs and their skeleton pages.

use gpui::{
    App, Bounds, Context, Hsla, IntoElement, ParentElement, Render, SharedString, Styled, Window,
    WindowBounds, WindowOptions, div, prelude::*, px, size,
};
use ui_kit::{Token, UI_FONT_FAMILY, UiTheme, widgets::Root};

use crate::window::Decorations;

const TITLEBAR_HEIGHT: f32 = 32.0;
const TABBAR_HEIGHT: f32 = 40.0;
const WINDOW_WIDTH: f32 = 800.0;
const WINDOW_HEIGHT: f32 = 600.0;

/// Open the one and only application window.
pub fn open(cx: &mut App, decorations: Decorations) {
    let bounds = Bounds::centered(None, size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT)), cx);
    let title = ui_kit::t!("app.title");

    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT))),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some(title.into()),
                appears_transparent: decorations.draws_custom_titlebar(),
                ..Default::default()
            }),
            app_id: Some("maa4linux".to_owned()),
            window_decorations: Some(decorations.gpui()),
            ..Default::default()
        },
        move |window, cx| {
            let shell = cx.new(|_| Shell::new(decorations));
            cx.new(|cx| Root::new(shell, window, cx))
        },
    )
    .detach_and_log_err(cx);

    cx.activate(true);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    OneKey,
    Copilot,
    Tools,
    Settings,
}

impl Tab {
    const ALL: [Tab; 4] = [Tab::OneKey, Tab::Copilot, Tab::Tools, Tab::Settings];

    fn label_key(self) -> &'static str {
        match self {
            Tab::OneKey => "tab.one_key",
            Tab::Copilot => "tab.copilot",
            Tab::Tools => "tab.tools",
            Tab::Settings => "tab.settings",
        }
    }

    fn element_id(self) -> &'static str {
        match self {
            Tab::OneKey => "tab-one-key",
            Tab::Copilot => "tab-copilot",
            Tab::Tools => "tab-tools",
            Tab::Settings => "tab-settings",
        }
    }
}

struct Shell {
    decorations: Decorations,
    tab: Tab,
}

impl Shell {
    fn new(decorations: Decorations) -> Self {
        Self {
            decorations,
            tab: Tab::OneKey,
        }
    }

    fn titlebar(&self, theme: &UiTheme) -> impl IntoElement {
        let bg = theme.color(Token::TitlebarBg);
        let text = theme.color(Token::TitlebarText);
        let hover = theme.color(Token::TitlebarButtonHover);
        let close_hover = theme.color(Token::TitlebarCloseHover);
        let close_text = theme.color(Token::TitlebarCloseText);
        let border = theme.color(Token::Border);

        div()
            .id("titlebar")
            .flex_none()
            .h(px(TITLEBAR_HEIGHT))
            .w_full()
            .flex()
            .items_center()
            .bg(bg)
            .border_b_1()
            .border_color(border)
            .on_click(|event, window, _| {
                if event.click_count() == 2 {
                    window.zoom_window();
                }
            })
            .child(
                div()
                    .id("titlebar-drag")
                    .flex_1()
                    .h_full()
                    .flex()
                    .items_center()
                    .pl_3()
                    .text_sm()
                    .text_color(text)
                    .on_mouse_move(|event, window, _| {
                        if event.dragging() {
                            window.start_window_move();
                        }
                    })
                    .child(SharedString::from(ui_kit::t!("app.title"))),
            )
            .child(control_button(
                "titlebar-minimize",
                "−",
                hover,
                text,
                text,
                |window, _| window.minimize_window(),
            ))
            .child(control_button(
                "titlebar-maximize",
                "□",
                hover,
                text,
                text,
                |window, _| window.zoom_window(),
            ))
            .child(control_button(
                "titlebar-close",
                "✕",
                close_hover,
                text,
                close_text,
                |window, _| window.remove_window(),
            ))
    }

    fn tab_button(
        &self,
        tab: Tab,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let active = self.tab == tab;
        let bg = if active {
            theme.color(Token::TabActiveBg)
        } else {
            theme.color(Token::TabInactiveBg)
        };
        let text = if active {
            theme.color(Token::TabActiveText)
        } else {
            theme.color(Token::TabInactiveText)
        };
        let accent = theme.color(Token::Accent);

        div()
            .id(tab.element_id())
            .h_full()
            .px_4()
            .flex()
            .items_center()
            .justify_center()
            .bg(bg)
            .text_color(text)
            .text_sm()
            .cursor_pointer()
            .hover(move |style| style.text_color(accent))
            .child(SharedString::from(ui_kit::t!(tab.label_key())))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.tab != tab {
                    this.tab = tab;
                    cx.notify();
                }
            }))
    }

    fn tab_bar(&self, theme: &UiTheme, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex_none()
            .h(px(TABBAR_HEIGHT))
            .w_full()
            .flex()
            .items_stretch()
            .bg(theme.color(Token::PanelBg))
            .border_b_1()
            .border_color(theme.color(Token::Border))
            .children({
                let mut buttons = Vec::with_capacity(Tab::ALL.len());
                for tab in Tab::ALL {
                    buttons.push(self.tab_button(tab, theme, cx));
                }
                buttons
            })
    }

    fn content(&self, theme: &UiTheme) -> impl IntoElement {
        let page: gpui::AnyElement = match self.tab {
            Tab::OneKey => one_key_page(theme).into_any_element(),
            Tab::Copilot => coming_page(theme, "copilot.title", "copilot.coming", "copilot.desc")
                .into_any_element(),
            Tab::Tools => {
                coming_page(theme, "tools.title", "tools.coming", "tools.desc").into_any_element()
            }
            Tab::Settings => settings_page(theme).into_any_element(),
        };

        div()
            .flex_1()
            .w_full()
            .bg(theme.color(Token::WindowBg))
            .p_4()
            .child(page)
    }
}

impl Render for Shell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = ui_kit::theme(cx).clone();

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.color(Token::WindowBg))
            .text_color(theme.color(Token::TextPrimary))
            .font_family(UI_FONT_FAMILY)
            .when(self.decorations.draws_custom_titlebar(), |this| {
                this.child(self.titlebar(&theme))
            })
            .child(self.tab_bar(&theme, cx))
            .child(self.content(&theme))
    }
}

fn control_button(
    id: &'static str,
    glyph: &'static str,
    hover_bg: Hsla,
    text: Hsla,
    hover_text: Hsla,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_none()
        .w(px(46.))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(14.))
        .text_color(text)
        .cursor_pointer()
        .hover(move |style| style.bg(hover_bg).text_color(hover_text))
        .child(glyph)
        .on_click(move |_, window, cx| on_click(window, cx))
}

fn one_key_page(theme: &UiTheme) -> impl IntoElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .gap_4()
        .child(
            div()
                .text_2xl()
                .font_weight(gpui::FontWeight::BOLD)
                .child(SharedString::from(ui_kit::t!("onekey.title"))),
        )
        .child(
            div()
                .flex_1()
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .border_1()
                .border_dashed()
                .border_color(theme.color(Token::Border))
                .rounded_lg()
                .text_color(theme.color(Token::TextTertiary))
                .child(SharedString::from(ui_kit::t!("onekey.empty"))),
        )
}

fn coming_page(
    theme: &UiTheme,
    title_key: &'static str,
    coming_key: &'static str,
    desc_key: &'static str,
) -> impl IntoElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_3()
        .child(
            div()
                .text_3xl()
                .font_weight(gpui::FontWeight::BOLD)
                .text_color(theme.color(Token::Accent))
                .child(SharedString::from(ui_kit::t!(coming_key))),
        )
        .child(
            div()
                .text_lg()
                .font_weight(gpui::FontWeight::BOLD)
                .child(SharedString::from(ui_kit::t!(title_key))),
        )
        .child(
            div()
                .w(px(420.))
                .text_center()
                .text_sm()
                .text_color(theme.color(Token::TextSecondary))
                .child(SharedString::from(ui_kit::t!(desc_key))),
        )
}

fn settings_page(theme: &UiTheme) -> impl IntoElement {
    let sections = [
        ("settings.connection", "settings.connection.desc"),
        ("settings.appearance", "settings.appearance.desc"),
        ("settings.startup", "settings.startup.desc"),
        ("settings.runtime", "settings.runtime.desc"),
    ];

    div()
        .size_full()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_2xl()
                .font_weight(gpui::FontWeight::BOLD)
                .child(SharedString::from(ui_kit::t!("settings.title"))),
        )
        .child(div().flex().flex_wrap().gap_3().children(
            sections.map(|(title_key, desc_key)| settings_card(theme, title_key, desc_key)),
        ))
}

fn settings_card(
    theme: &UiTheme,
    title_key: &'static str,
    desc_key: &'static str,
) -> impl IntoElement {
    div()
        .w(px(348.))
        .p_4()
        .flex()
        .flex_col()
        .gap_2()
        .bg(theme.color(Token::CardBg))
        .border_1()
        .border_color(theme.color(Token::Border))
        .rounded_lg()
        .child(
            div()
                .text_lg()
                .font_weight(gpui::FontWeight::BOLD)
                .child(SharedString::from(ui_kit::t!(title_key))),
        )
        .child(
            div()
                .text_sm()
                .text_color(theme.color(Token::TextSecondary))
                .child(SharedString::from(ui_kit::t!(desc_key))),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme.color(Token::TextTertiary))
                .child(SharedString::from(ui_kit::t!("settings.section.pending"))),
        )
}
