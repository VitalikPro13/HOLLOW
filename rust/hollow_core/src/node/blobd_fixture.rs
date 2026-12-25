//! A real hollow-blobd in process, for the S7 harness tests (Unix: the node is Unix-only).
//! Reached at `friend.test` (a public name the test client maps to loopback), so offers
//! of it go out like a real public node's.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use hollow_blobd::config::{Config, Tls as NodeTls, CONN_IDLE, CONN_MAX_AGE, DEFAULT_BUDGETS, MIB};

use super::hbp_client::tests::{self as hbp, MapLookup, TlsMat};
use super::hbp_client::{HbpClient, Timeouts};
use super::node_offer::NodeAddr;
use crate::identity::native_identity::NativeKeypair;
use crate::identity::roster::Roster;

pub(crate) struct Blobd {
    pub port: u16,
    pub node: Arc<hollow_blobd::Node>,
    now: Arc<AtomicU64>,
    _running: Option<hollow_blobd::server::Running>,
    dir: crate::test_tmp::TestDir,
    tls: TlsMat,
    lookup: Arc<MapLookup>,
}

fn now_s() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

impl Blobd {
    pub(crate) async fn start(tweak: impl FnOnce(&mut Config)) -> Blobd {
        let tls = hbp::tls();
        let dir = crate::test_tmp::tempdir().unwrap();
        let data = dir.path().join("node");
        let mut cfg = Config {
            node_key_file: data.join("node.key"),
            data,
            listen: "127.0.0.1:0".parse().unwrap(),
            tls: NodeTls::Rustls { cert: tls.cert.clone(), key: tls.key.clone() },
            public_url: "https://friend.test/".into(),
            quota_bytes: 512 * MIB,
            max_file_bytes: None,
            budgets: DEFAULT_BUDGETS,
            max_connections: 64,
            conns_per_ip: None,
            debug_log: false,
            conn_idle: CONN_IDLE,
            conn_max_age: CONN_MAX_AGE,
        };
        tweak(&mut cfg);
        let now = Arc::new(AtomicU64::new(now_s()));
        let n2 = now.clone();
        let key = hollow_blobd::load_or_create_node_key(&cfg.node_key_file).unwrap();
        let node = hollow_blobd::Node::open(cfg, key, Arc::new(move || n2.load(Ordering::SeqCst))).unwrap();
        let running = hollow_blobd::server::start(node.clone()).await.unwrap();
        Blobd { port: running.addr.port(), node, now, _running: Some(running), dir, tls, lookup: Arc::new(MapLookup::default()) }
    }

    /// A device's client of this node (generous times: harness machines are busy).
    pub(crate) fn client(&self) -> HbpClient {
        let t = Timeouts {
            connect: std::time::Duration::from_secs(5),
            small: std::time::Duration::from_secs(20),
            idle: std::time::Duration::from_secs(20),
            bulk_base: std::time::Duration::from_secs(120),
            bulk_floor_bps: 64 * 1024,
        };
        hbp::client(&self.tls, &self.lookup, t)
    }

    pub(crate) fn endpoint(&self) -> String {
        format!("https://friend.test:{}/", self.port)
    }

    /// A one-time claim token, as `hollow-blobd setup-token` prints it.
    pub(crate) async fn setup_token(&self) -> String {
        let token = {
            let store = self.node.store.lock().unwrap();
            hollow_blobd::mint_setup_token(&store, &self.node.node_pub).unwrap().0
        };
        self.node.reload_authority_if_changed().await;
        token
    }

    /// `device` claims the node for the identity `roster` names; the key trusted on first use.
    pub(crate) async fn claim(&self, device: &NativeKeypair, roster: &Roster) -> NodeAddr {
        let token = self.setup_token().await;
        super::storage_nodes::claim(&self.client(), device, &self.endpoint(), &token, roster).await.expect("claim")
    }

    /// The roster of the identity that holds the node, as it saved it.
    pub(crate) fn owner_roster(&self) -> Option<Roster> {
        use super::hbp_auth::{RosterAuthority, WriteAuthority};
        let saved = self.node.store.lock().unwrap().kv_get("authority").ok().flatten();
        RosterAuthority::new(self.node.node_pub, saved.as_deref()).roster().cloned()
    }

    /// Blobs the node holds whole.
    pub(crate) fn blob_count(&self) -> usize {
        fn walk(p: &std::path::Path) -> usize {
            std::fs::read_dir(p).map_or(0, |rd| {
                rd.flatten().map(|e| if e.path().is_dir() { walk(&e.path()) } else { usize::from(!e.file_name().to_string_lossy().ends_with(".idx")) }).sum()
            })
        }
        walk(&self.dir.path().join("node").join("blobs"))
    }

    /// The node's clock (seconds).
    pub(crate) fn now_s(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }

    /// Another uploader's reservation takes the whole quota: the node says `accepting: false`
    /// until it frees room.
    pub(crate) fn fill_with_reservations(&self) {
        use hollow_blobd::store::{Ask, Kind, UPLOADER_COST};
        let quota = self.node.cfg.quota_bytes;
        let files = quota - UPLOADER_COST;
        let ask = Ask {
            upload: [0x5c; 16],
            blob: hollow_blobd::blobfmt::BlobId([0x5c; 32]),
            uploader: [0x5c; 32],
            files,
            kind: Kind::Multipart,
            total: files,
            parts: 1,
            now: self.now_s(),
            budgets: Vec::new(),
        };
        let mut st = self.node.store.lock().unwrap();
        while !st.reserve_step(&ask).expect("room").reserved {}
        drop(st);
        *self.node.status_cache.lock().unwrap() = None;
    }

    pub(crate) fn advance(&self, s: u64) {
        self.now.fetch_add(s, Ordering::SeqCst);
    }
}
