//! Format trusted columns and strip terminal control bytes from every field.
use super::{App, Prompt, Tab, identity, label, rooms};
use crossterm::{
    cursor::MoveTo,
    queue,
    style::{Attribute, Color, Print, ResetColor, SetAttribute, SetForegroundColor},
    terminal::{self, Clear, ClearType},
};
use serde_json::Value;
use std::io::{self, Write};

fn clean(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '?'
            }
        })
        .collect()
}
fn ms(value: &Value) -> String {
    value
        .as_f64()
        .map_or_else(|| "-".into(), |n| format!("{n:.1} ms"))
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("-")
}
fn count(room: &Value) -> String {
    if room["reserved"] == true {
        return "-".into();
    }
    if let Some(players) = room["players"].as_array() {
        return players.len().to_string();
    }
    let totals = room["paths"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .filter_map(Value::as_u64);
    totals
        .reduce(|a, b| a.saturating_add(b))
        .map_or_else(|| "-".into(), |n| n.to_string())
}
fn status(r: &Value) -> &'static str {
    if r["reserved"] == true {
        "Reconnecting"
    } else if r["paused"] == true {
        "Paused"
    } else {
        "Online"
    }
}
fn policy(s: &Value) -> String {
    let random = s["random_codes"] == true;
    let next = if random {
        "Random letters"
    } else {
        s["next_code"].as_str().unwrap_or("Random (IMN full)")
    };
    format!(
        "[{}] Randomly generated codes    Next room: {next}",
        if random { "x" } else { " " }
    )
}
fn occupancy(s: &Value) -> String {
    let h = &s["hosting"];
    let status = if h["enabled"] != true || s["paused"] == true {
        "paused"
    } else if h["limit"] == rooms(s).len() {
        "full"
    } else {
        "open"
    };
    format!(
        "{} / {} in use   {} online   {} reconnecting   Hosting {status}",
        rooms(s).len(),
        h["limit"],
        h["active"],
        h["reserved"]
    )
}
fn empty(s: &Value) -> &'static str {
    if s["paused"] == true {
        "No rooms. Admissions are paused."
    } else if s["hosting"]["enabled"] != true {
        "No rooms. Room creation is paused."
    } else {
        "No rooms yet. Codes appear here when hosts register."
    }
}
fn detail(r: &Value) -> Vec<String> {
    let mut lines = vec![format!(
        "    Host RTT {}   Tickets {}   Password {}",
        ms(&r["rtt_ms"]),
        r["issued"],
        if r["protected"] == true {
            "set"
        } else {
            "none"
        }
    )];
    if r["reserved"] == true {
        lines.push("    Waiting for the host to return (30 s hold)".into());
        if r["paused"] == true {
            lines.push("    Admissions paused for this room".into());
        }
    } else {
        lines.push(format!(
            "    Online {} s   Heartbeat {} ms ago   Password refusals {}",
            r["online_s"], r["heartbeat_ms"], r["failed_passwords"]
        ));
        match r["players"].as_array() {
            None => lines.push("    Waiting for a player report".into()),
            Some(peers) if peers.is_empty() => lines.push("    No players connected".into()),
            Some(peers) => {
                for p in peers {
                    let route = match text(&p["path"]) {
                        "punch" => "UDP hole punch",
                        "direct" => "Direct",
                        "relay" => "Relay",
                        _ => "Unknown",
                    };
                    lines.push(format!(
                        "    Player {:02}    {route:<15} {:>10}",
                        p["peer"].as_u64().unwrap_or(0),
                        ms(&p["ping_ms"])
                    ));
                }
            }
        }
    }
    lines
}
const COLUMNS: &str = "  Code       Status       Players  Host RTT  Tickets  Access";

fn room_line(r: &Value, open: bool, wide: bool) -> String {
    let code = label(r);
    let mark = if open { '-' } else { '+' };
    let mut line = format!("{mark} {code:<10} {:<13} {:>6}", status(r), count(r));
    if wide {
        let lock = if r["protected"] == true {
            "Locked"
        } else {
            "Open"
        };
        line.push_str(&format!(
            "  {:>8}  {:>7}  {lock}",
            ms(&r["rtt_ms"]),
            r["issued"]
        ));
    }
    line
}
fn summary(state: &Value) -> String {
    let t = &state["totals"];
    format!(
        "Tickets {}   Denied {}   Rooms created {}",
        t["issued"], t["denied"], t["created"]
    )
}

pub(super) fn snapshot(state: &Value) -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(
        out,
        "RoomDirectory   {}   Uptime {} s",
        summary(state),
        state["uptime_s"]
    )?;
    writeln!(
        out,
        "{}   Admissions {}",
        clean(&policy(state)),
        if state["paused"] == true {
            "paused"
        } else {
            "open"
        }
    )?;
    writeln!(out, "{}", clean(&occupancy(state)))?;
    if rooms(state).is_empty() {
        return writeln!(out, "{}", empty(state));
    }
    writeln!(out, "{COLUMNS}")?;
    for room in rooms(state) {
        writeln!(out, "{}", clean(&room_line(room, true, true)))?;
        for row in detail(room).iter().skip(1) {
            writeln!(out, "{}", clean(row))?;
        }
    }
    Ok(())
}

fn activity(s: &Value) -> Vec<String> {
    let mut lines = vec!["    Age     Room          Event".into()];
    for e in s["events"].as_array().into_iter().flatten() {
        let age = s["time"]
            .as_u64()
            .unwrap_or(0)
            .saturating_sub(e["time"].as_u64().unwrap_or(0));
        lines.push(format!(
            " {age:>6}s    {:<12}  {}",
            text(&e["name"]),
            text(&e["message"])
        ));
    }
    lines
}

fn traffic(s: &Value, width: usize) -> Vec<String> {
    let limits = &s["limits"];
    let t = &s["totals"];
    let mut lines = vec![
        summary(s),
        format!(
            "Requests {}   Refused hosts {}   Throttled {}   Failed passwords {}",
            t["requests"], t["refused_hosts"], t["throttled"], t["failed_passwords"]
        ),
        format!(
            "Room limit {}   Relay {} KiB/s   Empty timeout {} s",
            limits["room_limit"], limits["relay_kib_s"], limits["idle_s"]
        ),
    ];
    lines.push("Route               Active     Joined".into());
    for (path, title) in [
        ("direct", "Direct"),
        ("punch", "UDP hole punch"),
        ("relay", "Relay"),
    ] {
        let stats = &s["paths"][path];
        let number = |n: &Value| n.as_u64().map_or_else(|| "-".into(), |x| x.to_string());
        lines.push(format!(
            "{title:<17} {:>8} {:>10}",
            number(&stats["active"]),
            number(&stats["joins"])
        ));
    }
    lines.push("Admissions per minute                  Issued   Denied".into());
    if let Some(samples) = s["series"].as_array() {
        let minutes: Vec<_> = samples
            .rchunks(30)
            .take(10)
            .map(|c| {
                c.iter().fold((0u64, 0u64), |(a, b), s| {
                    (
                        a.saturating_add(s[0].as_u64().unwrap_or(0)),
                        b.saturating_add(s[1].as_u64().unwrap_or(0)),
                    )
                })
            })
            .collect();
        let peak = minutes.iter().map(|m| m.0).max().unwrap_or(1).max(1);
        let space = width.saturating_sub(30).min(28);
        for (i, (issued, denied)) in minutes.iter().enumerate() {
            let n = (issued.saturating_mul(space as u64) / peak) as usize;
            lines.push(format!(
                "{:>2}m ago   {:<space$} {issued:>7}  {denied:>7}",
                i + 1,
                "#".repeat(n)
            ));
        }
    }
    lines
}

const HELP: &str = "Rooms
  Up / Down or k / j    Select a room
  Enter or Right        Show players and connection methods
  Left or Esc           Collapse player list
  /                     Find a room by code
  p                     Pause or resume room admissions
  e                     End this room
  w / x                 Set or remove a temporary room password
Directory
  c                     Change how new rooms get codes
  a                     Pause or resume all admissions
  g                     Allow or pause new rooms
  l                     Set the room limit
  b / i                 Relay bandwidth / idle timeout
Navigation
  Tab / Shift+Tab       Rooms, activity, traffic
  PgUp / PgDn           Scroll long lists
  r                     Refresh now
  Esc                   Cancel or return to rooms
  q                     Quit";

impl App {
    fn lines(&self, width: usize) -> (Vec<String>, Option<usize>) {
        if self.state.is_null() {
            return (vec!["Connecting to the directory...".into()], None);
        }
        match self.tab {
            Tab::Rooms => {
                if rooms(&self.state).is_empty() {
                    return (vec![empty(&self.state).into()], None);
                }
                let wide = width >= 62;
                let mut lines = vec![
                    if wide {
                        COLUMNS
                    } else {
                        "  Code       Status       Players"
                    }
                    .into(),
                ];
                let mut selected = None;
                for (i, r) in rooms(&self.state).iter().enumerate() {
                    let open = self.open == Some(identity(r));
                    if i == self.selected {
                        selected = Some(lines.len());
                    }
                    lines.push(room_line(r, open, wide));
                    if open {
                        lines.extend(detail(r));
                    }
                }
                (lines, selected)
            }
            Tab::Activity => (activity(&self.state), None),
            Tab::Traffic => (traffic(&self.state, width), None),
            Tab::Help => (HELP.lines().map(str::to_owned).collect(), None),
        }
    }

    fn footer(&self) -> String {
        match &self.prompt {
            Some(Prompt::Confirm(question, _, _)) => format!("[y/N] {question}"),
            Some(Prompt::Edit(kind, value)) => match kind {
                '/' => format!("Find room code: {}", value.as_str()),
                'w' => format!(
                    "New password (hidden): {}   Enter to review",
                    "*".repeat(value.chars().count())
                ),
                'i' => format!("Empty timeout in seconds (5-86400): {}", value.as_str()),
                'l' => format!("Room limit (1-16): {}", value.as_str()),
                _ => format!("Relay KiB/s (16-32768): {}", value.as_str()),
            },
            None if !self.message.is_empty() => self.message.clone(),
            None if self.tab == Tab::Rooms && rooms(&self.state).is_empty() => {
                "g Hosting   l Room limit   c Codes   a Admissions".into()
            }
            None if self.tab == Tab::Rooms => {
                "Up/Down Select   Enter Players   c Codes   p Pause   e End".into()
            }
            None => "PgUp/PgDn Scroll   Esc Rooms".into(),
        }
    }

    pub(super) fn draw(&mut self) -> io::Result<()> {
        let (cols, rows) = terminal::size()?;
        let (cols, rows) = if cols == 0 || rows == 0 {
            (80, 24)
        } else {
            (cols, rows)
        };
        let width = usize::from(cols.saturating_sub(1));
        let height = usize::from(rows);
        let mut buf = Vec::new();
        let mut line = |y: usize, msg: &str, color: Color, focus: bool| -> io::Result<()> {
            if y >= height {
                return Ok(());
            }
            let msg = clean(msg);
            queue!(
                buf,
                MoveTo(0, y as u16),
                Clear(ClearType::CurrentLine),
                SetForegroundColor(color)
            )?;
            if focus {
                queue!(buf, SetAttribute(Attribute::Reverse))?
            }
            queue!(
                buf,
                Print(&msg[..msg.len().min(width)]),
                SetAttribute(Attribute::Reset),
                ResetColor
            )
        };
        let s = &self.state;
        let title = match self.tab {
            Tab::Rooms => "Rooms",
            Tab::Activity => "Activity",
            Tab::Traffic => "Traffic",
            Tab::Help => "Keyboard",
        };
        let mode = if self.stale {
            "OFFLINE"
        } else if s["paused"] == true {
            "Paused"
        } else {
            "Live"
        };
        line(
            0,
            &format!(
                "RoomDirectory  /  {title}    {mode}    Uptime {} s",
                s["uptime_s"].as_u64().unwrap_or(0)
            ),
            Color::Cyan,
            false,
        )?;
        if width < 36 || height < 7 {
            line(
                1,
                "Resize to 37x7 or larger. q quits.",
                Color::Yellow,
                false,
            )?;
        } else {
            if !s.is_null() {
                line(1, &policy(s), Color::Reset, false)?;
            }
            let (list, selected) = self.lines(width);
            let visible = height - 5;
            let anchor = selected.unwrap_or(0).saturating_sub(visible / 2);
            let start = (anchor + self.scroll).min(list.len().saturating_sub(visible));
            self.scroll = start.saturating_sub(anchor);
            let indicator = if selected.is_some_and(|i| i < start) {
                format!("Selected {} (above)", label(&rooms(s)[self.selected]))
            } else if !s.is_null() {
                occupancy(s)
            } else {
                String::new()
            };
            line(2, &indicator, Color::Cyan, false)?;
            for i in 0..visible {
                let at = start + i;
                let focused = selected == Some(at);
                line(
                    i + 3,
                    list.get(at).map_or("", String::as_str),
                    if focused { Color::Cyan } else { Color::Reset },
                    focused,
                )?;
            }
            line(
                height - 2,
                &self.footer(),
                if self.stale || self.prompt.is_some() {
                    Color::Yellow
                } else {
                    Color::Reset
                },
                false,
            )?;
            line(
                height - 1,
                if self.prompt.is_some() {
                    "Esc Cancel"
                } else {
                    "q Quit   ? Help   Tab Views   r Refresh"
                },
                Color::Cyan,
                false,
            )?;
        }
        let mut out = io::stdout().lock();
        out.write_all(&buf)?;
        out.flush()
    }
}
