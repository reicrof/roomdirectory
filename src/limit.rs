use std::{
    collections::HashMap,
    net::IpAddr,
    time::{Duration, Instant},
};

// Bound both the cost of handshakes and the state allocated for new sources.
// Several friends behind a single home NAT may all be connecting at once.
#[derive(Default)]
pub struct Attempts<const MAX: u32 = 32>(HashMap<IpAddr, (Instant, u32)>);
impl<const MAX: u32> Attempts<MAX> {
    pub fn allow(&mut self, addr: IpAddr, now: Instant) -> bool {
        let network = match addr.to_canonical() {
            IpAddr::V6(a) => IpAddr::V6((a.to_bits() & (u128::MAX << 64)).into()),
            v4 => v4,
        };
        const WINDOW: Duration = Duration::from_secs(10);
        if self.0.len() >= 1024 && !self.0.contains_key(&network) {
            self.0
                .retain(|_, (start, _)| now.duration_since(*start) < WINDOW);
            if self.0.len() >= 1024 {
                return false;
            }
        }
        let attempt = self.0.entry(network).or_insert((now, 0));
        if now.duration_since(attempt.0) >= WINDOW {
            *attempt = (now, 0);
        }
        if attempt.1 >= MAX {
            return false;
        }
        attempt.1 += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shares_limits_by_network_and_expires() {
        let mut attempts = Attempts::<32>::default();
        let now = Instant::now();
        for ip in ["127.0.0.1", "2001:db8::1"] {
            for _ in 0..32 {
                assert!(attempts.allow(ip.parse().unwrap(), now));
            }
        }
        assert!(!attempts.allow("::ffff:127.0.0.1".parse().unwrap(), now));
        assert!(!attempts.allow("2001:db8::123".parse().unwrap(), now));
        assert!(attempts.allow("2001:db8:0:1::123".parse().unwrap(), now));
        assert!(attempts.allow("127.0.0.1".parse().unwrap(), now + Duration::from_secs(10)));
    }
}
