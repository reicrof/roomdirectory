//! Fieldwork v2 directory traffic uses ordered frames on bidirectional stream zero.
use crate::config::{Key, canonical};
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
}

pub enum Request {
    Register(Key),
    Find(String),
    Create,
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
        8 => Request::Register(tail.try_into().map_err(|_| Error::Denied)?),
        10 => Request::Find(canonical(tail).ok_or(Error::NotFound)?),
        18 if tail.is_empty() => Request::Create,
        _ => return Err(Error::Malformed),
    };
    Ok((protocol, op))
}

pub enum FromHost {
    Beat,
    Issued(u32, Result<()>),
}

pub fn from_host(data: &[u8]) -> Result<FromHost> {
    match data {
        [14] => Ok(FromHost::Beat),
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

pub fn offer(id: u32, ticket: &Ticket) -> Vec<u8> {
    [&[11][..], &id.to_be_bytes(), ticket].concat()
}

pub fn destination(created: Option<&str>, port: u16, ticket: &Ticket, host: &str) -> Vec<u8> {
    let mut out = match created {
        Some(code) => [&[19][..], code.as_bytes()].concat(),
        None => vec![13],
    };
    out.extend(port.to_be_bytes());
    out.extend(ticket);
    out.extend(host.as_bytes());
    out
}

// No valid incoming directory frame exceeds the registration frame.
pub async fn receive(stream: &mut RecvStream) -> Result<Vec<u8>> {
    let mut header = [0; 2];
    stream
        .read_exact(&mut header)
        .await
        .map_err(|_| Error::Malformed)?;
    let size = u16::from_be_bytes(header) as usize;
    if !(1..=69).contains(&size) {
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
    use super::*;
    #[test]
    fn exact_framing_and_canonical_names() {
        let (id, Request::Find(name)) = request(b"\x0a\x01\x02\x03\x04iMn9").unwrap() else {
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
        assert!(matches!(
            request(b"\x12\0\0\0\x07"),
            Ok((7, Request::Create))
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
