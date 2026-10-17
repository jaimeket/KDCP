//! The native macOS menu bar (plan §7.0), built with `muda`. Items turn into [`Action`]s that the
//! shell handles; mode-specific items go to the active mode as [`MenuCommand`]s.

use kdcp_ui::{MenuCommand, ModeId};
use muda::accelerator::{Accelerator, Code, Modifiers};
use muda::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};

/// What a menu item asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    About,
    Preferences,
    Log,
    Quit,
    Mode(ModeId),
    Command(MenuCommand),
}

const CMD: Modifiers = Modifiers::SUPER;

fn key(mods: Modifiers, code: Code) -> Option<Accelerator> {
    Some(Accelerator::new(Some(mods), code))
}

/// The installed menu bar and the table from item id to action.
pub struct NativeMenu {
    items: Vec<(MenuItem, Action)>,
    // Kept alive: dropping the `Menu` would not remove it from the app, but muda's items
    // refer back to it.
    _menu: Menu,
    /// Clicks forwarded by the event handler (muda stops feeding its own channel once a handler is set).
    events: crossbeam_channel::Receiver<MenuId>,
}

impl NativeMenu {
    /// Builds the menu and makes it the app's main menu. Call on the main thread once the event
    /// loop is running (the eframe creator callback is). `wake` runs on every menu click so the
    /// UI repaints and sees the event.
    pub fn install(wake: impl Fn() + Send + Sync + 'static) -> Self {
        let menu = Menu::new();
        let mut items: Vec<(MenuItem, Action)> = Vec::new();
        let mut item = |label: &str, accel: Option<Accelerator>, action: Action| {
            let it = MenuItem::new(label, true, accel);
            items.push((it.clone(), action));
            it
        };

        let app = Submenu::new("KDCP", true);
        let about = item("About KDCP", None, Action::About);
        let prefs = item("Settings…", key(CMD, Code::Comma), Action::Preferences);
        let quit = item("Quit KDCP", key(CMD, Code::KeyQ), Action::Quit);
        let _ = app.append_items(&[
            &about,
            &PredefinedMenuItem::separator(),
            &prefs,
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::services(None),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::hide(None),
            &PredefinedMenuItem::hide_others(None),
            &PredefinedMenuItem::show_all(None),
            &PredefinedMenuItem::separator(),
            &quit,
        ]);

        let file = Submenu::new("File", true);
        let cmd = |c| Action::Command(c);
        let new = item("New Film…", key(CMD, Code::KeyN), cmd(MenuCommand::NewFilm));
        let open = item(
            "Open Film…",
            key(CMD, Code::KeyO),
            cmd(MenuCommand::OpenFilm),
        );
        let save = item("Save", key(CMD, Code::KeyS), cmd(MenuCommand::Save));
        let _ = file.append_items(&[
            &new,
            &open,
            &PredefinedMenuItem::separator(),
            &save,
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::close_window(None),
        ]);

        let edit = Submenu::new("Edit", true);
        let undo = item("Undo", key(CMD, Code::KeyZ), cmd(MenuCommand::Undo));
        let redo = item(
            "Redo",
            key(CMD | Modifiers::SHIFT, Code::KeyZ),
            cmd(MenuCommand::Redo),
        );
        let _ = edit.append_items(&[&undo, &redo]);

        let jobs = Submenu::new("Jobs", true);
        let make = item("Make DCP", key(CMD, Code::KeyM), cmd(MenuCommand::MakeDcp));
        let batch = item(
            "Make DCP in Batch Converter",
            None,
            cmd(MenuCommand::MakeDcpInBatch),
        );
        let _ = jobs.append_items(&[&make, &batch]);

        let go = Submenu::new("Go", true);
        let digits = [Code::Digit1, Code::Digit2, Code::Digit3, Code::Digit4];
        for (mode, code) in ModeId::ALL.into_iter().zip(digits) {
            let it = item(mode.title(), key(CMD, code), Action::Mode(mode));
            let _ = go.append(&it);
        }
        let _ = go.append(&PredefinedMenuItem::separator());
        let _ = go.append(&PredefinedMenuItem::fullscreen(None));

        let window = Submenu::new("Window", true);
        let _ = window.append_items(&[
            &PredefinedMenuItem::minimize(None),
            &PredefinedMenuItem::maximize(Some("Zoom")),
        ]);

        let help = Submenu::new("Help", true);
        let log = item("Show Log", None, Action::Log);
        let _ = help.append(&log);

        let _ = menu.append_items(&[&app, &file, &edit, &jobs, &go, &window, &help]);
        menu.init_for_nsapp();
        window.set_as_windows_menu_for_nsapp();
        help.set_as_help_menu_for_nsapp();
        // The handler forwards the id to the UI thread and wakes it.
        let (tx, events) = crossbeam_channel::unbounded();
        MenuEvent::set_event_handler(Some(move |ev: MenuEvent| {
            let _ = tx.send(ev.id);
            wake();
        }));
        NativeMenu {
            items,
            _menu: menu,
            events,
        }
    }

    /// The actions clicked since the last call.
    pub fn poll(&self) -> Vec<Action> {
        let mut out = Vec::new();
        while let Ok(id) = self.events.try_recv() {
            if let Some(a) = self.action(&id) {
                out.push(a);
            }
        }
        out
    }

    fn action(&self, id: &MenuId) -> Option<Action> {
        self.items
            .iter()
            .find(|(it, _)| it.id() == id)
            .map(|(_, a)| *a)
    }

    /// Greys out mode items the active mode cannot handle right now.
    pub fn set_enabled(&self, handles: impl Fn(MenuCommand) -> bool) {
        for (it, action) in &self.items {
            if let Action::Command(c) = action {
                let on = handles(*c);
                if it.is_enabled() != on {
                    it.set_enabled(on);
                }
            }
        }
    }
}
