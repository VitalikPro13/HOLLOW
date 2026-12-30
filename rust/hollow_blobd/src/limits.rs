//! Small RAM tables that bound what one party can make the node do: the pre-auth
//! refusal counter per address share, the admin body slots for requests no counted
//! device signed, and the roster push/read bucket per device. All are bounded; none
//! is ever written to disk or a log.

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::net::IpAddr;
use std::sync::Mutex;

/// Pre-auth refusals one address share may cause per hour before it is refused outright.
pub const PREAUTH_PER_HOUR: u32 = 32;
/// Address shares tracked at once; a full table drops the lightest share, never one
/// that has earned a refusal.
pub const PREAUTH_SHARES: usize = 4096;
/// Admin bodies (claims, phrase and fresh-link pushes) read at once before any
/// counted device is established; one per address share.
pub const ADMIN_BODY_SLOTS: usize = 4;
/// Roster pushes and reads per device: a bucket of 6, one back every 10 s.
pub const BUCKET_SIZE: u32 = 6;
pub const BUCKET_REFILL_S: i64 = 10;

/// v4 /32 or v6 /48 (v4-mapped v6 unmapped first), as the share key.
fn share_bytes(ip: IpAddr) -> Vec<u8> {
    match ip {
        IpAddr::V4(v4) => v4.octets().to_vec(),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.octets().to_vec(),
            None => v6.octets()[..6].to_vec(),
        },
    }
}

struct Window {
    hour: i64,
    hasher: RandomState,
    counts: HashMap<u64, u32>,
}

/// Refusals before a device is established (steps 1-7 of every write and admin
/// route) counted per address share under an hourly keyed hash.
pub struct PreAuth {
    on: bool,
    w: Mutex<Window>,
}

impl PreAuth {
    /// Off behind a reverse proxy, where every request comes from the proxy's address.
    pub fn new(on: bool) -> PreAuth {
        PreAuth { on, w: Mutex::new(Window { hour: -1, hasher: RandomState::new(), counts: HashMap::new() }) }
    }

    fn key(w: &mut Window, ip: IpAddr, now: i64) -> u64 {
        let hour = now.div_euclid(3600);
        if hour != w.hour {
            // A new key each hour: last hour's shares cannot be linked to this hour's.
            *w = Window { hour, hasher: RandomState::new(), counts: HashMap::new() };
        }
        w.hasher.hash_one(share_bytes(ip))
    }

    pub fn blocked(&self, ip: Option<IpAddr>, now: i64) -> bool {
        let (true, Some(ip)) = (self.on, ip) else { return false };
        let mut w = self.w.lock().unwrap_or_else(|e| e.into_inner());
        let k = Self::key(&mut w, ip, now);
        w.counts.get(&k).is_some_and(|c| *c >= PREAUTH_PER_HOUR)
    }

    pub fn refused(&self, ip: Option<IpAddr>, now: i64) {
        let (true, Some(ip)) = (self.on, ip) else { return };
        let mut w = self.w.lock().unwrap_or_else(|e| e.into_inner());
        let k = Self::key(&mut w, ip, now);
        // The entry is the penalty: dropping the heaviest would forgive the worst offender.
        if !w.counts.contains_key(&k)
            && w.counts.len() >= PREAUTH_SHARES
            && let Some((&light, _)) = w.counts.iter().min_by_key(|(_, c)| **c)
        {
            w.counts.remove(&light);
        }
        *w.counts.entry(k).or_insert(0) += 1;
    }

    pub fn shares(&self) -> usize {
        self.w.lock().unwrap_or_else(|e| e.into_inner()).counts.len()
    }
}

/// Body slots for admin requests no counted device signed (a claim, a push the
/// phrase or a fresh link admits): their own small pool, never the upload pool, and
/// one slot per address share while the node sees real addresses.
pub struct AdminSlots {
    per_share: bool,
    sem: std::sync::Arc<tokio::sync::Semaphore>,
    held: std::sync::Arc<Mutex<std::collections::HashSet<Vec<u8>>>>,
}

/// One address share's claim on the pool, released on drop.
struct ShareHold {
    share: Vec<u8>,
    held: std::sync::Arc<Mutex<std::collections::HashSet<Vec<u8>>>>,
}

impl Drop for ShareHold {
    fn drop(&mut self) {
        self.held.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.share);
    }
}

/// A held admin slot, returned on drop.
pub struct AdminSlot {
    _share: Option<ShareHold>,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

impl AdminSlots {
    /// `per_share` off behind a reverse proxy, where every request has the proxy's address.
    pub fn new(per_share: bool) -> AdminSlots {
        AdminSlots {
            per_share,
            sem: std::sync::Arc::new(tokio::sync::Semaphore::new(ADMIN_BODY_SLOTS)),
            held: Default::default(),
        }
    }

    /// A slot, or None when this share already holds one or none frees within `wait`.
    pub async fn take(&self, ip: Option<IpAddr>, wait: std::time::Duration) -> Option<AdminSlot> {
        let share = match (self.per_share, ip) {
            (true, Some(ip)) => {
                let share = share_bytes(ip);
                if !self.held.lock().unwrap_or_else(|e| e.into_inner()).insert(share.clone()) {
                    return None;
                }
                Some(ShareHold { share, held: self.held.clone() })
            }
            _ => None,
        };
        let permit = tokio::time::timeout(wait, self.sem.clone().acquire_owned()).await.ok()?.ok()?;
        Some(AdminSlot { _share: share, _permit: permit })
    }
}

/// Token buckets per verified device; entries exist only for devices the roster
/// admitted, so the table is bounded by the roster.
#[derive(Default)]
pub struct Buckets {
    m: Mutex<HashMap<String, (u32, i64)>>,
}

impl Buckets {
    fn level(entry: Option<&(u32, i64)>, now: i64) -> (u32, i64) {
        match entry {
            None => (BUCKET_SIZE, now),
            Some(&(tokens, at)) => {
                let back = (now.saturating_sub(at) / BUCKET_REFILL_S).max(0) as u32;
                let tokens = tokens.saturating_add(back).min(BUCKET_SIZE);
                (tokens, if back > 0 { at + back as i64 * BUCKET_REFILL_S } else { at })
            }
        }
    }

    /// Whether the device has a token, without taking one.
    pub fn has(&self, device: &str, now: i64) -> bool {
        let m = self.m.lock().unwrap_or_else(|e| e.into_inner());
        Self::level(m.get(device), now).0 > 0
    }

    pub fn take(&self, device: &str, now: i64) -> bool {
        let mut m = self.m.lock().unwrap_or_else(|e| e.into_inner());
        let (tokens, at) = Self::level(m.get(device), now);
        if tokens == 0 {
            m.insert(device.to_string(), (0, at));
            return false;
        }
        m.insert(device.to_string(), (tokens - 1, at));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preauth_counts_per_share_and_resets_hourly() {
        let p = PreAuth::new(true);
        let a: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let same48: IpAddr = "2001:db8:1:ffff::9".parse().unwrap();
        let other: IpAddr = "2001:db8:2::1".parse().unwrap();
        for _ in 0..PREAUTH_PER_HOUR {
            assert!(!p.blocked(Some(a), 0));
            p.refused(Some(a), 0);
        }
        assert!(p.blocked(Some(a), 10));
        assert!(p.blocked(Some(same48), 10), "a /48 is one share");
        assert!(!p.blocked(Some(other), 10));
        assert!(!p.blocked(Some(a), 3600), "a new hour starts clean");
        let off = PreAuth::new(false);
        for _ in 0..100 {
            off.refused(Some(a), 0);
        }
        assert!(!off.blocked(Some(a), 0));
    }

    #[test]
    fn a_full_preauth_table_never_forgives_the_worst_offender() {
        let p = PreAuth::new(true);
        let heavy: IpAddr = "192.0.2.1".parse().unwrap();
        for _ in 0..PREAUTH_PER_HOUR {
            p.refused(Some(heavy), 0);
        }
        for i in 0..(PREAUTH_SHARES as u32 - 1) {
            p.refused(Some(IpAddr::V4(std::net::Ipv4Addr::from(0x0a00_0000 + i))), 0);
        }
        assert_eq!(p.shares(), PREAUTH_SHARES);
        // A flood of fresh shares churns only light entries; the blocked share stays blocked.
        for i in 0..(2 * PREAUTH_SHARES as u32) {
            p.refused(Some(IpAddr::V4(std::net::Ipv4Addr::from(0x0b00_0000 + i))), 0);
            assert_eq!(p.shares(), PREAUTH_SHARES, "bounded");
        }
        assert!(p.blocked(Some(heavy), 0), "the heaviest share keeps its penalty");
    }

    #[tokio::test]
    async fn admin_slots_hold_one_per_share_and_free_on_drop() {
        let wait = std::time::Duration::from_millis(50);
        let a: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let same48: IpAddr = "2001:db8:1:ffff::9".parse().unwrap();
        let s = AdminSlots::new(true);
        let first = s.take(Some(a), wait).await.unwrap();
        assert!(s.take(Some(same48), wait).await.is_none(), "one per address share");
        let others: Vec<_> = (1..ADMIN_BODY_SLOTS as u8)
            .map(|i| IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, i)))
            .collect();
        let mut held = Vec::new();
        for ip in &others {
            held.push(s.take(Some(*ip), wait).await.unwrap());
        }
        let late: IpAddr = "198.51.100.1".parse().unwrap();
        assert!(s.take(Some(late), wait).await.is_none(), "the pool is small and bounded");
        // A refused take leaves no share behind.
        drop(held.pop());
        assert!(s.take(Some(late), wait).await.is_some());
        drop(first);
        assert!(s.take(Some(a), wait).await.is_some(), "freed on drop");
        // Behind a proxy every request has one address: the pool alone bounds it.
        let p = AdminSlots::new(false);
        let all: Vec<_> = futures_util::future::join_all((0..ADMIN_BODY_SLOTS).map(|_| p.take(Some(a), wait))).await;
        assert!(all.iter().all(|x| x.is_some()));
        assert!(p.take(Some(a), wait).await.is_none());
    }

    #[test]
    fn buckets_hold_six_and_refill_one_per_ten_seconds() {
        let b = Buckets::default();
        for _ in 0..BUCKET_SIZE {
            assert!(b.take("d", 0));
        }
        assert!(!b.has("d", 5) && !b.take("d", 5));
        assert!(b.take("d", 10));
        assert!(!b.take("d", 11));
        assert!(b.has("other", 0));
        assert!(b.take("d", 1000));
    }
}
