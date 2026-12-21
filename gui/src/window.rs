//! Window operations of the frameless main window (custom title bar): drag, minimize,
//! maximize / restore, close, resize from the edges. Same approach as WHAT Plus.

use slint::ComponentHandle;
use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::winit::window::ResizeDirection;
use slint::winit_030::{EventResult, WinitWindowAccessor};

use crate::{AppWindow, WindowCtl};

/// `on_close` runs for the close button and for Alt+F4.
pub fn init(ui: &AppWindow, on_close: impl Fn() + 'static) {
    let ctl = ui.global::<WindowCtl>();

    let w = ui.as_weak();
    ctl.on_drag(move || {
        if let Some(ui) = w.upgrade() {
            ui.window().with_winit_window(|win| {
                let _ = win.drag_window();
            });
        }
    });

    let w = ui.as_weak();
    ctl.on_minimize(move || {
        if let Some(ui) = w.upgrade() {
            ui.window().set_minimized(true);
        }
    });

    let w = ui.as_weak();
    ctl.on_toggle_maximize(move || {
        if let Some(ui) = w.upgrade() {
            let maximized = !ui.window().is_maximized();
            ui.window().set_maximized(maximized);
            ui.global::<WindowCtl>().set_maximized(maximized);
        }
    });

    let on_close = std::rc::Rc::new(on_close);
    let c = on_close.clone();
    ctl.on_close(move || c());
    ui.window().on_close_requested(move || {
        on_close();
        slint::CloseRequestResponse::HideWindow
    });

    let w = ui.as_weak();
    ctl.on_resize(move |direction| {
        let Some(direction) = resize_direction(direction) else {
            return;
        };
        if let Some(ui) = w.upgrade() {
            ui.window().with_winit_window(|win| {
                let _ = win.drag_resize_window(direction);
            });
        }
    });

    // Keep the maximize button and the frame in step when the system maximizes or restores
    // (Win+Up, dragging to the top). A frameless window has square corners; Windows 11 can
    // round them. The winit window exists only once shown, so this runs on its first event.
    let rounded = std::cell::Cell::new(false);
    let w = ui.as_weak();
    ui.window().on_winit_window_event(move |window, event| {
        if !rounded.replace(true) {
            round_corners(window);
        }
        if let WindowEvent::Resized(_) = event
            && let Some(ui) = w.upgrade()
        {
            let maximized = ui.window().is_maximized();
            let ctl = ui.global::<WindowCtl>();
            if ctl.get_maximized() != maximized {
                ctl.set_maximized(maximized);
            }
        }
        EventResult::Propagate
    });
}

#[cfg(windows)]
fn round_corners(window: &slint::Window) {
    use slint::winit_030::winit::platform::windows::{CornerPreference, WindowExtWindows};
    window.with_winit_window(|win| win.set_corner_preference(CornerPreference::Round));
}

#[cfg(not(windows))]
fn round_corners(_: &slint::Window) {}

fn resize_direction(index: i32) -> Option<ResizeDirection> {
    Some(match index {
        0 => ResizeDirection::North,
        1 => ResizeDirection::South,
        2 => ResizeDirection::West,
        3 => ResizeDirection::East,
        4 => ResizeDirection::NorthWest,
        5 => ResizeDirection::NorthEast,
        6 => ResizeDirection::SouthWest,
        7 => ResizeDirection::SouthEast,
        _ => return None,
    })
}
