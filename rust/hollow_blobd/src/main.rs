//! `hollow-blobd`                  serve (settings from BLOBD_* variables)
//! `hollow-blobd check`            validate the settings and exit
//! `hollow-blobd node-key`         print this node's public key and fingerprint (minting the key on first use)
//! `hollow-blobd setup-token`      mint the one-time claim token (unclaimed nodes only) and print it with the fingerprint
//! `hollow-blobd release-owner`    forget the owner; the node waits for a new claim
//! `hollow-blobd --version`        print the version, and the commit of a release build

use hollow_blobd::config::{Config, Tls};
use hollow_blobd::{Node, info, load_or_create_node_key, server, system_clock};

/// The commit a release build was made from (scripts/build_relay_binaries.sh);
/// a build by hand has none.
const COMMIT: Option<&str> = option_env!("HOLLOW_BLOBD_COMMIT");

fn fail(msg: &str) -> ! {
    hollow_blobd::log::emit("error", format_args!("{msg}"));
    std::process::exit(2);
}

fn out(line: &str) {
    let _ = std::io::Write::write_all(&mut std::io::stdout(), format!("{line}\n").as_bytes());
}

fn main() {
    let cmd = std::env::args().nth(1);
    // Before the settings, so a box that does not start can still say what it is.
    if matches!(cmd.as_deref(), Some("--version" | "-V")) {
        let version = env!("CARGO_PKG_VERSION");
        match COMMIT.filter(|c| !c.is_empty()) {
            Some(commit) => out(&format!("hollow-blobd {version} ({commit})")),
            None => out(&format!("hollow-blobd {version}")),
        }
        return;
    }
    let cfg = Config::from_env().unwrap_or_else(|e| fail(&e));
    hollow_blobd::log::set_debug(cfg.debug_log);
    let offline_store = |cfg: &Config| {
        hollow_blobd::store::Store::open(&cfg.data, cfg.quota_bytes).unwrap_or_else(|e| fail(&format!("cannot open the data directory: {}", e.describe())))
    };
    match cmd.as_deref() {
        None | Some("serve") => {}
        Some("check") => {
            if let Tls::Rustls { cert, key } = &cfg.tls {
                server::load_tls(cert, key).unwrap_or_else(|e| fail(&e));
            }
            info!("settings ok");
            return;
        }
        Some("node-key") => {
            let key = load_or_create_node_key(&cfg.node_key_file).unwrap_or_else(|e| fail(&e));
            let public = key.verifying_key().to_bytes();
            out(&hex::encode(public));
            out(&hollow_blobd::node_fingerprint(&public));
            return;
        }
        Some("setup-token") => {
            let key = load_or_create_node_key(&cfg.node_key_file).unwrap_or_else(|e| fail(&e));
            let store = offline_store(&cfg);
            // The token goes to this terminal only, never to the log.
            let (token, fingerprint) =
                hollow_blobd::mint_setup_token(&store, &key.verifying_key().to_bytes()).unwrap_or_else(|e| fail(&e));
            out(&format!("setup token: {token}"));
            out(&format!("box fingerprint: {fingerprint}"));
            return;
        }
        Some("release-owner") => {
            let key = load_or_create_node_key(&cfg.node_key_file).unwrap_or_else(|e| fail(&e));
            let store = offline_store(&cfg);
            hollow_blobd::release_owner(&store, &key.verifying_key().to_bytes()).unwrap_or_else(|e| fail(&e));
            info!("owner released; mint a new setup token to claim the box again");
            return;
        }
        Some(_) => fail("unknown command (serve, check, node-key, setup-token, release-owner, --version)"),
    }
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap_or_else(|_| fail("no runtime"));
    rt.block_on(async move {
        let key = load_or_create_node_key(&cfg.node_key_file).unwrap_or_else(|e| fail(&e));
        let tls = matches!(cfg.tls, Tls::Rustls { .. });
        let quota_gb = cfg.quota_bytes / hollow_blobd::config::GIB;
        let limit = cfg.max_file_bytes.map_or("none".to_string(), |b| format!("{} MB", b / hollow_blobd::config::MIB));
        let node = Node::open(cfg, key, system_clock()).unwrap_or_else(|e| fail(&e));
        let running = server::start(node).await.unwrap_or_else(|e| fail(&e));
        info!("serving ({}), quota {quota_gb} GB, file limit {limit}", if tls { "tls" } else { "plain http behind a proxy" });
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .unwrap_or_else(|_| fail("no signal handler"));
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        info!("stopping");
        running.shutdown().await;
    });
}
