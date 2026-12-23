//! Optional loopback-only panel. An SSH tunnel may use a different local port.
use crate::{config::Key, registry::Directory};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::{
    HeaderMap, Method, Request, Response, StatusCode,
    body::{Body, Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use std::{
    cell::RefCell,
    convert::Infallible,
    io,
    net::{Ipv4Addr, Ipv6Addr},
    rc::Rc,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::{net::TcpListener, task::JoinSet, time::timeout};

const MAX_CONNECTIONS: usize = 8;
const MAX_BODY: usize = 1024;
const DEADLINE: Duration = Duration::from_secs(5);
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
    img-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'";
type Reply = Response<Full<Bytes>>;

struct Panel {
    dir: Directory,
    auth: RefCell<Auth>,
}

// Share one failure budget across loopback addresses, independent of QUIC.
struct Auth {
    key: Key,
    start: Instant,
    failures: u8,
}

impl Auth {
    fn new(key: Key) -> Self {
        Self {
            key,
            start: Instant::now(),
            failures: 0,
        }
    }

    fn check(&mut self, headers: &HeaderMap, now: Instant) -> Result<(), StatusCode> {
        if now.duration_since(self.start) >= Duration::from_secs(10) {
            self.start = now;
            self.failures = 0;
        }
        if self.failures >= 32 {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        if single(headers, "authorization")
            .and_then(|value| value.strip_prefix("Bearer "))
            .is_some_and(|token| bool::from(token.as_bytes().ct_eq(&self.key)))
        {
            return Ok(());
        }
        self.failures += 1;
        Err(StatusCode::UNAUTHORIZED)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Terminate {
    instance: String,
    revision: u64,
    room: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Limits {
    instance: String,
    revision: u64,
    room_limit: usize,
    relay_kib_s: u32,
    idle_s: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Admission {
    instance: String,
    revision: u64,
    // An explicit null targets all rooms. A missing field must fail.
    #[serde(deserialize_with = "Option::deserialize")]
    room: Option<usize>,
    paused: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hosting {
    instance: String,
    revision: u64,
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Codes {
    instance: String,
    revision: u64,
    random_codes: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Password {
    instance: String,
    revision: u64,
    room: usize,
    // A missing password must never be interpreted as "make public".
    #[serde(deserialize_with = "Option::deserialize")]
    password: Option<String>,
}

fn parse_change<T: serde::de::DeserializeOwned>(json: &[u8]) -> Option<T> {
    // Serde also accepts positional arrays for structs. Require named fields.
    if !json.trim_ascii_start().starts_with(b"{") {
        return None;
    }
    serde_json::from_slice(json).ok()
}

async fn read_change<T: serde::de::DeserializeOwned>(
    req: Request<Incoming>,
) -> Result<T, StatusCode> {
    let mime = single(req.headers(), "content-type").and_then(|v| v.split(';').next());
    if !mime.is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json")) {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    if req.body().size_hint().lower() > MAX_BODY as u64 {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    // Enforce the same limit when the client uses chunked transfer encoding.
    let body = Limited::new(req.into_body(), MAX_BODY)
        .collect()
        .await
        .map_err(|err| {
            if err.is::<LengthLimitError>() {
                StatusCode::PAYLOAD_TOO_LARGE
            } else {
                StatusCode::BAD_REQUEST
            }
        })?;
    parse_change(&body.to_bytes()).ok_or(StatusCode::BAD_REQUEST)
}

fn single<'a>(headers: &'a HeaderMap, name: &'static str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(first)
}

fn local_request(headers: &HeaderMap) -> bool {
    let Some(host) = single(headers, "host") else {
        return false;
    };
    if headers.contains_key("origin")
        && single(headers, "origin").and_then(|o| o.strip_prefix("http://")) != Some(host)
    {
        return false;
    }
    if headers.contains_key("sec-fetch-site")
        && !matches!(
            single(headers, "sec-fetch-site"),
            Some("same-origin" | "none")
        )
    {
        return false;
    }
    let name = match host.rsplit_once(':') {
        Some((name, port)) if !host.ends_with(']') => {
            if !port.bytes().all(|b| b.is_ascii_digit()) || port.parse::<u16>().is_err() {
                return false;
            }
            name
        }
        _ => host,
    };
    name.eq_ignore_ascii_case("localhost")
        || name.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
        || name
            .strip_prefix('[')
            .and_then(|n| n.strip_suffix(']'))
            .is_some_and(|ip| ip.parse::<Ipv6Addr>().is_ok_and(|ip| ip.is_loopback()))
}

fn reply(status: StatusCode, content_type: &'static str, body: impl Into<Bytes>) -> Reply {
    let mut response = Response::builder()
        .status(status)
        .header("content-type", content_type)
        .header("cache-control", "no-store")
        .header("content-security-policy", CSP)
        .header("x-content-type-options", "nosniff")
        .header("referrer-policy", "no-referrer")
        .header("cross-origin-resource-policy", "same-origin");
    if status == StatusCode::UNAUTHORIZED {
        response = response.header("www-authenticate", "Bearer");
    }
    response
        .body(Full::new(body.into()))
        .expect("static HTTP headers")
}

async fn handle(panel: Rc<Panel>, req: Request<Incoming>) -> Result<Reply, StatusCode> {
    let headers = req.headers();
    if !local_request(headers) {
        return Err(StatusCode::FORBIDDEN);
    }
    if req.uri().authority().is_some() || req.uri().query().is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let path = req.uri().path();
    if path != "/api" && !path.starts_with("/api/") {
        let (mime, asset) = match (req.method(), path) {
            (&Method::GET, "/") => (
                "text/html; charset=utf-8",
                include_str!("../web/index.html"),
            ),
            (&Method::GET, "/app.js") => (
                "text/javascript; charset=utf-8",
                include_str!("../web/app.js"),
            ),
            (&Method::GET, "/style.css") => {
                ("text/css; charset=utf-8", include_str!("../web/style.css"))
            }
            _ => return Err(StatusCode::NOT_FOUND),
        };
        return Ok(reply(StatusCode::OK, mime, asset));
    }
    panel.auth.borrow_mut().check(headers, Instant::now())?;
    match (req.method(), path) {
        (&Method::GET, "/api/status") => (),
        (&Method::POST, "/api/password") => {
            use crate::registry::{Registry, passwords::ChangeError};
            let change: Password = read_change(req).await?;
            if change
                .password
                .as_ref()
                .is_some_and(|p| bool::from(p.as_bytes().ct_eq(&panel.auth.borrow().key)))
            {
                return Err(StatusCode::BAD_REQUEST);
            }
            Registry::set_password(
                &panel.dir,
                &change.instance,
                change.revision,
                change.room,
                change.password,
            )
            .await
            .map_err(|e| match e {
                ChangeError::Invalid => StatusCode::BAD_REQUEST,
                ChangeError::Busy => StatusCode::SERVICE_UNAVAILABLE,
                ChangeError::Hash => StatusCode::INTERNAL_SERVER_ERROR,
                ChangeError::Conflict => StatusCode::CONFLICT,
            })?;
        }
        (&Method::POST, "/api/limits") => {
            let change: Limits = read_change(req).await?;
            let mut reg = panel.dir.borrow_mut();
            if !reg.current(&change.instance, change.revision) {
                return Err(StatusCode::CONFLICT);
            }
            if !reg.set_limits(change.room_limit, change.relay_kib_s, change.idle_s) {
                return Err(StatusCode::BAD_REQUEST);
            }
        }
        (&Method::POST, "/api/terminate") => {
            let change: Terminate = read_change(req).await?;
            if !panel
                .dir
                .borrow_mut()
                .terminate(&change.instance, change.revision, change.room)
            {
                return Err(StatusCode::CONFLICT);
            }
        }
        (&Method::POST, "/api/admission") => {
            let change: Admission = read_change(req).await?;
            if !panel.dir.borrow_mut().set_paused(
                &change.instance,
                change.revision,
                change.room,
                change.paused,
            ) {
                return Err(StatusCode::CONFLICT);
            }
        }
        (&Method::POST, "/api/codes") => {
            let change: Codes = read_change(req).await?;
            let applied = crate::registry::Registry::set_code_mode(
                &panel.dir,
                &change.instance,
                change.revision,
                change.random_codes,
            )
            .await
            .map_err(|e| {
                eprintln!("Cannot save room code mode ({e})");
                StatusCode::INTERNAL_SERVER_ERROR
            })?;
            if !applied {
                return Err(StatusCode::CONFLICT);
            }
        }
        (&Method::POST, "/api/hosting") => {
            let change: Hosting = read_change(req).await?;
            if !panel.dir.borrow_mut().set_hosting(
                &change.instance,
                change.revision,
                change.enabled,
            ) {
                return Err(StatusCode::CONFLICT);
            }
        }
        _ => return Err(StatusCode::NOT_FOUND),
    }
    let json = serde_json::to_vec(&panel.dir.borrow().snapshot())
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(reply(StatusCode::OK, "application/json", json))
}

pub async fn serve(listener: TcpListener, key: Key, dir: Directory) -> io::Result<()> {
    if !listener.local_addr()?.ip().is_loopback() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "admin listener must be loopback",
        ));
    }
    let panel = Rc::new(Panel {
        dir,
        auth: RefCell::new(Auth::new(key)),
    });
    let mut jobs = JoinSet::new();
    loop {
        tokio::select! {
            Some(done) = jobs.join_next(), if !jobs.is_empty() => {
                if let Err(error) = done {
                    eprintln!("Admin connection failed ({error})");
                }
            }
            incoming = listener.accept(), if jobs.len() < MAX_CONNECTIONS => {
                let Ok((stream,peer)) = incoming else {
                    // Avoid a tight loop on transient resource exhaustion.
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    continue;
                };
                if !peer.ip().is_loopback() { continue; }
                let panel = panel.clone();
                jobs.spawn_local(async move {
                    let service = service_fn(move |req| {
                        let panel = panel.clone();
                        async move {
                            Ok::<_, Infallible>(handle(panel, req).await
                                .unwrap_or_else(|status| reply(status, "text/plain", "")))
                        }
                    });
                    let connection = http1::Builder::new()
                        .keep_alive(false)
                        .max_buf_size(8192)
                        .serve_connection(TokioIo::new(stream), service);
                    let _ = timeout(DEADLINE, connection).await;
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_and_same_origin() {
        let mut headers = HeaderMap::new();
        assert!(!local_request(&headers));
        for host in ["localhost", "127.0.0.1:9000", "[::1]", "[::1]:9090"] {
            headers.insert("host", host.parse().unwrap());
            headers.insert("origin", format!("http://{host}").parse().unwrap());
            assert!(local_request(&headers));
        }
        headers.remove("origin");
        for host in [
            "example.org",
            "example.org@localhost",
            "localhost:",
            "localhost:65536",
            "127.0.0.1.example.org",
            "0.0.0.0",
            "[::]:9000",
            "::1",
        ] {
            headers.insert("host", host.parse().unwrap());
            assert!(!local_request(&headers));
        }
        headers.insert("host", "localhost:9000".parse().unwrap());
        headers.insert("origin", "http://localhost:9001".parse().unwrap());
        assert!(!local_request(&headers));
        headers.remove("origin");
        assert!(local_request(&headers));
        headers.insert("sec-fetch-site", "cross-site".parse().unwrap());
        assert!(!local_request(&headers));
        headers.remove("sec-fetch-site");
        headers.append("host", "localhost:9000".parse().unwrap());
        assert!(!local_request(&headers));
    }

    #[test]
    fn only_failed_logins_exhaust_the_budget() {
        let key = [b'a'; crate::config::KEY_LEN];
        let value = format!("Bearer {}", "a".repeat(key.len()));
        let mut auth = Auth::new(key);
        let now = auth.start;
        let mut headers = HeaderMap::new();
        assert_eq!(auth.check(&headers, now), Err(StatusCode::UNAUTHORIZED));
        let wrong = format!("Bearer {}", "A".repeat(key.len()));
        headers.insert("authorization", wrong.parse().unwrap());
        assert_eq!(auth.check(&headers, now), Err(StatusCode::UNAUTHORIZED));
        headers.insert("authorization", value.parse().unwrap());
        for _ in 0..64 {
            auth.check(&headers, now).unwrap();
        }
        headers.append("authorization", value.parse().unwrap());
        for _ in 2..32 {
            assert_eq!(auth.check(&headers, now), Err(StatusCode::UNAUTHORIZED));
        }
        headers.insert("authorization", value.parse().unwrap());
        assert_eq!(
            auth.check(&headers, now),
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
        auth.check(&headers, now + Duration::from_secs(10)).unwrap();
    }

    #[test]
    fn global_change_requires_explicit_null_and_named_fields() {
        let parse = |scope: &str| {
            let json = format!(r#"{{"instance":"i","revision":1,"paused":true{scope}}}"#);
            parse_change::<Admission>(json.as_bytes())
        };
        assert_eq!(parse(r#","room":null"#).unwrap().room, None);
        assert_eq!(parse(r#","room":1"#).unwrap().room, Some(1));
        assert!(parse("").is_none());
        assert!(parse(r#","room":null,"room":1"#).is_none());
        assert!(parse(r#","room":null,"unknown":0"#).is_none());
        assert!(parse_change::<Admission>(br#"["i",1,null,true]"#).is_none());
    }

    #[test]
    fn hosting_requires_an_explicit_switch_and_cannot_raise_the_limit() {
        let parse = |fields: &str| {
            let json = format!(r#"{{"instance":"i","revision":1{fields}}}"#);
            parse_change::<Hosting>(json.as_bytes())
        };
        assert!(parse(r#","enabled":true"#).unwrap().enabled);
        assert!(!parse(r#","enabled":false"#).unwrap().enabled);
        assert!(parse("").is_none());
        assert!(parse(r#","enabled":1"#).is_none());
        assert!(parse(r#","enabled":true,"limit":128"#).is_none());
    }
}
