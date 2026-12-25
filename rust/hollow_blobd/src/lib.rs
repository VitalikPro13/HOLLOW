//! hollow-blobd: a storage node for Hollow's encrypted blobs (STORAGE_NODES_PLAN.md
//! sections 5, 7 and 9). It keeps ciphertext by id, serves byte ranges to anyone
//! holding an id, and takes writes only under a pass its authority accepts.

pub mod blobfmt;
pub mod config;
pub mod envelope;
pub mod http;
pub mod limits;
pub mod log;
pub mod range;
pub mod server;
pub mod store;

pub(crate) mod crypto;
pub(crate) mod identity;
pub(crate) mod node;

#[cfg(test)]
mod it;

use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use ed25519_dalek::SigningKey;

use crate::config::Config;
use crate::node::hbp_auth::{RosterAuthority, WriteAuthority};
use crate::store::{Store, StoreErr};

/// Unix seconds; injectable so tests can move time.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0))
}

/// Request counts for the hourly log line; nothing that names a blob or a person.
#[derive(Default)]
pub struct Stats {
    pub reads: AtomicU64,
    pub stored: AtomicU64,
    pub refused: AtomicU64,
}

/// Concurrent upload bodies (each buffers one 1 MiB chunk). Only counted devices
/// reach this pool; a stranger's admin body waits in [`limits::AdminSlots`].
pub const BODY_SLOTS: usize = 32;
/// Upload bodies one device may have open at once, so one pass cannot hold every slot.
pub const BODIES_PER_DEVICE: u32 = 4;
/// Upload bodies one lineage may have open at once, so a thief's puppets share its slots.
pub const BODIES_PER_LINEAGE: u32 = 8;

pub struct Node {
    pub cfg: Config,
    pub root: PathBuf,
    pub store: Arc<Mutex<Store>>,
    /// Whose turn at the store it is, first come first served ([`http::db`]).
    pub store_turn: Arc<tokio::sync::Mutex<()>>,
    authority: std::sync::RwLock<Box<dyn WriteAuthority>>,
    /// The authority state last written to (or read from) the index. Held across every
    /// admin change (judge, apply, write, install) and every reload, so the live
    /// authority and the saved one never differ once a change has answered.
    pub authority_saved: tokio::sync::Mutex<Vec<u8>>,
    pub nonces: crate::envelope::NonceCache,
    pub preauth: crate::limits::PreAuth,
    pub admin_slots: crate::limits::AdminSlots,
    pub roster_buckets: crate::limits::Buckets,
    pub node_key: SigningKey,
    pub node_pub: [u8; 32],
    pub clock: Clock,
    pub body_slots: Arc<tokio::sync::Semaphore>,
    pub device_bodies: Mutex<std::collections::HashMap<[u8; 32], u32>>,
    pub lineage_bodies: Mutex<std::collections::HashMap<String, u32>>,
    pub stats: Stats,
    pub status_cache: Mutex<Option<(u64, Bytes)>>,
}

impl Node {
    /// Opens the store and builds the node; the authority comes from the index.
    pub fn open(cfg: Config, node_key: SigningKey, clock: Clock) -> Result<Arc<Node>, String> {
        let mut store =
            Store::open(&cfg.data, cfg.quota_bytes).map_err(|e| format!("cannot open the data directory: {}", e.describe()))?;
        let (rows, files) = store.startup().map_err(|e| format!("cannot repair the index: {}", e.describe()))?;
        if rows + files > 0 {
            crate::info!("start: {rows} index rows and {files} files repaired");
        }
        // The start walked everything: the weekly pass must not do it again while it serves.
        store.kv_set("reconciled_at", &clock().to_le_bytes()).map_err(|e| format!("cannot write the index: {}", e.describe()))?;
        let persisted = store.kv_get("authority").map_err(|e| format!("cannot read the index: {}", e.describe()))?;
        let node_pub = *node_key.verifying_key().as_bytes();
        let authority = RosterAuthority::new(node_pub, persisted.as_deref());
        // Per-address counting needs real peer addresses: off behind a proxy, like the connection cap.
        let per_address = cfg.conns_per_ip.is_some();
        let preauth = crate::limits::PreAuth::new(per_address);
        Ok(Arc::new(Node {
            root: cfg.data.clone(),
            cfg,
            store: Arc::new(Mutex::new(store)),
            store_turn: Default::default(),
            authority: std::sync::RwLock::new(Box::new(authority)),
            authority_saved: tokio::sync::Mutex::new(persisted.unwrap_or_default()),
            nonces: Default::default(),
            preauth,
            admin_slots: crate::limits::AdminSlots::new(per_address),
            roster_buckets: Default::default(),
            node_key,
            node_pub,
            clock,
            body_slots: Arc::new(tokio::sync::Semaphore::new(BODY_SLOTS)),
            device_bodies: Mutex::new(std::collections::HashMap::new()),
            lineage_bodies: Mutex::new(std::collections::HashMap::new()),
            stats: Stats::default(),
            status_cache: Mutex::new(None),
        }))
    }

    pub(crate) fn authority(&self) -> std::sync::RwLockReadGuard<'_, Box<dyn WriteAuthority>> {
        self.authority.read().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn authority_mut(&self) -> std::sync::RwLockWriteGuard<'_, Box<dyn WriteAuthority>> {
        self.authority.write().unwrap_or_else(|e| e.into_inner())
    }

    /// Picks up what the operator CLI wrote to the index (a setup token, a release).
    /// Only the maintenance loop calls it, never a request.
    pub async fn reload_authority_if_changed(self: &Arc<Self>) {
        let mut saved = self.authority_saved.lock().await;
        let Ok(Ok(current)) = tokio::task::spawn_blocking({
            let store = self.store.clone();
            move || store.lock().unwrap_or_else(|e| e.into_inner()).kv_get("authority")
        })
        .await
        else {
            return;
        };
        let current = current.unwrap_or_default();
        if *saved != current {
            let auth = Box::new(self.authority_copy(&current));
            self.install_authority(&mut saved, auth, current);
        }
    }

    /// Makes `auth` (whose saved form is `state`) the live authority and the saved one at once.
    pub(crate) fn install_authority(&self, saved: &mut Vec<u8>, auth: Box<dyn WriteAuthority>, state: Vec<u8>) {
        *self.authority_mut() = auth;
        *saved = state;
        *self.status_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// A copy of the live authority to apply a change to before it is saved.
    pub(crate) fn authority_copy(&self, saved: &[u8]) -> RosterAuthority {
        RosterAuthority::new(self.node_pub, Some(saved))
    }

    /// Writes `next` only if the index still holds `saved` (compare-and-set under the
    /// file lock the CLI takes too). `Err(Some(disk))`: the CLI changed it meanwhile.
    pub(crate) async fn save_authority(self: &Arc<Self>, saved: Vec<u8>, next: Vec<u8>) -> Result<Result<(), Vec<u8>>, StoreErr> {
        let store = self.store.clone();
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || {
            let s = store.lock().unwrap_or_else(|e| e.into_inner());
            with_authority_lock(&root, || {
                let disk = s.kv_get("authority")?.unwrap_or_default();
                if disk != saved {
                    return Ok(Err(disk));
                }
                s.kv_set("authority", &next)?;
                Ok(Ok(()))
            })
        })
        .await
        .unwrap_or(Err(StoreErr::Io(std::io::ErrorKind::Other)))
    }
}

/// Runs `f` holding the exclusive lock on `<data>/authority.lock`, the one lock the
/// service and the operator CLI both take around the authority row.
pub fn with_authority_lock<T>(root: &std::path::Path, f: impl FnOnce() -> Result<T, StoreErr>) -> Result<T, StoreErr> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let file = opts.open(root.join("authority.lock"))?;
    file.lock()?;
    let out = f();
    let _ = file.unlock();
    out
}

/// Operator CLI: mints a setup token while unclaimed (only the public half of the key it
/// seeds is stored, `hbp_auth::setup_signer`) and returns
/// it with the node fingerprint; refuses once claimed.
pub fn mint_setup_token(store: &Store, node_pub: &[u8; 32]) -> Result<(String, String), String> {
    let mut token = zeroize::Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut token[..]).map_err(|_| "no randomness source".to_string())?;
    let minted = with_authority_lock(store.root(), || {
        let persisted = store.kv_get("authority")?;
        let mut a = RosterAuthority::new(*node_pub, persisted.as_deref());
        if !a.set_setup_token(&token) {
            return Ok(false);
        }
        store.kv_set("authority", &a.export())?;
        Ok(true)
    })
    .map_err(|e| format!("cannot update the index: {}", e.describe()))?;
    if !minted {
        return Err("this node is already set up. To connect it from another device of yours, compare the fingerprint node-key prints. To set it up again from scratch, run release-owner first".into());
    }
    Ok((hex::encode(&token[..]), crate::node::hbp_auth::node_fingerprint(node_pub)))
}

/// Operator CLI: forget the owner; the node takes a new claim with a new token.
pub fn release_owner(store: &Store, node_pub: &[u8; 32]) -> Result<(), String> {
    with_authority_lock(store.root(), || {
        let persisted = store.kv_get("authority")?;
        let mut a = RosterAuthority::new(*node_pub, persisted.as_deref());
        a.release_owner();
        store.kv_set("authority", &a.export())
    })
    .map_err(|e| format!("cannot update the index: {}", e.describe()))
}

pub fn node_fingerprint(node_pub: &[u8; 32]) -> String {
    crate::node::hbp_auth::node_fingerprint(node_pub)
}

/// Loads the node's signing key, minting one (0600) on first start.
pub fn load_or_create_node_key(path: &std::path::Path) -> Result<SigningKey, String> {
    use zeroize::Zeroize;
    match std::fs::read(path) {
        Ok(mut bytes) => {
            let seed: Result<[u8; 32], _> = bytes.as_slice().try_into();
            bytes.zeroize();
            let mut seed = seed.map_err(|_| "the node key file must hold exactly 32 bytes".to_string())?;
            let key = SigningKey::from_bytes(&seed);
            seed.zeroize();
            Ok(key)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut seed = [0u8; 32];
            getrandom::fill(&mut seed).map_err(|_| "no randomness source".to_string())?;
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("cannot create the key directory: {:?}", e.kind()))?;
            }
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
            let written = opts.open(path).and_then(|mut f| {
                use std::io::Write;
                f.write_all(&seed)?;
                f.sync_all()
            });
            let key = SigningKey::from_bytes(&seed);
            seed.zeroize();
            written.map_err(|e| format!("cannot write the node key: {:?}", e.kind()))?;
            Ok(key)
        }
        Err(e) => Err(format!("cannot read the node key: {:?}", e.kind())),
    }
}
