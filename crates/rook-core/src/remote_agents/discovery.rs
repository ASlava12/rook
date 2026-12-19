//! Opt-in Mainline diagnostics and encrypted host address discovery. No discovery response is an identity
//! or a route to a Rook API. This module never accepts tasks.
mod lookup;
mod publish;
pub mod record;
pub use lookup::Lookup;
pub use publish::is_delivery_failure;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Off,
    Custom,
    Public,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub mode: Mode,
    pub bootstrap: Vec<String>,
    pub allowed_peers: Vec<SocketAddr>,
}

const PUBLIC: &[&str] =
    &["router.bittorrent.com:6881", "dht.transmissionbt.com:6881", "router.bt.ouinet.work:6881"];

fn valid_address(value: &str) -> bool {
    if let Ok(addr) = value.parse::<SocketAddr>() {
        let ip = addr.ip().to_canonical();
        return addr.port() != 0
            && !ip.is_unspecified()
            && !ip.is_multicast()
            && ip != std::net::Ipv4Addr::BROADCAST;
    }
    let Some((host, port)) = value.rsplit_once(':') else { return false };
    host.len() <= 253
        && host.bytes().any(|b| b.is_ascii_alphabetic())
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|p| p != 0)
}

impl Settings {
    /// Resolve policy without DNS. No empty or invalid custom list can
    /// turn into an implicit request to contact the public bootstrap nodes.
    pub fn targets(&self) -> Result<Vec<String>, &'static str> {
        if self.allowed_peers.len() > 32 || self.allowed_peers.iter().any(|a| !valid_address(&a.to_string()))
        {
            return Err("allowed_peers expects up to 32 literal IP:port addresses");
        }
        if self.bootstrap.len() > 8 || self.bootstrap.iter().any(|v| v.len() > 259 || !valid_address(v)) {
            return Err("bootstrap expects up to eight host:port or [IPv6]:port addresses");
        }
        match self.mode {
            Mode::Off => return Ok(Vec::new()),
            Mode::Custom if self.bootstrap.is_empty() => {
                return Err("custom mode requires at least one bootstrap address");
            }
            _ => {}
        }
        let mut targets = Vec::new();
        let public = if self.mode == Mode::Public { PUBLIC } else { &[] };
        for value in self.bootstrap.iter().map(String::as_str).chain(public.iter().copied()) {
            let value = value
                .parse::<SocketAddr>()
                .map(|a| a.to_string())
                .unwrap_or_else(|_| value.to_ascii_lowercase());
            if !targets.contains(&value) {
                targets.push(value);
            }
        }
        Ok(targets)
    }
}

#[derive(Debug, Serialize)]
pub struct Probe {
    pub target: String,
    pub status: &'static str,
}

impl Settings {
    /// Called only on an explicit operator request. No listener or routing
    /// table survives the probe. Do not follow any returned addresses.
    pub async fn probe(&self) -> Result<Vec<Probe>, &'static str> {
        let targets = self.targets()?;
        if targets.is_empty() {
            return Err("discovery is off");
        }
        let mut node = [0; 20];
        getrandom::fill(&mut node).map_err(|_| "OS randomness unavailable")?;
        Ok(futures_util::future::join_all(targets.into_iter().map(|target| async move {
            let status =
                match tokio::time::timeout(std::time::Duration::from_secs(3), ping(&target, node)).await {
                    Err(_) => "timeout",
                    Ok(Err(reason)) => reason,
                    Ok(Ok(())) => "reply",
                };
            Probe { target, status }
        }))
        .await)
    }
}

async fn ping(target: &str, node: [u8; 20]) -> Result<(), &'static str> {
    let addr = resolve(target).await?;
    exchange(addr, node, Query::Ping).await.map(|_| ())
}

async fn resolve(target: &str) -> Result<SocketAddr, &'static str> {
    tokio::net::lookup_host(target)
        .await
        .map_err(|_| "resolution_failed")?
        .find(|addr| valid_address(&addr.to_string()))
        .ok_or("no_usable_address")
}

type Id = [u8; 20];
#[derive(Clone, Copy)]
enum Query {
    Ping,
    Find(Id),
    Get(Id),
}

struct Reply {
    token: Option<Vec<u8>>,
    record: Option<record::Record>,
    id: Id,
    contacts: Vec<(Id, SocketAddr)>,
}

async fn exchange(
    addr: SocketAddr,
    node: Id,
    query: Query,
) -> Result<(Reply, tokio::net::UdpSocket), &'static str> {
    let bind = if addr.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
    let socket = tokio::net::UdpSocket::bind(bind).await.map_err(|_| "bind_failed")?;
    socket.connect(addr).await.map_err(|_| "connect_failed")?;
    let mut tx = [0; 8];
    getrandom::fill(&mut tx).map_err(|_| "randomness_unavailable")?;
    let packet = match query {
        Query::Ping => [b"d1:ad2:id20:".as_slice(), &node, b"e1:q4:ping1:t8:", &tx, b"1:y1:qe"].concat(),
        Query::Find(key) | Query::Get(key) => [
            b"d1:ad2:id20:".as_slice(),
            &node,
            b"6:target20:",
            &key,
            if matches!(query, Query::Get(_)) {
                b"e1:q3:get1:t8:".as_slice()
            } else {
                b"e1:q9:find_node1:t8:"
            },
            &tx,
            b"1:y1:qe",
        ]
        .concat(),
    };
    socket.send(&packet).await.map_err(|_| "send_failed")?;
    let mut buf = [0; 1201];
    let len = socket.recv(&mut buf).await.map_err(|_| "receive_failed")?;
    let reply = valid_reply(&buf[..len], &tx, query).ok_or("invalid_reply")?;
    Ok((reply, socket))
}

// A find_node response must carry compact contacts. A ping needs only an ID.
fn valid_reply(mut input: &[u8], tx: &[u8; 8], query: Query) -> Option<Reply> {
    let get = matches!(query, Query::Get(_));
    let mut token = None;
    let (mut key, mut sequence, mut signature, mut value) = (None, None, None, None);
    let (mut nodes, mut nodes6) = (None, None);
    if input.len() > 1200 {
        return None;
    }
    input = input.strip_prefix(b"d")?;
    let (mut transaction, mut kind, mut id) = (None, None, None);
    let mut response = false;
    while !input.starts_with(b"e") {
        match take_bytes(&mut input)? {
            b"t" if transaction.is_none() => transaction = Some(take_bytes(&mut input)?),
            b"y" if kind.is_none() => kind = Some(take_bytes(&mut input)?),
            b"r" if !response => {
                response = true;
                input = input.strip_prefix(b"d")?;
                while !input.starts_with(b"e") {
                    match take_bytes(&mut input)? {
                        b"id" if id.is_none() => id = Some(take_bytes(&mut input)?),
                        b"nodes" if nodes.is_none() => nodes = Some(take_bytes(&mut input)?),
                        b"nodes6" if nodes6.is_none() => nodes6 = Some(take_bytes(&mut input)?),
                        b"id" | b"nodes" | b"nodes6" => return None,
                        b"token" if get && token.is_none() => token = Some(take_bytes(&mut input)?),
                        b"k" if get && key.is_none() => key = Some(take_bytes(&mut input)?.try_into().ok()?),
                        b"sig" if get && signature.is_none() => {
                            signature = Some(take_bytes(&mut input)?.try_into().ok()?)
                        }
                        b"v" if get && value.is_none() => value = Some(take_bytes(&mut input)?),
                        b"seq" if get && sequence.is_none() => {
                            input = input.strip_prefix(b"i")?;
                            let end = input.iter().position(|&b| b == b'e')?;
                            sequence = Some(num(&input[..end])?);
                            input = &input[end + 1..];
                        }
                        b"k" | b"sig" | b"v" | b"seq" | b"token" if get => return None,
                        _ => skip(&mut input, 2)?,
                    }
                }
                input = input.strip_prefix(b"e")?;
            }
            b"r" | b"t" | b"y" | b"e" => return None,
            _ => skip(&mut input, 1)?,
        }
    }
    if input != b"e" || transaction? != tx || kind? != b"r" {
        return None;
    }
    let record = match (key, sequence, signature, value) {
        (None, None, None, None) => None,
        (Some(key), Some(sequence), Some(signature), Some(value)) => {
            Some(record::Record { key, sequence, signature, value: value.to_vec() })
        }
        _ => return None,
    };
    let contacts = match query {
        Query::Ping => vec![],
        Query::Get(_) if record.is_some() && nodes.is_none() && nodes6.is_none() => vec![],
        _ => lookup::contacts(nodes, nodes6)?,
    };
    let token = token.filter(|t| (1..=256).contains(&t.len())).map(<[u8]>::to_vec);
    Some(Reply { token, record, id: id?.try_into().ok()?, contacts })
}

const MAX_DEPTH: u8 = 5;

/// Strict decimal: non-empty, ASCII digits only, no leading zeros, checked accumulation.
fn num(d: &[u8]) -> Option<u64> {
    if d.is_empty() || !d.iter().all(u8::is_ascii_digit) {
        return None;
    }
    if d.len() > 1 && d[0] == b'0' {
        return None;
    }
    let mut n = 0u64;
    for &c in d {
        n = n.checked_mul(10)?.checked_add((c - b'0') as u64)?;
    }
    Some(n)
}

/// `<len>:<raw>`; length must fit usize and the remaining buffer.
fn take_bytes<'a>(input: &mut &'a [u8]) -> Option<&'a [u8]> {
    let c = input.iter().position(|&b| b == b':')?;
    let n = usize::try_from(num(&input[..c])?).ok()?;
    let rest = input.get(c + 1..)?;
    if n > rest.len() {
        return None;
    }
    let (val, tail) = rest.split_at(n);
    *input = tail;
    Some(val)
}

/// Skip one value. Call with depth = 0; at most MAX_DEPTH nested lists/dicts.
fn skip(input: &mut &[u8], depth: u8) -> Option<()> {
    match *input.first()? {
        b'i' => {
            let e = input.iter().position(|&b| b == b'e')?;
            let d = &input[1..e];
            let (neg, d) = match d.first() {
                Some(b'-') => (true, &d[1..]),
                _ => (false, d),
            };
            let m = num(d)?;
            if neg && (m == 0 || m > 1u64 << 63) {
                return None;
            }
            if !neg && m > i64::MAX as u64 {
                return None;
            }
            *input = &input[e + 1..];
            Some(())
        }
        b'l' => {
            if depth >= MAX_DEPTH {
                return None;
            }
            *input = &input[1..];
            loop {
                if *input.first()? == b'e' {
                    *input = &input[1..];
                    return Some(());
                }
                skip(input, depth + 1)?;
            }
        }
        b'd' => {
            if depth >= MAX_DEPTH {
                return None;
            }
            *input = &input[1..];
            let mut prev: Option<&[u8]> = None;
            loop {
                if *input.first()? == b'e' {
                    *input = &input[1..];
                    return Some(());
                }
                let k = take_bytes(input)?;
                if prev.is_some_and(|p| k <= p) {
                    return None;
                }
                prev = Some(k);
                skip(input, depth + 1)?;
            }
        }
        b'0'..=b'9' => take_bytes(input).map(|_| ()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_explicit_public_mode_adds_public_hosts() {
        let mut config = Settings::default();
        assert!(config.targets().unwrap().is_empty());
        config.mode = Mode::Custom;
        assert!(config.targets().is_err());
        config.bootstrap = vec!["Private.Box:6881".into(), "private.box:6881".into(), "[::1]:7890".into()];
        assert_eq!(config.targets().unwrap(), ["private.box:6881", "[::1]:7890"]);
        config.mode = Mode::Public;
        assert_eq!(config.targets().unwrap().len(), 2 + PUBLIC.len());
        config.mode = Mode::Off;
        assert!(config.targets().unwrap().is_empty());
    }
    #[test]
    fn invalid_bootstrap_is_an_offline_error() {
        for value in [
            "https://node:8080",
            "host:0",
            "a:65536",
            "host",
            "x:y:43",
            "127.0.0.1:42/path",
            "0.0.0.0:80",
            "[::ffff:0.0.0.0]:80",
            "[::ffff:224.0.0.1]:80",
            "[::ffff:255.255.255.255]:80",
            "[ff02::1]:42",
            "user@node:8",
        ] {
            let mut cfg = crate::Config::default();
            cfg.remote_agents.discovery.bootstrap.push(value.into());
            assert!(
                cfg.validation_errors().iter().any(|err| err.starts_with("remote_agents.discovery:")),
                "{value}"
            );
        }
    }

    #[test]
    fn only_a_matching_complete_ping_counts() {
        let tx = b"12345678";
        let valid = b"d1:rd2:id20:01234567890123456789e1:t8:123456781:v4:ROOK1:y1:re";
        assert!(valid_reply(valid, tx, Query::Ping).is_some());
        assert!(valid_reply(valid, b"abcdefgh", Query::Ping).is_none());
        for len in 0..valid.len() {
            assert!(valid_reply(&valid[..len], tx, Query::Ping).is_none());
        }
        for extra in ["1:y1:r", "1:t8:12345678", "1:v9999999999999999999999:a", "1:vlllllleeeeee", "1:ei1e"] {
            let packet = [valid[..valid.len() - 1].as_ref(), extra.as_bytes(), b"e"].concat();
            assert!(valid_reply(&packet, tx, Query::Ping).is_none());
        }
    }

    #[tokio::test]
    async fn off_never_contacts_a_configured_socket() {
        let server = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let settings = Settings {
            mode: Mode::Off,
            allowed_peers: vec![],
            bootstrap: vec![server.local_addr().unwrap().to_string()],
        };
        assert!(settings.probe().await.is_err());
        assert!(settings.lookup().await.is_err());
        assert_eq!(server.try_recv(&mut [0; 80]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    }
}
