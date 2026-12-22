#![forbid(unsafe_code)]

mod admin;
mod config;
mod limit;
mod registry;
mod relay;
mod wire;

use anyhow::{Context, Result, bail};
use config::Config;
use quinn::{Connection, Endpoint, RecvStream, SendStream, ServerConfig, TransportConfig, rustls};
use registry::{Command, Directory, Registration, Registry};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use std::{
    collections::HashMap,
    env,
    io::{self, Write},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::oneshot,
    task::{JoinSet, LocalSet},
    time::{Instant, sleep_until, timeout},
};
use wire::{Error, FromHost, Request};

const CONNECTIONS: usize = 48;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const HEARTBEAT: Duration = Duration::from_secs(8);

fn transport(config: &Config) -> Result<ServerConfig> {
    let certs = CertificateDer::pem_file_iter(&config.certificate)
        .context("reading certificate chain")?
        .collect::<Result<Vec<_>, _>>()?;
    let key =
        PrivateKeyDer::from_pem_file(&config.private_key).context("reading TLS private key")?;
    // Fieldwork/2 uses classical TLS key exchange. Use Quinn's ring backend
    // explicitly so the ARM64 musl build needs no platform crypto library.
    #[expect(
        deprecated,
        reason = "rustls 0.23 flags ring for lacking post-quantum algorithms"
    )]
    let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])?
    .with_no_client_auth()
    .with_single_cert(certs, key)
    .context("invalid certificate or private key")?;
    tls.alpn_protocols = vec![b"fieldwork/2".to_vec()];
    let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls)?;
    let mut limits = TransportConfig::default();
    limits
        .max_concurrent_bidi_streams(1u32.into())
        .max_concurrent_uni_streams(0u32.into())
        .stream_receive_window(16384u32.into())
        .receive_window(16384u32.into())
        .send_window(16384)
        .max_idle_timeout(Some(Duration::from_secs(10).try_into()?))
        // Required by the v2 handshake even though directory messages all use stream zero.
        .datagram_receive_buffer_size(Some(8192));
    let mut server = ServerConfig::with_crypto(Arc::new(crypto));
    server
        .transport_config(Arc::new(limits))
        .migration(false)
        .max_incoming(CONNECTIONS)
        .incoming_buffer_size(16384)
        .incoming_buffer_size_total(512 * 1024);
    Ok(server)
}

async fn host(
    conn: &Connection,
    reg: &mut Registration,
    mut tx: SendStream,
    mut rx: RecvStream,
) -> wire::Result<()> {
    let mut expiry = Instant::now() + HEARTBEAT;
    // Bound the initial writes even before the heartbeat loop starts.
    timeout(REQUEST_TIMEOUT, async {
        if let Some(name) = &reg.listed {
            wire::send(&mut tx, &wire::listed(name)).await?;
        }
        if reg.wants_paths() {
            wire::send(&mut tx, wire::REQUEST_PATHS).await?;
        }
        if reg.wants_players() {
            wire::send(&mut tx, wire::REQUEST_PLAYERS).await?;
        }
        Ok::<_, Error>(())
    })
    .await
    .map_err(|_| Error::Expired)??;
    let mut pending: HashMap<u32, oneshot::Sender<wire::Result<()>>> = HashMap::new();
    let mut serial = 0u32;
    let mut since = Instant::now();
    let mut unsolicited = 0;
    let mut offers = 0;
    loop {
        // read_exact may already have consumed part of a frame when an offer
        // arrives. Keep polling the same read until it completes.
        let read = wire::receive(&mut rx);
        tokio::pin!(read);
        let frame = loop {
            if since.elapsed() >= Duration::from_secs(1) {
                since = Instant::now();
                unsolicited = 0;
                offers = 0;
            }
            tokio::select! {
                biased;
                _ = sleep_until(expiry) => return Err(Error::Expired),
                packet = &mut read => break packet?,
                cmd = reg.commands.recv() => {
                    let message = match cmd.ok_or(Error::Expired)? {
                        Command::Announce(name) => wire::listed(&name),
                        Command::Offer(offer,reply) => {
                            pending.retain(|_,tx| !tx.is_closed());
                            if reply.is_closed() {continue;}
                            if pending.len() >= CONNECTIONS || offers >= 64 {
                                let _ = reply.send(Err(Error::Busy));
                                continue;
                            }
                            offers += 1;
                            serial = serial.checked_add(1).ok_or(Error::Expired)?;
                            pending.insert(serial,reply);
                            wire::offer(serial,&offer.ticket, offer.assistance)
                        }
                    };
                    tokio::time::timeout_at(expiry,wire::send(&mut tx,&message)).await
                        .map_err(|_| Error::Expired)??;
                }
            }
        };
        match wire::from_host(&frame)? {
            FromHost::Beat(paths) => {
                reg.heartbeat(conn.rtt(), paths)?;
                expiry = Instant::now() + HEARTBEAT;
            }
            FromHost::Players(players) => reg.players(players)?,
            FromHost::Issued(id, status) => {
                if let Some(reply) = pending.remove(&id) {
                    let _ = reply.send(status);
                    continue;
                }
            }
        }
        // Never disconnect a healthy host for answering solicited offers.
        unsolicited += 1;
        if unsolicited > 128 {
            return Err(Error::Busy);
        }
    }
}

fn peer_ip(conn: &Connection, dir: &Directory) -> wire::Result<std::net::Ipv4Addr> {
    match conn.remote_address().ip() {
        std::net::IpAddr::V4(ip) if dir.borrow().relay.is_some() => Ok(ip),
        _ => Err(Error::Unavailable),
    }
}

async fn serve_host(
    conn: &Connection,
    mut reg: Registration,
    tx: SendStream,
    rx: RecvStream,
) -> wire::Result<()> {
    let deadline = reg.guest_deadline();
    let mut end = reg.end.clone();
    let result = tokio::select! {
        biased;
        _ = end.changed() => return Err(end.borrow().unwrap_or(Error::Expired)),
        result = async {
            let serving = host(conn, &mut reg, tx, rx);
            if let Some(deadline) = deadline {
                tokio::time::timeout_at(deadline.into(), serving).await.unwrap_or(Err(Error::HostExpired))
            } else {
                serving.await
            }
        } => result,
    };
    if matches!(conn.close_reason(), Some(quinn::ConnectionError::ApplicationClosed(reason)) if reason.error_code == 100u32.into())
    {
        reg.quit();
    }
    result
}

async fn session(conn: &Connection, dir: Directory) -> wire::Result<()> {
    let first = async {
        let (tx, mut rx) = conn.accept_bi().await.map_err(|_| Error::Expired)?;
        let (protocol, op) = wire::request(&wire::receive(&mut rx).await?)?;
        Ok::<_, Error>((tx, rx, protocol, op))
    };
    let (mut tx, mut rx, protocol, op) = timeout(REQUEST_TIMEOUT, first)
        .await
        .map_err(|_| Error::Expired)??;
    let (name, mode) = match op {
        Request::Find(name) => (Some(name), 0),
        Request::Create => (None, 0),
        Request::Assisted(name, mode) => (name, mode),
        Request::Register(key, assisted) => {
            let endpoint = if assisted {
                Some(peer_ip(conn, &dir)?)
            } else {
                None
            };
            let reg = Registry::register(&dir, protocol, &key)
                .inspect_err(|_| dir.borrow_mut().refused_host())?;
            reg.set_endpoint(endpoint);
            return serve_host(conn, reg, tx, rx).await;
        }
        Request::Host(fingerprint, resume) => {
            if dir.borrow().relay.is_none() {
                return Err(Error::HostingDisabled);
            }
            let ip = peer_ip(conn, &dir)?;
            let reg = Registry::register_guest(&dir, protocol, ip.into(), fingerprint, resume)
                .inspect_err(|_| dir.borrow_mut().refused_host())?;
            reg.set_endpoint(Some(ip));
            return serve_host(conn, reg, tx, rx).await;
        }
    };
    let mut route =
        Registry::route_for(&dir, protocol, name.as_deref(), mode).inspect_err(|&e| {
            dir.borrow_mut().rejected(name.as_deref(), e);
        })?;
    let index = route.index;
    let admit = async {
        route
            .authenticate(&mut tx, &mut rx, conn.remote_address().ip())
            .await?;
        timeout(REQUEST_TIMEOUT, async {
            let mut allocation = route.allocate(conn.remote_address().ip())?;
            let mut result = route.admit().await?;
            if let Some(pair) = &allocation {
                pair.client.wrap(&mut result);
            }
            wire::send(&mut tx, &result).await?;
            if let Some(pair) = &mut allocation {
                pair.commit();
            }
            Ok(())
        })
        .await
        .unwrap_or(Err(Error::Busy))
    };
    let result = tokio::select! {
        biased;
        _ = conn.closed() => Err(Error::Expired),
        sent = admit => sent,
    };
    dir.borrow_mut()
        .admission_for(index, name.as_deref(), result);
    result?;
    // Closing QUIC immediately can discard RESULT before the peer has read it.
    // The native client closes discovery as soon as it starts dialing the game.
    let _ = timeout(REQUEST_TIMEOUT, conn.closed()).await;
    Ok(())
}

async fn serve(endpoint: Endpoint, dir: Directory) -> Result<()> {
    let mut attempts = limit::Attempts::<32>::default();
    let mut jobs = JoinSet::new();
    let mut reap = tokio::time::interval(Duration::from_secs(1));
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    println!("DIRECTORY READY {}", endpoint.local_addr()?);
    io::stdout().flush()?;
    loop {
        tokio::select! {
            _ = term.recv() => break,
            _ = interrupt.recv() => break,
            _ = reap.tick() => dir.borrow_mut().expire_guests(std::time::Instant::now()),
            Some(done) = jobs.join_next(), if !jobs.is_empty() => { done?; },
            incoming = endpoint.accept() => {
                let incoming = incoming.context("QUIC listener stopped unexpectedly")?;
                if !incoming.remote_address_validated() {
                    let _ = incoming.retry();
                    continue;
                }
                if jobs.len() >= CONNECTIONS || !attempts.allow(incoming.remote_address().ip(),std::time::Instant::now()) {
                    dir.borrow_mut().throttled();
                    incoming.refuse();
                    continue;
                }
                let dir = dir.clone();
                jobs.spawn_local(async move {
                    let Ok(Ok(conn)) = timeout(REQUEST_TIMEOUT,incoming.into_future()).await else { return; };
                    let outcome = tokio::select! {
                        result = session(&conn,dir) => result,
                        Ok(_) = conn.read_datagram() => Err(Error::Malformed),
                    };
                    if let Err(reason) = outcome {
                        conn.close((reason as u32).into(), b"");
                    }
                });
            }
        }
    }
    endpoint.close(100u32.into(), b"shutdown");
    jobs.shutdown().await;
    let _ = timeout(Duration::from_secs(1), endpoint.wait_idle()).await;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let usage = "usage: room-directory [--check] CONFIG.toml";
    let (check, path) = match args.as_slice() {
        [arg] if arg == "--help" || arg == "-h" => {
            println!("{usage}");
            return Ok(());
        }
        [path] => (false, path),
        [flag, path] if flag == "--check" => (true, path),
        _ => bail!("{usage}"),
    };
    let config = Config::load(Path::new(path))?;
    let server = transport(&config)?;
    let dir = Registry::new(config.rooms);
    dir.borrow_mut().enable_guests(config.guest_rooms);
    dir.borrow_mut().set_guest_timeout(config.guest_idle_s);
    if let Some(path) = config.password_dir {
        dir.borrow_mut().enable_passwords(&path)?;
    }
    if check {
        println!(
            "Configuration OK ({} hosts, IMN0 through IMN9 reserved)",
            dir.borrow().room_count()
        );
        return Ok(());
    }
    let tasks = LocalSet::new();
    let mut shared = None;
    if let Some(port) = config.relay_port {
        let addr = std::net::SocketAddr::new(config.listen.ip(), port);
        let relay = relay::Relay::new(port);
        if !relay.set_limit_kib_s(config.relay_kib_s) {
            bail!("invalid relay bandwidth limit");
        }
        dir.borrow_mut().relay = Some(relay.clone());
        if addr == config.listen {
            shared = Some(relay);
        } else {
            let socket = tokio::net::UdpSocket::bind(addr)
                .await
                .context("cannot bind UDP rendezvous and relay")?;
            let directory = dir.clone();
            tasks.spawn_local(async move {
                if let Err(error) = relay.serve(socket).await {
                    directory.borrow_mut().relay = None;
                    eprintln!("UDP relay stopped ({error})");
                }
            });
        }
        eprintln!("UDP rendezvous and relay on {addr}");
    }
    let endpoint = match shared {
        Some(relay) => relay.shared_server(server, config.listen),
        None => Endpoint::server(server, config.listen),
    }
    .context("cannot bind QUIC listener")?;
    if let Some(panel) = config.admin {
        let listener = tokio::net::TcpListener::bind(panel.listen)
            .await
            .context("cannot bind admin listener")?;
        dir.borrow_mut().enable_monitor()?;
        eprintln!("Admin panel on http://{}", panel.listen);
        let directory = dir.clone();
        // Keep browser connections separate from QUIC sessions. Dropping
        // the LocalSet on shutdown also closes the loopback listener.
        tasks.spawn_local(async move {
            if let Err(error) = admin::serve(listener, panel.token, directory).await {
                eprintln!("Admin listener stopped ({error})");
            }
        });
    }
    tasks.run_until(serve(endpoint, dir)).await
}

#[tokio::test]
#[ignore = "requires a loopback UDP socket"]
async fn closed_listener_stops_the_directory() {
    let endpoint = Endpoint::client(([127, 0, 0, 1], 0).into()).unwrap();
    endpoint.close(100u32.into(), b"");
    let result = timeout(
        Duration::from_secs(1),
        serve(endpoint, Registry::new(vec![])),
    )
    .await
    .expect("a closed listener must not leave the service running");
    assert!(result.is_err());
}
