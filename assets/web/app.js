(() => {
  "use strict";
  const $ = (id) => document.getElementById(id);
  const S = {
    tab: "overview",
    channels: [],
    clips: [],
    selectedClipId: null,
    pendingSelectClip: null,
    jobs: new Map(),
    notePath: null,
    vods: [],
    selectedVodId: null,
    assets: [],
    rpane: "review",
    versions: [],
    cmpSel: [],
    abIndex: 0,
    editor: null,
    publish: null,
    lastTelemetry: 0,
    ticks: new Map(), // stream id -> the moments ticked in it, as "start-end"
  };
  // What the Edit and Publish panes show, and whether something was changed there that isn't saved.
  const pane = {
    edit: { box: "rpane-edit", news: "edNews", id: null, version: 0, dirty: false, sent: false },
    publish: { box: "rpane-publish", news: "pubNews", id: null, version: 0, dirty: false },
  };
  /** Work finishing in the background may only reload a pane when nobody is in the middle of something there. */
  function keepPane(P, c, changed, again) {
    if (P.id !== c.id) return false;
    const at = document.activeElement;
    if (!P.dirty && !($(P.box).contains(at) && at.matches("input,textarea,select"))) return !changed && !again;
    if (changed) $(P.news).classList.remove("hidden");
    return true;
  }
  function paneLoaded(P, c) {
    Object.assign(P, { id: c.id, version: c.version, dirty: false, sent: false });
    $(P.news).classList.add("hidden");
  }

  // ---------------------------------------------------------------- helpers
  const esc = (s) => String(s ?? "").replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
  const fmtBytes = (b) => { b = Number(b) || 0; const u = ["B", "KB", "MB", "GB", "TB"]; let i = 0; while (b >= 1024 && i < u.length - 1) { b /= 1024; i++; } return `${b.toFixed(i ? 1 : 0)} ${u[i]}`; };
  const fmtTs = (t) => { t = Math.max(0, Math.floor(Number(t) || 0)); const h = Math.floor(t / 3600), m = Math.floor((t % 3600) / 60), s = t % 60; return h ? `${h}:${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}` : `${m}:${String(s).padStart(2, "0")}`; };
  const clamp = (v, a, b) => Math.max(a, Math.min(b, v));
  const debounce = (fn, ms) => { let t; return (...a) => { clearTimeout(t); t = setTimeout(() => fn(...a), ms); }; };
  let toastT = null;
  function toast(msg, ms = 3800) {
    if (msg === "Unauthorized") return; // the lock screen says it
    $("toast").textContent = msg;
    $("toast").classList.remove("hidden");
    clearTimeout(toastT);
    toastT = setTimeout(() => $("toast").classList.add("hidden"), ms);
  }

  async function api(path, opts = {}) {
    const headers = opts.body instanceof FormData ? {} : { "Content-Type": "application/json", ...(opts.headers || {}) };
    const res = await fetch(path, { credentials: "same-origin", ...opts, headers }).catch(() => { throw new Error("CutLoop isn't answering. Check that it's still running."); });
    if (res.status === 401) { showLock(); throw new Error("Unauthorized"); }
    let data = {};
    const ct = res.headers.get("content-type") || "";
    if (ct.includes("json")) data = await res.json();
    else if (!res.ok) data = { error: (await res.text()).slice(0, 200) };
    if (!res.ok) throw new Error(data.error || data.detail || `Request failed (${res.status})`);
    return data;
  }

  /** Multipart upload with progress (large VODs / clips). */
  function upload(path, fd, progEl) {
    return new Promise((resolve, reject) => {
      const xhr = new XMLHttpRequest();
      xhr.open("POST", path);
      xhr.withCredentials = true;
      if (progEl) {
        progEl.classList.remove("hidden");
        xhr.upload.onprogress = (e) => {
          if (!e.lengthComputable) return;
          const pct = (e.loaded / e.total) * 100;
          progEl.querySelector(".bar > span").style.width = `${pct}%`;
          progEl.querySelector(".sub").textContent = `Uploading ${fmtBytes(e.loaded)} / ${fmtBytes(e.total)} (${pct.toFixed(0)}%)`;
        };
      }
      xhr.onload = () => {
        if (progEl) progEl.classList.add("hidden");
        let data = {};
        try { data = JSON.parse(xhr.responseText || "{}"); } catch { data = { error: xhr.responseText }; }
        if (xhr.status === 401) { showLock(); return reject(new Error("Unauthorized")); }
        if (xhr.status >= 400) return reject(new Error(data.error || `Upload failed (${xhr.status})`));
        resolve(data);
      };
      xhr.onerror = () => { if (progEl) progEl.classList.add("hidden"); reject(new Error("Upload failed (network)")); };
      xhr.send(fd);
    });
  }

  // ---------------------------------------------------------------- auth
  function showLock() { $("onboardingModal").classList.add("hidden"); $("appShell").classList.add("hidden"); $("lockScreen").classList.remove("hidden"); }
  const showLockButtons = (on) => document.querySelectorAll(".js-lock").forEach((b) => b.classList.toggle("hidden", !on));
  function showApp(pwEnabled) {
    $("lockScreen").classList.add("hidden");
    $("appShell").classList.remove("hidden");
    showLockButtons(pwEnabled);
    refreshAll();
    connectEvents();
  }
  $("loginForm").addEventListener("submit", async (e) => {
    e.preventDefault();
    $("loginErr").textContent = "";
    try {
      const r = await fetch("/api/auth/login", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ password: $("loginPass").value }) });
      const d = await r.json();
      if (!r.ok || !d.ok) $("loginErr").textContent = d.error || "Invalid password";
      else { $("loginPass").value = ""; showApp(true); }
    } catch { $("loginErr").textContent = "Server unreachable"; }
  });
  document.querySelectorAll(".js-lock").forEach((b) => b.addEventListener("click", async () => {
    try { await api("/api/auth/logout", { method: "POST" }); } catch (err) { return toast(err.message); }
    if (ES) ES.close();
    showLock();
  }));

  // ---------------------------------------------------------------- tabs
  const TITLES = {
    overview: "Home",
    styles: "Video Styles",
    channels: "My Channels",
    harvester: "Clips (Auto-Clipper)",
    review: "Review & Fix Clips",
    social: "Post & Schedule",
    vault: "Style Memory (Taste Vault)",
    agents: "Swarm & AI Agents",
    board: "Red-Pin Board & Advisor",
    comfy: "AI Image/Video & 18 Niches",
    automations: "Workflows & Power Tools",
    training: "DPO Datasets & Local LoRA",
    remote: "Phone Remote & Cloud Sync",
    providers: "Settings",
  };
  function switchTab(tab) {
    S.tab = tab;
    $("pageTitle").textContent = TITLES[tab] || "CutLoop";
    document.querySelectorAll(".view").forEach((v) => v.classList.add("hidden"));
    $(`tab-${tab}`)?.classList.remove("hidden");
    document.querySelectorAll("[data-tab]").forEach((b) => b.classList.toggle("active", b.dataset.tab === tab));
    if (tab === "overview") loadTelemetry();
    if (tab === "channels") loadAssets();
    if (tab === "harvester") loadVods();
    if (tab === "vault") loadVault();
    if (tab === "training") loadDatasets();
    if (tab === "providers") loadProviders();
    if (tab === "review" && S.selectedClipId) selectClip(S.selectedClipId);
    if (window.cutloopV18?.onTab) window.cutloopV18.onTab(tab);
  }
  document.querySelectorAll("[data-tab]").forEach((b) => b.addEventListener("click", () => switchTab(b.dataset.tab)));
  $("refreshBtn").addEventListener("click", () => { refreshAll(); toast("Refreshed"); });

  // ---------------------------------------------------------------- live events (SSE)
  let ES = null;
  function setLive(on, text) { $("liveDot").innerHTML = `<span class="dot ${on ? "dot-on" : "dot-off"}"></span> ${esc(text)}`; }
  function connectEvents() {
    if (ES) ES.close();
    ES = new EventSource("/api/events");
    ES.addEventListener("hello", () => setLive(true, "Live feed: connected"));
    ES.addEventListener("job", (e) => onJobEvent(JSON.parse(e.data).data));
    ES.addEventListener("vl", (e) => onVlEvent(JSON.parse(e.data).data));
    ES.addEventListener("update", (e) => renderUpdateStatus(JSON.parse(e.data).data));
    ES.addEventListener("system", (e) => renderTelemetry(JSON.parse(e.data).data));
    ES.addEventListener("clip", debounce(() => loadClips(), 400));
    ES.addEventListener("vod", () => loadVods());
    ES.addEventListener("packs", () => window.cutloopV18?.loadStyles?.());
    ES.addEventListener("lagged", () => refreshAll());
    ES.onerror = () => {
      setLive(false, "Live feed: reconnecting…");
      fetch("/api/auth/status").then((r) => r.json()).then((st) => { if (!st.authenticated) { ES.close(); showLock(); } }).catch(() => {});
    };
  }

  function jobFromEvent(d) {
    const prev = S.jobs.get(d.job_id) || {};
    return { ...prev, id: d.job_id, kind: d.kind || prev.kind, channel_slug: d.channel_slug ?? prev.channel_slug, clip_id: d.clip_id ?? prev.clip_id, status: d.status, progress_pct: d.pct ?? prev.progress_pct ?? 0, progress_text: d.text || prev.progress_text || "", error: d.error || "", updated_at: Date.now() / 1000 };
  }

  function onJobEvent(d) {
    if (!d || !d.job_id) return;
    const j = jobFromEvent(d);
    S.jobs.set(j.id, j);
    scheduleJobsRender();
    if (j.clip_id && j.clip_id === S.selectedClipId) showInlineJob(j);
    if (d.status === "done") {
      toast(`✅ ${j.kind}: ${(d.text || "done").slice(0, 110)}`);
      if (["import_render", "critique", "manual_edit"].includes(j.kind)) {
        let open = null;
        if (S.pendingSelectClip && S.pendingSelectClip === j.clip_id) { open = j.clip_id; S.pendingSelectClip = null; }
        loadClips(open).then(() => { if (S.rpane === "compare" && j.clip_id === S.selectedClipId) loadCompare(); });
        loadSystem();
      }
      if (j.kind === "publish_package" && j.clip_id === S.selectedClipId) loadPublish(true);
      if (["vod_harvest", "vod_autopilot"].includes(j.kind)) loadVods();
      if (j.kind === "reference_clone") loadChannels();
    } else if (d.status === "failed") {
      if (j.kind === "manual_edit" && j.clip_id === pane.edit.id) pane.edit.sent = false; // still only on this page
      toast(`❌ ${j.kind} failed: ${(d.error || d.text || "").slice(0, 160)}`, 7000);
      loadSystem();
    } else if (d.status === "cancelled") {
      if (j.kind === "manual_edit" && j.clip_id === pane.edit.id) pane.edit.sent = false;
      if (["vod_harvest", "vod_autopilot"].includes(j.kind)) loadVods();
      loadSystem();
    }
  }

  function onVlEvent(d) {
    if (d && d.clip_id && d.clip_id === S.selectedClipId) {
      const box = $("revJob");
      box.classList.remove("hidden");
      box.querySelector(".sub").textContent = `👁️ ${d.text}`;
    }
  }

  function showInlineJob(j) {
    const box = $("revJob");
    if (["done", "failed", "cancelled"].includes(j.status)) {
      box.querySelector(".bar > span").style.width = "100%";
      box.querySelector(".sub").textContent = j.status === "done" ? `✅ ${j.progress_text}` : j.status === "cancelled" ? "Stopped" : `❌ ${j.error || j.progress_text}`;
      setTimeout(() => box.classList.add("hidden"), 4000);
      return;
    }
    box.classList.remove("hidden");
    box.querySelector(".bar > span").style.width = `${clamp(j.progress_pct || 0, 2, 100)}%`;
    box.querySelector(".sub").textContent = `${j.kind} · ${j.status} · ${j.progress_text || ""}`;
  }

  let jobsRaf = 0;
  function scheduleJobsRender() { if (!jobsRaf) jobsRaf = requestAnimationFrame(() => { jobsRaf = 0; renderJobs(); }); }
  function renderJobs() {
    const list = [...S.jobs.values()].sort((a, b) => (b.updated_at || 0) - (a.updated_at || 0)).slice(0, 25);
    const active = list.filter((j) => j.status === "queued" || j.status === "running").length;
    $("topJobsTag").textContent = `${active} active job${active === 1 ? "" : "s"}`;
    $("topJobsTag").className = `tag ${active ? "tag-sky" : ""}`;
    $("jobsList").innerHTML = list.length
      ? list.map((j) => {
          const cls = j.status === "done" ? "tag-green" : j.status === "failed" || j.status === "interrupted" ? "tag-red" : j.status === "cancelled" ? "" : "tag-sky";
          const pct = j.status === "done" ? 100 : clamp(j.progress_pct || 0, 0, 100);
          const retry = ["failed", "interrupted", "cancelled"].includes(j.status) ? `<button class="btn btn-sm" data-retry="${esc(j.id)}" type="button">↻ Retry</button>` : "";
          return `<div class="item">
            <div style="display:flex;justify-content:space-between;gap:6px;align-items:center;"><strong>${esc(j.kind)} · ${esc(j.channel_slug || "")}${j.clip_id ? ` · <span class="mono">${esc(j.clip_id)}</span>` : ""}</strong><span style="display:flex;gap:6px;align-items:center;">${retry}<span class="tag ${cls}">${j.status === "cancelled" ? "stopped" : esc(j.status)}</span></span></div>
            ${j.status === "running" || j.status === "queued" ? `<div class="jbar" style="margin-top:6px;"><span style="width:${pct}%"></span></div>` : ""}
            <div class="sub">${esc(j.error || j.progress_text || "")}</div></div>`;
        }).join("")
      : `<div class="item sub">No jobs yet — import a clip, harvest a VOD or clone a Reference Short!</div>`;
  }
  $("jobsList").addEventListener("click", async (e) => {
    const b = e.target.closest("[data-retry]");
    if (!b) return;
    try { await api(`/api/jobs/${b.dataset.retry}/retry`, { method: "POST", body: "{}" }); toast("Re-queued"); } catch (err) { toast(err.message); }
  });

  // ---------------------------------------------------------------- overview + telemetry
  async function loadSystem() {
    const s = await api("/api/system");
    $("kChannels").textContent = s.counts.channels;
    $("kClips").textContent = s.counts.pending_clips;
    $("kClipsSub").textContent = `of ${s.counts.clips} total clips`;
    $("kDpo").textContent = s.counts.dpo_pairs;
    $("kRefs").textContent = s.counts.reference_shorts;
    $("bChannels").textContent = s.counts.channels;
    $("bClips").textContent = s.counts.pending_clips;
    $("bDpo").textContent = s.counts.dpo_pairs;
    $("topVerTag").textContent = `v${s.version}`;
    const edStr = String(s.models.editor || "");
    const friendlyAi = edStr.startsWith("antigravity") ? "🤖 AI: Antigravity"
      : edStr.startsWith("ollama") || edStr.startsWith("llamacpp") || edStr.startsWith("lmstudio") ? "💻 AI: Free Built-In"
      : edStr.startsWith("anthropic") ? "✨ AI: Claude"
      : edStr.startsWith("gemini") ? "✨ AI: Gemini"
      : edStr.startsWith("openrouter") ? "☁️ AI: Cloud"
      : `🤖 AI Ready`;
    const encStr = String(s.encoder || "");
    const friendlyEnc = /nvenc|videotoolbox|qsv|amf|vaapi/i.test(encStr) ? "⚡ Fast GPU Video" : "🎬 Video Ready";
    $("topModelTag").textContent = friendlyAi;
    $("topModelTag").title = `Editor: ${edStr} | Vision: ${s.models.vision || ""}`;
    $("topEncTag").textContent = friendlyEnc;
    $("topEncTag").title = `Video Encoder: ${encStr}`;
    if (s.update) renderUpdateStatus(s.update);
    $("gpuPill").textContent = s.gpu ? `${s.gpu.name} · ${s.gpu.util_pct}% · ${s.gpu.temp_c}°C` : `${s.platform} · ${s.encoder}`;
    $("stackSummary").innerHTML = `
      <div><strong>AI Engine:</strong> ${esc(friendlyAi.replace(/^[^\s]+\s*/, ""))} · <strong>Video Speed:</strong> ${esc(friendlyEnc.replace(/^[^\s]+\s*/, ""))} · <strong>Auto-Captions:</strong> ${s.stt.configured ? "Ready" : "Optional (enable in Settings)"}</div>
      <div class="sub mono pro-only" style="margin-top:4px;">Editor: ${esc(s.models.editor)} · Vision: ${esc(s.models.vision)} · Queue: ${esc(s.queue_backend)}</div>`;
    for (const j of s.jobs || []) if (!S.jobs.has(j.id) || (S.jobs.get(j.id).updated_at || 0) < j.updated_at) S.jobs.set(j.id, j);
    renderJobs();
    if (s.telemetry) renderTelemetry(s.telemetry);
  }

  function setMeter(el, pct) {
    const p = clamp(Number(pct) || 0, 0, 100);
    el.style.width = `${p}%`;
    el.parentElement.classList.toggle("warn", p >= 85 && p < 95);
    el.parentElement.classList.toggle("crit", p >= 95);
  }

  function renderTelemetry(t) {
    if (!t || !t.cpu) return;
    S.lastTelemetry = Date.now();
    $("telemetryAge").textContent = `updated ${new Date().toLocaleTimeString()}`;
    $("cpuPct").textContent = `${t.cpu.global_pct}%${t.cpu.global_pct >= 85 ? " · high" : ""}`;
    setMeter($("cpuBar"), t.cpu.global_pct);
    $("cpuBrand").textContent = `${t.cpu.brand || "CPU"} · ${t.cpu.logical_cores} threads${t.cpu.physical_cores ? ` / ${t.cpu.physical_cores} cores` : ""}`;
    $("cpuCores").innerHTML = (t.cpu.cores || []).map((c, i) => `<i style="height:${clamp(c, 2, 100)}%" title="Core ${i}: ${c}%"></i>`).join("");
    $("ramPct").textContent = `${t.memory.used_pct}%${t.memory.used_pct >= 85 ? " · high" : ""}`;
    setMeter($("ramBar"), t.memory.used_pct);
    $("ramText").textContent = `${t.memory.used_gb} / ${t.memory.total_gb} GB used · swap ${t.memory.swap_used_gb}/${t.memory.swap_total_gb} GB · CutLoop ${t.memory.process_rss_mb} MB`;
    $("loadText").textContent = `load ${t.load_avg.join(" / ")} · workers ${t.workers.busy}/${t.workers.capacity} busy · ${t.workers.active_jobs} active jobs (${t.workers.backend})`;
    $("workersTag").textContent = `workers ${t.workers.busy}/${t.workers.capacity}`;
    $("gpuCards").innerHTML = (t.gpus || []).length
      ? t.gpus.map((g) => `<div class="item">
          <div class="meter-head"><strong>GPU ${g.index} · ${esc(g.name)}</strong><span class="mono">${g.temp_c}°C${g.temp_c >= 83 ? " · hot" : ""}</span></div>
          <div class="sub mono" style="margin-top:4px;">Util ${g.util_pct}%${g.power_w != null ? ` · ${g.power_w} W` : ""}</div>
          <div class="meter"><span style="width:${clamp(g.util_pct, 0, 100)}%"></span></div>
          <div class="sub mono" style="margin-top:6px;">VRAM ${(g.mem_used_mb / 1024).toFixed(1)} / ${(g.mem_total_mb / 1024).toFixed(1)} GB (${g.mem_pct}%)</div>
          <div class="meter ${g.mem_pct >= 95 ? "crit" : g.mem_pct >= 85 ? "warn" : ""}"><span style="width:${clamp(g.mem_pct, 0, 100)}%"></span></div></div>`).join("")
      : `<div class="item sub">No NVIDIA GPU detected — running CPU + RAM mode (libx264 encoding, models in system RAM).</div>`;
  }

  async function loadTelemetry() {
    try {
      const t = await api("/api/system/telemetry");
      renderTelemetry(t.system);
      const st = t.storage || {};
      const d = st.disk || {};
      $("diskPct").textContent = d.used_pct != null ? `${d.used_pct}%` : "--";
      setMeter($("diskBar"), d.used_pct || 0);
      $("diskText").textContent = `${d.free_gb ?? "?"} GB free of ${d.total_gb ?? "?"} GB · uploads ${st.uploads_gb} GB · exports ${st.exports_gb} GB · DB ${st.data_gb} GB`;
      renderModels(t.models);
      renderLearningChart(t.learning_curves || {});
    } catch (err) { console.warn(err); }
  }
  setInterval(() => { if (S.tab === "overview" && !document.hidden) loadTelemetry(); }, 30000);

  function renderModels(m) {
    const eps = (m && m.endpoints) || [];
    $("modelHealth").innerHTML = eps.length
      ? eps.map((e) => `<div class="item">
          <div style="display:flex;justify-content:space-between;gap:6px;"><strong>${esc(e.role)} · ${esc(e.model)}</strong><span class="tag ${e.ok ? "tag-green" : "tag-red"}">${e.ok ? `● online ${e.latency_ms ?? "?"} ms` : "○ offline"}</span></div>
          <div class="sub">${esc(e.provider)} · ${e.ok ? `${e.available_models} model(s) served${e.model_listed ? "" : " · ⚠ configured model not listed"}` : esc((e.error || "").slice(0, 120))}</div>
          ${(e.loaded || []).length ? `<div class="sub mono">Loaded: ${e.loaded.map((l) => `${esc(l.name)} (${l.vram_gb} GB VRAM / ${l.size_gb} GB)`).join(", ")}</div>` : ""}
        </div>`).join("")
      : `<div class="item sub">No endpoints configured.</div>`;
  }

  /** Line chart: first-pass approval % per channel per week. One y-axis, 2px lines, 8px markers, crosshair tooltip. */
  function renderLearningChart(curves) {
    const box = $("learningChart");
    const chans = Object.keys(curves).sort();
    const weeks = [...new Set(chans.flatMap((c) => curves[c].map((p) => p.week)))].sort();
    if (!chans.length || !weeks.length) {
      box.innerHTML = `<div class="empty-chart">Review a few clips — the first-pass approval curve appears here as your local model learns.</div>`;
      return;
    }
    const allSlugs = S.channels.map((c) => c.slug).sort();
    const color = (slug) => `var(--series-${((Math.max(0, allSlugs.indexOf(slug)) % 8) + 1)})`;
    const W = 560, H = 210, m = { l: 34, r: chans.length <= 4 ? 92 : 12, t: 10, b: 24 };
    const x = (i) => m.l + (weeks.length === 1 ? (W - m.l - m.r) / 2 : (i / (weeks.length - 1)) * (W - m.l - m.r));
    const y = (v) => m.t + (1 - v / 100) * (H - m.t - m.b);
    let svg = `<svg viewBox="0 0 ${W} ${H}" role="img" aria-label="First-pass approval rate by week"><g class="grid">`;
    for (const v of [0, 25, 50, 75, 100]) svg += `<line x1="${m.l}" x2="${W - m.r}" y1="${y(v)}" y2="${y(v)}"/>`;
    svg += `</g><g class="axis">`;
    for (const v of [0, 50, 100]) svg += `<text x="${m.l - 6}" y="${y(v) + 3}" text-anchor="end">${v}%</text>`;
    const stepLbl = Math.max(1, Math.ceil(weeks.length / 6));
    weeks.forEach((w, i) => { if (i % stepLbl === 0 || i === weeks.length - 1) svg += `<text x="${x(i)}" y="${H - 6}" text-anchor="middle">${esc(w.slice(5))}</text>`; });
    svg += `</g>`;
    for (const c of chans) {
      const pts = curves[c].map((p) => [x(weeks.indexOf(p.week)), y(p.rate_pct), p]);
      svg += `<polyline fill="none" stroke="${color(c)}" stroke-width="2" stroke-linejoin="round" stroke-linecap="round" points="${pts.map((p) => `${p[0]},${p[1]}`).join(" ")}"/>`;
      for (const p of pts) svg += `<circle cx="${p[0]}" cy="${p[1]}" r="4" fill="${color(c)}" stroke="#111827" stroke-width="2"/>`;
      if (chans.length <= 4 && pts.length) { const last = pts[pts.length - 1]; svg += `<text x="${last[0] + 8}" y="${last[1] + 4}" fill="#cbd5e1" font-size="11">${esc(c.slice(0, 14))}</text>`; }
    }
    svg += `<line id="lcCross" x1="0" x2="0" y1="${m.t}" y2="${H - m.b}" stroke="rgba(255,255,255,.35)" stroke-width="1" visibility="hidden"/>`;
    svg += `<rect x="${m.l}" y="${m.t}" width="${W - m.l - m.r}" height="${H - m.t - m.b}" fill="transparent" id="lcHit"/></svg>`;
    const legend = chans.length >= 2 ? `<div class="chart-legend">${chans.map((c) => `<span><i style="background:${color(c)}"></i>${esc(c)}</span>`).join("")}</div>` : `<div class="chart-legend"><span>${esc(chans[0])}</span></div>`;
    box.innerHTML = `${legend}${svg}<div class="chart-tip hidden" id="lcTip"></div>`;
    const hit = box.querySelector("#lcHit"), cross = box.querySelector("#lcCross"), tip = box.querySelector("#lcTip"), svgEl = box.querySelector("svg");
    hit.addEventListener("mousemove", (ev) => {
      const r = svgEl.getBoundingClientRect();
      const px = ((ev.clientX - r.left) / r.width) * W;
      let best = 0, bd = Infinity;
      weeks.forEach((w, i) => { const d = Math.abs(x(i) - px); if (d < bd) { bd = d; best = i; } });
      const wk = weeks[best];
      cross.setAttribute("x1", x(best)); cross.setAttribute("x2", x(best)); cross.setAttribute("visibility", "visible");
      const rows = chans.map((c) => { const p = curves[c].find((q) => q.week === wk); return p ? `<div><i style="display:inline-block;width:8px;height:3px;background:${color(c)};margin-right:5px;vertical-align:middle"></i>${esc(c)}: <strong>${p.rate_pct}%</strong> <span style="color:#94a3b8">(${p.first_pass}/${p.reviewed} first-pass · cum ${p.cumulative_pct}%)</span></div>` : ""; }).join("");
      tip.innerHTML = `<div style="font-weight:700;margin-bottom:2px">${esc(wk)}</div>${rows}`;
      tip.classList.remove("hidden");
      const bx = box.getBoundingClientRect();
      tip.style.left = `${clamp(ev.clientX - bx.left + 12, 0, bx.width - 240)}px`;
      tip.style.top = `${ev.clientY - bx.top + 12}px`;
    });
    hit.addEventListener("mouseleave", () => { cross.setAttribute("visibility", "hidden"); tip.classList.add("hidden"); });
  }

  $("btnCleanup").addEventListener("click", async () => {
    try {
      const dry = await api("/api/system/cleanup", { method: "POST", body: JSON.stringify({ dry_run: true }) });
      if (!dry.items.length) return toast("Nothing to clean up — superseded versions of pending clips are kept for comparison.");
      const lines = dry.items.slice(0, 12).map((i) => `• ${fmtBytes(i.bytes)} — ${i.reason}`).join("\n");
      if (!window.confirm(`Free ${fmtBytes(dry.reclaimable_bytes)} by permanently deleting ${dry.items.length} item(s)?\n\n${lines}${dry.items.length > 12 ? "\n…" : ""}\n\nThis cannot be undone.`)) return;
      const res = await api("/api/system/cleanup", { method: "POST", body: JSON.stringify({ dry_run: false }) });
      toast(`Freed ${fmtBytes(res.freed_bytes)}${res.errors.length ? ` (${res.errors.length} errors)` : ""}`);
      loadTelemetry();
    } catch (err) { toast(err.message); }
  });
  $("btnBackup").addEventListener("click", async () => {
    try { const r = await api("/api/system/backup", { method: "POST", body: "{}" }); toast(`Backup written: ${r.path.split(/[\\/]/).pop()}`); } catch (err) { toast(err.message); }
  });

  // ---------------------------------------------------------------- channels, references, assets
  function populateChannelSelects() {
    const opts = S.channels.length ? S.channels.map((c) => `<option value="${esc(c.slug)}">${esc(c.display_name)}${c.handle ? ` (${esc(c.handle)})` : ""}</option>`).join("") : `<option value="">Create a channel first</option>`;
    for (const id of ["impChannel", "refChannel", "dsChannel", "vodChannel", "stChannel", "chConnectTarget", "apChannel"]) {
      const el = $(id);
      if (!el) continue;
      const keep = el.value;
      el.innerHTML = opts;
      if (keep && [...el.options].some((o) => o.value === keep)) el.value = keep;
    }
    const vk = $("vaultChanFilter").value;
    $("vaultChanFilter").innerHTML = `<option value="">All Channels</option>${opts}`;
    $("vaultChanFilter").value = vk;
    const ak = $("assetScope").value;
    $("assetScope").innerHTML = `<option value="">Global library</option>${S.channels.map((c) => `<option value="${esc(c.slug)}">${esc(c.display_name)} only</option>`).join("")}`;
    $("assetScope").value = ak;
  }

  function resetChannelForm() {
    if ($("chEditSlug")) $("chEditSlug").value = "";
    if ($("chFormTitle")) $("chFormTitle").textContent = "✨ Set Up Your Channel";
    if ($("chEditBadge")) $("chEditBadge").classList.add("hidden");
    if ($("btnResetChannelForm")) $("btnResetChannelForm").classList.add("hidden");
    if ($("btnSaveChannel")) $("btnSaveChannel").textContent = "💾 Save Channel";
    for (const id of ["chName", "chHandle", "chNiche", "chPurpose", "chBio"]) if ($(id)) $(id).value = "";
  }
  $("btnResetChannelForm")?.addEventListener("click", resetChannelForm);

  function loadChannelIntoForm(c) {
    if (!c) return;
    if ($("chEditSlug")) $("chEditSlug").value = c.slug;
    if ($("chFormTitle")) $("chFormTitle").textContent = `✏️ Editing: ${c.display_name}`;
    if ($("chEditBadge")) $("chEditBadge").classList.remove("hidden");
    if ($("btnResetChannelForm")) $("btnResetChannelForm").classList.remove("hidden");
    if ($("btnSaveChannel")) $("btnSaveChannel").textContent = "💾 Update Channel";
    $("chName").value = c.display_name || "";
    if ($("chHandle")) $("chHandle").value = c.handle || "";
    $("chNiche").value = c.niche || "";
    if ($("chPurpose")) $("chPurpose").value = c.purpose || "";
    if ($("chBio")) $("chBio").value = c.bio || "";
    if ($("chTone") && c.tone) $("chTone").value = c.tone;
    if ($("chDefaultPack") && c.default_pack_id) $("chDefaultPack").value = c.default_pack_id;
    $("chPipeline").value = c.pipeline || "vod_clip";
    $("chLayout").value = c.profile?.layout?.default_mode || "auto";
    const plats = new Set(c.platforms || []);
    document.querySelectorAll(".ch-plat-cb").forEach((cb) => { cb.checked = plats.size ? plats.has(cb.value) : true; });
    $("chName").focus();
    window.scrollTo({ top: 0, behavior: "smooth" });
  }

  async function loadChannels() {
    const d = await api("/api/channels");
    S.channels = d.channels || [];
    populateChannelSelects();
    const packLabel = (id) => ({
      "builtin-vod-clipper": "✂️ Stream Clipper",
      "builtin-faceless-explainer": "🎙️ Voiceover Explainer",
      "stickman-director": "🏃 Stickman Story",
      "threejs-3d-story": "🌍 3D Story World",
      "what-if-science": "🪐 What-If Science",
      "faceless-multi-track": "📰 Vox & Code Explainers",
      "roblox-town-3d": "🧱 Blocky 3D Town",
      "blender-3d-sim": "🧊 Blender 3D Sim",
    }[id] || id || "✂️ Stream Clipper");
    $("channelsGrid").innerHTML = S.channels.length
      ? S.channels.map((c) => {
          const conn = (c.connected_platforms || []).length
            ? (c.connected_platforms || []).map((p) => `<span class="tag tag-green">✓ ${esc(p)}</span>`).join("")
            : `<span class="tag">No upload account yet</span>`;
          return `
          <div class="card ch-rich-card">
            <div class="card-head" style="margin-bottom:0;">
              <div>
                <h3 class="card-title">${esc(c.display_name)} ${c.handle ? `<span class="sub" style="font-weight:500;">${esc(c.handle)}</span>` : ""}</h3>
                <div class="sub">${esc(c.niche || "General Shorts")}${c.tone ? ` · ${esc(c.tone)}` : ""}</div>
              </div>
              <span class="tag tag-sky">${esc(packLabel(c.default_pack_id))}</span>
            </div>
            ${c.purpose ? `<div class="ch-rich-purpose">${esc(c.purpose)}</div>` : ""}
            ${c.bio ? `<div class="sub">${esc(c.bio)}</div>` : ""}
            <div style="display:flex;gap:6px;flex-wrap:wrap;align-items:center;">${conn}</div>
            <div style="display:flex;gap:6px;flex-wrap:wrap;margin-top:auto;padding-top:8px;border-top:1px solid rgba(255,255,255,0.06);">
              <button class="btn btn-sm" data-edit-ch="${esc(c.slug)}" type="button">✏️ Edit Info</button>
              <button class="btn btn-sm btn-primary" data-clip-ch="${esc(c.slug)}" type="button">✂️ Auto-Clip</button>
              <button class="btn btn-sm btn-purple" data-style-ch="${esc(c.slug)}" type="button">🎨 Styles</button>
            </div>
          </div>`;
        }).join("")
      : `<div class="card sub">No channels yet. Fill in your channel name, what it's for, and what it does above to get started!</div>`;
    if (window.cutloopV18?.refreshChannelMeta) window.cutloopV18.refreshChannelMeta();
  }

  $("channelsGrid").addEventListener("click", (e) => {
    const ed = e.target.closest("[data-edit-ch]");
    if (ed) { loadChannelIntoForm(S.channels.find((c) => c.slug === ed.dataset.editCh)); return; }
    const cl = e.target.closest("[data-clip-ch]");
    if (cl) { if ($("apChannel")) $("apChannel").value = cl.dataset.clipCh; switchTab("harvester"); return; }
    const st = e.target.closest("[data-style-ch]");
    if (st) { if ($("stChannel")) $("stChannel").value = st.dataset.styleCh; switchTab("styles"); }
  });

  $("createChannelForm").addEventListener("submit", async (e) => {
    e.preventDefault();
    const editSlug = $("chEditSlug")?.value?.trim() || "";
    const platforms = [...document.querySelectorAll(".ch-plat-cb:checked")].map((cb) => cb.value);
    const defaultPack = $("chDefaultPack")?.value || "builtin-vod-clipper";
    const inferredPipe = defaultPack === "builtin-vod-clipper" ? ($("chPipeline")?.value || "vod_clip") : "faceless_explainer";
    const body = {
      display_name: $("chName").value.trim(),
      handle: $("chHandle")?.value.trim() || "",
      niche: $("chNiche").value.trim(),
      purpose: $("chPurpose")?.value.trim() || "",
      bio: $("chBio")?.value.trim() || "",
      tone: $("chTone")?.value || "",
      default_pack_id: defaultPack,
      platforms,
      pipeline: inferredPipe,
      layout_mode: $("chLayout").value,
    };
    try {
      if (editSlug) {
        await api(`/api/channels/${encodeURIComponent(editSlug)}`, { method: "PUT", body: JSON.stringify(body) });
        toast(`✓ Updated channel "${body.display_name}"!`);
      } else {
        await api("/api/channels", { method: "POST", body: JSON.stringify(body) });
        toast(`✓ Channel "${body.display_name}" saved!`);
      }
      resetChannelForm();
      await refreshAll();
    } catch (err) { toast(err.message); }
  });
  $("refUrlForm").addEventListener("submit", async (e) => {
    e.preventDefault();
    if (!$("refChannel").value || !$("refUrl").value.trim()) return toast("Select a channel and paste a Shorts URL");
    try {
      await api("/api/references/url", { method: "POST", body: JSON.stringify({ channel_slug: $("refChannel").value, url: $("refUrl").value, label: $("refLabel").value }) });
      $("refUrl").value = ""; $("refLabel").value = "";
      toast("Queued: downloading & dissecting the Reference Short (watch the job feed)");
    } catch (err) { toast(err.message); }
  });
  $("refUploadForm").addEventListener("submit", async (e) => {
    e.preventDefault();
    if (!$("refChannel").value) return toast("Create/select a channel first");
    const fd = new FormData();
    fd.append("channel_slug", $("refChannel").value);
    fd.append("label", $("refLabel").value);
    fd.append("file", $("refFile").files[0]);
    try { await upload("/api/references/upload", fd); $("refFile").value = ""; toast("Queued: analyzing Reference Short"); } catch (err) { toast(err.message); }
  });

  async function loadAssets() {
    const scope = $("assetScope").value;
    try {
      const d = await api(`/api/assets?channel=${encodeURIComponent(scope)}`);
      S.assets = d.assets || [];
      $("assetList").innerHTML = S.assets.length
        ? S.assets.map((a) => `<div class="item" style="display:grid;grid-template-columns:1fr auto;gap:8px;align-items:center;">
            <div><strong>${esc(a.name)}</strong> <span class="tag ${a.kind === "bgm" ? "tag-sky" : "tag-purple"}">${a.kind}</span> <span class="tag">${esc(a.scope)}</span>
              <div class="sub mono">${esc(a.rel_path)} · ${a.duration_sec ? `${a.duration_sec.toFixed(1)}s · ` : ""}${fmtBytes(a.size_bytes)}</div></div>
            <div style="display:flex;gap:6px;align-items:center;"><audio controls preload="none" src="/api/assets/file?path=${encodeURIComponent(a.rel_path)}" style="height:30px;max-width:200px;"></audio>
              <button class="btn btn-sm btn-red" data-del-asset="${esc(a.rel_path)}" type="button" aria-label="Delete ${esc(a.name)}">🗑</button></div></div>`).join("")
        : `<div class="item sub">No BGM or SFX yet. Upload royalty-free music beds and a short "punch-in" hit to enable ducked music + hook SFX.</div>`;
    } catch (err) { toast(err.message); }
  }
  $("assetScope").addEventListener("change", loadAssets);
  $("assetUploadForm").addEventListener("submit", async (e) => {
    e.preventDefault();
    const fd = new FormData();
    fd.append("kind", $("assetKind").value);
    fd.append("channel_slug", $("assetScope").value);
    fd.append("file", $("assetFile").files[0]);
    try { await upload("/api/assets/upload", fd); $("assetFile").value = ""; toast("Added to the audio library"); loadAssets(); } catch (err) { toast(err.message); }
  });
  $("assetList").addEventListener("click", async (e) => {
    const b = e.target.closest("[data-del-asset]");
    if (!b || !window.confirm(`Delete ${b.dataset.delAsset} from the library? This cannot be undone.`)) return;
    try { await api(`/api/assets?path=${encodeURIComponent(b.dataset.delAsset)}`, { method: "DELETE" }); loadAssets(); } catch (err) { toast(err.message); }
  });

  $("importClipForm").addEventListener("submit", async (e) => {
    e.preventDefault();
    if (!$("impChannel").value) return toast("Create a channel first in Channels tab!");
    const fd = new FormData();
    fd.append("channel_slug", $("impChannel").value);
    fd.append("title", $("impTitle").value);
    fd.append("pipeline", $("impPipeline").value);
    fd.append("layout_mode", $("impLayout").value);
    fd.append("file", $("impFile").files[0]);
    try {
      const res = await upload("/api/clips/import", fd, $("impProgress"));
      $("impTitle").value = ""; $("impFile").value = "";
      S.pendingSelectClip = res.clip_id;
      if (res.job) onJobEvent({ job_id: res.job.id, kind: "import_render", clip_id: res.clip_id, channel_slug: res.job.channel_slug, status: "queued", pct: 0, text: "Queued" });
      toast(`Queued ${res.clip_id} — it opens in Clip Review when rendered`);
    } catch (err) { toast(err.message); }
  });

  // ---------------------------------------------------------------- VOD harvester
  async function loadVods() {
    try {
      const d = await api("/api/vods");
      S.vods = d.vods || [];
      $("vodList").innerHTML = S.vods.length
        ? S.vods.map((v) => `<div class="item clickable ${v.id === S.selectedVodId ? "selected" : ""}" data-vod="${esc(v.id)}">
            <div style="display:flex;justify-content:space-between;gap:6px;"><strong>${esc(v.title || v.id)}</strong><span class="tag ${v.status === "ready" ? "tag-green" : v.status === "queued" || v.status === "analyzing" ? "tag-sky" : "tag-red"}">${esc(v.status)}</span></div>
            <div class="sub">${esc(v.channel_slug)} · ${v.duration_sec ? fmtTs(v.duration_sec) : "--"} · ${(v.candidates || []).length} candidates</div></div>`).join("")
        : `<div class="item sub">No VODs harvested yet.</div>`;
      if (S.selectedVodId) renderVod(S.vods.find((v) => v.id === S.selectedVodId));
    } catch (err) { console.warn(err); }
  }
  $("vodList").addEventListener("click", (e) => { const it = e.target.closest("[data-vod]"); if (!it) return; S.selectedVodId = it.dataset.vod; loadVods(); });
  function vodOpts() { return { min_sec: Number($("vodMin").value) || 30, max_sec: Number($("vodMax").value) || 90, top_k: Number($("vodTopK").value) || 8 }; }
  $("vodUrlForm").addEventListener("submit", async (e) => {
    e.preventDefault();
    if (!$("vodChannel").value || !$("vodUrl").value.trim()) return toast("Pick a channel and paste a VOD URL");
    try {
      const r = await api("/api/vods/url", { method: "POST", body: JSON.stringify({ channel_slug: $("vodChannel").value, url: $("vodUrl").value.trim(), ...vodOpts() }) });
      $("vodUrl").value = ""; S.selectedVodId = r.vod.id; toast("Harvest queued — download + analysis progress streams into the job feed"); loadVods();
    } catch (err) { toast(err.message); }
  });
  $("btnVodUpload").addEventListener("click", async () => {
    const f = $("vodFile").files[0];
    if (!f || !$("vodChannel").value) return toast("Pick a channel and a long-form video file");
    const fd = new FormData();
    fd.append("channel_slug", $("vodChannel").value);
    const o = vodOpts();
    Object.entries(o).forEach(([k, v]) => fd.append(k, String(v)));
    fd.append("file", f);
    try { const r = await upload("/api/vods/upload", fd, $("vodProgress")); $("vodFile").value = ""; S.selectedVodId = r.vod.id; toast("Uploaded — harvesting highlights"); loadVods(); } catch (err) { toast(err.message); }
  });

  // Ticks belong to a moment, not to its place in the list: sorting again moves moments around.
  const candAt = (c) => `${c.start}-${c.end}`;
  function ticksFor(id, cands) {
    if (!cands.length) return new Set();
    const here = new Set(cands.map(candAt));
    const kept = [...(S.ticks.get(id) || [])];
    const still = kept.filter((k) => here.has(k));
    // The best three to start with, and again if every ticked moment is gone.
    if (!S.ticks.has(id) || (kept.length && !still.length)) still.push(...cands.filter((c) => c.index < 3).map(candAt));
    S.ticks.set(id, new Set(still));
    return S.ticks.get(id);
  }
  function renderVod(v) {
    if (!v) { $("vodDetail").classList.add("hidden"); return; }
    $("vodDetail").classList.remove("hidden");
    $("vodTitle").textContent = v.title || v.id;
    const sig = v.signals || {};
    $("vodNote").textContent = v.status === "failed" ? sig.error || "" : sig.note || "";
    $("vodMeta").textContent = `${v.channel_slug} · ${fmtTs(v.duration_sec)} · heatmap ${sig.has_heatmap ? "yes" : "no"} · transcript ${sig.transcript?.words ? `${sig.transcript.words} words` : "no"} · status ${v.status}`;
    const vid = $("vodVideo");
    const src = `/media/vod/${encodeURIComponent(v.id)}`;
    if (!vid.src.endsWith(src)) {
      // Never the picture of the stream that was open before.
      if (v.status === "ready") vid.src = src;
      else if (vid.src) { vid.removeAttribute("src"); vid.load(); }
    }
    const cands = v.candidates || [];
    vid.parentElement.parentElement.classList.toggle("hidden", !vid.getAttribute("src"));
    $("vodCurve").classList.toggle("hidden", v.status === "failed");
    $("btnVodRender").disabled = !cands.length;
    renderVodCurve(v);
    const ticks = ticksFor(v.id, cands);
    $("vodCandidates").innerHTML = cands.length
      ? cands.map((c) => `<div class="item cand">
          <input type="checkbox" data-cand="${c.index}" data-at="${candAt(c)}" ${ticks.has(candAt(c)) ? "checked" : ""} aria-label="Select candidate ${c.index + 1}" />
          <div>
            <div style="display:flex;justify-content:space-between;gap:6px;align-items:center;"><button class="btn btn-sm" data-seek="${c.start}" type="button">▶ ${fmtTs(c.start)} – ${fmtTs(c.end)}</button><span class="sub">${c.duration}s</span><span class="tag tag-sky">score ${c.score}</span></div>
            <div class="reasons">${(c.reasons || []).map((r) => `<span class="tag">${esc(r)}</span>`).join("")}</div>
            ${c.snippet ? `<div class="sub" style="margin-top:4px;">“${esc(c.snippet)}”</div>` : ""}
          </div></div>`).join("")
      : `<div class="item sub">${v.status === "ready" ? "No candidates found." : v.status === "failed" ? "This scan didn't finish." : "Analysis in progress…"}</div>`;
  }
  $("vodCandidates").addEventListener("click", (e) => { const b = e.target.closest("[data-seek]"); if (b) { const vid = $("vodVideo"); vid.currentTime = Number(b.dataset.seek); vid.play().catch(() => {}); } });
  $("vodCandidates").addEventListener("change", (e) => {
    const b = e.target.closest("[data-cand]"), t = S.ticks.get(S.selectedVodId);
    if (b && t) { if (b.checked) t.add(b.dataset.at); else t.delete(b.dataset.at); }
  });
  $("btnVodRender").addEventListener("click", async () => {
    const id = S.selectedVodId, ticked = new Set([...document.querySelectorAll("[data-cand]:checked")].map((c) => c.dataset.at));
    if (!ticked.size) return toast("Tick at least one window");
    try {
      // The list may have been sorted again since it was drawn, so ask where those moments are now.
      const now = ((await api("/api/vods")).vods || []).find((v) => v.id === id);
      const picked = (now?.candidates || []).filter((c) => ticked.has(candAt(c)));
      if (picked.length < ticked.size) { loadVods(); return toast("The list of moments just changed. Check your ticks and try again."); }
      const r = await api(`/api/vods/${id}/render`, { method: "POST", body: JSON.stringify({ indices: picked.map((c) => c.index), moments: picked.map((c) => ({ start: c.start, end: c.end })), layout_mode: $("vodLayout").value }) });
      toast(`Queued ${r.queued.length} Short render(s) — they land in Clip Review`);
    } catch (err) { toast(err.message); }
  });

  /** Single-series moment-score curve with candidate windows shaded; hover tooltip; click to seek. */
  function renderVodCurve(v) {
    const box = $("vodCurve");
    const curve = v.signals?.curve || [];
    if (!curve.length || !v.duration_sec) { box.innerHTML = `<div class="empty-chart">The moment-score curve appears when analysis finishes.</div>`; return; }
    const W = 900, H = 140, m = { l: 30, r: 10, t: 8, b: 20 };
    const dur = v.duration_sec;
    const x = (t) => m.l + (t / dur) * (W - m.l - m.r);
    const y = (s) => m.t + (1 - s) * (H - m.t - m.b);
    const step = dur / curve.length;
    const pts = curve.map((s, i) => `${x(i * step)},${y(s)}`).join(" ");
    let svg = `<svg viewBox="0 0 ${W} ${H}" role="img" aria-label="Moment score across the VOD"><g class="grid"><line x1="${m.l}" x2="${W - m.r}" y1="${y(0)}" y2="${y(0)}"/><line x1="${m.l}" x2="${W - m.r}" y1="${y(0.5)}" y2="${y(0.5)}"/></g>`;
    for (const c of v.candidates || []) svg += `<rect x="${x(c.start)}" y="${m.t}" width="${Math.max(2, x(c.end) - x(c.start))}" height="${H - m.t - m.b}" fill="rgba(57,135,229,.16)" stroke="rgba(57,135,229,.5)" stroke-width="1" rx="3"/><text x="${x(c.start) + 3}" y="${m.t + 11}" fill="#cbd5e1" font-size="10">#${c.index + 1}</text>`;
    svg += `<polygon fill="rgba(57,135,229,.22)" points="${x(0)},${y(0)} ${pts} ${x((curve.length - 1) * step)},${y(0)}"/><polyline fill="none" stroke="var(--series-1)" stroke-width="2" stroke-linejoin="round" points="${pts}"/>`;
    svg += `<g class="axis">`;
    for (let i = 0; i <= 6; i++) svg += `<text x="${x((dur * i) / 6)}" y="${H - 5}" text-anchor="middle">${fmtTs((dur * i) / 6)}</text>`;
    svg += `</g><line id="vcCross" y1="${m.t}" y2="${H - m.b}" stroke="rgba(255,255,255,.4)" visibility="hidden"/><rect id="vcHit" x="${m.l}" y="${m.t}" width="${W - m.l - m.r}" height="${H - m.t - m.b}" fill="transparent" style="cursor:pointer"/></svg><div class="chart-tip hidden" id="vcTip"></div>`;
    box.innerHTML = svg;
    const svgEl = box.querySelector("svg"), hit = box.querySelector("#vcHit"), tip = box.querySelector("#vcTip"), cross = box.querySelector("#vcCross");
    const tAt = (ev) => { const r = svgEl.getBoundingClientRect(); const px = ((ev.clientX - r.left) / r.width) * W; return clamp(((px - m.l) / (W - m.l - m.r)) * dur, 0, dur); };
    hit.addEventListener("mousemove", (ev) => {
      const t = tAt(ev);
      const s = curve[clamp(Math.floor(t / step), 0, curve.length - 1)];
      cross.setAttribute("x1", x(t)); cross.setAttribute("x2", x(t)); cross.setAttribute("visibility", "visible");
      tip.innerHTML = `<strong>${fmtTs(t)}</strong> · moment score ${(s * 100).toFixed(0)}<div style="color:#94a3b8">click to preview</div>`;
      tip.classList.remove("hidden");
      const bx = box.getBoundingClientRect();
      tip.style.left = `${clamp(ev.clientX - bx.left + 12, 0, bx.width - 170)}px`;
      tip.style.top = `${ev.clientY - bx.top - 40}px`;
    });
    hit.addEventListener("mouseleave", () => { tip.classList.add("hidden"); cross.setAttribute("visibility", "hidden"); });
    hit.addEventListener("click", (ev) => { const vid = $("vodVideo"); vid.currentTime = tAt(ev); vid.play().catch(() => {}); });
  }

  // ---------------------------------------------------------------- clip review
  function visibleClips() { const f = $("reviewFilter").value; return f ? S.clips.filter((c) => c.status === f) : S.clips; }
  function renderClipsList() {
    const list = visibleClips();
    $("reviewCount").textContent = `${list.length} clips`;
    $("clipsList").innerHTML = list.length
      ? list.map((c) => `
          <div class="item clickable ${c.id === S.selectedClipId ? "selected" : ""}" data-cid="${esc(c.id)}">
            <div style="display:flex;justify-content:space-between;gap:6px;">
              <strong class="mono">${esc(c.id)} <span class="sub">v${c.version}</span></strong>
              <span class="tag ${c.status === "approved" ? "tag-green" : c.status === "trashed" ? "tag-red" : "tag-amber"}">${esc(c.status)}</span>
            </div>
            <div>${esc(c.title)}</div>
            <div class="sub">${esc(c.channel_slug)} · ${esc(c.pipeline)}${c.vl_report?.score != null ? ` · 👁️ ${c.vl_report.score}/100` : ""}</div>
          </div>`).join("")
      : `<div class="item sub">No clips here. Import a clip in Overview or harvest a VOD!</div>`;
  }
  $("reviewFilter").addEventListener("change", renderClipsList);

  function renderEyes(vl) {
    const card = vl?.scorecard || {};
    $("eyesVerdict").textContent = vl?.verdict ? `${vl.verdict} · ${vl.score}/100` : "not inspected";
    $("eyesVerdict").className = `tag ${vl?.verdict === "APPROVE" ? "tag-green" : vl?.verdict === "TRASH" ? "tag-red" : vl?.verdict ? "tag-amber" : ""}`;
    $("eyesSummary").textContent = vl?.summary ? `${vl.summary} (${vl.engine || "?"})` : "Run a render to get a VL Eyes report.";
    const cats = ["hook", "framing", "captions", "pacing", "audio", "visual_quality"];
    $("eyesScores").innerHTML = Object.keys(card).length ? cats.map((k) => `<span class="lbl">${k.replace("_", " ")}</span><span class="track"><span style="width:${clamp((card[k] || 0) * 10, 0, 100)}%"></span></span><span class="val">${card[k] ?? "–"}</span>`).join("") : "";
    const notes = Object.fromEntries((vl?.frame_notes || []).map((n) => [n.label, n.notes]));
    $("eyesFrames").innerHTML = (vl?.frames || []).filter((f) => f.url).map((f) => `<figure><img src="${esc(f.url)}" alt="${esc(f.label)} frame at ${f.t}s" data-seekclip="${f.t}" title="${esc(notes[f.label] || "")}" loading="lazy"/><figcaption>${esc(f.label)} @${f.t}s</figcaption></figure>`).join("");
    const defects = vl?.defects || [];
    $("eyesDefects").innerHTML = defects.map((d) => `<div class="item"><span class="tag tag-amber">${esc(d.category)}</span> ${d.timestamp ? `<span class="mono sub">${esc(d.timestamp)}</span> ` : ""}${esc(d.issue)}</div>`).join("");
  }
  $("eyesFrames").addEventListener("click", (e) => { const im = e.target.closest("[data-seekclip]"); if (im) { $("revVideo").currentTime = Number(im.dataset.seekclip); } });

  // S.selectedClipId is always the clip on screen: every button works on it.
  function selectClip(id) {
    const c = S.clips.find((x) => x.id === id);
    if (!c) return;
    if (id !== S.selectedClipId) $("rating6DBox").innerHTML = "";
    S.selectedClipId = id;
    renderClipsList();
    $("reviewEmpty").classList.add("hidden");
    $("reviewStage").classList.remove("hidden");
    $("revChan").textContent = c.channel_slug;
    $("revVer").textContent = `v${c.version} · rejects: ${c.reject_count}`;
    $("revStatus").textContent = c.status;
    $("revStatus").className = `tag ${c.status === "approved" ? "tag-green" : c.status === "trashed" ? "tag-red" : "tag-amber"}`;
    $("revTitle").textContent = c.title;
    const vid = $("revVideo");
    if (c.media_url && !vid.src.endsWith(c.media_url)) vid.src = c.media_url;
    renderEyes(c.vl_report);
    $("revProbes").textContent = JSON.stringify({ probes: c.probes, render: c.vl_report?.render }, null, 2);
    $("revHistory").innerHTML = (c.feedback || []).length
      ? c.feedback.map((f) => `<div class="item"><div><strong>${esc(f.verdict)}</strong> <span class="sub">${esc(f.distilled_by || f.actor)}</span></div><div>${esc(f.critique)}</div></div>`).join("")
      : `<div class="item sub">No feedback yet. Tell the local Student what to improve!</div>`;
    const running = [...S.jobs.values()].find((j) => j.clip_id === id && (j.status === "queued" || j.status === "running"));
    if (running) showInlineJob(running); else $("revJob").classList.add("hidden");
    if (S.rpane === "compare" && S.cmpOf !== `${id} ${c.version}`) loadCompare();
    if (S.rpane === "edit") loadEditor();
    if (S.rpane === "publish") loadPublish();
  }

  async function loadClips(open) {
    const d = await api("/api/clips");
    S.clips = d.clips || [];
    renderClipsList();
    const vis = visibleClips(), has = (id) => id && S.clips.some((c) => c.id === id);
    if (has(open) && !pane.edit.dirty && !pane.publish.dirty) selectClip(open);
    else if (has(S.selectedClipId)) selectClip(S.selectedClipId);
    else if (vis.length) selectClip(vis[0].id);
    else if (S.selectedClipId) { // it was deleted, and there is nothing to show instead
      S.selectedClipId = null;
      $("revVideo").pause();
      $("reviewStage").classList.add("hidden");
      $("reviewEmpty").classList.remove("hidden");
    }
  }
  $("clipsList").addEventListener("click", (e) => { const it = e.target.closest("[data-cid]"); if (it) selectClip(it.dataset.cid); });

  async function runCritique(verdict, forceTeacher = false) {
    if (!S.selectedClipId) return;
    const critique = $("revCritique").value.trim();
    if (verdict === "RE_EDIT" && !critique) { $("revCritique").focus(); return toast("Write what needs fixing (e.g. 'music too loud')"); }
    try {
      const res = await api(`/api/clips/${S.selectedClipId}/critique`, { method: "POST", body: JSON.stringify({ verdict, critique, force_teacher: forceTeacher }) });
      $("revCritique").value = "";
      if (res.job) {
        onJobEvent({ job_id: res.job.id, kind: "critique", clip_id: S.selectedClipId, channel_slug: res.job.channel_slug, status: "queued", pct: 0, text: "Queued" });
        toast("Queued: local Student is patching, re-rendering & logging a DPO pair");
      } else {
        toast(`Clip marked ${verdict}`);
        const cur = visibleClips().findIndex((c) => c.id === S.selectedClipId);
        await loadClips();
        const vis = visibleClips();
        if (vis.length) selectClip(vis[Math.min(Math.max(cur, 0), vis.length - 1)].id);
        loadSystem();
      }
    } catch (err) { toast(err.message); }
  }
  $("btnRevApprove").addEventListener("click", () => runCritique("APPROVE"));
  $("btnRevFix").addEventListener("click", () => runCritique("RE_EDIT", false));
  $("btnRevTeacher").addEventListener("click", () => runCritique("RE_EDIT", true));
  $("btnRevTrash").addEventListener("click", () => runCritique("TRASH"));
  $("revCritique").addEventListener("keydown", (e) => { if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) { e.preventDefault(); runCritique("RE_EDIT"); } });

  function setRPane(p) {
    S.rpane = p;
    document.querySelectorAll("[data-rpane]").forEach((b) => b.classList.toggle("active", b.dataset.rpane === p));
    for (const k of ["review", "compare", "edit", "publish"]) $(`rpane-${k}`).classList.toggle("hidden", k !== p);
    if (p !== "review") $("revVideo").pause();
    if (p !== "compare") document.querySelectorAll("#cmpVideos video").forEach((v) => v.pause());
    if (p === "compare") loadCompare();
    if (p === "edit") loadEditor();
    if (p === "publish") loadPublish(false, true);
  }
  document.querySelectorAll("[data-rpane]").forEach((b) => b.addEventListener("click", () => setRPane(b.dataset.rpane)));

  // ---------------------------------------------------------------- compare (side-by-side / A/B)
  async function loadCompare() {
    const id = S.selectedClipId;
    if (!id) return;
    const d = await api(`/api/clips/${id}/versions`);
    if (S.selectedClipId !== id) return;
    S.cmpOf = `${id} ${S.clips.find((c) => c.id === id)?.version}`;
    S.versions = (d.versions || []).filter((v) => v.available);
    const vs = S.versions.map((v) => v.version);
    S.cmpSel = S.cmpSel.filter((v) => vs.includes(v));
    if (!S.cmpSel.length) S.cmpSel = vs.slice(-2);
    S.abIndex = 0;
    renderCompare();
  }
  function renderCompare() {
    $("cmpPickers").innerHTML = S.versions.map((v) => `<button class="ver-chip ${S.cmpSel.includes(v.version) ? "on" : ""}" data-ver="${v.version}" type="button" title="${esc(v.note)}">v${v.version} <span class="sub">${esc((v.note || "").slice(0, 26))}</span></button>`).join("") || `<span class="sub">Only one rendered version so far — critique the clip to create v2.</span>`;
    const sel = S.versions.filter((v) => S.cmpSel.includes(v.version));
    const abMode = $("cmpAB").classList.contains("btn-purple");
    const shown = abMode && sel.length >= 2 ? [sel[S.abIndex % sel.length]] : sel;
    $("cmpVideos").innerHTML = shown.map((v, i) => `<div class="cmp-cell"><span class="tag tag-sky cmp-label">v${v.version}${abMode ? " (A/B)" : ""} · 👁️ ${v.vl_report?.score ?? "–"}</span><div class="video-box"><video src="${esc(v.media_url)}" playsinline preload="auto" data-idx="${i}" ${i > 0 && $("cmpMuteOthers").checked ? "muted" : ""} controls></video></div></div>`).join("");
    wireSync();
    renderDiff(sel);
  }
  function flatten(o, p = "", out = {}) {
    if (o && typeof o === "object" && !Array.isArray(o)) { for (const [k, v] of Object.entries(o)) flatten(v, p ? `${p}.${k}` : k, out); }
    else out[p] = Array.isArray(o) ? JSON.stringify(o) : o;
    return out;
  }
  function renderDiff(sel) {
    if (sel.length < 2) { $("cmpDiff").textContent = "Select two or more versions to see what changed."; return; }
    const [a, b] = [sel[0], sel[sel.length - 1]];
    const fa = flatten(a.plan), fb = flatten(b.plan);
    const keys = [...new Set([...Object.keys(fa), ...Object.keys(fb)])].filter((k) => !k.endsWith("path") && JSON.stringify(fa[k]) !== JSON.stringify(fb[k])).sort();
    const metric = (v, path) => path.split(".").reduce((o, k) => (o == null ? o : o[k]), v);
    const metrics = [["duration", "probes.video.duration_sec", "s"], ["loudness", "probes.audio.integrated_lufs", " LUFS"], ["cuts/min", "probes.pacing.cuts_per_min", ""], ["dead air", "probes.pacing.silence_ratio", ""], ["sharpness", "probes.video.sharpness_score", ""], ["VL score", "vl_report.score", "/100"]];
    const lines = [`v${a.version} → v${b.version}   (${b.note || ""})`, "", "PLAN CHANGES:"];
    lines.push(...(keys.length ? keys.map((k) => `  ${k}: ${JSON.stringify(fa[k])} → ${JSON.stringify(fb[k])}`) : ["  (none)"]));
    lines.push("", "MEASURED:");
    for (const [label, path, unit] of metrics) lines.push(`  ${label.padEnd(10)} ${metric(a, path) ?? "–"}${unit}  →  ${metric(b, path) ?? "–"}${unit}`);
    $("cmpDiff").textContent = lines.join("\n");
  }
  function cmpVideos() { return [...document.querySelectorAll("#cmpVideos video")]; }
  function wireSync() {
    const vids = cmpVideos();
    if (vids.length < 2) return;
    const master = vids[0];
    master.addEventListener("play", () => vids.slice(1).forEach((v) => { v.currentTime = master.currentTime; v.play().catch(() => {}); }));
    master.addEventListener("pause", () => vids.slice(1).forEach((v) => v.pause()));
    master.addEventListener("seeked", () => vids.slice(1).forEach((v) => { v.currentTime = master.currentTime; }));
    master.addEventListener("timeupdate", () => vids.slice(1).forEach((v) => { if (Math.abs(v.currentTime - master.currentTime) > 0.2 && master.currentTime < v.duration) v.currentTime = master.currentTime; }));
  }
  $("cmpPickers").addEventListener("click", (e) => {
    const b = e.target.closest("[data-ver]");
    if (!b) return;
    const v = Number(b.dataset.ver);
    S.cmpSel = S.cmpSel.includes(v) ? S.cmpSel.filter((x) => x !== v) : [...S.cmpSel, v].sort((x, y) => x - y).slice(-3);
    renderCompare();
  });
  function cmpTogglePlay() { const v = cmpVideos()[0]; if (!v) return; if (v.paused) v.play().catch(() => {}); else v.pause(); }
  function cmpAB() {
    const btn = $("cmpAB");
    const vids = cmpVideos();
    const t = vids[0] ? vids[0].currentTime : 0;
    const playing = vids[0] && !vids[0].paused;
    if (!btn.classList.contains("btn-purple")) btn.classList.add("btn-purple"); else S.abIndex++;
    renderCompare();
    const nv = cmpVideos()[0];
    if (nv) { nv.addEventListener("loadedmetadata", () => { nv.currentTime = Math.min(t, nv.duration || t); if (playing) nv.play().catch(() => {}); }, { once: true }); }
    toast(`A/B: showing v${S.versions.filter((v) => S.cmpSel.includes(v.version))[S.abIndex % Math.max(1, S.cmpSel.length)]?.version ?? "?"} — press B to swap, click 'A/B' off via Compare chips`);
  }
  $("cmpPlay").addEventListener("click", cmpTogglePlay);
  $("cmpAB").addEventListener("click", (e) => { if (e.shiftKey) { $("cmpAB").classList.remove("btn-purple"); renderCompare(); } else cmpAB(); });
  $("cmpMuteOthers").addEventListener("change", renderCompare);

  // ---------------------------------------------------------------- timeline & crop editor
  async function loadEditor() {
    const c = S.clips.find((x) => x.id === S.selectedClipId), P = pane.edit;
    if (!c) return;
    const changed = P.version !== c.version;
    if (P.id === c.id && P.sent && changed) P.dirty = false; // the new version is the edit made here
    if (keepPane(P, c, changed)) return;
    if (P.id !== c.id) { P.id = null; P.dirty = false; S.editor = null; $("tlTrack").innerHTML = ""; $("tlCuts").innerHTML = ""; }
    const ask = P.ask = {};
    let info;
    try { info = await api(`/api/clips/${c.id}/source-info`); } catch (err) { toast(err.message); return; }
    if (P.ask !== ask || S.selectedClipId !== c.id || (P.id === c.id && P.dirty && keepPane(P, c, changed))) return;
    paneLoaded(P, c);
    const plan = JSON.parse(JSON.stringify(info.plan || c.plan || {}));
    if (plan.pipeline === "faceless_explainer") { $("tlTrack").innerHTML = `<div class="sub" style="padding:14px;">Faceless explainers are edited via beats — use critique or the vault for now.</div>`; return; }
    S.editor = { clipId: c.id, plan, cuts: JSON.parse(JSON.stringify(plan.cuts || [])), dur: info.duration_sec || 60, srcW: info.width || 1920, srcH: info.height || 1080, sel: 0, img: null, playhead: 0 };
    fillAudioControls(plan);
    renderTimeline();
    selectCut(0);
  }
  function fillAudioControls(plan) {
    const bgm = S.assets.filter((a) => a.kind === "bgm"), sfx = S.assets.filter((a) => a.kind === "sfx");
    const track = plan.bgm?.track || "";
    const match = (list, name) => list.find((a) => a.rel_path === name || a.name === name || a.rel_path.endsWith(`/${name}`));
    $("edBgmTrack").innerHTML = `<option value="">(no music)</option>${bgm.map((a) => `<option value="${esc(a.rel_path)}">${esc(a.name)} · ${esc(a.scope)}</option>`).join("")}`;
    $("edBgmTrack").value = plan.bgm?.enabled ? (match(bgm, track)?.rel_path || "") : "";
    $("edBgmVol").value = plan.bgm?.volume ?? 0.3;
    $("edBgmVolVal").textContent = Number($("edBgmVol").value).toFixed(2);
    $("edDuck").value = String(plan.bgm?.ducking?.enabled ?? true);
    $("edHook").innerHTML = `<option value="">(none)</option>${sfx.map((a) => `<option value="${esc(a.rel_path)}">${esc(a.name)}</option>`).join("")}`;
    $("edHook").value = plan.sfx?.hook?.enabled ? (match(sfx, plan.sfx.hook.file || "")?.rel_path || "") : "";
    $("edCapStyle").value = plan.captions?.style || "highlight";
    $("edCapWords").value = plan.captions?.words_per_chunk ?? 3;
    $("edCapOn").value = String(plan.captions?.enabled ?? true);
    $("edCensor").value = String(plan.captions?.censor ?? true);
  }
  $("edBgmVol").addEventListener("input", () => { $("edBgmVolVal").textContent = Number($("edBgmVol").value).toFixed(2); });
  if (!S.assets.length) api("/api/assets").then((d) => { S.assets = d.assets || []; }).catch(() => {});

  function renderTimeline() {
    const E = S.editor; if (!E) return;
    const pct = (t) => `${(clamp(t, 0, E.dur) / E.dur) * 100}%`;
    let html = E.cuts.map((c, i) => `<div class="seg-cut ${i === E.sel ? "sel" : ""}" data-cut="${i}" style="left:${pct(c.start)};width:calc(${pct(c.end)} - ${pct(c.start)})" title="Cut ${i + 1}: ${c.start.toFixed(2)}–${c.end.toFixed(2)}s"><span class="h l" data-h="l"></span><span class="h r" data-h="r"></span></div>`).join("");
    const ticks = 6;
    for (let i = 0; i <= ticks; i++) html += `<span class="tick" style="left:${(i / ticks) * 100}%">${fmtTs((E.dur * i) / ticks)}</span>`;
    html += `<span class="playhead" style="left:${pct(E.playhead)}"></span>`;
    $("tlTrack").innerHTML = html;
    $("tlCuts").innerHTML = E.cuts.map((c, i) => `<div class="item ${i === E.sel ? "selected" : ""}" style="display:grid;grid-template-columns:auto 1fr 1fr 90px 130px auto;gap:6px;align-items:center;" data-row="${i}">
        <strong>#${i + 1}</strong>
        <label class="sub">start <input class="input" type="number" step="0.05" min="0" value="${c.start.toFixed(2)}" data-f="start" data-i="${i}" /></label>
        <label class="sub">end <input class="input" type="number" step="0.05" min="0" value="${c.end.toFixed(2)}" data-f="end" data-i="${i}" /></label>
        <label class="sub">speed <select data-f="speed" data-i="${i}">${[0.5, 0.75, 1, 1.25, 1.5, 2].map((s) => `<option value="${s}" ${Number(c.speed || 1) === s ? "selected" : ""}>${s}×</option>`).join("")}</select></label>
        <span class="sub">${(c.end - c.start).toFixed(1)}s · ${esc(c.layout_mode || E.plan.composition?.mode || "full_action")}</span>
        <button class="btn btn-sm btn-red" data-delcut="${i}" type="button" ${E.cuts.length <= 1 ? "disabled" : ""}>✕</button></div>`).join("");
  }
  $("tlCuts").addEventListener("change", (e) => {
    const el = e.target.closest("[data-f]"); if (!el || !S.editor) return;
    const c = S.editor.cuts[Number(el.dataset.i)];
    const v = Number(el.value);
    if (el.dataset.f === "start") c.start = clamp(v, 0, c.end - 0.3);
    else if (el.dataset.f === "end") c.end = clamp(v, c.start + 0.3, S.editor.dur);
    else c.speed = v;
    renderTimeline();
  });
  $("tlCuts").addEventListener("click", (e) => {
    const d = e.target.closest("[data-delcut]");
    if (d) { editChanged(); S.editor.cuts.splice(Number(d.dataset.delcut), 1); S.editor.sel = 0; renderTimeline(); selectCut(0); return; }
    const row = e.target.closest("[data-row]");
    if (row && !e.target.closest("input,select")) selectCut(Number(row.dataset.row));
  });
  $("tlAdd").addEventListener("click", () => {
    const E = S.editor; if (!E) return;
    const s = clamp(E.playhead, 0, Math.max(0, E.dur - 1));
    editChanged();
    E.cuts.push({ start: s, end: Math.min(E.dur, s + 5), speed: 1 });
    E.cuts.sort((a, b) => a.start - b.start);
    renderTimeline();
    selectCut(E.cuts.findIndex((c) => c.start === s));
  });
  const reloadEditor = () => { pane.edit.id = null; loadEditor(); };
  $("tlReset").addEventListener("click", reloadEditor);
  $("edNewsLoad").addEventListener("click", reloadEditor);
  const editChanged = () => { if (S.editor) { pane.edit.dirty = true; pane.edit.sent = false; } };
  for (const ev of ["input", "change"]) $("rpane-edit").addEventListener(ev, editChanged);

  let tlDrag = null;
  $("tlTrack").addEventListener("pointerdown", (e) => {
    const E = S.editor; if (!E) return;
    const rect = $("tlTrack").getBoundingClientRect();
    const t = ((e.clientX - rect.left) / rect.width) * E.dur;
    const seg = e.target.closest("[data-cut]");
    if (!seg) { E.playhead = clamp(t, 0, E.dur); renderTimeline(); loadCropFrame(E.playhead); return; }
    const i = Number(seg.dataset.cut);
    const c = E.cuts[i];
    tlDrag = { i, mode: e.target.dataset.h || "move", t0: t, s0: c.start, e0: c.end };
    $("tlTrack").setPointerCapture(e.pointerId);
    if (E.sel !== i) selectCut(i);
  });
  $("tlTrack").addEventListener("pointermove", (e) => {
    if (!tlDrag || !S.editor) return;
    editChanged();
    const E = S.editor, rect = $("tlTrack").getBoundingClientRect();
    const t = ((e.clientX - rect.left) / rect.width) * E.dur;
    const c = E.cuts[tlDrag.i], dt = t - tlDrag.t0;
    if (tlDrag.mode === "l") c.start = clamp(tlDrag.s0 + dt, 0, c.end - 0.3);
    else if (tlDrag.mode === "r") c.end = clamp(tlDrag.e0 + dt, c.start + 0.3, E.dur);
    else { const len = tlDrag.e0 - tlDrag.s0; c.start = clamp(tlDrag.s0 + dt, 0, E.dur - len); c.end = c.start + len; }
    renderTimeline();
  });
  $("tlTrack").addEventListener("pointerup", () => { if (tlDrag) { const i = tlDrag.i; tlDrag = null; loadCropFrame(S.editor.cuts[i].start); } });

  function cutMode(c) { return c.layout_mode || S.editor.plan.composition?.mode || "full_action"; }
  function selectCut(i) {
    const E = S.editor; if (!E || !E.cuts[i]) return;
    E.sel = i;
    renderTimeline();
    const c = E.cuts[i];
    $("cropLayout").value = c.layout_mode || "";
    $("cropFocus").value = c.focus_x ?? E.plan.composition?.focus_x ?? 0.5;
    $("cropMode").textContent = cutMode(c);
    loadCropFrame(c.start + 0.1);
  }
  function loadCropFrame(t) {
    const E = S.editor; if (!E) return;
    const img = new Image();
    img.onload = () => { E.img = img; drawCrop(); };
    img.onerror = () => { E.img = null; drawCrop(); };
    img.src = `/api/clips/${encodeURIComponent(E.clipId)}/source-frame?t=${t.toFixed(2)}&w=640`;
  }
  // The renderer clamps crops with min(); mirror that so boxes never draw outside the frame.
  function fitBox(b) {
    const E = S.editor;
    const x = clamp(b.x, 0, E.srcW - 32), y = clamp(b.y, 0, E.srcH - 32);
    return { x, y, w: clamp(b.w, 32, E.srcW - x), h: clamp(b.h, 32, E.srcH - y) };
  }
  function cropBoxes() {
    const E = S.editor, c = E.cuts[E.sel], comp = E.plan.composition || {};
    return {
      face: fitBox(c.facecam_crop || comp.facecam_crop || { x: 0, y: 0, w: 480, h: 270 }),
      game: fitBox(c.gameplay_crop || comp.gameplay_crop || { x: 420, y: 0, w: 1080, h: 1080 }),
    };
  }
  function drawCrop() {
    const E = S.editor; if (!E) return;
    const cv = $("cropCanvas"), ctx = cv.getContext("2d");
    cv.width = 640; cv.height = Math.round(640 * (E.srcH / E.srcW));
    const k = cv.width / E.srcW;
    ctx.fillStyle = "#000"; ctx.fillRect(0, 0, cv.width, cv.height);
    if (E.img) ctx.drawImage(E.img, 0, 0, cv.width, cv.height);
    const c = E.cuts[E.sel]; if (!c) return;
    const mode = cutMode(c);
    $("cropMode").textContent = mode;
    const rect = (b, col, label) => {
      ctx.fillStyle = col.replace("1)", ".18)"); ctx.fillRect(b.x * k, b.y * k, b.w * k, b.h * k);
      ctx.strokeStyle = col; ctx.lineWidth = 2; ctx.strokeRect(b.x * k, b.y * k, b.w * k, b.h * k);
      ctx.fillStyle = col; ctx.fillRect(b.x * k + b.w * k - 10, b.y * k + b.h * k - 10, 10, 10);
      ctx.font = "bold 12px Inter, sans-serif"; ctx.fillText(label, b.x * k + 6, b.y * k + 16);
    };
    if (mode === "split_facecam") {
      const { face, game } = cropBoxes();
      rect(game, "rgba(217,89,38,1)", "gameplay (bottom)");
      rect(face, "rgba(57,135,229,1)", "facecam (top)");
    } else {
      const w = E.srcH * 9 / 16;
      const fx = mode === "full_facecam" ? Number($("cropFocus").value) : 0.5;
      const x = Math.max(0, (E.srcW - w) * fx);
      ctx.strokeStyle = "rgba(57,135,229,1)"; ctx.lineWidth = 2; ctx.strokeRect(x * k, 0, w * k, cv.height);
      ctx.fillStyle = "rgba(0,0,0,.45)"; ctx.fillRect(0, 0, x * k, cv.height); ctx.fillRect((x + w) * k, 0, cv.width - (x + w) * k, cv.height);
    }
  }
  let cropDrag = null;
  const cv = $("cropCanvas");
  cv.addEventListener("pointerdown", (e) => {
    const E = S.editor; if (!E || cutMode(E.cuts[E.sel]) !== "split_facecam") return;
    const r = cv.getBoundingClientRect(), k = (cv.width / E.srcW) * (r.width / cv.width);
    const px = (e.clientX - r.left) / k, py = (e.clientY - r.top) / k;
    const { face, game } = cropBoxes();
    for (const [name, b] of [["facecam_crop", face], ["gameplay_crop", game]]) {
      const corner = Math.abs(px - (b.x + b.w)) < 16 / k && Math.abs(py - (b.y + b.h)) < 16 / k;
      if (corner || (px >= b.x && px <= b.x + b.w && py >= b.y && py <= b.y + b.h)) {
        const c = E.cuts[E.sel];
        c[name] = { ...b };
        cropDrag = { name, mode: corner ? "resize" : "move", px, py, b0: { ...b }, k };
        cv.setPointerCapture(e.pointerId);
        return;
      }
    }
  });
  cv.addEventListener("pointermove", (e) => {
    if (!cropDrag) return;
    editChanged();
    const E = S.editor, r = cv.getBoundingClientRect();
    const px = (e.clientX - r.left) / cropDrag.k, py = (e.clientY - r.top) / cropDrag.k;
    const b = E.cuts[E.sel][cropDrag.name], b0 = cropDrag.b0;
    if (cropDrag.mode === "move") { b.x = Math.round(clamp(b0.x + px - cropDrag.px, 0, E.srcW - b0.w)); b.y = Math.round(clamp(b0.y + py - cropDrag.py, 0, E.srcH - b0.h)); }
    else { b.w = Math.round(clamp(b0.w + px - cropDrag.px, 32, E.srcW - b0.x)); b.h = Math.round(clamp(b0.h + py - cropDrag.py, 32, E.srcH - b0.y)); }
    drawCrop();
  });
  cv.addEventListener("pointerup", () => { cropDrag = null; });
  $("cropLayout").addEventListener("change", () => { const E = S.editor; if (!E) return; const c = E.cuts[E.sel]; if ($("cropLayout").value) c.layout_mode = $("cropLayout").value; else delete c.layout_mode; renderTimeline(); drawCrop(); });
  $("cropFocus").addEventListener("input", () => { const E = S.editor; if (!E) return; E.cuts[E.sel].focus_x = Number($("cropFocus").value); drawCrop(); });

  $("edRender").addEventListener("click", async () => {
    const E = S.editor; if (!E) return toast("Open a clip first");
    const plan = JSON.parse(JSON.stringify(E.plan));
    plan.cuts = E.cuts.map((c) => ({ ...c, start: Number(c.start.toFixed(2)), end: Number(c.end.toFixed(2)) }));
    const track = $("edBgmTrack").value;
    plan.bgm = { ...(plan.bgm || {}), track, enabled: !!track, volume: Number($("edBgmVol").value), ducking: { ...(plan.bgm?.ducking || {}), enabled: $("edDuck").value === "true" } };
    const hook = $("edHook").value;
    plan.sfx = { ...(plan.sfx || {}), hook: { ...(plan.sfx?.hook || {}), file: hook, enabled: !!hook } };
    plan.captions = { ...(plan.captions || {}), style: $("edCapStyle").value || plan.captions?.style, words_per_chunk: clamp(Number($("edCapWords").value) || 3, 1, 6), enabled: $("edCapOn").value === "true", censor: $("edCensor").value === "true" };
    // From here on, the next version is this edit, not somebody else's.
    pane.edit.sent = true;
    pane.edit.version = S.clips.find((c) => c.id === E.clipId)?.version;
    $("edNews").classList.add("hidden");
    try {
      const r = await api(`/api/clips/${E.clipId}/manual-edit`, { method: "POST", body: JSON.stringify({ plan, note: $("edNote").value }) });
      onJobEvent({ job_id: r.job.id, kind: "manual_edit", clip_id: E.clipId, channel_slug: r.job.channel_slug, status: "queued", pct: 0, text: "Queued" });
      $("edNote").value = "";
      toast("Gold edit queued — saved as a chosen DPO example when rendered");
    } catch (err) { pane.edit.sent = false; toast(err.message); }
  });

  // ---------------------------------------------------------------- publish
  const LIMITS = { youtube_shorts: { title: 100, body: 5000, label: "YouTube Shorts" }, tiktok: { title: 0, body: 2200, label: "TikTok" }, instagram_reels: { title: 0, body: 2200, label: "Instagram Reels" } };
  /** `news`: a new package was written. `again`: load it even if this clip is already shown. */
  async function loadPublish(news = false, again = false) {
    const c = S.clips.find((x) => x.id === S.selectedClipId), P = pane.publish;
    if (!c || keepPane(P, c, news, again || P.version !== c.version)) return;
    const ask = P.ask = {};
    let d;
    try { d = await api(`/api/publish/${c.id}`); } catch (err) { toast(err.message); return; }
    if (P.ask !== ask || S.selectedClipId !== c.id || (P.id === c.id && P.dirty && keepPane(P, c, news))) return;
    paneLoaded(P, c);
    S.publish = d;
    $("pubThumb").src = d.thumbnail_url ? `${d.thumbnail_url}?t=${Date.now()}` : "";
    $("pubThumb").alt = d.thumbnail_url ? "Selected thumbnail frame" : "No thumbnail yet — generate the package";
    $("pubTargets").innerHTML = `Webhook: ${d.targets.webhook ? "✅" : "—"} · Buffer: ${d.targets.buffer ? "✅" : "—"} · YouTube: ${d.targets.youtube ? "✅" : "—"}<br/><span class="sub">Configure in Providers → Publishing.</span>`;
    for (const [id, t] of [["pubWebhook", "webhook"], ["pubBuffer", "buffer"], ["pubYoutube", "youtube"]]) $(id).disabled = !d.targets[t];
    const pkg = d.package || {};
    $("pubPlatforms").innerHTML = Object.entries(LIMITS).map(([p, lim]) => {
      const v = pkg.platforms?.[p] || {};
      return `<div class="item plat-card" data-plat="${p}">
        <strong>${lim.label}</strong>
        ${lim.title ? `<label class="fl" style="margin-top:6px;">Title</label><input class="input" data-k="title" maxlength="${lim.title}" value="${esc(v.title || "")}" /><div class="count" data-c="title"></div>` : ""}
        <label class="fl" style="margin-top:6px;">Description / caption</label><textarea data-k="description">${esc(v.description || "")}</textarea><div class="count" data-c="description"></div>
        <label class="fl">Hashtags</label><input class="input" data-k="hashtags" value="${esc((v.hashtags || []).join(" "))}" />
      </div>`;
    }).join("");
    updateCounts();
    $("pubHistory").innerHTML = (d.history || []).length ? d.history.map((h) => `<div class="item"><span class="tag ${h.status === "ok" ? "tag-green" : "tag-red"}">${esc(h.status)}</span> <strong>${esc(h.target)}</strong> · ${esc(h.platform)} <span class="sub">${new Date(h.created_at * 1000).toLocaleString()}</span>${h.response?.url ? ` · <a href="${esc(h.response.url)}" target="_blank" rel="noopener">${esc(h.response.url)}</a>` : ""}${h.response?.error ? `<div class="sub">${esc(h.response.error)}</div>` : ""}</div>`).join("") : `<div class="item sub">Nothing published yet. ${pkg.engine ? `Package by ${esc(pkg.engine)}.` : "Generate a package first."}</div>`;
  }
  function updateCounts() {
    document.querySelectorAll("#pubPlatforms [data-plat]").forEach((card) => {
      const lim = LIMITS[card.dataset.plat];
      const tags = card.querySelector('[data-k="hashtags"]').value.trim();
      const title = card.querySelector('[data-k="title"]');
      if (title) { const n = title.value.length; const el = card.querySelector('[data-c="title"]'); el.textContent = `${n} / ${lim.title}`; el.classList.toggle("over", n > lim.title); }
      const n = card.querySelector('[data-k="description"]').value.length + (tags ? tags.length + 2 : 0);
      const el = card.querySelector('[data-c="description"]'); el.textContent = `${n} / ${lim.body} incl. hashtags`; el.classList.toggle("over", n > lim.body);
    });
  }
  $("pubPlatforms").addEventListener("input", () => { pane.publish.dirty = true; updateCounts(); });
  $("pubNewsLoad").addEventListener("click", () => { pane.publish.id = null; loadPublish(); });
  function collectPackage() {
    const base = (S.publish && S.publish.package) || {};
    const platforms = {};
    document.querySelectorAll("#pubPlatforms [data-plat]").forEach((card) => {
      platforms[card.dataset.plat] = {
        title: card.querySelector('[data-k="title"]')?.value || "",
        description: card.querySelector('[data-k="description"]').value,
        hashtags: card.querySelector('[data-k="hashtags"]').value.split(/[\s,]+/).filter(Boolean),
      };
    });
    return { ...base, platforms };
  }
  /** Saves the words on screen to the clip they were written for, and returns that clip's id. */
  async function savePackage() {
    const P = pane.publish, id = P.id;
    if (!id) throw new Error("Open a clip first");
    const pkg = collectPackage();
    await api(`/api/publish/${id}`, { method: "PUT", body: JSON.stringify({ package: pkg }) });
    if (P.id === id && JSON.stringify(collectPackage().platforms) === JSON.stringify(pkg.platforms)) P.dirty = false;
    return id;
  }
  $("pubGenerate").addEventListener("click", async () => {
    const id = S.selectedClipId;
    try { const r = await api(`/api/publish/${id}/package`, { method: "POST", body: "{}" }); onJobEvent({ job_id: r.job.id, kind: "publish_package", clip_id: id, status: "queued", pct: 0, text: "Queued" }); toast("Writing platform copy & picking a thumbnail…"); } catch (err) { toast(err.message); }
  });
  $("pubSave").addEventListener("click", async () => {
    try { await savePackage(); toast("Saved (platform limits re-applied)"); loadPublish(false, true); } catch (err) { toast(err.message); }
  });
  $("pubBundle").addEventListener("click", async () => {
    try {
      const id = await savePackage();
      toast("Building bundle…");
      const r = await api(`/api/publish/${id}/bundle`, { method: "POST", body: "{}" });
      const a = document.createElement("a"); a.href = r.zip_url; a.download = ""; document.body.appendChild(a); a.click(); a.remove();
      loadPublish(false, true);
    } catch (err) { toast(err.message); }
  });
  async function push(target) {
    const names = { webhook: "the configured webhook", buffer: "your Buffer queue", youtube: "YouTube (privacy from Providers, default private)" };
    if (!window.confirm(`Send ${pane.publish.id} to ${names[target]}?`)) return;
    try {
      const id = await savePackage();
      const r = await api(`/api/publish/${id}/push`, { method: "POST", body: JSON.stringify({ target }) });
      toast(`Sent to ${target}${r.result?.url ? `: ${r.result.url}` : ""}`);
    } catch (err) { toast(err.message, 7000); }
    loadPublish(false, true);
  }
  $("pubWebhook").addEventListener("click", () => push("webhook"));
  $("pubBuffer").addEventListener("click", () => push("buffer"));
  $("pubYoutube").addEventListener("click", () => push("youtube"));

  // ---------------------------------------------------------------- keyboard shortcuts
  function openHelp(show) { $("helpOverlay").classList.toggle("hidden", !show); }
  $("helpBtn").addEventListener("click", () => openHelp(true));
  $("helpClose").addEventListener("click", () => openHelp(false));
  $("helpOverlay").addEventListener("click", (e) => { if (e.target === $("helpOverlay")) openHelp(false); });
  function stepClip(dir) {
    const vis = visibleClips(); if (!vis.length) return;
    const i = vis.findIndex((c) => c.id === S.selectedClipId);
    selectClip(vis[clamp((i < 0 ? 0 : i) + dir, 0, vis.length - 1)].id);
  }
  document.addEventListener("keydown", (e) => {
    const tag = (e.target.tagName || "").toLowerCase();
    if (e.key === "Escape") { openHelp(false); if (["input", "textarea", "select"].includes(tag)) e.target.blur(); return; }
    if (["input", "textarea", "select"].includes(tag) || e.target.isContentEditable || e.ctrlKey || e.metaKey || e.altKey) return;
    if (e.key === "?") { openHelp(true); e.preventDefault(); return; }
    if (S.tab !== "review" || $("appShell").classList.contains("hidden")) return;
    const k = e.key.toLowerCase();
    const vid = $("revVideo");
    if (e.key === " ") { e.preventDefault(); if (S.rpane === "compare") cmpTogglePlay(); else if (vid.paused) vid.play().catch(() => {}); else vid.pause(); }
    else if (k === "a") runCritique("APPROVE");
    else if (k === "r") { setRPane("review"); $("revCritique").focus(); e.preventDefault(); }
    else if (k === "t") runCritique("TRASH");
    else if (k === "j") stepClip(1);
    else if (k === "k") stepClip(-1);
    else if (k === "c") setRPane(S.rpane === "compare" ? "review" : "compare");
    else if (k === "e") setRPane(S.rpane === "edit" ? "review" : "edit");
    else if (k === "p") setRPane(S.rpane === "publish" ? "review" : "publish");
    else if (k === "b" && S.rpane === "compare") cmpAB();
    else if (e.key === "ArrowRight") { vid.currentTime = Math.min((vid.duration || 0), vid.currentTime + 2); }
    else if (e.key === "ArrowLeft") { vid.currentTime = Math.max(0, vid.currentTime - 2); }
  });

  // ---------------------------------------------------------------- Taste Vault graph (zoom / pan / drag / search / tooltips)
  const GROUP_COLORS = { global: "#3987e5", channel_root: "#c98500", mistakes: "#d95926", references: "#9085e9", patterns: "#199e70", episodes: "#d55181", datasets: "#e66767" };
  const G = { nodes: [], edges: [], byId: {}, view: { s: 1, tx: 0, ty: 0 }, hover: null, drag: null, pan: null, alpha: 0, raf: 0, query: "" };
  const vc = $("vaultCanvas");
  function sizeCanvas() {
    const r = vc.getBoundingClientRect(), dpr = window.devicePixelRatio || 1;
    vc.width = Math.max(300, Math.round(r.width * dpr)); vc.height = Math.round(460 * dpr);
  }
  function toWorld(ev) { const r = vc.getBoundingClientRect(), dpr = vc.width / r.width; const sx = (ev.clientX - r.left) * dpr, sy = (ev.clientY - r.top) * dpr; return { x: (sx - G.view.tx) / G.view.s, y: (sy - G.view.ty) / G.view.s, sx, sy }; }
  function matches(n) { const q = G.query; if (!q) return true; return `${n.label} ${n.stem} ${(n.tags || []).join(" ")} ${n.rule_key}`.toLowerCase().includes(q); }
  function drawGraph() {
    const ctx = vc.getContext("2d"), dpr = window.devicePixelRatio || 1;
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.clearRect(0, 0, vc.width, vc.height);
    ctx.setTransform(G.view.s, 0, 0, G.view.s, G.view.tx, G.view.ty);
    const q = G.query;
    ctx.lineWidth = 1.5 / G.view.s;
    for (const e of G.edges) {
      const a = G.byId[e.source], b = G.byId[e.target]; if (!a || !b) continue;
      const lit = !q || (matches(a) && matches(b));
      const hl = G.hover && (G.hover === a || G.hover === b);
      ctx.strokeStyle = hl ? "rgba(203,213,225,.75)" : lit ? "rgba(148,163,184,.28)" : "rgba(148,163,184,.07)";
      ctx.beginPath(); ctx.moveTo(a.x, a.y); ctx.lineTo(b.x, b.y); ctx.stroke();
    }
    for (const n of G.nodes) {
      const on = matches(n);
      const r = (n.id === S.notePath ? 10 : 6 + Math.min(6, (n.backlinks || 0) * 0.8)) * dpr;
      ctx.globalAlpha = on ? 1 : 0.18;
      ctx.beginPath(); ctx.arc(n.x, n.y, r, 0, Math.PI * 2);
      const col = GROUP_COLORS[n.group] || "#3987e5";
      if (n.status === "superseded" || n.status === "merged") { ctx.strokeStyle = col; ctx.lineWidth = 2 * dpr; ctx.setLineDash([3 * dpr, 3 * dpr]); ctx.stroke(); ctx.setLineDash([]); }
      else { ctx.fillStyle = col; ctx.fill(); ctx.strokeStyle = "#070b13"; ctx.lineWidth = 2 * dpr; ctx.stroke(); }
      if (n.id === S.notePath || (q && on)) { ctx.strokeStyle = "#fff"; ctx.lineWidth = 2 * dpr; ctx.beginPath(); ctx.arc(n.x, n.y, r + 3 * dpr, 0, Math.PI * 2); ctx.stroke(); }
      if (G.view.s > 0.55 || n === G.hover) { ctx.fillStyle = "#cbd5e1"; ctx.font = `${11 * dpr}px Inter, sans-serif`; ctx.fillText(n.label, n.x + r + 4 * dpr, n.y + 4 * dpr); }
      ctx.globalAlpha = 1;
    }
  }
  function tick() {
    const N = G.nodes, dpr = window.devicePixelRatio || 1, W = vc.width / G.view.s, H = vc.height / G.view.s;
    const k = (G.nodes.length < 12 ? 95 : 60) * dpr;
    for (let i = 0; i < N.length; i++) {
      const a = N[i];
      for (let j = i + 1; j < N.length; j++) {
        const b = N[j]; let dx = b.x - a.x, dy = b.y - a.y; const d2 = Math.max(dx * dx + dy * dy, 25);
        const f = (k * k) / d2 * G.alpha; const d = Math.sqrt(d2); dx /= d; dy /= d;
        if (!a.fixed) { a.vx -= dx * f; a.vy -= dy * f; } if (!b.fixed) { b.vx += dx * f; b.vy += dy * f; }
      }
    }
    for (const e of G.edges) {
      const a = G.byId[e.source], b = G.byId[e.target]; if (!a || !b) continue;
      const dx = b.x - a.x, dy = b.y - a.y, d = Math.max(1, Math.hypot(dx, dy)), f = (d - k * 1.4) * 0.02 * G.alpha;
      if (!a.fixed) { a.vx += (dx / d) * f; a.vy += (dy / d) * f; } if (!b.fixed) { b.vx -= (dx / d) * f; b.vy -= (dy / d) * f; }
    }
    const cx = (vc.width / 2 - G.view.tx) / G.view.s, cy = (vc.height / 2 - G.view.ty) / G.view.s;
    for (const n of N) {
      if (n.fixed) { n.vx = n.vy = 0; continue; }
      n.vx += (cx - n.x) * 0.002 * G.alpha; n.vy += (cy - n.y) * 0.002 * G.alpha;
      n.vx *= 0.82; n.vy *= 0.82; n.x += clamp(n.vx, -30, 30); n.y += clamp(n.vy, -30, 30);
    }
    void W; void H;
    G.alpha *= 0.985;
    drawGraph();
    G.raf = G.alpha > 0.02 ? requestAnimationFrame(tick) : 0;
  }
  function kick(a = 0.6) { G.alpha = Math.max(G.alpha, a); if (!G.raf) G.raf = requestAnimationFrame(tick); }
  function layoutGraph(raw) {
    sizeCanvas();
    const prev = G.byId;
    const W = vc.width, H = vc.height;
    G.nodes = (raw.nodes || []).map((n, i) => {
      const p = prev[n.id];
      const ang = (i / Math.max(1, raw.nodes.length)) * Math.PI * 2;
      return { ...n, x: p ? p.x : W / 2 + Math.cos(ang) * Math.min(W, H) * 0.35, y: p ? p.y : H / 2 + Math.sin(ang) * Math.min(W, H) * 0.35, vx: 0, vy: 0, fixed: false };
    });
    G.byId = Object.fromEntries(G.nodes.map((n) => [n.id, n]));
    G.edges = raw.edges || [];
    $("graphLegend").innerHTML = Object.entries(GROUP_COLORS).filter(([g]) => G.nodes.some((n) => n.group === g)).map(([g, c]) => `<span><i style="background:${c}"></i>${g}</span>`).join("") + `<span>◌ superseded</span>`;
    kick(1);
  }
  function fitGraph() {
    if (!G.nodes.length) return;
    const xs = G.nodes.map((n) => n.x), ys = G.nodes.map((n) => n.y);
    const minX = Math.min(...xs), maxX = Math.max(...xs), minY = Math.min(...ys), maxY = Math.max(...ys);
    const s = clamp(Math.min(vc.width / (maxX - minX + 160), vc.height / (maxY - minY + 120)), 0.2, 3);
    G.view = { s, tx: vc.width / 2 - ((minX + maxX) / 2) * s, ty: vc.height / 2 - ((minY + maxY) / 2) * s };
    drawGraph();
  }
  function centerOn(id) { const n = G.byId[id]; if (!n) return; G.view.tx = vc.width / 2 - n.x * G.view.s; G.view.ty = vc.height / 2 - n.y * G.view.s; drawGraph(); }
  function nodeAt(w) { const dpr = window.devicePixelRatio || 1; let best = null, bd = 14 * dpr / G.view.s + 6 * dpr; for (const n of G.nodes) { const d = Math.hypot(n.x - w.x, n.y - w.y); if (d < bd) { bd = d; best = n; } } return best; }
  vc.addEventListener("wheel", (e) => {
    e.preventDefault();
    const w = toWorld(e), f = Math.exp(-e.deltaY * 0.0015), s = clamp(G.view.s * f, 0.15, 4);
    G.view.tx = w.sx - w.x * s; G.view.ty = w.sy - w.y * s; G.view.s = s; drawGraph();
  }, { passive: false });
  vc.addEventListener("pointerdown", (e) => {
    const w = toWorld(e), n = nodeAt(w);
    vc.setPointerCapture(e.pointerId);
    if (n) { G.drag = { n, moved: false, ox: n.x - w.x, oy: n.y - w.y }; n.fixed = true; }
    else G.pan = { sx: w.sx, sy: w.sy, tx: G.view.tx, ty: G.view.ty };
    vc.style.cursor = "grabbing";
  });
  vc.addEventListener("pointermove", (e) => {
    const w = toWorld(e);
    if (G.drag) { G.drag.moved = true; G.drag.n.x = w.x + G.drag.ox; G.drag.n.y = w.y + G.drag.oy; kick(0.3); return; }
    if (G.pan) { G.view.tx = G.pan.tx + (w.sx - G.pan.sx); G.view.ty = G.pan.ty + (w.sy - G.pan.sy); drawGraph(); return; }
    const n = nodeAt(w);
    if (n !== G.hover) { G.hover = n; drawGraph(); }
    const tip = $("graphTip");
    if (n) {
      const r = vc.getBoundingClientRect();
      tip.innerHTML = `<strong>${esc(n.title)}</strong><div class="mono" style="color:#94a3b8">${esc(n.id)}</div>${n.rule_key ? `<div>rule: <code>${esc(n.rule_key)}</code> · ${esc(n.status)}</div>` : ""}${(n.tags || []).length ? `<div>tags: ${n.tags.map(esc).join(", ")}</div>` : ""}<div>${n.link_count} links out · ${n.backlinks} backlinks</div>${n.summary ? `<div style="color:#cbd5e1;margin-top:3px">${esc(n.summary.slice(0, 160))}</div>` : ""}`;
      tip.style.left = `${clamp(e.clientX - r.left + 14, 0, r.width - 300)}px`; tip.style.top = `${e.clientY - r.top + 14}px`;
      tip.classList.remove("hidden"); vc.style.cursor = "pointer";
    } else { tip.classList.add("hidden"); vc.style.cursor = "grab"; }
  });
  vc.addEventListener("pointerup", () => {
    if (G.drag) { const { n, moved } = G.drag; n.fixed = moved; if (!moved) openNote(n.id); G.drag = null; }
    G.pan = null; vc.style.cursor = "grab";
  });
  vc.addEventListener("pointerleave", () => { $("graphTip").classList.add("hidden"); if (G.hover) { G.hover = null; drawGraph(); } });
  vc.addEventListener("dblclick", (e) => { const n = nodeAt(toWorld(e)); if (n) { n.fixed = false; kick(0.4); } });
  $("btnGraphFit").addEventListener("click", fitGraph);
  $("graphSearch").addEventListener("input", () => { G.query = $("graphSearch").value.trim().toLowerCase(); drawGraph(); const hits = G.nodes.filter(matches); if (G.query && hits.length === 1) centerOn(hits[0].id); });
  window.addEventListener("resize", debounce(() => { if (S.tab === "vault") { sizeCanvas(); drawGraph(); } }, 200));

  async function openNote(relPath) {
    let d;
    try { d = await api(`/api/vault/note?path=${encodeURIComponent(relPath)}`); } catch (err) { return toast(err.message); }
    S.notePath = relPath;
    $("notePathTitle").textContent = relPath;
    $("noteEditor").value = d.note.raw;
    $("btnSaveNote").disabled = false;
    const back = G.edges.filter((e) => e.target === relPath).map((e) => e.source);
    $("noteLinks").innerHTML = (d.note.links || []).map((l) => `<button class="link-chip" data-link="${esc(l)}" type="button">[[${esc(l)}]]</button>`).join("") + back.map((p) => `<button class="link-chip back" data-path="${esc(p)}" type="button">← ${esc(G.byId[p]?.label || p)}</button>`).join("");
    centerOn(relPath);
    drawGraph();
    document.querySelectorAll("#vaultNotesList [data-npath]").forEach((el) => el.classList.toggle("selected", el.dataset.npath === relPath));
  }
  $("noteLinks").addEventListener("click", async (e) => {
    const p = e.target.closest("[data-path]"); if (p) return openNote(p.dataset.path);
    const l = e.target.closest("[data-link]"); if (!l) return;
    try { const r = await api(`/api/vault/resolve?stem=${encodeURIComponent(l.dataset.link)}&channel=${encodeURIComponent($("vaultChanFilter").value)}`); openNote(r.path); } catch (err) { toast(err.message); }
  });

  async function loadRules() {
    const ch = $("vaultChanFilter").value || (S.channels[0] && S.channels[0].slug);
    if (!ch) { $("rulesTable").innerHTML = `<div class="item sub">Create a channel to start learning rules.</div>`; return; }
    try {
      const d = await api(`/api/vault/rules?channel=${encodeURIComponent(ch)}`);
      $("rulesTable").innerHTML = (d.rules || []).length
        ? d.rules.map((r) => `<div class="item rule-row ${r.status !== "active" ? "retired" : ""}">
            <div><strong class="mono">${esc(r.key)} ${esc(r.arrow)}</strong><div class="sub">${esc(r.summary)}</div></div>
            <span class="tag ${r.status === "active" ? "tag-green" : r.status === "superseded" ? "tag-red" : ""}">${esc(r.status)}</span>
            <div><div class="meter" title="confidence ${r.effective_confidence}"><span style="width:${r.effective_confidence * 100}%"></span></div><div class="sub mono">conf ${r.effective_confidence}${r.reinforced ? ` · ×${r.reinforced + 1}` : ""}</div></div>
            <button class="btn btn-sm" data-openrule="${esc(r.rel_path)}" type="button">${r.superseded_by ? `→ ${esc(r.superseded_by.slice(0, 18))}` : "Open"}</button></div>`).join("")
        : `<div class="item sub">No structured rules yet for ${esc(ch)} — critiques and gold edits create them.</div>`;
    } catch (err) { console.warn(err); }
  }
  $("rulesTable").addEventListener("click", (e) => { const b = e.target.closest("[data-openrule]"); if (b) openNote(b.dataset.openrule); });

  async function loadVault() {
    const ch = $("vaultChanFilter").value;
    const q = $("vaultSearch").value.trim();
    const [g, nl] = await Promise.all([api(`/api/vault/graph?channel=${encodeURIComponent(ch)}`), api(`/api/vault/notes?channel=${encodeURIComponent(ch)}&q=${encodeURIComponent(q)}`)]);
    layoutGraph(g);
    setTimeout(fitGraph, 900);
    $("vaultNotesList").innerHTML = (nl.notes || []).map((n) => `
      <div class="item clickable ${n.rel_path === S.notePath ? "selected" : ""}" data-npath="${esc(n.rel_path)}">
        <div><strong>${esc(n.title)}</strong> ${n.status !== "active" ? `<span class="tag">${esc(n.status)}</span>` : ""}</div>
        <div class="sub mono">${esc(n.rel_path)}</div>
      </div>`).join("") || `<div class="item sub">No notes match.</div>`;
    loadRules();
  }
  $("vaultNotesList").addEventListener("click", (e) => { const it = e.target.closest("[data-npath]"); if (it) openNote(it.dataset.npath); });
  $("vaultChanFilter").addEventListener("change", loadVault);
  $("vaultSearch").addEventListener("input", debounce(loadVault, 250));
  $("btnSaveNote").addEventListener("click", async () => {
    if (!S.notePath) return;
    try { await api("/api/vault/note", { method: "PUT", body: JSON.stringify({ path: S.notePath, raw: $("noteEditor").value }) }); toast("Saved Markdown note to Taste Vault"); loadVault(); } catch (err) { toast(err.message); }
  });
  $("btnConsolidate").addEventListener("click", async () => {
    const ch = $("vaultChanFilter").value || (S.channels[0] && S.channels[0].slug);
    if (!ch) return toast("Select a channel first");
    try { await api(`/api/vault/consolidate/${encodeURIComponent(ch)}`, { method: "POST" }); toast(`Consolidated RULES_COMPILED.md for ${ch}`); loadVault(); } catch (err) { toast(err.message); }
  });

  // ---------------------------------------------------------------- datasets
  async function loadDatasets() {
    const ch = $("dsChannel").value || (S.channels[0] && S.channels[0].slug);
    if (!ch) { $("dsTrainCmd").textContent = "Create a channel first to collect DPO training pairs."; return; }
    const d = await api(`/api/datasets/${encodeURIComponent(ch)}`);
    const f = d.files || {};
    const dpo = f["editor_dpo.jsonl"]?.count || 0;
    $("dsCounts").innerHTML = `
      <div class="card"><div class="sub">Editor DPO Pairs</div><div class="kpi-val">${dpo}</div><div class="sub">${d.gold_pairs || 0} human-gold manual edits</div></div>
      <div class="card"><div class="sub">Critic SFT Labels</div><div class="kpi-val">${f["critic_sft.jsonl"]?.count || 0}</div></div>
      <div class="card"><div class="sub">OpenPipe SFT Logs</div><div class="kpi-val">${f["openpipe_sft.jsonl"]?.count || 0}</div></div>
      <div class="card"><div class="sub">Ready for LoRA?</div><div class="kpi-val">${dpo >= 15 ? "YES" : `${dpo}/15`}</div></div>`;
    $("dsTrainCmd").textContent = d.train_command;
    $("dsPairsList").innerHTML = (d.recent_dpo || []).length
      ? d.recent_dpo.map((r) => `<div class="item"><div><strong>Critique:</strong> ${esc(r.critique)} <span class="tag ${r.distilled_by === "human-gold" ? "tag-green" : "tag-purple"}">${esc(r.distilled_by)}</span></div><div class="sub mono">Chosen patch logged · ${esc(r.timestamp)}</div></div>`).join("")
      : `<div class="item sub">No DPO pairs yet — critique a clip in Clip Review to generate your first training pair!</div>`;
  }
  $("dsChannel").addEventListener("change", loadDatasets);

  // ---------------------------------------------------------------- which service an AI key is from
  const GEMINI_URL = "https://generativelanguage.googleapis.com/v1beta/openai", OPENROUTER_URL = "https://openrouter.ai/api/v1", CLAUDE_URL = "https://api.anthropic.com/v1";
  const CLOUD = {
    anthropic: { name: "Claude", a: "a Claude", url: CLAUDE_URL, model: "claude-sonnet-4-5", vmodel: "claude-sonnet-4-5", cost: "Anthropic charges your account for what CutLoop uses." },
    gemini: { name: "Gemini", a: "a Gemini", url: GEMINI_URL, model: "gemini-2.5-pro", vmodel: "gemini-2.5-flash", cost: "Google may charge your account for what CutLoop uses." },
    openrouter: { name: "OpenRouter", a: "an OpenRouter", url: OPENROUTER_URL, model: "qwen/qwen3-30b-a3b:free", vmodel: "qwen/qwen2.5-vl-72b-instruct:free", cost: "This picks free models. Other models cost money, and you can choose them in Advanced." },
  };
  /** Which service a key looks like it's from, or "". Only a hint: key formats change. */
  function keyKind(key) {
    const k = String(key || "").trim();
    return k.startsWith("sk-ant-") ? "anthropic" : k.startsWith("sk-or-") ? "openrouter" : k.startsWith("AIza") ? "gemini" : "";
  }
  /** The line under the key box. `picked` is the service in the list, `kind` what the key looks like. */
  function keyHint(key, picked) {
    const kind = keyKind(key);
    if (!String(key || "").trim()) return picked === "other" ? "If your service needs a key, paste it above." : "Paste your key and CutLoop works out which service it's from.";
    if (!picked) return "I don't recognise this key. Choose where it's from, so it isn't sent to the wrong company.";
    if (kind && picked !== kind) return `This looks like ${CLOUD[kind].a} key. Check that the service above is right.`;
    return `${kind ? `This looks like ${CLOUD[kind].a} key. If that's wrong, change it above. ` : ""}${CLOUD[picked]?.cost || ""}`;
  }
  /** One key usually covers both jobs. Without this, looking at the clips has no key and quietly fails. */
  function shareKey(u, visionHasKey) {
    const key = u.EDITOR_API_KEY, ed = u.EDITOR_PROVIDER, vis = u.VISION_PROVIDER;
    if (!key || u.VISION_API_KEY) return;
    if (CLOUD[ed] && CLOUD[vis] && ed !== vis && !visionHasKey) Object.assign(u, { VISION_PROVIDER: ed, VISION_BASE_URL: CLOUD[ed].url, VISION_MODEL: CLOUD[ed].vmodel });
    if (u.VISION_PROVIDER === ed && u.VISION_BASE_URL === u.EDITOR_BASE_URL) u.VISION_API_KEY = key;
  }
  /** Why a key didn't work, in words. */
  const keyFailed = (r, svc) => (CLOUD[svc] && [400, 401, 403].includes(r.status) ? `${CLOUD[svc].name} didn't accept this key. Check that you pasted all of it, and that it's from ${CLOUD[svc].name}.` : `Not connected: ${r.error || "no answer"}`);

  const SVC_FIELDS = ["pEdProv", "pEdUrl", "pEdModel", "pVisProv", "pVisUrl", "pVisModel"];
  let svcBefore = null, svcByHand = false, cloudCard = false, saved = {};
  function putService(id) {
    $("pCloudSvc").value = id;
    const c = CLOUD[id];
    if (c && $("pEdProv").value.trim() !== id) {
      svcBefore = svcBefore || SVC_FIELDS.map((f) => $(f).value);
      // Going back to the service that's in use brings back its own models.
      const p = id === saved.editor_provider ? saved : null;
      (p ? [id, p.editor_base_url, p.editor_model, p.vision_provider || id, p.vision_base_url, p.vision_model] : [id, c.url, c.model, id, c.url, c.vmodel]).forEach((v, i) => { $(SVC_FIELDS[i]).value = v; });
    } else if (!c && svcBefore) {
      SVC_FIELDS.forEach((f, i) => { $(f).value = svcBefore[i]; });
      svcBefore = null;
    }
  }
  function keyChanged() {
    const key = $("pEdKey").value.trim(), prov = $("pEdProv").value.trim();
    if (!key) svcByHand = false;
    if (!svcByHand) {
      // A key for someone's own server is none of our business; anything else unknown has to be asked about.
      const own = !CLOUD[prov] && !NOT_CLOUD.includes(prov);
      putService(keyKind(key) || (own ? "other" : key ? "" : cloudCard && CLOUD[saved.editor_provider] ? saved.editor_provider : ""));
    }
    $("pKeyHint").textContent = keyHint(key, $("pCloudSvc").value);
    $("pSvcRow").classList.toggle("hidden", !key && !cloudCard);
  }
  $("pEdKey").addEventListener("input", keyChanged);
  $("pCloudSvc").addEventListener("change", () => { svcByHand = true; putService($("pCloudSvc").value); $("pKeyHint").textContent = keyHint($("pEdKey").value, $("pCloudSvc").value); });
  $("cardCloud").addEventListener("click", () => { cloudCard = true; keyChanged(); $("pEdKey").focus(); });
  /** After a ready-made choice filled in the boxes: it says where the key goes. */
  function presetPicked() {
    const prov = $("pEdProv").value.trim();
    cloudCard = false; svcBefore = null; svcByHand = !!$("pEdKey").value.trim();
    $("pCloudSvc").value = CLOUD[prov] ? prov : "other";
    keyChanged();
  }
  $("pEdProv").addEventListener("change", presetPicked);
  const NOT_CLOUD = ["", "ollama", "antigravity"], ON_THIS_PC = [...NOT_CLOUD, "llamacpp", "lmstudio", "vllm"];
  const originOf = (url) => { try { return new URL(url).origin; } catch { return ""; } };
  /** With no key pasted, the saved one is used. Is it for this service, or would it go to another company? */
  function savedKeyFits(role, prov, url) {
    if (!saved[`${role}_has_key`] || ON_THIS_PC.includes(prov) || /^https?:\/\/(localhost|127\.|\[::1\])/i.test(url)) return true;
    return prov === (saved[`${role}_provider`] || saved.editor_provider) && (!!CLOUD[prov] || originOf(url) === originOf(saved[`${role}_base_url`]));
  }
  const otherKey = (box) => `Your saved key is from another service. Paste the one for this address under ${box}, or type none if it doesn't need one.`;
  /** What still has to be filled in before a key can be sent or saved, or "". */
  function keyProblem() {
    const key = $("pEdKey").value.trim(), prov = $("pEdProv").value.trim(), c = CLOUD[prov];
    if (key && !$("pCloudSvc").value) return "Choose which service your key is from first.";
    const theirs = c && $("pEdUrl").value.trim().startsWith(new URL(c.url).origin);
    const other = $("pCloudSvc").value === "other";
    if (other && (key || cloudCard) && (theirs || NOT_CLOUD.includes(prov))) return "Open Advanced and fill in your service's name, address and model first.";
    if (cloudCard && !key && !other && !(c && saved.editor_has_key)) return "Paste your key first.";
    if (theirs && !key && !(saved.editor_has_key && saved.editor_provider === prov)) return `Paste your ${c.name} key first.`;
    if (!key && !savedKeyFits("editor", prov, $("pEdUrl").value.trim())) return otherKey("API Key");
    return "";
  }

  // ---------------------------------------------------------------- providers, updater, publishing, password
  function renderUpdateStatus(u) {
    if (!u) return;
    $("updVersionTag").textContent = u.latest_version && u.update_available ? `v${u.current_version} → v${u.latest_version}` : `v${u.current_version}`;
    $("updMsg").textContent = u.message || u.status;
    $("updMeta").textContent = `Repo: ${u.repo} · Target: ${u.asset_name || "source build"}${u.last_checked_at ? ` · Checked: ${u.last_checked_at.slice(0, 19).replace("T", " ")} UTC` : ""}`;
    const prog = $("updProgress");
    if (u.status === "downloading" && u.progress_pct != null) { prog.classList.remove("hidden"); prog.querySelector("span").style.width = `${u.progress_pct}%`; } else prog.classList.add("hidden");
    const badge = $("topUpdateBadge");
    if (u.update_available && u.latest_version) { badge.textContent = `⬆ Update v${u.latest_version}`; badge.classList.remove("hidden"); } else badge.classList.add("hidden");
  }
  $("topUpdateBadge").addEventListener("click", () => switchTab("providers"));

  async function loadProviders() {
    const [p, u] = await Promise.all([api("/api/providers"), api("/api/update/status")]);
    $("pEdProv").value = p.editor_provider; $("pEdModel").value = p.editor_model; $("pEdUrl").value = p.editor_base_url;
    $("pEdKey").placeholder = p.editor_has_key ? "•••• set (leave blank to keep)" : "Anthropic / Gemini / OpenRouter key (blank for local)";
    $("pVisProv").value = p.vision_provider || p.editor_provider;
    $("pVisUrl").value = p.vision_base_url; $("pVisModel").value = p.vision_model;
    $("pVisKey").placeholder = p.vision_has_key ? "•••• set (leave blank to keep)" : "Gemini / Vision API key (blank to reuse or local)";
    $("pVisSheet").value = String(p.vision_contact_sheet); $("pVisAudio").value = String(p.vision_send_audio);
    $("pSttProv").value = p.stt_provider; $("pSttUrl").value = p.stt_base_url; $("pSttModel").value = p.stt_model; $("pWhisperModel").value = p.whisper_cpp_model;
    $("pTeachEn").value = String(p.teacher_enabled); $("pTeachModel").value = p.teacher_model; $("pTeachUrl").value = p.teacher_base_url;
    $("pTts").value = p.tts_provider; $("pElVoice").value = p.elevenlabs_voice_id; $("pOpEn").value = String(p.openpipe_enabled);
    $("uCheckEn").value = String(p.update_check_enabled); $("uAutoUpd").value = String(p.auto_update);
    $("uInterval").value = p.update_check_interval_min || 360; $("uRepo").value = p.update_repo || "solarr-hub/cutloop";
    $("sPublicUrl").value = p.public_base_url; $("sWebhook").value = p.publish_webhook_url; $("sYtPrivacy").value = p.youtube_privacy || "private";
    $("sQueue").value = p.queue_backend; $("sWorkers").value = p.max_concurrent_workers;
    $("sWebhookSecret").placeholder = p.webhook_has_secret ? "•••• set (leave blank to keep)" : "Optional";
    $("sBuffer").placeholder = p.buffer_has_token ? "•••• set (leave blank to keep)" : "Optional";
    $("sYtToken").placeholder = p.youtube_configured ? "•••• set (leave blank to keep)" : "Optional";
    renderUpdateStatus(u);
    saved = p; svcBefore = null; cloudCard = false; svcByHand = false;
    keyChanged();
  }
  async function saveEnv(updates, msg) {
    const r = await api("/api/providers", { method: "POST", body: JSON.stringify({ updates }) });
    const key = r.cleared_keys?.length ? ". The saved key was for the old address, so it was removed. Paste the key for the new one if it needs one" : "";
    toast(`${msg}${key}${r.restart_needed ? " — restart CutLoop to apply queue/worker changes" : ""}`, key ? 9000 : undefined);
    return r;
  }
  $("btnCheckUpdate").addEventListener("click", async () => {
    $("updMsg").textContent = "Checking GitHub Releases...";
    try { const u = await api("/api/update/check", { method: "POST" }); renderUpdateStatus(u); toast(u.update_available ? `CutLoop v${u.latest_version} is available!` : "CutLoop is up to date!"); } catch (err) { toast(err.message); }
  });
  $("btnApplyUpdate").addEventListener("click", async () => {
    $("btnApplyUpdate").disabled = true;
    $("updMsg").textContent = "Downloading & SHA-256 verifying latest release...";
    const doApply = async (force) => api("/api/update/apply", { method: "POST", body: JSON.stringify({ force }) });
    try {
      let r;
      try { r = await doApply(false); } catch (err) {
        if (/job\(s\) are queued or running/.test(err.message) && window.confirm(`${err.message}\n\nInterrupt them and update anyway?`)) r = await doApply(true); else throw err;
      }
      renderUpdateStatus(r.update);
      if (r.restarting) {
        toast("Update installed! Restarting CutLoop Studio...");
        const waitBoot = setInterval(async () => { try { const h = await fetch("/health").then((res) => res.json()); if (h && h.ok) { clearInterval(waitBoot); window.location.reload(); } } catch { /* restarting */ } }, 1500);
      } else { toast(r.update.message || "Already up to date!"); $("btnApplyUpdate").disabled = false; }
    } catch (err) { $("updMsg").textContent = err.message; toast(err.message); $("btnApplyUpdate").disabled = false; }
  });
  $("updaterSettingsForm").addEventListener("submit", async (e) => {
    e.preventDefault();
    try { await saveEnv({ UPDATE_CHECK_ENABLED: $("uCheckEn").value, AUTO_UPDATE: $("uAutoUpd").value, UPDATE_CHECK_INTERVAL_MIN: String(Math.max(15, Number($("uInterval").value) || 360)), UPDATE_REPO: $("uRepo").value.trim() || "solarr-hub/cutloop" }, "Saved Auto-Updater settings to .env"); loadProviders(); } catch (err) { toast(err.message); }
  });
  $("publishSettingsForm").addEventListener("submit", async (e) => {
    e.preventDefault();
    const u = { PUBLIC_BASE_URL: $("sPublicUrl").value.trim(), PUBLISH_WEBHOOK_URL: $("sWebhook").value.trim(), YOUTUBE_PRIVACY: $("sYtPrivacy").value, QUEUE_BACKEND: $("sQueue").value, MAX_CONCURRENT_WORKERS: String(clamp(Number($("sWorkers").value) || 1, 1, 256)) };
    const secrets = { sWebhookSecret: "PUBLISH_WEBHOOK_SECRET", sBuffer: "BUFFER_ACCESS_TOKEN", sYtId: "YOUTUBE_CLIENT_ID", sYtSecret: "YOUTUBE_CLIENT_SECRET", sYtToken: "YOUTUBE_REFRESH_TOKEN" };
    for (const [id, key] of Object.entries(secrets)) if ($(id).value) u[key] = $(id).value;
    try { await saveEnv(u, "Saved publishing & scaling settings"); Object.keys(secrets).forEach((id) => { $(id).value = ""; }); loadProviders(); } catch (err) { toast(err.message); }
  });
  const PRESETS = {
    ollama: { prov: "ollama", url: "http://127.0.0.1:11434/v1", model: "qwen3.5:4b", vurl: "http://127.0.0.1:11434/v1", vmodel: "qwen3.5:4b" },
    cpu128: { prov: "ollama", url: "http://127.0.0.1:11434/v1", model: "qwen3.6:35b-a3b", vurl: "http://127.0.0.1:11434/v1", vmodel: "qwen3.6:35b-a3b" },
    lmstudio: { prov: "lmstudio", url: "http://127.0.0.1:1234/v1", model: "qwen3-coder-30b-a3b", vurl: "http://127.0.0.1:1234/v1", vmodel: "qwen2.5-vl-7b" },
    vllm_glm: { prov: "vllm", url: "http://127.0.0.1:8000/v1", model: "glm-5.2", vurl: "http://127.0.0.1:8001/v1", vmodel: "Qwen/Qwen2.5-Omni-7B" },
    openpipe: { prov: "openpipe", url: "https://app.openpipe.ai/api/v1", model: "openpipe:your-model", vurl: "http://127.0.0.1:11434/v1", vmodel: "qwen2.5vl:7b" },
  };
  document.querySelectorAll("[data-preset]").forEach((b) => b.addEventListener("click", () => {
    const pr = PRESETS[b.dataset.preset];
    $("pEdProv").value = pr.prov; $("pEdUrl").value = pr.url; $("pEdModel").value = pr.model;
    $("pVisProv").value = pr.vprov || pr.prov; $("pVisUrl").value = pr.vurl; $("pVisModel").value = pr.vmodel;
    presetPicked();
    toast(`Loaded ${b.dataset.preset} preset — click Save AI Settings`);
  }));
  $("providersForm").addEventListener("submit", async (e) => {
    e.preventDefault();
    const problem = keyProblem();
    if (problem) { $("testResult").textContent = problem; return toast(problem); }
    const updates = {
      EDITOR_PROVIDER: $("pEdProv").value.trim(), EDITOR_BASE_URL: $("pEdUrl").value.trim(), EDITOR_MODEL: $("pEdModel").value.trim(),
      VISION_PROVIDER: $("pVisProv").value.trim() || $("pEdProv").value.trim(),
      VISION_BASE_URL: $("pVisUrl").value.trim(), VISION_MODEL: $("pVisModel").value.trim(), VISION_CONTACT_SHEET: $("pVisSheet").value, VISION_SEND_AUDIO: $("pVisAudio").value,
      STT_PROVIDER: $("pSttProv").value, STT_BASE_URL: $("pSttUrl").value, STT_MODEL: $("pSttModel").value, WHISPER_CPP_MODEL: $("pWhisperModel").value,
      TEACHER_ENABLED: $("pTeachEn").value, TEACHER_BASE_URL: $("pTeachUrl").value, TEACHER_MODEL: $("pTeachModel").value,
      TTS_PROVIDER: $("pTts").value, ELEVENLABS_VOICE_ID: $("pElVoice").value, OPENPIPE_ENABLED: $("pOpEn").value,
    };
    if ($("pEdKey").value.trim()) updates.EDITOR_API_KEY = $("pEdKey").value.trim();
    if ($("pVisKey").value.trim()) updates.VISION_API_KEY = $("pVisKey").value.trim();
    shareKey(updates, saved.vision_has_key && saved.vision_provider === updates.VISION_PROVIDER);
    if (!updates.VISION_API_KEY && !savedKeyFits("vision", updates.VISION_PROVIDER, updates.VISION_BASE_URL)) { $("testResult").textContent = otherKey("Vision API Key"); return toast(otherKey("Vision API Key")); }
    if ($("pTeachKey").value) updates.TEACHER_API_KEY = $("pTeachKey").value;
    if ($("pElKey").value) updates.ELEVENLABS_API_KEY = $("pElKey").value;
    try { await saveEnv(updates, "Saved provider config to .env"); ["pEdKey", "pVisKey", "pTeachKey", "pElKey"].forEach((id) => { $(id).value = ""; }); loadProviders(); loadSystem(); } catch (err) { toast(err.message); }
  });
  $("btnTestEd").addEventListener("click", async () => {
    const problem = keyProblem();
    if (problem) { $("testResult").textContent = problem; return; }
    $("testResult").textContent = "Testing Editor connection...";
    try { const r = await api("/api/providers/test", { method: "POST", body: JSON.stringify({ base_url: $("pEdUrl").value, api_key: $("pEdKey").value.trim(), role: "editor" }) }); $("testResult").textContent = r.ok ? `✓ Editor connected in ${r.latency_ms} ms! Models: ${(r.models || []).slice(0, 6).join(", ") || "ready"}` : keyFailed(r, $("pEdProv").value.trim()); } catch (err) { $("testResult").textContent = err.message; }
  });
  $("btnTestVis")?.addEventListener("click", async () => {
    const url = $("pVisUrl").value.trim(), prov = $("pVisProv").value.trim();
    const key = $("pVisKey").value.trim() || (url === $("pEdUrl").value.trim() ? $("pEdKey").value.trim() : "");
    if (CLOUD[prov] && !key && !(saved.vision_has_key && saved.vision_provider === prov)) { $("testResult").textContent = `Paste your ${CLOUD[prov].name} key first.`; return; }
    if (!key && !savedKeyFits("vision", prov, url)) { $("testResult").textContent = otherKey("Vision API Key"); return; }
    $("testResult").textContent = "Testing VL Eyes connection...";
    try { const r = await api("/api/providers/test", { method: "POST", body: JSON.stringify({ base_url: url, api_key: key, role: "vision" }) }); $("testResult").textContent = r.ok ? `✓ VL Eyes connected in ${r.latency_ms} ms! Models: ${(r.models || []).slice(0, 6).join(", ") || "ready"}` : keyFailed(r, prov); } catch (err) { $("testResult").textContent = err.message; }
  });
  $("setPassForm").addEventListener("submit", async (e) => {
    e.preventDefault();
    try { await api("/api/auth/set-password", { method: "POST", body: JSON.stringify({ password: $("newStudioPass").value }) }); $("newStudioPass").value = ""; toast("✓ Studio Password saved — you remain signed in."); showLockButtons(true); } catch (err) { toast(err.message); }
  });

  window.cutloopStudio = { selectedClipId: () => S.selectedClipId, showLock, CLOUD, keyKind, keyHint, keyFailed, shareKey, presetPicked };

  // ---------------------------------------------------------------- boot
  async function refreshAll() {
    try {
      await Promise.all([loadSystem(), loadChannels(), loadClips()]);
      if (S.tab === "overview") loadTelemetry();
      if (S.tab === "vault") loadVault();
      if (S.tab === "training") loadDatasets();
      if (S.tab === "harvester") loadVods();
      if (S.tab === "channels") loadAssets();
    } catch (err) { if (err.message !== "Unauthorized") toast(err.message); }
  }
  (async () => {
    try {
      const st = await fetch("/api/auth/status").then((r) => r.json());
      if (st.authenticated) showApp(st.password_enabled); else showLock();
    } catch { showLock(); }
  })();
})();
