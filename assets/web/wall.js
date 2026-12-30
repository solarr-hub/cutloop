(() => {
  "use strict";
  const $ = (id) => document.getElementById(id);
  const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
  const time = (t) => { t = Math.max(0, Math.round(+t || 0)); const h = (t / 3600) | 0, m = ((t % 3600) / 60) | 0, s = String(t % 60).padStart(2, "0"); return h ? `${h}:${String(m).padStart(2, "0")}:${s}` : `${m}:${s}`; };
  const plural = (n, w) => `${n} ${w}${n === 1 ? "" : "s"}`;
  const store = { get: (k) => { try { return localStorage.getItem(k); } catch { return null; } }, set: (k, v) => { try { localStorage.setItem(k, v); } catch { /* private window */ } } };
  const key = (m) => `${m.vod_id}|${m.start}|${m.end}`;

  let W = null;                       // last wall state from the server
  let P = { services: [], accounts: [], posts: [] };  // where clips go, and when
  let tab = "new", stream = "";       // what is on screen
  let asking = new Map();             // cards showing "what was wrong?" -> {reasons, note}
  let fixing = new Map();             // clip id -> half-typed fix, kept across refreshes
  let taught = 0;                     // judgements since the last re-sort
  const asked = new Set();            // streams somebody here asked to scan, until they're ready
  let chose = false;                  // picked a stream by hand, so don't switch to another
  const opened = new Set();           // clips with their "Change something" list open
  const live = new Map();             // job id -> progress
  const failed = new Map();           // job id -> message, until dismissed
  const anyones = new Set();          // the ones of those that belong to no channel, like an install
  const ups = new Map();              // files being copied: row id -> its request
  const kept = [];                    // boxes a login that ran out closed, to open again after it
  let maxMb = 0;                      // the biggest file this address takes

  let toastT;
  // An open dialog covers the rest of the page, so a message has to be inside it to be seen.
  const toastHome = () => { const at = [...document.querySelectorAll("dialog[open]")].at(-1) || document.body; if ($("toast").parentNode !== at) at.append($("toast")); };
  document.addEventListener("close", toastHome, true);
  function toast(msg, ms = 4200) { toastHome(); $("toast").textContent = msg; $("toast").hidden = false; clearTimeout(toastT); toastT = setTimeout(() => { $("toast").hidden = true; }, ms); }

  const gone = "CutLoop isn't answering. Is it still running?";
  async function api(path, body, method) {
    const r = await reach(path, { method: method || (body ? "POST" : "GET"), credentials: "same-origin", headers: body ? { "Content-Type": "application/json" } : {}, body: body ? JSON.stringify(body) : undefined });
    if (r.status === 401) { lock(); throw new Error("Locked"); }
    const d = await r.json().catch(() => ({}));
    // An address on the internet answers with its own error page when the PC behind it doesn't.
    if (!r.ok) throw new Error(d.error || (r.status >= 500 ? gone : `Something went wrong (${r.status})`));
    return d;
  }
  // The browser's own words for this are "Failed to fetch".
  const reach = (...a) => fetch(...a).catch(() => { throw new Error(gone); });
  const guard = (fn) => async (...a) => { try { return await fn(...a); } catch (e) { if (e.message !== "Locked") toast(e.message, 7000); } };

  // ------------------------------------------------------------ yes or no
  const Q = $("sure");
  /** Ask before something that can't be undone. Anything but the yes button means no.
      The browser's own confirm() always says no in the Mac app, without showing anything. */
  function ask(title, text, yes) {
    if (Q.open || D.open) return Promise.resolve(false);  // the player's keys would go on working underneath
    $("qTitle").textContent = title; $("qText").textContent = text; $("qYes").textContent = yes;
    Q.returnValue = ""; Q.showModal(); $("qNo").focus();
    return new Promise((done) => Q.addEventListener("close", () => done(Q.returnValue === "yes"), { once: true }));
  }
  Q.addEventListener("click", (e) => { if (e.target === Q) Q.close(); });
  $("qYes").addEventListener("click", (e) => { if (e.detail > 1) e.preventDefault(); });  // the second half of a double click on what opened this
  Q.addEventListener("keydown", (e) => { if (e.key === "Tab") { e.preventDefault(); $(document.activeElement === $("qNo") ? "qYes" : "qNo").focus(); } });

  // ------------------------------------------------------------ loading
  function lock() {
    clearTimeout(liveT); clearTimeout(soonT); liveT = 0; up = false; ES?.close();
    if (!$("app").hidden) $("lockErr").textContent = "You've been logged out. Log in, then do your last tap again.";
    // Anything open would cover the password box, and a video would keep talking behind it.
    stopHover(); for (const v of document.querySelectorAll("video")) v.pause();
    kept.push(...[...document.querySelectorAll("dialog[open]")].filter((d) => !["player", "sure", "helper", "older"].includes(d.id)));
    for (const d of document.querySelectorAll("dialog[open]")) d.close();
    $("app").hidden = $("down").hidden = true; $("lock").hidden = false; $("lockPass").focus();
  }
  $("lock").addEventListener("submit", async (e) => {
    e.preventDefault();
    const r = await fetch("/api/auth/login", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ password: $("lockPass").value }) }).catch(() => null);
    const d = r && r.status < 500 ? await r.json().catch(() => ({})) : { error: gone };
    if (r && r.ok) { $("lockPass").value = $("lockErr").textContent = ""; start(); } else $("lockErr").textContent = d.error || "Wrong password.";
  });

  let loading = false, again = false;
  let saved = 0;                      // ratings the server has taken
  async function refresh() {
    if (loading) { again = true; return; }
    loading = true;
    try {
      const at = saved, w = await api(`/api/wall?channel=${encodeURIComponent(store.get("cl.channel") || "")}`);
      if (w.first_time) return location.replace("/start");
      const p = await api(`/api/wall/posting?channel=${encodeURIComponent(w.channel)}`);
      if (at !== saved) { again = true; return; }  // asked before the latest rating, so it would bring that card back
      P = p; show(w);
    }
    finally { loading = false; if (again) { again = false; setTimeout(load, 200); } }
  }
  const load = guard(refresh);
  let soonT;
  const soon = () => { clearTimeout(soonT); soonT = setTimeout(load, 350); };

  function show(w) {
    const before = W, had = new Set(live.keys());
    W = w;
    if (before && before.channel !== w.channel) {  // what went wrong was about the other channel
      for (const id of failed.keys()) if (!id.startsWith("up-") && !anyones.has(id)) failed.delete(id);
      toldBad = null; dry.clear(); pastFailures().catch(() => {});
    }
    if (cur && !cur.found) cur = find(key(cur)) || cur;  // same moment, new object
    for (const id of had) if (!id.startsWith("up-")) live.delete(id);  // a file being copied is only known here
    for (const j of w.jobs) { live.set(j.id, j); if (j.kind === "vod_harvest" && j.vod_id) asked.add(j.vod_id); }
    if (stream && !w.vods.some((v) => v.id === stream)) stream = "";
    if (before) {
      const news = w.jobs.filter((j) => !had.has(j.id) && kindName[j.kind]).map((j) => `Started${elsewhere(j) && ` on ${elsewhere(j)}`}: ${kindName[j.kind].toLowerCase()}.`);
      for (const v of w.vods) if (v.status === "failed" && !halted(v) && before.vods.some((x) => x.id === v.id && x.status !== "failed")) news.push(`${v.title || "That stream"} didn't work.`);
      if (news.length) $("news").textContent = news.join(" ");
    }
    for (const v of w.vods) if (v.status === "ready" && asked.has(v.id) && !w.jobs.some((j) => j.vod_id === v.id)) arrived(v);
    $("lock").hidden = $("down").hidden = true;
    $("app").hidden = false;
    draw();
    document.dispatchEvent(new Event("wall"));
  }

  /** A stream somebody was waiting for is ready. Show it, unless that would pull the page out from under them. */
  function arrived(v) {
    asked.delete(v.id); dry.delete(v.id);
    const busy = chose || asking.size || document.querySelector("dialog[open],#wall :focus-visible") || ["good", "bad"].includes(tab) || [...$("app").querySelectorAll("input[type=text]")].some((i) => i.offsetParent && i.value.trim());
    if (!busy && W.vods.filter((x) => x.status === "ready").length > 1) stream = v.id;
    if (busy || tab !== "new") toast(`“${v.title || "Your stream"}” is ready.`, 7000);
  }

  // ------------------------------------------------------------ drawing
  // Where the keyboard is inside a box, as a path of data- attributes that still works after a redraw.
  function spot(box) {
    const el = document.activeElement; if (!el || el === box || !box.contains(el)) return "";
    const own = (n) => [...n.attributes].filter((x) => x.name.startsWith("data-")).map((x) => `[${x.name}="${CSS.escape(x.value)}"]`).join("");
    let s = own(el) || (el.matches("summary") ? "summary" : ""); if (!s) return "";
    for (let n = el.parentElement; n !== box; n = n.parentElement) if (own(n)) s = `${own(n)} ${s}`;
    return s;
  }
  /** Fill a box, but only when something in it changed, and leave the keyboard where it was. */
  function fill(box, html) {
    if (box.was === html) return;
    const at = spot(box);
    box.innerHTML = box.was = html;
    if (at) box.querySelector(at)?.focus({ preventScroll: true });
  }
  /** The same for a list, one row at a time, so a press, the keyboard or a playing video in one row isn't cut off by news in another.
      `rows` is [id, html]. Answers false when `busy` kept an old row as it was. */
  function patch(box, rows, busy = () => false) {
    const old = new Map([...box.children].map((n) => [n.row, n])), ids = new Set(rows.map(([id]) => id));
    let all = true;
    for (const [id, n] of old) if (!ids.has(id)) n.remove();
    rows.forEach(([id, html], i) => {
      let n = old.get(id);
      if (n && n.was !== html && busy(n)) all = false;
      else if (!n || n.was !== html) {
        const t = document.createElement("template"); t.innerHTML = html;
        const f = Object.assign(t.content.firstElementChild, { row: id, was: html });
        if (n) n.replaceWith(f);
        n = f;
      }
      if (box.children[i] !== n) box.insertBefore(n, box.children[i] || null);
    });
    return all;
  }

  const pool = (state) => W.moments.filter((m) => (!stream || m.vod_id === stream) && (state === "new" ? m.state === "new" || asking.has(key(m)) : m.state === state && !asking.has(key(m))))
    .sort((a, b) => (b.score ?? 0) - (a.score ?? 0) || a.start - b.start);

  function draw() {
    // Before the first stream there are no piles to show.
    document.querySelector(".desk").classList.toggle("bare", !W.vods.length && !W.clips.length && !P.posts.length);
    drawTop(); drawJobs(); drawReel(); drawTabs(); drawWall(); drawCal(); drawDue(); drawRail();
  }

  function drawTop() {
    const list = W.channels.some((c) => c.slug === W.channel) ? W.channels : [...W.channels, { slug: W.channel, name: W.channel }];
    fill($("channel"), list.map((c) => `<option value="${esc(c.slug)}"${c.slug === W.channel ? " selected" : ""}>${esc(c.name || c.slug)}</option>`).join("") + `<option value="+">New channel…</option>`);
    $("channel").value = W.channel;
    const need = [];
    if (!W.tools.video) need.push(["ffmpeg", "the video engine", "Needed to do anything at all."]);
    if (!W.tools.links) need.push(["yt_dlp", "the link downloader", "Needed for YouTube and Twitch links."]);
    if (!W.tools.words) need.push(["whisper", "the listener", "Adds captions and lets it pick moments by what was said."]);
    $("setup").hidden = !need.length;
    fill($("setup"), need.map(([id, name, why]) => `<div><span>${esc(why)}</span><button class="btn" data-install="${id}">Install ${esc(name)}</button></div>`).join(""));
  }

  const kindName = { vod_harvest: "Finding clips", vod_autopilot: "Finding clips", import_render: "Making a clip", critique: "Fixing a clip", manual_edit: "Updating a clip", install_deps: "Installing", like_clip: "Listening to a clip you like" };
  const called = (slug) => W.channels.find((c) => c.slug === slug)?.name || slug;
  /** The channel a job is on, when that isn't the one on screen. */
  const elsewhere = (j) => { const slug = j.channel_slug || j.channel, n = j.channel_name || (slug ? called(slug) : ""); return slug === W.channel || n === called(W.channel) ? "" : n; };
  const halted = (v) => /^You stopped this/.test(v.error || "");
  let allJobs = false;                // a long line is folded up until somebody opens it
  function drawJobs() {
    const jobs = [...live.values()].filter((j) => j.kind !== "publish_package").sort((x, y) => (x.status === "queued") - (y.status === "queued")), going = jobs.filter((j) => j.status !== "queued").length, extra = jobs.length - going - 2;
    const rows = jobs.slice(0, allJobs || extra < 2 ? jobs.length : going + 2).map((j) => {
      const vod = W.vods.find((v) => v.id === j.vod_id), c = W.clips.find((x) => x.id === j.clip_id), m = j.clip_id && W.moments.find((x) => x.clip_id === j.clip_id), on = elsewhere(j), name = vod?.title || c?.title || (m && `the one at ${time(m.start)}`);
      const what = `${on && `On ${on}: `}${kindName[j.kind] || "Working"}${name ? `: ${name}` : ""}`;
      return [j.id, `<div class="job"><b>${esc(what)}</b><span></span><button class="quiet" type="button" data-stop="${esc(j.id)}" aria-label="Stop: ${esc(what)}">Stop</button><div class="bar" role="progressbar" aria-label="${esc(what)}" aria-valuemin="0" aria-valuemax="100"><i></i></div><span></span></div>`];
    });
    if (extra > 1) rows.push(["queue", `<button class="quiet left" type="button" data-queue="1" aria-expanded="${allJobs}">${allJobs ? "Show fewer" : `Show ${extra} more waiting`}</button>`]);
    for (const [id, msg] of failed) rows.push([`x${id}`, `<div class="job err" role="alert"><span>${esc(msg)}</span><button class="quiet" data-dismiss="${esc(id)}">Dismiss</button></div>`]);
    for (const v of W.vods.filter((x) => x.status === "failed")) rows.push([v.id, `<div class="job ${halted(v) ? "off" : "err"}"><span><b>${esc(v.title || v.url || "Stream")}</b><br>${esc(v.error || "Couldn't scan this one.")}</span><span class="two"><button class="quiet" data-retry="${esc(v.id)}">Try again</button><button class="quiet" data-dropvod="${esc(v.id)}">Remove</button></span></div>`]);
    // A row that moves or changes lets go of the keyboard. Give back the same button, never another row's.
    const b = document.activeElement, on = $("work").contains(b) && [...b.attributes].find((a) => a.name.startsWith("data-"));
    patch($("work"), rows);
    if (on && document.activeElement !== b) $("work").querySelector(`[${on.name}="${CSS.escape(on.value)}"]`)?.focus({ preventScroll: true });
    for (const j of live.values()) tick(j);
  }
  /** Progress comes several times a second, so it only touches the numbers. */
  function tick(j) {
    const r = [...$("work").children].find((n) => n.row === j.id), wait = j.status === "queued", pct = Math.max(0, Math.min(100, +j.pct || 0));
    if (r) {
      const [n, text] = r.querySelectorAll(":scope>span"), bar = r.querySelector(".bar");
      r.classList.toggle("wait", wait);
      n.textContent = wait ? "Waiting" : `${Math.round(pct)}%`; text.textContent = (wait ? j.waiting_for : j.text) || "";
      bar.setAttribute("aria-valuenow", Math.round(pct)); bar.firstChild.style.width = `${Math.max(2, pct)}%`;
    }
    for (const n of document.querySelectorAll("[data-pct]")) if (n.dataset.pct === j.id) n.textContent = wait ? "waiting" : `${Math.round(pct)}%`;
  }

  const hero = () => W.vods.find((v) => v.id === stream) || W.vods.find((v) => v.status === "ready");
  function drawReel() {
    const v = hero(), ready = v && v.status === "ready";
    $("reel").hidden = !ready;
    $("blank").hidden = !!W.vods.length;
    if (!ready) return;
    const from = [v.viewer_clips && (v.viewer_clips === 1 ? "a clip a viewer made" : `${v.viewer_clips} clips viewers made`), v.has_replay && "most-replayed parts", v.has_chat && "chat", v.has_words && "what was said", "how lively it got"].filter(Boolean);
    $("heroTitle").textContent = v.title || "Untitled stream";
    $("heroMeta").textContent = `${time(v.duration)} long. Picked from ${from.length > 1 ? `${from.slice(0, -1).join(", ")} and ${from.at(-1)}` : from[0]}.${v.words_failed ? " Listening to the words failed this time, so try Scan again." : ""}`;
    if (v.viewer_clips_failed) $("heroMeta").textContent += " Checking for clips viewers made failed this time, so try Scan again.";
    const guess = !v.viewer_clips && !v.has_replay && !v.has_chat;
    // Zero means it looked and found none. Empty means it never got to look.
    if (guess) $("heroMeta").textContent += ` ${v.viewer_clips === 0 ? "Nobody clipped or replayed this one yet" : "There was nothing from viewers to go on"}, so these are guesses. Tap Good or Bad on a few so it learns what you like.`;
    const twitch = /twitch\.tv\//i.test(v.url || "");
    $("twAsk").hidden = twitch || !$("twForm").hidden;
    $("twAsk").textContent = W.twitch ? `Twitch: ${W.twitch}` : "Was this on Twitch?";
    $("speak").value = v.language || "";
    drawCurve(v);
  }

  function drawCurve(v) {
    const svg = $("curve"), w = svg.clientWidth, h = svg.clientHeight, c = v.curve || [];
    if (!w || !h) return;
    svg.setAttribute("viewBox", `0 0 ${w} ${h}`);
    const top = 34, base = h - 22, max = Math.max(...c, 0.001);
    const x = (t) => (t / (v.duration || 1)) * w, y = (k) => base - (k / max) * (base - top);
    const pts = c.map((k, i) => `${((i + 0.5) / c.length * w).toFixed(1)},${y(k).toFixed(1)}`).join(" L");
    let s = pts ? `<path class="area" d="M0,${base} L${pts} L${w},${base}Z"/><path class="edge" d="M${pts}"/>` : "";
    const step = [60, 120, 300, 600, 900, 1800, 3600, 7200, 14400].find((q) => x(q) >= 74) || 28800;
    for (let t = 0; t < v.duration - step * 0.3; t += step) s += `<text class="axis" x="${x(t) + (t ? 0 : 1)}" y="${h - 4}" text-anchor="${t ? "middle" : "start"}">${time(t)}</text>`;
    // Pins never overlap: weaker picks simply stay unpinned.
    const placed = [], fresh = pool("new");  // numbered like the cards below
    const all = W.moments.filter((m) => m.vod_id === v.id && m.state !== "bad").sort((a, b) => (b.score ?? 0) - (a.score ?? 0));
    all.forEach((m) => {
      const px = Math.max(15, Math.min(w - 15, x(m.peak)));
      if (placed.some((p) => Math.abs(p - px) < 32)) return;
      placed.push(px);
      const ci = Math.min(c.length - 1, Math.floor((m.peak / (v.duration || 1)) * c.length));
      s += `<g class="pin ${m.state}" data-k="${esc(key(m))}" role="button" tabindex="0" aria-label="Clip at ${time(m.start)}"><line x1="${px}" x2="${px}" y1="24" y2="${y(c[ci] || 0)}"/><rect x="${px - 14}" y="2" width="28" height="23" rx="3"/><text x="${px}" y="19">${m.state === "good" ? "✓" : fresh.indexOf(m) + 1 || ""}</text></g>`;
    });
    fill(svg, `${s}<line class="hair" id="hair" y1="26" y2="${base}" visibility="hidden"/>`);
  }
  $("plot").addEventListener("pointermove", (e) => {
    const v = W && hero(), hair = $("hair"); if (!v || !hair) return;
    const b = $("curve").getBoundingClientRect(), f = Math.max(0, Math.min(1, (e.clientX - b.left) / b.width)), c = v.curve || [], k = c[Math.min(c.length - 1, (f * c.length) | 0)] || 0;
    hair.setAttribute("x1", f * b.width); hair.setAttribute("x2", f * b.width); hair.setAttribute("visibility", "visible");
    $("tip").hidden = false; $("tip").textContent = `${time(f * v.duration)}, excitement ${Math.round((k / Math.max(...c, 0.001)) * 100)}%${e.target.closest(".pin") ? "" : ". Click to clip it"}`;
    const half = $("tip").offsetWidth / 2; $("tip").style.left = `${Math.max(half, Math.min(b.width - half, f * b.width))}px`;
  });
  /** Open any moment of the stream, whether it was suggested or not. */
  function openAt(v, t) {
    const n = (x) => Math.round(x * 10) / 10;
    open({ vod_id: v.id, start: n(Math.max(0, t - 20)), end: n(Math.min(v.duration, t + 15)), peak: t, at: t, text: "", why: [], reasons: [], state: "new", taste: 0, found: true });
  }
  // 1:23:04, 83:04 or 1h23m4s, in seconds
  function readTime(s) {
    s = s.trim().toLowerCase();
    let m = /^(?:(\d+):)?(\d+):([0-5]?\d)$/.exec(s);
    if (m) return m[1] && +m[2] > 59 ? NaN : (+m[1] || 0) * 3600 + +m[2] * 60 + +m[3];
    m = /^(?:(\d+) ?h)? ?(?:(\d+) ?m)? ?(?:(\d+) ?s)?$/.exec(s);
    return m && s ? (+m[1] || 0) * 3600 + (+m[2] || 0) * 60 + (+m[3] || 0) : NaN;
  }
  $("goForm").addEventListener("submit", (e) => {
    e.preventDefault();
    const v = hero(), t = readTime($("goAt").value);
    if (Number.isNaN(t)) { toast("Type a time like 1:23:04 or 23m."); return $("goAt").focus(); }
    if (t >= v.duration) return toast(`This stream is only ${time(v.duration)} long.`);
    $("goAt").value = ""; openAt(v, t);
  });
  $("plot").addEventListener("pointerleave", () => { $("tip").hidden = true; $("hair")?.setAttribute("visibility", "hidden"); });
  const pinGo = (e) => {
    const p = e.target.closest(".pin"); if (!p) return;
    const m = W.moments.find((x) => key(x) === p.dataset.k); if (!m) return;
    if (tab !== m.state) { tab = m.state; drawTabs(); drawWall(); }
    const c = [...document.querySelectorAll(".card")].find((x) => x.dataset.k === p.dataset.k);
    c?.scrollIntoView({ block: "center", behavior: "smooth" }); c?.classList.add("hot"); setTimeout(() => c?.classList.remove("hot"), 1600);
  };
  $("curve").addEventListener("click", (e) => {
    if (e.target.closest(".pin")) return pinGo(e);
    const v = hero(), b = $("curve").getBoundingClientRect();
    if (v && b.width) openAt(v, Math.max(0, Math.min(1, (e.clientX - b.left) / b.width)) * v.duration);
  });
  $("curve").addEventListener("keydown", (e) => { if (e.target.closest(".pin") && (e.key === "Enter" || e.key === " ")) { e.preventDefault(); pinGo(e); } });
  const reelSize = new ResizeObserver(() => { if (W && !$("reel").hidden) drawCurve(hero()); });
  reelSize.observe($("plot"));

  $("wall").addEventListener("toggle", (e) => { const id = e.target.closest(".card")?.dataset.clip; if (id) opened[e.target.open ? "add" : "delete"](id); }, true);

  function drawTabs() {
    const n = { new: pool("new").length, good: pool("good").length, clips: W.clips.length, posts: P.posts.filter((p) => p.status !== "posted").length, bad: pool("bad").length };
    fill($("tabs"), [["new", "Fresh"], ["good", "Good"], ["clips", "Finished"], ["posts", "Schedule"], ["bad", "Bad"]].map(([id, l]) => `<button type="button" data-tab="${id}" aria-current="${tab === id}">${l}<span>${n[id]}</span></button>`).join(""));
    const ready = W.vods.filter((v) => v.status === "ready");
    $("seek").hidden = !ready.length;
    fill($("streams"), ready.length > 1 && tab !== "clips" && tab !== "posts" ? [{ id: "", title: "All streams" }, ...ready].map((v) => `<button type="button" data-stream="${esc(v.id)}" aria-pressed="${stream === v.id}">${esc(v.title || "Untitled stream")}</button>`).join("") : "");
    $("sortbar").hidden = !taught || tab === "clips" || tab === "posts" || (tab === "new" && !n.new);  // an empty pile has its own button
    const todo = tab === "good" ? pool("good").filter((m) => !m.clip_id) : [];
    $("makeAll").hidden = !todo.length;
    $("makeAll").textContent = todo.length === 1 ? "Make this one" : `Make all ${todo.length}`;
    $("sortmsg").textContent = `Learned from ${plural(taught, "tap")}. Ready to re-sort.`;
  }

  const askBox = (k, a, dialog) => `<div class="ask" data-ask="${esc(k)}"><b>What was wrong?</b>${a.missed ? `<span class="hint" role="alert">Saved, but I didn't follow that. Tap the closest one.</span>` : ""}<div class="chips">${W.reasons.map((r) => `<button type="button" data-reason="${esc(r.id)}" aria-pressed="${a.reasons.includes(r.id)}">${esc(r.label)}</button>`).join("")}</div>
    <input type="text" maxlength="300" aria-label="Say it in your own words" placeholder="Or say it your way" value="${esc(a.note)}"><div class="row"><button class="btn" type="button" data-do="undo">Undo</button><button class="btn go" type="button" data-do="done">${dialog ? "Next" : "Done"}</button></div></div>`;

  const why = (m) => [...(m.taste >= 0.25 ? [`<li class="mine">Your kind of clip</li>`] : m.taste <= -0.25 ? [`<li>Not your usual taste</li>`] : []), ...(m.why || []).slice(0, 2).map((r) => `<li>${esc(r)}</li>`)].join("");
  const reasonNames = (ids) => ids.map((i) => W.reasons.find((r) => r.id === i)?.label).filter(Boolean).join(", ");

  function card(m, i) {
    const k = key(m), a = asking.get(k), making = [...live.values()].some((j) => j.clip_id && j.clip_id === m.clip_id);
    let act = `<button class="btn bad" type="button" data-do="bad">Bad</button><button class="btn good" type="button" data-do="good">Good</button><button class="btn go" type="button" data-do="make">Make clip</button>`;
    if (m.state !== "new") act = `<span class="stamp wide ${m.state === "bad" ? "no" : ""}">${m.state === "good" ? "You liked this" : `Bad${m.reasons.length ? `: ${esc(reasonNames(m.reasons))}` : ""}`}</span>${m.state === "good" ? (m.clip_id || making ? "" : `<button class="btn go" type="button" data-do="make">Make clip</button>`) : ""}<button class="btn wide" type="button" data-do="undo">Undo</button>`;
    // Scores are per stream, so with several on screen each card says where it's from.
    const from = !stream && W.vods.filter((v) => v.status === "ready").length > 1 && W.vods.find((v) => v.id === m.vod_id);
    return `<article class="card" data-k="${esc(k)}"><button class="shot" type="button" data-do="open" aria-label="Play clip from ${time(m.start)}"><img loading="lazy" alt="" src="/media/vod/${encodeURIComponent(m.vod_id)}/frame?t=${(+m.peak).toFixed(1)}">
      ${m.state === "new" ? `<span class="rank">${i + 1}</span>` : ""}<span class="time"><span>${time(m.start)}</span><span>${Math.round(m.duration)}s</span></span><i class="heat" style="width:${m.score == null ? 0 : Math.max(0, Math.min(100, m.score))}%"></i></button>
      <div class="body">${from ? `<p class="from">${esc(from.title || "Untitled stream")}</p>` : ""}${a ? askBox(k, a) : `${m.text ? `<p class="said">“${esc(m.text)}”</p>` : ""}<ul class="why">${why(m)}</ul><div class="act">${act}</div>`}</div></article>`;
  }

  /** What a finished clip is missing because nothing could listen to it. */
  function unheard(c) {
    const s = c.captions; if (!s || (s.state === "ok" && !s.bleep_missing)) return "";
    const why = `${s.state === "skipped" ? "There was nothing on this PC to listen with" : "Listening to it didn't work"}${s.bleep_missing ? ", so there are no captions either" : ""}.${W.tools.words && !s.can_redo ? " The stream's video is gone, so it can't be made again." : ""}`;
    const act = !W.tools.words ? `<button class="btn" type="button" data-do="listener">Install the listener</button>` : s.can_redo ? `<button class="btn" type="button" data-do="redo">Make it again</button>` : "";
    return `<div class="miss${s.bleep_missing ? " loud" : ""}"><p><b>${s.bleep_missing ? "Swearing isn't bleeped in this one" : "No captions on this one"}</b>${why}</p>${act}</div>`;
  }
  function clipCard(c) {
    const job = [...live.values()].find((j) => j.clip_id === c.id), f = fixing.get(c.id);
    const act = f !== undefined ? `<div class="ask"><b>What should change?</b><div class="chips">${["music too loud", "captions too small", "cut off the ending", "started too late", "too long"].map((t) => `<button type="button" data-say="${t}">${t}</button>`).join("")}</div><input type="text" maxlength="500" aria-label="What should change" placeholder="Say it your way" value="${esc(f)}"><div class="row"><button class="btn" type="button" data-do="nofix">Cancel</button><button class="btn go" type="button" data-do="sendfix">Fix it</button></div></div>`
      : job ? `<p class="why">${esc(kindName[job.kind] || "Working")}, <span data-pct="${esc(job.id)}"></span></p>`
      : `${unheard(c)}<div class="act">${lined(c)}<button class="btn go" type="button" data-do="post">Post it</button><a class="btn" href="${esc(c.url)}" download="${esc(c.title.replace(/[^\w\- ]+/g, "").trim() || c.id)}.mp4">Download</a><button class="btn" type="button" data-do="fix">Fix it</button>${c.status === "approved" ? `<span class="stamp">Perfect</span>` : `<button class="btn good" type="button" data-do="perfect">Perfect</button>`}<details class="more wide"><summary class="btn">Change something</summary><div>${[["words", "Edit the words"], ["look", "Caption look"], ["shape", "Shape"], ["extras", "Zoom, bar and name"], ["name", "Title and first line"], ["voice", c.voice ? "Change the voice" : "Add a voice"], ...(c.version > 1 ? [["older", "Older versions"]] : [])].map(([d, l]) => `<button type="button" data-do="${d}">${l}</button>`).join("")}<button type="button" data-do="trash">Throw away</button></div></details></div>`;
    return `<article class="card clip" data-clip="${esc(c.id)}"><div class="shot">${c.ready ? `<video controls playsinline preload="none" poster="${esc(c.thumb)}" src="${esc(c.url)}"></video>` : ""}</div><div class="body"><h3>${esc(c.title)}</h3>${act}</div></article>`;
  }

  let stale = false;                  // a card was left as it was, so catch up when its clip stops
  const catchUp = (e) => { if (stale && e.target.paused && !document.fullscreenElement) drawWall(); };
  $("wall").addEventListener("ended", catchUp, true);
  // Dragging the video's own slider pauses it for a moment too.
  $("wall").addEventListener("pause", (e) => setTimeout(catchUp, 500, e), true);
  document.addEventListener("fullscreenchange", () => { if (stale) for (const v of $("wall").querySelectorAll("video")) if (v.paused) return drawWall(); });
  let askNext = "";                   // rated Bad with the keyboard: go on to its reasons
  function drawWall() {
    const box = $("wall"), el = document.activeElement;
    box.hidden = tab === "posts";
    if (tab === "posts") { patch(box, []); stopHover(); $("empty").hidden = $("more").hidden = true; return; }
    const list = tab === "clips" ? W.clips : pool(tab);
    const c = box.contains(el) ? el.closest(".card") : null, at = c && { row: c.row, i: [...box.children].indexOf(c), ring: el.matches(":focus-visible"), in: spot(c) };
    // Never swap a card somebody is typing in or watching.
    const all = patch(box, list.map((x, i) => (tab === "clips" ? [x.id, clipCard(x)] : [key(x), card(x, i)])), (n) => n.contains(document.fullscreenElement) || (n.contains(el) && el.matches("input")) || [...n.querySelectorAll("video[controls]")].some((v) => !v.paused));
    stale = !all;
    for (const n of box.children) { n.classList.remove("gone"); const more = n.querySelector("details.more"); if (more) more.open = opened.has(n.row); }
    for (const j of live.values()) tick(j);
    if (hov && !hov.isConnected) stopHover();
    if (at && !box.contains(document.activeElement)) refocus(at);
    const seen = tab === "new" && W.vods.some((v) => v.status === "ready" && (!stream || v.id === stream));
    $("empty").hidden = !!list.length || !W.vods.length;
    $("more").hidden = !!list.length || !seen || usedUp();
    $("empty").textContent = { new: seen ? usedUp() ? `That's everything worth showing from ${stream || W.vods.filter((v) => v.status === "ready").length === 1 ? "this stream" : "these streams"}. Click anywhere on the graph to clip a moment yourself, or add another stream.` : "You've been through all of these." : W.vods.every((v) => v.status === "failed") ? "Nothing to show yet. The scan above didn't finish. Try it again, or add another stream." : "Clips show up here as soon as the scan finishes.", good: "Nothing yet. Tap Good on a clip you'd watch.", clips: "No finished clips yet. Tap Make clip on one you like.", bad: "Nothing here. Tap Bad on a clip that misses, and say why." }[tab];
  }

  const dry = new Set();              // streams with nothing more to show, however often it's asked
  const usedUp = () => W.vods.every((v) => v.status !== "ready" || (stream && v.id !== stream) || dry.has(v.id));

  function refocus(at) {
    const cards = [...$("wall").children], same = cards.find((n) => n.row === at.row);
    const asks = same && askNext === at.row && same.querySelector(".chips button");
    if (asks) { askNext = ""; return asks.focus({ preventScroll: true }); }
    // The card is gone, so go on to the one that took its place. Only for the keyboard: a mouse shows no ring there.
    const to = same ? (at.in && same.querySelector(at.in)) || same.querySelector("button:not(:disabled),a,summary") : at.ring && cards[Math.min(at.i, cards.length - 1)]?.querySelector("button");
    if (to) to.focus({ preventScroll: true });
  }

  function drawRail() {
    const t = W.taste, n = t.good + t.bad;
    $("tally").innerHTML = n ? `<span class="n">${n}</span> ${n === 1 ? "clip" : "clips"} rated: ${t.good} good, ${t.bad} bad` : "Nothing learned yet. Rate a few clips and this fills in.";
    $("learned").innerHTML = t.learned.map((l) => `<li>${esc(l.text)}</li>`).join("") || (n ? "<li>Not sure of a pattern yet. A few more taps will help.</li>" : "");
    $("editsT").hidden = !t.edits.length;
    fill($("edits"), t.edits.map((e) => `<li class="two"><span>${esc(e.label)}: ${esc(e.value)}</span><button type="button" data-forget="${esc(e.key)}">Forget</button></li>`).join(""));
    $("forgetAll").hidden = !n;
    fill($("liked"), W.liked.map((l) => `<li class="two"><span><a href="${esc(l.url)}" target="_blank" rel="noopener noreferrer">${esc(l.title || l.url)}</a></span><button type="button" data-unlike="${esc(l.url)}">Remove</button></li>`).join(""));
    const w = W.watch;
    $("watchNote").textContent = !w.creators.length ? "Add a creator and their new streams get scanned for you while CutLoop is open." : w.enabled ? `Checking every ${plural(w.every_hours, "hour")} while CutLoop is open.` : "Paused.";
    fill($("watch"), w.creators.map((c) => `<li class="two"><span>${esc(c.url.replace(/^https?:\/\/(www\.)?/, ""))}<small class="${c.ok ? "" : "warn"}">${esc(c.last_checked ? `${c.note}, ${new Date(c.last_checked * 1000).toLocaleString([], { weekday: "short", hour: "numeric", minute: "2-digit" })}` : "Not checked yet")}</small></span><button type="button" data-unwatch="${esc(c.url)}">Remove</button></li>`).join(""));
    $("watchToggle").hidden = !w.creators.length;
    $("watchToggle").textContent = w.enabled ? "Pause watching" : "Start watching";
  }

  // ------------------------------------------------------------ hover preview: one video at a time
  let hov = null, hovT;
  const noHover = new Set();          // streams whose video can't be shown here, so the still stays
  function stopHover() { clearTimeout(hovT); if (hov) { hov.pause(); hov.removeAttribute("src"); hov.load(); hov.remove(); hov = null; } }
  $("wall").addEventListener("pointerover", (e) => {
    const s = e.target.closest(".card[data-k] .shot"); if (!s || e.pointerType === "touch" || (hov && hov.parentNode === s)) return;
    stopHover();
    const m = W.moments.find((x) => key(x) === s.closest(".card").dataset.k); if (!m || noHover.has(m.vod_id)) return;
    hovT = setTimeout(() => {
      hov = Object.assign(document.createElement("video"), { muted: true, playsInline: true, src: `/media/vod/${encodeURIComponent(m.vod_id)}#t=${m.start}` });
      const v = hov;
      v.addEventListener("timeupdate", () => { if (v.currentTime >= m.end) v.currentTime = m.start; });
      const none = () => { if (hov !== v || (!v.error && v.videoWidth)) return; noHover.add(m.vod_id); stopHover(); };
      v.addEventListener("loadedmetadata", none); v.addEventListener("error", none);
      if (!s.isConnected) return stopHover();
      s.insertBefore(v, s.querySelector(".rank,.time")); v.play().catch(() => {});
    }, 260);
  });
  $("wall").addEventListener("pointerout", (e) => { const s = e.target.closest(".shot"); if (s && !s.contains(e.relatedTarget)) stopHover(); });

  // ------------------------------------------------------------ teaching
  const find = (k) => W.moments.find((m) => key(m) === k);
  // The wall may have been refreshed while an answer was on its way, so write to the card that's there now too.
  const mark = (m, to) => { saved++; Object.assign(m, to); Object.assign(find(key(m)) || {}, to); };
  async function judge(m, verdict, extra = {}) {
    const d = await api("/api/wall/judge", { vod_id: m.vod_id, start: m.start, end: m.end, verdict, reasons: extra.reasons || [], note: extra.note || "" });
    const fresh = m.state === "new";
    mark(m, { state: verdict === "clear" ? "new" : verdict, reasons: d.understood, note: extra.note || "" });
    if (verdict === "clear") taught = Math.max(0, taught - 1); else if (fresh) taught++;
    W.taste = d.taste;
    return d;
  }
  async function leave(k, then) {
    const el = [...document.querySelectorAll(".card")].find((x) => x.dataset.k === k);
    if (el) { el.classList.add("gone"); await new Promise((r) => setTimeout(r, 210)); }
    then?.(); draw();
  }
  async function finishAsk(k, note) {
    const a = asking.get(k), m = find(k) || (isOpen(k) && cur); if (!a || !m) return;
    a.note = note.trim();
    let d;
    if (a.reasons.length || a.note) d = await judge(m, "bad", a);
    if (d?.note_missed && a.reasons.length) toast("Saved. I didn't follow the words, but I got the reasons you tapped.", 6000);
    else if (d?.understood.length) toast(`Got it: ${reasonNames(d.understood).toLowerCase()}.`);
    if (d?.note_missed && !a.reasons.length) { a.missed = true; if (isOpen(k)) reasonsBox(); else draw(); return false; }
    asking.delete(k);
    return true;
  }

  $("wall").addEventListener("click", guard(async (e) => {
    const c = e.target.closest(".card"); if (!c) return;
    const b = e.target.closest("[data-do],[data-reason],[data-say]"); if (!b) return;
    if (c.dataset.clip) return clipAct(c, b);
    const k = c.dataset.k, m = find(k); if (!m) return;
    if (b.dataset.reason) { const a = asking.get(k), r = b.dataset.reason; a.note = c.querySelector("input").value; a.reasons = a.reasons.includes(r) ? a.reasons.filter((x) => x !== r) : [...a.reasons, r]; b.setAttribute("aria-pressed", a.reasons.includes(r)); return; }
    switch (b.dataset.do) {
      case "open": return open(m);
      case "good": await judge(m, "good"); return leave(k);
      case "bad": await judge(m, "bad"); asking.set(k, { reasons: [], note: "" }); return draw();
      case "undo": await judge(m, "clear"); asking.delete(k); return draw();
      case "done": b.blur(); if (await finishAsk(k, c.querySelector("input").value)) return leave(k); return;
      case "make": b.disabled = true; try { await make(m, m.start, m.end, "auto"); } finally { b.disabled = false; } return leave(k);
    }
  }));
  $("wall").addEventListener("keydown", (e) => { if (e.key === "Enter" && e.target.matches(".ask input")) { e.preventDefault(); const b = e.target.closest(".ask").querySelector('[data-do="done"],[data-do="sendfix"]'); e.target.blur(); b.click(); } });
  $("wall").addEventListener("input", (e) => { const c = e.target.closest(".card"); if (!c) return; if (c.dataset.clip) fixing.set(c.dataset.clip, e.target.value); else if (asking.has(c.dataset.k)) asking.get(c.dataset.k).note = e.target.value; });

  $("makeAll").addEventListener("click", guard(async () => {
    const b = $("makeAll"), l = pool("good").filter((m) => !m.clip_id); b.disabled = true;
    try { for (const [i, m] of l.entries()) { b.textContent = `Adding ${i + 1} of ${l.length}`; await make(m, m.start, m.end, "auto"); } toast(l.length === 1 ? "Making it now." : `Making ${l.length} clips, one after another.`); } finally { b.disabled = false; draw(); }
  }));

  async function make(m, s, e, layout) {
    const d = await api("/api/wall/make", { vod_id: m.vod_id, start: s, end: e, from: [m.start, m.end], layout });
    if (m.state === "new" && !m.found) taught++;  // a search result isn't a pick, so nothing was learned
    mark(m, { state: "good", clip_id: d.clip_id });
    live.set(d.job_id, { id: d.job_id, kind: "import_render", clip_id: d.clip_id, status: "queued", pct: 0, text: "" });
    toast("Making it. It'll show up under Finished."); soon();
  }

  async function clipAct(c, b) {
    const id = c.dataset.clip;
    if (b.dataset.say) { const i = c.querySelector("input"); i.value = i.value ? `${i.value}, ${b.dataset.say}` : b.dataset.say; fixing.set(id, i.value); return; }
    const say = (verdict, critique = "") => api(`/api/clips/${encodeURIComponent(id)}/critique`, { verdict, critique });
    // A card isn't swapped while its clip plays, so stop them all or nothing would seem to happen.
    if (b.dataset.do !== "post") for (const v of $("wall").querySelectorAll("video")) v.pause();
    switch (b.dataset.do) {
      case "fix": fixing.set(id, ""); draw(); c = document.querySelector(`.card[data-clip="${CSS.escape(id)}"] input`); c?.focus(); return;
      case "nofix": fixing.delete(id); return draw();
      case "sendfix": { const t = (fixing.get(id) || "").trim(); if (!t) return toast("Say what should change first."); b.disabled = true; try { await say("RE_EDIT", t); } finally { b.disabled = false; } fixing.delete(id); document.activeElement?.blur(); toast("Fixing it."); return load(); }
      case "redo": b.disabled = true; try { await api(`/api/wall/clips/${encodeURIComponent(id)}/redo`, {}); } finally { b.disabled = false; } toast("Making it again. It takes a moment."); return load();
      case "listener": return install(b, "whisper");
      case "post": return openPost(W.clips.find((x) => x.id === id));
      case "name": return openNamer(W.clips.find((x) => x.id === id));
      case "voice": return openVoices(W.clips.find((x) => x.id === id));
      case "words": case "look": case "shape": case "extras": case "older": return window.cutloop.change(b.dataset.do, W.clips.find((x) => x.id === id), b);
      case "perfect": await say("APPROVE"); return load();
      case "trash": {
        const r = await say("TRASH"), up = Array.isArray(r.still_up) ? r.still_up.filter((x) => typeof x === "string") : [];
        if (up.length) toast(`Thrown away, but it may still go out on ${up.join(", ")}. Take it down there yourself.`, 12000); else toast("Thrown away.");
        return load();
      }
      case "why": return openMissed(b.dataset.id);
    }
  }

  // ------------------------------------------------------------ big player: watch, trim, rate, next
  const D = $("player"), V = $("pv");
  let cur = null, a = 0, b = 0, pask = null;
  const isOpen = (k) => !!cur && key(cur) === k;
  function open(m) {
    stopHover(); cur = m; a = m.start; b = m.end; pask = asking.get(key(m)) || null;
    const dur = W.vods.find((v) => v.id === m.vod_id)?.duration || m.end + 30, room = m.found ? 90 : 30, lo = Math.max(0, m.start - room), hi = Math.min(dur, m.end + room);
    for (const r of [$("tA"), $("tB")]) { r.min = lo; r.max = hi; }
    $("pTitle").textContent = m.at !== undefined ? `Your own clip at ${time(m.at)}` : `Clip at ${time(m.start)}`; $("pText").textContent = m.text ? `“${m.text}”` : ""; $("pWhy").innerHTML = why(m);
    D.querySelector(".rate").hidden = D.querySelector(".keys").hidden = !!m.found;  // only suggestions can be rated
    $("pOwn").hidden = !m.found;
    const src = `/media/vod/${encodeURIComponent(m.vod_id)}`;
    $("pNo").hidden = true;
    if (V.dataset.src !== src || V.error) { V.dataset.src = src; V.src = `${src}#t=${a}`; } else { V.currentTime = a; noPicture(); }
    reasonsBox(); trimmed(); if (!D.open) D.showModal();
    D.scrollTop = D.querySelector(".pside").scrollTop = 0;
    V.play().catch(() => playIcon()); $("pPlay").focus({ preventScroll: true });
  }
  /** Some computers play the sound of a video they can't draw, and say nothing about it. */
  function noPicture() {
    if (!V.error && (V.readyState < 1 || V.videoWidth)) { $("pNo").hidden = true; return; }
    const src = V.dataset.src, say = (text) => { if (V.dataset.src === src) $("pNoSay").textContent = text; };
    say("This computer can't show this kind of video. You can still make the clip.");
    $("pNo").hidden = false; $("pNoPic").src = `${src}/frame?t=${(+cur.peak).toFixed(1)}`;
    if (V.error) fetch(src, { headers: { Range: "bytes=0-0" } }).then((r) => { r.body?.cancel(); if (r.status === 401) lock(); else if (r.status === 404) say("This stream's video file is gone, so it can't be played or clipped."); else if (r.status >= 500) say(gone); }).catch(() => say(gone));
  }
  function reasonsBox() { $("pReasons").innerHTML = pask ? askBox(key(cur), pask, true) : ""; }
  function trimmed(seek) {
    $("tA").value = a; $("tB").value = b; $("oA").textContent = time(a); $("oB").textContent = time(b);
    const d = b - a, dl = d - (cur.end - cur.start); $("pLen").textContent = `${d.toFixed(1)} seconds${!cur.found && Math.abs(dl) >= 0.5 ? `, ${Math.abs(dl).toFixed(1)} ${dl > 0 ? "longer" : "shorter"} than suggested` : ""}`;
    if (seek !== undefined) V.currentTime = seek;
  }
  $("tA").addEventListener("input", (e) => { a = Math.min(+e.target.value, b - 1); trimmed(a); });
  $("tB").addEventListener("input", (e) => { b = Math.max(+e.target.value, a + 1); trimmed(Math.max(a, b - 2)); });
  D.addEventListener("click", guard(async (e) => {
    if (e.target === D) return close();
    const t = e.target.closest("[data-t]")?.dataset.t;
    if (t) { const d = t[1] === "+" ? 1 : -1; if (t[0] === "a") { a = Math.max(+$("tA").min, Math.min(b - 1, a + d)); trimmed(a); } else { b = Math.min(+$("tB").max, Math.max(a + 1, b + d)); trimmed(Math.max(a, b - 2)); } return; }
    const r = e.target.closest("[data-reason]")?.dataset.reason;
    if (r) { pask.note = $("pReasons").querySelector("input").value; pask.reasons = pask.reasons.includes(r) ? pask.reasons.filter((x) => x !== r) : [...pask.reasons, r]; e.target.setAttribute("aria-pressed", pask.reasons.includes(r)); return; }
    const act = e.target.closest("[data-do]")?.dataset.do;
    if (act === "undo") {
      const k = key(cur);
      await judge(cur, "clear");
      asking.delete(k);
      // The player may have been closed or moved on while waiting.
      if (isOpen(k)) { pask = null; reasonsBox(); }
      draw();
    }
    if (act === "done") return pdone();
  }));
  const pdone = async () => { const k = key(cur); if (await finishAsk(k, $("pReasons").querySelector("input").value)) { if (isOpen(k)) next(1); else draw(); } };
  function close() { D.close(); }
  D.addEventListener("close", () => {
    V.pause(); if (!cur) return;
    const k = key(cur); cur = null; draw();
    if (document.activeElement === document.body) [...$("wall").children].find((n) => n.row === k)?.querySelector("button")?.focus({ preventScroll: true });
  });
  $("pClose").addEventListener("click", close);
  function next(dir) {
    if (!cur) return;
    if (cur.found) return close();
    const pile = ["good", "bad"].includes(tab) ? tab : "new";
    // The open one is always in the list, even when a refresh took it off the wall.
    const list = [cur, ...W.moments.filter((m) => (!stream || m.vod_id === stream) && !isOpen(key(m)) && m.state === pile)].sort((x, y) => (y.score ?? 0) - (x.score ?? 0) || x.start - y.start);
    const i = list.indexOf(cur), n = list[i + dir] || (dir > 0 && cur.state !== pile ? list.find((m) => m !== cur) : null);
    if (n) open(n); else { close(); toast("That's all of them."); }
  }
  // One press at a time, so a double click can't make two clips. The player may be closed or moved on while it's sending.
  // It stays locked a moment longer, or the second click of a quick double click would land on the next clip.
  let sending = false;
  const once = (fn) => guard(async () => { if (sending || !cur) return; sending = true; try { await fn(cur); } finally { setTimeout(() => { sending = false; }, 350); } });
  const pBad = once(async (m) => { if (pask || m.found) return; await judge(m, "bad"); const box = { reasons: [], note: "" }; asking.set(key(m), box); if (!isOpen(key(m))) return draw(); pask = box; reasonsBox(); $("pReasons").scrollIntoView({ block: "nearest" }); });
  const pGood = once(async (m) => { if (m.found) return; asking.delete(key(m)); await judge(m, "good"); if (isOpen(key(m))) next(1); else draw(); });
  const pMake = once(async (m) => { asking.delete(key(m)); await make(m, a, b, document.querySelector("[name=layout]:checked").value); if (isOpen(key(m))) next(1); });
  $("pBad").addEventListener("click", pBad); $("pGood").addEventListener("click", pGood); $("pMake").addEventListener("click", pMake);
  const playIcon = () => $("pPlay").classList.toggle("paused", V.paused);
  $("pPlay").addEventListener("click", () => (V.paused ? V.play().catch(() => {}) : V.pause()));
  V.addEventListener("play", playIcon); V.addEventListener("pause", playIcon);
  V.addEventListener("timeupdate", () => { if (cur && !V.seeking && (V.currentTime >= b || V.currentTime < a - 0.6)) V.currentTime = a; });
  for (const on of ["loadedmetadata", "error"]) V.addEventListener(on, () => { if (cur) noPicture(); });
  // The same keys work on the wall: arrows pick a card, letters rate it.
  document.addEventListener("keydown", (e) => {
    if (!W || document.querySelector("dialog[open]") || e.ctrlKey || e.metaKey || e.altKey || e.target.matches("input,textarea,select,video") || !["new", "good", "bad"].includes(tab)) return;
    const cards = [...$("wall").querySelectorAll(".card[data-k]")]; if (!cards.length) return;
    const now = document.activeElement?.closest?.(".card[data-k]"), i = cards.indexOf(now), k = e.key.length === 1 ? e.key.toLowerCase() : e.key;
    if (k === "ArrowRight" || k === "ArrowLeft") { e.preventDefault(); const c = cards[i < 0 ? 0 : Math.max(0, Math.min(cards.length - 1, i + (k === "ArrowRight" ? 1 : -1)))]; c.querySelector(".shot").focus(); c.scrollIntoView({ block: "nearest" }); return; }
    const b = now && { g: "good", b: "bad", m: "make", u: "undo" }[k]; if (!b) return;
    const btn = now.querySelector(`[data-do="${b}"]`); if (!btn) return;
    e.preventDefault(); askNext = b === "bad" ? now.dataset.k : ""; btn.click();
  });
  document.addEventListener("keydown", (e) => {
    if (!D.open || e.ctrlKey || e.metaKey || e.altKey || e.target.matches("input")) return;
    if (e.key === " " && e.target !== $("pPlay") && e.target.closest("button,a,summary")) return;  // Space presses the button it's on
    const f = { g: pGood, b: pBad, m: pMake, ArrowRight: () => next(1), ArrowLeft: () => next(-1), " ": () => $("pPlay").click() }[e.key.length === 1 ? e.key.toLowerCase() : e.key];
    if (f) { e.preventDefault(); if (!e.repeat) f(); }
  });
  $("pReasons").addEventListener("keydown", (e) => { if (e.key === "Enter" && e.target.matches("input")) { e.preventDefault(); guard(pdone)(); } });

  // ------------------------------------------------------------ voices: settings, and a line on one clip
  const VD = $("voices");
  let vs = null, vclip = null, vp = "", vurl = "";
  const vsel = () => vs.providers.find((p) => p.id === vp);
  const verr = (m) => { $("vErr").textContent = m || ""; };
  async function openVoices(clip) {
    vs = await api("/api/wall/voices"); vp = vs.provider; vclip = clip || null; verr();
    $("vTitle").textContent = clip ? "Add a voice" : "Voices";
    $("vSay").hidden = !clip; $("vText").maxLength = vs.max_chars; $("vText").value = clip?.voice?.text || ""; $("vAt").value = clip?.voice?.at || 0;
    $("vGo").textContent = clip ? "Put it on the clip" : "Use this voice"; $("vOff").hidden = !clip?.voice;
    drawVoices(); if (!VD.open) VD.showModal(); (clip ? $("vText") : $("vClose")).focus(); await loadVoices();
  }
  const signup = { fish: ["fish.audio", "https://fish.audio/app/api-keys/"], azure: ["the Azure portal", "https://portal.azure.com/"], elevenlabs: ["elevenlabs.io", "https://elevenlabs.io/app/settings/api-keys"] };
  function drawVoices() {
    $("vProviders").innerHTML = vs.providers.map((p) => `<label class="vp"><input type="radio" name="vp" value="${esc(p.id)}"${p.id === vp ? " checked" : ""}><b>${esc(p.name)}</b><em class="${p.ready ? "" : "no"}">${p.needs_key ? (p.ready ? "Connected" : "Needs a key") : ""}</em><small>${esc(p.about)}</small></label>`).join("");
    const p = vsel(), [site, url] = signup[vp] || [];
    let s = "";
    if (p.needs_key) {
      s = p.ready ? `<p>Your key is saved on this computer only. <button class="quiet" type="button" data-v="forget">Disconnect</button></p>`
        : `<p>Get a key from <a href="${url}" target="_blank" rel="noopener noreferrer">${esc(site)}</a>, then paste it here. It stays on this computer.</p><input id="vKey" type="password" autocomplete="off" spellcheck="false" aria-label="Key" placeholder="Paste your key">${vp === "azure" ? `<input id="vRegion" type="text" autocomplete="off" spellcheck="false" aria-label="Region" placeholder="Region, like eastus" value="${esc(vs.azure_region)}">` : ""}<button class="btn" type="button" data-v="connect">Connect</button>`;
      if (vp === "fish" && p.ready) s += `<label class="check"><input type="checkbox" id="vPaid"${vs.fish_paid ? " checked" : ""}> Use the paid model (spends your Fish credit)</label>`;
      if (p.ready && (vp === "elevenlabs" || (vp === "fish" && vs.fish_paid))) s += `<p>Each Hear it and each clip uses some of your credit.</p>`;
    }
    $("vSetup").innerHTML = s;
    $("vHear").disabled = $("vGo").disabled = !p.ready;
  }
  async function loadVoices() {
    const want = vp, p = vsel(); $("vPick").hidden = true; if (!p.ready) return;
    try {
      const { voices } = await api(`/api/wall/voices/${encodeURIComponent(want)}`); if (vp !== want) return;
      const cur = vclip?.voice && vclip.voice.provider === want ? vclip.voice.voice : p.voice;
      if (cur && !voices.some((v) => v.id === cur)) voices.unshift({ id: cur, name: cur, detail: "saved" });
      $("vVoice").innerHTML = voices.map((v) => `<option value="${esc(v.id)}"${v.id === cur ? " selected" : ""}>${esc(v.name)}${v.detail ? ` (${esc(v.detail)})` : ""}</option>`).join("");
      $("vPick").hidden = !voices.length;
    } catch (e) { if (vp === want) verr(e.message); }
  }
  const vguard = (fn) => async (e) => { e.preventDefault(); verr(); try { await fn(e); } catch (x) { if (x.message !== "Locked") verr(x.message); } };
  const vsave = async (extra) => { vs = await api("/api/wall/voices", { provider: vp, ...extra }); drawVoices(); };
  $("voicesBtn").addEventListener("click", guard(() => openVoices(null)));
  $("vClose").addEventListener("click", () => VD.close());
  VD.addEventListener("click", (e) => { if (e.target === VD) VD.close(); });
  VD.addEventListener("close", () => $("vAudio").pause());
  $("vProviders").addEventListener("change", (e) => { vp = e.target.value; verr(); drawVoices(); document.querySelector(`[name=vp][value="${vp}"]`).focus(); $("vSetup").scrollIntoView({ block: "nearest", behavior: "smooth" }); loadVoices(); });
  $("vSetup").addEventListener("click", (e) => {
    const a = e.target.dataset.v; if (!a) return;
    vguard(async () => {
      if (a === "forget") { await vsave({ key: "" }); $("vPick").hidden = true; return; }
      const key = $("vKey").value.trim(); if (!key) return verr("Paste your key first.");
      await vsave({ key, ...(vp === "azure" ? { region: $("vRegion").value } : {}) }); await loadVoices();
    })(e);
  });
  $("vSetup").addEventListener("change", (e) => { if (e.target.id === "vPaid") { const paid = e.target.checked; vguard(() => vsave({ paid }))({ preventDefault() {} }); } });
  $("vHear").addEventListener("click", vguard(async () => {
    const b = $("vHear"); b.disabled = true; b.textContent = "One second";
    try {
      const r = await reach("/api/wall/voices/preview", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ provider: vp, voice: $("vVoice").value, text: (vclip && $("vText").value.trim()) || "No way that just happened. Watch this." }) });
      if (r.status === 401) return lock();
      if (!r.ok) throw new Error((await r.json().catch(() => ({}))).error || "That didn't work. Try again.");
      if (vurl) URL.revokeObjectURL(vurl);
      vurl = URL.createObjectURL(await r.blob()); $("vAudio").src = vurl; await $("vAudio").play();
    } finally { b.disabled = !vsel().ready; b.textContent = "Hear it"; }
  }));
  $("vForm").addEventListener("submit", vguard(async () => {
    const voice = $("vPick").hidden ? "" : $("vVoice").value;
    if (vclip && !$("vText").value.trim()) return verr("Type what the voice should say.");
    $("vGo").disabled = true;
    try {
      await vsave(voice ? { voice } : {});
      if (vclip) { await api("/api/wall/voice", { clip_id: vclip.id, provider: vp, voice, text: $("vText").value, at: +$("vAt").value || 0 }); toast("Adding the voice. The clip updates in a moment."); load(); }
      else toast("Saved.");
      VD.close();
    } finally { $("vGo").disabled = !vsel().ready; }
  }));
  $("vOff").addEventListener("click", vguard(async () => { await api("/api/wall/voice", { clip_id: vclip.id, provider: vp, text: "" }); VD.close(); toast("Taking the voice off."); load(); }));

  // ------------------------------------------------------------ posting: line up a clip, see the schedule, connect services
  const places = { youtube: "YouTube", tiktok: "TikTok", instagram: "Instagram" };
  const uploads = { youtube: "https://www.youtube.com/upload", tiktok: "https://www.tiktok.com/upload", instagram: "https://www.instagram.com/" };
  const day = (t) => { const d = new Date(t * 1000), n = new Date(), o = Math.round((new Date(d).setHours(0, 0, 0, 0) - n.setHours(0, 0, 0, 0)) / 864e5); return o === 0 ? "Today" : o === 1 ? "Tomorrow" : o === -1 ? "Yesterday" : d.toLocaleDateString([], { weekday: "long", month: "long", day: "numeric" }); };
  const clock = (t) => new Date(t * 1000).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  // Posts that didn't go out, or might not have, and that no later try has made up for.
  const isBad = (p) => p.status === "failed" || p.status === "unknown";
  const missed = () => P.posts.filter((p) => isBad(p) && !P.posts.some((q) => q !== p && !isBad(q) && q.clip_id === p.clip_id && q.platform === p.platform && q.account === p.account && q.when >= p.when));
  const lined = (c) => {
    const bad = missed().find((x) => x.clip_id === c.id);
    if (bad) return `<button class="stamp wide missed" type="button" data-do="why" data-id="${esc(bad.id)}">${bad.status === "failed" ? "Didn't post to" : "May not have posted to"} ${esc(places[bad.platform] || bad.account)}</button>`;
    const p = P.posts.filter((x) => x.clip_id === c.id && !isBad(x)).sort((x, y) => y.when - x.when)[0], old = P.posts.find((x) => x.clip_id === c.id && behind(x)); return (p ? `<span class="stamp wide">${p.status === "posted" ? `Posted to ${esc(places[p.platform] || p.account)}` : p.status === "ready" ? `Ready for ${esc(places[p.platform] || p.account)}` : `${esc(day(p.when))}, ${esc(clock(p.when))}`}</span>` : "") + (old ? `<button class="stamp wide missed" type="button" data-do="why" data-id="${esc(old.id)}">${esc(holder(old))} has the version from before your last change</button>` : "");
  };
  // Handed over with a video that has been changed since. Nothing is sent again by itself.
  const behind = (p) => p.older_version === true && p.status === "handed";
  const holder = (p) => p.service_name || "The service";
  const binned = (p) => /^You threw this clip away/.test(p.note || "");
  const via = (p) => (p.service === "reminder" ? `${places[p.platform]}, you tap Post` : `${places[p.platform] || p.account}: ${p.account}${p.service_name ? `, by ${p.service_name}` : ""}`);

  function status(p) {
    const s = { scheduled: p.note ? ["", p.note] : p.service === "reminder" ? ["", "CutLoop will remind you"] : ["", "Waiting its turn"], posting: ["", "Sending it now"], handed: ["good", `${holder(p)} has it${p.note ? `. ${p.note}` : p.when * 1000 > Date.now() ? " and will post it, even with this PC off" : ". Checking that it went out"}`], ready: ["good", "Ready for you to post"], posted: ["good", p.note || "Posted"], failed: ["bad", p.note], unknown: ["bad", p.note] }[p.status] || ["", p.status];
    return `<span class="st ${s[0]}">${esc(s[1])}</span>`;
  }
  // How a post did against this account's normal post
  const count = (n) => Number(n).toLocaleString();
  const big = (x) => (x >= 10 ? Math.round(x) : x);
  let counting = "";
  function seen(p) {
    const s = p.seen; if (p.status !== "posted" || !s) return "";
    if (counting === p.id) return `<form class="count" data-count="${esc(p.id)}"><input type="text" maxlength="300" aria-label="Views, or a link to the post" placeholder="1,200 or the post's link"><button class="btn go">Save</button><button class="btn" type="button" data-post="nocount">Cancel</button></form>`;
    if (s.views == null) return "";
    const how = s.times == null ? (s.early ? "Still new, so count it again in a couple of days." : "") : `${s.beat ? `${big(s.times)}× your usual` : s.times < 0.67 ? "Under your usual" : "About your usual"} (${count(Math.round(s.usual))})`;
    return `<span class="st ${s.beat ? "good" : ""}"><b class="n">${count(s.views)} ${s.views === 1 ? "view" : "views"}</b> ${esc(how)}</span><small>${s.by === "you" ? "You typed this in" : "Read from the post's page"}, ${esc(day(s.at).toLowerCase())}</small>`;
  }
  function postRow(p) {
    const b = (what, label, c = "quiet") => `<button class="${c}" type="button" data-post="${what}">${label}</button>`;
    const act = { scheduled: b("cancel", "Cancel"), handed: b("cancel", "Cancel"), ready: b("help", "Post it", "btn go") + b("cancel", "Skip"), failed: (binned(p) ? "" : b("again", "Try again")) + b("cancel", "Remove"), unknown: b("done", "It's posted") + b("again", "Try again") + b("cancel", "Remove"), posted: (/^https:/.test(p.url) ? `<a class="quiet" href="${esc(p.url)}" target="_blank" rel="noopener noreferrer">Watch it</a>` : "") + (counting === p.id ? "" : b("count", p.seen?.views == null ? "Add views" : "Update views")) }[p.status] || "";
    return `<li class="post" data-id="${esc(p.id)}"><time>${esc(p.status === "posted" || isBad(p) ? new Date(p.when * 1000).toLocaleDateString([], { month: "short", day: "numeric" }) : clock(p.when))}</time>${p.thumb ? `<img loading="lazy" alt="" src="${esc(p.thumb)}">` : "<span></span>"}<div><b>${esc(p.title || p.clip_title || "A clip that was deleted")}</b><small>${esc(via(p))}</small>${p.seen?.views == null || counting === p.id ? status(p) : ""}${behind(p) ? `<small class="warn">${esc(holder(p))} has the version from before your last change. To send the new one, ${["youtube", "vidiq"].includes(p.service) ? `delete it on ${p.service === "youtube" ? "YouTube" : "vidIQ's site"}, then cancel it here` : "cancel this"} and post the clip again.</small>` : ""}${seen(p)}</div><div class="do">${act}</div></li>`;
  }
  function topPosts(done) {
    const t = P.top; if (!t || !done.length) return "";
    const best = t.posts.map((id) => done.find((p) => p.id === id)).filter(Boolean);
    const need = t.need.length ? `Add views to ${t.need.map((n) => `${n.more} more ${n.where} ${n.more === 1 ? "post" : "posts"}`).join(" and ")} that ${t.need.length === 1 && t.need[0].more === 1 ? "is" : "are"} at least two days old, and I can tell what's normal for you there.` : "";
    const say = best.length ? "" : t.ready ? "Nothing has clearly beaten your usual yet." : t.need.length ? "" : "Add views to your posts and the ones that beat your usual show up here.";
    return `<section><h3>Beat your usual</h3>${best.length ? `<ol class="best">${best.map((p) => `<li><span class="x">${big(p.seen.times)}×</span>${p.thumb ? `<img loading="lazy" alt="" src="${esc(p.thumb)}">` : "<span></span>"}<div><b>${esc(p.title || p.clip_title || "A clip that was deleted")}</b><small>${count(p.seen.views)} views on ${esc(places[p.platform] || p.account)}. Your usual is ${count(Math.round(p.seen.usual))}.</small></div></li>`).join("")}</ol>` : ""}${say || need ? `<p class="note">${esc([say, need].filter(Boolean).join(" "))}</p>` : ""}</section>`;
  }
  function drawCal() {
    $("cal").hidden = tab !== "posts"; if (tab !== "posts") return;
    if ($("cal").contains(document.activeElement) && document.activeElement.matches("input")) return;
    const bad = missed(), open = P.posts.filter((p) => p.status !== "posted" && !bad.includes(p)).sort((x, y) => x.when - y.when), done = P.posts.filter((p) => p.status === "posted").sort((x, y) => y.when - x.when);
    const days = []; for (const p of open) { const d = day(p.when); if (days.at(-1)?.[0] !== d) days.push([d, []]); days.at(-1)[1].push(p); }
    const on = P.services.filter((s) => s.connected && s.id !== "reminder").map((s) => s.name);
    fill($("cal"), `<div class="top2"><span>${on.length ? `Posting with ${esc(on.join(", "))} and free reminders.` : "Using free reminders. Connect a service to have clips post by themselves."}</span><button class="btn" type="button" id="calServices">Connect services</button></div>`
      + (bad.length ? `<section><h3>Needs you</h3><ul>${bad.map(postRow).join("")}</ul></section>` : "")
      + (days.map(([d, l]) => `<section><h3>${esc(d)}</h3><ul>${l.map(postRow).join("")}</ul></section>`).join("") || (bad.length ? "" : `<p class="empty">Nothing lined up. Tap Post it on a finished clip.</p>`))
      + topPosts(done)
      + (done.length ? `<section><h3>Posted</h3><ul>${done.slice(0, 40).map(postRow).join("")}</ul></section>` : ""));
  }
  let told = new Set(), toldBad = null;
  const hushed = (name) => (store.get(name) || "").split(",").filter(Boolean);
  const hush = (name, ids) => store.set(name, [...new Set([...hushed(name), ...ids])].slice(-200).join(","));
  const unread = () => { const quiet = hushed("cl.hushposts"); return missed().filter((p) => !quiet.includes(p.id) && !binned(p)); };
  function drawMissed() {
    const l = unread();
    $("missed").hidden = !l.length;
    if (l.length) fill($("missed"), `<span><b>${plural(l.length, "post")}</b> ${l.every((p) => p.status === "failed") ? "didn't go out." : "may not have gone out."}</span><button class="btn" type="button" data-why="1">See why</button><button class="quiet" type="button" data-hush="1">Dismiss</button>`);
    // Only what went wrong while the page was open pops up, not old news on every visit.
    if (toldBad && "Notification" in window && isSecureContext && Notification.permission === "granted") for (const x of l) if (!toldBad.has(x.id)) { try { new Notification(x.status === "failed" ? "A post didn't go out" : "A post may not have gone out", { body: `${x.title || x.clip_title || "A clip"} on ${places[x.platform] || x.account}.`, icon: "/static/icon.svg", tag: x.id }).onclick = () => { window.focus(); openMissed(x.id); }; } catch { /* some phones don't allow it */ } }
    toldBad = new Set(missed().map((x) => x.id));
  }
  function openMissed(id) {
    tab = "posts"; draw();
    const row = [...$("cal").querySelectorAll(".post")].find((x) => x.dataset.id === id) || $("cal");
    row.scrollIntoView({ block: "center" }); row.querySelector("button")?.focus({ preventScroll: true });
  }
  $("missed").addEventListener("click", (e) => { if (e.target.dataset.why) openMissed(unread()[0]?.id); else if (e.target.dataset.hush) { hush("cl.hushposts", missed().map((p) => p.id)); drawMissed(); } });
  /** Services that signed CutLoop out hold their posts until somebody connects them again. */
  const signedOut = () => P.services.filter((s) => P.accounts.some((x) => x.service === s.id && x.needs_signin));
  function drawSignedOut() {
    const out = signedOut(); $("signedOut").hidden = !out.length; if (!out.length) return;
    const n = P.posts.filter((p) => p.status === "scheduled" && out.some((s) => s.id === p.service)).length;
    fill($("signedOut"), `<span><b>${esc(out.map((s) => s.name).join(" and "))}</b> signed CutLoop out${n ? `, so ${plural(n, "post")} ${n === 1 ? "is" : "are"} waiting` : ""}.</span><button class="btn" type="button" data-again="${esc(out[0].id)}">Connect again</button>`);
  }
  $("signedOut").addEventListener("click", guard(async (e) => { if (e.target.dataset.again) await openServices(e.target.dataset.again); }));
  function drawDue() {
    drawMissed(); drawSignedOut();
    const l = P.posts.filter((p) => p.status === "ready");
    $("due").hidden = !l.length;
    if (!l.length) return;
    const can = "Notification" in window && isSecureContext, p = l[0];
    fill($("due"), `<span><b>${esc(p.title)}</b> is ready for ${esc(places[p.platform])}${l.length > 1 ? `, and ${plural(l.length - 1, "more")}` : ""}.</span><button class="btn" type="button" data-help="${esc(p.id)}">Post it</button>${can && Notification.permission === "default" ? `<button class="quiet" type="button" data-allow="1">Pop up when it's time</button>` : ""}`);
    if (can && Notification.permission === "granted") for (const x of l) if (!told.has(x.id)) { try { const n = new Notification("Time to post", { body: `${x.title} is ready for ${places[x.platform]}.`, icon: "/static/icon.svg", tag: x.id }); n.onclick = () => { window.focus(); openHelp(x.id); }; } catch { /* some phones don't allow it */ } }
    told = new Set(l.map((x) => x.id));
  }
  $("due").addEventListener("click", guard(async (e) => { const d = e.target.dataset; if (d.help) openHelp(d.help); else if (d.allow) { await Notification.requestPermission(); drawDue(); } }));
  $("cal").addEventListener("click", guard(async (e) => {
    if (e.target.id === "calServices") return openServices();
    const b = e.target.closest("[data-post]"); if (!b) return;
    const id = b.closest(".post").dataset.id, what = b.dataset.post, p = P.posts.find((x) => x.id === id);
    if (what === "help") return openHelp(id);
    if (what === "count" || what === "nocount") { counting = what === "count" ? id : ""; b.blur(); drawCal(); $("cal").querySelector(".count input")?.focus(); return; }
    if (what === "again" && /may have gone out|before you try again|never said/.test(p.note) && !(await ask("Did you check it isn't up already?", "This one may have been posted. Sending it again could post it twice.", "Send it again"))) return;
    b.disabled = true;
    try { await api(`/api/wall/posting/${encodeURIComponent(id)}/${what}`, {}); } finally { b.disabled = false; }
    load();
  }));

  $("cal").addEventListener("submit", guard(async (e) => {
    const f = e.target.closest(".count"); if (!f) return; e.preventDefault();
    const text = f.querySelector("input").value.trim(); if (!text) return toast("Type how many views it has, or paste its link.");
    const go = f.querySelector(".go"); go.disabled = true; go.textContent = /^http/.test(text) ? "Looking" : "Saving";
    try { await api(`/api/wall/posting/${encodeURIComponent(f.dataset.count)}/views`, { text }); document.activeElement?.blur(); counting = ""; await load(); } finally { go.disabled = false; go.textContent = "Save"; }
  }));

  // Which AI does the writing
  const BD = $("brain"); let bs = null, bp = "";
  const bsel = () => bs.brains.find((b) => b.id === bp);
  const getit = {
    claude: ["Claude Code", "https://code.claude.com/docs/en/setup", "claude"],
    codex: ["Codex", "https://learn.chatgpt.com/docs/non-interactive-mode", "codex"],
    antigravity: ["Antigravity CLI", "https://antigravity.google/docs/install/", "agy"],
  };
  function drawBrain() {
    $("bList").innerHTML = bs.brains.map((b) => `<label class="vp"><input type="radio" name="bp" value="${esc(b.id)}"${b.id === bp ? " checked" : ""}><b>${esc(b.name)}</b><em class="${b.ready && b.installed !== false ? "" : "no"}">${b.id === "local" ? (b.installed === false ? "Not set up yet" : "") : b.ready ? (b.program ? "Ready" : "Connected") : b.program ? (b.installed ? "Not signed in" : "Not installed") : "Needs a key"}</em><small>${esc(b.about)}</small></label>`).join("");
    const b = bsel(), g = getit[bp]; let s = "";
    const out = (url, text) => `<a href="${url}" target="_blank" rel="noopener noreferrer">${esc(text)}</a>`;
    if (bp === "local" && b.installed === false) s = `<p>No AI is answering on this PC yet. Until there is one, titles come straight from what was said. <a href="/start?setup=1">Set one up</a></p>`;
    else if (g && !b.installed) s = `<p>Get it from ${out(g[1], `the ${g[0]} page`)} and sign in there. Then come back and open this again.</p>`;
    else if (g && !b.ready) s = `<p>Open a terminal, type <b>${g[2]}</b>, and sign in. CutLoop never sees your password. Then open this again.</p>`;
    else if (g && b.by_key) s = `<p>It's signed in with an API key, so each use costs money on that key.</p>`;
    else if (bp === "openrouter" && !b.ready) s = `<p>Make a key at ${out("https://openrouter.ai/settings/keys", "openrouter.ai")} and paste it here. It stays on this computer.</p><input id="bKey" type="password" autocomplete="off" spellcheck="false" aria-label="OpenRouter key" placeholder="Paste your key"><button class="btn" type="button" data-b="connect">Connect</button>`;
    else if (bp === "openrouter") s = `${b.trouble ? `<p class="err">${esc(b.trouble)}</p>` : b.today ? `<p>${b.today.used} of ${b.today.limit} free requests used today.</p>` : ""}<label for="bModel">Model</label><input id="bModel" type="text" autocomplete="off" spellcheck="false" maxlength="120" value="${esc(bs.openrouter_model)}" placeholder="Leave empty for free models"><p>If you name a paid model, it spends your OpenRouter credit.</p><p>Your key is saved on this computer only. <button class="quiet" type="button" data-b="forget">Disconnect</button></p>`;
    $("bSetup").innerHTML = s; $("bGo").disabled = !b.ready; $("bTry").disabled = !b.ready || b.installed === false;
  }
  const bshow = () => ($("bErr").textContent ? $("bErr") : $("bSay")).scrollIntoView({ block: "end" });
  const bguard = (fn) => async (e) => { e?.preventDefault(); $("bErr").textContent = $("bSay").textContent = ""; try { await fn(e); } catch (x) { if (x.message !== "Locked") $("bErr").textContent = x.message; } bshow(); };
  const bsave = (extra) => api("/api/wall/brain", { brain: bp, ...(bp === "openrouter" && $("bModel") ? { model: $("bModel").value } : {}), ...extra });
  const bload = async () => { bs = await api("/api/wall/brain"); };
  $("brainBtn").addEventListener("click", guard(async () => {
    const b = $("brainBtn"); b.disabled = true;
    try { await bload(); } finally { b.disabled = false; }
    bp = bs.brain; $("bErr").textContent = $("bSay").textContent = ""; drawBrain(); BD.showModal(); $("bClose").focus();
  }));
  $("bClose").addEventListener("click", () => BD.close());
  BD.addEventListener("click", (e) => { if (e.target === BD) BD.close(); });
  $("bList").addEventListener("change", (e) => { bp = e.target.value; $("bErr").textContent = $("bSay").textContent = ""; drawBrain(); document.querySelector(`[name=bp][value="${bp}"]`).focus(); });
  $("bSetup").addEventListener("click", (e) => {
    const a = e.target.dataset.b; if (!a) return;
    bguard(async () => {
      if (a === "forget") { await bsave({ key: "" }); await bload(); return drawBrain(); }
      const key = $("bKey").value.trim(); if (!key) throw new Error("Paste your key first.");
      e.target.disabled = true;
      try { await bsave({ key }); await bload(); drawBrain(); $("bSay").textContent = "Connected."; } finally { e.target.disabled = false; }
    })();
  });
  $("bTry").addEventListener("click", bguard(async () => {
    const b = $("bTry"), was = bs.brain; b.disabled = $("bGo").disabled = true; b.textContent = "Writing";
    try { await bsave({}); bs.brain = bp; const d = await api("/api/wall/brain/try", {}); $("bSay").textContent = `It works. It wrote "${d.title}" in ${d.seconds} seconds, and it's now your writing AI.`; }
    catch (x) { if (bs.brain !== was) { await api("/api/wall/brain", { brain: was }).catch(() => {}); bs.brain = was; } throw x; }
    finally { b.textContent = "Try it"; b.disabled = $("bGo").disabled = !bsel().ready; }
  }));
  $("bForm").addEventListener("submit", bguard(async () => {
    if (!bsel().ready) return;
    $("bGo").disabled = true; try { await bsave({}); BD.close(); toast(bp === "local" && bsel().installed === false ? "Saved. Titles come from what was said until there's an AI on this PC." : `${bsel().name} writes from now on.`.replace("On this computer writes", "The AI on this computer writes")); } finally { $("bGo").disabled = false; }
  }));

  // Titles and first lines: tap one to use it
  const chips = (list, now) => list.map((t) => `<button type="button" data-use="${esc(t)}" aria-pressed="${t === now}">${esc(t)}</button>`).join("");
  function picker(box, input, list) {
    box.innerHTML = chips(list, input.value);
    box.onclick = (e) => { const t = e.target.closest("[data-use]")?.dataset.use; if (t !== undefined) { input.value = box === $("nOpens") && input.value === t ? "" : t; box.innerHTML = chips(list, input.value); } };
    input.oninput = () => { for (const x of box.children) x.setAttribute("aria-pressed", x.dataset.use === input.value); };
  }
  const N = $("namer"); let nclip = null;
  const nshow = (i) => { picker($("nNames"), $("nName"), i.titles); picker($("nOpens"), $("nOpen"), i.openers); };
  async function openNamer(clip) {
    nclip = clip; $("nErr").textContent = $("nNote").textContent = "";
    const d = (await api(`/api/wall/posting?channel=${encodeURIComponent(W.channel)}&clip=${encodeURIComponent(clip.id)}`)).draft || {}, i = d.ideas || { titles: [], openers: [] };
    $("nName").value = d.title || clip.title; $("nOpen").value = clip.opener || "";
    if (!i.titles.length && !i.openers.length) $("nNote").textContent = "CutLoop didn't hear any words in this clip, so these two are up to you.";
    nshow(i); N.showModal(); $("nName").focus();
  }
  $("nClose").addEventListener("click", () => N.close());
  N.addEventListener("click", (e) => { if (e.target === N) N.close(); });
  $("nMore").addEventListener("click", async () => {
    const b = $("nMore"), c = nclip; b.disabled = true; b.textContent = "Writing"; $("nErr").textContent = $("nNote").textContent = "";
    try { const d = await api("/api/wall/ideas", { clip_id: c.id }); if (nclip === c) { nshow(d.ideas); $("nNote").textContent = d.note || ""; } }
    catch (x) { if (x.message !== "Locked") $("nErr").textContent = x.message; } finally { b.disabled = false; b.textContent = "Write me more"; }
  });
  $("nForm").addEventListener("submit", async (e) => {
    e.preventDefault(); $("nErr").textContent = ""; $("nGo").disabled = true;
    try { const d = await api("/api/wall/words", { clip_id: nclip.id, title: $("nName").value, opener: $("nOpen").value }); N.close(); toast(d.job_id ? "Putting the words on. It takes a moment." : "Saved."); load(); }
    catch (x) { if (x.message !== "Locked") $("nErr").textContent = x.message; } finally { $("nGo").disabled = false; }
  });

  // One clip
  const O = $("poster"); let oclip = null;
  $("oPer").innerHTML = [1, 2, 3, 4, 5, 6, 8, 10, 12].map((n) => `<option>${n}</option>`).join("");
  const picked = () => [...document.querySelectorAll("[name=owhere]:checked")].map((x) => P.accounts.find((y) => y.id === x.value)).filter(Boolean);
  async function openPost(clip) {
    oclip = clip; $("oErr").textContent = ""; $("oLoud").hidden = !clip.captions?.bleep_missing;
    P = await api(`/api/wall/posting?channel=${encodeURIComponent(W.channel)}&clip=${encodeURIComponent(clip.id)}`);
    $("oName").value = P.draft?.title || clip.title; $("oWords").value = P.draft?.caption || ""; $("oPer").value = store.get("cl.perday") || "2";
    picker($("oIdeas"), $("oName"), P.draft?.ideas?.titles || []);
    document.querySelector('[name=owhen][value="next"]').checked = true;
    $("oTtWho").value = ""; $("oTtTalk").checked = $("oTtMusic").checked = false; $("oYtWho").value = "public";
    const d = new Date(Date.now() + 36e5); $("oAt").value = new Date(d - d.getTimezoneOffset() * 6e4).toISOString().slice(0, 16);
    drawWhere((store.get("cl.where") || "").split(",")); if (!O.open) O.showModal(); $("oName").focus();
  }
  function drawWhere(on) {
    const list = [...P.accounts].sort((x, y) => y.auto - x.auto);
    $("oWhere").innerHTML = list.map((x) => `<label class="vp"><input type="checkbox" name="owhere" value="${esc(x.id)}"${on.includes(x.id) ? " checked" : ""}><b>${esc(places[x.platform] || x.name)}${x.auto ? `: ${esc(x.name)}` : ""}</b><em class="${x.auto ? "" : "no"}">${esc(x.auto ? `By itself, with ${x.service_name}` : "Free reminder")}</em></label>`).join("");
    whereChanged();
  }
  function whereChanged() {
    const l = picked(), w = document.querySelector("[name=owhen]:checked").value;
    $("oTt").hidden = !l.some((x) => x.tiktok_choices); $("oYt").hidden = !l.some((x) => x.auto && x.platform === "youtube");
    $("oFree").hidden = l.length > 0 && l.every((x) => x.auto); $("oNext").hidden = w !== "next"; $("oPick").hidden = w !== "pick";
    $("oPerNote").textContent = +$("oPer").value > 5 ? "That's a lot. Platforms have their own daily limits." : "";
    $("oGo").textContent = w === "now" ? "Post it now" : "Line it up";
  }
  O.addEventListener("change", whereChanged);
  O.addEventListener("click", (e) => { if (e.target === O) O.close(); });
  $("oClose").addEventListener("click", () => O.close());
  $("oMore").addEventListener("click", () => openServices());
  $("oForm").addEventListener("submit", async (e) => {
    e.preventDefault(); const err = (m) => { $("oErr").textContent = m; };
    err(""); const l = picked(), w = document.querySelector("[name=owhen]:checked").value;
    if (!l.length) return err("Pick at least one place to post it.");
    const at = w === "pick" ? new Date($("oAt").value).getTime() / 1000 : w; if (w === "pick" && !(at > 0)) return err("Pick a day and time.");
    $("oGo").disabled = true;
    try {
      const d = await api("/api/wall/posting", { clip_id: oclip.id, accounts: l.map((x) => x.id), when: at, per_day: +$("oPer").value, title: $("oName").value, caption: $("oWords").value, youtube_privacy: $("oYtWho").value, tiktok_privacy: $("oTtWho").value, tiktok_comments: $("oTtTalk").checked, tiktok_music: $("oTtMusic").checked });
      store.set("cl.where", l.map((x) => x.id).join(",")); store.set("cl.perday", $("oPer").value);
      O.close(); toast(w === "now" ? "On its way. See Schedule for how it goes." : `Lined up for ${day(d.at).toLowerCase().replace(/^(?!today|tomorrow)./, (c) => c.toUpperCase())}, ${clock(d.at)}.`); load();
    } catch (x) { if (x.message !== "Locked") err(x.message); } finally { $("oGo").disabled = false; }
  });

  // The free way: hand over the video and the words
  const H = $("helper"); let hp = null;
  function openHelp(id) {
    hp = P.posts.find((p) => p.id === id); if (!hp) return;
    const n = places[hp.platform], words = hp.platform === "youtube" ? `${hp.title}\n\n${hp.caption}` : hp.caption;
    $("hTitle").textContent = `Post to ${n}`; $("hWords").textContent = words;
    $("hSave").href = hp.video; $("hSave").download = `${(hp.title || "clip").replace(/[^\w\- ]+/g, "").trim() || "clip"}.mp4`;
    $("hOpenText").textContent = `Add the video on ${n}, paste the words, and post`; $("hOpen").textContent = `Open ${n}`; $("hOpen").href = uploads[hp.platform];
    $("hShare").hidden = !(navigator.canShare && navigator.canShare({ files: [new File([""], "a.mp4", { type: "video/mp4" })] }));
    if (!H.open) H.showModal();
  }
  $("hClose").addEventListener("click", () => H.close());
  H.addEventListener("click", (e) => { if (e.target === H) H.close(); });
  $("hCopy").addEventListener("click", async () => {
    try { await navigator.clipboard.writeText($("hWords").textContent); $("hCopy").textContent = "Copied"; setTimeout(() => { $("hCopy").textContent = "Copy words"; }, 1800); }
    catch { getSelection().selectAllChildren($("hWords")); toast("Press Ctrl+C to copy the words."); }
  });
  $("hShare").addEventListener("click", guard(async () => {
    const f = new File([await (await reach(hp.video)).blob()], $("hSave").download, { type: "video/mp4" });
    try { await navigator.share({ files: [f], text: $("hWords").textContent }); } catch (e) { if (e.name !== "AbortError") throw new Error("Sharing didn't work here. Save the video instead."); }
  }));
  $("hDone").addEventListener("click", guard(async () => { await api(`/api/wall/posting/${encodeURIComponent(hp.id)}/done`, {}); H.close(); toast("Nice. Marked as posted."); load(); }));

  // Services
  const S = $("services"); let sopen = "";
  /** `again` goes straight to connecting that one. */
  async function openServices(again = "") {
    P = { ...P, ...(await api(`/api/wall/posting?channel=${encodeURIComponent(W.channel)}`)) };
    sopen = P.services.some((s) => s.id === again && s.connect !== "login") ? again : ""; $("sErr").textContent = ""; drawServices(); if (!S.open) S.showModal();
    if (again) (S.querySelector("form input") || S.querySelector(`[data-s="on"][data-id="${CSS.escape(again)}"]`))?.focus();
  }
  function drawServices() {
    const need = { key: "Connect", login: "Connect", google: "Set up" };
    $("sList").innerHTML = P.services.map((s) => {
      const n = P.accounts.filter((x) => x.service === s.id), out = n.some((x) => x.needs_signin), says = (x) => `${places[x.platform] || "Other"}: ${x.name}`;
      const who = n.map((x) => `<li><span>${esc(says(x))}</span>${typeof x.auto_post === "boolean" ? `<label class="check"><input type="checkbox" data-auto="${esc(x.id)}" aria-label="Automatic posting to ${esc(says(x))}"${x.auto_post ? " checked" : ""}> Automatic posting</label>` : x.tiktok_choices ? "<small>Not for automatic posting. TikTok wants you to choose who can watch.</small>" : ""}</li>`).join("");
      let f = "";
      if (sopen === s.id && s.connect === "key") f = `<form data-form="${s.id}"><p>Make a key at <a href="${esc(s.key_page)}" target="_blank" rel="noopener noreferrer">${esc(s.key_page.replace("https://", ""))}</a>${s.id === "buffer" ? ", with uploading (assets) allowed," : ""} and paste it here. It stays on this computer.</p><input name="key" type="password" autocomplete="off" spellcheck="false" aria-label="${esc(s.name)} key" placeholder="Paste your key">${s.id === "postiz" ? `<input name="url" type="text" autocomplete="off" spellcheck="false" aria-label="Postiz address" placeholder="Your own Postiz address, or leave empty">` : ""}<div class="row"><button class="btn go">Connect</button><button class="quiet" type="button" data-s="fold">Cancel</button></div></form>`;
      if (sopen === s.id && s.connect === "google") f = `<form data-form="youtube"><p>In <a href="${esc(s.key_page)}" target="_blank" rel="noopener noreferrer">Google Cloud</a>, turn on the YouTube Data API, make an OAuth client of the type "Desktop app", and paste both parts here. A parent may need to do this with you.</p>${s.has_project ? `<p>Your project is saved. Leave these empty to use it.</p>` : ""}<input name="client_id" type="text" autocomplete="off" spellcheck="false" aria-label="Client ID" placeholder="Client ID"><input name="client_secret" type="password" autocomplete="off" aria-label="Client secret" placeholder="Client secret"><div class="row"><button class="btn go">Next</button><button class="quiet" type="button" data-s="fold">Cancel</button></div></form>`;
      if (sopen === `${s.id}>`) f = `<p>Sign in on ${s.id === "youtube" ? "Google" : esc(s.name)}, then come back here.</p><div class="row"><a class="btn go" href="${esc(slink)}" target="_blank" rel="noopener noreferrer">Open the sign-in page</a></div>`;
      const act = f || (s.id === "reminder" ? "" : out ? `<div class="row"><button class="btn go" type="button" data-s="on" data-id="${s.id}">Connect again</button><button class="quiet" type="button" data-s="off" data-id="${s.id}">Disconnect</button></div>` : s.connected ? `<div class="row"><button class="quiet" type="button" data-s="on" data-id="${s.id}">Connect again</button>${s.id === "youtube" ? "" : `<button class="quiet" type="button" data-s="refresh" data-id="${s.id}">Look for accounts again</button>`}<button class="quiet" type="button" data-s="off" data-id="${s.id}">Disconnect</button></div>` : `<div class="row"><button class="btn" type="button" data-s="on" data-id="${s.id}">${need[s.connect]}</button></div>`);
      return `<section class="svc"><header><h3>${esc(s.name)}</h3>${out ? `<em class="warn">Signed out</em>` : s.connected ? `<em>${s.id === "reminder" ? "Always on" : "Connected"}</em>` : ""}</header><p>${esc(s.about)}</p>${out ? `<p class="err">${esc(s.name)} signed CutLoop out. Connect again and the posts waiting for it carry on.</p>` : ""}${(s.connected || out) && s.id !== "reminder" ? (who ? `<ul class="accts">${who}</ul>` : "<p>No YouTube, TikTok or Instagram account found there for this channel yet.</p>") : ""}${act}</section>`;
    }).join("");
    $("sAuto").hidden = !S.querySelector("[data-auto]");
  }
  let slink = "";
  const sguard = (fn) => async (e) => { e.preventDefault?.(); $("sErr").textContent = ""; try { await fn(e); } catch (x) { if (x.message === "Locked") return S.close(); $("sErr").textContent = x.message; $("sErr").scrollIntoView({ block: "nearest" }); } };
  function sdone(d) { P = { ...P, ...d }; drawServices(); if (O.open) drawWhere(picked().map((x) => x.id)); draw(); }
  const signin = async (id, extra = {}) => { slink = (await api("/api/wall/posting/connect", { service: id, channel: W.channel, ...extra })).open; sopen = `${id}>`; drawServices(); S.querySelector("a.btn.go")?.focus(); };
  $("sClose").addEventListener("click", () => S.close());
  $("sList").addEventListener("click", (e) => {
    const d = e.target.dataset; if (!d.s) return;
    sguard(async () => {
      const id = d.id, s = P.services.find((x) => x.id === id);
      if (d.s === "fold") { sopen = ""; return drawServices(); }
      if (d.s === "on") { if (s.connect === "login") return signin(id); sopen = id; drawServices(); return S.querySelector("form input")?.focus(); }
      e.target.disabled = true;
      try {
        if (d.s === "refresh") sdone(await api("/api/wall/posting/refresh", { service: id, channel: W.channel }));
        if (d.s === "off") {
          const n = P.posts.filter((p) => p.service === id && p.status === "scheduled").length;
          if (!(await ask(`Disconnect ${s.name}?`, `${n ? `${plural(n, "post")} still waiting here won't go out unless you connect it again. ` : ""}Posts it already has still go out, but CutLoop can't check on them.${W.channels.length > 1 ? " The same goes for your other channels." : ""}`, "Disconnect"))) return;
          sdone(await api("/api/wall/posting/disconnect", { service: id, channel: W.channel }));
        }
      } finally { e.target.disabled = false; }
    })(e);
  });
  $("sList").addEventListener("change", (e) => {
    const box = e.target, id = box.dataset.auto, on = box.checked; if (!id) return;
    sguard(async () => {
      try { await api("/api/wall/posting/auto", { account: id, on }); } catch (x) { box.checked = !on; throw x; }
      for (const x of P.accounts) if (x.id === id) x.auto_post = on;
    })(e);
  });
  $("sList").addEventListener("submit", sguard(async (e) => {
    const f = e.target, id = f.dataset.form, v = Object.fromEntries(new FormData(f)), b = f.querySelector(".go");
    if (id !== "youtube" && !v.key.trim()) throw new Error("Paste your key first.");
    b.disabled = true;
    try { if (id === "youtube") await signin(id, v); else { sdone(await api("/api/wall/posting/connect", { service: id, channel: W.channel, ...v })); sopen = ""; drawServices(); toast("Connected."); } } finally { b.disabled = false; }
  }));

  // ------------------------------------------------------------ everything else on the page
  $("add").addEventListener("submit", guard(async (e) => {
    e.preventDefault();
    let u = $("link").value.trim(); if (!u) return $("link").focus();
    if (!/^https?:\/\//i.test(u) && /^[\w-]+(\.[\w-]+)+\//.test(u)) u = `https://${u}`;
    $("addBtn").disabled = true;
    try { const d = await api("/api/wall/add", { channel: W.channel, url: u }); $("link").value = ""; tab = "new"; chose = false; if (d.job_id && d.vod_id) asked.add(d.vod_id); else if (d.vod_id) stream = d.vod_id;  // it was here already
      if (d.note) toast(d.note, 6000); load(); } finally { $("addBtn").disabled = false; }
  }));
  $("pick").addEventListener("click", () => $("file").click());
  $("file").addEventListener("change", () => { if ($("file").files[0]) send($("file").files[0]); $("file").value = ""; });
  const size = (b) => (b >= 2 ** 30 ? `${(b / 2 ** 30).toFixed(1).replace(".0", "")} GB` : `${Math.ceil(b / 2 ** 20)} MB`);
  /** Why this file can't be sent from here, said before any of it is. */
  const tooBig = (f) => `This video is ${size(f.size)}. ${here || maxMb > 95 ? `CutLoop takes up to ${size(maxMb * 2 ** 20)} at a time.` : `Through your web address the limit is about ${maxMb} MB. Add it on your PC, or paste a link instead.`}`;
  function send(f) {
    if (maxMb && f.size > maxMb * 2 ** 20) { failed.set(`up-${Date.now()}`, tooBig(f)); return drawJobs(); }
    const fd = new FormData();
    for (const [k, v] of Object.entries({ channel_slug: W.channel, title: f.name.replace(/\.[^.]+$/, ""), min_sec: 15, max_sec: 60, top_k: 10 })) fd.append(k, v);
    fd.append("file", f);
    const x = new XMLHttpRequest(), id = `up-${Date.now()}`, j = { id, kind: "vod_harvest", status: "running", pct: 0, text: `Copying ${f.name}` };
    const tick = () => { live.set(id, j); drawJobs(); };
    ups.set(id, x); tick(); x.open("POST", "/api/vods/upload");
    x.upload.onprogress = (e) => { if (e.lengthComputable) { j.pct = (e.loaded / e.total) * 100; tick(); } };
    x.onabort = () => { j.stopped = true; };
    x.onloadend = () => { live.delete(id); ups.delete(id); if (j.stopped) return drawJobs(); if (x.status >= 200 && x.status < 300) { chose = false; try { asked.add(JSON.parse(x.responseText).vod.id); } catch { /* it still shows up */ } return load(); } let m = x.status === 413 ? "This video is too big to send through this address. Add it on your PC, or paste a link instead." : "The upload stopped. Try again."; try { m = JSON.parse(x.responseText).error || m; } catch { /* not JSON */ } if (x.status === 401) { m = "You were logged out, so the upload stopped. Add the video again."; lock(); } failed.set(id, m); drawJobs(); };
    x.send(fd);
  }
  const heroEl = document.querySelector(".hero");
  document.addEventListener("dragover", (e) => { if (W && e.dataTransfer?.types.includes("Files")) { e.preventDefault(); heroEl.classList.add("drag"); } });
  document.addEventListener("dragleave", (e) => { if (!e.relatedTarget) heroEl.classList.remove("drag"); });
  document.addEventListener("drop", (e) => { heroEl.classList.remove("drag"); const f = e.dataTransfer?.files[0]; if (f && W) { e.preventDefault(); send(f); } });

  $("tabs").addEventListener("click", (e) => { const t = e.target.closest("[data-tab]"); if (t) { tab = t.dataset.tab; draw(); } });
  $("streams").addEventListener("click", (e) => { const t = e.target.closest("[data-stream]"); if (t) { stream = t.dataset.stream; chose = true; draw(); } });
  $("resort").addEventListener("click", guard(async () => {
    $("resort").disabled = true;
    try { const d = await api(`/api/wall/resort?channel=${encodeURIComponent(W.channel)}`, {}); taught = 0; asking.clear(); show(d.wall); toast(d.skipped ? `Re-sorted. ${plural(d.skipped, "older stream")} must be scanned again first.` : "Re-sorted to your taste."); } finally { $("resort").disabled = false; }
  }));
  $("more").addEventListener("click", guard(async () => {
    const b = $("more"); b.disabled = true; b.textContent = "Looking";
    try {
      const d = await api(`/api/wall/resort?channel=${encodeURIComponent(W.channel)}`, {}); taught = 0;
      const looked = d.wall.vods.filter((v) => v.status === "ready" && (!stream || v.id === stream)), none = !d.wall.moments.some((m) => m.state === "new" && looked.some((v) => v.id === m.vod_id));
      if (none && !d.skipped) for (const v of looked) dry.add(v.id);
      show(d.wall);
      if (none) toast(d.skipped ? `${plural(d.skipped, "older stream")} must be scanned again first.` : `Nothing new. ${looked.length > 1 ? "These streams are" : "This stream is"} used up.`, 7000);
      else $("wall").querySelector("button")?.focus({ preventScroll: true });
    } finally { b.disabled = false; b.textContent = "Show me more"; }
  }));
  $("channel").addEventListener("change", (e) => {
    let c = e.target.value;
    if (c === "+") return location.assign("/start");
    store.set("cl.channel", c); stream = ""; chose = false; taught = 0; asking.clear(); load();
  });
  const install = async (b, part) => { b.disabled = true; try { await api("/api/setup/install", { components: [part] }); } finally { b.disabled = false; } toast("Installing. Progress is shown above the wall."); load(); };
  $("setup").addEventListener("click", guard(async (e) => { const b = e.target.closest("[data-install]"); if (b) await install(b, b.dataset.install); }));
  const dropVod = guard(async (id) => {
    const v = W.vods.find((x) => x.id === id); if (!v) return;
    if (!(await ask(`Delete “${v.title || "this stream"}”?`, "Its downloaded video goes too. Finished clips stay, but they can't be changed any more without it.", "Delete it"))) return;
    if (V.dataset.src?.includes(id)) { V.removeAttribute("src"); delete V.dataset.src; V.load(); }
    stopHover(); await api(`/api/wall/streams/${encodeURIComponent(id)}`, null, "DELETE"); load();
  });
  const halt = guard(async (b) => {
    const id = b.dataset.stop, up = ups.get(id), vod = live.get(id)?.vod_id; if (up) return up.abort();
    b.disabled = true;
    try { await api(`/api/wall/jobs/${encodeURIComponent(id)}/stop`, {}); toast("Stopped."); asked.delete(vod); } finally { b.disabled = false; load(); }
  });
  const rescan = guard(async (id) => { await api(`/api/wall/streams/${encodeURIComponent(id)}/rescan`, {}); load(); });
  const twOpen = (on) => { $("twForm").hidden = !on; $("twAsk").hidden = on; if (on) { $("twName").value = W.twitch || ""; $("twName").focus(); } };
  $("twAsk").addEventListener("click", () => twOpen(true));
  $("twNo").addEventListener("click", () => twOpen(false));
  $("twForm").addEventListener("submit", guard(async (e) => { e.preventDefault(); const name = $("twName").value.trim(); await api("/api/wall/twitch", { channel: W.channel, name, vod_id: name ? hero().id : "" }); twOpen(false); toast(name ? "Looking for the clips viewers made." : "Forgot it."); load(); }));
  $("dropStream").addEventListener("click", () => dropVod(hero().id));
  $("rescan").addEventListener("click", () => rescan(hero().id));
  // What people speak in a stream, when it was heard wrong or can't be told
  const tongues = new Intl.DisplayNames(["en"], { type: "language" });
  $("speak").innerHTML = `<option value="">Work it out</option>` + "en es pt fr de it nl pl tr ru uk ar hi bn id vi th ja ko zh sv da no fi el cs sk hu ro bg hr sr he fa ur ta te ms tl ca my km lo".split(" ").map((c) => [c, tongues.of(c)]).sort((x, y) => x[1].localeCompare(y[1])).map(([c, n]) => `<option value="${c}">${esc(n)}</option>`).join("");
  $("speak").addEventListener("change", guard(async () => {
    const v = hero(), c = $("speak").value;
    try { await api(`/api/wall/streams/${encodeURIComponent(v.id)}/language`, { language: c }); for (const x of W.vods) if (x.id === v.id) x.language = c; load(); } finally { drawReel(); }
    toast(c ? `Saved. New clips from this stream are heard as ${tongues.of(c)}. Press Scan again to pick its moments that way too.` : "Saved. CutLoop works it out the next time it listens.", 8000);
  }));
  $("work").addEventListener("click", (e) => { const d = e.target.dataset; if (d.dismiss) { failed.delete(d.dismiss); hush("cl.hushjobs", [d.dismiss]); drawJobs(); } else if (d.stop) halt(e.target); else if (d.queue) { allJobs = !allJobs; drawJobs(); } else if (d.retry) rescan(d.retry); else if (d.dropvod) dropVod(d.dropvod); });
  $("edits").addEventListener("click", guard(async (e) => { const k = e.target.dataset.forget; if (k) { W.taste = (await api("/api/wall/forget", { channel: W.channel, what: k })).taste; drawRail(); } }));
  $("forgetAll").addEventListener("click", guard(async () => { if (!(await ask("Forget what you like?", "Every Good and Bad on this channel goes. This can't be undone.", "Forget it all"))) return; await api("/api/wall/forget", { channel: W.channel, what: "moments" }); taught = 0; asking.clear(); load(); }));
  $("likeAdd").addEventListener("submit", guard(async (e) => { e.preventDefault(); let u = $("likeUrl").value.trim(); if (!u) return; if (!/^https?:\/\//i.test(u)) u = `https://${u}`; await api("/api/wall/like", { channel: W.channel, url: u }); $("likeUrl").value = ""; load(); }));
  $("liked").addEventListener("click", guard(async (e) => { const u = e.target.dataset.unlike; if (u) { await api("/api/wall/like", { channel: W.channel, url: u, remove: true }); load(); } }));
  const watch = async (body) => show((await api("/api/wall/watch", { channel: W.channel, ...body })).wall);
  $("watchAdd").addEventListener("submit", guard(async (e) => { e.preventDefault(); let u = $("watchUrl").value.trim(); if (!u) return; if (!/^https?:\/\//i.test(u)) u = `https://${u}`; await watch({ add: u }); $("watchUrl").value = ""; }));
  $("watch").addEventListener("click", guard(async (e) => { const u = e.target.dataset.unwatch; if (u) await watch({ remove: u }); }));
  $("watchToggle").addEventListener("click", guard(() => watch({ enabled: !W.watch.enabled })));

  // ------------------------------------------------------------ live updates
  let ES, up = false, tries = 0, hidAt = 0;
  // The page's only retry timer. It waits for CutLoop to open, then for live updates to come back.
  let liveT = 0;
  const later = (fn, ms) => { clearTimeout(liveT); liveT = setTimeout(() => { liveT = 0; fn(); }, ms); };
  const calmer = (first, most) => Math.min(most, first * 2 ** Math.min(tries++, 5));
  const liveSay = (ok, text) => { $("live").classList.toggle("on", ok); $("live").textContent = text; };
  // Live updates are off, so look by hand. A web address in between can cut them for good, or hold them back.
  async function check() {
    if (document.hidden) return;      // goes on when somebody looks at the page again
    if (ES.readyState === EventSource.CLOSED) listen();
    let ok = true;
    try { await refresh(); } catch { ok = false; }
    if (up || $("app").hidden) return;
    liveSay(false, ok ? "Checking now and then" : "Lost connection");
    later(check, calmer(5000, live.size ? 15000 : 60000));
  }
  function listen() {
    ES?.close(); up = false;
    const es = ES = new EventSource("/api/events");
    later(check, 8000);               // in case nothing ever comes through
    ES.addEventListener("hello", () => { up = true; tries = 0; clearTimeout(liveT); liveT = 0; noHover.clear(); liveSay(true, "Running"); soon(); });
    ES.onerror = () => { if (es !== ES || $("app").hidden) return; if (up) liveSay(false, "Lost connection"); up = false; if (!liveT) later(check, calmer(5000, 15000)); };
    ES.addEventListener("job", (e) => {
      const d = JSON.parse(e.data).data; if (!W || !d?.job_id) return;
      failed.delete(d.job_id);        // it's being tried again
      if (d.status === "running" || d.status === "queued") {
        const known = live.get(d.job_id);
        if (!known) return soon();
        const moved = known.status !== d.status;
        Object.assign(known, { status: d.status, pct: d.pct ?? known.pct, text: d.text || known.text, waiting_for: d.waiting_for ?? known.waiting_for });
        if (moved) drawJobs();
        return tick(known);
      }
      live.delete(d.job_id);
      const away = elsewhere({ channel_slug: d.channel_slug });
      if (d.status === "failed" && away) toast(`On ${away}: ${(kindName[d.kind] || "A job").toLowerCase()} didn't work.`, 7000);
      else if (d.status === "failed" && d.kind !== "vod_harvest") { failed.set(d.job_id, `${kindName[d.kind] || "A job"} didn't work: ${d.error || d.text || "unknown problem"}`); if (!d.channel_slug) anyones.add(d.job_id); }
      if (d.status === "done" && failed.size) pastFailures().catch(() => {});
      if (d.status === "done" && d.kind === "import_render") toast(away ? `Clip finished on ${away}.` : "Clip finished. It's under Finished.");
      const c = W.clips.find((x) => x.id === d.clip_id);
      if (d.status === "done" && c && (d.kind === "critique" || d.kind === "manual_edit")) toast(d.result?.clip ? `“${c.title}” is updated.${d.result.carried_over?.length ? " New clips will start this way too." : ""}` : d.result?.summary || "Nothing needed changing.", 6000);
      soon();
    });
    for (const k of ["vod", "clip", "watch", "posting", "calm", "lagged"]) ES.addEventListener(k, soon);
    // Came back from signing in: show the accounts right away.
    ES.addEventListener("posting", guard(async (e) => { if (JSON.parse(e.data).data?.status === "connected" && S.open) { await openServices(); if (O.open) drawWhere(picked().map((x) => x.id)); } }));
  }
  // For extras.js
  window.cutloop = { $, api, reach, toast, ask, esc, guard, load, time, plural, store, open, make, state: () => W, busy: () => live.size, change: () => {} };

  /** What went wrong in the last day, unless it was done again since. */
  async function pastFailures() {
    const { jobs = [] } = await api("/api/jobs?limit=60"), quiet = hushed("cl.hushjobs"), of = (j) => { const v = j.kind === "import_render" && j.payload?.vod; return v ? `${v.vod_id}|${v.start}|${v.end}` : j.clip_id; };
    for (const j of jobs) {
      if (!["import_render", "critique", "manual_edit"].includes(j.kind) || !["failed", "interrupted"].includes(j.status) || j.channel_slug !== W.channel) continue;
      if (jobs.some((o) => o.created_at > j.created_at && o.kind === j.kind && of(o) === of(j))) { failed.delete(j.id); continue; }
      if (j.finished_at < Date.now() / 1000 - 86400 || quiet.includes(j.id)) continue;
      failed.set(j.id, `${kindName[j.kind]} didn't work: ${j.status === "interrupted" ? "CutLoop was closed before it finished" : j.error || "unknown problem"}`);
    }
    drawJobs();
  }

  // ------------------------------------------------------------ opening the page
  const here = /^(localhost|127\.0\.0\.1|\[::1\])$/.test(location.hostname);
  function waiting(title, text) { $("app").hidden = $("lock").hidden = true; $("down").hidden = false; $("downT").textContent = title; $("downS").textContent = text; }
  let opening = false;
  async function start() {
    if (opening) return;
    opening = true;
    const slow = setTimeout(() => waiting("Opening CutLoop", "One moment."), 1500);
    let trouble = "";
    try {
      const st = await fetch("/api/auth/status").then((r) => r.json()).catch(() => null);
      if (typeof st?.authenticated !== "boolean") trouble = st?.error || gone;
      else if (!st.authenticated) return lock();
      else { maxMb = st.upload_max_mb || 0; await refresh(); }
    } catch (e) { if (e.message === "Locked") return; trouble = e.message; } finally { clearTimeout(slow); opening = false; }
    if (trouble) {
      if (trouble !== gone) waiting("CutLoop didn't open", trouble);
      else if (here) waiting("CutLoop isn't running", "Open it on this computer and this page will carry on by itself.");
      else waiting("Your PC isn't answering", "It may be off or asleep, or CutLoop may be closed. This page keeps checking.");
      return later(() => { if (!document.hidden) start(); }, calmer(3000, 15000));
    }
    tries = 0; listen(); pastFailures().catch(() => {});
    for (const d of kept.splice(0)) if (!d.open) d.showModal();
    // Studio sends people here to connect an account.
    if (location.hash === "#connect") { history.replaceState(null, "", location.pathname + location.search); guard(openServices)(); }
  }
  $("downGo").addEventListener("click", start);
  const back = () => {
    if (document.hidden) { hidAt = Date.now(); return; }
    if (!$("down").hidden) return start();
    if (!ES || $("app").hidden) return;
    // After a long sleep the old connection can look fine and be dead.
    if (!up) { tries = 0; later(check, 0); } else if (Date.now() - hidAt > 60000) listen();
  };
  document.addEventListener("visibilitychange", back);
  addEventListener("pageshow", (e) => { if (e.persisted && ES && !$("app").hidden) listen(); });
  start();
  if ("serviceWorker" in navigator) navigator.serviceWorker.register("/sw.js").catch(() => {});
})();
