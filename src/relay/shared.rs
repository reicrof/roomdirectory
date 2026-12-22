//! Share Quinn's receive loop and UDP socket with the optional relay.
use super::{BATCH, MAX_PACKET, Relay, State, batches};
use quinn::{
    AsyncUdpSocket, Endpoint, EndpointConfig, Runtime, ServerConfig, TokioRuntime, UdpPoller,
    udp::{RecvMeta, Transmit},
};
use std::{
    fmt,
    io::{self, IoSliceMut},
    net::{SocketAddr, SocketAddrV4, UdpSocket},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, ready},
    time::Instant,
};

struct Shared {
    socket: Arc<dyn AsyncUdpSocket>,
    relay: Relay,
    budget: Mutex<(tokio::time::Interval, usize)>,
}

impl fmt::Debug for Shared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shared")
            .field("socket", &self.socket)
            .finish()
    }
}

impl Relay {
    pub fn shared_server(self, server: ServerConfig, addr: SocketAddr) -> io::Result<Endpoint> {
        let runtime = Arc::new(TokioRuntime);
        let socket = runtime.wrap_udp_socket(UdpSocket::bind(addr)?)?;
        let shared = Arc::new(Shared {
            socket,
            relay: self,
            budget: Mutex::new((batches(), 0)),
        });
        Endpoint::new_with_abstract_socket(EndpointConfig::default(), Some(server), shared, runtime)
    }
}

impl State {
    // GRO can combine discovery and relay traffic from the same address.
    // Compact only the surviving QUIC datagrams, preserving their stride
    // and the final (possibly shorter) datagram. Never forward a cut tail.
    pub(super) fn filter(
        &mut self,
        meta: &mut RecvMeta,
        buf: &mut [u8],
        left: &mut usize,
        mut send: impl FnMut(SocketAddrV4, &[u8]),
    ) {
        let SocketAddr::V4(from) = meta.addr else {
            return;
        };
        let len = std::mem::take(&mut meta.len);
        if meta.stride == 0 || len == 0 || len > buf.len() {
            *left = left.saturating_sub(1);
            return;
        }
        let now = Instant::now();
        for start in (0..len).step_by(meta.stride).take(*left) {
            *left -= 1;
            let end = (start + meta.stride).min(len);
            // Quinn allocates 1472 bytes per segment, more than MAX_PACKET.
            // A relay-sized tail at capacity has no spare byte to rule out
            // truncation, even if a future socket uses smaller buffers.
            if end == buf.len() && (end - start < meta.stride || end - start <= MAX_PACKET) {
                break;
            }
            if !self.receive(now, from, &mut buf[start..end], &mut send) {
                if start != meta.len {
                    buf.copy_within(start..end, meta.len);
                }
                meta.len += end - start;
            }
        }
    }
}

impl AsyncUdpSocket for Shared {
    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        metas: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut budget = self.budget.lock().unwrap();
        let (timer, left) = &mut *budget;
        if *left == 0 {
            ready!(timer.poll_tick(cx));
            *left = BATCH;
        }
        let n = ready!(self.socket.poll_recv(cx, bufs, metas))?;
        let mut state = self.relay.state.lock().unwrap();
        for (buf, meta) in bufs.iter_mut().zip(metas).take(n) {
            state.filter(meta, buf, left, |to, contents| {
                let _ = self.socket.try_send(&Transmit {
                    destination: SocketAddr::V4(to),
                    contents,
                    ecn: None,
                    segment_size: None,
                    src_ip: None,
                });
            });
        }
        // Empty buffers are valid and still count towards Quinn's work limit.
        Poll::Ready(Ok(n))
    }

    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        self.socket.clone().create_io_poller()
    }

    fn try_send(&self, transmit: &Transmit<'_>) -> io::Result<()> {
        self.socket.try_send(transmit)
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    fn max_receive_segments(&self) -> usize {
        self.socket.max_receive_segments()
    }

    fn max_transmit_segments(&self) -> usize {
        self.socket.max_transmit_segments()
    }

    fn may_fragment(&self) -> bool {
        self.socket.may_fragment()
    }
}
