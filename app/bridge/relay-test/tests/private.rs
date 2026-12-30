//! A real local iroh relay. Only the test's ephemeral certificate is trusted.
//! No IP transports, so a direct path cannot make a broken relay look healthy.
use anyhow::Result;
use iroh::{EndpointAddr, SecretKey};
use iroh_relay::tls::CaRootsConfig;
use rook_bridge::{private_builder, private_relay, serve, tunnel};
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

#[tokio::test]
async fn relay_only_round_trip() -> Result<()> {
    timeout(Duration::from_secs(30), async {
        let (_, url, server) = iroh::test_utils::run_relay_server_with(false).await?;
        let url = private_relay(url.as_str().trim_end_matches('/'))?;
        let build = |key| {
            private_builder(key, url.clone())
                .clear_ip_transports()
                .ca_roots_config(CaRootsConfig::custom(server.certificates().unwrap()))
        };
        let host = build(Some(SecretKey::generate())).bind().await?;
        let client = build(None).bind().await?;
        assert!(host.address_lookup()?.is_empty() && client.address_lookup()?.is_empty());
        host.online().await;
        client.online().await;
        let addr = EndpointAddr::new(host.id()).with_relay_url(url);
        let target = TcpListener::bind("127.0.0.1:0").await?;
        let task = tokio::spawn(serve(host.clone(), target.local_addr()?));
        for message in [b"first", b"again"] {
            let (port, sample) = rook_bridge::observed_tunnel(&client, addr.clone()).await?;
            let mut caller = TcpStream::connect(("127.0.0.1", port)).await?;
            caller.write_all(message).await?;
            let (mut receiver, _) = target.accept().await?;
            let mut buf = [0; 5];
            receiver.read_exact(&mut buf).await?;
            assert_eq!(&buf, message);
            receiver.write_all(b"reply").await?;
            caller.read_exact(&mut buf).await?;
            assert_eq!(&buf, b"reply");
            assert_eq!(sample.current(), rook_bridge::Route::Relay);
        }
        // A TCP caller can finish its request while it waits for a full
        // controller reply. Exercise both FINs through the private relay.
        let port = tunnel(&client, addr.clone()).await?;
        let mut caller = TcpStream::connect(("127.0.0.1", port)).await?;
        caller.write_all(b"query").await?;
        caller.shutdown().await?;
        let (mut receiver, _) = target.accept().await?;
        let mut request = Vec::new();
        receiver.read_to_end(&mut request).await?;
        assert_eq!(request, b"query");
        let body = vec![42; 32768];
        receiver.write_all(&body).await?;
        receiver.shutdown().await?;
        let mut reply = Vec::new();
        caller.read_to_end(&mut reply).await?;
        assert_eq!(reply, body);
        task.abort();
        client.close().await;
        host.close().await;
        server.shutdown().await?;
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn memory_duplex_only_uses_the_selected_relay() -> Result<()> {
    use rook_bridge::memory::{duplex, route};
    timeout(Duration::from_secs(45), async {
        let (_, url, server) = iroh::test_utils::run_relay_server_with(false).await?;
        let url = private_relay(url.as_str().trim_end_matches('/'))?;
        let network = format!("--relay-only={}", url.as_str().trim_end_matches('/'));
        let a = SecretKey::generate();
        let b = SecretKey::generate();
        let (host, to_b) = route(&network, a.clone(), b.public(), true, true)?;
        let (client, to_a) = route(&network, b.clone(), a.public(), false, true)?;
        let ca = || CaRootsConfig::custom(server.certificates().unwrap());
        let host = host.ca_roots_config(ca()).bind().await?;
        let client = client.ca_roots_config(ca()).bind().await?;
        for (endpoint, addr) in [(&host, &to_a), (&client, &to_b)] {
            endpoint.online().await;
            assert!(endpoint.address_lookup()?.is_empty());
            assert_eq!(addr, &EndpointAddr::new(endpoint.id()).with_relay_url(url.clone()));
            assert_eq!(endpoint.addr(), *addr);
        }
        let space = [b'1'; 64];
        for n in 0..2 {
            let from_a = vec![b'a' + n; 1_050_123];
            let from_b = vec![b'x' + n; 1_100_345];
            let (on_a, on_b) = tokio::try_join!(
                duplex(&host, to_b.clone(), true, &space, async { Ok(from_a.clone()) }),
                duplex(&client, to_a.clone(), false, &space, async { Ok(from_b.clone()) })
            )?;
            assert!(on_a == from_b && on_b == from_a);
            assert_eq!(host.addr(), to_a);
            assert_eq!(client.addr(), to_b);
        }
        // A fresh pair cannot connect when the sole relay has gone away,
        // even on one machine. Neither side may request a local snapshot.
        let (offline_host, to_b) = route(&network, a.clone(), b.public(), true, true)?;
        let (offline_client, to_a) = route(&network, b.clone(), a.public(), false, true)?;
        let offline_host = offline_host.ca_roots_config(ca());
        let offline_client = offline_client.ca_roots_config(ca());
        host.close().await;
        client.close().await;
        server.shutdown().await?;
        let offline_host = offline_host.bind().await?;
        let offline_client = offline_client.bind().await?;
        if let Ok((sent, received)) = timeout(Duration::from_secs(3), async {
            tokio::join!(
                duplex(&offline_host, to_b, true, &space, async { panic!("snapshot without relay") }),
                duplex(&offline_client, to_a, false, &space, async { panic!("snapshot without relay") })
            )
        })
        .await
        {
            assert!(sent.is_err() && received.is_err());
        }
        offline_host.close().await;
        offline_client.close().await;
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    Ok(())
}
