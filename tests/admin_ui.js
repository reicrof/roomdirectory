// Run with Node.js, Playwright and its Chromium browser installed.
// The admin assets run against in-memory responses, without a directory or token.
"use strict";
const assert = require("node:assert/strict");
const path = require("node:path");
const {chromium} = require("playwright");

const room = {
  id: 1, name: "IMN1", online: true, reserved: false, paused: false,
  protected: true, failed_passwords: 0, issued: 7,
  rtt_ms: 1.8, online_s: 789, heartbeat_ms: 1150,
  players: [
    {peer: 1, path: "direct", ping_ms: 3.2},
    {peer: 2, path: "punch", ping_ms: 18.6},
    {peer: 3, path: "relay", ping_ms: 44.7}
  ]
};
const state = {
  instance: "test", revision: 8, paused: false, passwords_enabled: true,
  random_codes: false, next_code: "IMN2", uptime_s: 8217, sample_s: 2,
  limits: {room_limit: 16, relay_kib_s: 512, idle_s: 90},
  hosting: {enabled: true, active: 3, reserved: 1, limit: 16},
  totals: {issued: 18, denied: 2, created: 4, requests: 20, registrations: 4,
           refused_hosts: 0, throttled: 0, failed_passwords: 0},
  rooms: [
    room,
    {...room, id: 2, name: "IMN0", online: false, reserved: true,
      protected: false, issued: 2, players: null, rtt_ms: null, online_s: null, heartbeat_ms: null},
    {...room, id: 3, name: "KTRP", rtt_ms: 5.1,
      protected: false, issued: 3, players: [{peer: 9, path: "direct", ping_ms: null}]},
    {...room, id: 35, name: "SVWH", protected: false, issued: 1,
      rtt_ms: 6.4, players: []}
  ],
  time: 1726255318,
  series: Array.from({length: 300}, (_, i) => [i % 6 === 0 ? 2 : +(i % 9 === 0), +(i % 17 === 0)]),
  events: [
    ["issued", "Ticket issued", "IMN1"], ["online", "Host online", "SVWH"],
    ["issued", "Ticket issued", "KTRP"], ["control", "Room password set", "IMN1"],
    ["online", "Host online", "IMN1"], ["service", "Directory started", ""]
  ].map(([kind, message, name], i) => ({kind, message, name, time: 1726255318 - i * 114}))
};

async function run(page) {
  const errors = [];
  page.on("pageerror", err => errors.push(err));
  let post, conflict = false;
  await page.route("**/*", route => {
    const req = route.request();
    const url = new URL(req.url());
    const asset = url.pathname === "/" ? "/index.html" : url.pathname;
    if (["/index.html", "/app.js", "/style.css"].includes(asset))
      return route.fulfill({path: path.join(__dirname, "../web", asset)});
    if (req.method() === "POST") {
      post = req.postDataJSON();
      if (conflict) return route.fulfill({status: 409});
      const entry = state.rooms.find(r => r.id === post.room);
      switch (url.pathname) {
        case "/api/codes":
          state.random_codes = post.random_codes;
          state.next_code = state.random_codes ? null : "IMN2";
          break;
        case "/api/limits":
          state.limits = {room_limit: post.room_limit, relay_kib_s: post.relay_kib_s, idle_s: post.idle_s};
          state.hosting.limit = post.room_limit;
          break;
        case "/api/password": entry.protected = post.password !== null; break;
        case "/api/hosting": state.hosting.enabled = post.enabled; break;
        case "/api/admission": (entry || state).paused = post.paused; break;
        case "/api/terminate":
          state.rooms = state.rooms.filter(r => r !== entry);
          state.hosting[entry.reserved ? "reserved" : "active"]--;
          break;
        default: return route.abort();
      }
      state.revision++;
    } else if (url.pathname !== "/api/status") return route.abort();
    return route.fulfill({json: state});
  });
  await page.goto("http://localhost/");
  await page.fill("#token", "test");
  await page.press("#token", "Enter");
  const toggle = page.getByRole("button", {name: "Players in IMN1"});
  const list = page.locator("#players-1");
  await toggle.press("Enter");
  assert.equal(await page.textContent("#count"), "4 / 16");
  assert.equal(await page.textContent("#room-summary"), "3 online · 1 reconnecting");
  assert.deepEqual(await page.locator("#room-table > thead th").allTextContents(),
    ["Code", "Status", "Players", "Host RTT", "Tickets", "Password", "Controls"]);
  await list.waitFor();
  assert.deepEqual(await list.locator("tbody td").allTextContents(),
    ["01", "Direct", "3.2 ms", "02", "UDP hole punch", "18.6 ms", "03", "Relay", "44.7 ms"]);
  assert.deepEqual(await page.locator(".room > td:nth-child(3)").allTextContents(), ["3", "—", "1", "0"]);
  room.players[0].ping_ms = 7.8;
  await page.getByText("7.8 ms", {exact:true}).waitFor();
  assert(await toggle.evaluate(button => button === document.activeElement));
  await page.fill("#search", "KTRP");
  assert(!await list.isVisible());
  await page.fill("#search", "XXX");
  assert.equal(await page.textContent("#empty-title"), "No matching rooms");
  await page.fill("#search", "");
  assert(await list.isVisible());
  await page.locator(".room").nth(2).locator("td").nth(1).click();
  assert(await page.getByText("Pending", {exact:true}).isVisible());
  await page.check("#random-codes");
  await page.getByText("Next room · Random letters").waitFor();
  assert.deepEqual(post, {instance: "test", revision: 8, random_codes: true});
  assert(await list.isVisible());
  conflict = true;
  await page.focus("#random-codes");
  await page.keyboard.press("Space");
  await page.getByText(/The directory changed/).waitFor();
  await page.waitForSelector("#random-codes:checked:enabled:focus");
  assert(await list.isVisible());
  conflict = false;
  // With no IMN numbers available the directory falls back to random letters.
  state.random_codes = false;
  room.players = null;
  room.paths = {direct: 1, punch: null, relay: 3};
  await page.getByText("Next room · Random letters (IMN full)").waitFor();
  assert.equal(await page.locator(".room > td:nth-child(3)").first().textContent(), "4");
  assert.match(await list.textContent(), /without individual player details/);
  await page.click("#edit-limits");
  await page.fill("#room-limit", "3");
  assert(!await page.locator("#limits-form").evaluate(form => form.checkValidity()));
  await page.fill("#room-limit", "17");
  assert(!await page.locator("#limits-form").evaluate(form => form.checkValidity()));
  await page.fill("#room-limit", "4");
  await page.fill("#idle-s", "45");
  await page.click("#save-limits");
  await page.getByText("Shorten the empty room timeout?").waitFor();
  await page.click("#apply");
  await page.getByText("Full", {exact:true}).waitFor();
  assert.deepEqual(post, {instance: "test", revision: 9, room_limit: 4, relay_kib_s: 512, idle_s: 45});
  assert.equal(await page.textContent("#count"), "4 / 4");

  // Reconnect holds count toward capacity and have the same controls as online rooms.
  await page.selectOption("#filter", "reconnecting");
  assert.equal(await page.locator(".room:visible").count(), 1);
  const button = name => page.getByRole("button", {name, exact:true});
  await button("Pause admissions for IMN0").click();
  await page.click("#apply");
  await button("Resume admissions for IMN0").waitFor();
  assert.deepEqual(post, {instance: "test", revision: 10, room: 2, paused: true});
  await button("Set password for IMN0").click();
  await page.fill("#password", "room password");
  await page.click("#save-password");
  await button("Change password for IMN0").click();
  assert.deepEqual(post, {instance: "test", revision: 11, room: 2, password: "room password"});
  assert.equal(await page.inputValue("#password"), "");
  await page.click("#remove-password");
  await page.click("#apply");
  await button("Set password for IMN0").waitFor();
  assert.deepEqual(post, {instance: "test", revision: 12, room: 2, password: null});
  await button("End room IMN0").click();
  await page.click("#apply");
  await page.getByText("IMN0 ended.").waitFor();
  assert.deepEqual(post, {instance: "test", revision: 13, room: 2});
  await page.selectOption("#filter", "all");
  assert.equal(await page.textContent("#count"), "3 / 4");

  // A replacement room can have the same code. Drop its predecessor's dialog and disclosure.
  await button("Change password for IMN1").click();
  await page.fill("#password", "stale password");
  room.id = 36;
  state.revision++;
  await list.waitFor({state: "hidden"});
  await page.getByText(/This room has ended/).waitFor();
  assert(!await page.isVisible("#password-dialog"));
  assert.equal(await page.inputValue("#password"), "");
  assert.equal(await toggle.getAttribute("aria-expanded"), "false");
  await page.setViewportSize({width: 320, height: 768});
  await toggle.press("Space");
  await page.locator("#players-36").waitFor();
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), 320);
  await page.getByRole("button", {name:"Change password for IMN1"}).click();
  await page.click("#cancel-password");
  assert(await page.isVisible("#players-36"));
  state.rooms = [];
  state.hosting.active = 0;
  state.revision++;
  await page.getByText("No rooms yet").waitFor();
  assert(!await page.isVisible("#room-table"));
  assert.equal(await page.textContent("#count"), "0 / 4");
  await button("Pause new rooms").click();
  await page.click("#apply");
  await button("Allow new rooms").waitFor();
  assert.deepEqual(post, {instance: "test", revision: 16, enabled: false});
  assert.match(await page.textContent("#empty-detail"), /Allow new rooms/);
  await page.click("#signout");
  assert.equal(await page.locator(".room").count(), 0);
  assert.deepEqual(errors, []);
}

(async () => {
  const browser = await chromium.launch();
  try {
    const page = await browser.newPage();
    page.setDefaultTimeout(7000);
    await run(page);
    console.log("PASS  Room disclosures, polling, filters, reused codes, controls, occupancy and phone layout");
  } finally { await browser.close(); }
})();
