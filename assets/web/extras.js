/* Everything behind "Change something", plus search, game mode and disk space. Uses window.cutloop from wall.js. */
(() => {
  "use strict";
  const { $, api, reach, toast, ask, esc, guard, load, time, plural, open, make, state } = window.cutloop;
  const calm = matchMedia("(prefers-reduced-motion: reduce)");
  const id = (x) => encodeURIComponent(x);
  const size = (b) => (b >= 1e9 ? `${(b / 1e9).toFixed(1)} GB` : `${Math.max(1, Math.round(b / 1e6))} MB`);
  let clip = null;                    // the clip a dialog is about, or null for "new clips"

  for (const b of document.querySelectorAll("[data-close]")) b.addEventListener("click", () => b.closest("dialog").close());
  for (const d of ["looks", "maker", "script", "shape", "extras", "older", "space"]) $(d).addEventListener("click", (e) => { if (e.target === $(d)) $(d).close(); });
  // Say what went wrong inside the dialog, where the person is looking.
  const inside = (err, fn) => async (e) => { e?.preventDefault?.(); $(err).textContent = ""; try { await fn(e); } catch (x) { if (x.message !== "Locked") { $(err).textContent = x.message; $(err).scrollIntoView({ block: "nearest" }); } } };
  const busyWhile = async (b, fn) => { b.disabled = true; try { return await fn(); } finally { b.disabled = false; } };

  // ------------------------------------------------------------ caption looks
  let L = null, pick = "";
  const show = (l) => `/api/looks/preview?channel=${id(state().channel)}&style=${id(JSON.stringify(l.style))}`;
  const eye = new IntersectionObserver((es) => { for (const x of es) { const v = x.target; if (x.isIntersecting) { if (!v.src) v.src = v.dataset.src; if (!calm.matches) v.play().catch(() => {}); } else v.pause(); } });
  async function loadLooks() { L = await api(`/api/looks?channel=${id(state().channel)}&clip=${id(clip?.id || "")}`); }
  function drawLooks() {
    eye.disconnect();
    $("lNote").textContent = clip ? `For “${clip.title}”.` : "Every new clip starts with the one you pick.";
    $("lGrid").innerHTML = L.looks.map((l) => `<div class="look${l.id === pick ? " on" : ""}" data-look="${esc(l.id)}"><button type="button" class="lpick" aria-pressed="${l.id === pick}"><video muted loop playsinline preload="metadata" data-src="${esc(show(l))}#t=0.9"></video><b>${esc(l.name)}</b></button>${l.mine ? `<span><button type="button" class="quiet" data-l="edit">Edit</button><a class="quiet" href="/api/looks/${id(l.id)}/file" download>Share</a><button type="button" class="quiet" data-l="drop">Delete</button></span>` : ""}</div>`).join("");
    for (const v of $("lGrid").querySelectorAll("video")) eye.observe(v);
    $("lUse").textContent = clip ? "Put it on this clip" : "Use it"; $("lUse").disabled = !pick; $("lAlwaysRow").hidden = !clip;
  }
  async function openLooks(c) { clip = c || null; await loadLooks(); pick = L.current || ""; $("lErr").textContent = ""; $("lAlways").checked = false; drawLooks(); if (!$("looks").open) $("looks").showModal(); $("lGrid").querySelector(".on")?.scrollIntoView({ block: "center" }); }
  $("looks").addEventListener("close", () => { for (const v of $("lGrid").querySelectorAll("video")) v.pause(); });
  // The page may still be loading when somebody is quick.
  const ready = async () => { if (!state()) await load(); if (!state()) throw new Error("CutLoop isn't answering. Is it still open?"); };
  $("looksBtn").addEventListener("click", guard(async () => { await ready(); return openLooks(null); }));
  $("lGrid").addEventListener("click", inside("lErr", async (e) => {
    const box = e.target.closest("[data-look]"); if (!box) return;
    const l = L.looks.find((x) => x.id === box.dataset.look), what = e.target.dataset.l;
    if (e.target.closest("a")) { const a = Object.assign(document.createElement("a"), { href: e.target.closest("a").href, download: "" }); a.click(); return; }
    if (what === "edit") return openMaker(l);
    if (what === "drop") { if (!(await ask(`Delete the look “${l.name}”?`, "This can't be undone.", "Delete it"))) return; await api(`/api/looks/${id(l.id)}`, null, "DELETE"); await loadLooks(); if (pick === l.id) pick = L.current || ""; return drawLooks(); }
    pick = l.id;
    for (const x of $("lGrid").children) { const on = x === box; x.classList.toggle("on", on); x.querySelector(".lpick").setAttribute("aria-pressed", on); }
    $("lUse").disabled = false;
  }));
  $("lUse").addEventListener("click", inside("lErr", () => busyWhile($("lUse"), async () => {
    const d = await api("/api/looks/use", { channel: state().channel, clip: clip?.id || "", always: !clip || $("lAlways").checked, look: pick });
    $("looks").close(); toast(!clip ? "New clips will look like this." : d.job_id ? "Changing the captions. It takes a moment." : "This clip already looks like that."); load();
  })));
  $("lOpen").addEventListener("click", () => $("lFile").click());
  $("lFile").addEventListener("change", inside("lErr", async () => {
    const f = $("lFile").files[0]; $("lFile").value = ""; if (!f) return;
    let v; try { v = JSON.parse(await f.text()); } catch { v = null; }
    if (!v?.style) throw new Error("That file isn't a caption look.");
    const d = await api("/api/looks", { name: v.name || f.name.replace(/\..*$/, ""), style: v.style }); await loadLooks(); pick = d.id; drawLooks();
    $("lGrid").querySelector(".on")?.scrollIntoView({ block: "center" });
  }));

  // Make your own
  let S = null, editing = "", showT;
  const PARTS = [
    ["font", "Font", "font"], ["font_size", "Size", "range", 50, 170, 2],
    ["color", "Words", "color"], ["highlight_color", "Lit word", "color"], ["outline_color", "Edge", "color"], ["outline", "Edge size", "range", 0, 16, 1], ["shadow", "Shadow", "range", 0, 14, 1],
    ["style", "Words show up", "pick", [["highlight", "Together, lit in turn"], ["build", "One after another"], ["karaoke", "Filling up, like karaoke"], ["pure_white", "Together, no lit word"]]],
    ["motion", "They move in", "pick", [["none", "Not at all"], ["rise", "Rising"], ["slam", "Slamming in"], ["bounce", "Bouncing"], ["shake", "Shaking"]]],
    ["words_per_chunk", "Words at once", "range", 1, 6, 1], ["active_scale", "Lit word grows", "range", 100, 150, 2],
    ["boxed", "Box", "pick", [["none", "None"], ["word", "Behind the lit word"], ["line", "Behind everything"]]], ["box_color", "Box colour", "color"],
    ["glow", "Glow", "range", 0, 24, 1], ["glow_color", "Glow colour", "color"], ["split", "Glitch", "range", 0, 16, 1], ["tilt", "Lean", "range", -12, 12, 1], ["spacing", "Letter gaps", "range", 0, 16, 1],
    ["safe_y_px", "Height on screen", "pick", [["620", "High"], ["960", "Middle"], ["1320", "Low"], ["1480", "Very low"]]],
    ["uppercase", "ALL CAPITALS", "check"], ["italic", "Slanted", "check"], ["keywords", "Colour the strongest word", "check"],
  ];
  function drawMaker() {
    $("mSet").innerHTML = PARTS.map(([k, label, kind, a, b, c]) => {
      const v = S[k], n = `name="${k}" id="m-${k}"`;
      if (kind === "font") return `<div class="two"><label for="m-font">${label}</label><span class="vrow"><select ${n}>${[...new Set([v, ...L.fonts])].map((f) => `<option${f === v ? " selected" : ""}>${esc(f)}</option>`).join("")}</select><button class="btn" type="button" id="mAdd">Add a font</button></span></div>`;
      if (kind === "range") return `<div><label for="m-${k}">${label}</label><input type="range" ${n} min="${a}" max="${b}" step="${c}" value="${esc(v)}"></div>`;
      if (kind === "color") return `<div class="col"><label for="m-${k}">${label}</label><input type="color" ${n} value="${esc(String(v).toLowerCase())}"></div>`;
      if (kind === "pick") { const l = a.some((o) => o[0] === String(v)) ? a : [[String(v), "As it is"], ...a]; return `<div><label for="m-${k}">${label}</label><select ${n}>${l.map(([x, t]) => `<option value="${esc(x)}"${x === String(v) ? " selected" : ""}>${t}</option>`).join("")}</select></div>`; }
      return `<label class="check"><input type="checkbox" ${n}${v ? " checked" : ""}> ${label}</label>`;
    }).join("");
  }
  function showMine(wait = 350) {
    clearTimeout(showT);
    showT = setTimeout(() => { const v = $("mShow"); v.src = show({ style: S }) + (calm.matches ? "#t=0.9" : ""); if (calm.matches) v.controls = true; else v.play().catch(() => {}); }, wait);
  }
  function openMaker(l) {
    editing = l?.mine ? l.id : ""; S = { ...(l || L.looks.find((x) => x.id === pick) || L.looks[0]).style };
    $("mTitle").textContent = editing ? "Change your look" : "Make my own"; $("mName").value = editing ? l.name : ""; $("mErr").textContent = "";
    drawMaker(); $("maker").showModal(); $("mTitle").scrollIntoView(); showMine(0);
  }
  $("lNew").addEventListener("click", () => openMaker(null));
  $("mSet").addEventListener("input", (e) => {
    const f = e.target, k = f.name; if (!k) return;
    S[k] = f.type === "checkbox" ? f.checked : f.type === "range" || k === "safe_y_px" ? +f.value : f.value;
    if (k === "highlight_color") S.palette = [];
    showMine();
  });
  $("mSet").addEventListener("click", (e) => { if (e.target.id === "mAdd") $("mFont").click(); });
  $("mFont").addEventListener("change", inside("mErr", async () => {
    const f = $("mFont").files[0]; $("mFont").value = ""; if (!f) return;
    const form = new FormData(); form.append("file", f, f.name);
    const r = await reach("/api/looks/font", { method: "POST", body: form }), d = await r.json().catch(() => ({}));
    if (!r.ok) throw new Error(d.error || "That font didn't work.");
    if (!L.fonts.includes(d.font)) L.fonts.unshift(d.font); S.font = d.font; drawMaker(); showMine(0);
  }));
  $("mForm").addEventListener("submit", inside("mErr", async () => {
    const d = await api("/api/looks", { id: editing, name: $("mName").value, style: S });
    $("maker").close(); await loadLooks(); pick = d.id; drawLooks(); $("lGrid").querySelector(".on")?.scrollIntoView({ block: "center" });
  }));
  $("maker").addEventListener("close", () => $("mShow").pause());

  // ------------------------------------------------------------ edit the words
  let words = [], cutting = null, fixAt = -1;
  function drawWords() {
    $("wWords").innerHTML = words.map((w, i) => { const gap = i && w.at - words[i - 1].end > 1.2 ? "<br>" : ""; return `${gap}<button type="button" data-w="${i}" class="${w.cut ? "x" : ""}${w.text !== w.heard ? " fixed" : ""}${w.swear && !w.let ? " loud" : ""}"${w.swear ? ` title="${w.let ? "Not bleeped" : "Bleeped"}"` : ""} aria-pressed="${w.cut}">${esc(w.text || "(hidden)")}</button>`; }).join(" ");
    const gone = words.filter((w) => w.cut).reduce((s, w) => s + w.end - w.at, 0), n = words.filter((w) => w.cut).length;
    $("wLen").textContent = n ? `Cutting ${plural(n, "word")}, about ${gone.toFixed(1)} seconds.` : "Nothing cut.";
    $("wUms").hidden = !words.some((w) => w.um && !w.cut); $("wLoud").hidden = !words.some((w) => w.swear);
  }
  // The same word, however it was written down. CutLoop compares them like this too.
  const plain = (s) => s.toLowerCase().replace(/[^\p{Alphabetic}\p{N}]/gu, "") || s.trim().toLowerCase();
  const mark = (i, on) => { words[i].cut = on; const b = $("wWords").querySelector(`[data-w="${i}"]`); b.classList.toggle("x", on); b.setAttribute("aria-pressed", on); };
  async function openWords(c, b) {
    clip = c; const was = b.textContent; b.disabled = true; b.textContent = "Listening";
    let d; try { d = await api(`/api/clips/${id(c.id)}/words`); } finally { b.disabled = false; b.textContent = was; }
    const fine = new Set(d.no_bleep || []);  // words somebody said to leave in the sound
    words = d.words.map((w) => ({ ...w, let: fine.has(plain(w.heard)), swear: w.bleep || fine.has(plain(w.heard)) })); $("wErr").textContent = ""; $("wFix").hidden = true; fixAt = -1; $("wGo").disabled = !words.length;
    drawWords(); if (!words.length) $("wLen").textContent = "I didn't hear any words in this clip."; $("script").showModal();
  }
  const over = (e) => { const b = document.elementFromPoint(e.clientX, e.clientY)?.closest?.("[data-w]"); return b ? +b.dataset.w : -1; };
  $("wWords").addEventListener("pointerdown", (e) => { const i = over(e); if (i < 0 || e.button) return; cutting = { from: i, on: !words[i].cut, was: words.map((w) => w.cut), moved: false }; });
  $("wWords").addEventListener("pointermove", (e) => {
    if (!cutting || e.pointerType === "touch") return; const i = over(e); if (i < 0 || (i === cutting.from && !cutting.moved)) return;
    cutting.moved = true; const [a, b] = [Math.min(i, cutting.from), Math.max(i, cutting.from)];
    words.forEach((w, k) => { const on = k >= a && k <= b ? cutting.on : cutting.was[k]; if (w.cut !== on) mark(k, on); });
  });
  addEventListener("pointerup", () => { if (cutting?.moved) { drawWords(); cutting = { done: true }; setTimeout(() => { cutting = null; }, 0); } else cutting = null; });
  $("wWords").addEventListener("click", (e) => {
    const b = e.target.closest("[data-w]"); if (!b || cutting?.done) return; const i = +b.dataset.w;
    if (e.detail === 2) { mark(i, false); drawWords(); return fix(i); }
    mark(i, !words[i].cut); drawWords(); $("wWords").querySelector(`[data-w="${i}"]`).focus();
  });
  $("wWords").addEventListener("keydown", (e) => { const b = e.target.closest("[data-w]"); if (b && (e.key === "F2" || e.key === "e")) { e.preventDefault(); fix(+b.dataset.w); } });
  function fix(i) { fixAt = i; $("wFix").hidden = false; $("wText").value = words[i].text; $("wLetRow").hidden = !words[i].swear; $("wLet").checked = words[i].let; $("wText").focus(); $("wText").select(); }
  const setFix = () => { if (fixAt >= 0) { const w = words[fixAt]; w.text = $("wText").value.trim(); if (w.swear) for (const x of words) if (plain(x.heard) === plain(w.heard)) x.let = $("wLet").checked; } $("wFix").hidden = true; const i = fixAt; fixAt = -1; drawWords(); $("wWords").querySelector(`[data-w="${i}"]`)?.focus(); };
  $("wSet").addEventListener("click", setFix);
  $("wText").addEventListener("keydown", (e) => { if (e.key === "Enter") { e.preventDefault(); setFix(); } });
  $("wUms").addEventListener("click", () => { for (const w of words) if (w.um) w.cut = true; drawWords(); });
  $("wClear").addEventListener("click", () => { for (const w of words) { w.cut = false; } drawWords(); });
  $("wForm").addEventListener("submit", inside("wErr", async () => {
    if (fixAt >= 0) setFix();
    await busyWhile($("wGo"), () => api(`/api/clips/${id(clip.id)}/words`, { words: words.map((w) => w.text), crossed: words.flatMap((w, i) => (w.cut ? [i] : [])), always: $("wAlways").checked, no_bleep: [...new Set(words.filter((w) => w.let).map((w) => w.heard))] }));
    $("script").close(); toast("Changing the clip. It takes a moment."); load();
  }));

  // ------------------------------------------------------------ shape, with the camera box
  let cam = null, moved = false, drag = null;
  const shp = () => document.querySelector("[name=shp]:checked")?.value;
  function drawCam() {
    const on = shp() === "split_facecam" || shp() === "full_facecam"; $("shBox").hidden = !on;
    $("shCam").hidden = !cam; if (cam) Object.assign($("shCam").style, { left: `${cam.x * 100}%`, top: `${cam.y * 100}%`, width: `${cam.w * 100}%`, height: `${cam.h * 100}%` });
  }
  async function openShape(c) {
    clip = c; cam = null; moved = false; $("shErr").textContent = "";
    const r = document.querySelector(`[name=shp][value="${c.shape}"]`) || document.querySelector("[name=shp]"); r.checked = true;
    const plan = (await api(`/api/clips/${id(c.id)}/source-info`)).plan, cut = plan.cuts?.[0] || { start: 0, end: 10 }, vod = plan.source_vod?.vod_id;
    $("shImg").src = `/api/clips/${id(c.id)}/source-frame?t=${((cut.start + cut.end) / 2).toFixed(1)}&w=960`;
    $("shNote").textContent = "Looking for the face."; drawCam(); $("shape").showModal();
    if (plan.composition?.cam) { cam = { ...plan.composition.cam }; $("shNote").textContent = "This is the part I'm using. Drag a new box if it's wrong."; return drawCam(); }
    const d = vod ? await api(`/api/wall/cam?vod_id=${id(vod)}&start=${cut.start}&end=${cut.end}`).catch(() => ({})) : {};
    if (clip !== c || moved) return;
    cam = d.box || null; $("shNote").textContent = cam ? "Found it. Drag a new box if it's wrong." : "I can't see a face here. Drag a box around the camera."; drawCam();
  }
  document.querySelectorAll("[name=shp]").forEach((x) => x.addEventListener("change", drawCam));
  const spot = (e) => { const b = $("shPic").getBoundingClientRect(); return [Math.max(0, Math.min(1, (e.clientX - b.left) / b.width)), Math.max(0, Math.min(1, (e.clientY - b.top) / b.height))]; };
  $("shPic").addEventListener("pointerdown", (e) => { drag = spot(e); $("shPic").setPointerCapture(e.pointerId); e.preventDefault(); });
  $("shPic").addEventListener("pointermove", (e) => { if (!drag) return; const [x, y] = spot(e), b = { x: Math.min(x, drag[0]), y: Math.min(y, drag[1]), w: Math.abs(x - drag[0]), h: Math.abs(y - drag[1]) }; if (b.w > 0.04 && b.h > 0.04) { cam = b; moved = true; drawCam(); } });
  $("shPic").addEventListener("pointerup", () => { drag = null; if (moved) $("shNote").textContent = "I'll use this box, and remember it for this streamer."; });
  $("shForm").addEventListener("submit", inside("shErr", async (e) => {
    await busyWhile(e.submitter || $("shForm").querySelector(".go"), () => api(`/api/clips/${id(clip.id)}/shape`, { shape: shp(), cam: moved ? cam : null }));
    $("shape").close(); toast("Changing the shape. It takes a moment."); load();
  }));

  // ------------------------------------------------------------ zoom, bar, name
  function openExtras(c) { clip = c; const x = c.extras || {}; $("xZoom").checked = !!x.zoom; $("xBar").checked = !!x.bar; $("xName").value = x.name || ""; $("xAlways").checked = false; $("xErr").textContent = ""; $("extras").showModal(); }
  $("xForm").addEventListener("submit", inside("xErr", async (e) => {
    const d = await busyWhile(e.submitter || $("xForm").querySelector(".go"), () => api(`/api/clips/${id(clip.id)}/extras`, { zoom: $("xZoom").checked, bar: $("xBar").checked, name: $("xName").value, always: $("xAlways").checked }));
    $("extras").close(); toast(d.job_id ? "Changing the clip. It takes a moment." : "Saved for new clips."); load();
  }));

  // ------------------------------------------------------------ older versions
  const story = (n) => { const t = /^v\d+ import$/.test(n || "") ? "" : String(n || "").replace(/^(manual|critique): /, ""); return t ? t[0].toUpperCase() + t.slice(1) : "First version"; };
  async function openOlder(c) {
    clip = c; $("vsErr").textContent = ""; const d = await api(`/api/clips/${id(c.id)}/versions`);
    const l = d.versions.filter((v) => v.version !== c.version).reverse();
    $("vsList").innerHTML = l.map((v) => `<div class="svc ver">${v.available ? `<video controls playsinline preload="metadata" src="${esc(v.media_url)}"></video>` : ""}<div><h3>Version ${v.version}</h3><p>${esc(story(v.note))}, ${esc(new Date(v.created_at * 1000).toLocaleString([], { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" }))}</p>${v.available ? `<button class="btn" type="button" data-back="${v.version}">Go back to this</button>` : `<p>Its video was cleaned up.</p>`}</div></div>`).join("") || `<p class="note">This is the only version.</p>`;
    $("older").showModal();
  }
  $("vsList").addEventListener("click", inside("vsErr", async (e) => { const v = +e.target.dataset.back; if (!v) return; await busyWhile(e.target, () => api(`/api/clips/${id(clip.id)}/restore`, { version: v })); $("older").close(); toast(`Back to version ${v}. The one you had is still in the list.`); load(); }));
  $("older").addEventListener("close", () => { $("vsList").innerHTML = ""; });

  window.cutloop.change = (what, c, b) => ({ words: () => openWords(c, b), look: () => openLooks(c), shape: () => openShape(c), extras: () => openExtras(c), older: () => openOlder(c) })[what]();

  // ------------------------------------------------------------ find something they said
  let hits = [], seekT, asked = 0;
  const seek = async () => {
    const q = $("seekFor").value.trim(), n = ++asked; $("seekOff").hidden = !q; await ready();
    if (q.length < 2) { $("found").hidden = true; $("found").innerHTML = ""; return; }
    const d = await api(`/api/wall/search?channel=${id(state().channel)}&q=${id(q)}`); if (n !== asked) return;
    hits = d.hits; $("found").hidden = false;
    $("found").innerHTML = hits.length ? `<p class="note">Said ${hits.length >= 120 ? "at least " : ""}${plural(hits.length, "time")}.</p><ul>${hits.map((h, i) => `<li data-h="${i}"><img loading="lazy" alt="" src="/media/vod/${id(h.vod_id)}/frame?t=${h.at.toFixed(1)}"><div><p>${esc(h.before)} <mark>${esc(h.said)}</mark> ${esc(h.after)}</p><small>${time(h.at)}${state().vods.length > 1 ? ` in ${esc(h.title)}` : ""}</small></div><span><button class="btn" type="button" data-s="play">Watch</button><button class="btn go" type="button" data-s="make">Make clip</button></span></li>`).join("")}</ul>`
      : `<p class="note">${d.streams ? "Nobody said that, or it was heard differently. Try one word of it." : "No stream here has been listened to yet, so there are no words to search."}</p>`;
  };
  const go = guard(seek);
  $("seekFor").addEventListener("input", () => { clearTimeout(seekT); seekT = setTimeout(go, 280); });
  $("seek").addEventListener("submit", (e) => { e.preventDefault(); clearTimeout(seekT); go(); });
  $("seekOff").addEventListener("click", () => { $("seekFor").value = ""; go(); $("seekFor").focus(); });
  $("found").addEventListener("click", guard(async (e) => {
    const what = e.target.dataset.s, li = e.target.closest("[data-h]"); if (!what) return; const h = hits[+li.dataset.h];
    const m = { vod_id: h.vod_id, start: h.start, end: h.end, peak: h.at, text: `${h.before} ${h.said} ${h.after}`.trim(), why: [], reasons: [], state: "new", taste: 0, found: true };
    if (what === "play") return open(m);
    await busyWhile(e.target, () => make(m, m.start, m.end, "auto")); e.target.textContent = "Making it"; e.target.disabled = true;
  }));

  // ------------------------------------------------------------ game mode and disk space
  function drawCalm(c) {
    $("calmRow").hidden = !c.can; $("calmOn").checked = c.on;
    $("calm").hidden = !c.waiting;
    if (c.waiting) $("calm").innerHTML = `<span><b>${c.game && c.game !== "a game" ? `${esc(c.game)} is open` : "You're in a game"}</b>, so I'm waiting until you're done.</span><button class="btn" type="button" id="calmGo">Work anyway for an hour</button>`;
  }
  let channel = "";                   // the one the search results belong to
  document.addEventListener("wall", () => {
    if (state().calm) drawCalm(state().calm);
    if (channel && channel !== state().channel) { clearTimeout(seekT); asked++; hits = []; $("seekFor").value = ""; $("found").innerHTML = ""; $("found").hidden = $("seekOff").hidden = true; }
    channel = state().channel;
  });
  $("calm").addEventListener("click", guard(async (e) => { if (e.target.id === "calmGo") { drawCalm(await api("/api/calm", { anyway: true })); $("calm").hidden = true; } }));
  $("calmOn").addEventListener("change", guard(async () => { drawCalm(await api("/api/calm", { on: $("calmOn").checked })); toast($("calmOn").checked ? "I'll wait while you play." : "I'll keep working while you play."); }));

  function drawSpace(d) {
    $("spFree").textContent = d.free_gb == null ? "" : `${Math.round(d.free_gb)} GB free on this disk.`;
    $("spLeft").innerHTML = d.leftovers ? `<h3>Leftovers, ${size(d.leftovers)}</h3><p>Clips you threw away, and old versions of clips you called Perfect.</p><button class="btn" type="button" data-sp="tidy">Clear them</button>` : `<p>${d.freed ? `Cleared ${size(d.freed)}.` : "No leftovers to clear."}</p>`;
    $("spList").innerHTML = d.streams.map((s) => `<div class="svc"><header><h3>${esc(s.title || "Untitled stream")}</h3><em>${size(s.bytes)}</em></header><p>${s.clips ? `${s.clips === 1 ? "The clip you made from it stays" : `The ${s.clips} clips you made from it stay`}, but can't be changed any more.` : "No clips made from it."}</p><button class="btn" type="button" data-sp="${esc(s.id)}">Delete the stream</button></div>`).join("");
  }
  $("spaceBtn").addEventListener("click", guard(async () => { $("spErr").textContent = ""; drawSpace(await api("/api/wall/space")); $("space").showModal(); }));
  $("space").addEventListener("click", inside("spErr", async (e) => {
    const b = e.target, what = b.dataset?.sp; if (!what) return;
    if (!(await (what === "tidy" ? ask("Clear the leftovers?", "Clips you threw away and old versions go for good.", "Clear them") : ask("Delete this stream's video?", "It goes for good. Clips you made from it stay, but they can't be changed any more.", "Delete it")))) return;
    await busyWhile(b, async () => { if (what === "tidy") return drawSpace(await api("/api/wall/space", {})); await api(`/api/wall/streams/${id(what)}`, null, "DELETE"); drawSpace(await api("/api/wall/space")); }); load();
  }));
})();
