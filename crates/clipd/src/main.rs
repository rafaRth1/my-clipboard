//! `clipd`: clipboard history daemon.
//!
//! GNOME on Wayland does not let ordinary Wayland clients watch the clipboard,
//! but Mutter mirrors it to XWayland. The daemon is therefore a tiny X11
//! client: XFixes tells it when the CLIPBOARD owner changes, then it reads the
//! content (text or PNG) and stores it. It blocks on the X socket while idle.

mod tray;

use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use clip_core::store::{self, Store};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, Property, SelectionNotifyEvent,
    Timestamp, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        CLIPBOARD,
        TARGETS,
        INCR,
        UTF8_STRING,
        TEXT_PLAIN_UTF8: b"text/plain;charset=utf-8",
        TEXT_PLAIN: b"text/plain",
        IMAGE_PNG: b"image/png",
        PASSWORD_HINT: b"x-kde-passwordManagerHint",
        CLIPD_DATA0,
        CLIPD_DATA1,
        CLIPD_DATA2,
        CLIPD_DATA3,
    }
}

/// Unpinned entries kept in history.
const MAX_ENTRIES: i64 = 300;
/// Unpinned images kept in history (they are the large rows).
const MAX_IMAGES: i64 = 30;
/// Content larger than this is not recorded.
const MAX_BYTES: usize = 32 * 1024 * 1024;
/// How long to wait for the clipboard owner to answer.
const READ_TIMEOUT: Duration = Duration::from_secs(3);

type BoxError = Box<dyn std::error::Error>;

/// What the daemon reads for one clipboard change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pick {
    Text(Atom),
    Png,
    Skip,
}

/// Choose which representation to record. Text wins over images (office apps
/// offer both); password managers mark their copies and are never recorded.
fn choose_target(targets: &[Atom], atoms: &Atoms) -> Pick {
    if targets.contains(&atoms.PASSWORD_HINT) {
        return Pick::Skip;
    }
    let text_targets = [
        atoms.UTF8_STRING,
        atoms.TEXT_PLAIN_UTF8,
        atoms.TEXT_PLAIN,
        AtomEnum::STRING.into(),
    ];
    if let Some(&target) = text_targets.iter().find(|t| targets.contains(t)) {
        Pick::Text(target)
    } else if targets.contains(&atoms.IMAGE_PNG) {
        Pick::Png
    } else {
        Pick::Skip
    }
}

/// True when `ev` answers our request for `target` into `prop`. Late replies
/// to abandoned requests use another target or property and are ignored.
fn is_reply(
    ev: &SelectionNotifyEvent,
    window: Window,
    clipboard: Atom,
    target: Atom,
    prop: Atom,
) -> bool {
    ev.requestor == window
        && ev.selection == clipboard
        && ev.target == target
        && (ev.property == prop || ev.property == x11rb::NONE)
}

struct Watcher {
    conn: RustConnection,
    window: Window,
    atoms: Atoms,
    /// Set when another owner change arrives while a read is in progress.
    changed_again: bool,
    /// Index of the property used for the next transfer. It moves on after an
    /// abandoned transfer so late data never lands in a fresh read.
    prop_slot: usize,
}

impl Watcher {
    fn connect() -> Result<Watcher, BoxError> {
        let (conn, screen_num) = x11rb::connect(None)?;
        let root = conn.setup().roots[screen_num].root;
        let window = conn.generate_id()?;
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?;
        let atoms = Atoms::new(&conn)?.reply()?;
        conn.xfixes_query_version(5, 0)?.reply()?;
        conn.xfixes_select_selection_input(
            window,
            atoms.CLIPBOARD,
            SelectionEventMask::SET_SELECTION_OWNER,
        )?;
        conn.flush()?;
        Ok(Watcher {
            conn,
            window,
            atoms,
            changed_again: false,
            prop_slot: 0,
        })
    }

    fn data_prop(&self) -> Atom {
        let a = &self.atoms;
        [a.CLIPD_DATA0, a.CLIPD_DATA1, a.CLIPD_DATA2, a.CLIPD_DATA3][self.prop_slot]
    }

    /// Give up on a transfer: drop its property and use another one next time.
    fn abandon(&mut self, prop: Atom) -> Result<Option<Vec<u8>>, BoxError> {
        self.conn.delete_property(self.window, prop)?;
        self.conn.flush()?;
        self.prop_slot = (self.prop_slot + 1) % 4;
        Ok(None)
    }

    /// Ask the owner to convert CLIPBOARD to `target` and return the bytes.
    fn read(&mut self, target: Atom, time: Timestamp) -> Result<Option<Vec<u8>>, BoxError> {
        let prop = self.data_prop();
        let clipboard = self.atoms.CLIPBOARD;
        self.conn
            .convert_selection(self.window, clipboard, target, prop, time)?;
        self.conn.flush()?;

        let deadline = Instant::now() + READ_TIMEOUT;
        loop {
            match self.next_event(deadline)? {
                None => return self.abandon(prop),
                Some(Event::SelectionNotify(ev))
                    if is_reply(&ev, self.window, clipboard, target, prop) =>
                {
                    if ev.property == x11rb::NONE {
                        return Ok(None);
                    }
                    break;
                }
                Some(_) => {}
            }
        }

        let reply = self
            .conn
            .get_property(true, self.window, prop, AtomEnum::ANY, 0, u32::MAX / 4)?
            .reply()?;
        if reply.type_ != self.atoms.INCR {
            return Ok(Some(reply.value));
        }
        self.read_incremental(prop, deadline)
    }

    /// INCR protocol: the owner sends chunks; an empty chunk ends the transfer.
    fn read_incremental(
        &mut self,
        prop: Atom,
        mut deadline: Instant,
    ) -> Result<Option<Vec<u8>>, BoxError> {
        self.conn.flush()?;
        let mut data = Vec::new();
        loop {
            match self.next_event(deadline)? {
                None => return self.abandon(prop),
                Some(Event::PropertyNotify(ev))
                    if ev.window == self.window
                        && ev.atom == prop
                        && ev.state == Property::NEW_VALUE =>
                {
                    let chunk = self
                        .conn
                        .get_property(true, self.window, prop, AtomEnum::ANY, 0, u32::MAX / 4)?
                        .reply()?;
                    self.conn.flush()?;
                    if chunk.value.is_empty() {
                        return Ok(Some(data));
                    }
                    data.extend_from_slice(&chunk.value);
                    if data.len() > MAX_BYTES {
                        return self.abandon(prop);
                    }
                    deadline = Instant::now() + READ_TIMEOUT;
                }
                Some(_) => {}
            }
        }
    }

    /// Next event before `deadline`. Owner changes seen meanwhile are remembered.
    fn next_event(&mut self, deadline: Instant) -> Result<Option<Event>, BoxError> {
        use std::os::fd::AsRawFd;
        loop {
            if let Some(event) = self.conn.poll_for_event()? {
                if matches!(event, Event::XfixesSelectionNotify(_)) {
                    self.changed_again = true;
                    continue;
                }
                return Ok(Some(event));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            // Block until the X socket is readable instead of busy-waiting.
            let mut fd = libc::pollfd {
                fd: self.conn.stream().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let timeout_ms = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
            // SAFETY: `fd` is a valid pollfd for the duration of the call.
            if unsafe { libc::poll(&mut fd, 1, timeout_ms) } < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() != std::io::ErrorKind::Interrupted {
                    return Err(err.into());
                }
            }
        }
    }

    fn targets(&mut self, time: Timestamp) -> Result<Vec<Atom>, BoxError> {
        let Some(bytes) = self.read(self.atoms.TARGETS, time)? else {
            return Ok(Vec::new());
        };
        Ok(bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]]))
            .collect())
    }

    /// Read the current clipboard and store it.
    fn capture(&mut self, store: &Store, time: Timestamp) -> Result<(), BoxError> {
        let targets = self.targets(time)?;
        let pick = choose_target(&targets, &self.atoms);
        debug(|| format!("targets={} pick={pick:?}", self.target_names(&targets)));
        let target = match pick {
            Pick::Skip => return Ok(()),
            Pick::Text(atom) => atom,
            Pick::Png => self.atoms.IMAGE_PNG,
        };
        let Some(bytes) = self.read(target, time)? else {
            return Ok(());
        };
        if bytes.len() > MAX_BYTES {
            return Ok(());
        }
        let now = now_ms();
        match pick {
            Pick::Text(atom) if atom == u32::from(AtomEnum::STRING) => {
                // STRING is Latin-1: every byte maps to the same code point.
                let text: String = bytes.iter().map(|&b| char::from(b)).collect();
                store.add_text(&text, now)?;
            }
            Pick::Text(_) => {
                store.add_text(&String::from_utf8_lossy(&bytes), now)?;
            }
            Pick::Png => {
                store.add_image(&bytes, now)?;
            }
            Pick::Skip => {}
        }
        store.prune(MAX_ENTRIES, MAX_IMAGES)?;
        Ok(())
    }

    fn run(&mut self, store: &Store) -> Result<(), BoxError> {
        loop {
            let event = self.conn.wait_for_event()?;
            let Event::XfixesSelectionNotify(ev) = event else {
                continue;
            };
            debug(|| {
                format!(
                    "owner changed: owner={} time={}",
                    ev.owner, ev.selection_timestamp
                )
            });
            let mut time = ev.selection_timestamp;
            let mut owner = ev.owner;
            loop {
                self.changed_again = false;
                if owner != x11rb::NONE
                    && !store.is_paused()?
                    && let Err(err) = self.capture(store, time)
                {
                    eprintln!("clipd: could not read clipboard: {err}");
                }
                if !self.changed_again {
                    break;
                }
                // The owner changed during the read: capture the newest content.
                time = x11rb::CURRENT_TIME;
                owner = self
                    .conn
                    .get_selection_owner(self.atoms.CLIPBOARD)?
                    .reply()?
                    .owner;
            }
        }
    }
}

impl Watcher {
    fn target_names(&self, targets: &[Atom]) -> String {
        let names: Vec<String> = targets
            .iter()
            .filter_map(|&atom| self.conn.get_atom_name(atom).ok()?.reply().ok())
            .map(|reply| String::from_utf8_lossy(&reply.name).into_owned())
            .collect();
        names.join(",")
    }
}

/// Log to stderr when `CLIPD_DEBUG` is set.
fn debug(message: impl FnOnce() -> String) {
    if std::env::var_os("CLIPD_DEBUG").is_some() {
        eprintln!("clipd: {}", message());
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

/// Show the top bar icon on its own thread. Returns `None` when no tray host
/// (StatusNotifierWatcher) is available.
fn start_tray(db: &std::path::Path) -> Option<ksni::blocking::Handle<tray::ClipTray>> {
    use ksni::blocking::TrayMethods;
    let store = Store::open(db).ok()?;
    let exe = std::env::current_exe().unwrap_or_default();
    match tray::ClipTray::new(store, tray::ui_path_next_to(&exe)).spawn() {
        Ok(handle) => Some(handle),
        Err(err) => {
            eprintln!("clipd: no top bar icon: {err}");
            None
        }
    }
}

fn main() -> ExitCode {
    let path = store::default_path();
    let store = match Store::open(&path) {
        Ok(store) => store,
        Err(err) => {
            eprintln!("clipd: cannot open {}: {err}", path.display());
            return ExitCode::FAILURE;
        }
    };
    // The top bar icon is optional: without a tray host the daemon still records.
    let _tray = start_tray(&path);
    let result = Watcher::connect().and_then(|mut watcher| watcher.run(&store));
    if let Err(err) = result {
        eprintln!("clipd: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atoms() -> Atoms {
        Atoms {
            CLIPBOARD: 100,
            TARGETS: 101,
            INCR: 102,
            UTF8_STRING: 103,
            TEXT_PLAIN_UTF8: 104,
            TEXT_PLAIN: 105,
            IMAGE_PNG: 106,
            PASSWORD_HINT: 107,
            CLIPD_DATA0: 108,
            CLIPD_DATA1: 109,
            CLIPD_DATA2: 110,
            CLIPD_DATA3: 111,
        }
    }

    fn reply(selection: Atom, target: Atom, property: Atom) -> SelectionNotifyEvent {
        SelectionNotifyEvent {
            requestor: 7,
            selection,
            target,
            property,
            ..Default::default()
        }
    }

    #[test]
    fn matching_reply_is_accepted() {
        let a = atoms();
        let ev = reply(a.CLIPBOARD, a.TARGETS, a.CLIPD_DATA0);
        assert!(is_reply(&ev, 7, a.CLIPBOARD, a.TARGETS, a.CLIPD_DATA0));
    }

    #[test]
    fn refusal_for_our_request_is_accepted() {
        let a = atoms();
        let ev = reply(a.CLIPBOARD, a.UTF8_STRING, x11rb::NONE);
        assert!(is_reply(&ev, 7, a.CLIPBOARD, a.UTF8_STRING, a.CLIPD_DATA1));
    }

    #[test]
    fn late_reply_for_another_target_is_ignored() {
        let a = atoms();
        // A slow owner answers an earlier TARGETS request while we wait for text.
        let ev = reply(a.CLIPBOARD, a.TARGETS, a.CLIPD_DATA0);
        assert!(!is_reply(&ev, 7, a.CLIPBOARD, a.UTF8_STRING, a.CLIPD_DATA0));
    }

    #[test]
    fn late_reply_into_abandoned_property_is_ignored() {
        let a = atoms();
        let ev = reply(a.CLIPBOARD, a.TARGETS, a.CLIPD_DATA0);
        assert!(!is_reply(&ev, 7, a.CLIPBOARD, a.TARGETS, a.CLIPD_DATA1));
    }

    #[test]
    fn reply_for_other_window_or_selection_is_ignored() {
        let a = atoms();
        let ev = reply(a.CLIPBOARD, a.TARGETS, a.CLIPD_DATA0);
        assert!(!is_reply(&ev, 8, a.CLIPBOARD, a.TARGETS, a.CLIPD_DATA0));
        let primary = reply(AtomEnum::PRIMARY.into(), a.TARGETS, a.CLIPD_DATA0);
        assert!(!is_reply(
            &primary,
            7,
            a.CLIPBOARD,
            a.TARGETS,
            a.CLIPD_DATA0
        ));
    }

    #[test]
    fn text_is_preferred_over_image() {
        let a = atoms();
        assert_eq!(
            choose_target(&[a.IMAGE_PNG, a.UTF8_STRING], &a),
            Pick::Text(a.UTF8_STRING)
        );
    }

    #[test]
    fn utf8_is_preferred_over_latin1_string() {
        let a = atoms();
        let string: Atom = AtomEnum::STRING.into();
        assert_eq!(
            choose_target(&[string, a.TEXT_PLAIN_UTF8], &a),
            Pick::Text(a.TEXT_PLAIN_UTF8)
        );
        assert_eq!(choose_target(&[string], &a), Pick::Text(string));
    }

    #[test]
    fn image_only_picks_png() {
        let a = atoms();
        assert_eq!(choose_target(&[a.TARGETS, a.IMAGE_PNG], &a), Pick::Png);
    }

    #[test]
    fn password_manager_copies_are_skipped() {
        let a = atoms();
        assert_eq!(
            choose_target(&[a.UTF8_STRING, a.PASSWORD_HINT], &a),
            Pick::Skip
        );
    }

    #[test]
    fn unknown_targets_are_skipped() {
        let a = atoms();
        assert_eq!(choose_target(&[a.TARGETS, 999], &a), Pick::Skip);
        assert_eq!(choose_target(&[], &a), Pick::Skip);
    }
}
