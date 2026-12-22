//! Operator-visible state is bounded, process-local and independent of the
//! match. Only configured names and directory-issued codes enter the
//! activity feed. Admissions count ticket responses, not players.
use super::{Error, Registration, Registry, Slot};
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

impl Slot {
    fn display_name(&self) -> Option<&str> {
        self.room
            .name
            .as_deref()
            .or_else(|| self.live.as_ref().filter(|l| !l.creating)?.code.as_deref())
            .or_else(|| self.lease.as_ref().map(|lease| lease.code.as_str()))
    }

    fn status(&self, index: usize, protected: bool) -> Value {
        let live = self.live.as_ref();
        let mode = if self.guest {
            "guest"
        } else if self.room.lease.is_some() {
            "pool"
        } else if self.room.name.is_some() {
            "named"
        } else {
            "random"
        };
        json!({
            "id":index+1, "name":self.display_name(), "alias":self.room.alias,
            "mode": mode, "host":if self.guest { "Player" } else { &self.room.host },
            "port":(!self.guest).then_some(self.room.port),
            "online":live.is_some(), "paused":self.paused, "issued": self.issued,
            "reserved":self.guest && live.is_none(),
            "empty_s":self.lease.as_ref().and_then(|l| l.empty_since).map(|since|since.elapsed().as_secs()),
            "paths":live.and_then(|l| l.paths).map(|paths| by_path(|i| json!(paths[i].map(|p| p.active)))),
            "players":live.and_then(|l| l.players.as_ref()).map(|list| list.iter().map(Player::status).collect::<Vec<_>>()),
            "protected":protected, "failed_passwords":self.failed_passwords,
            "creating":live.is_some_and(|l| l.creating),
            "heartbeat_ms":live.map(|l| l.heartbeat.elapsed().as_millis()),
            "rtt_ms":live.and_then(|l| l.rtt_ms),
            "online_s":live.map(|l|l.since.elapsed().as_secs()),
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
    pub fn wants_paths(&self) -> bool {
        let reg = self.dir.borrow();
        reg.monitor.is_some() || reg.slots[self.index].guest
    }

    pub fn wants_players(&self) -> bool {
        self.dir.borrow().monitor.is_some()
    }

    pub fn heartbeat(&self, rtt: Duration, paths: Option<Paths>) -> Result<(), Error> {
        let mut reg = self.dir.borrow_mut();
        let Registry { slots, monitor, .. } = &mut *reg;
        let slot = &mut slots[self.index];
        let live = slot.live.as_mut().ok_or(Error::Expired)?;
        if let Some(report) = paths {
            if monitor.is_none() && !slot.guest {
                return Err(Error::Malformed);
            }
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
            if let Some(lease) = &mut slot.lease {
                if report.iter().flatten().any(|p| p.active != 0) {
                    lease.empty_since = None;
                } else {
                    lease.empty_since.get_or_insert(Instant::now());
                }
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
        let mut reg = self.dir.borrow_mut();
        if reg.monitor.is_none() {
            return Err(Error::Malformed);
        }
        let live = reg.slots[self.index].live.as_mut().ok_or(Error::Expired)?;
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
    fn paths(&self, slots: &[Slot]) -> Value {
        let mut active = [None; PATH_NAMES.len()];
        let mut reporting = 0;
        for paths in slots.iter().filter_map(|s| s.live.as_ref()?.paths) {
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
            .and_then(|i| self.slots[i].display_name())
            .map(str::to_owned);
        if m.events.len() == EVENT_LIMIT {
            m.events.pop_back();
        }
        m.events.push_front(Event {
            time: now(),
            kind,
            message,
            room: index.map(|i| i + 1),
            name,
        });
    }

    pub(super) fn registered(&mut self, index: usize) {
        if let Some(m) = &mut self.monitor {
            m.totals.registrations += 1;
            m.revision += 1;
            self.event(Some(index), "online", "Host registered");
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

    pub fn rejected(&mut self, name: Option<&str>, error: Error) {
        if self.monitor.is_none() {
            return;
        }
        let index = name.and_then(|n| {
            self.slots
                .iter()
                .position(|s| s.display_name() == Some(n) || s.room.alias.as_deref() == Some(n))
        });
        self.admission(index, name.is_none(), Err(error));
    }

    // A persisted pool assignment changes the admin target even if the
    // creator disconnects before receiving its ticket.
    pub(super) fn assignment_published(&mut self) {
        if let Some(m) = &mut self.monitor {
            m.revision += 1;
        }
    }

    pub fn admission_for(&mut self, index: usize, name: Option<&str>, result: Result<(), Error>) {
        // The offer may have completed after disconnect. Don't attribute that
        // ticket or error to a different player who now occupies this slot.
        let slot = &self.slots[index];
        let current =
            !slot.guest || slot.live.is_some() && name.is_some() && slot.display_name() == name;
        self.admission(current.then_some(index), name.is_none(), result);
    }

    pub fn admission(&mut self, index: Option<usize>, create: bool, result: Result<(), Error>) {
        let Some(m) = &mut self.monitor else { return };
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
                if let Some(i) = index {
                    self.slots[i].issued += 1;
                }
                if create {
                    m.totals.created += 1;
                    self.event(index, "issued", "Room created");
                } else {
                    self.event(index, "issued", "Ticket issued");
                }
            }
            Err(e) => {
                b.denied += 1;
                m.totals.denied += 1;
                let reason = match e {
                    Error::BadPassword => {
                        m.totals.failed_passwords += 1;
                        if let Some(i) = index {
                            self.slots[i].failed_passwords += 1;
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
                    Error::HostingDisabled => "Player hosting disabled",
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
        // Vacant guest slots are capacity, not offline hosts. Keep the original
        // one-based slot ID for actions even when this leaves gaps in the list.
        let (mut active, mut reserved) = (0usize, 0usize);
        let rooms: Vec<_> = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                if s.guest {
                    if s.live.is_none() {
                        s.lease.as_ref()?;
                        reserved += 1;
                    } else {
                        active += 1;
                    }
                }
                Some(s.status(i, !s.guest && self.protected(i)))
            })
            .collect();
        json!({"passwords_enabled":self.passwords.is_some(), "instance":m.instance,"revision":m.revision,"paused":self.paused,
               "limits":{"relay_kib_s": self.relay.as_ref().map(|r|r.limit_kib_s()),
                         "guest_idle_s":(self.guest_limit>0).then_some(self.guest_idle_s)},
               "guest_hosting":{"enabled": self.guest_enabled, "limit": self.guest_limit, "active":active, "reserved":reserved},
               "time":now(),"uptime_s":uptime,"rooms":rooms,"totals":m.totals,
               "paths":m.paths(&self.slots),"events":m.events,"sample_s":SAMPLE_SECONDS,
               "series":m.series(uptime/SAMPLE_SECONDS)})
    }

    pub(crate) fn current(&self, instance: &str, revision: u64) -> bool {
        self.monitor
            .as_ref()
            .is_some_and(|m| m.instance == instance && m.revision == revision)
    }

    pub(super) fn password_changed(&mut self, index: usize, protected: bool) {
        self.slots[index].password_revision += 1;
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

    pub fn set_guest_hosting(&mut self, instance: &str, revision: u64, enabled: bool) -> bool {
        let Some(m) = &mut self.monitor else {
            return false;
        };
        if self.guest_limit == 0 || m.instance != instance || m.revision != revision {
            return false;
        }
        self.guest_enabled = enabled;
        m.revision += 1;
        self.event(
            None,
            "control",
            if enabled {
                "Player hosting resumed"
            } else {
                "Player hosting paused"
            },
        );
        true
    }

    pub fn terminate(&mut self, instance: &str, revision: u64, room: usize) -> bool {
        if !self.current(instance, revision) {
            return false;
        }
        let Some(index) = room.checked_sub(1) else {
            return false;
        };
        if !self
            .slots
            .get(index)
            .is_some_and(|slot| slot.live.is_some() || slot.lease.is_some())
        {
            return false;
        }
        self.close_listing(index, Some(Error::Terminated));
        true
    }

    // The caller holds the validated revision through this synchronous update.
    // Check both controls before mutating either. A disabled service requires null.
    pub fn set_limits(&mut self, rate: Option<u32>, idle: Option<u32>) -> bool {
        if rate.is_some() != self.relay.is_some()
            || idle.is_some() != (self.guest_limit > 0)
            || (rate.is_none() && idle.is_none())
            || idle.is_some_and(|seconds| !crate::config::IDLE_RANGE.contains(&seconds))
        {
            return false;
        }
        if let (Some(relay), Some(rate)) = (&self.relay, rate)
            && !relay.set_limit_kib_s(rate)
        {
            return false;
        }
        if let Some(seconds) = idle {
            self.set_guest_timeout(seconds);
        }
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
        let index = if let Some(id) = room {
            let Some(slot) = id.checked_sub(1).and_then(|i| self.slots.get_mut(i)) else {
                return false;
            };
            if slot.guest && slot.live.is_none() {
                return false;
            }
            if !paused {
                slot.terminated = false;
            }
            slot.paused = paused;
            Some(id - 1)
        } else {
            self.paused = paused;
            None
        };
        m.revision += 1;
        self.event(
            index,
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

#[test]
fn player_hosting_requires_configuration_and_a_current_revision() {
    let dir = Registry::new(vec![]);
    let mut reg = dir.borrow_mut();
    reg.enable_monitor().unwrap();
    let before = reg.snapshot();
    let instance = before["instance"].as_str().unwrap();
    assert_eq!(
        before["guest_hosting"],
        json!({"enabled":false, "limit":0, "active":0, "reserved":0})
    );
    assert!(!reg.set_guest_hosting(instance, 0, true));
    reg.enable_guests(2);
    assert!(!reg.set_guest_hosting("old instance", 0, false));
    assert!(reg.set_guest_hosting(instance, 0, false));
    assert!(!reg.set_guest_hosting(instance, 0, true));
    assert!(!reg.set_paused(instance, 1, Some(1), true));
    let paused = reg.snapshot();
    assert_eq!(paused["paused"], false);
    assert_eq!(paused["guest_hosting"]["enabled"], false);
    assert_eq!(paused["events"][0]["message"], "Player hosting paused");
    assert_eq!(paused["rooms"], json!([]));
    assert!(reg.set_guest_hosting(instance, 1, true));
    assert_eq!(reg.snapshot()["guest_hosting"]["enabled"], true);
}

#[test]
fn temporary_rooms_have_private_endpoints_and_stable_admin_targets() {
    let dir = Registry::new(vec![]);
    dir.borrow_mut().enable_guests(2);
    dir.borrow_mut().enable_monitor().unwrap();
    let snapshot = || dir.borrow().snapshot();
    let first = snapshot();
    let instance = first["instance"].as_str().unwrap();
    let guest = |id| {
        let ip = std::net::Ipv4Addr::new(192, 0, 2, id).into();
        Registry::register_guest(&dir, 7, ip, [id; 32], [id + 2; 32]).unwrap()
    };
    let a = guest(1);
    let b = guest(2);
    let live = snapshot();
    assert_eq!(live["guest_hosting"]["active"], 2);
    assert!(!live.to_string().contains("192.0.2."));
    let revision = live["revision"].as_u64().unwrap();
    assert!(!dir.borrow_mut().set_guest_hosting(instance, 0, false));
    drop(a);
    let offline = snapshot();
    assert_eq!(offline["guest_hosting"]["active"], 1);
    assert_eq!(offline["guest_hosting"]["reserved"], 1);
    assert_eq!(offline["rooms"].as_array().unwrap().len(), 2);
    assert_eq!(offline["rooms"][0]["reserved"], true);
    assert!(!offline.to_string().contains("192.0.2."));
    let row = &offline["rooms"][1];
    assert_eq!(row["id"], b.index + 1);
    assert_eq!(row["mode"], "guest");
    assert_eq!(row["host"], "Player");
    assert!(row["port"].is_null());
    assert_eq!(row["protected"], false);
    assert_eq!(row["name"], b.listed.as_deref().unwrap());
    let mut reg = dir.borrow_mut();
    assert!(!reg.set_paused(instance, revision, Some(b.index + 1), true));
    let current = offline["revision"].as_u64().unwrap();
    assert!(reg.set_paused(instance, current, Some(b.index + 1), true));
    // A late response for a former occupant must not identify the new host.
    reg.admission_for(b.index, Some("PREVIOUS"), Err(Error::Expired));
    let state = reg.snapshot();
    assert_eq!(state["rooms"][1]["paused"], true);
    assert_eq!(state["totals"]["denied"], 1);
    assert!(state["events"][0]["name"].is_null());
    assert!(state["events"][0]["room"].is_null());
    drop(reg);
    drop(b);
    let back = guest(2);
    assert_eq!(row["name"], back.listed.as_deref().unwrap());
    assert_eq!(snapshot()["rooms"][1]["paused"], true);
    back.quit();
    drop(back);
    let _next = guest(3);
    assert_eq!(snapshot()["rooms"][1]["paused"], false);
}

#[test]
fn players_belong_to_one_host_and_one_heartbeat() {
    use crate::{
        config::Room,
        wire::{FromHost, PathSample, from_host},
    };
    let room = |key| Room {
        name: None,
        alias: None,
        key: [key; 64],
        host: "game.example".into(),
        port: 42000 + u16::from(key),
        lease: None,
    };
    let dir = Registry::new(vec![room(1), room(2)]);
    dir.borrow_mut().enable_monitor().unwrap();
    let a = Registry::register(&dir, 7, &[1; 64]).unwrap();
    let b = Registry::register(&dir, 7, &[2; 64]).unwrap();
    let sample = |active| Some(PathSample { active, joins: 1 });
    let report = Some([sample(1), None, sample(1)]);
    let FromHost::Players(players) =
        from_host(&[24, 0, 0, 0, 5, 0, 0, 23, 0, 0, 0, 9, 2, 255, 255]).unwrap()
    else {
        panic!()
    };
    let snapshot = || dir.borrow().snapshot()["rooms"].clone();
    assert_eq!(a.players(vec![]), Err(Error::Malformed));
    a.heartbeat(Duration::ZERO, report).unwrap();
    assert_eq!(a.players(vec![players[0]]), Err(Error::Malformed));
    let mut mismatched = players.clone();
    mismatched[1].path = 1;
    assert_eq!(a.players(mismatched), Err(Error::Malformed));
    assert!(snapshot()[0]["players"].is_null());
    a.players(players.clone()).unwrap();
    assert_eq!(a.players(players.clone()), Err(Error::Malformed));
    b.heartbeat(Duration::ZERO, report).unwrap();
    b.players(players).unwrap();
    let expected = json!([
        {"peer":5, "path":"direct", "ping_ms":2.3},
        {"peer":9, "path":"relay", "ping_ms":null}
    ]);
    assert_eq!(snapshot()[0]["players"], expected);
    a.heartbeat(Duration::ZERO, report).unwrap();
    assert!(snapshot()[0]["players"].is_null());
    assert_eq!(snapshot()[1]["players"], expected);
    a.heartbeat(Duration::ZERO, Some([sample(0), None, sample(0)]))
        .unwrap();
    a.players(vec![]).unwrap();
    assert_eq!(snapshot()[0]["players"], json!([]));
    drop(b);
    assert!(snapshot()[1]["players"].is_null());
}
