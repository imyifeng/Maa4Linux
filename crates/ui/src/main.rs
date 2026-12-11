//! `maa4linux-gui`: the GPUI desktop client shell.

mod shell;
mod window;

use ui_kit::Mode;

// The UI crate starts using these libraries in #18/#19; keeping the dependency
// edges declared now documents the intended layering.
use maa as _;
use maa4linux as _;

fn main() {
    let decorations = window::Decorations::from_env();

    if let Err(error) = ui_kit::i18n::install(include_str!("../i18n/zh-CN.json")) {
        eprintln!("cannot load zh-CN catalog: {error}");
        std::process::exit(1);
    }
    ui_kit::i18n::set_warn_hook(|message| eprintln!("warn: {message}"));

    gpui_platform::application().run(move |cx| {
        ui_kit::install(cx, Mode::Light);
        shell::open(cx, decorations);
    });
}
