//! Fieldwork v2 directory traffic uses ordered frames on bidirectional stream zero.
use quinn::{RecvStream, SendStream};

pub type Ticket = [u8; 32];
pub type Result<T> = std::result::Result<T, Error>;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Error {
    Full = 101,
    Locked = 103,
    Expired = 104,
    Malformed = 105,
    Denied = 106,
    NotFound = 107,
    Busy = 108,
    BadPassword = 110,
    PromptExpired = 111,
    Unavailable = 112,
    HostingDisabled = 113,
    HostExpired = 115,
    Terminated = 116,
    Idle = 117,
}

pub enum Request {
    Host([u8; 32], [u8; 32]),
    Find(String, u8),
}

fn code(bytes: &[u8]) -> Result<String> {
    let code = std::str::from_utf8(bytes)
        .map_err(|_| Error::NotFound)?
        .to_ascii_uppercase();
    if code.len() == 4
        && (code.bytes().all(|c| c.is_ascii_uppercase()) || crate::registry::is_imn(&code))
    {
        Ok(code)
    } else {
        Err(Error::NotFound)
    }
}

pub fn request(data: &[u8]) -> Result<(u32, Request)> {
    let [kind, a, b, c, d, tail @ ..] = data else {
        return Err(Error::Malformed);
    };
    let protocol = u32::from_be_bytes([*a, *b, *c, *d]);
    if protocol == 0 {
        return Err(Error::Malformed);
    }
    let op = match *kind {
        31 if tail.len() == 64 => {
            let (fingerprint, resume) = tail.split_at(32);
            if fingerprint == [0; 32] || resume == [0; 32] || fingerprint == resume {
                return Err(Error::Malformed);
            }
            Request::Host(fingerprint.try_into().unwrap(), resume.try_into().unwrap())
        }
        10 => Request::Find(code(tail)?, 2),
        26 => {
            let [mode @ 1..=3, name @ ..] = tail else {
                return Err(Error::Malformed);
            };
            Request::Find(code(name)?, (*mode).max(2))
        }
        _ => return Err(Error::Malformed),
    };
    Ok((protocol, op))
}

// Occupancy drives room expiry even when the dashboard is disabled.
// A missing path means unsupported, distinct from a supported path with zero clients.
pub const REQUEST_PATHS: &[u8] = &[22];
pub const REQUEST_PLAYERS: &[u8] = &[23];
// Validate the wire envelope independently of the game's configured seats.
// One bit in Fieldwork's 64-bit participant mask is reserved for the host.
pub(crate) const MAX_REPORTED_PLAYERS: u8 = (u64::BITS - 1) as u8;
pub const PATH_NAMES: [&str; 3] = ["direct", "punch", "relay"];
pub type Paths = [Option<PathSample>; PATH_NAMES.len()];
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PathSample {
    pub active: u8,
    pub joins: u32,
}

fn paths(mask: u8, mut data: &[u8]) -> Result<Paths> {
    if mask == 0 || mask >> PATH_NAMES.len() != 0 {
        return Err(Error::Malformed);
    }
    let mut report = [None; PATH_NAMES.len()];
    let mut remaining = MAX_REPORTED_PLAYERS;
    for (i, path) in report.iter_mut().enumerate() {
        if mask & (1 << i) != 0 {
            let (sample, rest) = data.split_first_chunk::<5>().ok_or(Error::Malformed)?;
            let [active, a, b, c, d] = *sample;
            remaining = remaining.checked_sub(active).ok_or(Error::Malformed)?;
            *path = Some(PathSample {
                active,
                joins: u32::from_be_bytes([a, b, c, d]),
            });
            data = rest;
        }
    }
    if !data.is_empty() {
        return Err(Error::Malformed);
    }
    Ok(report)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Player {
    pub peer: u32,
    pub path: usize,
    pub ping_tenths: Option<u16>,
}

fn players(data: &[u8]) -> Result<Vec<Player>> {
    let (records, tail) = data.as_chunks::<7>();
    if !tail.is_empty() || records.len() > usize::from(MAX_REPORTED_PLAYERS) {
        return Err(Error::Malformed);
    }
    let mut report = Vec::with_capacity(records.len());
    for &[a, b, c, d, path, hi, lo] in records {
        let peer = u32::from_be_bytes([a, b, c, d]);
        let path = usize::from(path);
        let ping = u16::from_be_bytes([hi, lo]);
        if peer == 0 || path >= PATH_NAMES.len() || report.iter().any(|p: &Player| p.peer == peer) {
            return Err(Error::Malformed);
        }
        report.push(Player {
            peer,
            path,
            ping_tenths: (ping != u16::MAX).then_some(ping),
        });
    }
    Ok(report)
}

pub enum FromHost {
    Beat(Option<Paths>),
    Players(Vec<Player>),
    Issued(u32, Result<()>),
}

pub fn from_host(data: &[u8]) -> Result<FromHost> {
    match data {
        [14] => Ok(FromHost::Beat(None)),
        [14, mask, data @ ..] => Ok(FromHost::Beat(Some(paths(*mask, data)?))),
        [24, data @ ..] => Ok(FromHost::Players(players(data)?)),
        [12, a, b, c, d, status] => {
            let reply = match *status {
                0 => Ok(()),
                101 => Err(Error::Full),
                103 => Err(Error::Locked),
                _ => Err(Error::Busy),
            };
            Ok(FromHost::Issued(
                u32::from_be_bytes([*a, *b, *c, *d]),
                reply,
            ))
        }
        _ => Err(Error::Malformed),
    }
}

pub fn listed(name: &str) -> Vec<u8> {
    [&[9][..], name.as_bytes()].concat()
}

// Each side learns only its own relay capability. A separate random value
// identifies the short-lived peer probes, never the game admission ticket.
#[derive(Clone, Copy)]
pub struct Assistance {
    pub mode: u8,
    pub port: u16,
    pub token: [u8; 16],
    pub probe: [u8; 16],
}

impl Assistance {
    fn frame(self, kind: u8, first: &[u8], second: &[u8]) -> Vec<u8> {
        [
            &[kind, self.mode][..],
            &self.port.to_be_bytes(),
            &self.token,
            &self.probe,
            first,
            second,
        ]
        .concat()
    }
}

pub fn offer(id: u32, ticket: &Ticket, route: Assistance) -> Vec<u8> {
    route.frame(28, &id.to_be_bytes(), ticket)
}

pub fn destination(ticket: &Ticket, fingerprint: &[u8; 32], route: Assistance) -> Vec<u8> {
    route.frame(32, ticket, fingerprint)
}

pub const CHALLENGE: &[u8] = &[20];
pub const MAX_PASSWORD: usize = 128;

// Player reports and password responses share the framed stream. Each
// parser still enforces its own field limits.
pub async fn receive(stream: &mut RecvStream) -> Result<Vec<u8>> {
    let mut header = [0; 2];
    stream
        .read_exact(&mut header)
        .await
        .map_err(|_| Error::Malformed)?;
    let size = u16::from_be_bytes(header) as usize;
    if !(1..=1 + MAX_PASSWORD.max(usize::from(MAX_REPORTED_PLAYERS) * 7)).contains(&size) {
        return Err(Error::Malformed);
    }
    let mut frame = vec![0; size];
    stream
        .read_exact(&mut frame)
        .await
        .map_err(|_| Error::Malformed)?;
    Ok(frame)
}

pub async fn send(stream: &mut SendStream, data: &[u8]) -> Result<()> {
    let len = (data.len() as u16).to_be_bytes();
    stream
        .write_all(&[&len[..], data].concat())
        .await
        .map_err(|_| Error::Busy)
}

#[cfg(test)]
mod tests {
    #[test]
    fn host_registration_is_exactly_a_fingerprint_and_distinct_private_token() {
        let mut frame = [&[31, 0, 0, 0, 1][..], &[1; 32], &[2; 32]].concat();
        assert!(matches!(request(&frame),Ok((1,Request::Host(f,s))) if f==[1;32] && s==[2;32]));
        for length in 0..frame.len() {
            assert!(request(&frame[..length]).is_err());
        }
        frame.push(0);
        assert!(request(&frame).is_err());
        frame.pop();
        frame[37..].fill(1);
        assert!(request(&frame).is_err());
        frame[37..].fill(0);
        assert!(request(&frame).is_err());
    }

    use super::*;
    #[test]
    fn heartbeat_path_mask_and_field_order() {
        assert!(matches!(from_host(&[14]), Ok(FromHost::Beat(None))));
        let FromHost::Beat(Some([None, Some(punch), Some(relay)])) =
            from_host(&[14, 6, 13, 0, 0, 1, 2, 3, 0, 0, 0, 5]).unwrap()
        else {
            panic!()
        };
        assert_eq!((punch.active, punch.joins), (13, 258));
        assert_eq!((relay.active, relay.joins), (3, 5));
        assert!(from_host(&[14, 5, 16, 0, 0, 0, 0, 16, 0, 0, 0, 0]).is_ok());
        for invalid in [
            &[14, 0][..],
            &[14, 8, 0, 0, 0, 0, 0],
            &[14, 3, 0, 0, 0, 0, 0],
            &[14, 1, 0, 0, 0, 0, 0, 0],
            &[14, 5, MAX_REPORTED_PLAYERS, 0, 0, 0, 0, 1, 0, 0, 0, 0],
        ] {
            assert!(matches!(from_host(invalid), Err(Error::Malformed)));
        }
    }

    #[test]
    fn player_frames_are_bounded_and_unambiguous() {
        assert!(matches!(from_host(&[24]), Ok(FromHost::Players(p)) if p.is_empty()));
        let mut frame = vec![24];
        for peer in 1..=MAX_REPORTED_PLAYERS {
            frame.extend([1, 2, 3, peer, peer % 3, 1, 2]);
        }
        let FromHost::Players(list) = from_host(&frame).unwrap() else {
            panic!()
        };
        assert_eq!(list.len(), usize::from(MAX_REPORTED_PLAYERS));
        assert_eq!(
            list[0],
            Player {
                peer: 0x01020301,
                path: 1,
                ping_tenths: Some(258)
            }
        );
        frame.extend([1, 2, 3, MAX_REPORTED_PLAYERS + 1, 0, 0, 0]);
        for invalid in [
            frame.as_slice(),
            &[24, 1, 2, 3, 4, 0, 1],
            &[24, 0, 0, 0, 0, 0, 0, 0],
            &[24, 0, 0, 0, 1, 3, 0, 0],
            &[24, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, 1, 0, 1],
        ] {
            assert!(matches!(from_host(invalid), Err(Error::Malformed)));
        }
    }

    #[test]
    fn exact_framing_and_canonical_names() {
        let (id, Request::Find(name, 2)) = request(b"\x0a\x01\x02\x03\x04iMn9").unwrap() else {
            panic!()
        };
        assert_eq!(id, 0x01020304);
        assert_eq!(name, "IMN9");
        for bad in [
            b"".as_slice(),
            b"\x08",
            b"\x08\0\0\0\x01bad",
            b"\x0a\0\0\0\x01a\0b",
            b"\x0a\0\0\0\x01abc!",
            b"\x0a\0\0\0\x01ab",
            b"\x0a\0\0\0\x01abcdefghijklmnopqrstuvwxy",
            b"\x12\0\0\0\0",
            b"\x12\0\0\0\x01IMN1",
            b"\x0e\0\0\0\x01",
        ] {
            assert!(request(bad).is_err());
        }
        for kind in [8, 18, 25, 27] {
            assert!(request(&[kind, 0, 0, 0, 1]).is_err());
        }
        for tag in [8, 25] {
            assert!(request(&[&[tag, 0, 0, 0, 1][..], &[1; 64]].concat()).is_err());
        }
        assert!(matches!(
            request(b"\x1a\0\0\0\x01\x03abcd"),
            Ok((1, Request::Find(_, 3)))
        ));
        assert!(matches!(
            from_host(&[12, 0, 0, 1, 0, 101]),
            Ok(FromHost::Issued(256, Err(Error::Full)))
        ));
        assert!(matches!(
            from_host(&[12, 0, 0, 0, 1, 222]),
            Ok(FromHost::Issued(1, Err(Error::Busy)))
        ));
        assert!(from_host(&[14, 0]).is_err());
        assert!(from_host(&[12, 0, 0, 1, 0]).is_err());
    }
}
