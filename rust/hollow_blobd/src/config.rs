//! Operator settings: one `.env` block of `BLOBD_*` variables. Every setting that
//! changes who can reach the node or how it stores data must be named; a typo or
//! an unknown `BLOBD_*` name refuses to start rather than run on a default.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;

use crate::blobfmt::CHUNK_PLAIN;

pub const MIB: u64 = 1024 * 1024;
pub const GIB: u64 = 1024 * MIB;
/// The direct-send limit in the app; a node never takes less than this.
pub const FILE_LIMIT_FLOOR_MB: u64 = 34;
pub const FILE_LIMIT_DEFAULT_MB: u64 = 500;

/// Daily write budgets (node UTC day); every write is charged to its device, its
/// lineage and the scope at once. Operator settings only, never set over HTTP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budgets {
    pub device_bytes: u64,
    pub device_writes: u64,
    pub lineage_bytes: u64,
    pub lineage_writes: u64,
    pub scope_bytes: u64,
    pub scope_writes: u64,
}

/// Placeholders until Vitalik settles Q5 (S3 DESIGN_V2 A8); the ONE place they live.
pub const DEFAULT_BUDGETS: Budgets = Budgets {
    device_bytes: 8 * GIB,
    device_writes: 2_000,
    lineage_bytes: 8 * GIB,
    lineage_writes: 2_000,
    scope_bytes: 32 * GIB,
    scope_writes: 8_000,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tls {
    /// The node terminates TLS itself with the operator's certificate pair.
    Rustls { cert: PathBuf, key: PathBuf },
    /// Plain HTTP for a reverse proxy in front. Never the default.
    Off,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub data: PathBuf,
    pub listen: SocketAddr,
    pub tls: Tls,
    pub public_url: String,
    /// The operator's ceiling. `/admin/config` may lower the working quota, never raise it past this.
    pub quota_bytes: u64,
    /// Largest file the node takes, judged on its PADDED plaintext length (what the blob seals,
    /// `blob::padded_len`; both ends compare that, N1); None = no limit (decision 32).
    pub max_file_bytes: Option<u64>,
    pub node_key_file: PathBuf,
    pub budgets: Budgets,
    pub max_connections: usize,
    /// Open connections one address (v4, or v6 /64) may hold; None behind a proxy,
    /// where every connection comes from the proxy's address.
    pub conns_per_ip: Option<usize>,
    pub debug_log: bool,
    /// A connection with no request in flight this long is closed. Not an operator
    /// setting; tests shorten it.
    pub conn_idle: std::time::Duration,
    /// A connection is closed gracefully at this age, whatever it is doing.
    pub conn_max_age: std::time::Duration,
}

pub const CONN_IDLE: std::time::Duration = std::time::Duration::from_secs(30);
pub const CONN_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(3600);

const KNOWN: &[&str] = &[
    "BLOBD_DATA",
    "BLOBD_LISTEN",
    "BLOBD_TLS",
    "BLOBD_TLS_CERT",
    "BLOBD_TLS_KEY",
    "BLOBD_PUBLIC_URL",
    "BLOBD_QUOTA_GB",
    "BLOBD_MAX_FILE_MB",
    "BLOBD_NODE_KEY",
    "BLOBD_DEVICE_DAILY_GB",
    "BLOBD_DEVICE_DAILY_WRITES",
    "BLOBD_LINEAGE_DAILY_GB",
    "BLOBD_LINEAGE_DAILY_WRITES",
    "BLOBD_SCOPE_DAILY_GB",
    "BLOBD_SCOPE_DAILY_WRITES",
    "BLOBD_MAX_CONNECTIONS",
    "BLOBD_CONNECTIONS_PER_IP",
    "BLOBD_LOG",
];

impl Config {
    pub fn from_env() -> Result<Config, String> {
        let vars: BTreeMap<String, String> =
            std::env::vars().filter(|(k, _)| k.starts_with("BLOBD_")).collect();
        Config::from_vars(&vars)
    }

    pub fn from_vars(vars: &BTreeMap<String, String>) -> Result<Config, String> {
        for k in vars.keys() {
            if !KNOWN.contains(&k.as_str()) {
                return Err(format!("unknown setting {k}"));
            }
        }
        let get = |k: &str| vars.get(k).map(|v| v.trim()).filter(|v| !v.is_empty());
        let need = |k: &str| get(k).ok_or_else(|| format!("{k} is required"));

        let data = PathBuf::from(get("BLOBD_DATA").unwrap_or("/var/lib/hollow-blobd"));
        if !data.is_absolute() {
            return Err("BLOBD_DATA must be an absolute path".into());
        }
        let tls = match need("BLOBD_TLS")? {
            "on" => Tls::Rustls {
                cert: abs_path(need("BLOBD_TLS_CERT")?, "BLOBD_TLS_CERT")?,
                key: abs_path(need("BLOBD_TLS_KEY")?, "BLOBD_TLS_KEY")?,
            },
            "off" => {
                if get("BLOBD_TLS_CERT").is_some() || get("BLOBD_TLS_KEY").is_some() {
                    return Err("BLOBD_TLS=off but a certificate is set".into());
                }
                Tls::Off
            }
            _ => return Err("BLOBD_TLS must be on or off".into()),
        };
        let default_listen = if tls == Tls::Off { "127.0.0.1:8090" } else { "0.0.0.0:8443" };
        let listen: SocketAddr = get("BLOBD_LISTEN")
            .unwrap_or(default_listen)
            .parse()
            .map_err(|_| "BLOBD_LISTEN must be an address:port".to_string())?;
        let public_url = parse_public_url(need("BLOBD_PUBLIC_URL")?)?;
        let quota_gb = parse_u64(need("BLOBD_QUOTA_GB")?, "BLOBD_QUOTA_GB")?;
        if quota_gb == 0 {
            return Err("BLOBD_QUOTA_GB must be at least 1".into());
        }
        let quota_bytes = quota_gb.checked_mul(GIB).ok_or("BLOBD_QUOTA_GB is too large")?;
        let max_file_bytes = parse_file_limit(get("BLOBD_MAX_FILE_MB"))?;
        let node_key_file = match get("BLOBD_NODE_KEY") {
            Some(p) => abs_path(p, "BLOBD_NODE_KEY")?,
            None => data.join("node.key"),
        };
        let gb = |k: &str, d: u64| -> Result<u64, String> {
            match get(k) {
                Some(v) => parse_u64(v, k)?.checked_mul(GIB).ok_or(format!("{k} is too large")),
                None => Ok(d),
            }
        };
        let n = |k: &str, d: u64| -> Result<u64, String> { get(k).map_or(Ok(d), |v| parse_u64(v, k)) };
        let d = DEFAULT_BUDGETS;
        let budgets = Budgets {
            device_bytes: gb("BLOBD_DEVICE_DAILY_GB", d.device_bytes)?,
            device_writes: n("BLOBD_DEVICE_DAILY_WRITES", d.device_writes)?,
            lineage_bytes: gb("BLOBD_LINEAGE_DAILY_GB", d.lineage_bytes)?,
            lineage_writes: n("BLOBD_LINEAGE_DAILY_WRITES", d.lineage_writes)?,
            scope_bytes: gb("BLOBD_SCOPE_DAILY_GB", d.scope_bytes)?,
            scope_writes: n("BLOBD_SCOPE_DAILY_WRITES", d.scope_writes)?,
        };
        let max_connections = match get("BLOBD_MAX_CONNECTIONS") {
            Some(v) => parse_u64(v, "BLOBD_MAX_CONNECTIONS")?.clamp(1, 1 << 20) as usize,
            None => 1024,
        };
        let conns_per_ip = match get("BLOBD_CONNECTIONS_PER_IP") {
            Some("none") => None,
            Some(v) => Some(parse_u64(v, "BLOBD_CONNECTIONS_PER_IP")?.clamp(1, 1 << 20) as usize),
            None if tls == Tls::Off => None,
            None => Some(64),
        };
        let debug_log = match get("BLOBD_LOG").unwrap_or("info") {
            "info" => false,
            "debug" => true,
            _ => return Err("BLOBD_LOG must be info or debug".into()),
        };
        Ok(Config {
            data,
            listen,
            tls,
            public_url,
            quota_bytes,
            max_file_bytes,
            node_key_file,
            budgets,
            max_connections,
            conns_per_ip,
            debug_log,
            conn_idle: CONN_IDLE,
            conn_max_age: CONN_MAX_AGE,
        })
    }
}

fn abs_path(v: &str, name: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(v);
    if p.is_absolute() { Ok(p) } else { Err(format!("{name} must be an absolute path")) }
}

fn parse_u64(v: &str, name: &str) -> Result<u64, String> {
    if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("{name} must be a whole number"));
    }
    v.parse().map_err(|_| format!("{name} is too large"))
}

/// Decision 32: 500 MB by default, never below the 34 MB direct-send limit, `none` = no limit.
pub fn parse_file_limit(v: Option<&str>) -> Result<Option<u64>, String> {
    let mb = match v {
        None => FILE_LIMIT_DEFAULT_MB,
        Some(s) if s.eq_ignore_ascii_case("none") => return Ok(None),
        Some(s) => parse_u64(s, "BLOBD_MAX_FILE_MB")?,
    };
    if mb < FILE_LIMIT_FLOOR_MB {
        return Err(format!("BLOBD_MAX_FILE_MB must be at least {FILE_LIMIT_FLOOR_MB} (or none)"));
    }
    // Past the format's own cap the limit means nothing; keep the arithmetic in range.
    let max_plain = crate::blobfmt::MAX_CHUNKS * CHUNK_PLAIN;
    Ok(Some(mb.saturating_mul(MIB).min(max_plain)))
}

fn parse_public_url(v: &str) -> Result<String, String> {
    let rest = v.strip_prefix("https://").ok_or("BLOBD_PUBLIC_URL must start with https://")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if rest.contains('/') {
        // Requests sign the path as sent; a proxy prefix would change it under the signature.
        return Err("BLOBD_PUBLIC_URL must be https://host[:port] with no path".into());
    }
    let host = rest;
    if host.is_empty()
        || host.contains('@')
        || !rest.bytes().all(|b| b.is_ascii_graphic())
        || rest.contains('?')
        || rest.contains('#')
    {
        return Err("BLOBD_PUBLIC_URL must be https://host[:port]".into());
    }
    Ok(v.trim_end_matches('/').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> BTreeMap<String, String> {
        [
            ("BLOBD_TLS", "off"),
            ("BLOBD_PUBLIC_URL", "https://storage.example.org"),
            ("BLOBD_QUOTA_GB", "10"),
            ("BLOBD_DATA", "/var/lib/hollow-blobd"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }

    fn with(k: &str, v: &str) -> Result<Config, String> {
        let mut m = base();
        m.insert(k.into(), v.into());
        Config::from_vars(&m)
    }

    #[test]
    fn defaults() {
        let c = Config::from_vars(&base()).unwrap();
        assert_eq!(c.max_file_bytes, Some(500 * MIB));
        assert_eq!(c.quota_bytes, 10 * GIB);
        assert_eq!(c.listen.to_string(), "127.0.0.1:8090");
        assert_eq!(c.budgets, DEFAULT_BUDGETS);
        assert_eq!(with("BLOBD_SCOPE_DAILY_WRITES", "9").unwrap().budgets.scope_writes, 9);
        assert_eq!(with("BLOBD_LINEAGE_DAILY_GB", "2").unwrap().budgets.lineage_bytes, 2 * GIB);
        assert_eq!(c.conns_per_ip, None, "plain http sits behind a proxy");
        assert_eq!(with("BLOBD_CONNECTIONS_PER_IP", "8").unwrap().conns_per_ip, Some(8));
    }

    #[test]
    fn tls_must_be_named() {
        let mut m = base();
        m.remove("BLOBD_TLS");
        assert!(Config::from_vars(&m).is_err());
        assert!(with("BLOBD_TLS", "yes").is_err());
        assert!(with("BLOBD_TLS", "on").is_err(), "on needs a certificate pair");
        let mut m = base();
        m.insert("BLOBD_TLS".into(), "on".into());
        m.insert("BLOBD_TLS_CERT".into(), "/etc/c.pem".into());
        m.insert("BLOBD_TLS_KEY".into(), "/etc/k.pem".into());
        assert_eq!(Config::from_vars(&m).unwrap().listen.to_string(), "0.0.0.0:8443");
        assert_eq!(Config::from_vars(&m).unwrap().conns_per_ip, Some(64));
        m.insert("BLOBD_TLS_KEY".into(), "k.pem".into());
        assert!(Config::from_vars(&m).is_err(), "relative paths refused");
    }

    #[test]
    fn file_limit_floor_and_none() {
        assert_eq!(with("BLOBD_MAX_FILE_MB", "none").unwrap().max_file_bytes, None);
        assert_eq!(with("BLOBD_MAX_FILE_MB", "34").unwrap().max_file_bytes, Some(34 * MIB));
        assert!(with("BLOBD_MAX_FILE_MB", "33").is_err());
        assert!(with("BLOBD_MAX_FILE_MB", "0").is_err());
        assert!(with("BLOBD_MAX_FILE_MB", "-1").is_err());
        assert!(with("BLOBD_MAX_FILE_MB", "50.5").is_err());
        assert_eq!(with("BLOBD_MAX_FILE_MB", "20000").unwrap().max_file_bytes, Some(20000 * MIB));
        assert!(with("BLOBD_MAX_FILE_MB", "99999999999999999999999").is_err());
    }

    #[test]
    fn unknown_settings_and_bad_values_refuse() {
        assert!(with("BLOBD_QUOTA", "10").is_err());
        assert!(with("BLOBD_QUOTA_GB", "0").is_err());
        assert!(with("BLOBD_QUOTA_GB", "18446744073709551615").is_err());
        assert!(with("BLOBD_PUBLIC_URL", "http://x.org").is_err());
        assert!(with("BLOBD_PUBLIC_URL", "https://u:p@x.org").is_err());
        assert!(with("BLOBD_PUBLIC_URL", "https://").is_err());
        assert!(with("BLOBD_SCOPE", "personal:abc").is_err(), "the scope comes from the claim, never a setting");
        assert!(with("BLOBD_PUBLIC_URL", "https://x.org/blobs").is_err());
        assert!(with("BLOBD_PUBLIC_URL", "https://x.org/").is_ok());
        assert!(with("BLOBD_PUBLIC_URL", "https://x.org:8443").is_ok());
        assert!(with("BLOBD_DATA", "relative/dir").is_err());
        assert!(with("BLOBD_LOG", "trace").is_err());
    }
}
