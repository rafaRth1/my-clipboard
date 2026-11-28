//! Top bar icon (StatusNotifierItem). GNOME shows it through the
//! AppIndicator extension. Left click opens the history window; the menu
//! offers Open history, Pause/Resume recording and Quit.

use std::path::{Path, PathBuf};
use std::process::Command;

use clip_core::store::Store;
use ksni::menu::{CheckmarkItem, StandardItem};
use ksni::{Category, MenuItem, ToolTip, Tray};

/// Window binary name, looked up next to `clipd` first.
const UI_BINARY: &str = "clip-ui";

pub struct ClipTray {
    store: Store,
    ui_path: PathBuf,
    paused: bool,
}

/// `clip-ui` next to the running `clipd` when present, else from `PATH`.
pub fn ui_path_next_to(exe: &Path) -> PathBuf {
    exe.parent()
        .map(|dir| dir.join(UI_BINARY))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(UI_BINARY))
}

impl ClipTray {
    pub fn new(store: Store, ui_path: PathBuf) -> ClipTray {
        let mut tray = ClipTray {
            store,
            ui_path,
            paused: false,
        };
        tray.refresh();
        tray
    }

    /// Re-read the pause flag; the window can change it too.
    fn refresh(&mut self) {
        self.paused = self.store.is_paused().unwrap_or(self.paused);
    }

    fn toggle_pause(&mut self) {
        self.refresh();
        if self.store.set_paused(!self.paused).is_ok() {
            self.paused = !self.paused;
        }
    }

    fn open_history(&self) {
        match Command::new(&self.ui_path).spawn() {
            // Reap the child when it exits so it does not linger as a zombie.
            Ok(mut child) => {
                std::thread::spawn(move || child.wait());
            }
            Err(err) => eprintln!("clipd: cannot start {}: {err}", self.ui_path.display()),
        }
    }
}

impl Tray for ClipTray {
    fn id(&self) -> String {
        "clipboard-history".into()
    }

    fn title(&self) -> String {
        "Clipboard History".into()
    }

    fn icon_name(&self) -> String {
        "edit-paste-symbolic".into()
    }

    fn category(&self) -> Category {
        Category::ApplicationStatus
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: "Clipboard History".into(),
            description: if self.paused {
                "Recording paused".into()
            } else {
                "Super+V to open".into()
            },
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.open_history();
    }

    fn menu_about_to_show(&mut self) {
        self.refresh();
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            StandardItem {
                label: "Open history".into(),
                icon_name: "edit-paste-symbolic".into(),
                activate: Box::new(|tray: &mut Self| tray.open_history()),
                ..Default::default()
            }
            .into(),
            CheckmarkItem {
                label: "Pause recording".into(),
                checked: self.paused,
                activate: Box::new(|tray: &mut Self| tray.toggle_pause()),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit".into(),
                icon_name: "application-exit-symbolic".into(),
                activate: Box::new(|_| std::process::exit(0)),
                ..Default::default()
            }
            .into(),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_binary_next_to_daemon_is_preferred() {
        let dir = std::env::temp_dir().join(format!("clipd-tray-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(UI_BINARY), b"").unwrap();

        let found = ui_path_next_to(&dir.join("clipd"));

        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found, dir.join(UI_BINARY));
    }

    #[test]
    fn ui_binary_falls_back_to_path_lookup() {
        let dir = std::env::temp_dir().join(format!("clipd-tray-none-{}", std::process::id()));
        assert_eq!(
            ui_path_next_to(&dir.join("clipd")),
            PathBuf::from(UI_BINARY)
        );
    }

    #[test]
    fn pause_menu_toggles_the_stored_flag() {
        let tray_store = Store::open_in_memory().unwrap();
        let mut tray = ClipTray::new(tray_store, PathBuf::from(UI_BINARY));
        assert!(!tray.paused);

        tray.toggle_pause();
        assert!(tray.paused);
        assert!(tray.store.is_paused().unwrap());

        tray.toggle_pause();
        assert!(!tray.store.is_paused().unwrap());
    }

    #[test]
    fn menu_reflects_pause_set_elsewhere() {
        let store = Store::open_in_memory().unwrap();
        let mut tray = ClipTray::new(store, PathBuf::from(UI_BINARY));
        // The window paused recording through the same database.
        tray.store.set_paused(true).unwrap();

        tray.menu_about_to_show();

        assert!(tray.paused);
        let MenuItem::Checkmark(pause) = &tray.menu()[1] else {
            panic!("second item is the pause checkmark");
        };
        assert!(pause.checked);
    }
}
