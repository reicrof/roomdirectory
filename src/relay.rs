//! IPv4 rendezvous for individual, directory-authorized joins. Neither a peer
//! address nor a relay destination is ever taken from the body of a datagram.
mod shared;

use std::{
    collections::HashMap,
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::net::UdpSocket;

type Token = [u8; 16];
const HEADER: usize = 4 + 16;
const MAX_PACKET: usize = HEADER + 1430;
const SETUP: Duration = Duration::from_secs(15);
const IDLE: Duration = Duration::from_secs(90);
// Keep the existing 16 spare routes for offers in flight and retiring
// connections. Even a full room needs to let the host answer a new offer.
const PER_ROOM: usize = crate::wire::MAX_REPORTED_PLAYERS as usize + 16;
const TOTAL: usize = 512;
const BATCH: usize = 1024;
pub const DEFAULT_RELAY_KIB_S: u32 = 32 * 1024;
pub const MIN_RELAY_KIB_S: u32 = 16;

fn batches() -> tokio::time::Interval {
    let mut timer = tokio::time::interval(Duration::from_millis(10));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    timer
}

// Token buckets start full and hold at most one second's allowance. Control
// packets have fixed size and only spend packet credits.
struct Budget<const PPS: u32> {
    last: Instant,
    packets: f64,
    bytes: f64,
    bytes_per_second: u32,
}

impl<const PPS: u32> Budget<PPS> {
    fn new(now: Instant, bytes_per_second: u32) -> Self {
        Self {
            last: now,
            packets: PPS.into(),
            bytes: bytes_per_second.into(),
            bytes_per_second,
        }
    }

    fn refill(&mut self, now: Instant) {
        let dt = now.duration_since(self.last).as_secs_f64();
        self.last = now;
        self.packets = (self.packets + dt * f64::from(PPS)).min(PPS.into());
        let rate = f64::from(self.bytes_per_second);
        self.bytes = (self.bytes + dt * rate).min(rate);
    }

    fn set_rate(&mut self, now: Instant, bytes_per_second: u32) {
        // Credit elapsed time at the old rate. A change can trim the burst
        // allowance, but must never reset either packet or byte credits.
        self.refill(now);
        self.bytes_per_second = bytes_per_second;
        self.bytes = self.bytes.min(bytes_per_second.into());
    }

    fn take(&mut self, now: Instant, len: usize) -> bool {
        self.refill(now);
        if self.packets < 1.0 || self.bytes < len as f64 {
            return false;
        }
        self.packets -= 1.0;
        self.bytes -= len as f64;
        true
    }
}

struct Binding {
    addr: SocketAddrV4,
    challenge: [u8; 8],
    proven: bool,
}

struct Side {
    token: Token,
    ip: Ipv4Addr,
    binding: Option<Binding>,
    last_data: Option<Instant>,
    control: Budget<16>,
    data: Budget<512>,
}

impl Side {
    fn new(token: Token, ip: Ipv4Addr, now: Instant) -> Self {
        Self {
            token,
            ip,
            binding: None,
            last_data: None,
            control: Budget::new(now, 0),
            data: Budget::new(now, 256 * 1024),
        }
    }

    fn endpoint(&self) -> Option<SocketAddrV4> {
        self.binding.as_ref().filter(|b| b.proven).map(|b| b.addr)
    }

    fn challenge(&mut self, addr: SocketAddrV4) -> Option<[u8; 8]> {
        // A retry can arrive before the first response on high RTT paths.
        if let Some(b) = &self.binding
            && b.addr == addr
        {
            return Some(b.challenge);
        }
        let mut challenge = [0; 8];
        getrandom::fill(&mut challenge).ok()?;
        self.binding = Some(Binding {
            addr,
            challenge,
            proven: false,
        });
        Some(challenge)
    }

    fn ready(&self, peer: Option<SocketAddrV4>) -> [u8; HEADER + 6] {
        let mut out = [0; HEADER + 6];
        out[..4].copy_from_slice(b"FWB1");
        out[4..HEADER].copy_from_slice(&self.token);
        if let Some(addr) = peer {
            out[HEADER..HEADER + 4].copy_from_slice(&addr.ip().octets());
            out[HEADER + 4..].copy_from_slice(&addr.port().to_be_bytes());
        }
        out
    }
}

struct Pair {
    room: usize,
    created: Instant,
    punch: bool,
    sides: [Side; 2],
}

impl Pair {
    fn expired(&self, now: Instant) -> bool {
        // Punch-only joins do not occupy relay capacity for the whole idle
        // period. Bind retries and traffic from just one peer cannot renew it.
        match (self.sides[0].last_data, self.sides[1].last_data) {
            (Some(a), Some(b)) => now.duration_since(a.min(b)) >= IDLE,
            _ => now.duration_since(self.created) >= SETUP,
        }
    }
}

fn unicast(ip: Ipv4Addr) -> bool {
    (1..224).contains(&ip.octets()[0])
}

fn public(ip: Ipv4Addr) -> bool {
    unicast(ip)
        && !ip.is_private()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_documentation()
        && !matches!(
            ip.octets(),
            [100, 64..=127, ..] | [192, 0, 0, _] | [192, 88, 99, _] | [198, 18..=19, ..]
        )
}

struct State {
    // One lookup by host token, or an extra index lookup for the client.
    pairs: HashMap<Token, Pair>,
    clients: HashMap<Token, Token>,
    control: Budget<8192>,
    data: Budget<65536>,
}

impl State {
    // A QUIC short header can start with any of our tags. Only claim the
    // datagram if the token belongs to an allocation. Invalid proofs, stale
    // bindings and oversized relay traffic must still be discarded here.
    fn receive(
        &mut self,
        now: Instant,
        from: SocketAddrV4,
        packet: &mut [u8],
        mut send: impl FnMut(SocketAddrV4, &[u8]),
    ) -> bool {
        if packet.len() < HEADER || !matches!(&packet[..4], b"FWB0" | b"FWC1" | b"FWR0" | b"FWE0") {
            return false;
        }
        let token: &Token = packet[4..HEADER].try_into().unwrap();
        let owner = self.clients.get(token);
        let Some(pair) = self.pairs.get_mut(owner.unwrap_or(token)) else {
            return false;
        };
        if from.port() < 1024 || packet.len() > MAX_PACKET || pair.expired(now) {
            return true;
        }
        let [host, client] = &mut pair.sides;
        let (src, dst) = if owner.is_some() {
            (client, host)
        } else {
            (host, client)
        };
        if *from.ip() != src.ip
            || src.endpoint().is_some_and(|addr| addr != from)
            || dst.endpoint() == Some(from)
        {
            return true;
        }
        // Release a completed punch or a closed client without making the
        // next wave of players wait for idle expiry. A successful direct
        // client never bound here, so only its ticket IP and token are known.
        if packet.len() == HEADER && &packet[..4] == b"FWE0" {
            if let Some(&host_token) = owner {
                self.pairs.remove(&host_token);
                self.clients.remove(token);
            }
            return true;
        }
        if &packet[..4] == b"FWR0" {
            let Some(to) = dst.endpoint() else {
                return true;
            };
            if src.endpoint() != Some(from)
                || packet.len() == HEADER
                || !src.data.take(now, packet.len())
                || !self.data.take(now, packet.len())
            {
                return true;
            }
            src.last_data = Some(now);
            packet[..4].copy_from_slice(b"FWR1");
            packet[4..HEADER].copy_from_slice(&dst.token);
            send(to, packet);
            return true;
        }
        if packet.len() != HEADER + 8 || !src.control.take(now, 0) || !self.control.take(now, 0) {
            return true;
        }
        let first_proof = match &packet[..4] {
            b"FWB0" if packet[HEADER..] == [0; 8] => {
                if src.endpoint().is_none() {
                    if let Some(challenge) = src.challenge(from) {
                        packet[..4].copy_from_slice(b"FWC0");
                        packet[HEADER..].copy_from_slice(&challenge);
                        send(from, packet);
                    }
                    return true;
                }
                false
            }
            b"FWC1" => {
                let Some(b) = &mut src.binding else {
                    return true;
                };
                if b.addr != from || !bool::from(b.challenge.ct_eq(&packet[HEADER..])) {
                    return true;
                }
                let first = !b.proven;
                b.proven = true;
                first
            }
            _ => return true,
        };
        if let Some(to) = dst.endpoint() {
            send(from, &src.ready(pair.punch.then_some(to)));
            // The first peer's proof got no reply. Pay back that one deferred
            // response exactly once, even if either side retries its proof.
            if first_proof {
                send(to, &dst.ready(pair.punch.then_some(from)));
            }
        }
        true
    }
}

#[derive(Clone)]
pub struct Relay {
    port: u16,
    state: Arc<Mutex<State>>,
}

impl Relay {
    pub fn new(port: u16) -> Self {
        let now = Instant::now();
        Self {
            port,
            state: Arc::new(Mutex::new(State {
                pairs: HashMap::new(),
                clients: HashMap::new(),
                control: Budget::new(now, 0),
                data: Budget::new(now, DEFAULT_RELAY_KIB_S * 1024),
            })),
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn limit_kib_s(&self) -> u32 {
        self.state.lock().unwrap().data.bytes_per_second / 1024
    }

    pub fn set_limit_kib_s(&self, limit: u32) -> bool {
        if !(MIN_RELAY_KIB_S..=DEFAULT_RELAY_KIB_S).contains(&limit) {
            return false;
        }
        let mut state = self.state.lock().unwrap();
        state.data.set_rate(Instant::now(), limit * 1024);
        true
    }

    pub fn allocate(
        &self,
        room: usize,
        host: Ipv4Addr,
        client: Ipv4Addr,
        mode: u8,
    ) -> Option<(Token, Token)> {
        if !(1..=3).contains(&mode) || !unicast(host) || !unicast(client) {
            return None;
        }
        let now = Instant::now();
        let mut state = self.state.lock().unwrap();
        let State { pairs, clients, .. } = &mut *state;
        // Expiry is checked on every use. Reclaim slots here to keep scans
        // off the packet path, including under a flood of unknown tokens.
        pairs.retain(|_, pair| !pair.expired(now));
        clients.retain(|_, owner| pairs.contains_key(owner));
        if pairs.len() >= TOTAL || pairs.values().filter(|p| p.room == room).count() >= PER_ROOM {
            return None;
        }
        let mut a = [0; 16];
        let mut b = [0; 16];
        getrandom::fill(&mut a).ok()?;
        getrandom::fill(&mut b).ok()?;
        if a == b
            || [a, b]
                .iter()
                .any(|t| pairs.contains_key(t) || clients.contains_key(t))
        {
            return None;
        }
        let punch = mode != 3
            && ((public(host) && public(client)) || (host.is_loopback() && host == client));
        pairs.insert(
            a,
            Pair {
                room,
                created: now,
                punch,
                sides: [Side::new(a, host, now), Side::new(b, client, now)],
            },
        );
        clients.insert(b, a);
        Some((a, b))
    }

    pub fn cancel_room(&self, room: usize) {
        let mut state = self.state.lock().unwrap();
        let State { pairs, clients, .. } = &mut *state;
        pairs.retain(|_, pair| pair.room != room);
        clients.retain(|_, owner| pairs.contains_key(owner));
    }

    pub fn cancel(&self, host_token: Token) {
        let mut state = self.state.lock().unwrap();
        if let Some(pair) = state.pairs.remove(&host_token) {
            state.clients.remove(&pair.sides[1].token);
        }
    }

    pub async fn serve(self, socket: UdpSocket) -> io::Result<()> {
        // One extra byte detects truncation of oversized UDP datagrams.
        let mut packet = [0; MAX_PACKET + 1];
        // recv_from participates in Tokio's cooperative scheduling. Also cap
        // receive work, including junk, at 1024 datagrams per 10 ms batch.
        // No task or per-address state is created for an unknown sender.
        let mut batches = batches();
        let mut left = 0;
        loop {
            if left == 0 {
                batches.tick().await;
                left = BATCH;
            }
            left -= 1;
            let (len, from) = match socket.recv_from(&mut packet).await {
                Ok((len, SocketAddr::V4(from))) => (len, from),
                Ok(_) => continue,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::ConnectionRefused
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::HostUnreachable
                            | io::ErrorKind::NetworkUnreachable
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(e) => return Err(e),
            };
            self.state.lock().unwrap().receive(
                Instant::now(),
                from,
                &mut packet[..len],
                |to, buf| {
                    // Drop UDP loss/congestion locally. Never queue behind a peer
                    // or hold the state lock across an await.
                    let _ = socket.try_send_to(buf, SocketAddr::V4(to));
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IP: Ipv4Addr = Ipv4Addr::LOCALHOST;
    const HOST: SocketAddrV4 = SocketAddrV4::new(IP, 42002);
    const CLIENT: SocketAddrV4 = SocketAddrV4::new(IP, 51423);
    const OTHER: SocketAddrV4 = SocketAddrV4::new(IP, 51424);
    type Replies = Vec<(SocketAddrV4, Vec<u8>)>;

    fn frame(kind: &[u8; 4], token: Token, body: &[u8]) -> Vec<u8> {
        [&kind[..], &token, body].concat()
    }

    fn bind(token: Token) -> Vec<u8> {
        frame(b"FWB0", token, &[0; 8])
    }

    fn data(token: Token) -> Vec<u8> {
        frame(b"FWR0", token, b"x")
    }

    fn inject(r: &Relay, now: Instant, from: SocketAddrV4, mut packet: Vec<u8>) -> Replies {
        let mut out = Vec::new();
        r.state
            .lock()
            .unwrap()
            .receive(now, from, &mut packet, |to, bytes| {
                out.push((to, bytes.to_vec()));
            });
        out
    }

    fn proof(r: &Relay, now: Instant, from: SocketAddrV4, token: Token) -> Vec<u8> {
        let replies = inject(r, now, from, bind(token));
        assert_eq!(replies.len(), 1);
        let (to, challenge) = &replies[0];
        assert_eq!(from, *to);
        assert_eq!(challenge.len(), 28);
        assert_eq!(challenge[..20], frame(b"FWC0", token, &[]));
        frame(b"FWC1", token, &challenge[20..])
    }

    fn connect(r: &Relay, room: usize, client: SocketAddrV4, mode: u8) -> (Token, Token, Replies) {
        let (h, c) = r.allocate(room, IP, *client.ip(), mode).unwrap();
        let now = Instant::now();
        let h_proof = proof(r, now, HOST, h);
        let c_proof = proof(r, now, client, c);
        assert!(inject(r, now, HOST, h_proof).is_empty());
        let out = inject(r, now, client, c_proof);
        assert_eq!(out.len(), 2);
        (h, c, out)
    }

    #[test]
    fn both_exact_endpoints_must_prove_before_any_disclosure_or_forwarding() {
        let r = Relay::new(42006);
        let (h, c) = r.allocate(0, IP, IP, 2).unwrap();
        let now = Instant::now();
        for from in [
            SocketAddrV4::new(IP, 53),
            "127.0.0.2:42002".parse().unwrap(),
        ] {
            assert!(inject(&r, now, from, bind(h)).is_empty());
        }
        let hp = proof(&r, now, HOST, h);
        assert_eq!(hp, proof(&r, now, HOST, h));
        let cp = proof(&r, now, CLIENT, c);
        assert!(inject(&r, now, HOST, hp.clone()).is_empty());
        assert!(inject(&r, now, OTHER, cp.clone()).is_empty());
        let mut wrong = cp.clone();
        wrong[27] ^= 1;
        assert!(inject(&r, now, CLIENT, wrong).is_empty());
        assert!(inject(&r, now, HOST, data(h)).is_empty());
        assert!(inject(&r, now, CLIENT, data(c)).is_empty());
        assert!(inject(&r, now, HOST, bind(h)).is_empty());

        let host_reply = (HOST, frame(b"FWB1", h, &[127, 0, 0, 1, 0xc8, 0xdf]));
        let client_reply = (CLIENT, frame(b"FWB1", c, &[127, 0, 0, 1, 0xa4, 0x12]));
        assert_eq!(
            inject(&r, now, CLIENT, cp),
            [client_reply.clone(), host_reply.clone()]
        );
        assert_eq!(inject(&r, now, HOST, hp), [host_reply]);
        assert_eq!(inject(&r, now, CLIENT, bind(c)), [client_reply]);
        for packet in [bind(c), data(c), data(h)] {
            assert!(inject(&r, now, OTHER, packet).is_empty());
        }
    }

    #[test]
    fn release_reclaims_both_keys_only_for_the_client() {
        let r = Relay::new(42006);
        let end = |t| frame(b"FWE0", t, &[]);
        for _ in 0..PER_ROOM + 1 {
            let (h, c, _) = connect(&r, 0, CLIENT, 3);
            let now = Instant::now();
            inject(&r, now, HOST, end(h));
            inject(&r, now, OTHER, end(c));
            assert_eq!(inject(&r, now, CLIENT, data(c)).len(), 1);
            inject(&r, now, CLIENT, end(c));
            assert!(r.state.lock().unwrap().pairs.is_empty());
            assert!(r.state.lock().unwrap().clients.is_empty());
        }
        let (_, c) = r.allocate(0, IP, IP, 1).unwrap();
        inject(&r, Instant::now(), CLIENT, end(c));
        assert!(r.state.lock().unwrap().pairs.is_empty());
    }

    #[test]
    fn cancelling_one_room_removes_all_its_keys_and_keeps_other_peers_live() {
        let r = Relay::new(42001);
        let (h, c, _) = connect(&r, 0, CLIENT, 3);
        let (a, b, _) = connect(&r, 1, OTHER, 3);
        let (pending, _) = r.allocate(0, IP, IP, 2).unwrap();
        r.clone().cancel_room(0);
        let now = Instant::now();
        assert!(inject(&r, now, HOST, data(h)).is_empty());
        assert!(inject(&r, now, CLIENT, data(c)).is_empty());
        assert!(inject(&r, now, HOST, bind(pending)).is_empty());
        assert_eq!(inject(&r, now, HOST, data(a)).len(), 1);
        assert_eq!(inject(&r, now, OTHER, data(b)).len(), 1);
        let state = r.state.lock().unwrap();
        assert_eq!(state.pairs.len(), 1);
        assert_eq!(state.clients.len(), 1);
    }

    #[test]
    fn private_peers_and_forced_relay_get_only_zero_addresses() {
        let r = Relay::new(42006);
        for ip in [
            "10.0.0.1",
            "100.64.0.1",
            "127.0.0.2",
            "169.254.1.2",
            "172.16.0.1",
            "192.168.0.1",
            "192.0.2.2",
            "198.18.0.1",
        ] {
            assert!(!public(ip.parse().unwrap()));
        }
        for ip in ["0.0.0.0", "224.0.0.1", "240.0.0.1", "255.255.255.255"] {
            assert!(r.allocate(0, IP, ip.parse().unwrap(), 1).is_none());
        }
        let public_ip = Ipv4Addr::new(8, 8, 8, 8);
        let (host, _) = r.allocate(0, public_ip, public_ip, 1).unwrap();
        assert!(r.state.lock().unwrap().pairs[&host].punch);
        for (addr, mode) in [
            (CLIENT, 3),
            (SocketAddrV4::new(public_ip, 42002), 1),
            ("10.1.2.3:45000".parse().unwrap(), 2),
        ] {
            let (h, c, out) = connect(&r, 0, addr, mode);
            assert_eq!(
                out,
                [
                    (addr, frame(b"FWB1", c, &[0; 6])),
                    (HOST, frame(b"FWB1", h, &[0; 6])),
                ]
            );
        }
    }

    #[test]
    fn forwarding_is_confined_to_one_pair_and_preserves_opaque_data() {
        let r = Relay::new(42006);
        let (a, b, _) = connect(&r, 0, CLIENT, 3);
        let (h, c, _) = connect(&r, 1, OTHER, 3);
        let now = Instant::now();
        let body = frame(b"FWR0", h, &c);
        assert_eq!(
            inject(&r, now, HOST, frame(b"FWR0", a, &body)),
            [(CLIENT, frame(b"FWR1", b, &body))]
        );
        assert_eq!(
            inject(&r, now, OTHER, data(c)),
            [(HOST, frame(b"FWR1", h, b"x"))]
        );
        assert!(inject(&r, now, CLIENT, data(c)).is_empty());
        assert!(inject(&r, now, OTHER, data(b)).is_empty());
        for packet in [
            vec![],
            vec![0; HEADER - 1],
            frame(b"FWR0", a, &[]),
            frame(b"FWR0", a, &[1; 1537]),
            frame(b"FWB0", a, &[0; 7]),
            frame(b"FWB0", a, &[0; 9]),
            frame(b"FWB0", a, &[1; 8]),
            frame(b"FWR1", a, &[0; 8]),
            frame(b"????", a, &[0; 8]),
        ] {
            assert!(inject(&r, now, HOST, packet).is_empty());
        }
        r.clone().cancel(a);
        assert!(inject(&r, now, HOST, data(a)).is_empty());
        assert!(inject(&r, now, CLIENT, data(b)).is_empty());
        assert_eq!(
            inject(&r, now, HOST, data(h)),
            [(OTHER, frame(b"FWR1", c, b"x"))]
        );
    }

    #[test]
    fn shared_port_keeps_quic_headers_that_look_like_relay_frames() {
        let r = Relay::new(42001);
        let (h, c, _) = connect(&r, 0, CLIENT, 3);
        let mut unknown = h;
        unknown[0] ^= 1;
        let quic = frame(b"FWR0", unknown, &[7; 8]);
        let relay = frame(b"FWR0", h, &[1; 8]);
        let tail = frame(b"FWB0", unknown, &[2; 3]);
        let mut buf = [relay.clone(), quic.clone(), relay, tail.clone()].concat();
        let mut meta = quinn::udp::RecvMeta {
            addr: SocketAddr::V4(HOST),
            len: buf.len(),
            stride: quic.len(),
            ..Default::default()
        };
        buf.push(0); // Spare capacity, so the short tail is complete.
        let mut left = 4;
        let mut replies = Vec::new();
        r.state
            .lock()
            .unwrap()
            .filter(&mut meta, &mut buf, &mut left, |to, bytes| {
                replies.push((to, bytes.to_vec()));
            });
        assert_eq!(left, 0);
        assert_eq!(meta.stride, quic.len());
        assert_eq!(buf[..meta.len], [quic, tail].concat());
        assert_eq!(replies, vec![(CLIENT, frame(b"FWR1", c, &[1; 8])); 2]);
    }

    #[test]
    fn shared_port_rejects_truncation_and_counts_each_datagram() {
        let r = Relay::new(42001);
        let (h, _, _) = connect(&r, 0, CLIENT, 3);
        let mut state = r.state.lock().unwrap();
        for (mut buf, stride, kept) in [
            (vec![], 0, 0),
            (data(h), 28, 0),
            (frame(b"FWR0", h, &[0; MAX_PACKET - HEADER]), MAX_PACKET, 0),
            (frame(b"FWR0", h, &[0; 1472 - HEADER]), 1472, 0),
            ([vec![0; 28], bind(h), bind(h)].concat(), 28, 28),
        ] {
            let mut meta = quinn::udp::RecvMeta {
                addr: SocketAddr::V4(HOST),
                len: buf.len(),
                stride,
                ..Default::default()
            };
            let mut left = 1;
            state.filter(&mut meta, &mut buf, &mut left, |_, _| {
                panic!("unexpected reply")
            });
            assert_eq!(left, 0);
            assert_eq!(meta.len, kept);
        }
    }

    #[test]
    fn setup_and_live_expiry_require_two_way_data() {
        let r = Relay::new(42006);
        let (h, c, _) = connect(&r, 0, CLIENT, 3);
        let (a, b, _) = connect(&r, 0, OTHER, 1);
        let (pending, _) = r.allocate(0, IP, IP, 2).unwrap();
        let start = Instant::now();
        let p = proof(&r, start, HOST, pending);
        assert_eq!(inject(&r, start, HOST, data(h)).len(), 1);
        assert_eq!(inject(&r, start, CLIENT, data(c)).len(), 1);
        assert_eq!(inject(&r, start, HOST, data(a)).len(), 1);
        assert_eq!(inject(&r, start, OTHER, bind(b)).len(), 1);
        assert!(inject(&r, start + SETUP, OTHER, data(b)).is_empty());
        assert!(inject(&r, start + SETUP, HOST, p).is_empty());
        assert!(inject(&r, start + SETUP, HOST, bind(pending)).is_empty());
        let later = start + Duration::from_secs(61);
        assert_eq!(inject(&r, later, HOST, data(h)).len(), 1);
        assert_eq!(inject(&r, later, CLIENT, bind(c)).len(), 1);
        assert!(inject(&r, start + IDLE, HOST, data(h)).is_empty());
        assert!(inject(&r, start + IDLE, CLIENT, data(c)).is_empty());
    }

    #[test]
    fn bounds_and_reclaims_both_token_indexes() {
        let r = Relay::new(42006);
        for i in 0..TOTAL {
            assert!(r.allocate(i / PER_ROOM, IP, IP, 2).is_some());
            if i == PER_ROOM - 1 {
                assert!(r.allocate(0, IP, IP, 2).is_none());
            }
        }
        assert!(r.allocate(TOTAL, IP, IP, 2).is_none());
        for p in r.state.lock().unwrap().pairs.values_mut() {
            p.created -= SETUP;
        }
        assert!(r.allocate(0, IP, IP, 2).is_some());
        assert_eq!(r.state.lock().unwrap().pairs.len(), 1);
        assert_eq!(r.state.lock().unwrap().clients.len(), 1);
    }

    #[test]
    fn live_limit_is_shared_across_rooms_and_directions() {
        let r = Relay::new(42001);
        let (h, _, _) = connect(&r, 0, CLIENT, 3);
        let (_, c, _) = connect(&r, 1, OTHER, 3);
        let admin = r.clone();
        assert_eq!(r.limit_kib_s(), 32768);
        assert!(admin.set_limit_kib_s(16));
        for invalid in [0, 15, 32769, u32::MAX] {
            assert!(!admin.set_limit_kib_s(invalid));
        }
        assert_eq!(r.limit_kib_s(), 16);
        let now = Instant::now();
        let packet = |token| frame(b"FWR0", token, &[42; 1024 - HEADER]);
        for _ in 0..8 {
            assert_eq!(inject(&r, now, HOST, packet(h)).len(), 1);
            assert_eq!(inject(&r, now, OTHER, packet(c)).len(), 1);
        }
        assert!(inject(&r, now, HOST, data(h)).is_empty());
        assert!(inject(&r, now, OTHER, data(c)).is_empty());
        assert_eq!(inject(&r, now, OTHER, bind(c)).len(), 1);
        assert!(admin.set_limit_kib_s(DEFAULT_RELAY_KIB_S));
        assert_eq!(r.limit_kib_s(), 32768);
        let later = Instant::now() + Duration::from_millis(1);
        assert_eq!(inject(&r, later, OTHER, packet(c)).len(), 1);
    }

    #[test]
    fn rate_edits_preserve_spent_credits_and_refill_at_the_old_rate() {
        let now = Instant::now();
        let mut budget = Budget::<4>::new(now, 16 * 1024);
        assert!(budget.take(now, 16 * 1024));
        let later = now + Duration::from_millis(125);
        budget.set_rate(later, 32 * 1024);
        assert_eq!(budget.packets, 3.5);
        assert_eq!(budget.bytes, 2048.0);
        budget.set_rate(later, 16 * 1024);
        budget.set_rate(later, 16 * 1024);
        assert!(budget.take(later, 2048));
        assert!(!budget.take(later, 1));
        let refill = later + Duration::from_micros(62_500);
        assert!(budget.take(refill, 1024));
        assert!(!budget.take(refill, 1));
    }

    #[test]
    fn packet_and_byte_limits_refill_and_are_shared_globally() {
        let r = Relay::new(42006);
        let (h, c, _) = connect(&r, 0, CLIENT, 3);
        let (pending, _) = r.allocate(0, IP, IP, 1).unwrap();
        let now = Instant::now();
        for _ in 0..16 {
            assert_eq!(inject(&r, now, HOST, bind(pending)).len(), 1);
        }
        assert!(inject(&r, now, HOST, bind(pending)).is_empty());
        let big = frame(b"FWR0", h, &[42; MAX_PACKET - HEADER]);
        for _ in 0..(256 * 1024 / MAX_PACKET) {
            assert_eq!(inject(&r, now, HOST, big.clone()).len(), 1);
        }
        assert!(inject(&r, now, HOST, big.clone()).is_empty());
        for _ in 0..512 {
            assert_eq!(inject(&r, now, CLIENT, data(c)).len(), 1);
        }
        assert!(inject(&r, now, CLIENT, data(c)).is_empty());
        let later = now + Duration::from_millis(100);
        assert_eq!(inject(&r, later, HOST, big).len(), 1);
        assert_eq!(inject(&r, later, HOST, bind(pending)).len(), 1);
        r.state.lock().unwrap().data.bytes = 0.0;
        assert!(inject(&r, later, CLIENT, data(c)).is_empty());
        r.state.lock().unwrap().data.packets = 0.0;
        assert!(inject(&r, later + Duration::from_micros(1), HOST, data(h)).is_empty());
        assert_eq!(
            inject(&r, later + Duration::from_millis(1), CLIENT, data(c)).len(),
            1
        );
    }

    #[tokio::test]
    #[ignore = "requires loopback UDP sockets"]
    async fn udp_loopback_drops_truncated_datagrams() {
        let socket = UdpSocket::bind((IP, 0)).await.unwrap();
        let relay = Relay::new(socket.local_addr().unwrap().port());
        let (h, c) = relay.allocate(0, IP, IP, 3).unwrap();
        let endpoint = (IP, relay.port());
        let exchange = async {
            let host = UdpSocket::bind((IP, 0)).await.unwrap();
            let client = UdpSocket::bind((IP, 0)).await.unwrap();
            let mut buf = [0; 2048];
            let peers = [(&host, h), (&client, c)];
            for (peer, token) in peers {
                peer.connect(endpoint).await.unwrap();
                peer.send(&bind(token)).await.unwrap();
                assert_eq!(peer.recv(&mut buf).await.unwrap(), 28);
                assert_eq!(buf[..20], frame(b"FWC0", token, &[]));
                buf[3] = b'1';
                peer.send(&buf[..28]).await.unwrap();
            }
            for (peer, token) in peers {
                let n = peer.recv(&mut buf).await.unwrap();
                assert_eq!(buf[..n], frame(b"FWB1", token, &[0; 6]));
            }
            client.send(&frame(b"FWR0", c, &[0; 1800])).await.unwrap();
            client.send(&data(c)).await.unwrap();
            let n = host.recv(&mut buf).await.unwrap();
            assert_eq!(buf[..n], frame(b"FWR1", h, b"x"));
            host.send(&data(h)).await.unwrap();
            let n = client.recv(&mut buf).await.unwrap();
            assert_eq!(buf[..n], frame(b"FWR1", c, b"x"));
        };
        tokio::select! {
            res = relay.serve(socket) => panic!("relay exited: {res:?}"),
            res = tokio::time::timeout(Duration::from_secs(2), exchange) => res.unwrap(),
        }
    }
}
