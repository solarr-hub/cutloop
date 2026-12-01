(() => {
  const $ = (id) => document.getElementById(id);
  let activeTab = "overview";
  let channels = [];
  let clips = [];
  let selectedClipId = null;
  let currentNotePath = null;
  let graphState = { nodes: [], edges: [] };

  const esc = (s) => String(s ?? "").replace(/&/g,"&amp;").replace(/</g,"&lt;").replace(/>/g,"&gt;").replace(/"/g,"&quot;");
  let toastT = null;
  function toast(msg) {
    $("toast").textContent = msg;
    $("toast").classList.remove("hidden");
    clearTimeout(toastT);
    toastT = setTimeout(() => $("toast").classList.add("hidden"), 3500);
  }

  async function api(path, opts = {}) {
    const headers = opts.body instanceof FormData ? {} : { "Content-Type": "application/json", ...(opts.headers || {}) };
    const res = await fetch(path, { credentials: "same-origin", ...opts, headers });
    if (res.status === 401) { showLock(); throw new Error("Unauthorized"); }
    const data = await res.json();
    if (!res.ok) throw new Error(data.detail || data.error || "Request failed");
    return data;
  }

  function showLock() { $("appShell").classList.add("hidden"); $("lockScreen").classList.remove("hidden"); }
  function showApp(pwEnabled) {
    $("lockScreen").classList.add("hidden");
    $("appShell").classList.remove("hidden");
    $("logoutBtn").classList.toggle("hidden", !pwEnabled);
    refreshAll();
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
  $("logoutBtn").addEventListener("click", async () => { await fetch("/api/auth/logout", { method: "POST" }); showLock(); });

  const TITLES = { overview: "Studio Overview", channels: "Channels & Reference Style Cloner", review: "Clip Review & Self-Learning Loop", vault: "Obsidian-Compatible Taste Vault", training: "DPO Datasets & Local LoRA Training", providers: "Model Providers & Security" };
  function switchTab(tab) {
    activeTab = tab;
    $("pageTitle").textContent = TITLES[tab] || "CutLoop";
    document.querySelectorAll(".view").forEach((v) => v.classList.add("hidden"));
    $(`tab-${tab}`).classList.remove("hidden");
    document.querySelectorAll("[data-tab]").forEach((b) => b.classList.toggle("active", b.dataset.tab === tab));
    if (tab === "vault") loadVault();
    if (tab === "training") loadDatasets();
    if (tab === "providers") loadProviders();
  }
  document.querySelectorAll("[data-tab]").forEach((b) => b.addEventListener("click", () => switchTab(b.dataset.tab)));
  $("refreshBtn").addEventListener("click", () => { refreshAll(); toast("Refreshed"); });

  async function loadSystem() {
    const s = await api("/api/system");
    $("kChannels").textContent = s.counts.channels;
    $("kClips").textContent = s.counts.clips;
    $("kDpo").textContent = s.counts.dpo_pairs;
    $("kRefs").textContent = s.counts.reference_shorts;
    $("bChannels").textContent = s.counts.channels;
    $("bClips").textContent = s.counts.clips;
    $("bDpo").textContent = s.counts.dpo_pairs;
    $("topVerTag").textContent = `v${s.version || "0.2.0"}`;
    $("topModelTag").textContent = `Editor: ${s.models.editor}`;
    $("topEncTag").textContent = `Encoder: ${s.encoder}`;
    if (s.update) renderUpdateStatus(s.update);
    $("gpuPill").textContent = s.gpu ? `${s.gpu.name} · ${s.gpu.util_pct}% · ${s.gpu.temp_c}°C` : `${s.platform} · ${s.encoder}`;
    $("stackSummary").innerHTML = `
      <div><strong>Editor:</strong> ${esc(s.models.editor)}</div>
      <div><strong>VL Eyes:</strong> ${esc(s.models.vision)}</div>
      <div><strong>Teacher:</strong> ${esc(s.models.teacher)} · <strong>TTS:</strong> ${esc(s.models.tts)} · <strong>Queue:</strong> ${esc(s.queue_backend)}</div>
    `;
    $("jobsList").innerHTML = (s.jobs || []).length
      ? s.jobs.map((j) => `<div class="item"><div style="display:flex;justify-content:space-between;"><strong>${esc(j.kind)} · ${esc(j.channel_slug)}</strong><span class="tag ${j.status === "done" ? "tag-green" : j.status === "failed" ? "tag-red" : "tag-sky"}">${esc(j.status)}</span></div><div class="sub">${esc(j.progress_text)}</div></div>`).join("")
      : `<div class="item sub">No jobs yet — import a clip or clone a Reference Short!</div>`;
  }

  function populateChannelSelects() {
    const opts = channels.length
      ? channels.map((c) => `<option value="${esc(c.slug)}">${esc(c.display_name)} (${esc(c.pipeline)})</option>`).join("")
      : `<option value="">Create a channel first</option>`;
    $("impChannel").innerHTML = opts;
    $("refChannel").innerHTML = opts;
    $("dsChannel").innerHTML = opts;
    $("vaultChanFilter").innerHTML = `<option value="">All Channels</option>` + opts;
  }

  async function loadChannels() {
    const d = await api("/api/channels");
    channels = d.channels || [];
    populateChannelSelects();
    $("channelsGrid").innerHTML = channels.length
      ? channels.map((c) => `
          <div class="card">
            <div class="card-head">
              <div><h3 class="card-title">${esc(c.display_name)}</h3><div class="sub">${esc(c.niche)} · <code>${esc(c.pipeline)}</code></div></div>
              <span class="tag tag-sky">${c.stats.dpo_pairs} DPO</span>
            </div>
            <div class="sub" style="margin-bottom:8px;">Refs cloned: <strong>${c.stats.reference_shorts}</strong> · Mistakes learned: <strong>${c.stats.learned_mistakes}</strong></div>
            <div style="display:flex;gap:6px;flex-wrap:wrap;">${(c.platforms || []).map((p) => `<span class="tag">${esc(p)}</span>`).join("")}</div>
          </div>`).join("")
      : `<div class="card sub">No channels yet. Create your first channel above (e.g. "How Cars Work" or "Gaming Clips")!</div>`;
  }

  $("createChannelForm").addEventListener("submit", async (e) => {
    e.preventDefault();
    try {
      await api("/api/channels", {
        method: "POST",
        body: JSON.stringify({ display_name: $("chName").value, niche: $("chNiche").value, pipeline: $("chPipeline").value, layout_mode: $("chLayout").value }),
      });
      $("chName").value = ""; $("chNiche").value = "";
      toast("Channel & Obsidian-compatible Taste Vault created!");
      await refreshAll();
    } catch (err) { toast(err.message); }
  });

  $("refUrlForm").addEventListener("submit", async (e) => {
    e.preventDefault();
    if (!$("refChannel").value || !$("refUrl").value.trim()) return toast("Select a channel and paste a Shorts URL");
    toast("Downloading & dissecting Reference Short...");
    try {
      await api("/api/references/url", { method: "POST", body: JSON.stringify({ channel_slug: $("refChannel").value, url: $("refUrl").value, label: $("refLabel").value }) });
      $("refUrl").value = ""; $("refLabel").value = "";
      toast("Cloned Reference Short DNA into Taste Vault!");
      await refreshAll();
    } catch (err) { toast(err.message); }
  });

  $("refUploadForm").addEventListener("submit", async (e) => {
    e.preventDefault();
    if (!$("refChannel").value) return toast("Create/select a channel first");
    const fd = new FormData();
    fd.append("channel_slug", $("refChannel").value);
    fd.append("label", $("refLabel").value);
    fd.append("file", $("refFile").files[0]);
    toast("Analyzing Reference Short MP4...");
    try {
      await api("/api/references/upload", { method: "POST", body: fd });
      $("refFile").value = "";
      toast("Reference Short learned & applied to channel profile!");
      await refreshAll();
    } catch (err) { toast(err.message); }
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
    toast("Rendering & probing clip on GPU...");
    try {
      const res = await api("/api/clips/import", { method: "POST", body: fd });
      $("impTitle").value = ""; $("impFile").value = "";
      selectedClipId = res.clip.id;
      await refreshAll();
      switchTab("review");
      toast("Clip rendered & ready for Review!");
    } catch (err) { toast(err.message); }
  });

  // --- Clip Review ---
  function renderClipsList() {
    $("reviewCount").textContent = `${clips.length} clips`;
    $("clipsList").innerHTML = clips.length
      ? clips.map((c) => `
          <div class="item clickable ${c.id === selectedClipId ? "selected" : ""}" data-cid="${esc(c.id)}">
            <div style="display:flex;justify-content:space-between;gap:6px;">
              <strong class="mono">${esc(c.id)} <span class="sub">v${c.version}</span></strong>
              <span class="tag ${c.status === "approved" ? "tag-green" : c.status === "trashed" ? "tag-red" : "tag-amber"}">${esc(c.status)}</span>
            </div>
            <div>${esc(c.title)}</div>
            <div class="sub">${esc(c.channel_slug)} · ${esc(c.pipeline)}</div>
          </div>`).join("")
      : `<div class="item sub">No clips yet. Import a clip in Overview!</div>`;
  }

  function selectClip(id) {
    selectedClipId = id;
    renderClipsList();
    const c = clips.find((x) => x.id === id);
    if (!c) return;
    $("reviewEmpty").classList.add("hidden");
    $("reviewStage").classList.remove("hidden");
    $("revChan").textContent = c.channel_slug;
    $("revVer").textContent = `v${c.version} · rejects: ${c.reject_count}`;
    $("revStatus").textContent = c.status;
    $("revTitle").textContent = c.title;
    if (c.media_url) $("revVideo").src = c.media_url;
    $("revProbes").textContent = JSON.stringify({ probes: c.probes, vl_eyes: c.vl_report }, null, 2);
    $("revHistory").innerHTML = (c.feedback || []).length
      ? c.feedback.map((f) => `<div class="item"><div><strong>${esc(f.verdict)}</strong> <span class="sub">${esc(f.distilled_by || f.actor)}</span></div><div>${esc(f.critique)}</div></div>`).join("")
      : `<div class="item sub">No feedback yet. Tell the local Student what to improve!</div>`;
  }

  async function loadClips() {
    const d = await api("/api/clips");
    clips = d.clips || [];
    renderClipsList();
    if (selectedClipId && clips.some((c) => c.id === selectedClipId)) selectClip(selectedClipId);
    else if (clips.length) selectClip(clips[0].id);
  }
  $("clipsList").addEventListener("click", (e) => { const it = e.target.closest("[data-cid]"); if (it) selectClip(it.dataset.cid); });

  async function runCritique(verdict, forceTeacher = false) {
    if (!selectedClipId) return;
    const critique = $("revCritique").value.trim();
    if (verdict === "RE_EDIT" && !critique) return toast("Write what needs fixing (e.g. 'music too loud')");
    toast(verdict === "RE_EDIT" ? "Local Student applying fix, re-rendering & logging DPO pair..." : `Saving ${verdict}...`);
    try {
      const res = await api(`/api/clips/${selectedClipId}/critique`, {
        method: "POST",
        body: JSON.stringify({ verdict, critique, force_teacher: forceTeacher }),
      });
      $("revCritique").value = "";
      await refreshAll();
      toast(res.reasoning ? `Done: ${res.reasoning.slice(0, 90)}` : `Clip marked ${verdict}`);
    } catch (err) { toast(err.message); }
  }
  $("btnRevApprove").addEventListener("click", () => runCritique("APPROVE"));
  $("btnRevFix").addEventListener("click", () => runCritique("RE_EDIT", false));
  $("btnRevTeacher").addEventListener("click", () => runCritique("RE_EDIT", true));
  $("btnRevTrash").addEventListener("click", () => runCritique("TRASH"));

  // --- Obsidian-Compatible Taste Vault & Interactive Force-Directed Graph ---
  const GROUP_COLORS = { global: "#38bdf8", channel_root: "#f59e0b", mistakes: "#ef4444", references: "#a855f7", patterns: "#22c55e", episodes: "#94a3b8" };
  function drawGraph() {
    const canvas = $("vaultCanvas");
    const ctx = canvas.getContext("2d");
    const W = canvas.width, H = canvas.height;
    ctx.clearRect(0, 0, W, H);
    const nodes = graphState.nodes;
    const byId = Object.fromEntries(nodes.map((n) => [n.id, n]));
    // Edges
    ctx.strokeStyle = "rgba(148,163,184,0.28)";
    ctx.lineWidth = 1.5;
    for (const e of graphState.edges) {
      const a = byId[e.source], b = byId[e.target];
      if (!a || !b) continue;
      ctx.beginPath(); ctx.moveTo(a.x, a.y); ctx.lineTo(b.x, b.y); ctx.stroke();
    }
    // Nodes
    for (const n of nodes) {
      const r = n.id === currentNotePath ? 10 : 7;
      ctx.beginPath(); ctx.arc(n.x, n.y, r, 0, Math.PI * 2);
      ctx.fillStyle = GROUP_COLORS[n.group] || "#38bdf8";
      ctx.fill();
      if (n.id === currentNotePath) { ctx.strokeStyle = "#fff"; ctx.lineWidth = 2; ctx.stroke(); }
      ctx.fillStyle = "#cbd5e1"; ctx.font = "11px Inter, sans-serif";
      ctx.fillText(n.label, n.x + 11, n.y + 4);
    }
  }

  function layoutGraph(raw) {
    const W = $("vaultCanvas").width, H = $("vaultCanvas").height;
    const nodes = (raw.nodes || []).map((n, i) => {
      const ang = (i / Math.max(1, raw.nodes.length)) * Math.PI * 2;
      const rad = Math.min(W, H) * 0.34;
      return { ...n, x: W / 2 + Math.cos(ang) * rad, y: H / 2 + Math.sin(ang) * rad };
    });
    const byId = Object.fromEntries(nodes.map((n) => [n.id, n]));
    // Quick 45-step spring layout
    for (let it = 0; it < 45; it++) {
      for (let i = 0; i < nodes.length; i++) {
        for (let j = i + 1; j < nodes.length; j++) {
          const dx = nodes[j].x - nodes[i].x, dy = nodes[j].y - nodes[i].y;
          const dist = Math.max(20, Math.hypot(dx, dy));
          const f = 1400 / (dist * dist);
          nodes[i].x -= (dx / dist) * f; nodes[i].y -= (dy / dist) * f;
          nodes[j].x += (dx / dist) * f; nodes[j].y += (dy / dist) * f;
        }
      }
      for (const e of raw.edges || []) {
        const a = byId[e.source], b = byId[e.target];
        if (!a || !b) continue;
        const dx = b.x - a.x, dy = b.y - a.y;
        a.x += dx * 0.04; a.y += dy * 0.04; b.x -= dx * 0.04; b.y -= dy * 0.04;
      }
      for (const n of nodes) {
        n.x = Math.max(40, Math.min(W - 140, n.x + (W / 2 - n.x) * 0.02));
        n.y = Math.max(30, Math.min(H - 30, n.y + (H / 2 - n.y) * 0.02));
      }
    }
    graphState = { nodes, edges: raw.edges || [] };
    drawGraph();
  }

  $("vaultCanvas").addEventListener("click", (e) => {
    const rect = $("vaultCanvas").getBoundingClientRect();
    const x = (e.clientX - rect.left) * ($("vaultCanvas").width / rect.width);
    const y = (e.clientY - rect.top) * ($("vaultCanvas").height / rect.height);
    const hit = graphState.nodes.find((n) => Math.hypot(n.x - x, n.y - y) < 16);
    if (hit) openNote(hit.id);
  });

  async function openNote(relPath) {
    const d = await api(`/api/vault/note?path=${encodeURIComponent(relPath)}`);
    currentNotePath = relPath;
    $("notePathTitle").textContent = relPath;
    $("noteEditor").value = d.note.raw;
    $("btnSaveNote").disabled = false;
    drawGraph();
  }

  async function loadVault() {
    const ch = $("vaultChanFilter").value;
    const q = $("vaultSearch").value.trim();
    const [g, nl] = await Promise.all([
      api(`/api/vault/graph?channel=${encodeURIComponent(ch)}`),
      api(`/api/vault/notes?channel=${encodeURIComponent(ch)}&q=${encodeURIComponent(q)}`),
    ]);
    layoutGraph(g);
    $("vaultNotesList").innerHTML = (nl.notes || []).map((n) => `
      <div class="item clickable ${n.rel_path === currentNotePath ? "selected" : ""}" data-npath="${esc(n.rel_path)}">
        <div><strong>${esc(n.title)}</strong></div>
        <div class="sub mono">${esc(n.rel_path)}</div>
      </div>`).join("");
  }
  $("vaultNotesList").addEventListener("click", (e) => { const it = e.target.closest("[data-npath]"); if (it) openNote(it.dataset.npath); });
  $("vaultChanFilter").addEventListener("change", loadVault);
  $("vaultSearch").addEventListener("input", loadVault);
  $("btnSaveNote").addEventListener("click", async () => {
    if (!currentNotePath) return;
    await api("/api/vault/note", { method: "PUT", body: JSON.stringify({ path: currentNotePath, raw: $("noteEditor").value }) });
    toast("Saved Markdown note to Taste Vault");
    loadVault();
  });
  $("btnConsolidate").addEventListener("click", async () => {
    const ch = $("vaultChanFilter").value || (channels[0] && channels[0].slug);
    if (!ch) return toast("Select a channel first");
    await api(`/api/vault/consolidate/${encodeURIComponent(ch)}`, { method: "POST" });
    toast(`Consolidated RULES_COMPILED.md for ${ch}`);
    loadVault();
  });

  // --- Datasets & Training ---
  async function loadDatasets() {
    const ch = $("dsChannel").value || (channels[0] && channels[0].slug);
    if (!ch) { $("dsTrainCmd").textContent = "Create a channel first to collect DPO training pairs."; return; }
    const d = await api(`/api/datasets/${encodeURIComponent(ch)}`);
    const f = d.files || {};
    $("dsCounts").innerHTML = `
      <div class="card"><div class="sub">Editor DPO Pairs</div><div class="kpi-val">${f["editor_dpo.jsonl"]?.count || 0}</div></div>
      <div class="card"><div class="sub">Critic SFT Labels</div><div class="kpi-val">${f["critic_sft.jsonl"]?.count || 0}</div></div>
      <div class="card"><div class="sub">OpenPipe SFT Logs</div><div class="kpi-val">${f["openpipe_sft.jsonl"]?.count || 0}</div></div>
      <div class="card"><div class="sub">Ready for LoRA?</div><div class="kpi-val">${(f["editor_dpo.jsonl"]?.count || 0) >= 15 ? "YES" : "Collect 15+"}</div></div>
    `;
    $("dsTrainCmd").textContent = d.train_command;
    $("dsPairsList").innerHTML = (d.recent_dpo || []).length
      ? d.recent_dpo.map((r) => `<div class="item"><div><strong>Critique:</strong> ${esc(r.critique)} <span class="tag tag-purple">${esc(r.distilled_by)}</span></div><div class="sub mono">Chosen patch logged · ${esc(r.timestamp)}</div></div>`).join("")
      : `<div class="item sub">No DPO pairs yet — critique a clip in Clip Review to generate your first training pair!</div>`;
  }
  $("dsChannel").addEventListener("change", loadDatasets);

  // --- Providers, Auto-Updater & Security ---
  function renderUpdateStatus(u) {
    if (!u) return;
    $("updVersionTag").textContent = u.latest_version && u.update_available
      ? `v${u.current_version} → v${u.latest_version}`
      : `v${u.current_version}`;
    $("updMsg").textContent = u.message || u.status;
    $("updMeta").textContent = `Repo: ${u.repo} · Target: ${u.asset_name || "source build"}${u.last_checked_at ? ` · Checked: ${u.last_checked_at.slice(0, 19).replace("T", " ")} UTC` : ""}`;
    const badge = $("topUpdateBadge");
    if (u.update_available && u.latest_version) {
      badge.textContent = `⬆ Update v${u.latest_version}`;
      badge.classList.remove("hidden");
    } else {
      badge.classList.add("hidden");
    }
  }
  $("topUpdateBadge").addEventListener("click", () => switchTab("providers"));

  async function loadProviders() {
    const [p, u] = await Promise.all([api("/api/providers"), api("/api/update/status")]);
    $("pEdProv").value = p.editor_provider; $("pEdModel").value = p.editor_model; $("pEdUrl").value = p.editor_base_url;
    $("pVisUrl").value = p.vision_base_url; $("pVisModel").value = p.vision_model;
    $("pTeachEn").value = String(p.teacher_enabled); $("pTeachModel").value = p.teacher_model; $("pTeachUrl").value = p.teacher_base_url;
    $("pTts").value = p.tts_provider; $("pElVoice").value = p.elevenlabs_voice_id; $("pOpEn").value = String(p.openpipe_enabled);
    $("uCheckEn").value = String(p.update_check_enabled);
    $("uAutoUpd").value = String(p.auto_update);
    $("uInterval").value = p.update_check_interval_min || 360;
    $("uRepo").value = p.update_repo || "solarr-hub/cutloop";
    renderUpdateStatus(u);
  }
  $("btnCheckUpdate").addEventListener("click", async () => {
    $("updMsg").textContent = "Checking GitHub Releases...";
    try {
      const u = await api("/api/update/check", { method: "POST" });
      renderUpdateStatus(u);
      toast(u.update_available ? `CutLoop v${u.latest_version} is available!` : "CutLoop is up to date!");
    } catch (err) { toast(err.message); }
  });
  $("btnApplyUpdate").addEventListener("click", async () => {
    $("btnApplyUpdate").disabled = true;
    $("updMsg").textContent = "Downloading & SHA-256 verifying latest release...";
    try {
      const r = await api("/api/update/apply", { method: "POST", body: JSON.stringify({ force: false }) });
      renderUpdateStatus(r.update);
      if (r.restarting) {
        toast("Update installed! Restarting CutLoop Studio...");
        const waitBoot = setInterval(async () => {
          try {
            const h = await fetch("/health").then((res) => res.json());
            if (h && h.ok) {
              clearInterval(waitBoot);
              window.location.reload();
            }
          } catch {}
        }, 1500);
      } else {
        toast(r.update.message || "Already up to date!");
        $("btnApplyUpdate").disabled = false;
      }
    } catch (err) {
      $("updMsg").textContent = err.message;
      toast(err.message);
      $("btnApplyUpdate").disabled = false;
    }
  });
  $("updaterSettingsForm").addEventListener("submit", async (e) => {
    e.preventDefault();
    await api("/api/providers", {
      method: "POST",
      body: JSON.stringify({
        updates: {
          UPDATE_CHECK_ENABLED: $("uCheckEn").value,
          AUTO_UPDATE: $("uAutoUpd").value,
          UPDATE_CHECK_INTERVAL_MIN: String(Math.max(15, Number($("uInterval").value) || 360)),
          UPDATE_REPO: $("uRepo").value.trim() || "solarr-hub/cutloop",
        },
      }),
    });
    toast("Saved Auto-Updater settings to .env");
    loadProviders();
  });
  const PRESETS = {
    ollama: { prov: "ollama", url: "http://127.0.0.1:11434/v1", model: "qwen3:14b", vurl: "http://127.0.0.1:11434/v1", vmodel: "qwen2.5vl:7b" },
    cpu128: { prov: "ollama", url: "http://127.0.0.1:11434/v1", model: "qwen3:30b-a3b", vurl: "http://127.0.0.1:11434/v1", vmodel: "qwen2.5vl:7b" },
    lmstudio: { prov: "lmstudio", url: "http://127.0.0.1:1234/v1", model: "qwen3-coder-30b-a3b", vurl: "http://127.0.0.1:1234/v1", vmodel: "qwen2.5-vl-7b" },
    vllm_glm: { prov: "vllm", url: "http://127.0.0.1:8000/v1", model: "glm-5.2", vurl: "http://127.0.0.1:8001/v1", vmodel: "Qwen/Qwen2.5-Omni-7B" },
    openpipe: { prov: "openpipe", url: "https://app.openpipe.ai/api/v1", model: "openpipe:your-model", vurl: "http://127.0.0.1:11434/v1", vmodel: "qwen2.5vl:7b" },
  };
  document.querySelectorAll("[data-preset]").forEach((b) => b.addEventListener("click", () => {
    const pr = PRESETS[b.dataset.preset];
    $("pEdProv").value = pr.prov; $("pEdUrl").value = pr.url; $("pEdModel").value = pr.model;
    $("pVisUrl").value = pr.vurl; $("pVisModel").value = pr.vmodel;
    toast(`Loaded ${b.dataset.preset} preset — click Save Providers`);
  }));
  $("providersForm").addEventListener("submit", async (e) => {
    e.preventDefault();
    const updates = {
      EDITOR_PROVIDER: $("pEdProv").value, EDITOR_BASE_URL: $("pEdUrl").value, EDITOR_MODEL: $("pEdModel").value,
      VISION_BASE_URL: $("pVisUrl").value, VISION_MODEL: $("pVisModel").value,
      TEACHER_ENABLED: $("pTeachEn").value, TEACHER_BASE_URL: $("pTeachUrl").value, TEACHER_MODEL: $("pTeachModel").value,
      TTS_PROVIDER: $("pTts").value, ELEVENLABS_VOICE_ID: $("pElVoice").value, OPENPIPE_ENABLED: $("pOpEn").value,
    };
    if ($("pEdKey").value) updates.EDITOR_API_KEY = $("pEdKey").value;
    if ($("pTeachKey").value) updates.TEACHER_API_KEY = $("pTeachKey").value;
    if ($("pElKey").value) updates.ELEVENLABS_API_KEY = $("pElKey").value;
    await api("/api/providers", { method: "POST", body: JSON.stringify({ updates }) });
    toast("Saved provider config to .env");
    loadSystem();
  });
  $("btnTestEd").addEventListener("click", async () => {
    $("testResult").textContent = "Testing...";
    const r = await api("/api/providers/test", { method: "POST", body: JSON.stringify({ base_url: $("pEdUrl").value, api_key: $("pEdKey").value || "local" }) });
    $("testResult").textContent = r.ok ? `Connected! Models: ${(r.models || []).slice(0, 6).join(", ") || "ready"}` : `Failed: ${r.error}`;
  });
  $("setPassForm").addEventListener("submit", async (e) => {
    e.preventDefault();
    await api("/api/auth/set-password", { method: "POST", body: JSON.stringify({ password: $("newStudioPass").value }) });
    $("newStudioPass").value = "";
    $("logoutBtn").classList.remove("hidden");
    toast("Password set! CutLoop Studio is now protected.");
  });

  async function refreshAll() {
    await Promise.all([loadSystem(), loadChannels(), loadClips()]);
    if (activeTab === "vault") loadVault();
    if (activeTab === "training") loadDatasets();
  }

  (async () => {
    const st = await fetch("/api/auth/status").then((r) => r.json());
    if (st.authenticated) showApp(st.password_enabled);
    else showLock();
  })();
})();
