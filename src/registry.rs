//! Dedicated hosts have configured destinations. Temporary player hosts use
//! a separate bounded pool with no advertised address or static credentials.
mod guests;
mod monitor;
pub mod passwords;
mod storage;
use crate::config::{Key, Room, reserved};
use crate::relay::Relay;
use crate::wire::{Assistance, Error, Result, Ticket};
use guests::Lease;
use std::{
    cell::RefCell,
    collections::VecDeque,
    fs,
    io::Write,
    net::{IpAddr, Ipv4Addr},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::sync::{Mutex, mpsc, oneshot, watch};

pub type Directory = Rc<RefCell<Registry>>;

pub enum Command {
    Offer(Offer, oneshot::Sender<Result<()>>),
    Announce(String),
}

pub struct Offer {
    pub ticket: Ticket,
    pub assistance: Option<Assistance>,
}

// A rejected ticket or cancelled join releases the provisional relay pair.
pub struct Allocation {
    relay: Relay,
    host: Option<[u8; 16]>,
    pub client: Assistance,
}

impl Allocation {
    pub fn commit(&mut self) {
        self.host = None;
    }
}

impl Drop for Allocation {
    fn drop(&mut self) {
        if let Some(token) = self.host {
            self.relay.cancel(token);
        }
    }
}

// Keep a forced closure with the quarantined code. If the QUIC close was
// lost, an automatic retry must not immediately claim a fresh room.
struct Retired {
    until: Instant,
    code: String,
    revoked: Option<(zeroize::Zeroizing<[u8; 32]>, Error)>,
}

struct Online {
    end: watch::Sender<Option<Error>>,
    endpoint: Option<Ipv4Addr>,
    since: Instant,
    heartbeat: Instant,
    rtt_ms: Option<f64>,
    paths: Option<crate::wire::Paths>,
    players: Option<Vec<crate::wire::Player>>,
    protocol: u32,
    channel: mpsc::Sender<Command>,
    code: Option<String>,
    creating: bool,
}

struct Slot {
    // A dedicated host that was ended must wait for an explicit resume.
    terminated: bool,
    guest: bool,
    lease: Option<Lease>,
    paused: bool,
    issued: u64,
    failed_passwords: u64,
    password_revision: u64,
    room: Room,
    live: Option<Online>,
}

pub struct Registry {
    guest_idle_s: u32,
    guest_limit: usize,
    guest_enabled: bool,
    guest_attempts: crate::limit::Attempts<4>,
    pub relay: Option<Relay>,
    paused: bool,
    monitor: Option<monitor::Monitor>,
    passwords: Option<passwords::Store>,
    slots: Vec<Slot>,
    lease_writer: Arc<Mutex<()>>,
    next_host: usize,
    retired: VecDeque<Retired>,
}

pub struct Registration {
    pub end: watch::Receiver<Option<Error>>,
    dir: Directory,
    index: usize,
    pub listed: Option<String>,
    pub commands: mpsc::Receiver<Command>,
}

pub struct Route {
    mode: u8,
    assistance: Option<Assistance>,
    dir: Directory,
    pub index: usize,
    channel: mpsc::Sender<Command>,
    creating: bool,
    authorized: bool,
    password_revision: u64,
}

impl Slot {
    fn new(room: Room, guest: bool) -> Self {
        Self {
            room,
            terminated: false,
            guest,
            lease: None,
            live: None,
            paused: false,
            issued: 0,
            failed_passwords: 0,
            password_revision: 0,
        }
    }
}

impl Registry {
    pub fn new(rooms: Vec<Room>) -> Directory {
        let slots = rooms
            .into_iter()
            .map(|room| Slot::new(room, false))
            .collect();
        Rc::new(RefCell::new(Self {
            guest_limit: 0,
            guest_idle_s: crate::config::DEFAULT_IDLE_S,
            guest_enabled: false,
            guest_attempts: Default::default(),
            relay: None,
            slots,
            paused: false,
            monitor: None,
            passwords: None,
            lease_writer: Arc::new(Mutex::new(())),
            next_host: 0,
            retired: VecDeque::new(),
        }))
    }

    pub fn room_count(&self) -> usize {
        self.slots.len()
    }

    fn reserve(&mut self, index: usize) -> Result<()> {
        let code = self.allocate()?;
        let live = self.slots[index]
            .live
            .as_mut()
            .filter(|l| l.code.is_none())
            .ok_or(Error::Busy)?;
        live.creating = true;
        live.code = Some(code);
        Ok(())
    }

    fn available(&self, code: &str) -> bool {
        !reserved(code)
            && !self.slots.iter().any(|slot| {
                slot.lease.as_ref().is_some_and(|lease| lease.code == code)
                    || slot.room.name.as_deref() == Some(code)
                    || slot.room.alias.as_deref() == Some(code)
                    || slot.live.as_ref().and_then(|l| l.code.as_deref()) == Some(code)
            })
            && !self.retired.iter().any(|old| old.code == code)
    }

    fn expire_invites(&mut self, now: Instant) {
        while self.retired.front().is_some_and(|old| old.until <= now) {
            self.retired.pop_front();
        }
    }

    fn allocate(&mut self) -> Result<String> {
        self.expire_invites(Instant::now());
        // Always leave space to quarantine every current listing on shutdown.
        if self.retired.len() + self.slots.len() >= 1024 {
            return Err(Error::Busy);
        }
        for _ in 0..32 {
            let mut bytes = [0u8; 4];
            getrandom::fill(&mut bytes).map_err(|_| Error::Busy)?;
            // Use whole multiples of 26 so every code has the same probability.
            if bytes.iter().any(|&v| v >= 26 * 9) {
                continue;
            }
            let code: String = bytes.iter().map(|v| (b'A' + v % 26) as char).collect();
            if self.available(&code) {
                return Ok(code);
            }
        }
        Err(Error::Busy)
    }

    pub fn register(dir: &Directory, protocol: u32, key: &Key) -> Result<Registration> {
        let mut reg = dir.borrow_mut();
        let mut matched = None;
        for (i, slot) in reg.slots.iter().enumerate() {
            if !slot.guest && bool::from(slot.room.key.ct_eq(key)) {
                matched = Some(i);
            }
        }
        let index = matched.ok_or(Error::Denied)?;
        let slot = &reg.slots[index];
        if slot.terminated {
            return Err(Error::Terminated);
        }
        if slot.live.is_some() {
            return Err(Error::Denied);
        }
        let code = if slot.room.lease.is_some() || slot.room.name.is_some() {
            slot.room.name.clone()
        } else {
            Some(reg.allocate()?)
        };
        Ok(reg.online(dir, index, protocol, code))
    }

    fn online(
        &mut self,
        dir: &Directory,
        index: usize,
        protocol: u32,
        code: Option<String>,
    ) -> Registration {
        let listed = self.slots[index]
            .room
            .alias
            .clone()
            .or_else(|| code.clone());
        let (channel, commands) = mpsc::channel(crate::CONNECTIONS);
        let (stop, end) = watch::channel(None);
        self.slots[index].live = Some(Online {
            end: stop,
            endpoint: None,
            since: Instant::now(),
            heartbeat: Instant::now(),
            rtt_ms: None,
            paths: None,
            players: None,
            protocol,
            channel,
            code,
            creating: false,
        });
        self.registered(index);
        Registration {
            end,
            dir: dir.clone(),
            index,
            listed,
            commands,
        }
    }

    #[cfg(test)]
    pub fn route(dir: &Directory, protocol: u32, name: Option<&str>) -> Result<Route> {
        Self::route_for(dir, protocol, name, 0)
    }

    // A CREATE may only claim a waiting pre-registered host. No user-supplied
    // destination, name, executable or launch arguments are accepted.
    pub fn route_for(
        dir: &Directory,
        protocol: u32,
        name: Option<&str>,
        mode: u8,
    ) -> Result<Route> {
        let mut reg = dir.borrow_mut();
        if reg.paused {
            return Err(Error::Locked);
        }
        if mode != 0 && reg.relay.is_none() {
            return Err(Error::Unavailable);
        }
        let index = if let Some(name) = name {
            reg.slots
                .iter()
                .position(|slot| {
                    slot.live.as_ref().is_some_and(|live| {
                        live.protocol == protocol
                            && !live.creating
                            && (live.code.as_deref() == Some(name)
                                || slot.room.alias.as_deref() == Some(name))
                    })
                })
                .ok_or(Error::NotFound)?
        } else {
            if !reg.slots.iter().any(|s| s.room.lease.is_some()) {
                return Err(Error::Denied);
            }
            let count = reg.slots.len();
            let index = (0..count)
                .map(|i| (i + reg.next_host) % count)
                .find(|&i| {
                    let s = &reg.slots[i];
                    !s.paused
                        && s.room.lease.is_some()
                        && s.live.as_ref().is_some_and(|l| {
                            l.protocol == protocol
                                && l.code.is_none()
                                && (mode == 0 || l.endpoint.is_some())
                        })
                })
                .ok_or(Error::Busy)?;
            reg.next_host = (index + 1) % count;
            // A player at a password prompt must not occupy a pool slot.
            if !reg.protected(index) {
                reg.reserve(index)?;
            }
            index
        };
        if reg.slots[index].paused {
            return Err(Error::Locked);
        }
        let channel = reg.slots[index]
            .live
            .as_ref()
            .ok_or(Error::NotFound)?
            .channel
            .clone();
        // Player hosts have no fixed endpoint to dial. Even an ordinary
        // FIND must obtain a verified peer path or use the relay.
        let mode = if reg.slots[index].guest {
            mode.max(2)
        } else {
            mode
        };
        Ok(Route {
            mode,
            assistance: None,
            dir: dir.clone(),
            index,
            channel,
            creating: name.is_none(),
            password_revision: reg.slots[index].password_revision,
            authorized: !reg.protected(index),
        })
    }
}

impl Registration {
    pub fn set_endpoint(&self, endpoint: Option<Ipv4Addr>) {
        if let Some(live) = &mut self.dir.borrow_mut().slots[self.index].live {
            live.endpoint = endpoint;
        }
    }

    pub fn quit(&self) {
        let mut reg = self.dir.borrow_mut();
        if let Some(lease) = &mut reg.slots[self.index].lease {
            lease.quitting = true;
            return;
        }
        reg.release_assignment(self.index);
    }
}

impl Registry {
    fn release_assignment(&mut self, index: usize) {
        let room = &mut self.slots[index].room;
        if let Some(path) = &room.lease
            && room.name.is_some()
        {
            if let Err(e) = fs::remove_file(path) {
                eprintln!("Could not retire assignment for host {} ({e})", index + 1);
            } else {
                room.name = None;
            }
        }
    }

    // Detach synchronously so no offer can finish against the old host.
    // End notifications bypass queued offers, including a full channel.
    fn close_listing(&mut self, index: usize, reason: Option<Error>) {
        self.disconnected(index, reason);
        let slot = &mut self.slots[index];
        let old = slot.live.take();
        if let Some(why) = reason {
            if let Some(live) = &old {
                live.end.send_replace(Some(why));
            }
            if slot.guest {
                self.retire_guest(index, Some(why));
                return;
            }
            slot.terminated = true;
            slot.paused = true;
            if let Some(relay) = &self.relay {
                relay.cancel_room(index);
            }
            self.release_assignment(index);
        } else if slot.guest {
            self.disconnect_guest(index);
            return;
        }
        if self.slots[index].room.name.is_none()
            && let Some(code) = old.and_then(|l| l.code)
        {
            self.quarantine(code, None);
        }
    }

    fn quarantine(&mut self, code: String, revoked: Option<(zeroize::Zeroizing<[u8; 32]>, Error)>) {
        self.retired.push_back(Retired {
            until: Instant::now() + Duration::from_secs(60),
            code,
            revoked,
        });
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // A forced close already retired this listing. The same index may
        // even belong to a different host by the time its task unwinds.
        if self.end.borrow().is_none() {
            self.dir.borrow_mut().close_listing(self.index, None);
        }
    }
}

impl Route {
    fn check_current(&self, reg: &Registry) -> Result<()> {
        let slot = &reg.slots[self.index];
        if reg.paused || slot.paused || slot.password_revision != self.password_revision {
            return Err(Error::Locked);
        }
        if !slot
            .live
            .as_ref()
            .is_some_and(|live| live.channel.same_channel(&self.channel))
        {
            return Err(Error::NotFound);
        }
        Ok(())
    }

    pub fn allocate(&mut self, ip: IpAddr) -> Result<Option<Allocation>> {
        let mode = self.mode;
        if mode == 0 {
            return Ok(None);
        }
        if !self.authorized {
            return Err(Error::Denied);
        }
        let reg = self.dir.borrow();
        self.check_current(&reg)?;
        let IpAddr::V4(client) = ip else {
            return Err(Error::Unavailable);
        };
        let relay = reg.relay.as_ref().ok_or(Error::Unavailable)?;
        let host = reg.slots[self.index]
            .live
            .as_ref()
            .and_then(|l| l.endpoint)
            .ok_or(Error::Unavailable)?;
        let mut probe = [0; 16];
        getrandom::fill(&mut probe).map_err(|_| Error::Busy)?;
        let (host_token, client_token) = relay
            .allocate(self.index, host, client, mode)
            .ok_or(Error::Busy)?;
        let client = Assistance {
            mode,
            port: relay.port(),
            token: client_token,
            probe,
        };
        self.assistance = Some(Assistance {
            token: host_token,
            ..client
        });
        Ok(Some(Allocation {
            relay: relay.clone(),
            host: Some(host_token),
            client,
        }))
    }

    fn lease_error(&self, error: std::io::Error) -> Error {
        eprintln!(
            "Could not save assignment for host {} ({error})",
            self.index + 1
        );
        Error::Busy
    }

    async fn assign_room(&mut self) -> Result<()> {
        // Serialize writes even if a creator disconnects while its worker is running.
        let writer = self.dir.borrow().lease_writer.clone();
        let guard = writer.lock_owned().await;
        let (path, code) = {
            let reg = self.dir.borrow();
            self.check_current(&reg)?;
            let slot = &reg.slots[self.index];
            let path = slot.room.lease.clone().ok_or(Error::Busy)?;
            let code = slot
                .live
                .as_ref()
                .and_then(|l| l.code.clone())
                .ok_or(Error::Busy)?;
            (path, code)
        };
        let (pending, _guard) = tokio::task::spawn_blocking(move || {
            (
                storage::Stage::write(&path, |file| file.write_all(code.as_bytes())),
                guard,
            )
        })
        .await
        .map_err(|_| Error::Busy)?;
        let pending = pending.map_err(|error| self.lease_error(error))?;
        // The host or policy can change while the file is being written.
        // Once published the assignment survives a lost creator response.
        let parent = {
            let mut reg = self.dir.borrow_mut();
            self.check_current(&reg)?;
            let slot = &mut reg.slots[self.index];
            let live = slot.live.as_mut().ok_or(Error::NotFound)?;
            let code = live.code.as_ref().ok_or(Error::Busy)?;
            let announce = self.channel.try_reserve().map_err(|_| Error::Busy)?;
            let parent = pending.create().map_err(|error| self.lease_error(error))?;
            slot.room.name = Some(code.clone());
            announce.send(Command::Announce(code.clone()));
            live.creating = false;
            self.creating = false;
            reg.assignment_published();
            parent
        };
        storage::sync(parent).await;
        Ok(())
    }

    pub async fn admit(mut self) -> Result<Vec<u8>> {
        if !self.authorized {
            return Err(Error::Denied);
        }
        self.check_current(&self.dir.borrow())?;
        let mut ticket = [0; 32];
        getrandom::fill(&mut ticket).map_err(|_| Error::Busy)?;
        let (reply, response) = oneshot::channel();
        self.channel
            .try_send(Command::Offer(
                Offer {
                    ticket,
                    assistance: self.assistance,
                },
                reply,
            ))
            .map_err(|_| Error::Busy)?;
        response.await.map_err(|_| Error::NotFound)??;
        let creating = self.creating;
        if creating {
            self.assign_room().await?;
        }
        // Recheck authorization and host identity after the last await.
        let reg = self.dir.borrow();
        self.check_current(&reg)?;
        let slot = &reg.slots[self.index];
        if let Some(lease) = &slot.lease {
            if self.assistance.is_none() {
                return Err(Error::Unavailable);
            }
            return Ok(crate::wire::guest_destination(&ticket, &lease.fingerprint));
        }
        let room = &slot.room;
        let code = if creating { room.name.as_deref() } else { None };
        Ok(crate::wire::destination(
            code, room.port, &ticket, &room.host,
        ))
    }
}

impl Drop for Route {
    fn drop(&mut self) {
        // Timeout, failed ISSUED or a disconnected creator before admission.
        if self.creating
            && self.authorized
            && let Some(live) = self.dir.borrow_mut().slots[self.index].live.as_mut()
            && live.channel.same_channel(&self.channel)
        {
            live.creating = false;
            live.code = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(key: u8, name: Option<&str>) -> Room {
        Room {
            name: name.map(str::to_owned),
            alias: None,
            key: [key; 64],
            host: "game.example".into(),
            port: 42000 + u16::from(key),
            lease: None,
        }
    }

    fn pool(key: u8) -> Room {
        let mut r = room(key, None);
        r.lease = Some(
            std::env::temp_dir().join(format!("room-directory-{}-{key}.lease", std::process::id())),
        );
        r
    }

    #[test]
    fn only_owner_can_register_and_reclaim_reserved_name() {
        let mut fixed = room(1, Some("IMN0"));
        fixed.alias = Some("PINE".into());
        let dir = Registry::new(vec![fixed, room(2, None)]);
        let unrelated = Registry::register(&dir, 77, &[2; 64]).unwrap();
        assert!(
            unrelated
                .listed
                .as_ref()
                .unwrap()
                .bytes()
                .all(|c| c.is_ascii_uppercase())
        );
        for digit in 0..10 {
            let name = format!("IMN{digit}");
            assert!(!dir.borrow().available(&name));
            assert!(matches!(
                Registry::route(&dir, 77, Some(&name)),
                Err(Error::NotFound)
            ));
        }
        assert!(!dir.borrow().available("PINE"));
        assert!(matches!(
            Registry::register(&dir, 77, &[3; 64]),
            Err(Error::Denied)
        ));
        let owner = Registry::register(&dir, 77, &[1; 64]).unwrap();
        assert!(matches!(
            Registry::register(&dir, 77, &[1; 64]),
            Err(Error::Denied)
        ));
        assert_eq!(owner.listed.as_deref(), Some("PINE"));
        assert!(Registry::route(&dir, 77, Some("IMN0")).is_ok());
        assert!(Registry::route(&dir, 77, Some("PINE")).is_ok());
        assert!(matches!(
            Registry::route(&dir, 78, Some("IMN0")),
            Err(Error::NotFound)
        ));
        assert!(matches!(
            Registry::route(&dir, 77, None),
            Err(Error::Denied)
        ));
        drop(owner);
        assert!(Registry::route(&dir, 77, Some("IMN0")).is_err());
        let back = Registry::register(&dir, 77, &[1; 64]).unwrap();
        assert_eq!(back.listed.as_deref(), Some("PINE"));
    }

    #[test]
    fn retired_invites_cannot_be_reused_immediately() {
        let dir = Registry::new(vec![room(1, None)]);
        let reg = Registry::register(&dir, 1, &[1; 64]).unwrap();
        let code = reg.listed.clone().unwrap();
        drop(reg);
        assert!(!dir.borrow().available(&code));
        assert!(Registry::route(&dir, 1, Some(&code)).is_err());
        dir.borrow_mut().retired[0].until = Instant::now();
        let _ = dir.borrow_mut().allocate().unwrap();
        assert!(dir.borrow().available(&code));
    }

    #[tokio::test]
    async fn only_an_acknowledged_ticket_reaches_the_right_server() {
        let dir = Registry::new(vec![room(1, Some("IMN7"))]);
        let mut reg = Registry::register(&dir, 7, &[1; 64]).unwrap();
        let mut previous = None;
        for status in [Err(Error::Locked), Err(Error::Full), Ok(()), Ok(())] {
            let route = Registry::route(&dir, 7, Some("IMN7")).unwrap();
            let (reply, ticket) = tokio::join!(route.admit(), async {
                let Some(Command::Offer(ticket, ack)) = reg.commands.recv().await else {
                    panic!()
                };
                ack.send(status).unwrap();
                ticket.ticket
            });
            assert_ne!(previous, Some(ticket));
            previous = Some(ticket);
            assert_eq!(
                reply,
                status.map(|_| crate::wire::destination(None, 42001, &ticket, "game.example"))
            );
        }
    }

    #[tokio::test]
    async fn late_reply_cannot_publish_for_replacement() {
        let dir = Registry::new(vec![room(1, Some("IMN1"))]);
        let mut old = Registry::register(&dir, 2, &[1; 64]).unwrap();
        let route = Registry::route(&dir, 2, Some("IMN1")).unwrap();
        let (reply, _replacement) = tokio::join!(route.admit(), async {
            let Some(Command::Offer(_, ack)) = old.commands.recv().await else {
                panic!()
            };
            drop(old);
            let replacement = Registry::register(&dir, 2, &[1; 64]).unwrap();
            ack.send(Ok(())).unwrap();
            replacement
        });
        assert_eq!(reply, Err(Error::NotFound));
    }

    #[tokio::test]
    async fn failed_create_releases_pending_slot_and_rotates() {
        let dir = Registry::new(vec![pool(1), pool(2)]);
        let mut first = Registry::register(&dir, 7, &[1; 64]).unwrap();
        let _other = Registry::register(&dir, 7, &[2; 64]).unwrap();
        let route = Registry::route(&dir, 7, None).unwrap();
        let (reply, ()) = tokio::join!(route.admit(), async {
            let Some(Command::Offer(_, ack)) = first.commands.recv().await else {
                panic!()
            };
            ack.send(Err(Error::Locked)).unwrap();
        });
        assert_eq!(reply, Err(Error::Locked));
        let next = Registry::route(&dir, 7, None).unwrap();
        assert_eq!(next.index, 1);
        let retry = Registry::route(&dir, 7, None).unwrap();
        assert_eq!(retry.index, 0);
        assert!(matches!(Registry::route(&dir, 7, None), Err(Error::Busy)));
        drop(retry);
        assert!(Registry::route(&dir, 7, None).is_ok());
    }

    #[tokio::test]
    async fn cancellation_while_queued_for_storage_releases_the_waiting_slot() {
        use std::task::{Context, Waker};
        let dir = Registry::new(vec![pool(12)]);
        let mut host = Registry::register(&dir, 7, &[12; 64]).unwrap();
        let writer = dir.borrow().lease_writer.clone();
        let _busy = writer.lock().await;
        let route = Registry::route(&dir, 7, None).unwrap();
        let mut pending = Box::pin(route.admit());
        let mut cx = Context::from_waker(Waker::noop());
        assert!(pending.as_mut().poll(&mut cx).is_pending());
        let Ok(Command::Offer(_, ack)) = host.commands.try_recv() else {
            panic!()
        };
        ack.send(Ok(())).unwrap();
        assert!(pending.as_mut().poll(&mut cx).is_pending());
        assert!(matches!(Registry::route(&dir, 7, None), Err(Error::Busy)));
        drop(pending);
        assert!(host.commands.try_recv().is_err());
        assert!(Registry::route(&dir, 7, None).is_ok());
    }

    #[tokio::test]
    async fn failed_lease_publication_preserves_existing_file_and_allows_retry() {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let folder = std::env::temp_dir().join(format!("pool-{:x}", getrandom::u64().unwrap()));
        fs::DirBuilder::new().mode(0o700).create(&folder).unwrap();
        let path = folder.join("game.lease");
        let mut waiting = pool(11);
        waiting.lease = Some(path.clone());
        let dir = Registry::new(vec![waiting]);
        dir.borrow_mut().enable_monitor().unwrap();
        let mut host = Registry::register(&dir, 7, &[11; 64]).unwrap();
        let before = dir.borrow().snapshot();
        let create = async |host: &mut Registration| {
            let route = Registry::route(&dir, 7, None).unwrap();
            let (reply, ()) = tokio::join!(route.admit(), async {
                let Some(Command::Offer(_, ack)) = host.commands.recv().await else {
                    panic!()
                };
                ack.send(Ok(())).unwrap();
            });
            reply
        };

        fs::write(&path, b"KEEP").unwrap();
        assert_eq!(create(&mut host).await, Err(Error::Busy));
        assert_eq!(fs::read(&path).unwrap(), b"KEEP");
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
        assert!(host.commands.try_recv().is_err());
        assert_eq!(dir.borrow().snapshot()["revision"], before["revision"]);

        fs::remove_file(&path).unwrap();
        let reply = create(&mut host).await.unwrap();
        assert_eq!(fs::read(&path).unwrap(), &reply[1..5]);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // An assignment survives even when the creator loses the response.
        // A dashboard action for the waiting slot must already be stale.
        assert!(!dir.borrow_mut().terminate(
            before["instance"].as_str().unwrap(),
            before["revision"].as_u64().unwrap(),
            1,
        ));
        host.quit();
        fs::remove_dir(folder).unwrap();
    }

    #[tokio::test]
    async fn creation_survives_disconnect_until_explicit_quit() {
        let dir = Registry::new(vec![pool(9)]);
        let mut first = Registry::register(&dir, 7, &[9; 64]).unwrap();
        let route = Registry::route(&dir, 7, None).unwrap();
        let (reply, ()) = tokio::join!(route.admit(), async {
            let Some(Command::Offer(_, ack)) = first.commands.recv().await else {
                panic!()
            };
            ack.send(Ok(())).unwrap();
        });
        let Some(Command::Announce(code)) = first.commands.recv().await else {
            panic!()
        };
        assert_eq!(&reply.unwrap()[..5], &[&[19][..], code.as_bytes()].concat());
        let path = dir.borrow().slots[0].room.lease.clone().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), code);
        drop(first);
        let back = Registry::register(&dir, 7, &[9; 64]).unwrap();
        assert_eq!(back.listed.as_deref(), Some(&*code));
        assert!(matches!(Registry::route(&dir, 7, None), Err(Error::Busy)));
        back.quit();
        drop(back);
        assert!(!path.exists());
        let again = Registry::register(&dir, 7, &[9; 64]).unwrap();
        assert!(again.listed.is_none());
        assert!(!dir.borrow().available(&code));
        assert!(Registry::route(&dir, 7, None).is_ok());
    }

    #[tokio::test]
    async fn pause_while_offering_blocks_ticket_and_releases_waiting_host() {
        let dir = Registry::new(vec![pool(10)]);
        dir.borrow_mut().enable_monitor().unwrap();
        let mut reg = Registry::register(&dir, 7, &[10; 64]).unwrap();
        let status = dir.borrow().snapshot();
        let id = status["instance"].as_str().unwrap();
        let revision = status["revision"].as_u64().unwrap();
        let route = Registry::route(&dir, 7, None).unwrap();
        let (reply, ()) = tokio::join!(route.admit(), async {
            let Some(Command::Offer(_, ack)) = reg.commands.recv().await else {
                panic!()
            };
            assert!(dir.borrow_mut().set_paused(id, revision, Some(1), true));
            ack.send(Ok(())).unwrap();
        });
        assert_eq!(reply, Err(Error::Locked));
        assert!(matches!(Registry::route(&dir, 7, None), Err(Error::Busy)));
        assert!(
            dir.borrow_mut()
                .set_paused(id, revision + 1, Some(1), false)
        );
        assert!(Registry::route(&dir, 7, None).is_ok());
        assert!(reg.commands.try_recv().is_err());
    }

    #[test]
    fn path_reports_distinguish_live_players_from_joins_and_unsupported_paths() {
        use crate::wire::PathSample;
        use serde_json::json;
        let dir = Registry::new(vec![room(1, None), room(2, None)]);
        let sample = |active, joins| Some(PathSample { active, joins });
        let rtt = Duration::from_millis(5);
        let direct = Some([sample(2, 2), None, None]);
        let other = Some([None, sample(3, 4), sample(1, 1)]);
        let legacy = Registry::register(&dir, 7, &[1; 64]).unwrap();
        assert!(!legacy.wants_paths());
        assert_eq!(legacy.heartbeat(rtt, direct), Err(Error::Malformed));
        legacy.heartbeat(rtt, None).unwrap();
        drop(legacy);
        dir.borrow_mut().enable_monitor().unwrap();
        let a = Registry::register(&dir, 7, &[1; 64]).unwrap();
        let b = Registry::register(&dir, 7, &[2; 64]).unwrap();
        assert!(a.wants_paths());
        a.heartbeat(rtt, direct).unwrap();
        b.heartbeat(rtt, None).unwrap();
        let partial = dir.borrow().snapshot();
        assert_eq!(partial["paths"]["reporting"], 1);
        assert!(partial["paths"]["punch"].is_null());
        assert!(partial["rooms"][1]["paths"].is_null());
        b.heartbeat(rtt, other).unwrap();
        b.heartbeat(rtt, other).unwrap();
        // An existing player switches routes. Only live counts should move.
        b.heartbeat(rtt, Some([None, sample(2, 4), sample(2, 1)]))
            .unwrap();
        let before = dir.borrow().snapshot();
        assert_eq!(
            before["paths"],
            json!({"reporting":2, "direct":{"active":2, "joins":2},
            "punch":{"active":2,"joins":4}, "relay":{"active":2,"joins":1}})
        );
        assert_eq!(
            before["rooms"][1]["paths"],
            json!({"direct":null,"punch":2,"relay":2})
        );
        // A rollback in the final counter must reject the entire report.
        for bad in [None, direct, Some([None, sample(3, 5), sample(1, 0)])] {
            assert_eq!(b.heartbeat(rtt, bad), Err(Error::Malformed));
        }
        assert_eq!(dir.borrow().snapshot()["paths"], before["paths"]);
        drop(b);
        assert_eq!(
            dir.borrow().snapshot()["paths"]["relay"],
            json!({"active":null,"joins":1})
        );
        let back = Registry::register(&dir, 7, &[2; 64]).unwrap();
        back.heartbeat(rtt, Some([None, sample(2, 0), sample(2, 0)]))
            .unwrap();
        assert_eq!(dir.borrow().snapshot()["paths"], before["paths"]);
        back.heartbeat(rtt, Some([None, sample(2, 0), sample(3, 1)]))
            .unwrap();
        assert_eq!(
            dir.borrow().snapshot()["paths"]["relay"],
            json!({"active":3,"joins":2})
        );
        assert_eq!(dir.borrow().snapshot()["totals"]["issued"], 0);
    }

    #[test]
    fn monitoring_keeps_bounded_history_and_omits_stale_or_private_data() {
        let mut spec = room(1, Some("IMN4"));
        spec.key = [b'a'; 64];
        let dir = Registry::new(vec![spec]);
        dir.borrow_mut().enable_monitor().unwrap();
        let _reg = Registry::register(&dir, 7, &[b'a'; 64]).unwrap();
        let mut reg = dir.borrow_mut();
        for _ in 0..120 {
            reg.admission(Some(0), false, Ok(()));
        }
        reg.rejected(Some("UNTRUSTED"), Error::NotFound);
        let first = reg.snapshot();
        assert_eq!(first["events"].as_array().unwrap().len(), 100);
        assert_eq!(first["totals"]["issued"], 120);
        assert_eq!(first["series"][299], serde_json::json!([120, 1]));
        assert!(!first.to_string().contains("UNTRUSTED"));
        assert!(!first.to_string().contains(&"a".repeat(64)));
        reg.monitor.as_mut().unwrap().start -= Duration::from_secs(600);
        let later = reg.snapshot();
        assert!(
            later["series"]
                .as_array()
                .unwrap()
                .iter()
                .all(|v| v == &serde_json::json!([0, 0]))
        );
        assert_eq!(later["totals"], first["totals"]);
    }
}
