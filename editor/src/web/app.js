"use strict";

// The server draws; this says what it wants to see, and only when there is something new to see. Pictures come over a
// WebSocket: video while the view moves, a sharp one when it stops.
const $ = (id) => document.getElementById(id);
const canvas = $("canvas");
const STORE = "abm-token";

// After the last movement the sharp picture follows.
const SETTLE_MS = 300;
// Between two pictures that only others' changes ask for: of the map, and of what one agent sees.
const LIVE_MS = 10000;
// Who did nothing for this long does not get those any more.
const AWAY_MS = 5 * 60000;
const STATE_MS = 3000;
// A tab that was left open stops asking at all.
const GONE_MS = 30 * 60000;
// So many pictures may be on their way: a far server needs more for a smooth view, a slow line gets no queue.
const AHEAD = 8;
// What the encoder of the server makes at most: constrained baseline, 1600 x 900 at 60 a second.
const VIDEO = { codec: "avc1.42C02A", optimizeForLatency: true };
// How the server ends the pictures.
const NO_TOKEN = 4001;
const TOO_MANY = 4002;

// As in the window.
const CAPTION = 56;
const GAP = 16;
const FOV = Math.PI / 3;
const LABEL = "rgb(255, 140, 13)";

let token = null;
let session = 0;
let timers = [];
let mode = "map";
const keys = new Set();
const shown = { roads: false, agents: true, edits: true, labels: false, collision: false, live: true };

// Either an eye with yaw and pitch, or a map view from above.
let eye = [0, 0, 50];
let yaw = 0;
let pitch = 0;
let flat = null;
let speed = 30;
let follow = null;
let followed = "";
// The agent last flown to: another click on it follows it.
let flown = null;
let speedShown = 0;

let dirty = false;
let sharp = false;
let retryAt = 0;
let scheduled = false;
let socket = null;
let ready = false;
let decoder = null;
// Numbers of the last picture that was asked, that the server answered, and that is on the screen.
let asked = 0;
let answered = 0;
let painted = 0;
// What was asked with those that are not on the screen yet.
const views = new Map();
let lastMove = 0;
let lastUser = 0;
let lastLive = 0;
let lastStep = 0;
let shownRev = null;
// Which pictures of agents there were when the outlines of their views were last drawn.
let shownViews = "";
let picture = null;
// Where the picture on the screen was taken from: names belong to that, not to where one is by now.
let taken = null;

let agents = [];
let places = [];
const thumbs = new Map();
const cards = { cards: new Map(), tiles: new Map() };
let fetching = false;

let visitBytes = 0;
let problem = "";
// The problem the person has closed the notice of.
let dismissed = "";
// The problem is one that an answer of the server ends.
let lost = false;

function element(tag, className, text) {
  const e = document.createElement(tag);
  if (className) e.className = className;
  if (text !== undefined) e.textContent = text;
  return e;
}

function setIcon(e, file) {
  const url = `url("web/icons/${file}")`;
  if (e.dataset.file === file) return;
  e.dataset.file = file;
  e.style.maskImage = url;
}

function icon(file) {
  const e = element("i", "icon");
  setIcon(e, file);
  return e;
}

function press(button, on) {
  button.setAttribute("aria-pressed", on);
}

// ---- The camera

function moved() {
  follow = flown = null;
  dirty = true;
  lastMove = lastUser = performance.now();
  wake();
}

// For jumps and switches: one sharp picture at once.
function changed() {
  dirty = true;
  lastMove = 0;
  wake();
}

function direction(c = { yaw, pitch }) {
  return [Math.cos(c.yaw) * Math.cos(c.pitch), Math.sin(c.yaw) * Math.cos(c.pitch), Math.sin(c.pitch)];
}

function setView(view) {
  if (view.above) {
    const [x, y, size] = view.above;
    flat = { x, y, size };
  } else {
    flat = null;
    eye = [...view.eye];
    const d = view.at.map((v, i) => v - view.eye[i]);
    yaw = Math.atan2(d[1], d[0]);
    pitch = Math.min(Math.max(Math.atan2(d[2], Math.hypot(d[0], d[1])), -1.54), 1.54);
  }
  press($("persp"), flat === null);
  press($("above"), flat !== null);
  press($("above-small"), flat !== null);
  help();
  changed();
}

function flyTo(agent) {
  follow = null;
  const { view, focus } = agent;
  if (flat && focus) setView({ above: [focus[0], focus[1], flat.size] });
  else if (view?.above) setView(view);
  else if (view) {
    // A little behind, so that the outline of its view is in sight.
    setView(view);
    const d = direction();
    eye = eye.map((v, i) => v - d[i] * 9 + (i === 2 ? 3 : 0));
  } else if (focus) setView({ eye: [focus[0] - 20, focus[1] - 30, focus[2] + 22], at: focus });
  showAgents();
}

// A click on a card: fly there, another one follows, a third one stops.
function visit(agent) {
  if (follow === agent.name) follow = flown = null;
  else if (flown === agent.name) return setFollow(agent.name);
  else {
    flyTo(agent);
    flown = agent.name;
  }
  showAgents();
}

function goTo(place) {
  const [x, y, z] = place.at;
  const back = Math.min(Math.max(place.size, 40), 600);
  follow = flown = null;
  if (flat) setView({ above: [x, y, back * 1.5] });
  else setView({ eye: [x - back * 0.5, y - back * 0.75, z + back * 0.5], at: [x, y, z] });
  setMode("map");
}

function toggleAbove() {
  follow = flown = null;
  if (flat) return setView({ eye: [flat.x, flat.y - 80, 60], at: [flat.x, flat.y, 0] });
  // The place in the middle of the view, or a little ahead when one looks up.
  const d = direction();
  const reach = d[2] < -0.05 ? Math.min(Math.max(-eye[2] / d[2], 0), 500) : 50;
  setView({ above: [eye[0] + d[0] * reach, eye[1] + d[1] * reach, 300] });
}

function help() {
  const text = flat
    ? `Drag to move · scroll to zoom · ${flat.size.toFixed(0)} m high`
    : `Drag to look · WASD, Q and E to fly · Shift faster · scroll: ${speed.toFixed(0)} m/s · at (${eye.map((v) => v.toFixed(0)).join(", ")})`;
  $("help").textContent = text;
  $("controls").title = text;
}

function showSpeed() {
  $("speed").textContent = `${speed.toFixed(0)} m/s`;
  $("speed").hidden = false;
  clearTimeout(speedShown);
  speedShown = setTimeout(() => ($("speed").hidden = true), 1500);
}

// Pixel and depth of a place in the picture on the screen; behind the camera, a point far out on the side to turn to.
function project(p, w, h) {
  if (taken.flat) {
    const scale = h / taken.flat.size;
    return { x: w / 2 + (p[0] - taken.flat.x) * scale, y: h / 2 - (p[1] - taken.flat.y) * scale, depth: 1 };
  }
  const f = direction(taken);
  const right = [Math.sin(taken.yaw), -Math.cos(taken.yaw), 0];
  const up = [right[1] * f[2], -right[0] * f[2], right[0] * f[1] - right[1] * f[0]];
  const d = p.map((v, i) => v - taken.eye[i]);
  const dot = (a) => a[0] * d[0] + a[1] * d[1] + a[2] * d[2];
  const depth = dot(f);
  const scale = depth > 0.08 ? h / 2 / Math.tan(FOV / 2) / depth : 1e4;
  return { x: w / 2 + dot(right) * scale, y: h / 2 - dot(up) * scale, depth };
}

function chip(text, color, x, y, outside) {
  const e = element("div", outside ? "chip outside" : "chip");
  e.append(element("span", "", text));
  e.style.left = `${x}px`;
  e.style.top = `${y}px`;
  e.style.borderColor = color;
  return e;
}

function showChips() {
  const all = [];
  const [w, h] = [canvas.clientWidth, canvas.clientHeight];
  if (taken && shown.labels) {
    const found = places
      .map((p) => ({ name: p.name, ...project([p.at[0], p.at[1], p.at[2] + 2], w, h) }))
      .filter((p) => p.depth > 0.08 && p.depth < 800 && p.x > 0 && p.y > 0 && p.x < w && p.y < h)
      .sort((a, b) => a.depth - b.depth);
    const kept = [];
    for (const p of found) {
      if (kept.length === 60) break;
      const free = (o) => Math.abs(o.x - p.x) > (o.name.length + p.name.length) * 4 + 8 || Math.abs(o.y - p.y) > 18;
      if (kept.every(free)) kept.push(p);
    }
    for (const p of kept) {
      all.push(chip(p.name, LABEL, Math.max(p.x - p.name.length * 3.5 - 8, 0), Math.max(p.y - 9, 0)));
    }
  }
  if (taken && shown.agents) {
    // On a phone the cards and the arrow buttons lie over the bottom of the picture.
    const under = matchMedia("(max-width: 760px)").matches ? 116 : 0;
    for (const a of agents) {
      const place = a.view?.eye || a.focus;
      if (!place || a.name === follow) continue;
      const { x, y, depth } = project(place, w, h);
      const inside = depth > 0.08 && x > 4 && y > 4 && x < w - 4 && y < h - 4;
      const left = Math.min(Math.max(x, 8), Math.max(w - 180, 8));
      const top = Math.min(Math.max(y - 30, 8), Math.max(h - 34 - under, 8));
      all.push(chip(`${a.name}: ${a.edits ? a.purpose : a.doing}`, `rgb(${a.color})`, left, top, !inside));
    }
  }
  $("chips").replaceChildren(...all);
}

// ---- Talking to the server

function status() {
  $("usage").textContent = `${(visitBytes / 1e6).toFixed(1)} MB this visit`;
  if (!problem) dismissed = "";
  if ($("status").textContent !== problem) $("status").textContent = problem;
  $("notice").hidden = !problem || problem === dismissed;
}

function notice(text) {
  problem = text;
  status();
}

function failed(e) {
  notice(explain(e));
  lost = true;
}

function explain(e) {
  return e instanceof TypeError ? "Cannot reach the server. Is the project still open?" : e.message;
}

async function ask(path, body) {
  const mine = session;
  const options = { headers: { Authorization: `Bearer ${token}` }, cache: "no-store" };
  if (body) Object.assign(options, { method: "POST", body: JSON.stringify(body) });
  const answer = await fetch(path, options);
  if (answer.status === 401) {
    if (mine === session) logout("That token does not fit (any more).");
    throw new Error("token");
  }
  return answer;
}

async function json(path) {
  const answer = await ask(path);
  const text = await answer.text();
  if (!answer.ok) throw new Error(text);
  visitBytes += text.length;
  return JSON.parse(text);
}

// The picture in an answer, or null when the server asks to wait.
async function bitmap(answer) {
  if (answer.status === 429) {
    const { wait_ms } = await answer.json();
    return { wait: wait_ms };
  }
  if (!answer.ok) throw new Error(await answer.text());
  const blob = await answer.blob();
  visitBytes += blob.size;
  notice("");
  return { image: await createImageBitmap(blob) };
}

function draw() {
  if (picture) canvas.getContext("2d").drawImage(picture, 0, 0, canvas.width, canvas.height);
  showChips();
}

function resize() {
  const ratio = window.devicePixelRatio || 1;
  const [w, h] = [Math.round(canvas.clientWidth * ratio), Math.round(canvas.clientHeight * ratio)];
  if (!w || !h || (canvas.width === w && canvas.height === h)) return;
  canvas.width = w;
  canvas.height = h;
  draw();
  changed();
}

function viewsNow() {
  return agents.map((a) => `${a.name} ${a.seen}`).join();
}

const plays =
  "VideoDecoder" in window
    ? VideoDecoder.isConfigSupported(VIDEO).then((r) => r.supported, () => false)
    : Promise.resolve(false);

function hangUp() {
  const [s, d] = [socket, decoder];
  socket = decoder = null;
  ready = false;
  s?.close();
  if (d && d.state !== "closed") d.close();
  views.clear();
  answered = asked;
}

// What was on its way is lost: ask again, in a while.
function broken(wait) {
  const waiting = asked > answered || views.size > 0;
  hangUp();
  if (!waiting) return;
  dirty = true;
  retryAt = performance.now() + wait;
  wake();
}

function connect() {
  const s = (socket = new WebSocket(new URL("web/live", location.href).href.replace(/^http/, "ws")));
  s.binaryType = "arraybuffer";
  s.onopen = async () => {
    const video = await plays;
    if (s !== socket) return;
    s.send(JSON.stringify({ token, video }));
    ready = true;
    wake();
  };
  s.onmessage = ({ data }) => {
    if (s !== socket) return;
    if (typeof data === "string") return refusal(JSON.parse(data));
    visitBytes += data.byteLength;
    const head = new DataView(data);
    const [kind, id] = [head.getUint8(0), head.getUint32(1, true)];
    answered = id;
    if (views.has(id)) views.get(id).rev = Number(head.getBigUint64(5, true));
    const content = new Uint8Array(data, 13);
    if (kind === 2) {
      createImageBitmap(new Blob([content])).then((image) => show(id, image), () => s === socket && broken(1000));
    } else {
      decode(id, kind === 0, content);
    }
    if (problem) notice("");
    wake();
  };
  s.onclose = ({ code, reason }) => {
    if (s !== socket) return;
    if (code === NO_TOKEN) return logout("That token does not fit (any more).");
    if (!ready || code === TOO_MANY) {
      dirty = true;
      failed(code === TOO_MANY ? new Error(`There are ${reason}.`) : new TypeError());
      retryAt = performance.now() + 5000;
      hangUp();
      wake();
    } else broken(1000);
  };
}

function refusal({ id, error }) {
  answered = id;
  views.clear();
  dirty = true;
  failed(new Error(error));
  retryAt = performance.now() + 3000;
  wake();
}

function decode(id, whole, data) {
  if (decoder?.state === "closed") return broken(0);
  if (!decoder) {
    if (!whole) return broken(0);
    const d = (decoder = new VideoDecoder({
      output: (image) => (d === decoder ? show(image.timestamp, image) : image.close()),
      // Browsers also take the decoder away from a page that rests; the next connection starts a new video.
      error: () => d === decoder && broken(0),
    }));
    d.configure(VIDEO);
  }
  decoder.decode(new EncodedVideoChunk({ type: whole ? "key" : "delta", timestamp: id, data }));
}

function show(id, image) {
  const view = views.get(id);
  if (!view || id <= painted) return image.close();
  for (const known of views.keys()) if (known <= id) views.delete(known);
  painted = id;
  picture?.close();
  picture = image;
  taken = view.from;
  sharp = view.still;
  shownRev = view.rev;
  draw();
  status();
}

function request(still) {
  if (!socket) connect();
  if (!ready) return;
  const { roads, labels, edits, collision } = shown;
  const wanted = { id: ++asked, width: canvas.width, height: canvas.height, still, roads, labels, edits, collision, agents: shown.agents };
  const from = { eye: [...eye], yaw, pitch, flat: flat && { ...flat } };
  if (flat) {
    wanted.above = [flat.x, flat.y, flat.size];
  } else {
    wanted.eye = eye;
    wanted.at = direction().map((v, i) => eye[i] + v * 10);
  }
  dirty = false;
  shownViews = viewsNow();
  views.set(asked, { from, still, rev: null });
  socket.send(JSON.stringify(wanted));
}

function fly(seconds) {
  if (!keys.size) return;
  const held = (k) => (keys.has(k) ? 1 : 0);
  const ahead = held("w") - held("s");
  const side = held("d") - held("a");
  const rise = held("e") - held("q");
  const by = seconds * (keys.has("shift") ? 4 : 1);
  if (!ahead && !side && (flat || !rise)) return;
  if (flat) {
    flat.x += side * flat.size * 0.6 * by;
    flat.y += ahead * flat.size * 0.6 * by;
  } else {
    const d = direction();
    const right = [Math.sin(yaw), -Math.cos(yaw), 0];
    eye = eye.map((v, i) => v + (d[i] * ahead + right[i] * side + (i === 2 ? rise : 0)) * speed * by);
  }
  moved();
  help();
}

// Runs with the screen, for as long as something moves or is still to come.
function wake() {
  if (scheduled || !token) return;
  scheduled = true;
  lastStep = performance.now();
  requestAnimationFrame(step);
}

function step() {
  scheduled = false;
  if (!token || mode !== "map" || document.hidden) return;
  const now = performance.now();
  fly(Math.min((now - lastStep) / 1000, 0.1));
  const moving = now - lastMove < SETTLE_MS;
  if (now >= retryAt && asked - answered < AHEAD) {
    if (dirty) request(!moving);
    else if (!moving && !sharp && !views.size) request(true);
  }
  if (keys.size || dirty || !sharp || views.size) wake();
}

// ---- Agents

// Width and height of a tile, so that `n` of them fill `w` by `h` with the largest pictures.
function tileSize(n, w, h) {
  // On a phone one under the other, as wide as the screen.
  if (w < 500) return [w - 2 * GAP, Math.round(((w - 2 * GAP) * 9) / 16) + CAPTION];
  const seen = ([wide, high]) => Math.min(high, (wide * 9) / 16);
  let best = [0, 0];
  for (let columns = 1; columns <= n; columns++) {
    const rows = Math.ceil(n / columns);
    const room = [(w - GAP * (columns + 1)) / columns, (h - GAP * (rows + 1)) / rows - CAPTION];
    if (seen(room) >= seen(best)) best = room;
  }
  // Below this nothing can be seen any more; the view scrolls instead.
  if (seen(best) < 135) return [240, 135 + CAPTION];
  const high = Math.min(best[1], best[0] * 0.75);
  return [Math.floor(Math.min(best[0], high * 2)), Math.floor(high + CAPTION)];
}

function newCard(name, tile) {
  const agent = () => agents.find((a) => a.name === name);
  const c = { root: element("div", "card"), canvas: element("canvas"), dot: element("span", "dot") };
  c.name = element("span", "name", name);
  c.purpose = element("div", "purpose");
  c.root.tabIndex = 0;
  const [about, text] = [element("div", "about"), element("div", "text")];
  if (tile) {
    c.sign = icon("eye.svg");
    c.doing = element("span");
    c.activity = element("div", "activity");
    c.activity.append(c.sign, c.doing);
    text.append(c.name, c.purpose);
    about.append(c.dot, text, c.activity);
    c.none = element("span", "", "Has not looked at the map yet");
    const box = element("div", "picture");
    box.append(c.canvas, c.none);
    c.root.append(box, about);
  } else {
    c.ago = element("span", "ago");
    const line = element("div", "line");
    line.append(c.dot, c.name, c.ago);
    text.append(line, c.purpose);
    about.append(text);
    c.root.append(c.canvas, about);
  }
  const open = () => {
    if (!tile) return agent() && visit(agent());
    setMode("map");
    setFollow(name);
  };
  c.root.addEventListener("click", open);
  c.root.addEventListener("keydown", (e) => {
    if (e.key === "Enter" && e.target === c.root) open();
  });
  return c;
}

function setFollow(name) {
  follow = flown = name;
  followed = "";
  keepUp();
  showAgents();
}

// Takes the view of the agent that is followed, when it has another one.
function keepUp() {
  const view = agents.find((a) => a.name === follow)?.view;
  const now = JSON.stringify(view);
  if (!view || now === followed) return;
  followed = now;
  setView(view);
}

function showAgents() {
  for (const e of document.querySelectorAll(".nobody")) e.hidden = agents.length > 0;
  $("count").textContent = agents.length === 1 ? "1 agent" : agents.length ? `${agents.length} agents` : "Agents";
  const list = mode === "agents" ? "tiles" : "cards";
  const tile = list === "tiles";
  const known = cards[list];
  for (const [name, c] of known) {
    if (agents.some((a) => a.name === name)) continue;
    c.root.remove();
    known.delete(name);
  }
  const area = $("mode-agents");
  const [w, h] = tile ? tileSize(agents.length, area.clientWidth, area.clientHeight) : [0, 0];
  const preview = Math.min(Math.max(396 / Math.max(agents.length, 1), 56), 132);
  agents.forEach((a, i) => {
    let c = known.get(a.name);
    if (!c) known.set(a.name, (c = newCard(a.name, tile)));
    if ($(list).children[i] !== c.root) $(list).insertBefore(c.root, $(list).children[i] || null);
    const color = `rgb(${a.color})`;
    c.dot.style.background = color;
    c.root.style.borderColor = (tile ? a.ago < 15 : follow === a.name) ? color : "";
    c.purpose.textContent = a.purpose;
    const ago = a.ago < 10 ? "now" : a.ago < 60 ? `${a.ago} s` : `${Math.floor(a.ago / 60)} min`;
    c.root.title = `${a.sign}; ${a.edits} edits in total. ${tile ? "Click to follow." : "Click to fly there, again to follow."}`;
    if (tile) {
      setIcon(c.sign, a.icon);
      c.doing.textContent = `${a.sign} · ${ago}`;
    } else {
      c.ago.textContent = ago;
      c.canvas.style.borderBottomColor = color;
    }
    const thumb = a.seen !== null && thumbs.get(a.name);
    c.canvas.hidden = !thumb;
    if (tile) {
      c.root.style.width = `${w}px`;
      c.root.style.height = `${h}px`;
      c.none.hidden = Boolean(thumb);
    } else {
      c.canvas.style.height = `${preview}px`;
    }
    if (thumb && c.drawn !== thumb.image) {
      c.drawn = thumb.image;
      c.canvas.width = thumb.image.width;
      c.canvas.height = thumb.image.height;
      c.canvas.getContext("2d").drawImage(thumb.image, 0, 0);
    }
  });
  showChips();
}

// New pictures of what agents see: one after the other, and none of an agent too soon after the one before.
async function fetchSeen() {
  const now = performance.now();
  if (fetching || now - lastUser > AWAY_MS || now < retryAt) return;
  // On a small screen there are no cards beside the map.
  if (mode === "map" ? !$("cards").clientWidth : mode !== "agents") return;
  const mine = session;
  const wide = mode === "agents" ? tileSize(agents.length, $("mode-agents").clientWidth, $("mode-agents").clientHeight)[0] : 0;
  const width = wide * (window.devicePixelRatio || 1) > 320 ? 640 : 320;
  fetching = true;
  try {
    for (const a of agents) {
      const had = thumbs.get(a.name);
      const fresh = had && (!shown.live || had.seen === a.seen || now - had.at < LIVE_MS);
      if (a.seen === null || (fresh && had.width >= width)) continue;
      const answer = await ask("web/seen", { agent: a.name, width });
      if (answer.status === 404) continue;
      const { image, wait } = await bitmap(answer);
      if (mine !== session || wait !== undefined) return;
      thumbs.set(a.name, { image, seen: a.seen, width, at: now });
      showAgents();
    }
  } catch (e) {
    if (mine === session) failed(e);
  } finally {
    if (mine === session) fetching = false;
  }
}

async function poll() {
  const mine = session;
  const state = await json("web/state");
  if (mine !== session) return state;
  $("title").textContent = state.project;
  $("user").textContent = state.user;
  if (lost) problem = "";
  lost = false;
  status();
  agents = state.agents;
  for (const name of thumbs.keys()) if (!agents.some((a) => a.name === name)) thumbs.delete(name);
  if (follow) keepUp();
  showAgents();
  fetchSeen();
  const now = performance.now();
  const behind = shownRev !== null && (state.rev !== shownRev || (shown.agents && viewsNow() !== shownViews));
  if (behind && shown.live && now - lastLive > LIVE_MS && now - lastUser < AWAY_MS) {
    lastLive = now;
    dirty = true;
    wake();
  }
  return state;
}

// ---- Places and changes

function row(title, details, go) {
  const e = element(go ? "button" : "div", "row");
  e.append(element("span", "", title), ...details.map((d) => element("small", "", d)));
  if (go) e.addEventListener("click", go);
  return e;
}

function since(seconds) {
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes} min ago`;
  if (minutes < 1440) return `${Math.floor(minutes / 60)} h ago`;
  return `${Math.floor(minutes / 1440)} days ago`;
}

function showPlaces() {
  const wanted = $("search").value.trim().toLowerCase();
  const found = places.filter((p) => p.name.toLowerCase().includes(wanted));
  const rows = found.slice(0, 200).map((p) => row(p.name, [`${Math.max(p.size, 1).toFixed(0)} m`], () => goTo(p)));
  if (found.length > 200) rows.push(element("p", "note", `${found.length - 200} more: search for them.`));
  if (!found.length) rows.push(element("p", "note", places.length ? "None has that name." : "There are none yet."));
  $("place-list").replaceChildren(...rows);
}

async function loadPlaces() {
  const mine = session;
  const data = await json("web/places");
  if (mine !== session) return;
  places = data.labels.sort((a, b) => a.name.localeCompare(b.name));
  showPlaces();
  const rows = data.changes.map((c) => row(c.why || c.what, [c.by, c.what, since(c.ago)]));
  if (!rows.length) rows.push(element("p", "note", "There are none yet."));
  $("change-list").replaceChildren(...rows);
  showChips();
}

// ---- Coming, going and switching

// The lists that open over the page, by the button of each. One at a time.
const POPUPS = { "menu-button": "menu", layers: "toggles", controls: "help" };
const SHOWN_WITH_TOKEN = ["view", "logout", "logout-small", "modes", "who", "view-only", "toolbar"];

function popup(open) {
  for (const [button, list] of Object.entries(POPUPS)) {
    $(list).hidden = list !== open;
    $(button).setAttribute("aria-expanded", list === open);
  }
}

function setMode(to) {
  mode = to;
  keys.clear();
  for (const b of document.querySelectorAll("#modes button")) press(b, b.dataset.mode === to);
  for (const s of document.querySelectorAll("#view > section")) s.hidden = s.id !== `mode-${to}`;
  popup(null);
  if (to === "map") resize();
  wake();
  if (to === "places" || to === "changes") loadPlaces().catch((e) => failed(e));
  showAgents();
  fetchSeen();
}

async function start(given) {
  token = given;
  session += 1;
  const mine = session;
  const state = await poll();
  if (mine !== session) return;
  $("login").hidden = true;
  for (const id of SHOWN_WITH_TOKEN) $(id).hidden = false;
  $("menu-button").disabled = false;
  for (const id of Object.keys(shown)) press($(id), shown[id]);
  lastUser = performance.now();
  setMode("map");
  setView(state.start);
  timers = [
    setInterval(() => {
      if (document.hidden || performance.now() - lastUser > GONE_MS) return;
      poll().catch((e) => token && failed(e));
    }, STATE_MS),
  ];
  loadPlaces().catch((e) => failed(e));
}

function logout(why) {
  timers.forEach(clearInterval);
  timers = [];
  session += 1;
  token = follow = flown = shownRev = taken = null;
  hangUp();
  dirty = sharp = fetching = false;
  retryAt = visitBytes = 0;
  problem = "";
  status();
  popup(null);
  keys.clear();
  picture?.close();
  picture = null;
  canvas.width = canvas.height = 0;
  agents = [];
  places = [];
  thumbs.clear();
  for (const list of Object.keys(cards)) {
    cards[list].clear();
    $(list).replaceChildren();
  }
  for (const list of ["chips", "place-list", "change-list"]) $(list).replaceChildren();
  $("search").value = "";
  localStorage.removeItem(STORE);
  sessionStorage.removeItem(STORE);
  for (const id of SHOWN_WITH_TOKEN) $(id).hidden = true;
  $("menu-button").disabled = true;
  $("title").textContent = "Groningen Map Editor";
  $("login").hidden = false;
  $("login-error").textContent = why || "";
}

for (const b of document.querySelectorAll("button[data-icon]")) b.prepend(icon(`${b.dataset.icon}.svg`));
for (const b of document.querySelectorAll("#modes button")) b.addEventListener("click", () => setMode(b.dataset.mode));
for (const [button, list] of Object.entries(POPUPS)) {
  $(button).addEventListener("click", () => popup($(list).hidden ? list : null));
}
// A press anywhere else closes it.
window.addEventListener("pointerdown", (e) => {
  if (!e.target.closest(".popup, [aria-haspopup]")) popup(null);
});
window.addEventListener("keydown", (e) => e.key === "Escape" && popup(null));
$("dismiss").addEventListener("click", () => {
  dismissed = problem;
  status();
});

$("login").addEventListener("submit", async (event) => {
  event.preventDefault();
  const given = $("token").value.match(/abm_[A-Za-z0-9_-]+/)?.[0];
  if (!given) {
    $("login-error").textContent = "A token starts with abm_.";
    return;
  }
  const keep = $("remember").checked ? localStorage : sessionStorage;
  try {
    await start(given);
    keep.setItem(STORE, given);
    $("token").value = "";
  } catch (e) {
    if (e.message !== "token") $("login-error").textContent = explain(e);
  }
});

$("logout").addEventListener("click", () => logout());
$("logout-small").addEventListener("click", () => logout());
$("persp").addEventListener("click", () => flat && toggleAbove());
$("above").addEventListener("click", () => !flat && toggleAbove());
$("above-small").addEventListener("click", toggleAbove);
for (const id of Object.keys(shown)) {
  $(id).addEventListener("click", () => {
    shown[id] = !shown[id];
    press($(id), shown[id]);
    showChips();
    if (id !== "live") changed();
  });
}
$("search").addEventListener("input", showPlaces);

const pointers = new Map();
canvas.addEventListener("pointerdown", (e) => {
  canvas.setPointerCapture(e.pointerId);
  pointers.set(e.pointerId, [e.clientX, e.clientY]);
  document.activeElement?.blur();
});
canvas.addEventListener("pointermove", (e) => {
  const from = pointers.get(e.pointerId);
  if (!from) return;
  const dx = e.clientX - from[0];
  const dy = e.clientY - from[1];
  if (!dx && !dy) return;
  pointers.set(e.pointerId, [e.clientX, e.clientY]);
  if (flat) {
    const metres = flat.size / canvas.clientHeight;
    flat.x -= dx * metres;
    flat.y += dy * metres;
  } else {
    yaw -= dx * 0.0035;
    pitch = Math.min(Math.max(pitch - dy * 0.0035, -1.54), 1.54);
  }
  moved();
});
for (const type of ["pointerup", "pointercancel"]) {
  canvas.addEventListener(type, (e) => pointers.delete(e.pointerId));
}
canvas.addEventListener(
  "wheel",
  (e) => {
    e.preventDefault();
    const by = -e.deltaY * (e.deltaMode === 1 ? 40 : 1);
    if (flat) {
      flat.size = Math.min(Math.max(flat.size * (1 - by * 0.002), 10), 12000);
      moved();
    } else {
      speed = Math.min(Math.max(speed * (1 + by * 0.004), 1), 1000);
      showSpeed();
    }
    help();
  },
  { passive: false },
);

const FLY_KEYS = { KeyW: "w", KeyA: "a", KeyS: "s", KeyD: "d", KeyQ: "q", KeyE: "e", ShiftLeft: "shift", ShiftRight: "shift" };
window.addEventListener("keydown", (e) => {
  const typing = e.target instanceof HTMLInputElement;
  if (typing || e.ctrlKey || e.metaKey || e.altKey || !token || mode !== "map") return;
  const key = FLY_KEYS[e.code];
  if (!key) return;
  keys.add(key);
  wake();
});
window.addEventListener("keyup", (e) => keys.delete(FLY_KEYS[e.code]));
window.addEventListener("blur", () => keys.clear());
for (const type of ["pointermove", "pointerdown", "keydown", "wheel"]) {
  window.addEventListener(type, () => (lastUser = performance.now()), { passive: true });
}

for (const button of document.querySelectorAll("#touch button")) {
  const key = button.dataset.key;
  button.addEventListener("pointerdown", (e) => {
    button.setPointerCapture(e.pointerId);
    keys.add(key);
    wake();
  });
  for (const type of ["pointerup", "pointercancel"]) button.addEventListener(type, () => keys.delete(key));
}

document.addEventListener("visibilitychange", wake);

let resizing = 0;
new ResizeObserver(() => {
  clearTimeout(resizing);
  resizing = setTimeout(() => {
    if (!token) return;
    if (mode === "map") resize();
    showAgents();
  }, 200);
}).observe($("view"));

const kept = localStorage.getItem(STORE) || sessionStorage.getItem(STORE);
$("remember").checked = localStorage.getItem(STORE) !== null;
if (kept) {
  start(kept).catch((e) => {
    if (e.message === "token") return;
    $("login").hidden = false;
    $("login-error").textContent = explain(e);
  });
} else {
  $("login").hidden = false;
}
