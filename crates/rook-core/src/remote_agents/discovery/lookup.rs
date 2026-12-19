use super::{
    Id, Mode, Query, Settings, exchange,
    publish::Grant,
    record::{Binding, Reader, Record},
    resolve,
};
use futures_util::future::join_all;
use std::{collections::HashSet, time::Duration};
use tokio::time::timeout;

#[derive(Debug, serde::Serialize, Default)]
pub struct Lookup {
    pub queried: usize,
    pub replies: usize,
    pub referral_replies: usize,
    pub filtered: usize,
}

// Keep unsolicited destinations out of local, reserved and transition ranges.
// A private overlay needs explicit individual endpoints, including port numbers.
fn public_peer(addr: SocketAddr) -> bool {
    if addr.port() < 1024 {
        return false;
    }
    match addr.ip() {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_documentation()
                && a != 0
                && a < 224
                && !matches!((a, b, c), (100, 64..=127, _) | (192, 0, 0) | (192, 88, 99) | (198, 18..=19, _))
        }
        IpAddr::V6(ip) => {
            let [a, b, ..] = ip.segments();
            (0x2000..=0x3fff).contains(&a)
                && !matches!((a, b), (0x2001, 0..=0x1ff | 0xdb8) | (0x2002, _) | (0x3fff, 0..=0xfff))
        }
    }
}

pub(super) fn distance(id: Id, target: Id) -> Id {
    std::array::from_fn(|i| id[i] ^ target[i])
}

pub(super) struct Walk {
    pub stats: Lookup,
    pub records: Vec<Record>,
    pub grants: Vec<Grant>,
    pub node: Id,
}

impl Settings {
    /// Diagnostic walk with independent ephemeral node and target IDs.
    /// No stable device identifier, task or registration is sent to the DHT.
    pub async fn lookup(&self) -> Result<Lookup, &'static str> {
        let mut target = [0; 20];
        getrandom::fill(&mut target).map_err(|_| "OS randomness unavailable")?;
        self.walk(target, false).await.map(|walk| walk.stats)
    }

    /// The caller must retain the accepted sequence and authenticate the
    /// resulting connection using its original pairing. No TCP is opened here.
    pub async fn resolve_host(
        &self,
        reader: &Reader,
        binding: &Binding,
        minimum: u64,
    ) -> Result<(SocketAddr, u64), &'static str> {
        let records = self.walk(reader.target(), true).await?.records;
        let now = crate::work::managed::now();
        records
            .into_iter()
            .filter_map(|record| {
                let addr = reader.open(&record, now, binding, minimum).ok()?;
                Some((addr, record.sequence))
            })
            .max_by_key(|(_, seq)| *seq)
            .ok_or("no current authenticated host record")
    }

    pub(super) async fn walk(&self, target: Id, get: bool) -> Result<Walk, &'static str> {
        let targets = self.targets()?;
        if targets.is_empty() {
            return Err("discovery is off");
        }
        let mut node = [0; 20];
        getrandom::fill(&mut node).map_err(|_| "OS randomness unavailable")?;
        let query = if get { Query::Get(target) } else { Query::Find(target) };
        let mut records = Vec::new();
        let mut grants = Vec::new();
        let seeds = join_all(targets.iter().map(|s| timeout(Duration::from_secs(2), resolve(s)))).await;
        let mut seen = HashSet::new();
        let mut batch = Vec::new();
        for addr in seeds.into_iter().filter_map(|s| s.ok()?.ok()) {
            if seen.insert(addr) {
                batch.push((None, addr));
            }
        }
        let mut stats = Lookup::default();
        let mut pending = Vec::new();
        // One bootstrap round, then up to five rounds of three closest candidates.
        for _ in 0..6 {
            if batch.is_empty() {
                break;
            }
            stats.queried += batch.len();
            let results = join_all(batch.drain(..).map(|(expected, addr)| async move {
                let (r, socket) =
                    timeout(Duration::from_millis(1500), exchange(addr, node, query)).await.ok()?.ok()?;
                if expected.is_some_and(|id| id != r.id) {
                    return None;
                }
                Some((expected.is_some(), r, socket))
            }))
            .await;
            for (referral, reply, socket) in results.into_iter().flatten() {
                if let Some(token) = reply.token {
                    grants.push(Grant { socket, token, id: reply.id });
                }
                records.extend(reply.record);
                stats.replies += 1;
                stats.referral_replies += usize::from(referral);
                for (id, addr) in reply.contacts {
                    if id == node || id == reply.id || seen.contains(&addr) {
                        continue;
                    }
                    if !(self.allowed_peers.contains(&addr) || self.mode == Mode::Public && public_peer(addr))
                    {
                        stats.filtered += 1;
                        continue;
                    }
                    seen.insert(addr);
                    pending.push((id, addr));
                }
            }
            pending.sort_by_key(|(id, _)| std::cmp::Reverse(distance(*id, target)));
            for _ in 0..3 {
                let Some((id, addr)) = pending.pop() else { break };
                batch.push((Some(id), addr));
            }
        }
        Ok(Walk { stats, records, grants, node })
    }
}

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// BEP5 `nodes` (26B: id20+ipv4+port) / BEP32 `nodes6` (38B: id20+ipv6+port).
/// None if both fields absent or any buffer isn't an exact multiple of its record size.
pub(super) fn contacts(nodes: Option<&[u8]>, nodes6: Option<&[u8]>) -> Option<Vec<([u8; 20], SocketAddr)>> {
    if nodes.is_none() && nodes6.is_none() {
        return None;
    }
    let mut out = Vec::new();
    for (buf, n, v6) in [(nodes, 26usize, false), (nodes6, 38, true)] {
        let b = match buf {
            Some(b) => b,
            None => continue,
        };
        if b.len() % n != 0 {
            return None;
        }
        for c in b.chunks_exact(n) {
            let mut id = [0u8; 20];
            id.copy_from_slice(&c[..20]);
            let port = u16::from_be_bytes([c[n - 2], c[n - 1]]);
            let ip = if v6 {
                let mut o = [0u8; 16];
                o.copy_from_slice(&c[20..36]);
                IpAddr::V6(Ipv6Addr::from(o))
            } else {
                IpAddr::V4(Ipv4Addr::new(c[20], c[21], c[22], c[23]))
            };
            out.push((id, SocketAddr::new(ip, port)));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn referrals_exclude_local_and_transition_addresses() {
        for addr in [
            "127.0.0.1:6881",
            "10.0.0.1:6881",
            "169.254.169.254:6881",
            "[::ffff:127.0.0.1]:6881",
            "[2002:7f00:1::]:6881",
            "[fe80::1]:6881",
            "8.8.8.8:53",
            "100.65.0.1:6881",
        ] {
            assert!(!public_peer(addr.parse().unwrap()), "{addr}");
        }
        assert!(public_peer("8.8.8.8:6881".parse().unwrap()));
        assert!(public_peer("[2606:4700:4700::1111]:6881".parse().unwrap()));
    }

    #[test]
    fn both_address_families() {
        let mut v4 = [7u8; 26];
        v4[20..24].copy_from_slice(&[127, 0, 0, 1]);
        v4[24..26].copy_from_slice(&6881u16.to_be_bytes());
        let mut v6 = [0u8; 38];
        v6[..20].fill(9);
        v6[35] = 1; // ::1
        v6[36..38].copy_from_slice(&6882u16.to_be_bytes());
        let r = contacts(Some(&v4), Some(&v6)).unwrap();
        assert_eq!(r[0], ([7u8; 20], "127.0.0.1:6881".parse().unwrap()));
        assert_eq!(r[1], ([9u8; 20], "[::1]:6882".parse().unwrap()));
        assert_eq!(contacts(Some(&[]), None), Some(vec![]));
    }

    #[test]
    fn rejects_partial_records() {
        assert_eq!(contacts(None, None), None);
        assert_eq!(contacts(Some(&[0u8; 25]), None), None);
        assert_eq!(contacts(Some(&[0u8; 26]), Some(&[0u8; 37])), None);
    }
}
