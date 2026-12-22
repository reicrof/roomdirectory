//! Operator-visible state is bounded, process-local and independent of the
//! protocol. Only configured names, never user-supplied strings or credentials,
//! enter the activity feed. Admissions count ticket responses, not players.
use super::{Error, Registry, Slot};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    time::{Instant, SystemTime, UNIX_EPOCH},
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
    history: Box<[Bucket]>,
    events: VecDeque<Event>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl Slot {
    fn display_name(&self) -> Option<&str> {
        self.room
            .name
            .as_deref()
            .or_else(|| self.live.as_ref().filter(|l| !l.creating)?.code.as_deref())
    }

    fn status(&self, index: usize) -> Value {
        let live = self.live.as_ref();
        let mode = if self.room.lease.is_some() {
            "pool"
        } else if self.room.name.is_some() {
            "named"
        } else {
            "random"
        };
        json!({
            "id":index+1, "name":self.display_name(), "alias":self.room.alias,
            "mode": mode, "host":self.room.host, "port":self.room.port,
            "online":live.is_some(), "paused":self.paused, "issued": self.issued,
            "creating":live.is_some_and(|l| l.creating),
            "heartbeat_ms":live.map(|l| l.heartbeat.elapsed().as_millis()),
            "rtt_ms":live.and_then(|l| l.rtt_ms),
            "online_s":live.map(|l|l.since.elapsed().as_secs()),
        })
    }
}

impl Monitor {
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

    pub(super) fn disconnected(&mut self, index: usize) {
        if let Some(m) = &mut self.monitor {
            m.revision += 1;
            self.event(Some(index), "offline", "Host disconnected");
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
                    m.revision += 1;
                    self.event(index, "issued", "Room created");
                } else {
                    self.event(index, "issued", "Ticket issued");
                }
            }
            Err(e) => {
                b.denied += 1;
                m.totals.denied += 1;
                let reason = match e {
                    Error::NotFound => "Room unavailable",
                    Error::Busy => "Service busy",
                    Error::Full => "Room full",
                    Error::Locked => "Admissions locked",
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
        let rooms: Vec<_> = self
            .slots
            .iter()
            .enumerate()
            .map(|(i, s)| s.status(i))
            .collect();
        json!({"instance":m.instance,"revision":m.revision,"paused":self.paused,
               "time":now(),"uptime_s":uptime,"rooms":rooms,"totals":m.totals,
               "events":m.events,"sample_s":SAMPLE_SECONDS,
               "series":m.series(uptime/SAMPLE_SECONDS)})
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
            if id == 0 || id > self.slots.len() {
                return false;
            }
            self.slots[id - 1].paused = paused;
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
