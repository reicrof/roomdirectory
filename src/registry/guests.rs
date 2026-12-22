//! Guest codes are bound to a process, not to its IP address. A short outage
//! keeps the slot private. Only a reconnect with the same secret and identity
//! can resume it. No public identifier doubles as a registration credential.
use super::*;

pub(super) struct Lease {
    pub(super) code: String,
    pub(super) empty_since: Option<Instant>,
    pub(super) fingerprint: [u8; 32],
    resume: zeroize::Zeroizing<[u8; 32]>,
    protocol: u32,
    deadline: Instant,
    ip: Ipv4Addr,
    expires: Option<Instant>,
    pub(super) quitting: bool,
}

impl Registration {
    pub fn guest_deadline(&self) -> Option<Instant> {
        self.dir.borrow().slots[self.index]
            .lease
            .as_ref()
            .map(|lease| lease.deadline)
    }
}

impl Registry {
    pub fn enable_guests(&mut self, limit: usize) {
        self.guest_limit = limit;
        self.guest_enabled = limit != 0;
        self.slots.extend((0..limit).map(|_| {
            Slot::new(
                Room {
                    key: [0; 64],
                    host: String::new(),
                    port: 0,
                    name: None,
                    alias: None,
                    lease: None,
                },
                true,
            )
        }));
    }

    pub fn register_guest(
        dir: &Directory,
        protocol: u32,
        ip: IpAddr,
        fingerprint: [u8; 32],
        resume: [u8; 32],
    ) -> Result<Registration> {
        let IpAddr::V4(addr) = ip else {
            return Err(Error::Unavailable);
        };
        let mut reg = dir.borrow_mut();
        let now = Instant::now();
        reg.expire_guests(now);
        for old in &reg.retired {
            if let Some((secret, reason)) = &old.revoked
                && old.until > now
                && bool::from(secret.ct_eq(&resume))
            {
                return Err(*reason);
            }
        }
        let mut reclaim = None;
        let mut from_ip = 0;
        for (i, slot) in reg.slots.iter().enumerate() {
            if let Some(lease) = &slot.lease {
                if bool::from(lease.resume.ct_eq(&resume)) {
                    if slot.live.is_some()
                        || lease.fingerprint != fingerprint
                        || protocol != lease.protocol
                    {
                        return Err(Error::Denied);
                    }
                    reclaim = Some(i);
                } else if lease.ip == addr {
                    from_ip += 1;
                }
            }
        }
        if reclaim.is_none() && !reg.guest_enabled {
            return Err(Error::HostingDisabled);
        }
        if reg.paused && reclaim.is_none() {
            return Err(Error::Locked);
        }
        if from_ip >= 2 {
            return Err(Error::Busy);
        }
        let index = if let Some(index) = reclaim {
            index
        } else {
            if !reg.guest_attempts.allow(ip, now) {
                return Err(Error::Busy);
            }
            let index = reg
                .slots
                .iter()
                .position(|s| s.guest && s.lease.is_none())
                .ok_or(Error::Busy)?;
            let code = reg.allocate()?;
            reg.slots[index].lease = Some(Lease {
                code,
                empty_since: Some(now),
                fingerprint,
                resume: zeroize::Zeroizing::new(resume),
                protocol,
                deadline: now + Duration::from_secs(86400),
                ip: addr,
                expires: None,
                quitting: false,
            });
            index
        };
        let lease = reg.slots[index].lease.as_mut().unwrap();
        lease.ip = addr;
        lease.expires = None;
        // Preserve elapsed idle time over a reconnect. A previously occupied
        // room has until its next few heartbeats to confirm occupancy again.
        lease.empty_since.get_or_insert(now);
        let code = lease.code.clone();
        Ok(reg.online(dir, index, protocol, Some(code)))
    }

    pub(super) fn disconnect_guest(&mut self, index: usize) {
        let lease = self.slots[index].lease.as_mut().unwrap();
        if lease.quitting {
            self.retire_guest(index, None);
        } else {
            lease.expires = Some(lease.deadline.min(Instant::now() + Duration::from_secs(30)));
        }
    }

    pub fn set_guest_timeout(&mut self, seconds: u32) {
        self.guest_idle_s = seconds;
        self.expire_guests(Instant::now());
    }

    pub fn expire_guests(&mut self, now: Instant) {
        // Drop retired resume credentials promptly even on a quiet server.
        self.expire_invites(now);
        for index in self.slots.len() - self.guest_limit..self.slots.len() {
            let Some(lease) = &self.slots[index].lease else {
                continue;
            };
            if let Some(end) = lease.expires {
                // Preserve the existing 30-second control reconnect window.
                if end <= now {
                    // A lost connection released after its grace period
                    // may still request a new code under the usual limits.
                    self.disconnected(index, Some(Error::HostExpired));
                    self.retire_guest(index, None);
                }
            } else if lease.empty_since.is_some_and(|since| {
                now.saturating_duration_since(since).as_secs() >= u64::from(self.guest_idle_s)
            }) {
                self.close_listing(index, Some(Error::Idle));
            }
        }
    }

    pub(super) fn retire_guest(&mut self, index: usize, reason: Option<Error>) {
        let slot = &mut self.slots[index];
        let lease = slot.lease.take().unwrap();
        slot.paused = false;
        slot.issued = 0;
        if let Some(relay) = &self.relay {
            relay.cancel_room(index);
        }
        self.quarantine(lease.code, reason.map(|why| (lease.resume, why)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

    fn host(dir: &Directory, id: u8) -> Result<Registration> {
        Registry::register_guest(dir, 7, LOCAL, [id; 32], [id + 10; 32])
    }

    #[test]
    fn empty_timer_uses_remote_seats_without_a_dashboard() {
        use crate::wire::PathSample;
        let dir = Registry::new(vec![]);
        dir.borrow_mut().enable_guests(1);
        dir.borrow_mut().set_guest_timeout(5);
        let reg = host(&dir, 1).unwrap();
        assert!(reg.wants_paths() && !reg.wants_players());
        let report = |active| {
            let paths = [None, Some(PathSample { active, joins: 1 }), None];
            reg.heartbeat(Duration::ZERO, Some(paths)).unwrap();
        };
        report(1);
        dir.borrow_mut()
            .expire_guests(Instant::now() + Duration::from_secs(60));
        assert!(reg.end.borrow().is_none());
        assert_eq!(reg.players(vec![]), Err(Error::Malformed));
        report(0);
        let since = dir.borrow().slots[0]
            .lease
            .as_ref()
            .unwrap()
            .empty_since
            .unwrap();
        report(0);
        dir.borrow_mut()
            .expire_guests(since + Duration::from_millis(4999));
        assert!(reg.end.borrow().is_none());
        dir.borrow_mut()
            .expire_guests(since + Duration::from_secs(5));
        assert_eq!(*reg.end.borrow(), Some(Error::Idle));
        assert!(matches!(host(&dir, 1), Err(Error::Idle)));
    }

    #[test]
    fn shortening_the_timeout_reaps_idle_rooms_without_resetting_the_clock() {
        let dir = Registry::new(vec![]);
        dir.borrow_mut().enable_guests(1);
        dir.borrow_mut().enable_monitor().unwrap();
        dir.borrow_mut().relay = Some(Relay::new(42001));
        let first = host(&dir, 1).unwrap();
        let start = Instant::now() - Duration::from_secs(10);
        dir.borrow_mut().slots[0]
            .lease
            .as_mut()
            .unwrap()
            .empty_since = Some(start);
        drop(first);
        // Re-registering must not buy a fresh timeout every time.
        let back = host(&dir, 1).unwrap();
        assert_eq!(
            dir.borrow().slots[0].lease.as_ref().unwrap().empty_since,
            Some(start)
        );
        let mut reg = dir.borrow_mut();
        assert!(!reg.set_limits(Some(256), Some(4)));
        assert_eq!(reg.snapshot()["limits"]["relay_kib_s"], 32768);
        assert!(reg.set_limits(Some(256), Some(5)));
        assert_eq!(*back.end.borrow(), Some(Error::Idle));
        assert_eq!(reg.snapshot()["guest_hosting"]["active"], 0);
    }

    #[tokio::test]
    async fn ending_a_room_invalidates_pending_offers_and_protects_the_next_host() {
        let dir = Registry::new(vec![]);
        dir.borrow_mut().enable_guests(1);
        dir.borrow_mut().enable_monitor().unwrap();
        dir.borrow_mut().relay = Some(Relay::new(42001));
        let mut old = host(&dir, 1).unwrap();
        old.set_endpoint(Some(Ipv4Addr::LOCALHOST));
        let snapshot = dir.borrow().snapshot();
        let instance = snapshot["instance"].as_str().unwrap();
        let revision = snapshot["revision"].as_u64().unwrap();
        let mut route = Registry::route(&dir, 7, old.listed.as_deref()).unwrap();
        let _pair = route.allocate(LOCAL).unwrap().unwrap();
        let (reply, new) = tokio::join!(route.admit(), async {
            let Some(Command::Offer(_, ack)) = old.commands.recv().await else {
                panic!()
            };
            assert!(!dir.borrow_mut().terminate(instance, revision, 0));
            assert!(dir.borrow_mut().terminate(instance, revision, 1));
            assert_eq!(*old.end.borrow(), Some(Error::Terminated));
            assert!(matches!(host(&dir, 1), Err(Error::Terminated)));
            let new = host(&dir, 2).unwrap();
            ack.send(Ok(())).unwrap();
            new
        });
        assert_eq!(reply, Err(Error::NotFound));
        drop(old);
        assert!(!dir.borrow_mut().terminate(instance, revision, 1));
        assert!(Registry::route(&dir, 7, new.listed.as_deref()).is_ok());
        drop(new);
        let reserved = dir.borrow().snapshot();
        assert!(reserved["rooms"][0]["reserved"].as_bool().unwrap());
        assert!(
            dir.borrow_mut()
                .terminate(instance, reserved["revision"].as_u64().unwrap(), 1)
        );
        assert!(matches!(host(&dir, 2), Err(Error::Terminated)));
        assert!(dir.borrow().slots[0].lease.is_none());
    }

    #[test]
    fn separate_guest_pool_is_opt_in_and_bounded() {
        let dir = Registry::new(vec![]);
        assert!(matches!(host(&dir, 1), Err(Error::HostingDisabled)));
        dir.borrow_mut().enable_guests(3);
        assert!(matches!(
            Registry::register(&dir, 7, &[0; 64]),
            Err(Error::Denied)
        ));
        assert!(matches!(Registry::route(&dir, 7, None), Err(Error::Denied)));
        let first = host(&dir, 1).unwrap();
        let second = host(&dir, 2).unwrap();
        assert_ne!(first.listed, second.listed);
        assert!(matches!(host(&dir, 3), Err(Error::Busy)));
        let other =
            Registry::register_guest(&dir, 7, "192.0.2.1".parse().unwrap(), [4; 32], [14; 32])
                .unwrap();
        assert!(matches!(
            Registry::register_guest(&dir, 7, "192.0.2.2".parse().unwrap(), [5; 32], [15; 32]),
            Err(Error::Busy)
        ));
        for reg in [first, second, other] {
            reg.quit();
        }
        for id in [6, 7] {
            host(&dir, id).unwrap().quit();
        }
        assert!(matches!(host(&dir, 8), Err(Error::Busy)));
    }

    #[test]
    fn only_the_original_host_can_resume_during_grace() {
        let dir = Registry::new(vec![]);
        dir.borrow_mut().enable_guests(1);
        let first = host(&dir, 1).unwrap();
        let code = first.listed.clone().unwrap();
        assert!(matches!(host(&dir, 1), Err(Error::Denied)));
        drop(first);
        assert!(Registry::route(&dir, 7, Some(&code)).is_err());
        assert!(matches!(host(&dir, 2), Err(Error::Busy)));
        assert!(matches!(
            Registry::register_guest(&dir, 7, LOCAL, [2; 32], [11; 32]),
            Err(Error::Denied)
        ));
        assert!(matches!(
            Registry::register_guest(&dir, 7, LOCAL, [1; 32], [12; 32]),
            Err(Error::Busy)
        ));
        dir.borrow_mut().guest_enabled = false;
        assert_eq!(
            host(&dir, 1).unwrap().listed.as_deref(),
            Some(code.as_str())
        );
        let mut reg = dir.borrow_mut();
        reg.expire_guests(Instant::now() + Duration::from_secs(31));
        assert!(reg.slots[0].lease.is_none());
        assert!(!reg.available(&code));
        reg.guest_enabled = true;
        drop(reg);
        let next = host(&dir, 2).unwrap();
        assert_ne!(next.listed.as_deref(), Some(code.as_str()));
        next.quit();
        drop(next);
        assert!(dir.borrow().slots[0].lease.is_none());
    }

    #[tokio::test]
    async fn handed_off_identity_is_the_acknowledging_hosts() {
        let dir = Registry::new(vec![]);
        dir.borrow_mut().enable_guests(1);
        dir.borrow_mut().relay = Some(Relay::new(42001));
        let mut reg = host(&dir, 3).unwrap();
        reg.set_endpoint(Some(Ipv4Addr::LOCALHOST));
        let mut route = Registry::route(&dir, 7, reg.listed.as_deref()).unwrap();
        let pair = route.allocate(LOCAL).unwrap().unwrap();
        assert_eq!(pair.client.mode, 2);
        let (answer, ticket) = tokio::join!(route.admit(), async {
            let Some(Command::Offer(offer, ack)) = reg.commands.recv().await else {
                panic!()
            };
            assert_ne!(offer.assistance.unwrap().token, pair.client.token);
            ack.send(Ok(())).unwrap();
            offer.ticket
        });
        let mut reply = answer.unwrap();
        pair.client.wrap(&mut reply);
        assert_eq!(reply.len(), 100);
        assert_eq!(reply[..2], [32, 2]);
        assert_eq!(reply[36..68], ticket);
        assert_eq!(reply[68..], [3; 32]);
    }
}
