"use strict";
(() => {
  const $ = id => document.getElementById(id);
  const svgNS = "http://www.w3.org/2000/svg";
  const pollMs = 2000;
  const staleMessage = "The directory changed. Review the latest settings and rooms before trying again.";
  let key, state, poll, session = 0, pending, request, toast;
  let minutes = 1, pointer, eventKey;
  const rows = new Map();
  const fmt = n => n.toLocaleString();
  const clock = s => [Math.floor(s / 3600), Math.floor(s / 60) % 60, s % 60]
    .map(n => String(n).padStart(2, "0")).join(":");
  const localTime = seconds => new Date(seconds * 1000).toTimeString().slice(0, 8);
  const roomById = id => state.rooms.find(room => room.id === id);

  function el(tag, text, cls) {
    const item = document.createElement(tag);
    if (text != null) item.textContent = text;
    if (cls) item.className = cls;
    return item;
  }

  function icon(name, cls) {
    const svg = document.createElementNS(svgNS, "svg");
    const use = document.createElementNS(svgNS, "use");
    use.setAttribute("href", "#" + name);
    svg.setAttribute("aria-hidden", "true");
    if (cls) svg.setAttribute("class", cls);
    svg.append(use);
    return svg;
  }

  function notify(text) {
    clearTimeout(toast);
    $("toast").textContent = text;
    $("toast").hidden = false;
    toast = setTimeout(() => { $("toast").hidden = true; }, 3600);
  }

  function signOut(message = "") {
    ++session;
    clearTimeout(poll);
    request?.abort();
    key = state = eventKey = pointer = null;
    closeDialogs();
    $("login").hidden = false;
    $("dashboard").hidden = $("connection").hidden = $("toast").hidden = true;
    $("login-error").hidden = !message;
    $("login-error").textContent = message;
    $("toast").textContent = $("confirm-title").textContent = $("confirm-message").textContent = "";
    $("unlock").querySelector("button").disabled = false;
    $("token").value = $("search").value = $("next-code").textContent = "";
    $("random-codes").checked = false;
    $("filter").value = $("event-filter").value = "all";
    rows.clear();
    $("feed").replaceChildren();
    $("rows").replaceChildren();
    $("token").focus();
  }

  // Never cache the credential. Abort an outstanding poll before a mutation,
  // and ignore responses belonging to an earlier tab session.
  async function update(url = "/api/status", change, previousFocus) {
    if (!key) return;
    clearTimeout(poll);
    request?.abort();
    const id = session;
    const controller = request = new AbortController();
    const timer = setTimeout(() => controller.abort(), 6000);
    const headers = { Authorization: "Bearer " + key };
    const options = { signal: controller.signal, headers, cache: "no-store", redirect: "error" };
    const passwordChange = url === "/api/password";
    // Ending a room removes it from the returned snapshot.
    const scope = change?.room == null ? "Directory" : roomById(change.room).name;
    if (change) {
      previousFocus = document.activeElement;
      headers["Content-Type"] = "application/json";
      options.method = "POST";
      options.body = JSON.stringify(change);
      setEnabled(false);
    }
    try {
      const response = await fetch(url, options);
      if (id !== session || controller !== request) return;
      if (response.status === 401) return signOut("Check your admin token and try again.");
      if (response.status === 429) return signOut("Too many attempts. Try again in 10 seconds.");
      if (response.status === 409) {
        notify(staleMessage);
        return update("/api/status", null, previousFocus);
      }
      if (change && !response.ok && (url === "/api/limits" || url === "/api/terminate")) {
        notify(url === "/api/limits" ? "Couldn’t apply the limits. Check the values and try again."
          : "Couldn’t end " + scope + ". Check the room’s status and try again.");
        return update("/api/status", null, previousFocus);
      }
      if (url === "/api/codes" && !response.ok) {
        notify("Couldn’t change how room codes are generated.");
        return update("/api/status", null, previousFocus);
      }
      if (passwordChange && !response.ok) {
        notify(response.status === 400 ? "Password rejected. Choose a different password."
          : response.status === 503 ? "Directory busy. Try the password change again."
          : "Couldn’t save the password change. Try again.");
        return update("/api/status", null, previousFocus);
      }
      if (!response.ok) throw new Error("Directory request failed");
      const data = await response.json();
      if (id !== session || controller !== request) return;
      if (state && state.instance !== data.instance) {
        closeDialogs();
        rows.clear();
        $("rows").replaceChildren();
        notify("Directory restarted. Rooms, counters, admission controls and limits have reset.");
      }
      state = data;
      if (pending?.room != null && !roomById(pending.room)) {
        closeDialogs();
        notify("This room has ended. No change was made.");
      }
      $("login").hidden = true;
      $("dashboard").hidden = $("connection").hidden = false;
      $("admission-status").textContent = state.paused ? "Admissions paused" : "Admissions open";
      $("maintenance").hidden = !state.paused;
      $("live").classList.remove("down");
      $("live").lastElementChild.textContent = "Live";
      $("offline").hidden = true;
      render();
      setEnabled(true);
      if (previousFocus && document.activeElement === document.body) previousFocus.focus({ preventScroll:true });
      if (change) {
        if (url === "/api/terminate") notify(scope + " ended.");
        else if (url === "/api/codes") notify("Code setting updated. Existing rooms keep their codes.");
        else if (url === "/api/limits") notify("Directory limits updated until restart.");
        else if (url === "/api/hosting") notify(change.enabled ? "Room creation enabled." : "Room creation paused.");
        else if (passwordChange) notify(scope + (change.password === null ? " password removed." : " password saved."));
        else notify(scope + (change.paused ? " admissions paused." : data.paused
          ? " will reopen with the directory." : " admissions resumed."));
      }
    } catch {
      if (id !== session || controller !== request) return;
      if (!state) return signOut("Unable to reach the directory. Check your connection.");
      $("live").classList.add("down");
      $("live").lastElementChild.textContent = "Disconnected";
      $("offline").hidden = false;
      $("admission-status").textContent = "Last known state";
      $("random-codes").checked = state.random_codes;
      closeDialogs();
      if (passwordChange) notify("Couldn’t confirm the password change. Check the room after reconnecting.");
      else if (change) notify("Couldn’t confirm the change. Check the directory after reconnecting.");
      setEnabled(false);
    } finally {
      clearTimeout(timer);
      if (id === session && controller === request) {
        request = null;
        if (!document.hidden) poll = setTimeout(() => update(), pollMs);
      }
    }
  }

  function setEnabled(enabled) {
    $("random-codes").disabled = $("global").disabled = $("hosting").disabled = $("edit-limits").disabled = !enabled;
    for (const row of rows.values()) {
      row.action.disabled = row.end.disabled = row.password.disabled = !enabled;
    }
  }

  $("unlock").onsubmit = event => {
    event.preventDefault();
    key = $("token").value.trim();
    if (!key) return signOut("Enter your admin token.");
    $("token").value = "";
    $("unlock").querySelector("button").disabled = true;
    $("login-error").hidden = true;
    update();
  };
  $("signout").onclick = () => signOut();
  window.addEventListener("pagehide", () => signOut());
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) clearTimeout(poll);
    else if (state && !request) update();
  });

  function target(room) {
    return { instance: state.instance, revision: state.revision, room: room?.id ?? null };
  }

  function confirmChange(room) {
    const paused = !(room || state).paused;
    const action = paused ? "Pause" : "Resume";
    pending = { url: "/api/admission", ...target(room), paused };
    $("confirm-title").textContent = action + " " + (room ? room.name : "all admissions") + "?";
    $("confirm-message").textContent = room
      ? paused ? "Block new tickets for this room. Players already in the match can keep playing."
               : state.paused ? "This room will accept new tickets once global admissions resume."
                              : "This room will accept new tickets when online."
      : paused ? "Block new tickets and room creation across the directory. Matches already in progress will continue."
               : "Allow new tickets. Rooms and room creation keep their individual pause settings.";
    $("apply").textContent = action;
    $("confirm").showModal();
  }
  $("global").onclick = () => confirmChange(null);
  $("random-codes").onchange = event => {
    update("/api/codes", { instance: state.instance, revision: state.revision, random_codes: event.target.checked });
  };
  $("hosting").onclick = () => {
    const enabled = !state.hosting.enabled;
    pending = { url: "/api/hosting", instance: state.instance, revision: state.revision, enabled };
    $("confirm-title").textContent = enabled ? "Allow new rooms?" : "Pause new rooms?";
    $("confirm-message").textContent = enabled
      ? "Hosts can register new rooms when admissions are open, up to the room limit."
      : "Stop issuing new room codes. Existing rooms keep their admission settings and can reconnect.";
    $("apply").textContent = enabled ? "Allow" : "Pause";
    $("confirm").showModal();
  };

  function confirmEnd(room) {
    pending = { url: "/api/terminate", ...target(room) };
    $("confirm-title").textContent = "End " + room.name + "?";
    $("confirm-message").textContent = "Relay traffic for this room stops immediately. Direct connections may continue. " +
      "The directory releases the code and removes the room password.";
    $("apply").textContent = "End room";
    $("apply").classList.add("danger");
    $("confirm").showModal();
  }

  const roomInput = $("room-limit"), relayInput = $("relay-kib-s"), idleInput = $("idle-s");
  $("edit-limits").onclick = () => {
    pending = { url: "/api/limits", instance: state.instance, revision: state.revision, ...state.limits };
    roomInput.min = Math.max(1, state.rooms.length);
    roomInput.value = pending.room_limit;
    relayInput.value = pending.relay_kib_s;
    idleInput.value = pending.idle_s;
    $("limits-dialog").showModal();
  };
  $("limits-form").onsubmit = event => {
    event.preventDefault();
    const room_limit = roomInput.valueAsNumber, relay_kib_s = relayInput.valueAsNumber, idle_s = idleInput.valueAsNumber;
    const change = { ...pending, room_limit, relay_kib_s, idle_s };
    if (room_limit === pending.room_limit && relay_kib_s === pending.relay_kib_s && idle_s === pending.idle_s)
      return closeDialogs();
    if (idle_s < pending.idle_s) {
      $("limits-dialog").close();
      pending = change;
      $("confirm-title").textContent = "Shorten the empty room timeout?";
      $("confirm-message").textContent = "Rooms already empty for " + fmt(idle_s) +
        " seconds or more can end immediately. Their hosts will lose the room codes.";
      $("apply").textContent = "Apply limits";
      $("confirm").showModal();
    } else applyChange(change);
  };

  const passwordInput = $("password");
  function passwordFeedback(text, error = false) {
    $("password-feedback").classList.toggle("error", error);
    $("password-feedback").textContent = text;
  }

  function closeDialogs() {
    pending = null;
    $("confirm").close();
    $("apply").classList.remove("danger");
    $("limits-dialog").close();
    $("password-dialog").close();
    passwordInput.value = "";
    passwordInput.type = "password";
    $("show-password").textContent = "Show";
    $("copy-password").disabled = true;
    passwordFeedback("");
    $("password-title").textContent = "";
  }
  $("cancel").onclick = $("cancel-password").onclick = $("cancel-limits").onclick = closeDialogs;
  $("confirm").oncancel = $("password-dialog").oncancel = $("limits-dialog").oncancel = closeDialogs;
  function applyChange({url, ...change}) {
    closeDialogs();
    if (change.instance !== state.instance || change.revision !== state.revision ||
        (change.room != null && !roomById(change.room))) {
      notify(staleMessage);
      return;
    }
    update(url, change);
  }
  $("apply").onclick = () => applyChange(pending);

  function editPassword(room) {
    // Keep the revision the operator saw, even if a poll updates the table.
    pending = { url: "/api/password", ...target(room) };
    $("password-title").textContent = (room.protected ? "Change" : "Set") + " password for " + room.name;
    $("remove-password").hidden = !room.protected;
    $("password-dialog").showModal();
  }

  passwordInput.oninput = () => {
    const reused = passwordInput.value === key;
    passwordFeedback(reused ? "Use a password different from your admin token." : "", reused);
    $("copy-password").disabled = !passwordInput.value || reused;
  };
  $("show-password").onclick = () => {
    const show = passwordInput.type === "password";
    passwordInput.type = show ? "text" : "password";
    $("show-password").textContent = show ? "Hide" : "Show";
  };
  $("generate-password").onclick = () => {
    const alphabet = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    const bytes = crypto.getRandomValues(new Uint8Array(20));
    passwordInput.value = Array.from(bytes, n => alphabet[n % alphabet.length]).join("");
    $("copy-password").disabled = false;
    passwordFeedback("Password generated.");
  };
  $("copy-password").onclick = async () => {
    const editing = pending, value = passwordInput.value;
    let copied = false;
    try {
      await navigator.clipboard.writeText(value);
      copied = true;
    } catch { /* The browser may deny clipboard access. */ }
    if (pending !== editing || passwordInput.value !== value) return;
    passwordFeedback(copied ? "Password copied." : "Show the password and copy it manually.", !copied);
  };
  $("password-form").onsubmit = event => {
    event.preventDefault();
    const value = passwordInput.value;
    const bytes = new TextEncoder().encode(value).length;
    if (value === key || bytes < 8 || bytes > 128 || /\p{Cc}/u.test(value)) {
      passwordFeedback(value === key ? "Use a password different from your admin token."
        : "Use 8–128 UTF-8 bytes without control characters.", true);
      passwordInput.focus();
      return;
    }
    applyChange({ ...pending, password: value });
  };
  $("remove-password").onclick = () => {
    const change = { ...pending, password: null };
    closeDialogs();
    pending = change;
    const room = roomById(change.room);
    $("confirm-title").textContent = "Remove password for " + room.name + "?";
    $("confirm-message").textContent = "Anyone with the room code can request a ticket when admissions are open.";
    $("apply").textContent = "Remove";
    $("confirm").showModal();
  };

  function actionButton(button, paused, target) {
    const action = paused ? "Resume" : "Pause";
    button.replaceChildren(icon(paused ? "play" : "pause"), action + (target ? "" : " admissions"));
    button.classList.toggle("resume", paused);
    if (target) button.setAttribute("aria-label", action + " admissions for " + target);
  }

  function renderLimits() {
    const {room_limit, relay_kib_s, idle_s} = state.limits;
    $("limits-summary").textContent = "Room limit " + fmt(room_limit) + " · Relay " + fmt(relay_kib_s) +
      " KiB/s · Empty timeout " + fmt(idle_s) + "\u00a0s";
  }

  function renderHosting() {
    const {enabled, active, limit, reserved} = state.hosting;
    const used = active + reserved;
    $("count").textContent = fmt(used) + " / " + fmt(limit);
    $("online-count").textContent = fmt(active);
    const status = $("hosting-status");
    status.classList.toggle("hold", !enabled || state.paused || used >= limit);
    status.textContent = !enabled ? "Paused" : state.paused ? "Admissions paused" : used >= limit ? "Full" : "Enabled";
    $("hosting-count").textContent = fmt(used) + " of " + fmt(limit) + " in use · " + fmt(limit - used) + " available";
    const button = $("hosting");
    button.classList.toggle("resume", !enabled);
    button.replaceChildren(icon(enabled ? "pause" : "play"), enabled ? "Pause new rooms" : "Allow new rooms");
  }

  const routes = { direct: "Direct", punch: "UDP hole punch", relay: "Relay" };

  function playerCount(room) {
    if (!room.online) return null;
    if (room.players) return room.players.length;
    // Older hosts report confirmed counts without individual peer data.
    const counts = Object.values(room.paths ?? {}).filter(n => n != null);
    return counts.length ? counts.reduce((sum, n) => sum + n, 0) : null;
  }

  function renderPlayers(row) {
    const room = row.room;
    const total = playerCount(room);
    if (!room.players?.length || !room.online) {
      row.roster.textContent = room.reserved ? "Waiting for the host to reconnect. This code is held for up to 30 seconds."
        : total === 0 ? "No players connected."
        : total == null ? "No player report from this host."
        : "The host reported a count without individual player details.";
      return;
    }
    const table = el("table");
    table.setAttribute("aria-label", "Players in " + room.name);
    const head = table.createTHead().insertRow();
    head.append(el("th", "Player"), el("th", "Connection"), el("th", "Ping"));
    const body = table.createTBody();
    for (const {peer, path, ping_ms} of room.players) {
      const tr = body.insertRow();
      tr.insertCell().textContent = String(peer).padStart(2, "0");
      tr.insertCell().textContent = routes[path] ?? "Unknown";
      tr.insertCell().textContent = ping_ms == null ? "Pending" : ping_ms.toFixed(1) + " ms";
    }
    row.roster.replaceChildren(table);
  }

  function roomRow(room, before) {
    const {id} = room;
    const tr = el("tr", null, "room");
    const cells = Array.from({ length: 7 }, () => tr.insertCell());
    const detail = el("tr", null, "player-row");
    detail.hidden = true;
    detail.id = "players-" + id;
    const cell = detail.insertCell();
    cell.colSpan = cells.length;
    const roster = el("div", null, "roster");
    cell.append(roster);
    const toggle = el("button", null, "disclosure");
    toggle.setAttribute("aria-expanded", "false");
    toggle.setAttribute("aria-controls", detail.id);
    const copy = el("button", null, "room-code");
    copy.append(icon("copy"));
    copy.onclick = async () => {
      const {name} = roomById(id);
      try {
        await navigator.clipboard.writeText(name);
        notify(name + " copied.");
      } catch { notify("Could not copy. Room code is " + name + "."); }
    };
    cells[0].append(toggle, copy);
    const action = el("button", null, "action");
    action.onclick = () => confirmChange(roomById(id));
    const end = el("button", "End", "end-room");
    end.onclick = () => confirmEnd(roomById(id));
    cells[6].append(action, end);
    const password = el("button", null, "password");
    password.onclick = () => editPassword(roomById(id));
    const failures = el("small");
    failures.title = "Failed password attempts for this room";
    cells[5].append(password, failures);
    const row = { tr, cells, toggle, copy, action, end, password, failures, detail, roster };
    toggle.onclick = () => {
      const expanded = tr.classList.toggle("expanded");
      toggle.setAttribute("aria-expanded", String(expanded));
      detail.hidden = !expanded;
      if (expanded) renderPlayers(row);
      else roster.replaceChildren();
    };
    tr.onclick = event => {
      if (!event.target.closest("button")) toggle.click();
    };
    $("rows").insertBefore(tr, before);
    $("rows").insertBefore(detail, before);
    rows.set(id, row);
    return row;
  }

  function renderRooms() {
    if (!state) return;
    const query = $("search").value.trim().toLowerCase();
    const filter = $("filter").value;
    // Keep the same disclosure and controls across polls, even when filtered.
    // A reused code has a new room ID and starts with a collapsed disclosure.
    const current = new Set(state.rooms.map(r => r.id));
    for (const [id, row] of rows) {
      if (current.has(id)) continue;
      row.tr.remove();
      row.detail.remove();
      rows.delete(id);
    }
    let visible = 0, next = $("rows").firstChild;
    for (const r of state.rooms) {
      const row = rows.get(r.id) || roomRow(r, next);
      next = row.detail.nextSibling;
      row.room = r;
      const show = r.name.toLowerCase().includes(query) && (filter === "all" ||
        (filter === "online" && r.online) ||
        (filter === "reconnecting" && r.reserved) ||
        (filter === "paused" && (state.paused || r.paused)) ||
        (filter === "protected" && r.protected));
      row.tr.hidden = !show;
      row.detail.hidden = !show || !row.tr.classList.contains("expanded");
      if (!show) continue;
      visible++;
      const [, status, count, link, issued] = row.cells;
      row.toggle.textContent = r.name;
      row.toggle.setAttribute("aria-label", "Players in " + r.name);
      row.copy.title = "Copy " + r.name;
      row.copy.setAttribute("aria-label", row.copy.title);
      row.copy.disabled = r.reserved;
      const locked = state.paused || r.paused;
      status.className = r.reserved || locked ? "hold" : "online";
      status.textContent = r.reserved ? "Reconnecting" : locked ? "Paused" : "Online";
      if (r.reserved && locked) status.append(el("small", "Paused"));
      const total = playerCount(r);
      count.textContent = total == null ? "—" : fmt(total);
      if (!row.detail.hidden) renderPlayers(row);
      if (r.online) {
        const age = Math.floor(r.heartbeat_ms / 1000);
        link.replaceChildren(r.rtt_ms === null ? "Sampling" : r.rtt_ms.toFixed(1) + " ms",
          el("small", age === 0 ? "Just now" : age + " s ago"));
        link.title = "Round trip to host · Online for " + clock(r.online_s) + " · Last heartbeat " + age + " s ago";
      } else { link.textContent = "—"; link.title = "Host disconnected"; }
      issued.textContent = fmt(r.issued);
      actionButton(row.action, r.paused, r.name);
      row.action.title = "Controls admissions for this room only";
      row.end.title = "End room " + r.name;
      row.end.setAttribute("aria-label", row.end.title);
      const button = row.password;
      button.classList.toggle("protected", r.protected);
      button.replaceChildren(icon(r.protected ? "lock" : "unlocked"), r.protected ? "Protected" : "Set password");
      button.title = (r.protected ? "Change or remove" : "Set") + " password for " + r.name;
      button.setAttribute("aria-label", (r.protected ? "Change" : "Set") + " password for " + r.name);
      row.failures.hidden = !r.failed_passwords;
      if (r.failed_passwords) row.failures.textContent = fmt(r.failed_passwords) + " failed";
    }
    const {active, reserved, enabled} = state.hosting;
    $("room-summary").textContent = (visible < state.rooms.length ? fmt(visible) + " shown · " : "") +
      fmt(active) + " online · " + fmt(reserved) + " reconnecting";
    $("room-table").hidden = !state.rooms.length;
    $("no-rooms").hidden = !!visible;
    if (!visible) {
      $("empty-title").textContent = state.rooms.length ? "No matching rooms" : "No rooms yet";
      $("empty-detail").textContent = state.rooms.length ? "Try a different code or filter."
        : state.paused && !enabled ? "Resume admissions and allow new rooms to let hosts register."
        : state.paused ? "Resume admissions to allow hosts to register."
        : !enabled ? "Allow new rooms to let hosts register."
        : "When a host registers, its room code and players will appear here.";
    }
  }

  function renderEvents() {
    if (!state) return;
    const filter = $("event-filter").value;
    const list = state.events.filter(e => filter === "all" || filter === e.kind ||
      (filter === "hosts" && ["online","offline"].includes(e.kind)));
    const next = JSON.stringify(list);
    if (next === eventKey) return;
    eventKey = next;
    const items = list.map(e => {
      const item = el("li");
      const control = /password/i.test(e.message) ? (e.message.endsWith("removed") ? "unlocked" : "lock")
        : /limit|code/i.test(e.message) ? "sliders" : /ended|terminated|expired/i.test(e.message) ? "stop"
        : e.message.endsWith("resumed") ? "play" : "pause";
      const glyph = { issued:"ticket", denied:"block", control, service:"pulse" }[e.kind] || "host";
      const detail = el("span");
      const time = el("time", localTime(e.time));
      time.dateTime = new Date(e.time * 1000).toISOString();
      time.title = new Date(e.time * 1000).toLocaleString();
      detail.append(el("b", e.message), el("small", e.name || "Directory"), time);
      item.append(icon(glyph, e.kind), detail);
      return item;
    });
    $("feed").replaceChildren(...items);
    $("no-events").hidden = !!items.length;
    $("feed-count").textContent = items.length + (items.length === 1 ? " event" : " events");
  }

  // Fold adjacent two-second samples for the wider windows. Bar heights
  // represent counts for a fixed interval rather than interpolated rates.
  function chart() {
    if (!state) return;
    const canvas = $("chart"), c = canvas.getContext("2d");
    const w = canvas.clientWidth, h = canvas.clientHeight, d = window.devicePixelRatio || 1;
    if (w < 60) return;
    canvas.width = Math.round(w * d);
    canvas.height = Math.round(h * d);
    c.scale(d,d);
    const n = minutes === 1 || w < 400 ? 30 : minutes === 5 ? 50 : 60;
    const interval = minutes * 60 / n;
    const data = Array.from({length:n}, () => [0,0]);
    state.series.slice(-minutes * 60 / state.sample_s).forEach((pair,i) => {
      const bin = data[Math.floor(i * state.sample_s / interval)];
      bin[0] += pair[0]; bin[1] += pair[1];
    });
    const step = Math.max(1, Math.ceil(Math.max(...data.map(([a,b]) => a+b)) / 4));
    const left = 33, top = 11, bottom = h-27, width = w-left-1, dx = width/n;
    const dy = (bottom - top) / (step*4);
    const hover = pointer === null || pointer === undefined ? -1 : Math.floor((pointer-left)/dx);
    const style = getComputedStyle(document.body);
    const color = name => style.getPropertyValue("--" + name);
    c.font = "11px " + style.fontFamily;
    c.fillStyle = color("muted");
    c.textAlign = "right";
    for (let i=0; i<=4; i++) {
      const y = bottom-i*step*dy;
      c.fillText(String(step*i), left-10, y+4);
      c.fillStyle = color("line"); c.fillRect(left, Math.round(y),width,1); c.fillStyle=color("muted");
    }
    const tickCount = w < 400 ? 3 : minutes === 1 ? 6 : 5;
    for (let i=0; i<=tickCount; i++) {
      c.textAlign = i===0 ? "left" : i===tickCount ? "right" : "center";
      const seconds = Math.round(minutes*60*(1 - i/tickCount));
      c.fillText(!seconds ? "Now" : seconds%60 ? "-" + seconds+"s" : "-" + seconds/60+"m",
        left + width*i/tickCount,h-3);
    }
    data.forEach(([a,b],i) => {
      const x = left+i*dx, pad = dx*.14;
      if (a+b === 0) { c.fillStyle=color("line"); c.fillRect(x+pad,bottom-2,dx-2*pad,2); }
      c.fillStyle=color("issued"); c.fillRect(x+pad,bottom-a*dy,dx-2*pad,a*dy);
      c.fillStyle=color("denied"); c.fillRect(x+pad,bottom-(a+b)*dy,dx-2*pad,b*dy);
    });
    const sums = data.reduce(([a,b],[i,j]) => [a+i,b+j], [0,0]);
    canvas.setAttribute("aria-label", "Last " + minutes + " min, " + sums[0] + " issued, " + sums[1] + " denied");
    if (!sums[0] && !sums[1]) {
      c.textAlign="center"; c.fillStyle=color("muted"); c.fillText("No requests in this window",left+width/2, bottom-(bottom-top)*.43);
    }
    if (!data[hover]) return;
    const [a,b] = data[hover];
    const position = left + dx*(hover+.5);
    c.fillStyle="#25393624"; c.fillRect(left+dx*hover,top,dx,bottom-top);
    const tip = a + " issued   /   " + b + " denied";
    const size = Math.max(c.measureText(tip).width+24,130);
    const x = Math.max(0,Math.min(position-size/2,w-size));
    c.fillStyle="#192625"; c.beginPath(); c.roundRect(x,3,size,43,5); c.fill();
    c.fillStyle="white"; c.textAlign="left";
    c.fillText(localTime(state.time - (n-hover)*interval) + "   ·   " + interval + "s",x+11,19);
    c.fillText(tip,x+11,35);
  }

  function render() {
    const t = state.totals;
    $("uptime").lastElementChild.textContent = clock(state.uptime_s);
    actionButton($("global"),state.paused);
    for (const name of ["issued","denied","created"]) $(name).textContent = fmt(t[name]);
    $("counters").textContent = fmt(t.requests) + " requests   ·   " + fmt(t.registrations) +
      " host registrations   ·   " + fmt(t.refused_hosts) + " refused   ·   " + fmt(t.throttled) + " throttled" +
      "   ·   " + fmt(t.failed_passwords) + " failed password attempts";
    $("random-codes").checked = state.random_codes;
    const hint = "Next room · " + (state.random_codes ? "Random letters" : state.next_code ?? "Random letters (IMN full)");
    if ($("next-code").textContent !== hint) $("next-code").textContent = hint;
    renderLimits();
    renderHosting();
    renderRooms();
    renderEvents();
    chart();
  }

  $("filter").onchange = $("search").oninput = renderRooms;
  $("event-filter").onchange = () => { $("feed").scrollTop = 0; renderEvents(); };
  for (const button of document.querySelectorAll("[data-min]")) {
    button.onclick = () => {
      minutes = Number(button.dataset.min);
      for (const item of button.parentElement.children) item.setAttribute("aria-pressed", String(item === button));
      chart();
    };
  }
  $("chart").onpointermove = e => { pointer = e.offsetX; chart(); };
  $("chart").onpointerleave = () => { pointer = null; chart(); };
  matchMedia("(prefers-color-scheme: dark)").addEventListener("change", chart);
  new ResizeObserver(chart).observe($("chart"));
})();
