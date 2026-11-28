//! `clip-ui`: the clipboard history window.
//!
//! It runs only while visible: Super+V (or the top bar icon) starts it, and it
//! exits when closed; copying keeps it open. Launching it while a window is open closes that window, so the
//! same shortcut toggles it. The daemon (`clipd`) owns recording.

mod format;

use std::cell::RefCell;
use std::io::Write;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use clip_core::Kind;
use clip_core::store::{self, Entry, EntrySummary, Filter, Store};
use image::ImageFormat;
use slint::{
    ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel,
};

slint::include_modules!();

/// Thumbnail size in the list, in physical pixels (2x the logical 40×28 box).
const THUMB_WIDTH: u32 = 80;
const THUMB_HEIGHT: u32 = 56;
/// Largest side of a decoded preview image; bigger images are scaled down.
const PREVIEW_MAX_SIDE: u32 = 1600;
/// Shown on the settings page; must match the limits in `clipd`.
const HISTORY_LIMITS: &str = "300 items · 30 images";

struct State {
    store: Store,
    filter: Filter,
    settings: bool,
    query: String,
    entries: Vec<EntrySummary>,
    previewed_id: Option<i64>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

fn filter_from_name(name: &str) -> Filter {
    match name {
        "pinned" => Filter::Pinned,
        other => Kind::parse(other).map_or(Filter::All, Filter::Kind),
    }
}

fn rgba_image(rgba: &[u8], width: u32, height: u32) -> Image {
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        rgba, width, height,
    ))
}

/// Cached list thumbnail, decoded and stored on first use.
/// Stored layout: width (u32 LE), height (u32 LE), RGBA pixels.
fn thumbnail(store: &Store, id: i64) -> Option<Image> {
    let cached = match store.thumbnail(id).ok().flatten() {
        Some(bytes) => bytes,
        None => {
            let png = store.get(id).ok()??.image_png?;
            let small = image::load_from_memory_with_format(&png, ImageFormat::Png)
                .ok()?
                .thumbnail(THUMB_WIDTH, THUMB_HEIGHT)
                .to_rgba8();
            let mut bytes = Vec::with_capacity(8 + small.as_raw().len());
            bytes.extend_from_slice(&small.width().to_le_bytes());
            bytes.extend_from_slice(&small.height().to_le_bytes());
            bytes.extend_from_slice(small.as_raw());
            let _ = store.set_thumbnail(id, &bytes);
            bytes
        }
    };
    let width = u32::from_le_bytes(cached.get(0..4)?.try_into().ok()?);
    let height = u32::from_le_bytes(cached.get(4..8)?.try_into().ok()?);
    let pixels = cached.get(8..)?;
    (pixels.len() == (width * height * 4) as usize).then(|| rgba_image(pixels, width, height))
}

fn preview_image(png: &[u8]) -> Option<Image> {
    let mut decoded = image::load_from_memory_with_format(png, ImageFormat::Png).ok()?;
    if decoded.width() > PREVIEW_MAX_SIDE || decoded.height() > PREVIEW_MAX_SIDE {
        decoded = decoded.thumbnail(PREVIEW_MAX_SIDE, PREVIEW_MAX_SIDE);
    }
    let rgba = decoded.to_rgba8();
    Some(rgba_image(rgba.as_raw(), rgba.width(), rgba.height()))
}

/// Hand the entry to `xclip`, which forks and keeps serving the clipboard
/// after this window exits. `clipd` then moves the entry to the top.
fn copy_to_clipboard(entry: &Entry) -> std::io::Result<()> {
    let (target, bytes): (&str, &[u8]) = match (&entry.text, &entry.image_png) {
        (Some(text), _) => ("UTF8_STRING", text.as_bytes()),
        (None, Some(png)) => ("image/png", png),
        (None, None) => return Ok(()),
    };
    let mut child = Command::new("xclip")
        .args(["-selection", "clipboard", "-t", target, "-i"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(bytes)?;
    }
    let status = child.wait()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("xclip exited with {status}")))
    }
}

fn show_preview(ui: &AppWindow, state: &mut State, index: i32) {
    let summary = usize::try_from(index)
        .ok()
        .and_then(|i| state.entries.get(i));
    let Some(entry) = summary.and_then(|s| state.store.get(s.id).ok().flatten()) else {
        state.previewed_id = None;
        ui.set_has_preview(false);
        ui.set_preview_label(SharedString::new());
        ui.set_preview_time(SharedString::new());
        ui.set_preview_size(SharedString::new());
        ui.set_preview_pinned(false);
        return;
    };
    let same_entry = state.previewed_id == Some(entry.id);
    state.previewed_id = Some(entry.id);
    ui.set_has_preview(true);
    ui.set_preview_kind(entry.kind.as_str().into());
    ui.set_preview_label(entry.kind.label().into());
    ui.set_preview_time(format::time_ago(now_ms(), entry.last_used_ms).into());
    ui.set_preview_size(format::size_label(entry.kind, entry.size).into());
    ui.set_preview_pinned(entry.pinned);
    if same_entry {
        return;
    }
    match (&entry.text, &entry.image_png) {
        (Some(text), _) => {
            ui.set_preview_text(format::preview_text(text).into());
            ui.set_preview_image(Image::default());
        }
        (None, Some(png)) => {
            ui.set_preview_text(SharedString::new());
            ui.set_preview_image(preview_image(png).unwrap_or_default());
        }
        (None, None) => {}
    }
}

/// Re-query the store and refresh list, counts and preview.
/// Keeps `keep_id` selected when it is still listed.
fn reload(ui: &AppWindow, state: &mut State, keep_id: Option<i64>) {
    if let Ok(counts) = state.store.counts() {
        ui.set_count_all(counts.all as i32);
        ui.set_count_text(counts.text as i32);
        ui.set_count_code(counts.code as i32);
        ui.set_count_link(counts.link as i32);
        ui.set_count_image(counts.image as i32);
        ui.set_count_pinned(counts.pinned as i32);
    }
    ui.set_paused(state.store.is_paused().unwrap_or(false));

    state.entries = state
        .store
        .list(state.filter, &state.query)
        .unwrap_or_default();
    let now = now_ms();
    let items: Vec<EntryItem> = state
        .entries
        .iter()
        .map(|e| {
            let thumb = (e.kind == Kind::Image)
                .then(|| thumbnail(&state.store, e.id))
                .flatten();
            EntryItem {
                id: e.id as i32,
                kind: e.kind.as_str().into(),
                title: e.title.as_str().into(),
                subtitle: format!(
                    "{} · {}",
                    e.kind.label(),
                    format::time_ago(now, e.last_used_ms)
                )
                .into(),
                pinned: e.pinned,
                has_thumb: thumb.is_some(),
                thumb: thumb.unwrap_or_default(),
            }
        })
        .collect();
    ui.set_entries(ModelRc::new(VecModel::from(items)));
    ui.set_status_message(
        if !state.query.is_empty() {
            "No matches"
        } else if state.filter == Filter::Pinned {
            "Pin items with ☆ to keep them here"
        } else {
            "Nothing here yet. Copy something and it will appear."
        }
        .into(),
    );

    let index = keep_id
        .and_then(|id| state.entries.iter().position(|e| e.id == id))
        .or_else(|| (!state.entries.is_empty()).then_some(0))
        .map_or(-1, |i| i as i32);
    ui.set_selected_index(index);
    show_preview(ui, state, index);
}

fn selected_id(ui: &AppWindow, state: &State) -> Option<i64> {
    let index = usize::try_from(ui.get_selected_index()).ok()?;
    state.entries.get(index).map(|e| e.id)
}

fn socket_path() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
        Some(dir) if dir.is_absolute() => dir.join("clipboard-history-ui.sock"),
        // No private runtime dir: use a per-user name in the shared temp dir.
        _ => {
            use std::os::unix::fs::MetadataExt;
            let uid = std::fs::metadata("/proc/self").map_or(0, |m| m.uid());
            std::env::temp_dir().join(format!("clipboard-history-ui-{uid}.sock"))
        }
    }
}

/// Make this the only window. Returns `false` when another window was open:
/// that window is told to close (Super+V toggles), and this process exits.
fn claim_single_instance() -> bool {
    let path = socket_path();
    if UnixStream::connect(&path).is_ok() {
        return false;
    }
    let _ = std::fs::remove_file(&path);
    // If binding fails we still run, only without the toggle behavior.
    if let Ok(listener) = UnixListener::bind(&path) {
        std::thread::spawn(move || {
            for _ in listener.incoming() {
                let _ = slint::invoke_from_event_loop(|| {
                    let _ = slint::quit_event_loop();
                });
            }
        });
    }
    true
}

fn display_path(path: &std::path::Path) -> String {
    let shown = path.display().to_string();
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && shown.starts_with(&home) => {
            format!("~{}", &shown[home.len()..])
        }
        _ => shown,
    }
}

/// How long a toast stays visible.
const TOAST_DURATION: std::time::Duration = std::time::Duration::from_millis(1500);

/// Show a short confirmation that hides itself.
fn show_toast(ui: &AppWindow, message: &str) {
    ui.set_toast(message.into());
    let weak = ui.as_weak();
    let shown: SharedString = message.into();
    slint::Timer::single_shot(TOAST_DURATION, move || {
        // A newer toast keeps its own timer.
        if let Some(ui) = weak.upgrade().filter(|ui| ui.get_toast() == shown) {
            ui.set_toast(SharedString::new());
        }
    });
}

/// Puts an entry on the system clipboard.
type CopyFn = Box<dyn Fn(&Entry) -> std::io::Result<()>>;

/// Side effects the window triggers, injectable so tests never touch the
/// real clipboard or quit the event loop.
struct Actions {
    copy: CopyFn,
    close: Rc<dyn Fn()>,
}

impl Actions {
    fn system() -> Actions {
        Actions {
            copy: Box::new(copy_to_clipboard),
            close: Rc::new(|| {
                let _ = slint::quit_event_loop();
            }),
        }
    }
}

/// Create the window, load the history and connect every callback.
fn build(
    store: Store,
    data_dir: &str,
    actions: Actions,
) -> Result<AppWindow, slint::PlatformError> {
    let ui = AppWindow::new()?;
    ui.set_data_path(data_dir.into());
    ui.set_history_limits(HISTORY_LIMITS.into());

    let state = Rc::new(RefCell::new(State {
        store,
        filter: Filter::All,
        settings: false,
        query: String::new(),
        entries: Vec::new(),
        previewed_id: None,
    }));
    reload(&ui, &mut state.borrow_mut(), None);

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_search_edited(move |text| {
        let ui = weak.unwrap();
        let mut state = st.borrow_mut();
        state.query = text.to_string();
        reload(&ui, &mut state, None);
        ui.invoke_reset_scroll();
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_filter_selected(move |name| {
        let ui = weak.unwrap();
        let mut state = st.borrow_mut();
        ui.set_filter(name.clone());
        state.settings = name == "settings";
        if !state.settings {
            state.filter = filter_from_name(&name);
            reload(&ui, &mut state, None);
            ui.invoke_reset_scroll();
        }
        ui.invoke_focus_search();
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_selection_changed(move |index| {
        show_preview(&weak.unwrap(), &mut st.borrow_mut(), index);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_toggle_pin(move |id| {
        let ui = weak.unwrap();
        let mut state = st.borrow_mut();
        let id = i64::from(id);
        let pinned = state
            .entries
            .iter()
            .find(|e| e.id == id)
            .is_some_and(|e| e.pinned);
        let keep = selected_id(&ui, &state);
        if state.store.set_pinned(id, !pinned).is_ok() {
            state.previewed_id = None;
            reload(&ui, &mut state, keep);
        }
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_delete_entry(move |id| {
        let ui = weak.unwrap();
        let mut state = st.borrow_mut();
        let index = ui.get_selected_index().max(0) as usize;
        if state.store.delete(i64::from(id)).is_ok() {
            let next = state
                .entries
                .get(index + 1)
                .or_else(|| index.checked_sub(1).and_then(|i| state.entries.get(i)));
            let keep = next.map(|e| e.id);
            reload(&ui, &mut state, keep);
        }
    });

    let weak = ui.as_weak();
    let st = state.clone();
    let Actions { copy, close } = actions;
    ui.on_copy_entry(move |id| {
        let ui = weak.unwrap();
        let mut state = st.borrow_mut();
        let Some(entry) = state.store.get(i64::from(id)).ok().flatten() else {
            return;
        };
        // The window stays open: confirm, and move the entry to the top the
        // way clipd will record it.
        let message = match copy(&entry) {
            Ok(()) => {
                let _ = state.store.touch(entry.id, now_ms());
                reload(&ui, &mut state, Some(entry.id));
                ui.invoke_reset_scroll();
                "Copied to clipboard"
            }
            Err(err) => {
                eprintln!("clip-ui: copy failed (is xclip installed?): {err}");
                "Copy failed: is xclip installed?"
            }
        };
        show_toast(&ui, message);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_toggle_pause(move || {
        let ui = weak.unwrap();
        let state = st.borrow();
        let paused = !state.store.is_paused().unwrap_or(false);
        if state.store.set_paused(paused).is_ok() {
            ui.set_paused(paused);
        }
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_clear_history(move || {
        let ui = weak.unwrap();
        let mut state = st.borrow_mut();
        if state.store.clear_unpinned().is_ok() {
            reload(&ui, &mut state, None);
        }
    });

    ui.on_close_window(move || close());

    let weak = ui.as_weak();
    ui.on_minimize_window(move || weak.unwrap().window().set_minimized(true));

    let weak = ui.as_weak();
    ui.on_toggle_maximize(move || {
        let ui = weak.unwrap();
        let window = ui.window();
        window.set_maximized(!window.is_maximized());
    });

    ui.invoke_focus_search();
    Ok(ui)
}

fn main() -> ExitCode {
    if !claim_single_instance() {
        return ExitCode::SUCCESS;
    }
    let path = store::default_path();
    let store = match Store::open(&path) {
        Ok(store) => store,
        Err(err) => {
            eprintln!("clip-ui: cannot open {}: {err}", path.display());
            return ExitCode::FAILURE;
        }
    };

    let _ = slint::set_xdg_app_id("clipboard-history");
    let ui = match build(
        store,
        &display_path(path.parent().unwrap_or(&path)),
        Actions::system(),
    ) {
        Ok(ui) => ui,
        Err(err) => {
            eprintln!("clip-ui: cannot create window: {err}");
            return ExitCode::FAILURE;
        }
    };
    let result = ui.run();
    let _ = std::fs::remove_file(socket_path());
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("clip-ui: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;
    use slint::platform::{Key, WindowEvent};

    fn press(ui: &AppWindow, text: SharedString) {
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
        slint::platform::update_timers_and_animations();
    }

    fn key(ui: &AppWindow, key: Key) {
        press(ui, key.into());
    }

    fn type_text(ui: &AppWindow, text: &str) {
        for c in text.chars() {
            press(ui, c.to_string().into());
        }
    }

    fn titles(ui: &AppWindow) -> Vec<String> {
        ui.get_entries()
            .iter()
            .map(|e| e.title.to_string())
            .collect()
    }

    /// One test drives the whole window: the Slint testing platform is
    /// process-wide, so separate UI tests would race on it.
    #[test]
    fn window_behaviour() {
        i_slint_backend_testing::init_no_event_loop();
        let store = Store::open_in_memory().unwrap();
        store.add_text("Quarterly report", 1_000).unwrap();
        store.add_text("https://example.com", 2_000).unwrap();
        store.add_text("fn main() {}", 3_000).unwrap();
        store.add_text("hello world", 4_000).unwrap();
        let copied: Rc<RefCell<Vec<i64>>> = Rc::default();
        let closed = Rc::new(std::cell::Cell::new(false));
        let actions = Actions {
            copy: Box::new({
                let copied = copied.clone();
                move |entry: &Entry| {
                    copied.borrow_mut().push(entry.id);
                    Ok(())
                }
            }),
            close: Rc::new({
                let closed = closed.clone();
                move || closed.set(true)
            }),
        };
        let ui = build(store, "~/data", actions).unwrap();
        ui.show().unwrap();

        // Newest first, first row selected and previewed.
        assert_eq!(
            titles(&ui),
            [
                "hello world",
                "fn main() {}",
                "https://example.com",
                "Quarterly report"
            ]
        );
        assert_eq!(ui.get_selected_index(), 0);
        assert_eq!(ui.get_count_all(), 4);
        assert_eq!(ui.get_preview_text(), "hello world");

        // Arrow keys move the selection and stop at the ends.
        key(&ui, Key::DownArrow);
        key(&ui, Key::DownArrow);
        assert_eq!(ui.get_selected_index(), 2);
        assert_eq!(ui.get_preview_label(), "Link");
        key(&ui, Key::DownArrow);
        key(&ui, Key::DownArrow);
        assert_eq!(ui.get_selected_index(), 3);
        key(&ui, Key::UpArrow);
        assert_eq!(ui.get_selected_index(), 2);

        // Typing goes to the search box and filters the list.
        type_text(&ui, "report");
        assert_eq!(titles(&ui), ["Quarterly report"]);
        assert_eq!(ui.get_selected_index(), 0);
        for _ in 0.."report".len() {
            key(&ui, Key::Backspace);
        }
        assert_eq!(titles(&ui).len(), 4);

        // Sidebar filters.
        ui.invoke_filter_selected("code".into());
        assert_eq!(titles(&ui), ["fn main() {}"]);
        ui.invoke_filter_selected("all".into());

        // Pinning updates the Pinned filter and its count.
        let id = ui.get_entries().row_data(1).unwrap().id;
        ui.invoke_toggle_pin(id);
        assert_eq!(ui.get_count_pinned(), 1);
        ui.invoke_filter_selected("pinned".into());
        assert_eq!(titles(&ui), ["fn main() {}"]);
        ui.invoke_filter_selected("all".into());

        // Delete removes the selected entry (only when the search box is empty).
        assert_eq!(ui.get_selected_index(), 0);
        key(&ui, Key::Delete);
        assert_eq!(
            titles(&ui),
            ["fn main() {}", "https://example.com", "Quarterly report"]
        );
        assert_eq!(ui.get_count_all(), 3);

        // Enter copies the selected entry, keeps the window open, confirms it
        // and moves the entry to the top.
        key(&ui, Key::DownArrow);
        let copied_title = titles(&ui)[1].clone();
        let copied_id = ui.get_entries().row_data(1).unwrap().id;
        key(&ui, Key::Return);
        assert_eq!(*copied.borrow(), [i64::from(copied_id)]);
        assert!(!closed.get(), "copying must not close the window");
        assert_eq!(ui.get_toast(), "Copied to clipboard");
        assert_eq!(titles(&ui)[0], copied_title);
        assert_eq!(ui.get_selected_index(), 0);

        // Esc closes the window.
        key(&ui, Key::Escape);
        assert!(closed.get());

        // Pause toggles the stored flag.
        ui.invoke_toggle_pause();
        assert!(ui.get_paused());

        // Clearing keeps pinned entries only.
        ui.invoke_clear_history();
        assert_eq!(titles(&ui), ["fn main() {}"]);
    }

    #[test]
    fn sidebar_names_map_to_filters() {
        assert_eq!(filter_from_name("all"), Filter::All);
        assert_eq!(filter_from_name("pinned"), Filter::Pinned);
        assert_eq!(filter_from_name("code"), Filter::Kind(Kind::Code));
        assert_eq!(filter_from_name("image"), Filter::Kind(Kind::Image));
        assert_eq!(filter_from_name("unknown"), Filter::All);
    }
}
