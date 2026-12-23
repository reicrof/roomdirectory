//! Each live match owns one directory entry, independent of where the
//! simulation runs. Only its registration credential can reclaim a lost
//! session. Public codes are reusable, internal room IDs never are.
mod codes;
pub(crate) use codes::is_imn;
mod monitor;
pub mod passwords;
mod storage;
use crate::{
    limit::Attempts,
    relay::Relay,
    wire::{self, Assistance, Error, Result, Ticket},
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    net::{IpAddr, Ipv4Addr},
    rc::Rc,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::sync::{mpsc, oneshot, watch};
use zeroize::Zeroizing;

pub type Directory = Rc<RefCell<Registry>>;
const RECONNECT: Duration = Duration::from_secs(30);
const MAX_AGE: Duration = Duration::from_secs(86400);

pub struct Offer {
    pub ticket: Ticket,
    pub assistance: Assistance,
    pub reply: oneshot::Sender<Result<()>>,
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

// Keep a short cooldown on forced closure, even if the host missed the
// notification and automatically retries with the same credential.
struct Retired {
    until: Instant,
    code: String,
    revoked: Option<(Zeroizing<[u8; 32]>, Error)>,
}

struct Online {
    end: watch::Sender<Option<Error>>,
    since: Instant,
    heartbeat: Instant,
    rtt_ms: Option<f64>,
    paths: Option<wire::Paths>,
    players: Option<Vec<wire::Player>>,
    channel: mpsc::Sender<Offer>,
}

enum Connection {
    Online(Online),
    Reconnecting { until: Instant },
}

struct Room {
    code: String,
    protocol: u32,
    ip: Ipv4Addr,
    fingerprint: [u8; 32],
    resume: Zeroizing<[u8; 32]>,
    deadline: Instant,
    empty_since: Option<Instant>,
    connection: Connection,
    paused: bool,
    issued: u64,
    password: Option<String>,
    password_revision: u64,
    failed_passwords: u64,
}

impl Room {
    fn online(&self) -> Option<&Online> {
        match &self.connection {
            Connection::Online(live) => Some(live),
            Connection::Reconnecting { .. } => None,
        }
    }
}

pub struct Registry {
    rooms: BTreeMap<usize, Room>,
    last_id: usize,
    room_limit: usize,
    idle_s: u32,
    hosting: bool,
    paused: bool,
    random_codes: bool,
    code_mode_file: Option<std::path::PathBuf>,
    attempts: Attempts<4>,
    relay: Relay,
    monitor: Option<monitor::Monitor>,
    passwords: passwords::Checks,
    retired: VecDeque<Retired>,
}

pub struct Registration {
    dir: Directory,
    id: usize,
    pub end: watch::Receiver<Option<Error>>,
    pub code: String,
    pub offers: mpsc::Receiver<Offer>,
    quitting: bool,
}

pub struct Route {
    dir: Directory,
    pub id: usize,
    mode: u8,
    channel: mpsc::Sender<Offer>,
    authorized: bool,
    password_revision: u64,
}

impl Registry {
    pub fn new(room_limit: usize, idle_s: u32, relay: Relay) -> Directory {
        Rc::new(RefCell::new(Self {
            rooms: BTreeMap::new(),
            last_id: 0,
            room_limit,
            idle_s,
            hosting: true,
            paused: false,
            random_codes: true,
            code_mode_file: None,
            attempts: Attempts::default(),
            relay,
            monitor: None,
            passwords: passwords::Checks::default(),
            retired: VecDeque::new(),
        }))
    }

    pub fn register(
        dir: &Directory,
        protocol: u32,
        ip: Ipv4Addr,
        fingerprint: [u8; 32],
        resume: [u8; 32],
    ) -> Result<Registration> {
        let resume = Zeroizing::new(resume);
        let mut reg = dir.borrow_mut();
        let now = Instant::now();
        reg.expire_rooms(now);
        for old in &reg.retired {
            if let Some((key, reason)) = &old.revoked
                && bool::from(key.ct_eq(&*resume))
            {
                return Err(*reason);
            }
        }
        let mut reclaim = None;
        let mut from_ip = 0;
        for (&id, room) in &reg.rooms {
            if bool::from(room.resume.ct_eq(&*resume)) {
                if room.online().is_some()
                    || room.fingerprint != fingerprint
                    || room.protocol != protocol
                {
                    return Err(Error::Denied);
                }
                reclaim = Some(id);
            } else if room.ip == ip {
                from_ip += 1;
            }
        }
        if reclaim.is_none() {
            if !reg.hosting {
                return Err(Error::HostingDisabled);
            }
            if reg.paused {
                return Err(Error::Locked);
            }
        }
        if from_ip >= 2 {
            return Err(Error::Busy);
        }
        // Existing hosts can reclaim their place even at capacity or when
        // new hosting is disabled. No code or ID is assigned on failure.
        let (id, code) = if let Some(id) = reclaim {
            (id, reg.rooms[&id].code.clone())
        } else {
            if !reg.attempts.allow(ip.into(), now) || reg.rooms.len() >= reg.room_limit {
                return Err(Error::Busy);
            }
            (
                reg.last_id.checked_add(1).ok_or(Error::Busy)?,
                reg.allocate()?,
            )
        };

        let (channel, offers) = mpsc::channel(crate::CONNECTIONS);
        let (stop, end) = watch::channel(None);
        let connection = Connection::Online(Online {
            end: stop,
            since: now,
            heartbeat: now,
            rtt_ms: None,
            paths: None,
            players: None,
            channel,
        });
        if let Some(room) = reg.rooms.get_mut(&id) {
            room.ip = ip;
            room.connection = connection;
            room.empty_since.get_or_insert(now);
        } else {
            reg.last_id = id;
            reg.rooms.insert(
                id,
                Room {
                    code: code.clone(),
                    protocol,
                    ip,
                    fingerprint,
                    resume,
                    deadline: now + MAX_AGE,
                    empty_since: Some(now),
                    connection,
                    paused: false,
                    issued: 0,
                    password: None,
                    password_revision: 0,
                    failed_passwords: 0,
                },
            );
        }
        reg.registered(id, reclaim.is_some());
        Ok(Registration {
            dir: dir.clone(),
            id,
            code,
            end,
            offers,
            quitting: false,
        })
    }

    pub fn route(dir: &Directory, protocol: u32, code: &str, mode: u8) -> Result<Route> {
        let reg = dir.borrow();
        if reg.paused {
            return Err(Error::Locked);
        }
        let (&id, room) = reg
            .rooms
            .iter()
            .find(|(_, room)| room.protocol == protocol && room.code == code)
            .ok_or(Error::NotFound)?;
        let live = room.online().ok_or(Error::NotFound)?;
        if room.paused {
            return Err(Error::Locked);
        }
        // Hosts never advertise a destination. Even a plain FIND must
        // rendezvous on the game socket, falling back to the relay.
        Ok(Route {
            dir: dir.clone(),
            id,
            mode,
            channel: live.channel.clone(),
            password_revision: room.password_revision,
            authorized: room.password.is_none(),
        })
    }

    pub fn expire_rooms(&mut self, now: Instant) {
        self.expire_invites(now);
        let idle = Duration::from_secs(u64::from(self.idle_s));
        while let Some((id, reason)) = self.rooms.iter().find_map(|(&id, room)| {
            let reason = match &room.connection {
                _ if now >= room.deadline => Error::HostExpired,
                Connection::Reconnecting { until } if now >= *until => Error::HostExpired,
                Connection::Online(_)
                    if room
                        .empty_since
                        .is_some_and(|start| now.saturating_duration_since(start) >= idle) =>
                {
                    Error::Idle
                }
                _ => return None,
            };
            Some((id, reason))
        }) {
            self.retire(id, Some(reason));
        }
    }

    fn retire(&mut self, id: usize, reason: Option<Error>) {
        self.disconnected(id, reason);
        let room = self
            .rooms
            .remove(&id)
            .expect("only registered rooms can retire");
        self.relay.cancel_room(id);
        // A lost session may register anew after the grace period. Only
        // active forced terminations and admin revocations need a cooldown.
        let revoke = match (reason, room.connection) {
            (Some(why), Connection::Online(live)) => {
                live.end.send_replace(Some(why));
                Some((room.resume, why))
            }
            (Some(Error::Terminated), _) => Some((room.resume, Error::Terminated)),
            _ => None,
        };
        self.quarantine(room.code, revoke);
    }
}

impl Registration {
    pub fn quit(&mut self) {
        self.quitting = true;
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // A forced close may have already detached this registration.
        if self.end.borrow().is_some() {
            return;
        }
        let mut reg = self.dir.borrow_mut();
        if self.quitting {
            reg.retire(self.id, None);
        } else if let Some(room) = reg.rooms.get_mut(&self.id) {
            room.connection = Connection::Reconnecting {
                until: Instant::now() + RECONNECT,
            };
            reg.disconnected(self.id, None);
        }
    }
}

impl Route {
    // Check the live channel as well as the room ID. An old offer must
    // never finish on a new connection, even to the same match.
    fn check_current<'a>(&self, reg: &'a Registry) -> Result<&'a Room> {
        let room = reg.rooms.get(&self.id).ok_or(Error::NotFound)?;
        if reg.paused || room.paused || room.password_revision != self.password_revision {
            return Err(Error::Locked);
        }
        if !room
            .online()
            .is_some_and(|live| live.channel.same_channel(&self.channel))
        {
            return Err(Error::NotFound);
        }
        Ok(room)
    }

    pub async fn admit(&self, ip: IpAddr) -> Result<(Vec<u8>, Allocation)> {
        if !self.authorized {
            return Err(Error::Denied);
        }
        let IpAddr::V4(client) = ip else {
            return Err(Error::Unavailable);
        };
        let mut ticket = [0; 32];
        let mut probe = [0; 16];
        getrandom::fill(&mut ticket).map_err(|_| Error::Busy)?;
        getrandom::fill(&mut probe).map_err(|_| Error::Busy)?;
        let (allocation, assistance) = {
            let reg = self.dir.borrow();
            let room = self.check_current(&reg)?;
            let relay = &reg.relay;
            let (host, peer) = relay
                .allocate(self.id, room.ip, client, self.mode)
                .ok_or(Error::Busy)?;
            let client = Assistance {
                mode: self.mode,
                port: relay.port(),
                token: peer,
                probe,
            };
            (
                Allocation {
                    relay: relay.clone(),
                    host: Some(host),
                    client,
                },
                Assistance {
                    token: host,
                    ..client
                },
            )
        };
        let (reply, response) = oneshot::channel();
        self.channel
            .try_send(Offer {
                ticket,
                assistance,
                reply,
            })
            .map_err(|_| Error::Busy)?;
        response.await.map_err(|_| Error::NotFound)??;
        let reg = self.dir.borrow();
        let room = self.check_current(&reg)?;
        Ok((
            wire::destination(&ticket, &room.fingerprint, allocation.client),
            allocation,
        ))
    }
}

#[cfg(test)]
pub fn test_directory(limit: usize) -> Directory {
    Registry::new(limit, crate::config::DEFAULT_IDLE_S, Relay::new(42001))
}

#[cfg(test)]
mod tests;
