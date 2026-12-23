//! Terminal client for the existing authenticated, loopback-only admin API.
//! The server never opens a terminal or starts a second management listener.
mod view;
use crate::config::{self, Admin};
use anyhow::{Context, Result, bail, ensure};
use crossterm::{
    cursor::{Hide, Show},
    event::{
        DisableBracketedPaste, EnableBracketedPaste, Event, EventStream, KeyCode as Key,
        KeyEventKind, KeyModifiers,
    },
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use futures_util::StreamExt;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Request, StatusCode, body::Bytes, client::conn::http1, header::HeaderValue};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    io::{self, IsTerminal},
    path::Path,
    time::Duration,
};
use tokio::{
    net::TcpStream,
    signal::unix::{SignalKind, signal},
    time::{self, timeout},
};
use zeroize::Zeroizing;

const CONFIG: &str = "/etc/room-directory/directory.toml";
const HELP: &str = "room-directory status [--once] [CONFIG.toml]
Defaults to /etc/room-directory/directory.toml. Run on the directory host.
Use arrows to navigate, Enter for players, Tab for other views, ? for keys, q to quit.
--once prints one snapshot. Redirected output also selects this mode.";

impl Admin {
    async fn request(&self, change: Option<(&str, Value)>) -> Result<Value> {
        timeout(Duration::from_secs(5), self.exchange(change))
            .await
            .context("admin request timed out")?
    }

    async fn exchange(&self, change: Option<(&str, Value)>) -> Result<Value> {
        let (method, path, data) = match change {
            None => ("GET", "status", vec![]),
            Some((op, body)) => ("POST", op, serde_json::to_vec(&body)?),
        };
        let mut auth = HeaderValue::from_bytes(&[b"Bearer " as &[u8], &self.token].concat())?;
        auth.set_sensitive(true);
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/{path}"))
            .header("Host", self.listen.to_string())
            .header("Authorization", auth)
            .header("Content-Type", "application/json")
            .body(Full::new(Bytes::from(data)))?;
        let socket = TcpStream::connect(self.listen)
            .await
            .with_context(|| format!("cannot reach admin API at {}", self.listen))?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(socket)).await?;
        tokio::spawn(connection);
        let response = sender.send_request(request).await?;
        match response.status() {
            StatusCode::OK => (),
            StatusCode::CONFLICT => {
                bail!("Directory changed. Review the updated room before retrying.")
            }
            StatusCode::UNAUTHORIZED => {
                bail!("Admin token rejected. Check the configured token file.")
            }
            StatusCode::BAD_REQUEST => bail!("Change rejected. Check the value and room settings."),
            code => bail!("Admin request failed ({code})"),
        }
        let data = Limited::new(response.into_body(), 256 * 1024)
            .collect()
            .await
            .map_err(|_| anyhow::anyhow!("invalid admin reply"))?
            .to_bytes();
        let status: Value = serde_json::from_slice(&data)?;
        ensure!(
            status["rooms"].is_array()
                && status["instance"].is_string()
                && status["revision"].is_u64(),
            "invalid admin status"
        );
        Ok(status)
    }
}

struct Screen;
impl Screen {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Self;
        execute!(
            io::stdout(),
            EnterAlternateScreen,
            Hide,
            EnableBracketedPaste
        )?;
        Ok(guard)
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(
            io::stdout(),
            DisableBracketedPaste,
            Show,
            LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}

pub async fn run(args: &[OsString]) -> Result<()> {
    let mut once = false;
    let mut config = None;
    for a in args {
        if a == "--help" || a == "-h" {
            println!("{HELP}");
            return Ok(());
        }
        if a == "--once" {
            once = true;
        } else if a.to_string_lossy().starts_with('-') || config.replace(Path::new(a)).is_some() {
            bail!("{HELP}")
        }
    }
    let api = config::admin_client(config.unwrap_or(Path::new(CONFIG)))?;
    if once || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        // A consumer such as head can exit after reading a few rows. Only
        // suppress a closed stdout pipe, never a failed directory request.
        let state = api.request(None).await?;
        return match view::snapshot(&state) {
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            result => Ok(result?),
        };
    }
    let mut term = signal(SignalKind::terminate())?;
    let mut hup = signal(SignalKind::hangup())?;
    let _screen = Screen::enter()?;
    tokio::select! {
        result=watch(&api)=>result,
        _=term.recv()=>Ok(()),
        _=hup.recv()=>Ok(()),
    }
}

#[derive(Default, Clone, Copy, PartialEq)]
enum Tab {
    #[default]
    Rooms,
    Activity,
    Traffic,
    Help,
}

#[derive(Default)]
struct App {
    state: Value,
    tab: Tab,
    selected: usize,
    open: Option<u64>,
    scroll: usize,
    message: String,
    stale: bool,
    prompt: Option<Prompt>,
}

enum Prompt {
    Confirm(String, &'static str, Value),
    Edit(char, Zeroizing<String>),
}

fn rooms(state: &Value) -> &[Value] {
    state["rooms"].as_array().map_or(&[], Vec::as_slice)
}

fn label(r: &Value) -> &str {
    r["name"].as_str().unwrap_or("-")
}

fn identity(r: &Value) -> u64 {
    r["id"].as_u64().unwrap_or(0)
}

impl App {
    fn accept(&mut self, state: Value) {
        let old = rooms(&self.state).get(self.selected).map(identity);
        let list = rooms(&state);
        if self.state["instance"] != state["instance"] {
            self.open = None;
            self.selected = 0;
            self.scroll = 0;
        } else {
            self.selected = list
                .iter()
                .position(|r| Some(identity(r)) == old)
                .unwrap_or(self.selected.min(list.len().saturating_sub(1)));
            if self.open.is_some() && !list.iter().any(|r| Some(identity(r)) == self.open) {
                self.open = None;
                self.scroll = 0;
            }
        }
        self.state = state;
        if self.stale {
            self.message.clear()
        }
        self.stale = false;
    }

    async fn refresh(&mut self, api: &Admin) {
        match api.request(None).await {
            Ok(data) => self.accept(data),
            Err(e) => {
                self.stale = true;
                self.message = format!("{e}. Retrying...");
            }
        }
    }

    fn choose(&mut self, key: char) {
        let state = &self.state;
        if self.stale || state.is_null() {
            return;
        }
        let room = rooms(state)
            .get(self.selected)
            .filter(|_| self.tab == Tab::Rooms);
        let on = |b: &Value| b.as_bool().unwrap_or(false);
        let (desc, op, data) = match key {
            '/' | 'l' | 'b' | 'i' => {
                self.prompt = Some(Prompt::Edit(key, Zeroizing::default()));
                return;
            }
            'c' => {
                let random = !on(&state["random_codes"]);
                let mode = if random {
                    "random letters"
                } else {
                    "lowest free IMN code"
                };
                (
                    format!("Use {mode} for new rooms?"),
                    "codes",
                    json!({"random_codes":random}),
                )
            }
            'a' | 'p' => {
                let (target, subject) = if key == 'p' {
                    let Some(r) = room else { return };
                    (r, label(r))
                } else {
                    (state, "all rooms")
                };
                let pause = !on(&target["paused"]);
                let action = if pause { "Pause" } else { "Resume" };
                (
                    format!("{action} admissions for {subject}?"),
                    "admission",
                    json!({"room":if key=='p'{target["id"].clone()}else{Value::Null},"paused":pause}),
                )
            }
            'g' => {
                let enable = !on(&state["hosting"]["enabled"]);
                (
                    if enable {
                        "Allow new rooms?"
                    } else {
                        "Pause new rooms?"
                    }
                    .into(),
                    "hosting",
                    json!({"enabled":enable}),
                )
            }
            'e' => {
                let Some(r) = room else { return };
                (
                    format!("End {} and release its code and password?", label(r)),
                    "terminate",
                    json!({"room":r["id"]}),
                )
            }
            'w' | 'x' => {
                let Some(r) = room else { return };
                if key == 'w' {
                    self.prompt = Some(Prompt::Edit(key, Zeroizing::default()));
                    return;
                }
                if !on(&r["protected"]) {
                    return;
                }
                (
                    format!("Remove password for {}?", label(r)),
                    "password",
                    json!({"room":r["id"],"password":null}),
                )
            }
            _ => return,
        };
        self.prompt = Some(Prompt::Confirm(desc, op, data));
    }

    fn confirm_limit(&mut self, kind: char, n: u32) {
        let (field, title, range) = match kind {
            'l' => ("room_limit", "room limit", 1..=config::MAX_ROOMS as u32),
            'i' => ("idle_s", "empty timeout (seconds)", config::IDLE_RANGE),
            _ => (
                "relay_kib_s",
                "relay bandwidth (KiB/s)",
                crate::relay::MIN_RELAY_KIB_S..=crate::relay::DEFAULT_RELAY_KIB_S,
            ),
        };
        if !range.contains(&n) {
            self.message = format!("Enter a value from {} to {}", range.start(), range.end());
            return;
        }
        if kind == 'l' && (n as usize) < rooms(&self.state).len() {
            self.message = "Limit must include online and reconnecting rooms".into();
            return;
        }
        let mut data = self.state["limits"].clone();
        let mut question = format!("Set {title} to {n}?");
        if kind == 'i' && data[field].as_u64().is_some_and(|old| u64::from(n) < old) {
            question.push_str(" Empty rooms may end now.");
        }
        data[field] = json!(n);
        self.prompt = Some(Prompt::Confirm(question, "limits", data));
    }

    async fn answer(&mut self, key: Key, api: &Admin) {
        let Some(prompt) = self.prompt.take() else {
            return;
        };
        match prompt {
            Prompt::Confirm(_, op, mut body) if key == Key::Char('y') => {
                // Use the exact snapshot the operator confirmed. Never retry a
                // mutation against a new room, even if its code looks identical.
                body["instance"] = self.state["instance"].clone();
                body["revision"] = self.state["revision"].clone();
                match api.request(Some((op, body))).await {
                    Ok(s) => {
                        self.accept(s);
                        self.message = "Updated".into()
                    }
                    Err(e) => {
                        self.message = e.to_string();
                        self.refresh(api).await
                    }
                }
            }
            Prompt::Edit(kind, mut input) if key != Key::Esc => {
                match key {
                    Key::Backspace => {
                        input.pop();
                    }
                    Key::Char(c)
                        if !c.is_control()
                            && (matches!(kind, 'w' | '/') || c.is_ascii_digit())
                            && input.len() + c.len_utf8() <= crate::wire::MAX_PASSWORD =>
                    {
                        input.push(c)
                    }
                    Key::Enter if !input.is_empty() => {
                        if kind == '/' {
                            let query = input.to_ascii_lowercase();
                            let found = rooms(&self.state)
                                .iter()
                                .position(|r| label(r).to_ascii_lowercase().contains(&query));
                            if let Some(i) = found {
                                self.tab = Tab::Rooms;
                                self.selected = i;
                                self.open = Some(identity(&rooms(&self.state)[i]));
                                self.scroll = 0;
                            } else {
                                self.message = "No matching room".into()
                            }
                        } else if kind == 'w' {
                            let r = &rooms(&self.state)[self.selected];
                            self.prompt = Some(Prompt::Confirm(
                                format!("Set password for {}?", label(r)),
                                "password",
                                json!({"room":r["id"],"password":input.as_str()}),
                            ));
                        } else if let Ok(n) = input.parse::<u32>() {
                            self.confirm_limit(kind, n);
                        } else {
                            self.message = "Invalid number".into()
                        }
                        return;
                    }
                    _ => (),
                }
                self.prompt = Some(Prompt::Edit(kind, input));
            }
            _ => self.message = "Cancelled".into(),
        }
    }
}

async fn watch(api: &Admin) -> Result<()> {
    let mut app = App::default();
    let mut events = EventStream::new();
    let mut tick = time::interval(Duration::from_secs(2));
    tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    loop {
        app.draw()?;
        let event = tokio::select! {
            _=tick.tick(), if app.prompt.is_none()=>{app.refresh(api).await;continue}
            e=events.next()=>match e {Some(e)=>e?,None=>break}
        };
        if let Event::Paste(text) = &event {
            // Pasting is data entry only. Never interpret pasted shortcuts or Enter.
            if let Some(Prompt::Edit('w' | '/', value)) = &mut app.prompt {
                if text.chars().any(char::is_control)
                    || value.len() + text.len() > crate::wire::MAX_PASSWORD
                {
                    app.prompt = None;
                    app.message =
                        "Paste too long or contains control characters. Edit cancelled.".into();
                } else {
                    value.push_str(text);
                }
            }
            continue;
        }
        let Event::Key(event) = event else { continue };
        if event.kind != KeyEventKind::Press {
            continue;
        }
        if event.modifiers.contains(KeyModifiers::CONTROL) && event.code == Key::Char('c') {
            break;
        }
        if app.prompt.is_some() {
            app.answer(event.code, api).await;
            continue;
        }
        if !app.stale {
            app.message.clear()
        }
        match event.code {
            Key::Char('q') => break,
            Key::Char('r') => app.refresh(api).await,
            Key::Tab | Key::BackTab | Key::Char('?') => {
                app.tab = match (event.code, app.tab) {
                    (_, Tab::Help) => Tab::Rooms,
                    (Key::Char('?'), _) => Tab::Help,
                    (Key::BackTab, Tab::Rooms) | (Key::Tab, Tab::Activity) => Tab::Traffic,
                    (Key::BackTab, Tab::Traffic) | (Key::Tab, Tab::Rooms) => Tab::Activity,
                    _ => Tab::Rooms,
                };
                app.scroll = 0;
            }
            Key::Down | Key::Up | Key::Char('j' | 'k') => {
                let up = matches!(event.code, Key::Up | Key::Char('k'));
                if app.tab == Tab::Rooms {
                    app.selected = if up {
                        app.selected.saturating_sub(1)
                    } else {
                        (app.selected + 1).min(rooms(&app.state).len().saturating_sub(1))
                    };
                    app.scroll = 0;
                } else {
                    app.scroll = if up {
                        app.scroll.saturating_sub(1)
                    } else {
                        app.scroll + 1
                    };
                }
            }
            Key::Home => {
                app.scroll = 0;
                app.selected = 0
            }
            Key::End => {
                app.selected = rooms(&app.state).len().saturating_sub(1);
                app.scroll = 0;
            }
            Key::PageDown => {
                app.scroll += usize::from(terminal::size()?.1.saturating_sub(8).max(1))
            }
            Key::PageUp => {
                app.scroll = app
                    .scroll
                    .saturating_sub(usize::from(terminal::size()?.1.saturating_sub(8).max(1)))
            }
            Key::Enter | Key::Left | Key::Right | Key::Esc => {
                let item = rooms(&app.state).get(app.selected).map(identity);
                if app.tab != Tab::Rooms {
                    app.tab = Tab::Rooms;
                } else if matches!(event.code, Key::Left | Key::Esc)
                    || (event.code == Key::Enter && app.open == item)
                {
                    app.open = None;
                } else {
                    app.open = item;
                }
                app.scroll = 0;
            }
            Key::Char(c) if app.tab != Tab::Help => app.choose(c),
            _ => (),
        }
    }
    Ok(())
}
