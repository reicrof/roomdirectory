"use strict";
(() => {
  const $ = id => document.getElementById(id);
  const svgNS = "http://www.w3.org/2000/svg";
  const pollMs = 2000;
  let key, state, poll, session = 0, pending, request, toast;
  let minutes = 1, pointer, eventKey, rows = new Map();
  const fmt = n => n.toLocaleString();
  const clock = s => [Math.floor(s / 3600), Math.floor(s / 60) % 60, s % 60]
    .map(n => String(n).padStart(2, "0")).join(":");
  const localTime = seconds => new Date(seconds * 1000).toTimeString().slice(0, 8);
  const label = room => room.name || "Host " + room.id;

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
    key = state = pending = eventKey = pointer = null;
    $("confirm").close();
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
  async function update(change) {
    if (!key) return;
    clearTimeout(poll);
    request?.abort();
    const id = session;
    const controller = request = new AbortController();
    const timer = setTimeout(() => controller.abort(), 6000);
    const headers = { Authorization: "Bearer " + key };
    const options = { signal: controller.signal, headers, cache: "no-store", redirect: "error" };
    if (change) {
      headers["Content-Type"] = "application/json";
      options.method = "POST";
      options.body = JSON.stringify(change);
      setEnabled(false);
    }
    try {
      const response = await fetch(change ? "/api/admission" : "/api/status", options);
      if (id !== session || controller !== request) return;
      if (response.status === 401) return signOut("Check your admin token and try again.");
      if (response.status === 429) return signOut("Too many attempts. Try again in 10 seconds.");
      if (response.status === 409) {
        notify("The directory changed. Review the updated rooms and try again.");
        return update();
      }
      if (!response.ok) throw new Error("Directory request failed");
      const data = await response.json();
      if (id !== session || controller !== request) return;
      if (state && state.instance !== data.instance) {
        $("confirm").close();
        rows.clear();
        $("rows").replaceChildren();
        notify("Directory restarted. Counters and admission controls have reset.");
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
        const scope = change.room ? label(data.rooms[change.room-1]) : "Directory";
        notify(scope + (change.paused ? " admissions paused." : data.paused
          ? " will reopen with the directory." : " admissions resumed."));
      }
    } catch {
      if (id !== session || controller !== request) return;
      if (!state) return signOut("Unable to reach the directory. Check your connection.");
      $("live").classList.add("down");
      $("live").lastElementChild.textContent = "Disconnected";
      $("offline").hidden = false;
      $("mode").textContent = "Last known state";
      $("confirm").close();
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
    $("global").disabled = !enabled;
    for (const row of rows.values()) row.action.disabled = !enabled;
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

  function confirmChange(room) {
    const paused = !(room || state).paused;
    const action = paused ? "Pause" : "Resume";
    pending = { instance: state.instance, revision: state.revision, room: room?.id ?? null, paused };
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
  $("cancel").onclick = () => $("confirm").close();
  $("apply").onclick = () => {
    $("confirm").close();
    update(pending);
  };

  function actionButton(button, paused, target) {
    const action = paused ? "Resume" : "Pause";
    button.replaceChildren(icon(paused ? "play" : "pause"), action + (target ? "" : " admissions"));
    button.classList.toggle("resume", paused);
    if (target) button.setAttribute("aria-label", action + " admissions for " + target);
  }

  function roomRow(id) {
    const tr = el("tr");
    const cells = Array.from({ length: 6 }, () => tr.insertCell());
    const action = el("button", null, "action");
    action.onclick = () => confirmChange(state.rooms[id - 1]);
    cells[5].append(action);
    $("rows").append(tr);
    const row = { tr, cells, action };
    rows.set(id, row);
    return row;
  }

  function renderRooms() {
    if (!state) return;
    const query = $("search").value.trim().toLowerCase();
    const filter = $("filter").value;
    let visible = 0;
    for (const r of state.rooms) {
      const row = rows.get(r.id) || roomRow(r.id);
      const fields = [label(r), r.alias, r.host, r.port, r.mode].join(" ").toLowerCase();
      const show = fields.includes(query) && (filter === "all" ||
        (filter === "online" && r.online) || (filter === "offline" && !r.online) ||
        (filter === "paused" && (state.paused || r.paused)) ||
        (filter === "reserved" && /^IMN\d$/.test(r.name)));
      row.tr.hidden = !show;
      if (!show) continue;
      visible++;
      const [name, host, status, link, issued] = row.cells;
      if (row.name !== label(r)) {
        row.name = label(r);
        const code = el(r.name ? "button" : "strong", label(r));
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
        const kind = { pool: "On demand", named: "Named", random: "Random" }[r.mode];
        name.replaceChildren(code, el("small", r.alias ? "Alias " + r.alias : kind));
        host.replaceChildren(r.host.includes(":") ? "[" + r.host + "]" : r.host, el("span", ":" + r.port));
      }
      const locked = state.paused || r.paused;
      const badge = el("span", null, "badge" + (!r.online ? " off" : locked ? " hold" : ""));
      badge.append(el("i"), !r.online ? "Offline" : locked ? "Paused" : r.creating ? "Starting" :
        r.mode === "pool" && !r.name ? "Waiting" : "Online");
      status.replaceChildren(badge);
      if (r.online) {
        const age = Math.floor(r.heartbeat_ms / 1000);
        link.replaceChildren(r.rtt_ms === null ? "Sampling" : r.rtt_ms.toFixed(1) + " ms",
          el("small", age === 0 ? "Just now" : age + " s ago"));
        link.title = "Round trip to host · Online for " + clock(r.online_s) + " · Last heartbeat " + age + " s ago";
      } else { link.textContent = "—"; link.title = "Host disconnected"; }
      issued.textContent = fmt(r.issued);
      actionButton(row.action, r.paused, label(r));
      row.action.title = "Controls this host only";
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
      const glyph = { issued:"ticket", denied:"block", control:e.message.endsWith("resumed") ? "play" : "pause", service:"pulse" }[e.kind] || "host";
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
    $("online-count").replaceChildren(String(state.rooms.filter(r => r.online).length), el("small"," / " + state.rooms.length));
    for (const name of ["issued","denied","created"]) $(name).textContent = fmt(t[name]);
    $("counters").textContent = fmt(t.requests) + " requests   ·   " + fmt(t.registrations) +
      " host registrations   ·   " + fmt(t.refused_hosts) + " refused   ·   " + fmt(t.throttled) + " throttled";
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
