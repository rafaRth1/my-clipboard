//! SQLite-backed clipboard history shared by the daemon and the UI.
//!
//! Both processes open the same database file. WAL mode plus a busy timeout
//! lets the daemon insert while the UI reads or pins entries.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, params};

use crate::kind::{Kind, classify_text};

pub type Result<T> = rusqlite::Result<T>;

/// Which entries a listing shows (sidebar selection).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    All,
    Kind(Kind),
    Pinned,
}

/// Lightweight row for the list view. Never carries image bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct EntrySummary {
    pub id: i64,
    pub kind: Kind,
    /// First non-empty line of text, or "Image W×H".
    pub title: String,
    pub pinned: bool,
    pub last_used_ms: i64,
    /// Character count of text, or byte size of an image.
    pub size: i64,
}

/// Full entry for the preview pane and for copying.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: i64,
    pub kind: Kind,
    pub text: Option<String>,
    pub image_png: Option<Vec<u8>>,
    pub pinned: bool,
    pub last_used_ms: i64,
    pub size: i64,
}

/// Per-category counts for the sidebar badges.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub all: i64,
    pub text: i64,
    pub code: i64,
    pub link: i64,
    pub image: i64,
    pub pinned: i64,
}

pub struct Store {
    conn: Connection,
}

/// Default database location: `$XDG_DATA_HOME/clipboard-history/history.db`.
pub fn default_path() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default();
            home.join(".local/share")
        });
    base.join("clipboard-history").join("history.db")
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS entries (
    id           INTEGER PRIMARY KEY,
    kind         TEXT    NOT NULL,
    hash         INTEGER NOT NULL UNIQUE,
    text         TEXT,
    image        BLOB,
    thumb        BLOB,
    title        TEXT    NOT NULL,
    size         INTEGER NOT NULL,
    pinned       INTEGER NOT NULL DEFAULT 0,
    created_ms   INTEGER NOT NULL,
    last_used_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS entries_last_used ON entries (last_used_ms DESC);
CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
";

/// Longest title kept for the list view, in characters.
const TITLE_MAX_CHARS: usize = 200;
/// Most rows a listing returns.
const LIST_LIMIT: i64 = 500;

impl Store {
    /// Open (or create) the database. The parent directory is kept at mode
    /// 0700, even if it already existed, because clipboard history can
    /// contain secrets.
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(dir) = path.parent() {
            use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
            // Errors surface from Connection::open below.
            let _ = std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir);
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(2))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        Store::init(conn)
    }

    pub fn open_in_memory() -> Result<Store> {
        Store::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Store> {
        conn.execute_batch(SCHEMA)?;
        Ok(Store { conn })
    }

    /// Record copied text. Returns `None` for blank text. Copying text that is
    /// already stored moves it to the top instead of duplicating it.
    pub fn add_text(&self, text: &str, now_ms: i64) -> Result<Option<i64>> {
        let Some(title) = text.lines().map(str::trim).find(|l| !l.is_empty()) else {
            return Ok(None);
        };
        let title: String = title.chars().take(TITLE_MAX_CHARS).collect();
        let kind = classify_text(text);
        let size = text.chars().count() as i64;
        self.upsert(
            kind,
            fnv1a(b"text", text.as_bytes()),
            Some(text),
            None,
            &title,
            size,
            now_ms,
        )
        .map(Some)
    }

    /// Record a copied PNG image. Returns `None` when the bytes are not a PNG.
    pub fn add_image(&self, png: &[u8], now_ms: i64) -> Result<Option<i64>> {
        let Some((width, height)) = png_dimensions(png) else {
            return Ok(None);
        };
        let title = format!("Image {width}×{height}");
        let hash = fnv1a(b"image", png);
        self.upsert(
            Kind::Image,
            hash,
            None,
            Some(png),
            &title,
            png.len() as i64,
            now_ms,
        )
        .map(Some)
    }

    #[allow(clippy::too_many_arguments)]
    fn upsert(
        &self,
        kind: Kind,
        hash: i64,
        text: Option<&str>,
        image: Option<&[u8]>,
        title: &str,
        size: i64,
        now_ms: i64,
    ) -> Result<i64> {
        self.conn.query_row(
            "INSERT INTO entries (kind, hash, text, image, title, size, created_ms, last_used_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
             ON CONFLICT (hash) DO UPDATE SET last_used_ms = excluded.last_used_ms
             RETURNING id",
            params![kind.as_str(), hash, text, image, title, size, now_ms],
            |row| row.get(0),
        )
    }

    /// Entries for the list view, most recently used first. `query` matches
    /// literally (no wildcards) and case-insensitively for ASCII.
    pub fn list(&self, filter: Filter, query: &str) -> Result<Vec<EntrySummary>> {
        let (filter_sql, kind_param) = match filter {
            Filter::All => ("1", ""),
            Filter::Kind(kind) => ("kind = ?2", kind.as_str()),
            Filter::Pinned => ("pinned = 1", ""),
        };
        let sql = format!(
            "SELECT id, kind, title, pinned, last_used_ms, size FROM entries
             WHERE {filter_sql} AND (?1 = '' OR text LIKE ?3 ESCAPE '\\' OR title LIKE ?3 ESCAPE '\\')
             ORDER BY last_used_ms DESC, id DESC LIMIT {LIST_LIMIT}"
        );
        let pattern = format!("%{}%", escape_like(query));
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![query, kind_param, pattern], |row| {
            let kind: String = row.get(1)?;
            Ok(EntrySummary {
                id: row.get(0)?,
                kind: Kind::parse(&kind).unwrap_or(Kind::Text),
                title: row.get(2)?,
                pinned: row.get(3)?,
                last_used_ms: row.get(4)?,
                size: row.get(5)?,
            })
        })?;
        rows.collect()
    }

    pub fn get(&self, id: i64) -> Result<Option<Entry>> {
        self.conn
            .query_row(
                "SELECT id, kind, text, image, pinned, last_used_ms, size FROM entries WHERE id = ?1",
                [id],
                |row| {
                    let kind: String = row.get(1)?;
                    Ok(Entry {
                        id: row.get(0)?,
                        kind: Kind::parse(&kind).unwrap_or(Kind::Text),
                        text: row.get(2)?,
                        image_png: row.get(3)?,
                        pinned: row.get(4)?,
                        last_used_ms: row.get(5)?,
                        size: row.get(6)?,
                    })
                },
            )
            .optional()
    }

    pub fn counts(&self) -> Result<Counts> {
        self.conn.query_row(
            "SELECT count(*),
                    coalesce(sum(kind = 'text'), 0), coalesce(sum(kind = 'code'), 0),
                    coalesce(sum(kind = 'link'), 0), coalesce(sum(kind = 'image'), 0),
                    coalesce(sum(pinned), 0)
             FROM entries",
            [],
            |row| {
                Ok(Counts {
                    all: row.get(0)?,
                    text: row.get(1)?,
                    code: row.get(2)?,
                    link: row.get(3)?,
                    image: row.get(4)?,
                    pinned: row.get(5)?,
                })
            },
        )
    }

    pub fn set_pinned(&self, id: i64, pinned: bool) -> Result<()> {
        self.conn
            .execute(
                "UPDATE entries SET pinned = ?2 WHERE id = ?1",
                params![id, pinned],
            )
            .map(drop)
    }

    /// Mark an entry as just used, moving it to the top of the history.
    pub fn touch(&self, id: i64, now_ms: i64) -> Result<()> {
        self.conn
            .execute(
                "UPDATE entries SET last_used_ms = ?2 WHERE id = ?1",
                params![id, now_ms],
            )
            .map(drop)
    }

    pub fn delete(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM entries WHERE id = ?1", [id])
            .map(drop)
    }

    pub fn is_paused(&self) -> Result<bool> {
        let value: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'paused'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(value.as_deref() == Some("1"))
    }

    pub fn set_paused(&self, paused: bool) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO settings (key, value) VALUES ('paused', ?1)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                [if paused { "1" } else { "0" }],
            )
            .map(drop)
    }

    /// Cached list thumbnail (opaque bytes produced by the UI).
    pub fn thumbnail(&self, id: i64) -> Result<Option<Vec<u8>>> {
        self.conn
            .query_row("SELECT thumb FROM entries WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()
            .map(Option::flatten)
    }

    pub fn set_thumbnail(&self, id: i64, thumb: &[u8]) -> Result<()> {
        self.conn
            .execute(
                "UPDATE entries SET thumb = ?2 WHERE id = ?1",
                params![id, thumb],
            )
            .map(drop)
    }

    /// Remove every unpinned entry.
    pub fn clear_unpinned(&self) -> Result<()> {
        self.conn
            .execute("DELETE FROM entries WHERE pinned = 0", [])
            .map(drop)
    }

    /// Keep at most `max_entries` unpinned entries, of which at most
    /// `max_images` are images. Pinned entries never count and are never removed.
    pub fn prune(&self, max_entries: i64, max_images: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM entries WHERE pinned = 0 AND kind = 'image' AND id NOT IN (
                 SELECT id FROM entries WHERE pinned = 0 AND kind = 'image'
                 ORDER BY last_used_ms DESC, id DESC LIMIT ?1)",
            [max_images],
        )?;
        self.conn.execute(
            "DELETE FROM entries WHERE pinned = 0 AND id NOT IN (
                 SELECT id FROM entries WHERE pinned = 0
                 ORDER BY last_used_ms DESC, id DESC LIMIT ?1)",
            [max_entries],
        )?;
        Ok(())
    }
}

/// Stable 64-bit FNV-1a hash of `tag` followed by `bytes`, used for dedupe.
fn fnv1a(tag: &[u8], bytes: &[u8]) -> i64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in tag.iter().chain([0u8].iter()).chain(bytes) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash as i64
}

/// Width and height from a PNG IHDR chunk, or `None` if not a PNG.
fn png_dimensions(png: &[u8]) -> Option<(u32, u32)> {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    if png.len() < 24 || png[..8] != SIGNATURE || &png[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes(png[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(png[20..24].try_into().ok()?);
    Some((width, height))
}

fn escape_like(query: &str) -> String {
    let mut escaped = String::with_capacity(query.len());
    for c in query.chars() {
        if matches!(c, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_header(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes
    }

    #[test]
    fn added_text_is_listed_newest_first_with_kind() {
        let store = Store::open_in_memory().unwrap();
        store.add_text("hello world", 1_000).unwrap();
        store.add_text("https://example.com", 2_000).unwrap();
        store.add_text("fn main() {}", 3_000).unwrap();

        let items = store.list(Filter::All, "").unwrap();
        let kinds: Vec<Kind> = items.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, vec![Kind::Code, Kind::Link, Kind::Text]);
        assert_eq!(items[2].title, "hello world");
        assert_eq!(items[2].size, 11);
    }

    #[test]
    fn copying_same_text_again_moves_it_to_top_without_duplicate() {
        let store = Store::open_in_memory().unwrap();
        let first = store.add_text("alpha", 1_000).unwrap();
        store.add_text("beta", 2_000).unwrap();
        let again = store.add_text("alpha", 3_000).unwrap();

        assert_eq!(first, again);
        let items = store.list(Filter::All, "").unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "alpha");
        assert_eq!(items[0].last_used_ms, 3_000);
    }

    #[test]
    fn blank_text_is_ignored() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(store.add_text("   \n\t", 1_000).unwrap(), None);
        assert!(store.list(Filter::All, "").unwrap().is_empty());
    }

    #[test]
    fn title_is_first_non_empty_line() {
        let store = Store::open_in_memory().unwrap();
        store.add_text("\n\n  first line  \nsecond", 1_000).unwrap();
        assert_eq!(store.list(Filter::All, "").unwrap()[0].title, "first line");
    }

    #[test]
    fn image_is_stored_with_dimensions_in_title() {
        let store = Store::open_in_memory().unwrap();
        let png = png_header(1920, 1080);
        let id = store.add_image(&png, 1_000).unwrap().unwrap();

        let items = store.list(Filter::Kind(Kind::Image), "").unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Image 1920×1080");
        let entry = store.get(id).unwrap().unwrap();
        assert_eq!(entry.image_png.as_deref(), Some(png.as_slice()));
        assert_eq!(entry.text, None);
    }

    #[test]
    fn invalid_png_is_rejected() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(store.add_image(b"not a png", 1_000).unwrap(), None);
    }

    #[test]
    fn search_is_case_insensitive_and_literal() {
        let store = Store::open_in_memory().unwrap();
        store.add_text("Quarterly Report", 1_000).unwrap();
        store.add_text("100% done", 2_000).unwrap();
        store.add_text("other", 3_000).unwrap();

        let found = store.list(Filter::All, "report").unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].title, "Quarterly Report");
        assert_eq!(store.list(Filter::All, "%").unwrap().len(), 1);
    }

    #[test]
    fn pin_filter_and_counts() {
        let store = Store::open_in_memory().unwrap();
        let a = store.add_text("plain", 1_000).unwrap().unwrap();
        store.add_text("https://a.com", 2_000).unwrap();
        store.add_text("let x = 1;", 3_000).unwrap();
        store.add_image(&png_header(2, 2), 4_000).unwrap();
        store.set_pinned(a, true).unwrap();

        let pinned = store.list(Filter::Pinned, "").unwrap();
        assert_eq!(pinned.len(), 1);
        assert!(pinned[0].pinned);
        assert_eq!(
            store.counts().unwrap(),
            Counts {
                all: 4,
                text: 1,
                code: 1,
                link: 1,
                image: 1,
                pinned: 1
            }
        );
    }

    #[test]
    fn prune_keeps_pinned_and_newest() {
        let store = Store::open_in_memory().unwrap();
        let old_pinned = store.add_text("keep me", 1_000).unwrap().unwrap();
        store.set_pinned(old_pinned, true).unwrap();
        for i in 0..5 {
            store.add_text(&format!("item {i}"), 2_000 + i).unwrap();
        }
        store.add_image(&png_header(1, 1), 3_000).unwrap();
        store.add_image(&png_header(2, 2), 3_001).unwrap();

        store.prune(3, 1).unwrap();

        let titles: Vec<String> = store
            .list(Filter::All, "")
            .unwrap()
            .into_iter()
            .map(|e| e.title)
            .collect();
        assert_eq!(titles, vec!["Image 2×2", "item 4", "item 3", "keep me"]);
    }

    #[test]
    fn clear_unpinned_keeps_only_pinned() {
        let store = Store::open_in_memory().unwrap();
        let keep = store.add_text("pinned", 1_000).unwrap().unwrap();
        store.set_pinned(keep, true).unwrap();
        store.add_text("loose", 2_000).unwrap();
        store.add_image(&png_header(3, 3), 3_000).unwrap();

        store.clear_unpinned().unwrap();

        let titles: Vec<String> = store
            .list(Filter::All, "")
            .unwrap()
            .into_iter()
            .map(|e| e.title)
            .collect();
        assert_eq!(titles, vec!["pinned"]);
    }

    #[test]
    fn touch_moves_entry_to_top() {
        let store = Store::open_in_memory().unwrap();
        let old = store.add_text("old", 1_000).unwrap().unwrap();
        store.add_text("new", 2_000).unwrap();

        store.touch(old, 3_000).unwrap();

        let items = store.list(Filter::All, "").unwrap();
        assert_eq!(items[0].title, "old");
        assert_eq!(items[0].last_used_ms, 3_000);
    }

    #[test]
    fn delete_removes_entry() {
        let store = Store::open_in_memory().unwrap();
        let id = store.add_text("gone", 1_000).unwrap().unwrap();
        store.delete(id).unwrap();
        assert_eq!(store.get(id).unwrap(), None);
    }

    #[test]
    fn pause_flag_persists_and_defaults_off() {
        let store = Store::open_in_memory().unwrap();
        assert!(!store.is_paused().unwrap());
        store.set_paused(true).unwrap();
        assert!(store.is_paused().unwrap());
    }

    #[test]
    fn thumbnail_round_trip() {
        let store = Store::open_in_memory().unwrap();
        let id = store.add_image(&png_header(4, 4), 1_000).unwrap().unwrap();
        assert_eq!(store.thumbnail(id).unwrap(), None);
        store.set_thumbnail(id, &[1, 2, 3]).unwrap();
        assert_eq!(store.thumbnail(id).unwrap(), Some(vec![1, 2, 3]));
    }

    #[test]
    fn existing_data_directory_is_made_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("clip-core-perm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();

        let store = Store::open(&dir.join("history.db")).unwrap();

        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn file_database_is_shared_between_connections() {
        let dir = std::env::temp_dir().join(format!("clip-core-test-{}", std::process::id()));
        let path = dir.join("nested/history.db");
        let writer = Store::open(&path).unwrap();
        writer.add_text("shared", 1_000).unwrap();
        let reader = Store::open(&path).unwrap();
        assert_eq!(reader.list(Filter::All, "").unwrap()[0].title, "shared");
        drop((writer, reader));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
