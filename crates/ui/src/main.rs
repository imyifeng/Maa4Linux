//! `maa4linux-gui`: the GPUI desktop client shell.

mod controller;
mod instance;
mod shell;
mod window;

use maa4linux::config::{Config, ThemeMode};
use maa4linux::paths::Env;
use ui_kit::Mode;

// The UI crate starts using these libraries in #18/#19; keeping the dependency
// edges declared now documents the intended layering.
use maa as _;

fn main() {
    // Decide ownership before anything heavy happens: a second launch must not
    // load the config, MaaCore or open a window.
    let (guard, activations) = match instance::start() {
        Ok(instance::Start::Primary(guard)) => {
            let (notify, activations) = crossbeam_channel::unbounded();
            if let Err(error) = guard.spawn_accept_loop(move || {
                let _ = notify.send(());
            }) {
                eprintln!("warn: cannot serve activation requests: {error}");
            }
            (Some(guard), Some(activations))
        }
        Ok(instance::Start::Forwarded) => return,
        Err(error) => {
            // A broken runtime directory must not make the GUI unlaunchable.
            eprintln!("warn: single-instance guard unavailable: {error}");
            (None, None)
        }
    };

    let decorations = window::Decorations::from_env();

    if let Err(error) = ui_kit::i18n::install(include_str!("../i18n/zh-CN.json")) {
        eprintln!("cannot load zh-CN catalog: {error}");
        std::process::exit(1);
    }
    ui_kit::i18n::set_warn_hook(|message| eprintln!("warn: {message}"));

    let env = Env::from_process();
    let config_path = env.config_path().ok();
    let config = match &config_path {
        Some(path) => Config::load(path).map_err(|error| error.to_string()),
        None => Err("cannot resolve the config path".to_owned()),
    };
    let mode = config
        .as_ref()
        .map(|config| match config.ui.theme {
            ThemeMode::Light => Mode::Light,
            ThemeMode::Dark => Mode::Dark,
        })
        .unwrap_or(Mode::Light);

    let startup = shell::Startup {
        env,
        config_path,
        config,
    };

    gpui_platform::application().run(move |cx| {
        ui_kit::install(cx, mode);
        shell::open(cx, decorations, startup, guard, activations);
    });
}
