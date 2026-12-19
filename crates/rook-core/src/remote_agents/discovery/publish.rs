//! One opt-in write of an already sealed host hint. No background publication.
use super::{
    Id, Query, Settings,
    lookup::distance,
    record::{Binding, Reader, Record},
    valid_reply,
};
use futures_util::future::join_all;
use std::io;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct DeliveryFailure(&'static str);

/// Only a missing DHT grant or acknowledgement permits unattended retry.
/// Filesystem, registry and configuration errors must reach the operator.
pub fn is_delivery_failure(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|inner| inner.is::<DeliveryFailure>())
}

use tokio::{
    net::UdpSocket,
    time::{Duration, timeout},
};

/// The connected socket keeps a node's token bound to its original endpoint.
pub(super) struct Grant {
    pub socket: UdpSocket,
    pub token: Vec<u8>,
    pub id: Id,
}

impl Settings {
    /// Return the number of matching acknowledgements. This is not a
    /// guarantee of persistence. Retry the identical record on uncertain delivery.
    #[doc(hidden)]
    pub async fn publish_host(
        &self,
        reader: &Reader,
        binding: &Binding,
        record: &Record,
    ) -> io::Result<usize> {
        self.publish_checked(reader, binding, record, || Ok(())).await
    }

    pub(super) async fn publish_checked(
        &self,
        reader: &Reader,
        binding: &Binding,
        record: &Record,
        authorize: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<usize> {
        let now = crate::work::managed::now;
        reader.open(record, now(), binding, 0).map_err(|_| io::Error::other("invalid discovery record"))?;
        let target = reader.target();
        let mut walk = self.walk(target, true).await.map_err(io::Error::other)?;
        // Enrollment may have changed during DNS and the iterative token lookup.
        authorize()?;
        let time = now();
        reader
            .open(record, time, binding, 0)
            .map_err(|_| io::Error::other("record expired during discovery"))?;
        for prior in walk.records {
            if prior.sequence >= record.sequence
                && prior.signature != record.signature
                && reader.open(&prior, time, binding, record.sequence).is_ok()
            {
                return Err(io::Error::other("a conflicting or newer authenticated record already exists"));
            }
        }
        walk.grants.sort_by_key(|g| distance(g.id, target));
        walk.grants.dedup_by_key(|g| g.id);
        walk.grants.truncate(8);
        if walk.grants.is_empty() {
            return Err(io::Error::other(DeliveryFailure("no discovery write tokens")));
        }
        let results = join_all(
            walk.grants.into_iter().map(|g| timeout(Duration::from_millis(1500), g.put(walk.node, record))),
        )
        .await;
        let count = results.into_iter().filter(|result| matches!(result, Ok(Some(())))).count();
        if count == 0 {
            return Err(io::Error::other(DeliveryFailure("no matching discovery write acknowledgement")));
        }
        Ok(count)
    }
}

impl Grant {
    async fn put(self, node: Id, record: &Record) -> Option<()> {
        let mut tx = [0; 8];
        getrandom::fill(&mut tx).ok()?;
        let packet = put_packet(&node, &tx, &self.token, record);
        self.socket.send(&packet).await.ok()?;
        let mut buf = [0; 1201];
        let len = self.socket.recv(&mut buf).await.ok()?;
        // BEP 44 put and BEP 5 ping return the same ID-only response.
        let ack = valid_reply(&buf[..len], &tx, Query::Ping)?;
        (ack.id == self.id).then_some(())
    }
}

fn put_packet(node: &[u8; 20], tx: &[u8; 8], token: &[u8], r: &Record) -> Vec<u8> {
    fn bstr(b: &[u8]) -> Vec<u8> {
        [format!("{}:", b.len()).as_bytes(), b].concat()
    }
    let id = bstr(node);
    let key = bstr(&r.key);
    let seq = format!("i{}e", r.sequence);
    let sig = bstr(&r.signature);
    let tok = bstr(token);
    let val = bstr(&r.value);
    let t = bstr(tx);
    let parts: &[&[u8]] = &[
        b"d1:ad2:id",
        &id,
        b"1:k",
        &key,
        b"3:seq",
        seq.as_bytes(),
        b"3:sig",
        &sig,
        b"5:token",
        &tok,
        b"1:v",
        &val,
        b"e1:q3:put1:t",
        &t,
        b"1:y1:qe",
    ];
    parts.concat()
}

#[cfg(test)]
mod tests {
    use super::super::{Mode, record::Publisher};
    use super::*;
    use std::net::SocketAddr;

    const BINDING: Binding = Binding { host: [7; 32], registration: [5; 16] };
    const ID: &[u8; 20] = b"12345678901234567890";

    fn config(socket: &UdpSocket) -> Settings {
        Settings {
            mode: Mode::Custom,
            bootstrap: vec![socket.local_addr().unwrap().to_string()],
            ..Default::default()
        }
    }

    async fn get(socket: &UdpSocket, target: Id, fields: &[u8]) -> (SocketAddr, Id) {
        let mut buf = [0; 512];
        let (n, peer) = timeout(Duration::from_secs(5), socket.recv_from(&mut buf))
            .await
            .expect("expected a local DHT request")
            .unwrap();
        let body = buf[..n].strip_prefix(b"d1:ad2:id20:").unwrap();
        let args = body[20..].strip_prefix(b"6:target20:").unwrap();
        assert_eq!(&args[..20], &target);
        let tx = args[20..].strip_prefix(b"e1:q3:get1:t8:").unwrap().strip_suffix(b"1:y1:qe").unwrap();
        let reply = [b"d1:rd2:id20:".as_slice(), ID, fields, b"e1:t8:", tx, b"1:y1:re"].concat();
        socket.send_to(&reply, peer).await.unwrap();
        (peer, body[..20].try_into().unwrap())
    }

    async fn store(socket: &UdpSocket, target: Id, ack: Option<Id>) -> Vec<u8> {
        let (peer, node) = get(socket, target, b"5:nodes0:5:token4:\x00e\xff:").await;
        let mut buf = [0; 1201];
        let (n, writer) = timeout(Duration::from_secs(5), socket.recv_from(&mut buf))
            .await
            .expect("expected a local DHT request")
            .unwrap();
        assert_eq!(writer, peer);
        let args = buf[..n].strip_prefix(b"d1:ad2:id20:").unwrap();
        assert_eq!(&args[..20], &node);
        let stored = &args[20..];
        let key = stored.strip_prefix(b"1:k32:").unwrap();
        let seq = key[32..].strip_prefix(b"3:seqi").unwrap();
        let end = seq.iter().position(|b| *b == b'e').unwrap();
        assert!(seq[..end].iter().all(u8::is_ascii_digit));
        let sig = seq[end..].strip_prefix(b"e3:sig64:").unwrap();
        let value = sig[64..].strip_prefix(b"5:token4:\x00e\xff:1:v47:").unwrap();
        let tx = value[47..].strip_prefix(b"e1:q3:put1:t8:").unwrap().strip_suffix(b"1:y1:qe").unwrap();
        assert_eq!(tx.len(), 8);
        let mut txn = tx.to_vec();
        if ack.is_none() {
            txn[0] ^= 1;
        }
        let reply = [b"d1:rd2:id20:".as_slice(), &ack.unwrap_or(*ID), b"e1:t8:", &txn, b"1:y1:re"].concat();
        socket.send_to(&reply, peer).await.unwrap();
        stored[..stored.len() - value.len() + 47].to_vec()
    }

    #[tokio::test]
    async fn publishes_then_resolves_the_bytes_stored_by_a_loopback_peer() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let cfg = config(&socket);
        let mut publisher = Publisher::generate().unwrap();
        let reader = publisher.reader();
        let now = crate::work::managed::now();
        let endpoint = "192.0.2.15:8080".parse().unwrap();
        let record = publisher.seal(endpoint, now, &BINDING).unwrap();
        let (out, fields) = tokio::join!(
            cfg.publish_host(&reader, &BINDING, &record),
            store(&socket, reader.target(), Some(*ID))
        );
        assert_eq!(out.unwrap(), 1);
        let (found, _) =
            tokio::join!(cfg.resolve_host(&reader, &BINDING, 0), get(&socket, reader.target(), &fields));
        assert_eq!(found, Ok((endpoint, now)));
        let mut old_publisher = Publisher::generate().unwrap();
        let wrong = old_publisher.seal(endpoint, now, &BINDING).unwrap();
        assert!(cfg.publish_host(&reader, &BINDING, &wrong).await.is_err());
        assert_eq!(socket.try_recv(&mut [0; 512]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    }

    #[tokio::test]
    async fn no_put_without_token_or_over_a_newer_record_and_no_false_acks() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let cfg = config(&socket);
        let mut publisher = Publisher::generate().unwrap();
        let reader = publisher.reader();
        let now = crate::work::managed::now();
        let addr = "127.0.0.1:7000".parse().unwrap();
        let old = publisher.seal(addr, now - 1, &BINDING).unwrap();
        let new = publisher.seal(addr, now, &BINDING).unwrap();
        let (out, _) = tokio::join!(
            cfg.publish_host(&reader, &BINDING, &old),
            get(&socket, reader.target(), b"5:nodes0:")
        );
        assert!(is_delivery_failure(&out.unwrap_err()));
        for ack in [None, Some([4; 20])] {
            let (out, fields) =
                tokio::join!(cfg.publish_host(&reader, &BINDING, &new), store(&socket, reader.target(), ack));
            assert!(is_delivery_failure(&out.unwrap_err()));
            let (out, _) = tokio::join!(
                cfg.publish_host(&reader, &BINDING, &old),
                get(&socket, reader.target(), &fields)
            );
            let conflict = out.unwrap_err();
            assert!(!is_delivery_failure(&conflict));
            assert_eq!(conflict.to_string(), "a conflicting or newer authenticated record already exists");
            assert_eq!(socket.try_recv(&mut [0; 512]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        }
    }
}
