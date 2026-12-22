"use strict";
(() => {
  const $ = id => document.getElementById(id);
  const svgNS = "http://www.w3.org/2000/svg";
  const pollMs = 2000;
  const staleMessage = "The directory changed. Review the latest settings and rooms before trying again.";
  let key, state, poll, session = 0, pending, request, toast;
  let minutes = 1, pointer, eventKey, rows = new Map();
  const fmt = n => n.toLocaleString();
  const clock = s => [Math.floor(s / 3600), Math.floor(s / 60) % 60, s % 60]
    .map(n => String(n).padStart(2, "0")).join(":");
  const localTime = seconds => new Date(seconds * 1000).toTimeString().slice(0, 8);
  const label = room => room.name || "Host " + room.id;
  // IDs refer to slots. Empty player slots are omitted from the room list.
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
    $("token").value = $("search").value = "";
    $("filter").value = $("event-filter").value = "all";
    rows.clear();
    $("feed").replaceChildren();
    $("rows").replaceChildren();
    $("token").focus();
  }

  // Never cache the credential. Abort an outstanding poll before a mutation,
  // and ignore responses belonging to an earlier tab session.
  async function update(url = "/api/status", change) {
    if (!key) return;
    clearTimeout(poll);
    request?.abort();
    const id = session;
    const controller = request = new AbortController();
    const timer = setTimeout(() => controller.abort(), 6000);
    const headers = { Authorization: "Bearer " + key };
    const options = { signal: controller.signal, headers, cache: "no-store", redirect: "error" };
    const passwordChange = url === "/api/password";
    // Ending a temporary room removes it from the returned snapshot.
    const scope = change?.room == null ? "Directory" : label(roomById(change.room));
    const previousFocus = document.activeElement;
    if (change) {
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
        return update();
      }
      if (change && !response.ok && (url === "/api/limits" || url === "/api/terminate")) {
        notify(url === "/api/limits" ? "Couldn’t apply the limits. Check the values and try again."
          : "Couldn’t end " + scope + ". Check the room’s status and try again.");
        return update();
      }
      if (passwordChange && !response.ok) {
        notify(response.status === 400 ? "Password rejected. Use a new password distinct from your admin and host keys."
          : response.status === 503 ? "Directory busy. Try the password change again."
          : "Couldn’t save the password change. Check the directory’s storage.");
        return update();
      }
      if (!response.ok) throw new Error("Directory request failed");
      const data = await response.json();
      if (id !== session || controller !== request) return;
      if (state && state.instance !== data.instance) {
        closeDialogs();
        rows.clear();
        $("rows").replaceChildren();
        notify("Directory restarted. Counters, admission controls and limits have reset.");
      }
      state = data;
      $("login").hidden = true;
      $("dashboard").hidden = $("connection").hidden = false;
      $("mode").textContent = state.paused ? "Admissions paused" : "Admissions open";
      $("maintenance").hidden = !state.paused;
      $("live").classList.remove("down");
      $("live").lastElementChild.textContent = "Live";
      $("offline").hidden = true;
      render();
      setEnabled(true);
      if (change) {
        if (document.activeElement === document.body) previousFocus.focus({ preventScroll:true });
        if (url === "/api/terminate") notify(scope + " ended.");
        else if (url === "/api/limits") notify("Directory limits updated until restart.");
        else if (url === "/api/hosting") notify(change.enabled ? "Player hosting resumed." : "New player-hosted rooms paused.");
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
      $("mode").textContent = "Last known state";
      closeDialogs();
      if (passwordChange) notify("Couldn’t confirm the password change. Check the host after reconnecting.");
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
    $("global").disabled = $("hosting").disabled = $("edit-limits").disabled = !enabled;
    for (const row of rows.values()) {
      const {mode, online, reserved} = row.room;
      row.action.disabled = !enabled || (mode === "guest" && !online);
      row.end.disabled = !enabled || !(online || reserved);
      if (row.password) row.password.disabled = !enabled;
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
    $("confirm-title").textContent = action + " " + (room ? label(room) : "all admissions") + "?";
    $("confirm-message").textContent = room
      ? paused ? "Block new tickets for this host. Players already in the match can keep playing."
               : state.paused ? "This host will accept new tickets once global admissions resume."
                              : "This host will accept new tickets when online."
      : paused ? "Block new tickets and room creation across the directory. Matches already in progress will continue."
               : "Allow new tickets and room creation. Individually paused hosts will stay paused.";
    $("apply").textContent = action;
    $("confirm").showModal();
  }
  $("global").onclick = () => confirmChange(null);
  $("hosting").onclick = () => {
    const enabled = !state.guest_hosting.enabled;
    pending = { url: "/api/hosting", instance: state.instance, revision: state.revision, enabled };
    $("confirm-title").textContent = enabled ? "Allow player hosting?" : "Pause player hosting?";
    $("confirm-message").textContent = enabled
      ? "Anyone with the game can create a temporary room when admissions are open, up to the configured limit."
      : "Stop issuing new rooms to players until you resume hosting or restart the directory. Existing rooms keep their admission settings.";
    $("apply").textContent = enabled ? "Allow" : "Pause";
    $("confirm").showModal();
  };

  function confirmEnd(room) {
    pending = { url: "/api/terminate", ...target(room) };
    $("confirm-title").textContent = "End " + label(room) + "?";
    $("confirm-message").textContent = "Relay traffic for this room stops immediately. Direct connections may continue. " +
      (room.mode === "guest" ? "The host loses this room code and can’t reclaim it."
        : "Admissions stay paused until you resume them. You may need to restart the host.");
    $("apply").textContent = "End room";
    $("apply").classList.add("danger");
    $("confirm").showModal();
  }

  const relayInput = $("relay-kib-s"), idleInput = $("guest-idle-s");
  $("edit-limits").onclick = () => {
    const {relay_kib_s, guest_idle_s} = state.limits;
    pending = { url: "/api/limits", instance: state.instance, revision: state.revision, relay_kib_s, guest_idle_s };
    for (const [input, value] of [[relayInput, pending.relay_kib_s], [idleInput, pending.guest_idle_s]]) {
      input.disabled = input.parentElement.hidden = value == null;
      input.value = value ?? "";
    }
    $("limits-dialog").showModal();
  };
  $("limits-form").onsubmit = event => {
    event.preventDefault();
    const relay_kib_s = relayInput.disabled ? null : relayInput.valueAsNumber;
    const guest_idle_s = idleInput.disabled ? null : idleInput.valueAsNumber;
    const change = { ...pending, relay_kib_s, guest_idle_s };
    if (relay_kib_s === pending.relay_kib_s && guest_idle_s === pending.guest_idle_s) return closeDialogs();
    if (guest_idle_s < pending.guest_idle_s) {
      $("limits-dialog").close();
      pending = change;
      $("confirm-title").textContent = "Shorten the empty room timeout?";
      $("confirm-message").textContent = "Player-hosted rooms already empty for " + fmt(guest_idle_s) +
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
    $("password-title").textContent = $("password-scope").textContent = "";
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
    $("password-title").textContent = (room.protected ? "Change" : "Set") + " password for " + label(room);
    const scope = room.mode === "pool" ? "create or join a room on this host."
      : room.alias ? "join with " + room.name + " or its alias " + room.alias + "."
      : "join this host, even if its room code changes.";
    $("password-scope").textContent = "Players will need the password to " + scope;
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
    $("confirm-title").textContent = "Remove password for " + label(room) + "?";
    $("confirm-message").textContent = room.mode === "pool"
      ? "Players will be able to create or join a room on this host without a password."
      : "Anyone with the room code can request a ticket when admissions are open.";
    $("apply").textContent = "Remove";
    $("confirm").showModal();
  };

  function actionButton(button, paused, target) {
    const action = paused ? "Resume" : "Pause";
    button.replaceChildren(icon(paused ? "play" : "pause"), action + (target ? "" : " admissions"));
    button.classList.toggle("resume", paused);
    if (target) button.setAttribute("aria-label", action + " admissions for " + target);
  }

  const paths = Array.from(document.querySelectorAll("[data-path]"), item => ({
    key: item.dataset.path, name: item.querySelector("h3").textContent, counts: item.querySelector("p")
  }));

  function renderPaths(online) {
    const reporting = state.paths?.reporting ?? 0;
    $("reporting").textContent = online
      ? fmt(reporting) + " of " + fmt(online) + (online === 1 ? " online host reporting" : " online hosts reporting")
      : "No hosts online";
    for (const {key, counts} of paths) {
      const path = state.paths?.[key];
      if (path?.active == null) counts.textContent = reporting ? "Unsupported" : "Unknown";
      else counts.replaceChildren(el("strong", fmt(path.active)), " live");
      if (path) counts.append(" · ", fmt(path.joins), path.joins === 1 ? " join" : " joins");
    }
  }

  function renderLimits() {
    const {relay_kib_s, guest_idle_s} = state.limits ?? {};
    const summary = [];
    if (relay_kib_s != null) summary.push("Relay " + fmt(relay_kib_s) + " KiB/s");
    if (guest_idle_s != null) summary.push("Empty player-hosted rooms expire after " + fmt(guest_idle_s) + " s");
    $("limits").hidden = !summary.length;
    $("limits-summary").textContent = summary.join(" · ");
  }

  function renderHosting() {
    const hosting = state.guest_hosting;
    $("guest-hosting").hidden = $("guest-filter").hidden = !hosting?.limit;
    if (!hosting?.limit) {
      if ($("filter").value === "guest") $("filter").value = "all";
      return;
    }
    const {enabled, active, limit, reserved} = hosting;
    const status = $("hosting-status");
    status.classList.toggle("hold", !enabled || state.paused);
    status.replaceChildren(el("i"), !enabled ? "Paused" : state.paused ? "Admissions paused" : "Enabled");
    $("hosting-count").textContent = fmt(active) + " of " + fmt(limit) + " temporary rooms active" +
      (reserved ? " · " + fmt(reserved) + " held for reconnect" : "");
    const button = $("hosting");
    button.classList.toggle("resume", !enabled);
    button.replaceChildren(icon(enabled ? "pause" : "play"), enabled ? "Pause new rooms" : "Allow new rooms");
    button.setAttribute("aria-label", (enabled ? "Pause" : "Allow") + " new player-hosted rooms");
  }

  function roomRow({id, mode}) {
    const tr = el("tr");
    const cells = Array.from({ length: 7 }, () => tr.insertCell());
    const action = el("button", null, "action");
    action.onclick = () => confirmChange(roomById(id));
    const end = el("button", "End", "end-room");
    end.onclick = () => confirmEnd(roomById(id));
    cells[6].append(action, end);
    let password, failures;
    if (mode === "guest") {
      cells[5].textContent = "—";
      cells[5].title = "Passwords are available only on configured hosts";
    } else {
      password = el("button", null, "password");
      password.onclick = () => editPassword(roomById(id));
      failures = el("small");
      failures.title = "Failed password attempts on this host";
      cells[5].append(password, failures);
    }
    cells[5].hidden = !state.passwords_enabled;
    const detail = el("tr", null, "player-row");
    const cell = detail.insertCell();
    cell.colSpan = state.passwords_enabled ? 7 : 6;
    const pings = el("div", null, "pings");
    const players = el("ul");
    pings.append(el("b", "Player ping"), players);
    cell.append(pings);
    $("rows").append(tr, detail);
    const row = { tr, cells, action, end, password, failures, detail, players };
    rows.set(id, row);
    return row;
  }

  function renderPlayers(row, room, total) {
    row.detail.hidden = !total;
    if (!total) return row.players.replaceChildren();
    row.players.setAttribute("aria-label", "Player ping for " + label(room));
    const items = room.players?.map(player => {
      const item = el("li");
      const path = paths.find(p => p.key === player.path)?.name ?? "Unknown route";
      const ping = player.ping_ms == null ? el("span", "Unknown") : el("b", player.ping_ms.toFixed(1) + " ms");
      item.append(el("span", "Peer " + player.peer), el("span", path), ping);
      return item;
    });
    row.players.replaceChildren(...(items ?? [el("li", "Unavailable")]));
  }

  function renderRooms() {
    if (!state) return;
    $("password-hint").hidden = state.passwords_enabled;
    $("password-header").hidden = $("protected-filter").hidden = !state.passwords_enabled;
    if (!state.passwords_enabled && $("filter").value === "protected") $("filter").value = "all";
    const query = $("search").value.trim().toLowerCase();
    const filter = $("filter").value;
    const present = new Set(state.rooms.map(r => r.id));
    for (const [id, row] of rows) {
      if (present.has(id)) continue;
      row.tr.remove();
      row.detail.remove();
      rows.delete(id);
    }
    let visible = 0;
    for (const r of state.rooms) {
      const row = rows.get(r.id) || roomRow(r);
      row.room = r;
      const fields = [label(r), r.alias, r.host, r.port, r.mode].join(" ").toLowerCase();
      const show = fields.includes(query) && (filter === "all" ||
        (filter === "online" && r.online) || (filter === "offline" && !r.online) ||
        (filter === "paused" && (state.paused || r.paused)) ||
        (filter === "protected" && r.protected) ||
        (filter === "guest" && r.mode === "guest") ||
        (filter === "reserved" && /^IMN\d$/.test(r.name)));
      row.tr.hidden = row.detail.hidden = !show;
      if (!show) continue;
      visible++;
      const [name, host, status, link, issued] = row.cells;
      if (row.name !== label(r)) {
        row.name = label(r);
        const code = el(r.name ? "button" : "strong", label(r));
        row.code = r.name ? code : null;
        if (r.name) {
          code.className = "room-code";
          code.title = "Copy " + r.name;
          code.append(icon("copy"));
          code.onclick = async () => {
            try {
              await navigator.clipboard.writeText(r.name);
              notify(r.name + " copied.");
            } catch { notify("Could not copy. Room code is " + r.name + "."); }
          };
        }
        const kind = { guest: "Temporary", pool: "On demand", named: "Named", random: "Random" }[r.mode];
        name.replaceChildren(code, el("small", r.alias ? "Alias " + r.alias : kind));
        if (r.mode === "guest") host.textContent = "Player";
        else host.replaceChildren(r.host.includes(":") ? "[" + r.host + "]" : r.host, el("span", ":" + r.port));
      }
      if (row.code) row.code.disabled = r.mode === "guest" && !r.online;
      const locked = state.paused || r.paused;
      const badge = el("span", null, "badge" + (!r.online ? " off" : locked ? " hold" : ""));
      badge.append(el("i"), r.reserved ? "Reconnecting" : !r.online ? "Offline" : locked ? "Paused" : r.creating ? "Starting" :
        r.mode === "pool" && !r.name ? "Waiting" : "Online");
      status.replaceChildren(badge);
      let total = 0;
      if (r.online) {
        if (r.paths) {
          const supported = paths.filter(p => r.paths[p.key] != null);
          total = supported.reduce((sum, p) => sum + r.paths[p.key], 0);
          if (r.empty_s == null) {
            const clients = el("small", fmt(total) + (total === 1 ? " client" : " clients"));
            clients.title = supported.map(p => p.name + " " + fmt(r.paths[p.key])).join(" · ");
            status.append(clients);
          }
        }
        const age = Math.floor(r.heartbeat_ms / 1000);
        link.replaceChildren(r.rtt_ms === null ? "Sampling" : r.rtt_ms.toFixed(1) + " ms",
          el("small", age === 0 ? "Just now" : age + " s ago"));
        link.title = "Round trip to host · Online for " + clock(r.online_s) + " · Last heartbeat " + age + " s ago";
      } else { link.textContent = "—"; link.title = "Host disconnected"; }
      if (r.empty_s != null) status.append(el("small", "Empty " + fmt(r.empty_s) + " s"));
      renderPlayers(row, r, total);
      issued.textContent = fmt(r.issued);
      actionButton(row.action, r.paused, label(r));
      row.action.title = r.reserved ? "Waiting for the host to reconnect" : "Controls this host only";
      row.end.title = "End room " + label(r);
      row.end.setAttribute("aria-label", row.end.title);
      const button = row.password;
      if (!button) continue;
      button.classList.toggle("protected", r.protected);
      button.replaceChildren(icon(r.protected ? "lock" : "unlocked"), r.protected ? "Protected" : "Set password");
      button.title = (r.protected ? "Change or remove" : "Set") + " password for " + label(r);
      button.setAttribute("aria-label", (r.protected ? "Change" : "Set") + " password for " + label(r));
      row.failures.hidden = !r.failed_passwords;
      if (r.failed_passwords) row.failures.textContent = fmt(r.failed_passwords) + " failed";
    }
    $("count").textContent = visible === state.rooms.length ? visible : visible + " / " + state.rooms.length;
    $("no-rooms").hidden = !!visible;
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
        : /limit/i.test(e.message) ? "sliders" : /ended|terminated|expired/i.test(e.message) ? "stop"
        : e.message.endsWith("resumed") ? "play" : "pause";
      const glyph = { issued:"ticket", denied:"block", control, service:"pulse" }[e.kind] || "host";
      const detail = el("span");
      const time = el("time", localTime(e.time));
      time.dateTime = new Date(e.time * 1000).toISOString();
      time.title = new Date(e.time * 1000).toLocaleString();
      detail.append(el("b", e.message), el("small", e.name || (e.room ? "Host " + e.room : "Directory")), time);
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
    c.font = "11px " + getComputedStyle(document.body).fontFamily;
    c.fillStyle = "#6b7c78";
    c.textAlign = "right";
    for (let i=0; i<=4; i++) {
      const y = bottom-i*step*dy;
      c.fillText(String(step*i), left-10, y+4);
      c.fillStyle = "#e7edeb"; c.fillRect(left, Math.round(y),width,1); c.fillStyle="#6b7c78";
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
      if (a+b === 0) { c.fillStyle="#d7e6e1"; c.fillRect(x+pad,bottom-2,dx-2*pad,2); }
      c.fillStyle="#119579"; c.fillRect(x+pad,bottom-a*dy,dx-2*pad,a*dy);
      c.fillStyle="#e08145"; c.fillRect(x+pad,bottom-(a+b)*dy,dx-2*pad,b*dy);
    });
    const sums = data.reduce(([a,b],[i,j]) => [a+i,b+j], [0,0]);
    canvas.setAttribute("aria-label", "Last " + minutes + " min, " + sums[0] + " issued, " + sums[1] + " denied");
    if (!sums[0] && !sums[1]) {
      c.textAlign="center"; c.fillStyle="#607571"; c.fillText("No requests in this window",left+width/2, bottom-(bottom-top)*.43);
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
    const online = state.rooms.filter(r => r.online).length;
    $("online-count").replaceChildren(String(online), el("small"," / " + state.rooms.length));
    for (const name of ["issued","denied","created"]) $(name).textContent = fmt(t[name]);
    $("counters").textContent = fmt(t.requests) + " requests   ·   " + fmt(t.registrations) +
      " host registrations   ·   " + fmt(t.refused_hosts) + " refused   ·   " + fmt(t.throttled) + " throttled" +
      (state.passwords_enabled ? "   ·   " + fmt(t.failed_passwords) + " failed password attempts" : "");
    renderPaths(online);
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
  new ResizeObserver(chart).observe($("chart"));
})();
