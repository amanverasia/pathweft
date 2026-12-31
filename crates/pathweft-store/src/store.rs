//! On-disk object store. One data folder with mode 700 and files mode 600.
//!
//! Object file layout (not returned by GET): 8-byte magic `PWSTORE1`, 8-byte expiry in Unix seconds
//! (big-endian), 32-byte SHA-256 of the delete token, then the sealed body. An upload is written to
//! a `.tmp-*` file, fsynced, and atomically renamed to the 32-hex id after its bytes are durable.
//! Delete hash and expiry travel inside the file. Leftovers and expired objects are swept at start.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use constant_time_eq::constant_time_eq;
use sha2::{Digest, Sha256};

use crate::clock::{Clock, read_clock_file, trust_start_time, unix_now, write_clock_file};
use crate::config::Config;

pub const OBJECT_MAX_BYTES: u64 = crate::config::OBJECT_MAX_BYTES;
pub const MIN_OBJECT_CHARGE: u64 = 16 * 1024;
pub const OBJECT_TTL_SECS: u64 = 7 * 24 * 3600;
pub const HEADER_MAGIC: [u8; 8] = *b"PWSTORE1";
pub const HEADER_LEN: usize = 8 + 8 + 32;
pub const UPLOADS_OFF_FILE: &str = "uploads-off";
pub const CLOCK_FILE: &str = ".clock";
const MAX_ADDRESS_ENTRIES: usize = 65_536;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug)]
pub struct Meta {
    pub expires_at: u64,
    pub delete_hash: [u8; 32],
    pub size: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReserveError {
    Conflict,
    Full,
    RateLimited,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DeleteResult {
    Deleted,
    Gone,
    Forbidden,
}

#[derive(Default)]
struct HourStats {
    requests: u64,
    gets: u64,
    puts: u64,
    deletes: u64,
    health: u64,
    other: u64,
    uploaded_bytes: u64,
    downloaded_bytes: u64,
}

#[derive(Clone, Copy, Debug)]
pub enum RequestKind {
    Get,
    Put,
    Delete,
    Health,
    Other,
}

struct Inner {
    objects: HashMap<String, Meta>,
    pending: HashSet<String>,
    used_bytes: u64,
    reserved_bytes: u64,
    hour: u64,
    hour_bytes: u64,
    addresses: HashMap<String, (u64, u64)>,
    stats: HourStats,
}

pub struct Store {
    config: Config,
    clock: Clock,
    data_dir: PathBuf,
    inner: Mutex<Inner>,
}

/// A reservation held while an upload body is read. Dropping it uncommitted releases the room and
/// the pending id. Hourly byte counters are kept (not refunded) so failed bodies cannot be used to
/// bypass the hourly allowance.
pub struct Reservation {
    store: Arc<Store>,
    id: String,
    len: u64,
    charge: u64,
    expires_at: u64,
    delete_hash: [u8; 32],
    done: bool,
}

impl Reservation {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn header_bytes(&self) -> [u8; HEADER_LEN] {
        encode_header(self.expires_at, &self.delete_hash)
    }

    /// Publish the temp file atomically as the object. The caller has already fsynced the file.
    pub fn commit(mut self, temp_path: &Path) -> Result<(), String> {
        let mut inner = self
            .store
            .inner
            .lock()
            .map_err(|_| "state lock".to_string())?;
        if !inner.pending.contains(&self.id) {
            return Err("reservation no longer pending".to_string());
        }
        let final_path = self.store.object_path(&self.id);
        std::fs::rename(temp_path, &final_path).map_err(|_| "rename failed".to_string())?;
        inner.pending.remove(&self.id);
        inner.reserved_bytes = inner.reserved_bytes.saturating_sub(self.charge);
        inner.used_bytes = inner.used_bytes.saturating_add(self.charge);
        inner.objects.insert(
            self.id.clone(),
            Meta {
                expires_at: self.expires_at,
                delete_hash: self.delete_hash,
                size: self.len,
            },
        );
        self.done = true;
        Ok(())
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.done
            && let Ok(mut inner) = self.store.inner.lock()
        {
            inner.pending.remove(&self.id);
            inner.reserved_bytes = inner.reserved_bytes.saturating_sub(self.charge);
        }
    }
}

pub fn charged_bytes(size: u64) -> u64 {
    size.max(MIN_OBJECT_CHARGE)
}

impl Store {
    pub fn open(config: Config) -> Result<Arc<Self>, String> {
        let initial = unix_now();
        Self::open_with_source(config, initial, false)
    }

    /// Open with a manual clock starting at `start_unix` (for tests and simulated expiry).
    pub fn open_manual(config: Config, start_unix: u64) -> Result<Arc<Self>, String> {
        Self::open_with_source(config, start_unix, true)
    }

    fn open_with_source(config: Config, wall_now: u64, manual: bool) -> Result<Arc<Self>, String> {
        use std::os::unix::fs::PermissionsExt;

        std::fs::create_dir_all(&config.data_dir)
            .map_err(|_| "cannot create data folder".to_string())?;
        std::fs::set_permissions(&config.data_dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|_| "cannot set data folder permissions".to_string())?;

        let clock_path = config.data_dir.join(CLOCK_FILE);
        let saved = read_clock_file(&clock_path);
        let (start, trusted) = trust_start_time(wall_now, saved);
        if !trusted {
            eprintln!(
                "pathweft-store: warning: system clock differs from saved time; using saved time"
            );
        }
        let clock = if manual {
            Clock::manual(start)
        } else {
            Clock::system_anchored(start)
        };

        let mut objects = HashMap::new();
        let mut used_bytes = 0u64;
        let entries = std::fs::read_dir(&config.data_dir)
            .map_err(|_| "cannot list data folder".to_string())?;
        for entry in entries {
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let path = entry.path();
            if name_str.starts_with(".tmp-") {
                let _ = std::fs::remove_file(&path);
                continue;
            }
            if name_str == CLOCK_FILE || name_str == UPLOADS_OFF_FILE {
                continue;
            }
            if !valid_id(name_str) {
                continue;
            }
            let file_type = match entry.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            if !file_type.is_file() {
                continue;
            }
            let loaded = read_header_and_size(&path);
            let remove = match loaded {
                Some((meta, file_len)) if meta.expires_at > start => {
                    let size = file_len - HEADER_LEN as u64;
                    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
                    used_bytes = used_bytes.saturating_add(charged_bytes(size));
                    objects.insert(
                        name_str.to_string(),
                        Meta {
                            expires_at: meta.expires_at,
                            delete_hash: meta.delete_hash,
                            size,
                        },
                    );
                    false
                }
                _ => true,
            };
            if remove {
                let _ = std::fs::remove_file(&path);
            }
        }

        if write_clock_file(&clock_path, start).is_err() {
            return Err("cannot write clock file".to_string());
        }

        let hour = start / 3600;
        let data_dir = config_data_dir(&config);
        Ok(Arc::new(Self {
            config,
            clock,
            data_dir,
            inner: Mutex::new(Inner {
                objects,
                pending: HashSet::new(),
                used_bytes,
                reserved_bytes: 0,
                hour,
                hour_bytes: 0,
                addresses: HashMap::new(),
                stats: HourStats::default(),
            }),
        }))
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn clock(&self) -> Clock {
        self.clock.clone()
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub(crate) fn object_path(&self, id: &str) -> PathBuf {
        self.data_dir.join(id)
    }

    pub fn uploads_off(&self) -> bool {
        std::fs::symlink_metadata(self.data_dir.join(UPLOADS_OFF_FILE)).is_ok()
    }

    pub fn note_request(&self, kind: RequestKind) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.stats.requests = inner.stats.requests.saturating_add(1);
            match kind {
                RequestKind::Get => inner.stats.gets = inner.stats.gets.saturating_add(1),
                RequestKind::Put => inner.stats.puts = inner.stats.puts.saturating_add(1),
                RequestKind::Delete => inner.stats.deletes = inner.stats.deletes.saturating_add(1),
                RequestKind::Health => inner.stats.health = inner.stats.health.saturating_add(1),
                RequestKind::Other => inner.stats.other = inner.stats.other.saturating_add(1),
            }
        }
    }

    pub fn add_uploaded(&self, bytes: u64) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.stats.uploaded_bytes = inner.stats.uploaded_bytes.saturating_add(bytes);
        }
    }

    pub fn add_downloaded(&self, bytes: u64) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.stats.downloaded_bytes = inner.stats.downloaded_bytes.saturating_add(bytes);
        }
    }

    fn roll_hour(inner: &mut Inner, hour: u64) {
        if inner.hour != hour {
            inner.hour = hour;
            inner.hour_bytes = 0;
            inner.addresses.retain(|_, (h, _)| *h == hour);
        }
    }

    pub fn reserve_upload(
        self: &Arc<Self>,
        id: &str,
        len: u64,
        address: &str,
        delete_hash: [u8; 32],
    ) -> Result<Reservation, ReserveError> {
        if !valid_id(id) {
            return Err(ReserveError::Conflict);
        }
        let now = self.clock.now();
        let hour = now / 3600;
        let mut inner = self.inner.lock().map_err(|_| ReserveError::Full)?;
        Self::roll_hour(&mut inner, hour);

        if inner.objects.contains_key(id) {
            let expired = inner
                .objects
                .get(id)
                .map(|m| m.expires_at <= now)
                .unwrap_or(false);
            if expired {
                if let Some(meta) = inner.objects.remove(id) {
                    inner.used_bytes = inner.used_bytes.saturating_sub(charged_bytes(meta.size));
                }
                let _ = std::fs::remove_file(self.object_path(id));
            } else {
                return Err(ReserveError::Conflict);
            }
        }
        if inner.pending.contains(id) {
            return Err(ReserveError::Conflict);
        }
        let charge = charged_bytes(len);

        if inner
            .used_bytes
            .saturating_add(inner.reserved_bytes)
            .saturating_add(charge)
            > self.config.total_bytes
        {
            return Err(ReserveError::Full);
        }
        match free_disk_bytes(&self.data_dir) {
            Ok(free) if free >= self.config.min_free_bytes => {}
            Ok(_) => return Err(ReserveError::Full),
            Err(_) => {
                eprintln!("pathweft-store: error: cannot read free disk space");
                return Err(ReserveError::Full);
            }
        }

        if inner.hour_bytes.saturating_add(charge) > self.config.bytes_per_hour {
            return Err(ReserveError::RateLimited);
        }
        let entry = inner.addresses.get(address).copied().unwrap_or((hour, 0));
        let addr_bytes = if entry.0 == hour { entry.1 } else { 0 };
        if addr_bytes.saturating_add(charge) > self.config.per_address_bytes_per_hour {
            return Err(ReserveError::RateLimited);
        }

        inner.pending.insert(id.to_string());
        inner.reserved_bytes = inner.reserved_bytes.saturating_add(charge);
        inner.hour_bytes = inner.hour_bytes.saturating_add(charge);
        if inner.addresses.contains_key(address) || inner.addresses.len() < MAX_ADDRESS_ENTRIES {
            inner.addresses.insert(
                address.to_string(),
                (hour, addr_bytes.saturating_add(charge)),
            );
        }
        let expires_at = now.saturating_add(OBJECT_TTL_SECS);
        Ok(Reservation {
            store: Arc::clone(self),
            id: id.to_string(),
            len,
            charge,
            expires_at,
            delete_hash,
            done: false,
        })
    }

    pub fn get_meta(&self, id: &str) -> Option<Meta> {
        if !valid_id(id) {
            return None;
        }
        let now = self.clock.now();
        let inner = self.inner.lock().ok()?;
        let meta = inner.objects.get(id)?;
        if meta.expires_at <= now {
            return None;
        }
        Some(meta.clone())
    }

    pub fn delete_with_token(&self, id: &str, token_hash: &[u8; 32]) -> DeleteResult {
        if !valid_id(id) {
            return DeleteResult::Gone;
        }
        let now = self.clock.now();
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(_) => return DeleteResult::Gone,
        };
        let Some(meta) = inner.objects.get(id).cloned() else {
            return DeleteResult::Gone;
        };
        if meta.expires_at <= now {
            inner.objects.remove(id);
            inner.used_bytes = inner.used_bytes.saturating_sub(charged_bytes(meta.size));
            if std::fs::remove_file(self.object_path(id)).is_err() {
                // Missing is fine; nothing sensitive is logged.
            }
            return DeleteResult::Gone;
        }
        if !constant_time_eq(&meta.delete_hash, token_hash) {
            return DeleteResult::Forbidden;
        }
        inner.objects.remove(id);
        inner.used_bytes = inner.used_bytes.saturating_sub(charged_bytes(meta.size));
        if std::fs::remove_file(self.object_path(id)).is_err() {
            // The id is gone from the visible store even if the OS refused the unlink.
        }
        DeleteResult::Deleted
    }

    /// Remove expired objects and temp files from a previous run. Returns how many objects went.
    pub async fn sweep(&self) -> usize {
        let now = self.clock.now();
        let mut removed = 0usize;
        if let Ok(mut inner) = self.inner.lock() {
            let hour = now / 3600;
            Self::roll_hour(&mut inner, hour);
            let expired: Vec<String> = inner
                .objects
                .iter()
                .filter(|(_, meta)| meta.expires_at <= now)
                .map(|(id, _)| id.clone())
                .collect();
            for id in expired {
                if let Some(meta) = inner.objects.remove(&id) {
                    inner.used_bytes = inner.used_bytes.saturating_sub(charged_bytes(meta.size));
                    let _ = std::fs::remove_file(self.object_path(&id));
                    removed += 1;
                }
            }
        }
        let _ = self.sync_data_dir().await;
        let _ = write_clock_file(&self.data_dir.join(CLOCK_FILE), now);
        removed
    }

    pub async fn sync_data_dir(&self) -> std::io::Result<()> {
        let dir = tokio::fs::File::open(&self.data_dir).await?;
        dir.sync_all().await
    }

    pub fn persist_clock(&self) {
        let _ = write_clock_file(&self.data_dir.join(CLOCK_FILE), self.clock.now());
    }

    pub fn create_temp_file(&self) -> Result<(PathBuf, tokio::fs::File), String> {
        use std::os::unix::fs::OpenOptionsExt;
        for _ in 0..8 {
            let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = self
                .data_dir
                .join(format!(".tmp-{}-{}-{}", std::process::id(), nanos, n));
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true).mode(0o600);
            match options.open(&path) {
                Ok(file) => {
                    return Ok((path.clone(), tokio::fs::File::from_std(file)));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => return Err("cannot create temp file".to_string()),
            }
        }
        Err("cannot create temp file".to_string())
    }

    /// One line per hour: counts and total bytes only, no address, id or token. Resets the hour.
    pub fn hourly_line(&self) -> String {
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(_) => return "hour requests=0".to_string(),
        };
        let stats = std::mem::take(&mut inner.stats);
        let objects = inner.objects.len();
        let stored_bytes = inner.used_bytes;
        format!(
            "hour requests={} get={} put={} delete={} health={} other={} uploaded_bytes={} downloaded_bytes={} objects={} stored_bytes={}",
            stats.requests,
            stats.gets,
            stats.puts,
            stats.deletes,
            stats.health,
            stats.other,
            stats.uploaded_bytes,
            stats.downloaded_bytes,
            objects,
            stored_bytes
        )
    }
}

fn config_data_dir(config: &Config) -> PathBuf {
    config.data_dir.clone()
}

pub fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn encode_header(expires_at: u64, delete_hash: &[u8; 32]) -> [u8; HEADER_LEN] {
    let mut header = [0u8; HEADER_LEN];
    header[..8].copy_from_slice(&HEADER_MAGIC);
    header[8..16].copy_from_slice(&expires_at.to_be_bytes());
    header[16..48].copy_from_slice(delete_hash);
    header
}

pub fn decode_header(header: &[u8; HEADER_LEN]) -> Option<(u64, [u8; 32])> {
    if header[..8] != HEADER_MAGIC {
        return None;
    }
    let mut expiry_bytes = [0u8; 8];
    expiry_bytes.copy_from_slice(&header[8..16]);
    let expires_at = u64::from_be_bytes(expiry_bytes);
    let mut delete_hash = [0u8; 32];
    delete_hash.copy_from_slice(&header[16..48]);
    Some((expires_at, delete_hash))
}

pub fn read_header_and_size(path: &Path) -> Option<(Meta, u64)> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    if file_len < HEADER_LEN as u64 {
        return None;
    }
    let mut header = [0u8; HEADER_LEN];
    file.read_exact(&mut header).ok()?;
    let (expires_at, delete_hash) = decode_header(&header)?;
    Some((
        Meta {
            expires_at,
            delete_hash,
            size: file_len - HEADER_LEN as u64,
        },
        file_len,
    ))
}

pub fn hash_delete_token(token: &[u8; 16]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(token);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Available bytes for unprivileged writes on the filesystem holding `path`.
pub fn free_disk_bytes(path: &Path) -> std::io::Result<u64> {
    let stats = rustix::fs::statvfs(path).map_err(std::io::Error::from)?;
    let block = if stats.f_frsize != 0 {
        stats.f_frsize as u128
    } else {
        stats.f_bsize as u128
    };
    let bytes = (stats.f_bavail as u128).saturating_mul(block);
    Ok(bytes.min(u64::MAX as u128) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimum_object_charge_is_16_kib() {
        assert_eq!(MIN_OBJECT_CHARGE, 16 * 1024);
        assert_eq!(charged_bytes(0), MIN_OBJECT_CHARGE);
        assert_eq!(charged_bytes(1), MIN_OBJECT_CHARGE);
        assert_eq!(charged_bytes(MIN_OBJECT_CHARGE + 1), MIN_OBJECT_CHARGE + 1);
    }

    #[test]
    fn ids_are_exactly_32_lower_hex() {
        assert!(valid_id("0123456789abcdef0123456789abcdef"));
        assert!(!valid_id("0123456789ABCDEF0123456789abcdef"));
        assert!(!valid_id("0123456789abcdef0123456789abcde"));
        assert!(!valid_id("0123456789abcdef0123456789abcdef0"));
        assert!(!valid_id("../0123456789abcdef0123456789ab"));
        assert!(!valid_id(""));
    }

    #[test]
    fn header_round_trip_and_magic_check() {
        let hash = [7u8; 32];
        let header = encode_header(1234567, &hash);
        let (expiry, decoded) = decode_header(&header).unwrap();
        assert_eq!(expiry, 1234567);
        assert_eq!(decoded, hash);
        let mut bad = header;
        bad[0] = b'X';
        assert!(decode_header(&bad).is_none());
    }

    #[test]
    fn delete_hash_is_sha256_of_token() {
        let token = [0u8; 16];
        let hash = hash_delete_token(&token);
        assert_eq!(
            hex::encode(hash),
            "374708fff7719dd5979ec875d56cd2286f6d3cf7ec317a3b25632aab28ec37bb"
        );
    }

    #[test]
    fn temp_files_are_mode_600_and_folder_700() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!(
            "pw-store-unit-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&base);
        let config = Config {
            data_dir: base.join("data"),
            min_free_bytes: 0,
            ..Config::default()
        };
        let store = Store::open_manual(config, 1_000).unwrap();
        let mode = std::fs::metadata(store.data_dir())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
        let (path, _file) = store.create_temp_file().unwrap();
        let fmode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(fmode, 0o600);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir_all(&base);
    }
}
