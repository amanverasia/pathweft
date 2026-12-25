use anyhow::{Context, Result, bail, ensure};
use pathweft_core::{Identity, NodeId};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use zeroize::{Zeroize, Zeroizing};

pub(crate) fn state_path(control: &Path, suffix: &str) -> Result<PathBuf> {
    let mut name = control
        .file_name()
        .context("state path needs a file name")?
        .to_os_string();
    name.push(suffix);
    Ok(control.with_file_name(name))
}

fn private_state_file(path: &Path, limit: usize) -> Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "state must be a regular file"
    );
    ensure!(
        metadata.permissions().mode() & 0o077 == 0,
        "state must be private (mode 0600)"
    );
    ensure!(metadata.len() <= limit as u64, "state exceeds size limit");
    Ok(metadata)
}

/// Reads at most `limit + 1` bytes into a buffer sized from `len` (the file's length), so a file
/// that did not change is read without reallocating: a growing buffer would leave copies of the
/// secrets in freed memory (security review K-1, PENDING S-18). The caller checks the limit.
fn read_sized(file: &mut impl Read, len: u64, limit: usize) -> Result<Zeroizing<Vec<u8>>> {
    let expected = usize::try_from(len).unwrap_or(usize::MAX).min(limit);
    let mut bytes = Zeroizing::new(Vec::with_capacity(expected.saturating_add(1)));
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub(crate) fn read_private_json<T: DeserializeOwned>(
    path: &Path,
    limit: usize,
) -> Result<Option<T>> {
    private_directory(path.parent().context("state needs a parent directory")?)?;
    match fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let expected = private_state_file(path, limit)?;
    let mut file = fs::File::open(path)?;
    let actual = file.metadata()?;
    ensure!(
        expected.ino() == actual.ino() && expected.dev() == actual.dev(),
        "state changed while opening"
    );
    let bytes = read_sized(&mut file, actual.len(), limit)?;
    ensure!(bytes.len() <= limit, "state exceeds size limit");
    match serde_json::from_slice(&bytes) {
        Ok(value) => Ok(Some(value)),
        // An old 64-hex key inside the file: it belongs to an older identity, not damaged state.
        Err(error) if error.to_string().contains("public keys are now 128 hex") => {
            bail!("{OLDER_IDENTITY}")
        }
        Err(error) => {
            Err(anyhow::Error::new(error)
                .context("invalid private state; preserve it for recovery"))
        }
    }
}

/// Turn state already read as JSON into its typed form with the errors `read_private_json` gives.
pub(crate) fn from_state_value<T: DeserializeOwned>(value: serde_json::Value) -> Result<T> {
    match serde_json::from_value(value) {
        Ok(value) => Ok(value),
        Err(error) if error.to_string().contains("public keys are now 128 hex") => {
            bail!("{OLDER_IDENTITY}")
        }
        Err(error) => {
            Err(anyhow::Error::new(error)
                .context("invalid private state; preserve it for recovery"))
        }
    }
}

pub(crate) fn temporary_path(path: &Path, owner: NodeId) -> PathBuf {
    state_path(path, &format!(".tmp-{owner}")).expect("validated private state path")
}

pub(crate) fn discard_private_temporary(path: &Path, owner: NodeId, limit: usize) -> Result<()> {
    let temporary = temporary_path(path, owner);
    match fs::symlink_metadata(&temporary) {
        Ok(_) => {
            private_state_file(&temporary, limit)?;
            fs::remove_file(&temporary)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

/// Delete a private state file and any temporary beside it, then sync the folder, so the removal
/// survives a crash. A file that is already gone is fine.
pub(crate) fn remove_private_state(path: &Path, owner: NodeId, limit: usize) -> Result<()> {
    discard_private_temporary(path, owner, limit)?;
    match fs::symlink_metadata(path) {
        Ok(_) => {
            private_state_file(path, limit)?;
            fs::remove_file(path)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let parent = path.parent().context("state needs a parent directory")?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

pub(crate) fn write_private_state(
    path: &Path,
    owner: NodeId,
    bytes: &[u8],
    limit: usize,
) -> Result<()> {
    write_private_state_if(path, owner, bytes, limit, || Some(())).map(|_| ())
}

/// testing telemetry (D-118): count of private state writes taking longer than 200 ms.
static SLOW_SAVES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn slow_saves() -> u64 {
    SLOW_SAVES.load(std::sync::atomic::Ordering::Relaxed)
}

/// Stage the file before acquiring the caller's commit guard.
pub(crate) fn write_private_state_if<G>(
    path: &Path,
    owner: NodeId,
    bytes: &[u8],
    limit: usize,
    commit_guard: impl FnOnce() -> Option<G>,
) -> Result<bool> {
    let telemetry_started = std::time::Instant::now(); // testing telemetry (D-118)
    ensure!(bytes.len() <= limit, "state exceeds size limit");
    private_directory(path.parent().context("state needs a parent directory")?)?;
    match fs::symlink_metadata(path) {
        Ok(_) => {
            private_state_file(path, limit)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let temporary = temporary_path(path, owner);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let result = (|| -> Result<bool> {
        file.write_all(bytes)?;
        file.sync_all()?;
        let Some(guard) = commit_guard() else {
            return Ok(false);
        };
        #[cfg(test)]
        hold_before_rename::wait(path);
        fs::rename(&temporary, path)?;
        drop(guard);
        #[cfg(test)]
        ensure!(
            !fail_after_rename::armed(path),
            "injected failure after the rename"
        );
        fs::File::open(path.parent().unwrap())?.sync_all()?;
        Ok(true)
    })();
    if !matches!(result, Ok(true)) {
        let _ = fs::remove_file(&temporary);
    }
    if telemetry_started.elapsed() > std::time::Duration::from_millis(200) {
        SLOW_SAVES.fetch_add(1, std::sync::atomic::Ordering::Relaxed); // testing telemetry (D-118)
    }
    result
}

/// Does the private state file at `path` hold exactly `bytes`? A write that reported an error
/// after its rename (the folder sync failed) has still replaced the file, so a caller that wrote
/// `bytes` can ask this to learn whether its write took effect. Anything unreadable is `false`.
pub(crate) fn private_state_matches(path: &Path, bytes: &[u8], limit: usize) -> bool {
    let read = || -> Result<bool> {
        let expected = private_state_file(path, limit)?;
        let mut file = fs::File::open(path)?;
        let actual = file.metadata()?;
        ensure!(
            expected.ino() == actual.ino() && expected.dev() == actual.dev(),
            "state changed while opening"
        );
        Ok(read_sized(&mut file, actual.len(), limit)?.as_slice() == bytes)
    };
    read().unwrap_or(false)
}

/// Tests only: stop one named file's write just before its rename, so a test can act while the
/// save is under way. The row is keyed by path, and the writer waits on a condition variable while
/// the returned [`Hold`] keeps it held (for at most 10 s, failing clearly if the test forgets to
/// release it).
#[cfg(test)]
pub(crate) mod hold_before_rename {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::{Duration, Instant};

    struct Gate {
        arrived: AtomicBool,
        released: Mutex<bool>,
        ready: Condvar,
    }

    pub(crate) struct Hold {
        gate: Arc<Gate>,
        path: PathBuf,
    }

    impl Hold {
        pub(crate) async fn wait_arrived(&self) {
            while !self.gate.arrived.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }

        pub(crate) fn release(&self) {
            *self
                .gate
                .released
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = true;
            self.gate.ready.notify_all();
        }
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            self.release();
            let mut gates = gates().lock().unwrap();
            if gates
                .get(&self.path)
                .is_some_and(|gate| Arc::ptr_eq(gate, &self.gate))
            {
                gates.remove(&self.path);
            }
        }
    }

    fn gates() -> &'static Mutex<HashMap<PathBuf, Arc<Gate>>> {
        static GATES: OnceLock<Mutex<HashMap<PathBuf, Arc<Gate>>>> = OnceLock::new();
        GATES.get_or_init(Mutex::default)
    }

    pub(crate) fn arm(path: &Path) -> Hold {
        let gate = Arc::new(Gate {
            arrived: AtomicBool::new(false),
            released: Mutex::new(false),
            ready: Condvar::new(),
        });
        gates()
            .lock()
            .unwrap()
            .insert(path.to_path_buf(), Arc::clone(&gate));
        Hold {
            gate,
            path: path.to_path_buf(),
        }
    }

    pub(super) fn wait(path: &Path) {
        let gate = gates().lock().unwrap().remove(path);
        if let Some(gate) = gate {
            gate.arrived.store(true, Ordering::SeqCst);
            let mut released = gate.released.lock().unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !*released {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    drop(released);
                    panic!(
                        "hold_before_rename for {} was not released within 10 s",
                        path.display()
                    );
                }
                let (guard, _) = gate.ready.wait_timeout(released, left).unwrap();
                released = guard;
            }
        }
    }
}

/// Tests only: make the write of one named file fail after its rename, the way a failing folder
/// sync does. The row is keyed by path, so a write on another thread (a blocking worker) sees it
/// and tests using other folders do not. `arm_after(path, n)` lets the next `n` writes succeed.
#[cfg(test)]
pub(crate) mod fail_after_rename {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, OnceLock};

    fn rows() -> &'static Mutex<HashMap<PathBuf, usize>> {
        static ROWS: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();
        ROWS.get_or_init(Mutex::default)
    }

    pub(crate) fn arm(path: &Path) {
        arm_after(path, 0);
    }

    pub(crate) fn arm_after(path: &Path, writes: usize) {
        rows().lock().unwrap().insert(path.to_path_buf(), writes);
    }

    pub(crate) fn disarm(path: &Path) {
        rows().lock().unwrap().remove(path);
    }

    pub(super) fn armed(path: &Path) -> bool {
        match rows().lock().unwrap().get_mut(path) {
            Some(0) => true,
            Some(writes) => {
                *writes -= 1;
                false
            }
            None => false,
        }
    }
}

/// Saved messages that carry an `inner` payload (docs/forward-secrecy-spec.md, "Saved messages"):
/// the inner payload JSON, sealed with the identity's at-rest key. Bounds and helpers shared by
/// the inbox and the outbox.
pub(crate) const MAX_INNER_PLAINTEXT_BYTES: usize = 4096;
/// Version byte, 24-byte nonce and 16-byte tag around the plaintext.
pub(crate) const MIN_INNER_SEALED_BYTES: usize = 1 + 24 + 16;
pub(crate) const MAX_INNER_SEALED_BYTES: usize = MIN_INNER_SEALED_BYTES + MAX_INNER_PLAINTEXT_BYTES;

/// The associated data of a sealed inner payload: the store kind and the message ID, so a blob
/// cannot be moved to another record or from the inbox to the outbox.
pub(crate) fn at_rest_label(kind: &str, id: uuid::Uuid) -> Vec<u8> {
    let mut label = kind.as_bytes().to_vec();
    label.push(0);
    label.extend_from_slice(id.as_bytes());
    label
}

pub(crate) fn seal_inner(
    identity: &Identity,
    kind: &str,
    id: uuid::Uuid,
    payload: &pathweft_core::Payload,
) -> Result<Vec<u8>> {
    payload.validate()?;
    ensure!(
        !matches!(payload, pathweft_core::Payload::Redelivery { .. }),
        "a redelivery wrapper is never stored as an inner payload"
    );
    let json = pathweft_core::to_zeroizing_json(payload)?;
    ensure!(
        json.len() <= MAX_INNER_PLAINTEXT_BYTES,
        "inner payload exceeds {MAX_INNER_PLAINTEXT_BYTES} bytes"
    );
    Ok(identity.seal_at_rest(&at_rest_label(kind, id), &json)?)
}

pub(crate) fn open_inner(
    identity: &Identity,
    kind: &str,
    id: uuid::Uuid,
    sealed: &[u8],
) -> Result<pathweft_core::Payload> {
    let json = identity
        .open_at_rest(&at_rest_label(kind, id), sealed)
        .map_err(|_| anyhow::anyhow!("saved inner payload failed authentication"))?;
    let payload: pathweft_core::Payload = serde_json::from_slice(&json)?;
    payload.validate()?;
    ensure!(
        !matches!(payload, pathweft_core::Payload::Redelivery { .. }),
        "a redelivery wrapper is never stored as an inner payload"
    );
    Ok(payload)
}

/// Structural check done on load, before any key is available (outbox) or any decryption.
pub(crate) fn check_inner_size(sealed: &[u8]) -> Result<()> {
    ensure!(
        (MIN_INNER_SEALED_BYTES..=MAX_INNER_SEALED_BYTES).contains(&sealed.len()),
        "invalid saved inner payload size"
    );
    Ok(())
}

/// `Option<Vec<u8>>` as an optional base64 string, so sealed bytes cost 4/3 of their size in
/// the JSON state file (a number array would cost about 3.6 times).
pub(crate) mod optional_base64 {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(
        bytes: &Option<Vec<u8>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match bytes {
            Some(bytes) => serializer.serialize_str(&STANDARD.encode(bytes)),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Vec<u8>>, D::Error> {
        Option::<String>::deserialize(deserializer)?
            .map(|encoded| STANDARD.decode(encoded).map_err(de::Error::custom))
            .transpose()
    }
}

/// Bytes that are always there, as a base64 string (see [`optional_base64`]).
pub(crate) mod base64_bytes {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let encoded = String::deserialize(deserializer)?;
        STANDARD.decode(encoded).map_err(de::Error::custom)
    }
}

/// Shown when a state file holds keys or node IDs from an identity that no longer exists
/// (identity v2: every old key is a single 32-byte key and every old node ID differs).
pub const OLDER_IDENTITY: &str = "this file belongs to an older identity; set it aside with `pathweft identity archive-old --dir <state dir>`";

/// Shown when an identity file is a version 1 (single-key) file. Such files are never
/// converted, overwritten or deleted, because converting would silently change the identity.
pub const OLD_SINGLE_KEY_IDENTITY: &str = "old single-key identity: create a new one with `pathweft identity new` (set the old files aside first with `pathweft identity archive-old --dir <state dir>`)";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentityFile {
    version: u8,
    seed: String,
}

impl Drop for IdentityFile {
    fn drop(&mut self) {
        self.seed.zeroize();
    }
}

/// Only the version number; every other field is ignored so no secret is copied around.
#[derive(Deserialize)]
struct IdentityVersion {
    version: u8,
}

const IDENTITY_FILE_LIMIT: usize = 4096;

pub fn private_directory(path: &Path) -> Result<()> {
    if !path.exists() {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .context("create private state directory")?;
    }
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink(),
        "state directory must be a real directory"
    );
    ensure!(
        metadata.permissions().mode() & 0o077 == 0,
        "state directory must be private (mode 0700)"
    );
    #[cfg(target_os = "macos")]
    exclude_from_backups(path);
    Ok(())
}

/// The attribute `tmutil addexclusion` sets: a sticky Time Machine exclusion that follows the
/// folder if it is moved.
#[cfg(target_os = "macos")]
const BACKUP_EXCLUDE_NAME: &[u8] = b"com.apple.metadata:com_apple_backup_excludeItem\0";
/// Its value, byte for byte as `tmutil addexclusion` writes it: a binary property list holding
/// the string "com.apple.backupd".
#[cfg(target_os = "macos")]
const BACKUP_EXCLUDE_VALUE: [u8; 61] = [
    0x62, 0x70, 0x6C, 0x69, 0x73, 0x74, 0x30, 0x30, 0x5F, 0x10, 0x11, 0x63, 0x6F, 0x6D, 0x2E, 0x61,
    0x70, 0x70, 0x6C, 0x65, 0x2E, 0x62, 0x61, 0x63, 0x6B, 0x75, 0x70, 0x64, 0x08, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1C,
];

/// macOS: keep keys, session files and saved messages out of Time Machine backups, where old
/// session keys would outlive their deletion (state-at-rest review R-2, PENDING S-15). Set only
/// when missing; best effort, because the folder is private either way and some filesystems have
/// no extended attributes.
#[cfg(target_os = "macos")]
fn exclude_from_backups(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    let name = BACKUP_EXCLUDE_NAME.as_ptr().cast();
    // SAFETY: `c_path` and `name` are NUL-terminated and outlive both calls; the query passes a
    // null buffer of length 0, and the set passes the value with its exact length.
    unsafe {
        if libc::getxattr(
            c_path.as_ptr(),
            name,
            std::ptr::null_mut(),
            0,
            0,
            libc::XATTR_NOFOLLOW,
        ) >= 0
        {
            return;
        }
        libc::setxattr(
            c_path.as_ptr(),
            name,
            BACKUP_EXCLUDE_VALUE.as_ptr().cast(),
            BACKUP_EXCLUDE_VALUE.len(),
            0,
            libc::XATTR_NOFOLLOW,
        );
    }
}

/// Check that `path` is a node's local socket before a client sends anything to it: a socket owned
/// by this user, in a folder owned by this user that nobody else can enter or write. A node only
/// ever binds its sockets in such a folder, so anything else (for example a socket another user
/// planted in `/tmp`) is refused before a message or invite card is sent (CLI review C-2, S-17).
pub fn check_node_socket(path: &Path) -> Result<()> {
    use std::os::unix::fs::FileTypeExt;
    // SAFETY: geteuid takes no arguments, cannot fail and touches no memory.
    let user = unsafe { libc::geteuid() };
    let socket = fs::symlink_metadata(path)
        .with_context(|| format!("no node socket at {}", path.display()))?;
    ensure!(
        socket.file_type().is_socket() && socket.uid() == user,
        "{} is not a node socket of this user",
        path.display()
    );
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let folder = fs::metadata(parent)?;
    ensure!(
        folder.is_dir() && folder.uid() == user && folder.permissions().mode() & 0o077 == 0,
        "{} is not in a private folder of this user, so it is not a node socket; \
         a node keeps its sockets in its private (0700) state folder",
        path.display()
    );
    Ok(())
}

pub fn save_identity(path: &Path, identity: &Identity) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
        && !parent.exists()
    {
        private_directory(parent)?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .context("create a new private identity file (existing files are never overwritten)")?;
    let data = IdentityFile {
        version: 2,
        seed: hex::encode(identity.seed_bytes()),
    };
    let bytes = pathweft_core::to_zeroizing_json(&data)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    Ok(())
}

fn read_identity_bytes(path: &Path) -> Result<Zeroizing<Vec<u8>>> {
    let metadata = fs::symlink_metadata(path).context("inspect identity file")?;
    ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "identity must be a regular file"
    );
    ensure!(
        metadata.permissions().mode() & 0o077 == 0,
        "identity file must be private (mode 0600)"
    );
    let bytes = read_sized(
        &mut fs::File::open(path)?,
        metadata.len(),
        IDENTITY_FILE_LIMIT,
    )?;
    ensure!(
        bytes.len() <= IDENTITY_FILE_LIMIT,
        "identity file exceeds size limit"
    );
    Ok(bytes)
}

/// The version of an identity file, or `None` if the content is not an identity file.
fn identity_version(bytes: &[u8]) -> Option<u8> {
    serde_json::from_slice::<IdentityVersion>(bytes)
        .ok()
        .map(|v| v.version)
}

pub fn load_identity(path: &Path) -> Result<Identity> {
    let bytes = read_identity_bytes(path)?;
    // A version 1 file (a bare X25519 secret) is rejected without being touched.
    ensure!(
        identity_version(&bytes) != Some(1),
        "{OLD_SINGLE_KEY_IDENTITY}"
    );
    let data: IdentityFile = serde_json::from_slice(&bytes).context("invalid identity format")?;
    ensure!(data.version == 2, "unsupported identity file version");
    let decoded =
        Zeroizing::new(hex::decode(&data.seed).context("invalid identity seed encoding")?);
    ensure!(decoded.len() == 32, "identity seed must be 32 bytes");
    let mut seed = Zeroizing::new([0_u8; 32]);
    seed.copy_from_slice(&decoded);
    Identity::from_seed(*seed).map_err(Into::into)
}

/// Files a node keeps next to its control socket that are bound to its identity: the suffixes
/// are the ones passed to `state_path` by the inbox, outbox, discovery counters, app registry
/// and mailbox store. A `.tmp-<node id>` suffix marks an interrupted write of the same file.
const BOUND_STATE_SUFFIXES: [&str; 10] = [
    ".inbox.json",
    ".outbox.json",
    ".discovery.json",
    ".apps.json",
    ".mailbox.json",
    ".mailbox-client.json",
    ".blocks.json",
    ".blocks-local.json",
    ".mailbox-drops.json",
    ".mailbox-advertisements.json",
];

fn is_bound_state_name(name: &str) -> bool {
    BOUND_STATE_SUFFIXES
        .iter()
        .any(|suffix| name.ends_with(suffix) || name.contains(&format!("{suffix}.tmp-")))
}

/// Set a node's old-identity state aside. Looks only at the top level of `state_dir` and
/// MOVES (never deletes, copies over or rewrites) into a new private subfolder
/// `old-identity-<UTC date>`:
///
/// - every version 1 identity file (any `*.key` file whose content is a v1 identity), and
/// - every file bound to the old identity: `*.inbox.json`, `*.outbox.json`, `*.discovery.json`,
///   `*.apps.json` and `*.mailbox.json` (and their `.tmp-*` leftovers).
///
/// It refuses to run when no v1 identity file is present, when a current (v2) identity file is
/// present (its state files could not be told apart from the old ones), or when a node holding
/// the state lock is running. State files are moved before identity files so a failure part-way
/// can be retried. Config files, feed stores (independent keys), sockets and lock files stay.
pub fn archive_old_identity(state_dir: &Path) -> Result<PathBuf> {
    let metadata = fs::symlink_metadata(state_dir).context("inspect state directory")?;
    ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink(),
        "state directory must be a real directory"
    );
    private_directory(state_dir)?;
    let mut old_identities = Vec::new();
    let mut state = Vec::new();
    let mut locks = Vec::new();
    for entry in fs::read_dir(state_dir).context("list state directory")? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let path = entry.path();
        let kind = fs::symlink_metadata(&path)?;
        if !kind.is_file() || kind.file_type().is_symlink() {
            continue;
        }
        if name.ends_with(".key") {
            match identity_version(&read_identity_bytes(&path)?) {
                Some(1) => old_identities.push((name, path)),
                Some(2) => bail!(
                    "{name} is a current identity; archive-old only runs on a directory whose identities are all old"
                ),
                _ => {}
            }
        } else if name.ends_with(".lock") {
            locks.push(path);
        } else if is_bound_state_name(&name) {
            state.push((name, path));
        }
    }
    ensure!(
        !old_identities.is_empty(),
        "no old single-key identity found in {}; nothing to archive",
        state_dir.display()
    );
    for lock in locks {
        if let Ok(file) = fs::File::open(&lock)
            && matches!(file.try_lock(), Err(fs::TryLockError::WouldBlock))
        {
            bail!("a node is running on this state directory; stop it first");
        }
    }
    let target = archive_directory(state_dir)?;
    for (name, path) in state.into_iter().chain(old_identities) {
        move_without_overwriting(&path, &target.join(&name))
            .with_context(|| format!("move {name} into {}", target.display()))?;
    }
    fs::File::open(&target)?.sync_all()?;
    fs::File::open(state_dir)?.sync_all()?;
    Ok(target)
}

/// Create `old-identity-<UTC date>` (adding `-2`, `-3`, ... if the name is taken), mode 0700.
fn archive_directory(state_dir: &Path) -> Result<PathBuf> {
    let date = utc_date()?;
    for attempt in 1..=99 {
        let name = if attempt == 1 {
            format!("old-identity-{date}")
        } else {
            format!("old-identity-{date}-{attempt}")
        };
        let path = state_dir.join(name);
        match DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).context("create the old-identity folder"),
        }
    }
    bail!("too many old-identity folders already exist")
}

/// `rename` replaces an existing target silently; archive moves must never do that.
fn move_without_overwriting(from: &Path, to: &Path) -> Result<()> {
    ensure!(
        fs::symlink_metadata(to).is_err(),
        "{} already exists",
        to.display()
    );
    fs::rename(from, to)?;
    Ok(())
}

fn utc_date() -> Result<String> {
    let days = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .context("system clock is before 1970")?
        .as_secs()
        / 86_400;
    let (year, month, day) = civil_from_days(days as i64);
    Ok(format!("{year:04}-{month:02}-{day:02}"))
}

/// Days since 1970-01-01 to a proleptic Gregorian date (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {

    #[test]
    fn private_files_are_read_without_growing_the_buffer() {
        // Security review K-1 (S-18): a buffer that grows leaves copies of secrets behind.
        // Capacity only changes on reallocation, so an unchanged capacity proves none happened.
        for size in [0_usize, 1, 31, 32, 33, 4096, 300_000] {
            let data = vec![b'7'; size];
            let bytes = read_sized(&mut data.as_slice(), size as u64, 2 * 1024 * 1024).unwrap();
            assert_eq!(*bytes, data);
            assert_eq!(bytes.capacity(), size + 1, "size {size}");
        }
        // Larger than the limit: reads limit + 1 bytes, which the caller refuses.
        let data = vec![b'7'; 100];
        let bytes = read_sized(&mut data.as_slice(), 100, 10).unwrap();
        assert_eq!(bytes.len(), 11);
    }
    use super::*;

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            let path = PathBuf::from(format!("/tmp/pw-storage-{}", uuid::Uuid::new_v4().simple()));
            private_directory(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write(path: &Path, text: &str) {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .unwrap();
        file.write_all(text.as_bytes()).unwrap();
    }

    const OLD_IDENTITY: &str = r#"{"version":1,"secret_key":"0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20"}"#;

    /// S-15 (state-at-rest review R-2): a private state folder is excluded from Time Machine with
    /// the exact attribute `tmutil addexclusion` writes.
    #[cfg(target_os = "macos")]
    #[test]
    fn private_folders_are_excluded_from_time_machine() {
        use std::os::unix::ffi::OsStrExt;
        let dir = Dir::new();
        let read = || {
            let c_path = std::ffi::CString::new(dir.0.as_os_str().as_bytes()).unwrap();
            let mut value = [0_u8; 128];
            // SAFETY: NUL-terminated strings; the buffer length is passed with the buffer.
            let n = unsafe {
                libc::getxattr(
                    c_path.as_ptr(),
                    BACKUP_EXCLUDE_NAME.as_ptr().cast(),
                    value.as_mut_ptr().cast(),
                    value.len(),
                    0,
                    libc::XATTR_NOFOLLOW,
                )
            };
            (n >= 0).then(|| value[..n as usize].to_vec())
        };
        assert_eq!(read(), Some(BACKUP_EXCLUDE_VALUE.to_vec()));
        // Opening the folder again leaves the attribute as it is.
        private_directory(&dir.0).unwrap();
        assert_eq!(read(), Some(BACKUP_EXCLUDE_VALUE.to_vec()));
    }

    #[test]
    fn a_node_socket_must_be_ours_and_in_a_private_folder() {
        let dir = Dir::new();
        let path = dir.0.join("node.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        check_node_socket(&path).unwrap();
        fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            check_node_socket(&path).is_err(),
            "others can enter the folder"
        );
        fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o700)).unwrap();
        let file = dir.0.join("plain");
        write(&file, "x");
        assert!(check_node_socket(&file).is_err(), "not a socket");
        assert!(check_node_socket(&dir.0.join("missing.sock")).is_err());
    }

    #[test]
    fn identity_file_v2_round_trips_with_permissions() {
        let dir = Dir::new();
        let path = dir.0.join("id.key");
        let identity = Identity::generate().unwrap();
        save_identity(&path, &identity).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            format!(
                r#"{{"version":2,"seed":"{}"}}"#,
                hex::encode(identity.seed_bytes())
            )
        );
        let loaded = load_identity(&path).unwrap();
        assert_eq!(loaded.id(), identity.id());
        assert_eq!(loaded.public_key(), identity.public_key());
        // Never overwritten.
        assert!(save_identity(&path, &Identity::generate().unwrap()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn identity_file_checks_permissions_and_symlinks() {
        let dir = Dir::new();
        let path = dir.0.join("id.key");
        save_identity(&path, &Identity::generate().unwrap()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load_identity(&path).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let link = dir.0.join("link.key");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(load_identity(&link).is_err());
    }

    #[test]
    fn version_1_identity_is_rejected_and_never_modified() {
        let dir = Dir::new();
        let path = dir.0.join("id.key");
        write(&path, OLD_IDENTITY);
        let error = load_identity(&path).err().unwrap().to_string();
        assert!(
            error.starts_with(
                "old single-key identity: create a new one with `pathweft identity new`"
            ),
            "{error}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), OLD_IDENTITY);
        // A bare seed in a v1 file is not accepted as a v2 identity either.
        let wrong = dir.0.join("wrong.key");
        write(&wrong, r#"{"version":2,"secret_key":"00"}"#);
        assert!(load_identity(&wrong).is_err());
    }

    #[test]
    fn archive_moves_old_state_and_never_deletes() {
        let dir = Dir::new();
        let root = &dir.0;
        let files = [
            ("identity.key", OLD_IDENTITY),
            ("mailbox.key", OLD_IDENTITY),
            ("control.sock.inbox.json", "inbox"),
            ("control.sock.outbox.json", "outbox"),
            ("control.sock.discovery.json", "discovery"),
            ("control.sock.apps.json", "apps"),
            ("control.sock.mailbox.json", "mailbox"),
            ("control.sock.blocks.json", "blocks"),
            ("control.sock.mailbox-drops.json", "drops"),
            ("control.sock.mailbox-advertisements.json", "advertisements"),
            ("control.sock.inbox.json.tmp-abcd", "leftover"),
        ];
        for (name, text) in files {
            write(&root.join(name), text);
        }
        write(&root.join("config.json"), "{}");
        write(&root.join("control.sock.lock"), "");
        let archive = archive_old_identity(root).unwrap();
        assert!(
            archive
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("old-identity-")
        );
        assert_eq!(
            fs::metadata(&archive).unwrap().permissions().mode() & 0o777,
            0o700
        );
        for (name, text) in files {
            assert!(!root.join(name).exists(), "{name} was not moved");
            assert_eq!(fs::read_to_string(archive.join(name)).unwrap(), text);
        }
        assert!(root.join("config.json").exists());
        assert!(root.join("control.sock.lock").exists());
        // Nothing old left: a second run does nothing.
        assert!(archive_old_identity(root).is_err());
        // A fresh identity works and a second archive folder never overwrites the first.
        save_identity(&root.join("identity.key"), &Identity::generate().unwrap()).unwrap();
        assert!(archive_old_identity(root).is_err());
    }

    #[test]
    fn archive_refuses_a_current_identity_and_picks_a_fresh_folder_name() {
        let dir = Dir::new();
        let root = &dir.0;
        write(&root.join("old.key"), OLD_IDENTITY);
        save_identity(&root.join("new.key"), &Identity::generate().unwrap()).unwrap();
        write(&root.join("a.sock.inbox.json"), "x");
        assert!(archive_old_identity(root).is_err());
        assert!(root.join("old.key").exists() && root.join("a.sock.inbox.json").exists());
        fs::remove_file(root.join("new.key")).unwrap();
        let first = archive_old_identity(root).unwrap();
        write(&root.join("old.key"), OLD_IDENTITY);
        let second = archive_old_identity(root).unwrap();
        assert_ne!(first, second);
        assert!(first.join("old.key").exists() && second.join("old.key").exists());
    }

    #[test]
    fn utc_date_conversion_matches_known_days() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_411), (2025, 11, 19));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
    }
}
