use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rd_core::{
    Chunk, DownloadState, HttpState, Link, LinkId, MediaItem, Package, PackageId, PackageList,
    SegmentBitmap, SegmentState,
};
use rusqlite::{Connection, Transaction, params};
use url::Url;

/// Schema migrations; entry `n` upgrades `user_version` n to n + 1. Append only.
const MIGRATIONS: &[&str] = &[
    include_str!("schema_v1.sql"),
    include_str!("schema_v2.sql"),
    include_str!("schema_v3.sql"),
    include_str!("schema_v4.sql"),
];

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Url(#[from] url::ParseError),
    #[error("database schema {0} is newer than this app supports")]
    NewerSchema(usize),
    #[error("path is not valid UTF-8: {0:?}")]
    NonUtf8Path(PathBuf),
    #[error("corrupt data: {0}")]
    Corrupt(String),
}

type Result<T> = std::result::Result<T, StoreError>;

pub struct Store {
    conn: Connection,
}

impl Store {
    /// Opens or creates the database and runs pending migrations.
    pub fn open(path: &Path) -> Result<Self> {
        let mut conn = Connection::open(path)?;
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", true)?;
        migrate(&mut conn)?;
        Ok(Self { conn })
    }

    pub fn load_packages(&self) -> Result<Vec<Package>> {
        let mut packages = self.load_package_rows()?;
        let index = self.load_links(&mut packages)?;
        let mut loaded = Loaded { packages, index };
        self.load_http_states(&mut loaded)?;
        self.load_chunks(&mut loaded)?;
        self.load_segment_states(&mut loaded)?;
        Ok(loaded.packages)
    }

    /// Writes the packages with all their links and states in one transaction (batched flush).
    pub fn save_packages(&mut self, packages: &[Package]) -> Result<()> {
        let tx = self.conn.transaction()?;
        for package in packages {
            save_package(&tx, package)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Replaces only the state of one link (the periodic flush while a download runs).
    pub fn save_state(&mut self, link: LinkId, state: &DownloadState) -> Result<()> {
        let tx = self.conn.transaction()?;
        replace_state(&tx, link, Some(state))?;
        tx.commit()?;
        Ok(())
    }

    /// Writes status, paths and state of already stored links in one transaction, without rewriting
    /// their packages. Links that are not stored (yet) are skipped.
    pub fn update_links(&mut self, links: &[Link]) -> Result<()> {
        let tx = self.conn.transaction()?;
        for link in links {
            let updated = tx
                .prepare_cached(
                    "UPDATE links SET status = ?2, part_path = ?3, final_path = ?4 WHERE id = ?1",
                )?
                .execute(params![
                    link.id.0,
                    serde_json::to_string(&link.status)?,
                    link.part_path.as_deref().map(path_text).transpose()?,
                    link.final_path.as_deref().map(path_text).transpose()?
                ])?;
            if updated == 1 {
                replace_state(&tx, link.id, link.state.as_ref())?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Packages whose post-processing ran.
    pub fn post_processed(&self) -> Result<HashSet<PackageId>> {
        let mut statement = self
            .conn
            .prepare("SELECT id FROM packages WHERE post_processed = 1")?;
        let ids = statement.query_map([], |row| Ok(PackageId(row.get(0)?)))?;
        Ok(ids.collect::<rusqlite::Result<_>>()?)
    }

    /// Unknown ids are ignored.
    pub fn mark_post_processed(&mut self, id: PackageId) -> Result<()> {
        self.conn.execute(
            "UPDATE packages SET post_processed = 1 WHERE id = ?1",
            [id.0],
        )?;
        Ok(())
    }

    pub fn delete_package(&mut self, id: PackageId) -> Result<()> {
        self.conn
            .execute("DELETE FROM packages WHERE id = ?1", [id.0])?;
        Ok(())
    }

    fn load_package_rows(&self) -> Result<Vec<Package>> {
        let mut statement = self.conn.prepare(
            "SELECT id, name, folder, list, subfolder, \
             (SELECT COUNT(*) FROM links WHERE package_id = packages.id) \
             FROM packages ORDER BY id",
        )?;
        let mut rows = statement.query([])?;
        let mut packages = Vec::new();
        while let Some(row) = rows.next()? {
            packages.push(Package {
                id: PackageId(row.get(0)?),
                name: row.get(1)?,
                folder: PathBuf::from(row.get::<_, String>(2)?),
                list: list_from_text(&row.get::<_, String>(3)?)?,
                subfolder: row.get::<_, Option<String>>(4)?.map(PathBuf::from),
                // Sized up front: grown link by link, the spare room stays for the whole run (T17).
                links: Vec::with_capacity(row.get(5)?),
            });
        }
        Ok(packages)
    }

    /// Adds the links to their packages and returns the index for [`Loaded`].
    fn load_links(&self, packages: &mut [Package]) -> Result<HashMap<i64, (usize, usize)>> {
        let package_index: HashMap<i64, usize> = packages
            .iter()
            .enumerate()
            .map(|(index, package)| (package.id.0, index))
            .collect();
        let mut statement = self.conn.prepare(
            "SELECT id, package_id, item, status, part_path, final_path FROM links ORDER BY id",
        )?;
        let mut rows = statement.query([])?;
        let mut link_index = HashMap::new();
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let package_id: i64 = row.get(1)?;
            let package = *package_index
                .get(&package_id)
                .ok_or_else(|| StoreError::Corrupt(format!("link {id} without package")))?;
            let links = &mut packages[package].links;
            link_index.insert(id, (package, links.len()));
            let mut item: MediaItem = serde_json::from_str(&row.get::<_, String>(2)?)?;
            // Parsing leaves room for 4 variants (~1 KB) that would stay for the whole run; trimmed
            // here, before the next link, the freed block is reused instead of fragmenting (T17).
            item.variants.shrink_to_fit();
            links.push(Link {
                id: LinkId(id),
                item,
                status: serde_json::from_str(&row.get::<_, String>(3)?)?,
                part_path: row.get::<_, Option<String>>(4)?.map(PathBuf::from),
                final_path: row.get::<_, Option<String>>(5)?.map(PathBuf::from),
                state: None,
            });
        }
        Ok(link_index)
    }

    fn load_http_states(&self, loaded: &mut Loaded) -> Result<()> {
        let mut statement = self
            .conn
            .prepare("SELECT link_id, final_url, size, etag, last_modified FROM http_states")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let final_url: Option<String> = row.get(1)?;
            loaded.link(row.get(0)?)?.state = Some(DownloadState::Http(HttpState {
                final_url: final_url.as_deref().map(Url::parse).transpose()?,
                size: row.get(2)?,
                etag: row.get(3)?,
                last_modified: row.get(4)?,
                chunks: Vec::new(),
            }));
        }
        Ok(())
    }

    fn load_chunks(&self, loaded: &mut Loaded) -> Result<()> {
        let mut statement = self.conn.prepare(
            "SELECT link_id, start_byte, end_byte, done FROM chunks ORDER BY link_id, start_byte",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let link_id: i64 = row.get(0)?;
            let Some(DownloadState::Http(state)) = &mut loaded.link(link_id)?.state else {
                return Err(StoreError::Corrupt(format!(
                    "chunks without HTTP state for link {link_id}"
                )));
            };
            state.chunks.push(Chunk {
                start: row.get(1)?,
                end: row.get(2)?,
                done: row.get(3)?,
            });
        }
        Ok(())
    }

    fn load_segment_states(&self, loaded: &mut Loaded) -> Result<()> {
        let mut statement = self
            .conn
            .prepare("SELECT link_id, segment_count, done FROM segment_states")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let link_id: i64 = row.get(0)?;
            let done = SegmentBitmap::from_bytes(row.get(1)?, row.get(2)?).ok_or_else(|| {
                StoreError::Corrupt(format!("segment bitmap size of link {link_id}"))
            })?;
            loaded.link(link_id)?.state = Some(DownloadState::Segments(SegmentState { done }));
        }
        Ok(())
    }
}

/// Packages being loaded, with link id → (package index, link index) to attach states.
struct Loaded {
    packages: Vec<Package>,
    index: HashMap<i64, (usize, usize)>,
}

impl Loaded {
    fn link(&mut self, id: i64) -> Result<&mut Link> {
        let (package, link) = self
            .index
            .get(&id)
            .ok_or_else(|| StoreError::Corrupt(format!("state of unknown link {id}")))?;
        Ok(&mut self.packages[*package].links[*link])
    }
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let version: usize = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version > MIGRATIONS.len() {
        return Err(StoreError::NewerSchema(version));
    }
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(version) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", index + 1)?;
        tx.commit()?;
    }
    Ok(())
}

fn save_package(tx: &Transaction, package: &Package) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO packages (id, name, folder, list, subfolder) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (id) DO UPDATE SET name = excluded.name, folder = excluded.folder,
             list = excluded.list, subfolder = excluded.subfolder",
    )?
    .execute(params![
        package.id.0,
        package.name,
        path_text(&package.folder)?,
        list_text(package.list),
        package.subfolder.as_deref().map(path_text).transpose()?
    ])?;
    // Rewriting the links is simpler than diffing; the cascade drops old states and chunks.
    tx.prepare_cached("DELETE FROM links WHERE package_id = ?1")?
        .execute([package.id.0])?;
    for link in &package.links {
        // The link may still be stored under another package it was moved from.
        tx.prepare_cached("DELETE FROM links WHERE id = ?1")?
            .execute([link.id.0])?;
        tx.prepare_cached(
            "INSERT INTO links (id, package_id, item, status, part_path, final_path)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?
        .execute(params![
            link.id.0,
            package.id.0,
            item_json(&link.item)?,
            serde_json::to_string(&link.status)?,
            link.part_path.as_deref().map(path_text).transpose()?,
            link.final_path.as_deref().map(path_text).transpose()?
        ])?;
        if let Some(state) = &link.state {
            save_state_rows(tx, link.id, state)?;
        }
    }
    Ok(())
}

/// The item as JSON without secret headers (cookies and credentials belong in the keychain, Q12).
fn item_json(item: &MediaItem) -> Result<String> {
    let is_secret = |(name, _): &(String, String)| {
        name.eq_ignore_ascii_case("cookie") || name.eq_ignore_ascii_case("authorization")
    };
    if !item.headers.iter().any(is_secret) {
        return Ok(serde_json::to_string(item)?);
    }
    let mut public = item.clone();
    public.headers.retain(|header| !is_secret(header));
    Ok(serde_json::to_string(&public)?)
}

fn replace_state(tx: &Transaction, link: LinkId, state: Option<&DownloadState>) -> Result<()> {
    // The cascade drops the old chunks with the HTTP state.
    tx.prepare_cached("DELETE FROM http_states WHERE link_id = ?1")?
        .execute([link.0])?;
    tx.prepare_cached("DELETE FROM segment_states WHERE link_id = ?1")?
        .execute([link.0])?;
    match state {
        Some(state) => save_state_rows(tx, link, state),
        None => Ok(()),
    }
}

fn save_state_rows(tx: &Transaction, link: LinkId, state: &DownloadState) -> Result<()> {
    match state {
        DownloadState::Http(state) => save_http_state(tx, link, state),
        DownloadState::Segments(state) => {
            tx.prepare_cached(
                "INSERT INTO segment_states (link_id, segment_count, done) VALUES (?1, ?2, ?3)",
            )?
            .execute(params![link.0, state.done.len(), state.done.as_bytes()])?;
            Ok(())
        }
    }
}

fn save_http_state(tx: &Transaction, link: LinkId, state: &HttpState) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO http_states (link_id, final_url, size, etag, last_modified)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?
    .execute(params![
        link.0,
        state.final_url.as_ref().map(Url::as_str),
        state.size,
        state.etag,
        state.last_modified
    ])?;
    let mut insert_chunk = tx.prepare_cached(
        "INSERT INTO chunks (link_id, start_byte, end_byte, done) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for chunk in &state.chunks {
        insert_chunk.execute(params![link.0, chunk.start, chunk.end, chunk.done])?;
    }
    Ok(())
}

fn path_text(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| StoreError::NonUtf8Path(path.to_owned()))
}

fn list_text(list: PackageList) -> &'static str {
    match list {
        PackageList::AddLinks => "add-links",
        PackageList::Downloads => "downloads",
    }
}

fn list_from_text(text: &str) -> Result<PackageList> {
    match text {
        "add-links" => Ok(PackageList::AddLinks),
        "downloads" => Ok(PackageList::Downloads),
        other => Err(StoreError::Corrupt(format!(
            "unknown package list {other:?}"
        ))),
    }
}
