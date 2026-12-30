(() => {
  "use strict";
  const $ = (id) => document.getElementById(id);
  const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
  const plural = (n, w) => `${n} ${w}${n === 1 ? "" : "s"}`;
  const say = (n) => { n = +n || 0; const f = (x) => (x < 10 ? x.toFixed(1).replace(/\.0$/, "") : Math.round(x)); return n >= 999.5e6 ? `${f(n / 1e9)}B` : n >= 999500 ? `${f(n / 1e6)}M` : n >= 1e4 ? `${f(n / 1e3)}k` : Math.round(n).toLocaleString("en"); };
  const size = (mb) => (mb >= 950 ? `${(mb / 1000).toFixed(1).replace(/\.0$/, "")} GB` : `${Math.max(1, Math.round(mb))} MB`);
  const safe = (u) => (/^https:\/\//i.test(u || "") ? esc(u) : "#");
  const ago = (t) => { const s = Date.now() / 1000 - t; return s < 90 ? "just now" : s < 5400 ? `${Math.round(s / 60)} minutes ago` : s < 129600 ? `${Math.max(1, Math.round(s / 3600))} hours ago` : `${Math.round(s / 86400)} days ago`; };
  const page = $("page"), here = location.pathname.replace(/\/$/, "");

  let toastT;
  function toast(m, ms = 6000) { $("toast").textContent = m; $("toast").hidden = false; clearTimeout(toastT); toastT = setTimeout(() => { $("toast").hidden = true; }, ms); }
  async function api(path, body, method) {
    let r;
    try { r = await fetch(path, { method: method || (body ? "POST" : "GET"), credentials: "same-origin", headers: body ? { "Content-Type": "application/json" } : {}, body: body ? JSON.stringify(body) : undefined }); } catch { throw new Error("CutLoop isn't answering. Is it still running?"); }
    if (r.status === 401) { lock(); throw new Error("Locked"); }
    const d = await r.json().catch(() => ({}));
    if (!r.ok) throw new Error(d.error || `Something went wrong (${r.status})`);
    return d;
  }
  const oops = (e) => { if (e.message !== "Locked") toast(e.message, 9000); };
  /** Run something with its button showing that it's busy. */
  async function busy(b, words, fn) {
    const was = b.innerHTML; b.disabled = true; b.innerHTML = `<span class="spin">${esc(words)}</span>`;
    try { return await fn(); } catch (e) { oops(e); } finally { if (b.isConnected) { b.disabled = false; b.innerHTML = was; } }
  }
  function lock() { $("app").hidden = true; $("lock").hidden = false; $("lockPass").focus(); }
  $("lock").addEventListener("submit", async (e) => {
    e.preventDefault();
    const r = await fetch("/api/auth/login", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ password: $("lockPass").value }) }).catch(() => null);
    if (r?.ok) { $("lockPass").value = ""; $("lockErr").textContent = ""; begin(); } else $("lockErr").textContent = (r && (await r.json().catch(() => ({}))).error) || "Wrong password.";
  });

  /** Install parts and show how far along it is. An install that was already running can cover some of
   *  them, so there can be more than one job, and it's only ready when all of them are. */
  async function install(components, box, done) {
    try {
      const d = await api("/api/setup/install", { components });
      const left = [...new Set([...(d.jobs || []), d.job].map((j) => j?.id || j).filter((id) => typeof id === "string"))], bad = [];
      if (!left.length) return done(true);
      for (let nth = 1, all = left.length; left.length;) {
        const { job: j } = await api(`/api/jobs/${left[0]}`).then((x) => (x.job ? x : { job: x }));
        box.innerHTML = `<p>${all > 1 ? `${nth} of ${all}. ` : ""}${esc(j.progress_text || "Starting…")}</p><div class="meter"><i style="width:${Math.max(3, Math.min(100, j.progress_pct || 0))}%"></i></div>`;
        if (j.status === "done") { bad.push(...(j.result?.failed || [])); left.shift(); nth++; continue; }
        if (["failed", "canceled", "cancelled", "interrupted"].includes(j.status)) throw new Error(j.error || "The install stopped. Try again.");
        await new Promise((r) => setTimeout(r, 1200));
      }
      if (bad.length) box.innerHTML = `<p class="err">These didn't install: ${esc(bad.map((x) => `${x.id} (${x.error})`).join(", "))}</p>`;
      done(!bad.length);
    } catch (e) { box.innerHTML = `<p class="err">${esc(e.message)}</p>`; done(false); }
  }

  // ------------------------------------------------------------------ setup
  const wand = `<svg viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="square"><path d="M4 20L15 9M18 3v5M15.5 5.5h5M20 12v3M18.5 13.5h3"/></svg>`;
  async function start() {
    const S = await api("/api/start");
    // Without the downloader nothing can look at YouTube yet, so don't say it will.
    const look = !S.tools.some((t) => t.id === "yt_dlp");
    const a = { niche: "", platforms: [], language: "", time: "", name: "" };
    const mine = (navigator.language || "en").slice(0, 2);
    const guess = S.languages.find((l) => l.id === mine) || S.languages[0];
    let at = 0, seed = Math.floor(Math.random() * 1000);
    const steps = [
      { q: "What do you want to make?", auto: ["Pick for me", look ? "I'll try to look at a few on YouTube and choose one that gives new channels a chance." : "Stream clips. CutLoop finds and cuts them for you, so it's the quickest way to a first video."], skip: () => { a.niche = ""; },
        body: () => `<div class="opts">${S.niches.map((n) => `<button type="button" data-v="${esc(n.title)}" aria-pressed="${a.niche === n.title}"><b>${esc(n.title)}</b><span>${esc(n.blurb)}</span></button>`).join("")}</div><form class="own"><input type="text" maxlength="60" aria-label="Your own idea" placeholder="Something else? Type it here"><button class="btn">Use this</button></form>`,
        pick: (v) => { a.niche = v; next(); }, own: (v) => { if (v.trim()) { a.niche = v.trim(); next(); } } },
      { q: "Where do you want to post?", auto: ["Pick for me", "YouTube and TikTok. You can add more any time."], skip: () => { a.platforms = []; }, many: true,
        body: () => `<div class="opts">${S.platforms.map((p) => `<button type="button" data-v="${p.id}" aria-pressed="${a.platforms.includes(p.id)}"><b>${esc(p.name)}</b></button>`).join("")}</div>`,
        pick: (v) => { a.platforms = a.platforms.includes(v) ? a.platforms.filter((x) => x !== v) : [...a.platforms, v]; draw(); } },
      { q: "What language are your videos in?", auto: [guess.name, "That's what this device is set to."], skip: () => { a.language = guess.id; },
        body: () => `<div class="opts small">${S.languages.map((l) => `<button type="button" data-v="${l.id}" lang="${l.id}" aria-pressed="${a.language === l.id}"><b>${esc(l.name)}</b></button>`).join("")}</div>`,
        pick: (v) => { a.language = v; next(); } },
      { q: "How much time do you have?", auto: ["Pick for me", "Two videos a week. Easy to keep up, and you can do more later."], skip: () => { a.time = "little"; },
        body: () => `<div class="opts">${S.paces.map((p) => `<button type="button" data-v="${p.id}" aria-pressed="${a.time === p.id}"><b>${esc(p.name.split(":")[0])}</b><span>${esc(p.name.split(": ")[1] || "")}, ${p.per_week} videos</span></button>`).join("")}</div>`,
        pick: (v) => { a.time = v; next(); } },
      { q: "What should it be called?", auto: ["Pick for me", "You can change it later."], skip: () => { a.name = ""; },
        body: () => `<div class="opts small" id="names"><p class="spin">Thinking of names</p></div><button class="quiet left" type="button" data-more>Show me others</button><form class="own"><input type="text" maxlength="50" aria-label="Channel name" placeholder="Or type your own"><button class="btn">Use this</button></form><p class="fine">I can't check if a name is taken. Search it on the apps before you commit.</p>`,
        after: names, pick: (v) => { a.name = v; next(); }, own: (v) => { if (v.trim()) { a.name = v.trim(); next(); } } },
    ];
    async function names() {
      const d = await api(`/api/start/names?seed=${seed}&niche=${encodeURIComponent(a.niche)}`).catch(() => ({ names: [] }));
      if ($("names")) $("names").innerHTML = d.names.map((n) => `<button type="button" data-v="${esc(n)}"><b>${esc(n)}</b></button>`).join("");
    }
    function next() { at++; at < steps.length ? draw() : build(); }
    function draw() {
      const s = steps[at];
      page.innerHTML = `<div class="ask1"><div class="reelbar" role="img" aria-label="Question ${at + 1} of ${steps.length}">${steps.map((_, i) => `<i class="${i <= at ? "on" : ""}"></i>`).join("")}</div>
        <h1 tabindex="-1">${esc(s.q)}</h1>
        <button class="auto" type="button" data-auto><b>${esc(s.auto[0])}</b><span>${esc(s.auto[1])}</span>${wand}</button>
        ${s.body()}
        <div class="foot">${s.many ? `<button class="btn go" type="button" data-next${a.platforms.length ? "" : " disabled"}>Next</button>` : ""}${at ? `<button class="quiet" type="button" data-back>Back</button>` : `<span class="fine">Five quick questions. Nothing gets posted, and you can change it all later.</span>`}</div></div>`;
      s.after?.();
    }
    page.onclick = (e) => {
      const b = e.target.closest("button"); if (!b || at >= steps.length) return;
      const s = steps[at];
      if ("auto" in b.dataset) { s.skip(); next(); focusTop(); } else if ("next" in b.dataset) { next(); focusTop(); } else if ("back" in b.dataset) { at--; draw(); focusTop(); } else if ("more" in b.dataset) { seed += 7; names(); } else if (b.dataset.v !== undefined) { const was = at; s.pick(b.dataset.v); if (at !== was) focusTop(); else page.querySelector(`[data-v="${CSS.escape(b.dataset.v)}"]`)?.focus(); }
    };
    page.onsubmit = (e) => { e.preventDefault(); if (at < steps.length) { steps[at].own?.(e.target.querySelector("input").value); focusTop(); } };
    function focusTop() { scrollTo(0, 0); page.querySelector("h1")?.focus({ preventScroll: true }); }
    async function build() {
      page.innerHTML = `<div class="ask1"><h1 class="spin" role="status">Planning your channel</h1><p class="sub">${a.niche || !look ? "This takes a second." : "I'll try to look at a few kinds of videos on YouTube to see which ones give new channels a chance. Up to 40 seconds."}</p></div>`;
      try { ready((await api("/api/start", a)).plan); } catch (e) { oops(e); at = steps.length - 1; draw(); }
    }
    function ready(p) {
      const must = S.tools.filter((t) => t.need === "must"), ai = S.tools.filter((t) => t.need === "ai"), extra = S.tools.filter((t) => t.need === "extra");
      const mb = (l) => l.reduce((n, t) => n + (t.mb || 0), 0);
      const room = S.pc.free_gb * 1000 > mb(ai) * 1.3 + 5000;
      const box = (l, id, title, why, on) => (l.length ? `<label class="check1"><input type="checkbox" value="${esc(l.map((t) => t.id).join(","))}" data-mb="${mb(l)}"${on ? " checked" : ""}${id === "must" ? " disabled" : ""}><span><b>${esc(title)}</b>, ${size(mb(l))}<small>${esc(why)}</small></span></label>` : "");
      page.onclick = page.onsubmit = null;
      page.innerHTML = `<h1>${esc(p.name)}</h1><p class="sub">${esc(p.niche)}, ${plural(p.per_week, "video")} a week, in ${esc(p.language_name)}. ${esc(p.why)}</p>
      <div class="plan" style="margin-top:24px">
        <section class="panel"><h2>First videos to make</h2><ol class="ideas" id="ideas"></ol><div class="foot"><button class="btn" id="fresh" type="button">Write me new ones</button><a href="/notes">Read how to make them</a></div></section>
        <div style="display:grid;gap:20px">
          <section class="panel"><h2>Get this computer ready</h2><p class="fine">${esc(S.pc.os)}, ${S.pc.ram_gb} GB of memory, ${esc(S.pc.gpu || "no graphics card found")}, ${S.pc.free_gb} GB free. ${esc(S.pc.can)}</p>
          ${S.needs_brew ? `<p>First, get <a href="https://brew.sh" target="_blank" rel="noopener">Homebrew</a>. CutLoop uses it on a Mac to install the video engine and the listener. Then come back here and press Download.</p>` : ""}${S.tools.length ? `<div id="tools">${box(must, "must", "What CutLoop needs", must.map((t) => t.name).join(", "), true)}${box(ai, "ai", "AI on this computer", "Free and private. Writes titles and answers your questions.", !S.pc.small && room)}${box(extra, "extra", "Obsidian", "A free app for reading CutLoop's notes. You can read them here too.", false)}</div><button class="btn go" id="get" type="button"></button><div id="prog" aria-live="polite"></div>` : `<p>Everything's already installed.</p>`}
          <a class="btn${S.tools.length ? "" : " go"}" href="/">Go to my clips</a></section>
          <section class="panel"><h2>For your channel page</h2><dl class="facts"><div><dt>About text</dt><dd>${esc(p.bio)}</dd></div><div><dt>Picture idea</dt><dd>${esc(p.picture)}</dd></div><div><dt>Posting days</dt><dd>${esc(p.days.join(", "))}</dd></div><div><dt>Posting on</dt><dd>${esc(p.platform_names.join(", "))}</dd></div></dl><p class="fine">All of this is saved in Notes, under ${esc(p.name)}. You make the accounts yourself, on each app.</p></section>
        </div></div>`;
      const ideas = (l) => { $("ideas").innerHTML = l.map((i) => `<li>${esc(i)}</li>`).join(""); };
      ideas(p.ideas); scrollTo(0, 0);
      try { localStorage.setItem("cl.channel", p.slug); } catch { /* private window */ }
      $("fresh").onclick = () => busy($("fresh"), "Writing", async () => ideas((await api("/api/start/ideas", { slug: p.slug })).plan.ideas));
      const get = $("get"); if (!get) return;
      const sum = () => { const t = [...$("tools").querySelectorAll("input:checked")]; get.textContent = t.length ? `Download ${size(t.reduce((n, i) => n + +i.dataset.mb, 0))} and install` : "Nothing picked"; get.disabled = !t.length; };
      $("tools").onchange = sum; sum();
      get.onclick = () => { const l = [...$("tools").querySelectorAll("input:checked")].flatMap((i) => i.value.split(",")); get.hidden = true; $("tools").hidden = true; install(l, $("prog"), (ok) => { if (ok) $("prog").innerHTML = "<p><b>Ready.</b> Paste a stream link on the Clips page.</p>"; else get.hidden = $("tools").hidden = false; }); };
    }
    draw();
  }

  // ------------------------------------------------------------------ numbers
  let N = null, scope = "";
  async function numbers() {
    N = await api(`/api/stats${scope ? `?channel=${encodeURIComponent(scope)}` : ""}`);
    const T = N.total, none = !N.channels.length, own = T.channels > 0, most = N.channels.some((c) => c.mine && c.newest_only);
    const add = `<form id="add" class="own"><input id="link" type="text" inputmode="url" autocomplete="off" spellcheck="false" aria-label="Channel link" placeholder="Paste your YouTube or TikTok channel link"><button class="btn go">Add channel</button><label class="check1" style="flex-basis:100%"><input type="checkbox" id="mine" checked><span>This is my channel<small>Untick it for a channel you only want to learn from. It stays out of your totals.</small></span></label></form>`;
    const talk = `<section class="panel"><h2>Tell it what you think</h2><p class="fine">What worked, what felt off, what to try. It's saved to your notes and used from then on.</p><div class="talk" id="talk">${N.talk.map((t) => `<p class="${t.who === "you" ? "you" : ""}">${esc(t.words)}</p>`).join("")}</div><form id="tell" class="tell"><label class="sr" for="words">Your message</label><textarea id="words" rows="3" maxlength="1000" placeholder="I think the short ones are boring. What should I try next?"></textarea><div class="foot"><button class="btn go">Send</button><span class="fine">${N.writer === "local" ? "Answered on this computer" : `Answered by ${esc({ openrouter: "OpenRouter", claude: "Claude Code", codex: "Codex", antigravity: "Antigravity" }[N.writer])}`}</span></div></form></section>`;
    const old = own && T.old ? `<p class="sub" style="margin-bottom:18px">${T.channels > 1 ? "Some of these" : "These"} numbers are from ${ago(T.read)}. Press Read again under a channel to get today's.</p>` : "";
    page.innerHTML = `<div class="numhead"><h1>${none ? "See how you're doing" : own ? "Your numbers" : "Channels you're watching"}</h1>${N.mine.length > 1 ? `<label class="who">Showing <select id="scope"><option value="">Everything</option>${N.mine.map((m) => `<option value="${esc(m.slug)}"${m.slug === scope ? " selected" : ""}>${esc(m.name)}</option>`).join("")}</select></label>` : ""}</div>` + (none
      ? `<p class="sub">Paste a link to your channel. CutLoop reads the public page, so there's no login and no key. It works for any channel, even one you only want to learn from.</p><div style="margin:22px 0 30px;max-width:820px">${add}</div><div style="max-width:620px">${talk}</div>`
      : `${old}${own ? `<div class="big"><div><b>${say(T.views)}</b><span>${most ? "views on the videos below" : "views, all together"}</span></div><div><b>${T.videos}</b><span>${most ? "newest videos" : T.videos === 1 ? "video" : "videos"}</span></div><div><b>${T.month}</b><span>${T.old ? "posted in the 30 days before that" : "posted in the last 30 days"}</span></div><div><b>${T.channels}</b><span>${T.channels === 1 ? "channel" : "channels"}</span></div></div>` : `<p class="sub" style="margin-bottom:24px">Add your own channel too, and this page will tell you what to do next.</p>`}
      <div class="cols"><div>
        ${own ? `<section class="panel"><h2>What to do next</h2><ul class="todo">${N.todo.map((t) => `<li><b>${esc(t.what)}</b><span>${esc(t.why)}</span></li>`).join("")}</ul></section>` : ""}
        <section class="panel"><h2>How each video did against ${own ? "your" : "its"} usual</h2><div class="chart" id="dots"></div><p class="fine">Each dot is a video. Above the dashed line beat that channel's usual. Hollow ones are under two days old and still climbing.</p>
          <details><summary>Show as a list</summary><div class="scroll"><table><thead><tr><th>Video</th><th>Posted</th><th class="n">Views</th><th class="n">Against usual</th></tr></thead><tbody>${N.videos.slice(0, 100).map((v) => `<tr><td><a href="${safe(v.url)}" target="_blank" rel="noopener">${esc(v.title)}</a></td><td>${new Date(v.posted * 1000).toLocaleDateString()}</td><td class="n">${say(v.views)}</td><td class="n">${v.times == null ? "" : v.new ? "too new" : `${v.times.toFixed(1)}×`}</td></tr>`).join("")}</tbody></table></div></details></section>
        ${own ? `<section class="panel"><h2>Views gained since you added it</h2><div class="chart" id="grow"></div></section>` : ""}
      </div><div>${talk}
        ${N.channels.map(account).join("")}
        <section class="panel"><h2>Add another channel</h2>${add}</section>
        <p class="fine">Read from public pages every six hours. YouTube rounds counts above 1,000, so these are close, not exact. Watch time is only in the app's own studio.</p></div></div>`);
    if (!none) draw2();
    const box = $("talk"); box.scrollTop = box.scrollHeight;
  }
  const draw2 = () => { dots($("dots")); if ($("grow")) grow($("grow")); };
  function account(c) {
    const left = c.enough - c.settled;
    return `<section class="panel acct"><header><h3><a href="${safe(c.url)}" target="_blank" rel="noopener">${esc(c.name)}</a></h3><span class="fine">${c.platform === "tiktok" ? "TikTok" : "YouTube"}${c.mine ? "" : ", watching"}</span></header>
      <div class="row"><span>Usual <b>${c.usual == null ? "not known yet" : `${say(c.usual)} views`}</b></span><span><b>${say(c.views)}</b> ${c.newest_only ? `on the newest ${c.videos}` : "in total"}</span>${c.week_gain == null ? "" : `<span><b>+${say(c.week_gain)}</b> ${c.old ? "in the week before that" : "this week"}</span>`}</div>
      ${c.error ? `<p class="err">I couldn't read it again. ${esc(c.error)}</p>` : ""}
      ${c.patterns.map((p) => `<div class="pat${p.times < 1 ? " less" : ""}"><b>${esc(p.what)}</b><p>${p.times >= 1 ? `${p.times.toFixed(1)} times the views of ${esc(p.than)}` : `About ${Math.round(p.times * 100)}% of the views of ${esc(p.than)}`}</p><p class="fine">${p.with} videos against ${p.without}. Luck would do this about ${p.luck < 0.01 ? "1 time in 100 or less" : `${Math.round(p.luck * 100)} times in 100`}.</p></div>`).join("")}
      ${c.patterns.length ? "" : left > 0 ? `<p>${left} more ${left === 1 ? "video" : "videos"} until I can look for patterns.</p><div class="meter"><i style="width:${Math.round((c.settled / c.enough) * 100)}%"></i></div>` : `<p>I checked length, titles, words, days and times. No pattern strong enough to trust.</p>`}
      <div class="foot"><span class="fine">Read ${ago(c.read)}</span><button class="quiet" type="button" data-read="${esc(c.id)}">Read again</button><button class="quiet" type="button" data-drop="${esc(c.id)}">Remove</button></div></section>`;
  }

  /** A tooltip that stays inside its chart. */
  function tipAt(box, x, html) { let t = box.querySelector(".tip"); if (!t) { t = document.createElement("div"); t.className = "tip"; box.append(t); } t.hidden = false; t.innerHTML = html; const w = t.offsetWidth / 2, W = box.clientWidth; t.style.left = `${Math.max(w, Math.min(W - w, x))}px`; }
  const untip = (box) => { const t = box.querySelector(".tip"); if (t) t.hidden = true; };

  function dots(box) {
    const v = N.videos.filter((x) => x.times != null).slice(0, 80).reverse();
    if (v.length < 2) { box.innerHTML = `<p class="fine">This fills in once a channel has a few videos older than two days.</p>`; return; }
    const W = box.clientWidth, H = 250, L = 46, R = 12, top = 14, base = H - 26;
    const val = v.map((x) => Math.max(0.01, x.times)), hi = Math.max(4, ...val) * 1.25, lo = Math.min(0.25, ...val) / 1.25;
    const y = (t) => base - ((Math.log(t) - Math.log(lo)) / (Math.log(hi) - Math.log(lo))) * (base - top), x = (i) => L + ((i + 0.5) / v.length) * (W - L - R);
    const marks = [0.01, 0.1, 1, 10, 100, 1000].filter((t) => t >= lo && t <= hi); if (marks.length < 3) marks.push(...[0.3, 3].filter((t) => t >= lo && t <= hi));
    const day = (t) => new Date(t * 1000).toLocaleDateString(undefined, { month: "short", day: "numeric", year: "2-digit" });
    box.innerHTML = `<svg viewBox="0 0 ${W} ${H}" role="group" aria-label="Each video's views against its channel's usual, oldest first">${marks.map((t) => `<line class="${t === 1 ? "usual" : "grid"}" x1="${L}" x2="${W - R}" y1="${y(t)}" y2="${y(t)}"/><text x="${L - 7}" y="${y(t) + 4}" text-anchor="end">${t === 1 ? "usual" : `${t}×`}</text>`).join("")}
      <text x="${L}" y="${H - 6}">${day(v[0].posted)}</text><text x="${W - R}" y="${H - 6}" text-anchor="end">${day(v.at(-1).posted)}</text>
      ${v.map((d, i) => `<a href="${safe(d.url)}" target="_blank" rel="noopener" data-i="${i}" aria-label="${esc(d.title)}, ${d.times.toFixed(1)} times usual"><circle cx="${x(i)}" cy="${y(val[i])}" r="13" fill="transparent"/><circle class="dot${d.new ? " new" : ""}" cx="${x(i)}" cy="${y(val[i])}" r="5.5"/></a>`).join("")}</svg>`;
    const show = (e) => { const a = e.target.closest?.("[data-i]"); if (!a) return untip(box); const d = v[+a.dataset.i]; tipAt(box, x(+a.dataset.i), `<b>${esc(d.title)}</b><br>${say(d.views)} views, ${d.new ? "still climbing" : `${d.times.toFixed(1)}× usual`}`); };
    box.onpointermove = show; box.onfocusin = show; box.onpointerleave = () => untip(box); box.onfocusout = () => untip(box);
  }
  function grow(box) {
    const d = N.days, day = (s) => new Date(`${s}T12:00`).toLocaleDateString(undefined, { month: "short", day: "numeric" });
    if (d.length < 2) { box.innerHTML = `<p class="fine">I started counting today. Come back tomorrow for the first bit of the line.</p>`; return; }
    const W = box.clientWidth, H = 250, L = 54, R = 16, top = 14, base = H - 26, t0 = Date.parse(d[0].day), span = Math.max(1, Date.parse(d.at(-1).day) - t0);
    const max = Math.max(1, ...d.map((p) => p.gained)), raw = max / 3, mag = 10 ** Math.floor(Math.log10(raw)), step = Math.max(1, [1, 2, 5, 10].find((k) => k * mag >= raw) * mag), top2 = Math.ceil(max / step) * step;
    const x = (p) => L + ((Date.parse(p.day) - t0) / span) * (W - L - R), y = (n) => base - (n / top2) * (base - top);
    let g = ""; for (let n = 0; n <= top2; n += step) g += `<line class="grid" x1="${L}" x2="${W - R}" y1="${y(n)}" y2="${y(n)}"/><text x="${L - 7}" y="${y(n) + 4}" text-anchor="end">${say(n)}</text>`;
    box.innerHTML = `<svg viewBox="0 0 ${W} ${H}" role="img" aria-label="Views gained, from ${day(d[0].day)} to ${day(d.at(-1).day)}: ${say(d.at(-1).gained)}">${g}<path class="line" d="M${d.map((p) => `${x(p)},${y(p.gained)}`).join("L")}"/><circle class="dot" cx="${x(d.at(-1))}" cy="${y(d.at(-1).gained)}" r="5"/><line class="hair" y1="${top}" y2="${base}" visibility="hidden"/><text x="${L}" y="${H - 6}">${day(d[0].day)}</text><text x="${W - R}" y="${H - 6}" text-anchor="end">${day(d.at(-1).day)}</text></svg>`;
    const hair = box.querySelector(".hair");
    box.onpointermove = (e) => { const px = e.clientX - box.getBoundingClientRect().left, p = d.reduce((a, b) => (Math.abs(x(b) - px) < Math.abs(x(a) - px) ? b : a)); hair.setAttribute("x1", x(p)); hair.setAttribute("x2", x(p)); hair.setAttribute("visibility", "visible"); tipAt(box, x(p), `<b>+${say(p.gained)}</b> by ${day(p.day)}`); };
    box.onpointerleave = () => { untip(box); hair.setAttribute("visibility", "hidden"); };
  }
  const events = {
    numbers() {
      page.onsubmit = (e) => {
        e.preventDefault(); const b = e.target.querySelector("button");
        if (e.target.id === "add") { const link = e.target.querySelector("input").value; if (link.trim()) busy(b, "Reading the channel", async () => { const d = await api("/api/stats", { link, mine: $("mine").checked, channel: scope || (N.mine.length === 1 ? N.mine[0].slug : "") }); await numbers(); if (d.already) toast(`${d.channel.name} was already here, so I read it again.`); }); }
        if (e.target.id === "tell") { const text = $("words").value.trim(); if (!text) return; $("words").value = ""; $("talk").insertAdjacentHTML("beforeend", `<p class="you">${esc(text)}</p>`); $("talk").scrollTop = 1e6;
          busy(b, "Thinking", async () => { try { const d = await api("/api/stats/tell", { text, channel: scope }); $("talk").insertAdjacentHTML("beforeend", `<p>${esc(d.answer)}</p>${d.notes.length ? `<div class="fine">From your notes: ${d.notes.map((n) => `<a href="/notes?open=${encodeURIComponent(n.path)}">${esc(n.title)}</a>`).join(", ")}</div>` : ""}`); $("talk").scrollTop = 1e6; } catch (x) { $("talk").lastElementChild.remove(); $("words").value = text; throw x; } }); }
      };
      page.onchange = (e) => { if (e.target.id === "scope") { scope = e.target.value; numbers().catch(oops); } };
      page.onclick = (e) => {
        const b = e.target.closest("button"); if (!b) return;
        if (b.dataset.read) busy(b, "Reading", async () => { await api(`/api/stats/${b.dataset.read}/read`, {}); await numbers(); });
        if (b.dataset.drop && confirm("Stop following this channel? The history CutLoop kept for it goes too. The channel itself isn't touched.")) busy(b, "Removing", async () => { await api(`/api/stats/${b.dataset.drop}`, null, "DELETE"); await numbers(); });
      };
      let rt; addEventListener("resize", () => { clearTimeout(rt); rt = setTimeout(() => { if (N?.channels.length) draw2(); }, 150); });
    },
    notes() {
      page.onclick = (e) => {
        const b = e.target.closest("button"); if (!b) return;
        if (b.dataset.note) open(b.dataset.note).catch(oops);
        if (b.dataset.title) { const n = L.notes.find((x) => x.title === b.dataset.title); n ? open(n.path).catch(oops) : toast("That note isn't here any more."); }
        if (b.id === "edit") editor(cur);
        if (b.id === "new") editor(null);
        if (b.id === "cancel") cur ? open(cur.path).catch(oops) : read("Library/Start here.md");
        if (b.id === "obs") busy(b, "Opening", async () => { const d = await api("/api/library/obsidian", {}); if (!d.obsidian.knows) { $("first").hidden = false; } });
        if (b.id === "getobs") { b.hidden = true; install(["obsidian"], $("obsbox"), (ok) => { if (ok) notes().catch(oops); else b.hidden = false; }); }
        if (b.id === "copy") navigator.clipboard?.writeText(L.obsidian.folder).then(() => toast("Copied.")).catch(() => toast("Copying didn't work. Select the folder and copy it by hand."));
      };
      page.onsubmit = (e) => {
        e.preventDefault(); const b = e.target.querySelector("button.go, button");
        if (e.target.id === "study") { const topic = $("topic").value; if (topic.trim()) busy(b, "Looking on YouTube", async () => { const d = await api("/api/study", { topic }); L = await api("/api/library"); shelf(); if (d.study.note) await open(d.study.note); }); }
        if (e.target.id === "editor") busy(b, "Saving", async () => { const d = await api("/api/library/note", { path: cur?.path || "", title: $("etitle")?.value || "", body: $("ebody").value }, "PUT"); L = await api("/api/library"); shelf(); await open(d.path); });
      };
      let st; page.oninput = (e) => { if (e.target.id !== "find") return; clearTimeout(st); st = setTimeout(async () => { const q = e.target.value.trim(); if (!q) return shelf(); const d = await api(`/api/library/search?q=${encodeURIComponent(q)}`).catch(() => ({ notes: [] })); if ($("find").value.trim() === q) shelf(d.notes); }, 220); };
    },
    address() {
      page.onsubmit = (e) => {
        e.preventDefault(); const f = e.target, b = f.querySelector("button");
        if (f.id === "pw") busy(b, "Locking", async () => { if ($("p1").value !== $("p2").value) throw new Error("Those two don't match."); await api("/api/auth/set-password", { password: $("p1").value }); await address(); });
        if (f.id === "go") busy(b, "Connecting", async () => { await api("/api/domain", { host: $("host").value }); await address(); });
        if (f.id === "code") busy(b, "Connecting", async () => { await api("/api/domain", { host: $("host2").value, token: $("tok").value }); await address(); });
      };
      page.onclick = (e) => {
        const b = e.target.closest("button"); if (!b) return;
        if (b.id === "getcf") { b.hidden = true; install(["cloudflared"], $("cfbox"), (ok) => { if (ok) address().catch(oops); else b.hidden = false; }); }
        // CutLoop's own window can't open an empty tab and fill it in later, so there it's a button.
        if (b.id === "login") { const w = window.ipc ? null : window.open("", "_blank"); busy(b, "Asking Cloudflare", async () => { try { const d = await api("/api/domain/login", {}); if (w) w.location = d.link; else if (!window.ipc) toast("Your browser blocked the new tab. Use the link instead."); $("loglink").innerHTML = window.ipc ? `Cloudflare's page may have opened in your browser already. If not, open it here. Log in, pick your domain and press Authorize. This page notices by itself.<br><a class="btn go" style="margin-top:10px" href="${safe(d.link)}" target="_blank" rel="noopener">Open the login page</a>` : `Log in on the page that opened, pick your domain and press Authorize. This page notices by itself. <a href="${safe(d.link)}" target="_blank" rel="noopener">Open it again</a>`; poll(); } catch (x) { w?.close(); throw x; } }); }
        if (b.id === "quick") busy(b, "Getting an address", async () => { await api("/api/domain/quick", {}); poll(); await address(); });
        if (b.id === "off") busy(b, "Turning off", async () => { await api("/api/domain/off", {}); await address(); });
      };
    },
  };

  // ------------------------------------------------------------------ notes
  let L = null, cur = null;
  const kinds = { starter: "Starter note", study: "Study", yours: "Yours" };
  /** Just enough Markdown for our own notes. Everything is escaped first. */
  function md(src) {
    const inline = (s) => esc(s).replace(/\*\*(.+?)\*\*/g, "<b>$1</b>").replace(/\[\[([^\]|#]+)(?:\|([^\]]+))?\]\]/g, (_, t, l) => `<button class="wl" type="button" data-title="${t}">${l || t}</button>`).replace(/\[([^\]]+)\]\((https:\/\/[^\s)]+)\)/g, `<a href="$2" target="_blank" rel="noopener">$1</a>`);
    const out = []; let list = "", rows = [];
    const shut = () => { if (list) { out.push(`</${list}>`); list = ""; } if (rows.length) { const [h, ...b] = rows; out.push(`<div class="scroll"><table><tr>${h.map((c) => `<th>${inline(c)}</th>`).join("")}</tr>${b.map((r) => `<tr>${r.map((c) => `<td>${inline(c)}</td>`).join("")}</tr>`).join("")}</table></div>`); rows = []; } };
    for (const l of src.split("\n")) {
      let m;
      if (l.startsWith("|")) { if (list) shut(); const c = l.split("|").slice(1, -1).map((x) => x.trim()); if (!c.every((x) => /^:?-+:?$/.test(x))) rows.push(c); continue; }
      if ((m = l.match(/^(#{1,3}) (.+)/))) { shut(); out.push(`<h${m[1].length}>${inline(m[2])}</h${m[1].length}>`); continue; }
      if ((m = l.match(/^\s*(?:[-*]|(\d+)\.) (?:\[[ x]\] )?(.+)/))) { const k = m[1] ? "ol" : "ul"; if (rows.length || list !== k) { shut(); out.push(`<${k}>`); list = k; } out.push(`<li>${inline(m[2])}</li>`); continue; }
      shut(); if (l.trim()) out.push(`<p>${inline(l)}</p>`);
    }
    shut(); return out.join("");
  }
  async function notes() {
    L = await api("/api/library"); const o = L.obsidian;
    page.innerHTML = `<h1>What CutLoop knows</h1><p class="sub">Plain notes you can read, change and add to. Your own results count more than the starter notes.</p>
      <form id="study" class="own" style="margin-top:20px;max-width:820px"><input id="topic" type="text" maxlength="80" aria-label="Topic" placeholder="Study a niche on YouTube, like chess traps"><button class="btn go">Study a niche</button></form>
      <div class="strip">${o.installed ? `<button class="btn" id="obs" type="button">Open in Obsidian</button>` : `<button class="btn" id="getobs" type="button">Install Obsidian (340 MB, free)</button><span class="fine">Optional. It shows how the notes connect. <a href="https://obsidian.md" target="_blank" rel="noopener">What is it?</a></span>`}<div id="obsbox"></div>
      <div id="first"${o.installed && !o.knows ? "" : " hidden"}><span class="fine">First time: in Obsidian choose "Open folder as vault" and pick <b>${esc(o.folder)}</b></span> <button class="quiet" id="copy" type="button">Copy the folder</button></div></div>
      <div class="shelf"><div><label class="sr" for="find">Search notes</label><input id="find" type="text" placeholder="Search notes" autocomplete="off"><button class="quiet" id="new" type="button">Write a new note</button><nav id="list" aria-label="Notes"></nav></div><article class="note1" id="note"></article></div>`;
    shelf(); await read(new URLSearchParams(location.search).get("open") || "Library/Start here.md");
  }
  const read = (p) => open(p).catch(() => open("Library/Start here.md")).catch(oops);
  function shelf(found) {
    const btn = (n) => `<button type="button" data-note="${esc(n.path)}" aria-current="${cur?.path === n.path}">${esc(n.title)}</button>`;
    if (found) { $("list").innerHTML = found.length ? found.map(btn).join("") : `<p class="fine">Nothing about that yet. Try studying it on YouTube, above.</p>`; return; }
    const g = new Map(); for (const n of L.notes) g.set(n.group, [...(g.get(n.group) || []), n]);
    const order = ["Start here", "Yours", "Studies", "Niches", "Formats", "Skills", "Platforms"], rank = (k) => (order.includes(k) ? order.indexOf(k) : 1.5);
    const openNow = cur && L.notes.find((n) => n.path === cur.path)?.group;
    $("list").innerHTML = [...g].sort((a, b) => rank(a[0]) - rank(b[0])).map(([k, l]) => (k === "Start here" ? l.map(btn).join("") : `<details${k === openNow || k === "Niches" ? " open" : ""}><summary>${esc(k)} (${l.length})</summary>${l.map(btn).join("")}</details>`)).join("");
  }
  async function open(path) {
    cur = await api(`/api/library/note?path=${encodeURIComponent(path)}`);
    const when = cur.kind === "starter" ? (cur.changed ? "Starter note, changed by you" : `Starter note, written by Claude${cur.checked ? `. Facts checked ${cur.checked}` : ". Good habits, not proven laws"}`) : cur.kind === "study" ? `Real numbers from YouTube, read ${cur.checked}` : "Yours";
    $("note").innerHTML = `<span class="kind">${esc(kinds[cur.kind])}</span><div class="md">${md(cur.body)}</div><div class="foot" style="margin-top:22px"><button class="btn" id="edit" type="button">Change this note</button><span class="fine">${esc(when)}</span></div>`;
    for (const b of $("list").querySelectorAll("[data-note]")) b.setAttribute("aria-current", b.dataset.note === path);
    if (innerWidth <= 1000 && document.activeElement?.closest?.("#list, .md")) $("note").scrollIntoView({ block: "start" });
    history.replaceState(null, "", `/notes?open=${encodeURIComponent(path)}`);
  }
  function editor(n) {
    cur = n;
    $("note").innerHTML = `<form id="editor" class="edit" style="display:grid;gap:12px">${n ? "" : `<label for="etitle">Name</label><input id="etitle" type="text" maxlength="80" required>`}<label for="ebody">${n ? esc(n.title) : "Note"}</label><textarea id="ebody" rows="18"></textarea><div class="foot"><button class="btn go">Save</button><button class="quiet" id="cancel" type="button">Cancel</button></div></form>`;
    $("ebody").value = n ? n.body.trim() : ""; ($("etitle") || $("ebody")).focus();
  }

  // ------------------------------------------------------------------ web address
  let pt, D = null;
  function poll() { clearTimeout(pt); pt = setTimeout(async () => { try { const d = await api("/api/domain"); if (d.logged_in !== D.logged_in || d.on !== D.on || d.url !== D.url || d.ready !== D.ready || d.login_error !== D.login_error) await address(); else if (d.waiting || (d.on && !(d.ready && d.url))) poll(); } catch (e) { oops(e); } }, 2000); }
  async function address() {
    D = await api("/api/domain"); const s = [D.password, D.installed, D.logged_in], now = s.indexOf(false);
    const step = (i, title, done, body) => `<li class="${s[i] ? "done" : i === now ? "" : "later"}"><div><h2>${title}</h2>${s[i] ? `<p class="fine">${done}</p>` : i === now ? body : ""}</div></li>`;
    page.innerHTML = `<h1>${D.on ? "You're online" : "Open CutLoop from anywhere"}</h1><p class="sub">${D.on ? "Open this on any phone or computer, and log in with your CutLoop password." : "Put this dashboard on your own web address, with Cloudflare. It's free if you already have a domain there, and you don't touch your router."}</p>` + (D.on
      ? `<div class="live1"><div style="display:grid;gap:12px">${D.url ? `<a href="${safe(D.url)}" target="_blank" rel="noopener">${esc(D.url.replace("https://", ""))}</a>` : `<b class="spin">Getting your address</b>`}<p>${D.ready ? "Working." : `<span class="spin">Connecting to Cloudflare</span>`} ${D.stays_on ? "It turns itself back on when CutLoop starts." : "This free address changes every time you turn it on."}</p><p>CutLoop has to stay running on this computer. Video files over 100 MB can't be uploaded through Cloudflare's free plan, so paste links or add big files at home.</p><div><button class="btn" id="off" type="button">Turn it off</button></div></div>${D.qr || ""}</div>`
      : `${D.error ? `<p class="err" style="margin-top:14px">${esc(D.error)}</p>` : ""}<ol class="do">
        ${step(0, "Set a password", "CutLoop has a password.", `<p>Anyone who finds the address will see a lock instead of your stuff.</p><form id="pw" class="own"><input id="p1" type="password" autocomplete="new-password" minlength="8" required aria-label="New password" placeholder="At least 8 characters"><input id="p2" type="password" autocomplete="new-password" required aria-label="Same password again" placeholder="Again"><button class="btn go">Set password</button></form>`)}
        ${step(1, "Get Cloudflare's program", "Installed.", `<p>It makes the connection. It comes from Cloudflare's own page.</p><div><button class="btn go" id="getcf" type="button">Install it (40 MB)</button></div><div id="cfbox"></div>`)}
        ${step(2, "Log in to Cloudflare", "Logged in.", `<p>You log in on Cloudflare's page, not here.</p><div><button class="btn go" id="login" type="button">Log in to Cloudflare</button></div><p class="fine" id="loglink">${D.waiting ? `<span class="spin">Waiting for you to finish logging in</span>` : esc(D.login_error)}</p>`)}
        <li class="${now === -1 ? "" : "later"}"><div><h2>Pick your address</h2>${now === -1 ? `<form id="go" class="own"><input id="host" type="text" autocomplete="off" spellcheck="false" autocapitalize="off" aria-label="Web address" placeholder="clips.yourdomain.com" value="${esc(D.host || "")}"><button class="btn go">Go online</button></form><p class="fine">It has to end in the domain you picked. An address that's already used for something won't be replaced.</p>` : ""}</div></li></ol>
        ${D.password && D.installed ? `<div style="max-width:820px;margin-top:14px"><details><summary>No domain? Get a free address</summary><div class="panel"><p>Cloudflare gives you a random address. It changes each time, so it's best for a quick look from your phone.</p><div><button class="btn" id="quick" type="button">Get a free address</button></div></div></details>
        <details><summary>Already made a tunnel on Cloudflare's website?</summary><div class="panel"><p>Point its public hostname at <b>http://localhost:${D.port}</b>, then paste the code here.</p><form id="code" class="tell"><label for="host2">Address</label><input id="host2" type="text" autocomplete="off" placeholder="clips.yourdomain.com"><label for="tok">Tunnel code</label><input id="tok" type="password" autocomplete="off" placeholder="eyJ…"><div><button class="btn">Go online</button></div></form></div></details></div>` : ""}`);
    if (D.waiting || (D.on && !(D.ready && D.url))) poll();
  }

  // ------------------------------------------------------------------
  const pages = { "/start": ["New channel", start], "/numbers": ["Numbers", numbers, "numbers"], "/notes": ["Notes", notes, "notes"], "/address": ["Web address", address, "address"] };
  async function begin() {
    const st = await fetch("/api/auth/status").then((r) => r.json()).catch(() => null);
    if (!st) { toast("CutLoop isn't answering. Is it still running?", 20000); return; }
    if (!st.authenticated) return lock();
    $("lock").hidden = true; $("app").hidden = false;
    const [title, run, ev] = pages[here] || pages["/start"];
    document.title = `${title} · CutLoop`;
    for (const l of document.querySelectorAll(".pages a")) if (l.getAttribute("href") === here) l.setAttribute("aria-current", "page");
    page.innerHTML = `<p class="spin" role="status">Loading</p>`;
    if (ev) events[ev]();
    try { await run(); } catch (e) { oops(e); if (e.message !== "Locked") page.innerHTML = `<h1>That didn't load</h1><p class="sub">${esc(e.message)}</p>`; }
  }
  begin();
  if ("serviceWorker" in navigator) navigator.serviceWorker.register("/sw.js").catch(() => {});
})();
