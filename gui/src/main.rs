//! Align desktop GUI: live status of every instance, resource charts, log and console.
//! Logs in to each Align agent over SSH (the `align-rpc` subsystem) with an admin key.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(feature = "capture")]
mod capture;
mod config;
mod market;
mod msg;
mod pending;
mod ssh;
mod state;
mod text;
mod ui;
mod worker;

use std::{cell::RefCell, rc::Rc};

use slint::{ComponentHandle, ModelRc, VecModel};
use tokio::sync::mpsc;

use msg::Cmd;
use ui::{callbacks, settings_ui, window};

slint::include_modules!();

fn main() -> anyhow::Result<()> {
    slint::BackendSelector::new()
        .backend_name("winit".into())
        // Skia draws text more sharply than femtovg's grayscale-only antialiasing.
        .renderer_name("skia".into())
        .select()?;
    // For what `load` has to tell; the chosen language is applied below.
    text::i18n::apply("system");
    let (s, notice) = config::load();
    let ui = AppWindow::new()?;
    settings_ui::install_text(&ui);
    settings_ui::apply_language(&ui, &s.language);
    let prefs = Rc::new(RefCell::new(s.clone()));

    let (tx, rx) = mpsc::unbounded_channel::<Cmd>();
    if let Some(n) = notice {
        let _ = tx.send(Cmd::Notice(n));
    }

    ui.set_follow_log(s.follow_log);
    settings_ui::apply_theme(&ui, &s);
    let ctx = settings_ui::Ctx::new(&ui, prefs.clone(), tx.clone());
    settings_ui::init(&ctx, &ui, &s);

    let c = ctx.clone();
    window::init(&ui, move || {
        c.save_window_sizes();
        let _ = slint::quit_event_loop();
    });

    callbacks::init(&ui, &tx, &prefs);
    pending::wire(&ui);

    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(worker::run(rx, weak));
    });

    let window = s.window.and_then(|w| w.usable(config::WindowSize::MAIN_MIN));
    if let Some(w) = window {
        ui.window().set_size(slint::LogicalSize::new(w.width, w.height));
    }
    ui.show()?;
    if window.is_some_and(|w| w.maximized) {
        ui.window().set_maximized(true);
        ui.global::<WindowCtl>().set_maximized(true);
    }
    // Connect the shown sources; with none configured, show the settings.
    if !ctx.auto_connect() {
        ctx.open_settings(Some(0));
    }
    #[cfg(feature = "capture")]
    capture::start(&ui);
    slint::run_event_loop()?;
    Ok(())
}

/// A list for the window (create it on the UI thread).
fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(v)))
}
