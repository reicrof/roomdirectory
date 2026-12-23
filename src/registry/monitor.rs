//! Operator-visible state is bounded, process-local and independent of the
//! match. Only directory-issued codes enter the
//! activity feed. Admissions count ticket responses, not players.
use super::{Connection, Error, Registration, Registry, Room};
use crate::wire::{PATH_NAMES, Paths, Player};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const EVENT_LIMIT: usize = 100;
const BUCKETS: usize = 300;
const SAMPLE_SECONDS: u64 = 2;

#[derive(Default, Serialize)]
struct Totals {
    requests: u64,
    issued: u64,
    created: u64,
    denied: u64,
    registrations: u64,
    refused_hosts: u64,
    throttled: u64,
    failed_passwords: u64,
}

#[derive(Default, Clone, Copy)]
struct Bucket {
    sample: u64,
    issued: u64,
    denied: u64,
}

#[derive(Serialize)]
struct Event {
    time: u64,
    kind: &'static str,
    message: &'static str,
    room: Option<usize>,
    name: Option<String>,
}

pub(super) struct Monitor {
    pub(super) start: Instant,
    instance: String,
    revision: u64,
    totals: Totals,
    joins: [Option<u64>; PATH_NAMES.len()],
    history: Box<[Bucket]>,
    events: VecDeque<Event>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl Player {
    fn status(&self) -> Value {
        json!({
            "peer": self.peer,
            "path": PATH_NAMES[self.path],
            "ping_ms": self.ping_tenths.map(|ping| f64::from(ping) / 10.),
        })
    }
}

impl Room {
    fn status(&self, id: usize) -> Value {
        let live = self.online();
        json!({
            "id":id,"name":self.code,"online":live.is_some(),"reserved":live.is_none(),
            "paused":self.paused,"issued":self.issued,
            "paths":live.and_then(|l| l.paths).map(|paths| by_path(|i| json!(paths[i].map(|p| p.active)))),
            "players":live.and_then(|l|l.players.as_ref()).map(|list|list.iter().map(Player::status).collect::<Vec<_>>()),
            "protected":self.password.is_some(), "failed_passwords":self.failed_passwords,
            "heartbeat_ms":live.map(|l|l.heartbeat.elapsed().as_millis()),
            "rtt_ms":live.and_then(|l|l.rtt_ms),"online_s":live.map(|l|l.since.elapsed().as_secs())
        })
    }
}

fn by_path(mut value: impl FnMut(usize) -> Value) -> Value {
    Value::Object(
        PATH_NAMES
            .iter()
            .enumerate()
            .map(|(i, name)| (name.to_string(), value(i)))
            .collect(),
    )
}

impl Registration {
    pub fn wants_players(&self) -> bool {
        self.dir.borrow().monitor.is_some()
    }

    pub fn heartbeat(&self, rtt: Duration, paths: Option<Paths>) -> Result<(), Error> {
        if self.end.borrow().is_some() {
            return Err(Error::Expired);
        }
        let mut reg = self.dir.borrow_mut();
        let Registry { rooms, monitor, .. } = &mut *reg;
        let room = rooms.get_mut(&self.id).ok_or(Error::Expired)?;
        let Connection::Online(live) = &mut room.connection else {
            return Err(Error::Expired);
        };
        if let Some(report) = paths {
            // Hosts count new admissions from zero on each registration. Repeated
            // samples and clients already playing when a host relists add no joins.
            let mut totals = monitor
                .as_ref()
                .map_or([None; PATH_NAMES.len()], |m| m.joins);
            for (i, path) in report.iter().enumerate() {
                let prior = live.paths.and_then(|prev| prev[i]);
                if live.paths.is_some() && prior.is_some() != path.is_some() {
                    return Err(Error::Malformed);
                }
                if let Some(sample) = path {
                    let delta = sample
                        .joins
                        .checked_sub(prior.map_or(0, |p| p.joins))
                        .ok_or(Error::Malformed)?;
                    *totals[i].get_or_insert(0) += u64::from(delta);
                }
            }
            if let Some(m) = monitor {
                m.joins = totals;
            }
            // A host's local player never occupies a network seat.
            if report.iter().flatten().any(|p| p.active != 0) {
                room.empty_since = None;
            } else {
                room.empty_since.get_or_insert(Instant::now());
            }
        } else if live.paths.is_some() {
            return Err(Error::Malformed);
        }
        live.paths = paths;
        // The optional player frame belongs only to the preceding heartbeat.
        live.players = None;
        live.heartbeat = Instant::now();
        live.rtt_ms = Some((rtt.as_secs_f64() * 10000.).round() / 10.);
        Ok(())
    }

    pub fn players(&self, players: Vec<Player>) -> Result<(), Error> {
        if self.end.borrow().is_some() {
            return Err(Error::Expired);
        }
        let mut reg = self.dir.borrow_mut();
        if reg.monitor.is_none() {
            return Err(Error::Malformed);
        }
        let room = reg.rooms.get_mut(&self.id).ok_or(Error::Expired)?;
        let Connection::Online(live) = &mut room.connection else {
            return Err(Error::Expired);
        };
        let paths = live.paths.ok_or(Error::Malformed)?;
        let mut counts = [0usize; PATH_NAMES.len()];
        for player in &players {
            *counts.get_mut(player.path).ok_or(Error::Malformed)? += 1;
        }
        if live.players.is_some()
            || counts != paths.map(|path| path.map_or(0, |p| usize::from(p.active)))
        {
            return Err(Error::Malformed);
        }
        live.players = Some(players);
        Ok(())
    }
}

impl Monitor {
    fn paths(&self, rooms: &std::collections::BTreeMap<usize, Room>) -> Value {
        let mut active = [None; PATH_NAMES.len()];
        let mut reporting = 0;
        for paths in rooms.values().filter_map(|r| r.online()?.paths) {
            reporting += 1;
            for (i, path) in paths.iter().enumerate() {
                if let Some(sample) = path {
                    *active[i].get_or_insert(0u32) += u32::from(sample.active);
                }
            }
        }
        let mut summary = by_path(|i| {
            self.joins[i].map_or(
                Value::Null,
                |joins| json!({"active":active[i], "joins":joins}),
            )
        });
        summary["reporting"] = json!(reporting);
        summary
    }

    fn series(&self, current: u64) -> Vec<[u64; 2]> {
        (0..BUCKETS as u64)
            .rev()
            .map(|offset| {
                if let Some(t) = current.checked_sub(offset) {
                    let b = &self.history[t as usize % BUCKETS];
                    if b.sample == t {
                        return [b.issued, b.denied];
                    }
                }
                [0, 0]
            })
            .collect()
    }
}

impl Registry {
    pub fn enable_monitor(&mut self) -> anyhow::Result<()> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes)
            .map_err(|_| anyhow::anyhow!("cannot initialize admin instance"))?;
        self.monitor = Some(Monitor {
            start: Instant::now(),
            instance: format!("{:032x}", u128::from_be_bytes(bytes)),
            revision: 0,
            totals: Totals::default(),
            joins: [None; PATH_NAMES.len()],
            history: vec![Bucket::default(); BUCKETS].into_boxed_slice(),
            events: VecDeque::with_capacity(EVENT_LIMIT),
        });
        self.event(None, "service", "Directory started");
        Ok(())
    }

    fn event(&mut self, index: Option<usize>, kind: &'static str, message: &'static str) {
        let Some(m) = &mut self.monitor else { return };
        let name = index
            .and_then(|id| self.rooms.get(&id))
            .map(|r| r.code.clone());
        if m.events.len() == EVENT_LIMIT {
            m.events.pop_back();
        }
        m.events.push_front(Event {
            time: now(),
            kind,
            message,
            room: index,
            name,
        });
    }

    pub(super) fn registered(&mut self, id: usize, resumed: bool) {
        if let Some(m) = &mut self.monitor {
            m.totals.registrations += 1;
            m.revision += 1;
            if !resumed {
                m.totals.created += 1;
            }
            self.event(
                Some(id),
                "online",
                if resumed {
                    "Host reconnected"
                } else {
                    "Host registered"
                },
            );
        }
    }

    pub(super) fn disconnected(&mut self, index: usize, reason: Option<Error>) {
        if let Some(m) = &mut self.monitor {
            m.revision += 1;
            let message = match reason {
                Some(Error::Terminated) => "Room ended by administrator",
                Some(Error::Idle) => "Room expired after inactivity",
                Some(Error::HostExpired) => "Room reservation expired",
                _ => "Host disconnected",
            };
            self.event(Some(index), "offline", message);
        }
    }

    pub fn refused_host(&mut self) {
        if let Some(m) = &mut self.monitor {
            m.totals.refused_hosts += 1;
            self.event(None, "denied", "Registration refused");
        }
    }

    pub fn throttled(&mut self) {
        if let Some(m) = &mut self.monitor {
            m.totals.throttled += 1;
        }
    }

    pub fn rejected(&mut self, code: &str, error: Error) {
        let id = self
            .rooms
            .iter()
            .find_map(|(&id, r)| (r.code == code).then_some(id));
        self.admission(id, Err(error));
    }

    pub fn admission(&mut self, id: Option<usize>, result: Result<(), Error>) {
        let Some(m) = &mut self.monitor else { return };
        // A cancelled offer can finish after a room has gone away. Never
        // attribute its result to another room that acquired the same code.
        let index = id.filter(|id| self.rooms.contains_key(id));
        let sample = m.start.elapsed().as_secs() / SAMPLE_SECONDS;
        let b = &mut m.history[sample as usize % BUCKETS];
        if b.sample != sample {
            *b = Bucket {
                sample,
                ..Default::default()
            };
        }
        m.totals.requests += 1;
        match result {
            Ok(()) => {
                b.issued += 1;
                m.totals.issued += 1;
                if let Some(room) = index.and_then(|i| self.rooms.get_mut(&i)) {
                    room.issued += 1;
                }
                self.event(index, "issued", "Ticket issued");
            }
            Err(e) => {
                b.denied += 1;
                m.totals.denied += 1;
                let reason = match e {
                    Error::BadPassword => {
                        m.totals.failed_passwords += 1;
                        if let Some(room) = index.and_then(|i| self.rooms.get_mut(&i)) {
                            room.failed_passwords += 1;
                        }
                        "Incorrect room password"
                    }
                    Error::PromptExpired => "Password prompt expired",
                    Error::NotFound => "Room unavailable",
                    Error::Unavailable => "Route unavailable",
                    Error::Busy => "Service busy",
                    Error::Full => "Room full",
                    Error::Locked => "Admissions locked",
                    Error::HostExpired => "Temporary room expired",
                    Error::Terminated => "Room ended by administrator",
                    Error::Idle => "Room expired after inactivity",
                    Error::HostingDisabled => "Hosting disabled",
                    Error::Denied => "Request denied",
                    Error::Expired => "Request expired",
                    Error::Malformed => "Invalid request",
                };
                self.event(index, "denied", reason);
            }
        }
    }

    pub fn snapshot(&self) -> Value {
        let m = self
            .monitor
            .as_ref()
            .expect("admin listener requires monitor");
        let uptime = m.start.elapsed().as_secs();
        let active = self.rooms.values().filter(|r| r.online().is_some()).count();
        let rooms: Vec<_> = self.rooms.iter().map(|(&id, r)| r.status(id)).collect();
        json!({
            "passwords_enabled":true,"instance":m.instance,"revision":m.revision,"paused":self.paused,
            "random_codes":self.random_codes,"next_code":self.next_code(),
            "limits":{"room_limit":self.room_limit, "relay_kib_s":self.relay.limit_kib_s(),"idle_s":self.idle_s},
            "hosting":{"enabled":self.hosting, "limit":self.room_limit, "active":active,"reserved":rooms.len()-active},
            "time":now(),"uptime_s":uptime,"rooms":rooms,"totals":m.totals,
            "paths":m.paths(&self.rooms),"events":m.events,"sample_s":SAMPLE_SECONDS,
            "series":m.series(uptime/SAMPLE_SECONDS)
        })
    }

    pub(crate) fn current(&self, instance: &str, revision: u64) -> bool {
        self.monitor
            .as_ref()
            .is_some_and(|m| m.instance == instance && m.revision == revision)
    }

    pub(super) fn password_changed(&mut self, index: usize, protected: bool) {
        if let Some(m) = &mut self.monitor {
            m.revision += 1;
            self.event(
                Some(index),
                "control",
                if protected {
                    "Room password updated"
                } else {
                    "Room password removed"
                },
            );
        }
    }

    pub(super) fn codes_changed(&mut self, random: bool) {
        self.random_codes = random;
        if let Some(m) = &mut self.monitor {
            m.revision += 1;
            self.event(
                None,
                "control",
                if random {
                    "New rooms use random codes"
                } else {
                    "New rooms use the lowest free IMN code"
                },
            );
        }
    }

    pub fn set_hosting(&mut self, instance: &str, revision: u64, enabled: bool) -> bool {
        let Some(m) = &mut self.monitor else {
            return false;
        };
        if m.instance != instance || m.revision != revision {
            return false;
        }
        self.hosting = enabled;
        m.revision += 1;
        self.event(
            None,
            "control",
            if enabled {
                "Hosting resumed"
            } else {
                "Hosting paused"
            },
        );
        true
    }

    pub fn terminate(&mut self, instance: &str, revision: u64, room: usize) -> bool {
        if !self.current(instance, revision) {
            return false;
        }
        if !self.rooms.contains_key(&room) {
            return false;
        }
        self.retire(room, Some(Error::Terminated));
        true
    }

    // All limits change together. Never evict live or reconnecting hosts
    // to satisfy a lower cap. A shorter idle timeout does apply immediately.
    pub fn set_limits(&mut self, limit: usize, rate: u32, idle: u32) -> bool {
        if !(1..=crate::config::MAX_ROOMS).contains(&limit)
            || limit < self.rooms.len()
            || !crate::config::IDLE_RANGE.contains(&idle)
            || !self.relay.set_limit_kib_s(rate)
        {
            return false;
        }
        self.room_limit = limit;
        self.idle_s = idle;
        self.expire_rooms(Instant::now());
        if let Some(m) = &mut self.monitor {
            m.revision += 1;
            self.event(None, "control", "Directory limits updated");
        }
        true
    }

    pub fn set_paused(
        &mut self,
        instance: &str,
        revision: u64,
        room: Option<usize>,
        paused: bool,
    ) -> bool {
        let Some(m) = &mut self.monitor else {
            return false;
        };
        if m.instance != instance || m.revision != revision {
            return false;
        }
        if let Some(id) = room {
            let Some(r) = self.rooms.get_mut(&id) else {
                return false;
            };
            r.paused = paused;
        } else {
            self.paused = paused;
        }
        m.revision += 1;
        self.event(
            room,
            "control",
            if paused {
                "Admissions paused"
            } else {
                "Admissions resumed"
            },
        );
        true
    }
}
