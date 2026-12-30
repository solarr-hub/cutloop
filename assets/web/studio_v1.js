/* CutLoop v1.0 Studio Extensions: Onboarding, Agent Teams, Auto-Post/Stats, 6D AI Rater, Cloud & Remote Phone QR */
(() => {
  const $ = (id) => document.getElementById(id);
  const { showLock, CLOUD, keyKind, keyHint, keyFailed, shareKey, presetPicked } = window.cutloopStudio;
  const esc = (s) => String(s ?? "").replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");

  function showToast(msg) {
    const t = $("toast");
    if (!t || msg === "Unauthorized") return; // the lock screen says it
    t.textContent = msg;
    t.classList.remove("hidden");
    clearTimeout(window.__clToast);
    window.__clToast = setTimeout(() => t.classList.add("hidden"), 3800);
  }

  async function api(path, opts = {}) {
    const isForm = opts.body instanceof FormData;
    const method = (opts.method || "GET").toUpperCase();
    const body = !isForm && (method === "POST" || method === "PUT") && opts.body === undefined ? "{}" : opts.body;
    const headers = isForm ? {} : { "Content-Type": "application/json", ...(opts.headers || {}) };
    const res = await fetch(path, { credentials: "same-origin", ...opts, body, headers }).catch(() => { throw new Error("CutLoop isn't answering. Check that it's still running."); });
    if (res.status === 401) { showLock(); throw new Error("Unauthorized"); }
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.error || data.detail || `HTTP ${res.status}`);
    return data;
  }

  // A button that fails says why, even when its own code doesn't catch the error. Only plain errors are
  // written for people: a TypeError is a mistake in this page, and its words help nobody.
  window.addEventListener("unhandledrejection", (e) => {
    if (e.reason?.name === "Error" && e.reason.message) showToast(e.reason.message);
  });

  // Register root-scoped PWA Service Worker for Mobile & Desktop installability
  if ("serviceWorker" in navigator) {
    navigator.serviceWorker.register("/sw.js").catch(() => {});
  }

  // Wire new v1.0 tabs cleanly alongside existing tabs
  const EXTRA_TITLES = {
    agents: "Swarm & Agents",
    board: "Red-Pin Board & Advisor",
    comfy: "AI Gen & 18 Niches",
    automations: "Workflows & Power Tools",
    social: "Auto-Post, Buffer & Stats",
    remote: "Phone Remote & Cloud",
  };
  // Mobile "More" sheet: the sidebar is hidden on phones, so the remaining sections live here.
  const moreSheet = $("mobileMoreSheet");
  const moreBtn = $("mobileMoreBtn");
  const setMore = (open) => {
    if (!moreSheet || !moreBtn) return;
    moreSheet.classList.toggle("hidden", !open);
    moreBtn.setAttribute("aria-expanded", String(open));
  };
  moreBtn?.addEventListener("click", (e) => {
    e.stopPropagation();
    setMore(moreSheet.classList.contains("hidden"));
  });
  document.addEventListener("click", (e) => {
    if (moreSheet && !moreSheet.classList.contains("hidden") && !moreSheet.contains(e.target)) setMore(false);
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape") setMore(false);
  });

  document.querySelectorAll("[data-tab]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const tab = btn.dataset.tab;
      setMore(false);
      moreBtn?.classList.toggle("active", !!moreSheet?.querySelector(`[data-tab="${tab}"]`));
      if (EXTRA_TITLES[tab]) {
        const pt = $("pageTitle");
        if (pt) pt.textContent = EXTRA_TITLES[tab];
        if (tab === "agents") {
          loadAgentsTab();
          loadSwarmPanel();
        }
        if (tab === "board") loadBoardTab();
        if (tab === "comfy") loadComfyTab();
        if (tab === "automations") loadAutomationsTab();
        if (tab === "social") loadSocialTab();
        if (tab === "remote") loadRemoteTab();
      }
    });
  });

  // -------------------------------------------------------------------------
  // 1. Guided 3-Step First-Run Setup Wizard + Live Connection Test
  // -------------------------------------------------------------------------
  let hwCache = null;
  let selectedTierId = null;
  let wizStep = 1;

  function setWizStep(step) {
    wizStep = Math.max(1, Math.min(3, step));
    [1, 2, 3].forEach((n) => {
      $(`wizPane${n}`)?.classList.toggle("hidden", n !== wizStep);
    });
    document.querySelectorAll("[data-wiz-jump]").forEach((b) => {
      b.classList.toggle("active", Number(b.dataset.wizJump) === wizStep);
    });
    if (wizStep === 3) renderWizFinalSummary();
  }

  document.querySelectorAll("[data-wiz-jump]").forEach((b) =>
    b.addEventListener("click", () => setWizStep(Number(b.dataset.wizJump)))
  );
  $("wizNext1")?.addEventListener("click", () => {
    const local = $("wizModeLocal")?.classList.contains("selected");
    if (local && installJobId) {
      showToast("Installing — the wizard continues automatically when it finishes (or use the step tabs to skip).");
      return;
    }
    if (local && setupReport && missingRequired().length) {
      startInstall(true);
      return;
    }
    setWizStep(2);
  });
  $("wizBack2")?.addEventListener("click", () => setWizStep(1));
  $("wizNext2")?.addEventListener("click", () => {
    const pw = ($("wizPass")?.value || "").trim();
    if (pw.length > 0 && pw.length < 8) {
      if ($("wizPassHint")) {
        $("wizPassHint").textContent = "Password must be at least 8 characters (or leave completely blank).";
        $("wizPassHint").style.color = "#fca5a5";
      }
      return;
    }
    if (wizKeyProblem() && wizKey()) return showToast(wizKeyProblem());
    setWizStep(3);
  });
  $("wizBack3")?.addEventListener("click", () => setWizStep(2));

  $("wizPass")?.addEventListener("input", () => {
    const pw = ($("wizPass")?.value || "").trim();
    const h = $("wizPassHint");
    if (!h) return;
    if (!pw) {
      h.textContent = "Optional — leave blank for instant local desktop launch.";
      h.style.color = "#94a3b8";
    } else if (pw.length < 8) {
      h.textContent = `${pw.length}/8 characters (need ${8 - pw.length} more)`;
      h.style.color = "#fcd34d";
    } else {
      h.textContent = "✓ Strong password ready — you will stay signed in automatically.";
      h.style.color = "#86efac";
    }
  });

  // ---------------------------------------------------------------- Simple Mode (default) vs Power Mode
  function applyPowerMode(on) {
    document.body.classList.toggle("simple-mode", !on);
    document.querySelectorAll(".js-power").forEach((b) => b.classList.toggle("power-on", on));
    document.querySelectorAll(".js-power-state").forEach((st) => {
      st.textContent = on ? "ON" : "OFF";
      st.classList.toggle("tag-purple", on);
    });
    try { localStorage.setItem("cutloop_power_mode", on ? "1" : "0"); } catch {}
  }
  applyPowerMode((() => { try { return localStorage.getItem("cutloop_power_mode") === "1"; } catch { return false; } })());
  document.querySelectorAll(".js-power").forEach((b) => b.addEventListener("click", () => {
    const isNowPower = document.body.classList.contains("simple-mode");
    applyPowerMode(isNowPower);
    showToast(isNowPower ? "Power Mode is on: every tool is showing." : "Simple Mode is on: only the everyday tools are showing.");
  }));

  // Home quick-start navigation cards & instant 10-second sample Short button
  document.querySelectorAll("[data-go-tab]").forEach((b) =>
    b.addEventListener("click", () => document.querySelector(`.nav-btn[data-tab="${b.dataset.goTab}"]`)?.click())
  );
  $("homeQuickDemo")?.addEventListener("click", async () => {
    const btn = $("homeQuickDemo");
    if (btn) btn.disabled = true;
    showToast("Creating a 10-second sample Short — just a moment…");
    try {
      await api("/api/onboarding/demo", { method: "POST", body: "{}" });
      showToast("Sample Short ready! Opening Review & Fix…");
      $("refreshBtn")?.click();
      document.querySelector('.nav-btn[data-tab="review"]')?.click();
    } catch (e) {
      showToast(e.message || "Could not create sample Short");
    } finally {
      if (btn) btn.disabled = false;
    }
  });
  $("btnSettingsAutoInstall")?.addEventListener("click", async () => {
    await openWizard();
    pickQuickMode("local");
  });
  document.querySelectorAll(".simple-ai-card").forEach((card) =>
    card.addEventListener("click", () => {
      document.querySelectorAll(".simple-ai-card").forEach((c) => c.classList.remove("active"));
      card.classList.add("active");
    })
  );

  function renderWizFinalSummary() {
    const el = $("wizFinalSummary");
    if (!el) return;
    const prov = $("wizProv")?.value || "ollama";
    const pw = ($("wizPass")?.value || "").trim();
    const friendlyMode = prov === "antigravity"
      ? "🚀 Antigravity Account (Opus 5.5 + Gemini 4 Neon — instant, zero downloads)"
      : prov === "ollama" || prov === "llamacpp" || prov === "lmstudio"
        ? "💻 Free Built-In AI ($0 — runs privately on your computer)"
        : wizKeyMissing()
          ? "☁️ No key pasted, so your AI choice stays as it was. Add a key any time in Settings."
          : `☁️ ${CLOUD[prov]?.name || "Your own AI service"}`;
    const enc = /nvenc|videotoolbox|qsv|amf|vaapi/i.test(hwCache?.encoder || "")
      ? "⚡ Fast GPU Video Rendering"
      : "🎬 Standard Video Rendering";
    el.innerHTML = `
      <div><strong>AI Engine:</strong> ${esc(friendlyMode)}</div>
      <div><strong>Video Speed:</strong> ${esc(enc)}</div>
      <div><strong>Studio Password:</strong> ${pw.length >= 8 ? `<span class="tag tag-green">Protected</span>` : `<span class="tag">Instant Open (No Password)</span>`}</div>
      <div class="sub" style="margin-top:6px;">You can change any of these anytime in <strong>Settings</strong>.</div>
    `;
  }

  // Cloud AI: work out which service the key is from, and ask when it isn't clear.
  let wizCloud = false;
  let wizSvcByHand = false;
  const wizKey = () => ($("wizApiKey")?.value || "").trim();
  function wizPutService(id) {
    $("wizCloudSvc").value = id;
    const c = CLOUD[id];
    if (c) {
      const set = { wizProv: id, wizBaseUrl: c.url, wizEdModel: c.model, wizVisProv: id, wizVisUrl: c.url, wizVisModel: c.vmodel };
      for (const [f, v] of Object.entries(set)) $(f).value = v;
    } else if (id === "other") {
      for (const f of ["wizBaseUrl", "wizEdModel", "wizVisUrl", "wizVisModel"]) $(f).value = "";
      $("wizProv").value = "openai";
      $("wizVisProv").value = "llamacpp";
      $("wizAdvDrawer").open = true;
    }
    $("wizKeyHint").textContent = keyHint(wizKey(), id);
  }
  const wizFilled = () => !!($("wizBaseUrl").value.trim() && $("wizEdModel").value.trim());
  /** Cloud AI with no key can't work. Someone's own server may not need one. */
  const wizKeyMissing = () => wizCloud && !wizKey() && !($("wizCloudSvc").value === "other" && wizFilled());
  function wizKeyProblem() {
    if (!wizCloud) return "";
    if (!wizKey() && $("wizCloudSvc").value !== "other") return "Paste your key first.";
    if (!$("wizCloudSvc").value) return "Choose which service your key is from first.";
    return wizFilled() ? "" : "Fill in your service's address and model under Advanced first.";
  }
  $("wizApiKey")?.addEventListener("input", () => {
    if (!wizKey()) wizSvcByHand = false;
    if (wizSvcByHand) $("wizKeyHint").textContent = keyHint(wizKey(), $("wizCloudSvc").value);
    else wizPutService(keyKind(wizKey()));
  });
  $("wizCloudSvc")?.addEventListener("change", (e) => { wizSvcByHand = true; wizPutService(e.target.value); });
  /** The service was chosen by picking a ready-made setup or in Advanced, so only show it. */
  function wizServicePicked(prov) {
    wizCloud = !["ollama", "antigravity", "llamacpp", "lmstudio", "vllm"].includes(prov);
    wizSvcByHand = true;
    $("wizCloudSvc").value = CLOUD[prov] ? prov : "other";
    $("wizKeyHint").textContent = keyHint(wizKey(), $("wizCloudSvc").value);
    $("wizSimpleKeyWrap").classList.toggle("hidden", !wizCloud);
  }
  $("wizProv")?.addEventListener("change", (e) => wizServicePicked(e.target.value));

  function pickQuickMode(mode) {
    wizCloud = mode === "claude_gemini" || mode === "openrouter";
    wizSvcByHand = false;
    document.querySelectorAll("[data-quick-mode]").forEach((c) => {
      c.classList.toggle("selected", c.dataset.quickMode === mode);
    });
    const instBox = $("wizInstallBox");
    const keyWrap = $("wizSimpleKeyWrap");
    const step2Note = $("wizSimpleStep2Note");
    if (mode === "antigravity") {
      selectedTierId = "antigravity_native";
      instBox?.classList.add("hidden");
      keyWrap?.classList.add("hidden");
      if (step2Note) step2Note.innerHTML = `<strong>🚀 Antigravity Account selected!</strong> No API key or downloads needed — click <strong>Check My AI</strong> below to verify your signed-in Antigravity CLI.`;
      applySelectedTierToInputs();
    } else if (mode === "claude_gemini" || mode === "openrouter") {
      selectedTierId = mode === "openrouter" ? "openrouter_cloud" : "claude_gemini_direct";
      instBox?.classList.add("hidden");
      keyWrap?.classList.remove("hidden");
      if (step2Note) step2Note.innerHTML = `<strong>☁️ Cloud AI selected!</strong> Paste your API key below. It can be from Claude, Gemini or OpenRouter.`;
      applySelectedTierToInputs();
      wizPutService(keyKind(wizKey()));
    } else {
      const rec = hwCache?.recommended_tier || "cpu_16gb";
      selectedTierId = rec.includes("openrouter") || rec.includes("claude") || rec.includes("gemini") || rec.includes("antigravity") ? "cpu_16gb" : rec;
      instBox?.classList.remove("hidden");
      keyWrap?.classList.add("hidden");
      if (step2Note) step2Note.innerHTML = `<strong>💻 Free Built-In AI ($0) selected!</strong> Runs privately on your PC with zero bills. Click <strong>Check My AI</strong> below to verify it's ready.`;
      applySelectedTierToInputs();
    }
    updateStep1Summary();
  }

  document.querySelectorAll("[data-quick-mode]").forEach((el) =>
    el.addEventListener("click", () => pickQuickMode(el.dataset.quickMode))
  );

  function updateStep1Summary() {
    const s = $("wizStep1Summary");
    if (!s || !hwCache) return;
    if (selectedTierId.startsWith("antigravity")) s.textContent = "Ready: Antigravity Account (instant, zero downloads)";
    else if (selectedTierId.includes("claude") || selectedTierId.includes("gemini") || selectedTierId.includes("openrouter")) s.textContent = "Ready: Cloud AI (paste 1 API key on the next step)";
    else s.textContent = "Ready: Free Built-In AI ($0 — automatic 1-click setup)";
  }

  function defaultQuickModeForHw(hw) {
    return hw?.dependencies?.agy_installed ? "antigravity" : "local";
  }

  async function openWizard() {
    const modal = $("onboardingModal");
    if (!modal) return;
    modal.classList.remove("hidden");
    setWizStep(1);
    if ($("wizHwSimple")) $("wizHwSimple").innerHTML = `<strong>Checking your computer…</strong>`;
    try {
      hwCache = await api("/api/onboarding/hardware");
      const mode = defaultQuickModeForHw(hwCache);
      renderWizardHardware();
      pickQuickMode(mode);
    } catch (e) {
      if ($("wizHwSimple")) $("wizHwSimple").innerHTML = `<span style="color:#fca5a5;">Could not scan computer: ${esc(e.message)}</span>`;
    }
  }

  function renderWizardHardware() {
    if (!hwCache) return;
    if (!setupReport) loadSetupComponents();
    const d = hwCache.dependencies || {};
    const gpuNames = (hwCache.gpus || []).map((g) => `${g.name} (${Math.round((g.mem_total_mb || 0) / 1024)} GB)`).join(", ") || "Built-in graphics";
    const safeSlots = hwCache.kv_slots?.safe_parallel_slots || 4;
    if ($("wizHwSimple")) {
      const hasGpu = (hwCache.total_vram_gb || 0) >= 6;
      const agyNote = d.agy_installed
        ? "✓ Antigravity account detected — you can start immediately with zero downloads!"
        : hasGpu
          ? `✓ Fast graphics card detected (${esc(gpuNames.slice(0, 36))}) — great for Free Built-In AI ($0) & fast video rendering.`
          : `✓ Your computer is ready — pick Free Built-In AI ($0) or Cloud AI below.`;
      $("wizHwSimple").innerHTML = `<div style="font-weight:700;color:#86efac;">${agyNote}</div>`;
    }
    $("wizHwBox").innerHTML = `
      <div class="grid-3" style="margin-bottom:8px;gap:8px;">
        <div class="item"><div class="sub">CPU</div><strong>${esc((hwCache.cpu?.brand || "CPU").slice(0, 32))}</strong><div class="sub mono">${esc(hwCache.cpu?.logical_cores || "?")} threads</div></div>
        <div class="item"><div class="sub">Memory &amp; Encoder</div><strong>${esc(hwCache.memory?.total_gb || 0)} GB RAM</strong><div class="sub mono">${esc(hwCache.encoder)} · ${safeSlots} KV slots</div></div>
        <div class="item"><div class="sub">GPU / VRAM</div><strong>${esc(hwCache.total_vram_gb || 0)} GB VRAM</strong><div class="sub mono">${esc(gpuNames.slice(0, 34))}</div></div>
      </div>
      <div style="display:flex;gap:6px;flex-wrap:wrap;">
        ${["agy_installed", "ffmpeg", "yt_dlp", "ollama_running", "lmstudio_running", "llamacpp_running", "cloudflared"]
          .map((k) => `<span class="tag ${d[k] ? "tag-green" : ""}">${d[k] ? "✓" : "○"} ${esc(k.replace("_running", "").replace("_installed", ""))}</span>`)
          .join("")}
      </div>
    `;
    const tiers = hwCache.tiers || [];
    $("wizTiers").innerHTML = tiers
      .map((t) => `
        <div class="tier-card ${t.id === selectedTierId ? "selected" : ""}" data-tier="${esc(t.id)}">
          <div style="display:flex;justify-content:space-between;align-items:center;gap:6px;">
            <strong style="font-size:12.5px;">${esc(t.name)}</strong>
            ${t.id === hwCache.recommended_tier ? `<span class="tag tag-green">Best Match</span>` : ""}
          </div>
          <div class="sub mono" style="margin-top:4px;">${esc(t.provider)} · ${esc(t.editor_model)}</div>
        </div>
      `)
      .join("");
    $("wizTiers").querySelectorAll("[data-tier]").forEach((el) => {
      el.addEventListener("click", () => {
        selectedTierId = el.dataset.tier;
        wizCloud = false;
        renderWizardHardware();
        wizServicePicked($("wizProv").value);
        updateStep1Summary();
      });
    });
    applySelectedTierToInputs();
    updateStep1Summary();
  }

  function applySelectedTierToInputs() {
    if (!hwCache) return;
    const t = (hwCache.tiers || []).find((x) => x.id === selectedTierId);
    if (!t) return;
    if ($("wizProv")) $("wizProv").value = t.provider;
    if ($("wizBaseUrl")) $("wizBaseUrl").value = t.base_url;
    if ($("wizEdModel")) $("wizEdModel").value = t.editor_model;
    if ($("wizVisProv")) $("wizVisProv").value = t.vision_provider || t.provider;
    if ($("wizVisUrl")) $("wizVisUrl").value = t.vision_base_url || t.base_url;
    if ($("wizVisModel")) $("wizVisModel").value = t.vision_model;
    if ($("wizTeamPreset")) $("wizTeamPreset").value = t.recommended_preset;
    if ($("wizAgentCount")) $("wizAgentCount").value = t.recommended_agents;
    if ($("wizTargetChannels")) $("wizTargetChannels").value = t.recommended_channels;
    if (wizCloud && CLOUD[$("wizCloudSvc").value]) wizPutService($("wizCloudSvc").value);
  }

  // ---------------------------------------------------------------- one-click auto-installer
  let setupReport = null;
  let installJobId = null;
  let installPoll = null;
  const sizeTxt = (mb) => (mb >= 1000 ? `${(mb / 1000).toFixed(1)} GB` : `${mb} MB`);
  const missingRequired = () => (setupReport?.components || []).filter((c) => c.supported && !c.installed && !c.optional);

  function renderInstallList(statusById = {}) {
    if (!$("wizInstallList")) return;
    const comps = setupReport?.components || [];
    $("wizInstallList").innerHTML = comps
      .map((c) => {
        const st = statusById[c.id] || (c.installed ? "ok" : !c.supported ? "na" : "miss");
        const icon = { ok: "✓", miss: "○", na: "–", fail: "✗" }[st] || "○";
        const note = !c.supported && c.note ? ` <span class="sub">(${esc(c.note)})</span>` : c.optional ? ' <span class="sub">(optional)</span>' : "";
        const size = c.installed ? "installed" : c.supported ? `~${sizeTxt(c.approx_mb || 0)}` : "";
        return `<div class="install-row"><span class="st ${st}">${icon}</span><span>${esc(c.name)}${note}</span><span class="size">${esc(size)}</span></div>`;
      })
      .join("");
    const miss = missingRequired();
    const tag = $("wizInstallTag");
    const btn = $("wizInstallBtn");
    if (installJobId) {
      tag.textContent = "installing…";
      tag.className = "tag tag-sky";
    } else if (!miss.length) {
      tag.textContent = "✓ all set";
      tag.className = "tag tag-green";
    } else {
      tag.textContent = `${miss.length} to install · ~${setupReport.missing_download_gb} GB`;
      tag.className = "tag tag-amber";
    }
    const wantRemote = $("wizInstallRemote")?.checked && !comps.find((c) => c.id === "cloudflared")?.installed;
    btn.disabled = !!installJobId || (!miss.length && !wantRemote);
    btn.textContent = installJobId ? "Installing…" : miss.length ? `⚡ Install everything now (~${setupReport.missing_download_gb} GB)` : wantRemote ? "⚡ Install Cloudflare Tunnel" : "✓ Everything installed";
  }

  async function loadSetupComponents() {
    try {
      setupReport = await api("/api/setup/components");
    } catch {
      if ($("wizInstallTag")) $("wizInstallTag").textContent = "unavailable";
      return null;
    }
    // Re-attach to an install that is already running (wizard reopened / page reloaded).
    if (!installJobId) {
      try {
        const js = await api("/api/jobs?limit=30");
        const active = (js.jobs || []).find((j) => j.kind === "install_deps" && (j.status === "queued" || j.status === "running"));
        if (active) {
          installJobId = active.id;
          $("wizInstallProgress")?.classList.remove("hidden");
          pollInstall(false);
        }
      } catch {}
    }
    renderInstallList();
    return setupReport;
  }

  async function syncModelInputsFromServer() {
    try {
      const p = await api("/api/providers");
      if (p.editor_provider === "ollama" && !wizCloud) {
        if ($("wizProv")) $("wizProv").value = "ollama";
        if ($("wizBaseUrl")) $("wizBaseUrl").value = p.editor_base_url;
        if ($("wizEdModel")) $("wizEdModel").value = p.editor_model;
        if ($("wizVisModel")) $("wizVisModel").value = p.vision_model;
      }
    } catch {}
  }

  function pollInstall(advanceWhenDone) {
    clearInterval(installPoll);
    installPoll = setInterval(async () => {
      let j;
      try {
        j = (await api(`/api/jobs/${installJobId}`)).job;
      } catch {
        return;
      }
      $("wizInstallBar").style.width = `${Math.max(2, Math.min(100, j.progress_pct || 0))}%`;
      $("wizInstallStatus").textContent = j.progress_text || j.status;
      if (!["done", "failed", "interrupted", "cancelled"].includes(j.status)) return;
      clearInterval(installPoll);
      installJobId = null;
      const failed = j.result?.failed || [];
      $("wizInstallStatus").textContent = j.status === "done" ? j.result?.summary || "Done" : j.status === "cancelled" ? "You stopped the install. Press it again to go on." : `Install failed: ${j.error || j.progress_text}`;
      await loadSetupComponents();
      const statusById = {};
      failed.forEach((f) => {
        statusById[f.id] = "fail";
      });
      renderInstallList(statusById);
      if (failed.length) {
        $("wizInstallStatus").textContent += ` — ${failed.map((f) => `${f.name || f.id}: ${f.error}`).join(" · ")}`;
      }
      try {
        hwCache = await api("/api/onboarding/hardware");
        renderWizardHardware();
      } catch {}
      await syncModelInputsFromServer();
      showToast(j.status === "done" && !failed.length ? "Everything is installed — local AI is ready!" : "Install finished with problems — see the Setup panel");
      if (advanceWhenDone && j.status === "done" && !missingRequired().length) {
        setWizStep(2);
        $("wizTestBtn")?.click();
      }
    }, 1200);
  }

  async function startInstall(advanceWhenDone) {
    if (installJobId) return;
    if (!setupReport) await loadSetupComponents();
    if (setupReport && setupReport.free_disk_gb < setupReport.missing_download_gb + 3) {
      if (!window.confirm(`Only ${setupReport.free_disk_gb} GB of disk is free and ~${setupReport.missing_download_gb} GB is needed. Try anyway?`)) return;
    }
    const remote = $("wizInstallRemote")?.checked;
    const components = remote ? [...missingRequired().map((c) => c.id), "cloudflared"] : [];
    const ollamaChosen = $("wizProv")?.value === "ollama";
    try {
      const r = await api("/api/setup/install", {
        method: "POST",
        body: JSON.stringify({
          components,
          editor_model: ollamaChosen ? ($("wizEdModel")?.value || "").trim() : "",
          vision_model: ollamaChosen ? ($("wizVisModel")?.value || "").trim() : "",
        }),
      });
      installJobId = r.job?.id || null;
    } catch (e) {
      showToast(e.message);
      return;
    }
    if (!installJobId) return;
    $("wizInstallProgress").classList.remove("hidden");
    $("wizInstallStatus").textContent = "Starting…";
    renderInstallList();
    pollInstall(advanceWhenDone);
  }

  $("wizInstallBtn")?.addEventListener("click", () => startInstall(false));
  $("wizInstallRemote")?.addEventListener("change", () => renderInstallList());

  async function saveWizardSettings() {
    const pw = ($("wizPass")?.value || "").trim();
    if (pw.length > 0 && pw.length < 8) {
      throw new Error("Studio Password must be at least 8 characters (or leave blank).");
    }
    if (wizKey() && wizKeyProblem()) throw new Error(`${wizKeyProblem()} It's on step 2.`);
    const updates = {
      EDITOR_PROVIDER: $("wizProv").value.trim(),
      EDITOR_BASE_URL: $("wizBaseUrl").value.trim(),
      EDITOR_MODEL: $("wizEdModel").value.trim(),
      VISION_PROVIDER: ($("wizVisProv")?.value || $("wizProv").value).trim(),
      VISION_BASE_URL: ($("wizVisUrl")?.value || $("wizBaseUrl").value).trim(),
      VISION_MODEL: $("wizVisModel").value.trim(),
      AGENT_TEAM_PRESET: $("wizTeamPreset").value,
      AGENT_COUNT: $("wizAgentCount").value,
      TARGET_CHANNELS: $("wizTargetChannels").value,
      AUTO_UPDATE: $("wizAutoUpdate").value,
      LLAMACPP_MAX_TOKENS: $("wizMaxTokens").value || "4096",
      MAX_KV_SLOTS: String(hwCache?.kv_slots?.safe_parallel_slots || 4),
    };
    const edKey = wizCloud ? wizKey() : "";
    const visKey = ($("wizVisKey")?.value || "").trim();
    // No key for their own server: an older saved one mustn't be sent there.
    if (wizCloud) updates.EDITOR_API_KEY = edKey || "local";
    if (visKey) updates.VISION_API_KEY = visKey;
    // Nothing filled in for looking at clips: the writing AI does both.
    if (!$("wizVisUrl").value.trim()) Object.assign(updates, { VISION_PROVIDER: updates.EDITOR_PROVIDER, VISION_BASE_URL: updates.EDITOR_BASE_URL });
    if (!updates.VISION_MODEL) updates.VISION_MODEL = updates.EDITOR_MODEL;
    shareKey(updates, false);
    // Nothing to work with yet, so leave the AI choice as it was.
    if (wizKeyMissing()) for (const k of Object.keys(updates)) if (/^(EDITOR|VISION)_/.test(k)) delete updates[k];
    if (updates.EDITOR_PROVIDER && !(updates.EDITOR_BASE_URL && updates.EDITOR_MODEL)) throw new Error("Fill in the AI address and model under Advanced, on step 2.");
    await api("/api/onboarding/complete", { method: "POST", body: JSON.stringify({ updates }) });
    if (pw.length >= 8) {
      await api("/api/auth/set-password", { method: "POST", body: JSON.stringify({ password: pw }) });
    }
  }

  document.querySelectorAll(".js-wizard").forEach((b) => b.addEventListener("click", () => { setMore(false); openWizard(); }));
  $("closeWizardBtn")?.addEventListener("click", async () => {
    $("onboardingModal").classList.add("hidden");
    try {
      await api("/api/onboarding/complete", { method: "POST", body: JSON.stringify({ updates: {} }) });
    } catch {}
  });

  $("wizTestBtn")?.addEventListener("click", async () => {
    const st = $("wizPullStatus");
    const btn = $("wizTestBtn");
    if (wizKeyProblem()) {
      st.textContent = wizKeyProblem();
      st.style.color = "#fcd34d";
      return;
    }
    btn.disabled = true;
    st.textContent = "Testing AI connection...";
    st.style.color = "#94a3b8";
    try {
      const r = await api("/api/providers/test", {
        method: "POST",
        body: JSON.stringify({
          base_url: $("wizBaseUrl").value.trim(),
          api_key: wizCloud ? wizKey() || "none" : "local", // "local" stands for the saved key
        }),
      });
      if (r.ok) {
        st.textContent = "✓ You're all set! Your AI is connected and ready to edit.";
        st.style.color = "#86efac";
      } else {
        st.textContent = wizCloud ? keyFailed(r, $("wizProv").value) : "Not connected yet — go back to Step 1 and click 'Set up everything automatically', or choose Cloud API Key.";
        st.style.color = "#fcd34d";
      }
    } catch (e) {
      st.textContent = `○ ${e.message}`;
      st.style.color = "#fcd34d";
    } finally {
      btn.disabled = false;
    }
  });

  $("wizPullBtn")?.addEventListener("click", async () => {
    const model = $("wizEdModel").value.trim();
    if (!model) return showToast("Enter a model name first");
    $("wizPullBtn").disabled = true;
    $("wizPullStatus").textContent = `Pulling ${model} via Ollama (first pull may take a few minutes)...`;
    $("wizPullStatus").style.color = "#7dd3fc";
    try {
      await api("/api/onboarding/pull-model", { method: "POST", body: JSON.stringify({ model }) });
      $("wizPullStatus").textContent = `✓ Pulled ${model} successfully!`;
      $("wizPullStatus").style.color = "#86efac";
      showToast(`Pulled ${model} via Ollama!`);
    } catch (e) {
      $("wizPullStatus").textContent = `Pull failed: ${e.message}`;
      $("wizPullStatus").style.color = "#fca5a5";
    } finally {
      $("wizPullBtn").disabled = false;
    }
  });

  $("wizDemoBtn")?.addEventListener("click", async () => {
    $("wizDemoBtn").disabled = true;
    if ($("wizLaunchMsg")) $("wizLaunchMsg").textContent = "Saving config & rendering a real 6-second FFmpeg Short + 6D AI Rating...";
    try {
      await saveWizardSettings();
      const r = await api("/api/onboarding/demo", { method: "POST", body: "{}" });
      const cid = r.clip_id || r.clip?.id || "DEMO";
      const grade = r.rating?.grade || "A";
      const score = r.rating?.overall_score ?? 85;
      $("onboardingModal").classList.add("hidden");
      if ($("wizLaunchMsg")) $("wizLaunchMsg").textContent = "";
      showToast(`Demo clip ${cid} ready (6D Grade ${grade} · ${score}/100)!`);
      $("refreshBtn")?.click();
      document.querySelector('[data-tab="review"]')?.click();
    } catch (e) {
      if ($("wizLaunchMsg")) $("wizLaunchMsg").textContent = `Demo error: ${e.message}`;
      showToast(e.message);
    } finally {
      $("wizDemoBtn").disabled = false;
    }
  });

  $("wizSaveForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    const btn = $("wizSaveBtn");
    if (btn) btn.disabled = true;
    if ($("wizLaunchMsg")) $("wizLaunchMsg").textContent = "Saving Studio configuration...";
    try {
      await saveWizardSettings();
      $("onboardingModal").classList.add("hidden");
      showToast("Setup complete! Welcome to CutLoop Studio.");
      $("refreshBtn")?.click();
    } catch (err) {
      if ($("wizLaunchMsg")) $("wizLaunchMsg").textContent = err.message;
      showToast(err.message);
    } finally {
      if (btn) btn.disabled = false;
    }
  });

  // Auto-open onboarding wizard on very first launch (if not yet completed & 0 channels)
  setTimeout(async () => {
    try {
      const st = await api("/api/auth/status");
      if (!st.authenticated && st.password_enabled) return;
      const [hw, ch] = await Promise.all([api("/api/onboarding/hardware"), api("/api/channels")]);
      if (!hw.onboarding_completed && (ch.channels || []).length === 0) {
        hwCache = hw;
        const mode = defaultQuickModeForHw(hw);
        $("onboardingModal")?.classList.remove("hidden");
        setWizStep(1);
        renderWizardHardware();
        pickQuickMode(mode);
      }
    } catch {}
  }, 900);

  // -------------------------------------------------------------------------
  // 2. Agent Teams, Specialized Tools (Niche / Title / Desc / Script) & Skills
  // -------------------------------------------------------------------------
  async function loadAgentsTab() {
    try {
      const [team, scheds] = await Promise.all([api("/api/agents/team"), api("/api/schedules")]);
      $("agPreset").value = team.preset || "growth_squad";
      $("agCount").value = team.agent_count || 5;
      $("agChannels").value = team.target_channels || 5;
      $("agWorkers").value = team.max_concurrent_workers || 2;

      $("agRolesGrid").innerHTML = (team.roles || [])
        .map((r) => `
          <div class="item">
            <div style="display:flex;justify-content:space-between;align-items:center;gap:6px;">
              <strong>${esc(r.name)}</strong>
              <span class="tag">${esc(r.category)}</span>
            </div>
            <div class="sub" style="margin:4px 0 8px;">${esc(r.description)}</div>
            <input class="input" data-role-model="${esc(r.id)}" placeholder="Default Editor model (or override e.g. qwen3:30b-a3b)" value="${esc(r.model_override || "")}" />
          </div>
        `)
        .join("");

      $("skillsList").innerHTML = (team.skills || [])
        .map((s) => `
          <div class="item">
            <div style="display:flex;justify-content:space-between;align-items:center;">
              <strong>${esc(s.name)}</strong>
              <span class="tag ${s.enabled ? "tag-green" : ""}">${s.enabled ? "active" : "off"}</span>
            </div>
            <div class="sub mono">Triggers: ${(s.triggers || []).join(", ")}</div>
            <div class="sub" style="margin-top:4px;">${esc((s.body || "").slice(0, 140))}</div>
          </div>
        `)
        .join("") || `<div class="sub">No skills yet.</div>`;

      $("schedulesList").innerHTML = (scheds.schedules || [])
        .map((s) => `
          <div class="item" style="display:flex;justify-content:space-between;align-items:center;gap:8px;">
            <div><strong>${esc(s.kind)}</strong> · <span class="mono">${esc(s.channel_slug || "global")}</span><div class="sub">Every ${s.interval_min} min</div></div>
            <button class="btn btn-sm" data-del-sched="${esc(s.id)}">✕</button>
          </div>
        `)
        .join("") || `<div class="sub">No autonomous heartbeat schedules yet.</div>`;

      $("schedulesList").querySelectorAll("[data-del-sched]").forEach((b) =>
        b.addEventListener("click", async () => {
          await api(`/api/schedules/${encodeURIComponent(b.dataset.delSched)}`, { method: "DELETE" });
          loadAgentsTab();
        })
      );
    } catch (e) {
      showToast(e.message);
    }
  }

  $("agentTeamForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    const role_models = {};
    document.querySelectorAll("[data-role-model]").forEach((inp) => {
      if (inp.value.trim()) role_models[inp.dataset.roleModel] = inp.value.trim();
    });
    try {
      await api("/api/agents/team", {
        method: "POST",
        body: JSON.stringify({
          preset: $("agPreset").value,
          agent_count: Number($("agCount").value) || 5,
          target_channels: Number($("agChannels").value) || 5,
          max_concurrent_workers: Number($("agWorkers").value) || 2,
          role_models,
        }),
      });
      showToast("Saved Agent Team preset & role models!");
      loadAgentsTab();
    } catch (err) {
      showToast(err.message);
    }
  });

  $("nicheFinderForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    $("agentToolOut").textContent = "Scouting high-retention niches...";
    try {
      const r = await api("/api/agents/niche-finder", {
        method: "POST",
        body: JSON.stringify({ interests: $("nfInterests").value, platform: "youtube_shorts", target_channels: Number($("agChannels")?.value || 5) }),
      });
      $("agentToolOut").textContent = JSON.stringify(r.result, null, 2);
      showToast(`Niche Finder finished (${r.engine})`);
    } catch (err) {
      $("agentToolOut").textContent = err.message;
    }
  });

  $("titleMakerForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    $("agentToolOut").textContent = "Writing titles...";
    try {
      const r = await api("/api/agents/title-maker", {
        method: "POST",
        body: JSON.stringify({ channel_slug: $("impChannel")?.value || "", topic: $("tmTopic").value, count: 6 }),
      });
      $("agentToolOut").textContent = JSON.stringify(r.result, null, 2);
      showToast(`Title Maker finished (${r.engine})`);
    } catch (err) {
      $("agentToolOut").textContent = err.message;
    }
  });

  $("descMakerForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    $("agentToolOut").textContent = "Writing YT Shorts / TikTok / IG Reels descriptions...";
    try {
      const r = await api("/api/agents/description-maker", {
        method: "POST",
        body: JSON.stringify({ channel_slug: $("impChannel")?.value || "", title: $("dmTitle").value, transcript: $("dmNotes").value }),
      });
      $("agentToolOut").textContent = JSON.stringify(r.result, null, 2);
      showToast(`Description Maker finished (${r.engine})`);
    } catch (err) {
      $("agentToolOut").textContent = err.message;
    }
  });

  $("scriptWriterForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    $("agentToolOut").textContent = "Drafting hook-first Short script & beat sheet...";
    try {
      const r = await api("/api/agents/scriptwriter", {
        method: "POST",
        body: JSON.stringify({ channel_slug: $("impChannel")?.value || "", topic: $("swTopic").value, duration_sec: 45 }),
      });
      $("agentToolOut").textContent = JSON.stringify(r.result, null, 2);
      showToast(`Scriptwriter finished (${r.engine})`);
    } catch (err) {
      $("agentToolOut").textContent = err.message;
    }
  });

  $("addSkillForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    const triggers = $("skTriggers").value.split(",").map((s) => s.trim()).filter(Boolean);
    await api("/api/skills", {
      method: "POST",
      body: JSON.stringify({ slug: $("skSlug").value, name: $("skName").value, triggers, enabled: true, body: $("skBody").value }),
    });
    $("skSlug").value = ""; $("skName").value = ""; $("skTriggers").value = ""; $("skBody").value = "";
    showToast("Saved Hermes SKILL.md to Taste Vault!");
    loadAgentsTab();
  });

  $("addSchedForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    await api("/api/schedules", {
      method: "POST",
      body: JSON.stringify({ kind: $("scKind").value, channel_slug: $("impChannel")?.value || "", interval_min: Number($("scInterval").value) || 1440, enabled: true }),
    });
    showToast("Added autonomous heartbeat schedule!");
    loadAgentsTab();
  });

  // -------------------------------------------------------------------------
  // 3. Unlimited Multi-Account Auto-Posting & Max Stat Tracking
  // -------------------------------------------------------------------------
  async function loadSocialTab() {
    try {
      const [accs, sched, stats, chs, clips] = await Promise.all([
        api("/api/social/accounts"),
        api("/api/publish/schedule"),
        api("/api/stats/overview"),
        api("/api/channels"),
        api("/api/clips"),
      ]);
      const chOpts = (chs.channels || []).map((c) => `<option value="${esc(c.slug)}">${esc(c.display_name)}</option>`).join("") || `<option value="general">general</option>`;
      if ($("saChannel")) $("saChannel").innerHTML = chOpts;
      const clipOpts = (clips.clips || []).map((c) => `<option value="${esc(c.id)}">${esc(c.title)} (${esc(c.id)})</option>`).join("") || `<option value="">Import a clip first</option>`;
      if ($("msClip")) $("msClip").innerHTML = clipOpts;
      if ($("asClip")) $("asClip").innerHTML = clipOpts;

      $("stViews").textContent = (stats.total_views || 0).toLocaleString();
      $("stStayed").textContent = `${stats.avg_stayed_pct || 0}%`;
      $("stAvd").textContent = `${stats.avg_view_sec || 0}s`;
      $("stTracked").textContent = stats.tracked_posts || 0;

      $("socialAccList").innerHTML = (accs.accounts || [])
        .map((a) => `
          <div class="item" style="display:flex;justify-content:space-between;align-items:center;gap:8px;">
            <div><strong>${esc(a.account_name)}</strong> <span class="tag tag-sky">${esc(a.platform)}</span><div class="sub mono">Channel: ${esc(a.channel_slug)} · ${a.posts_today}/${a.rate_limit_per_day} today</div></div>
            <button class="btn btn-sm" data-del-acc="${esc(a.id)}">✕</button>
          </div>
        `)
        .join("") || `<div class="sub">No social accounts connected yet. Connect unlimited YouTube Shorts, TikTok, Instagram Reels, or Webhook accounts!</div>`;

      $("socialAccList").querySelectorAll("[data-del-acc]").forEach((b) =>
        b.addEventListener("click", async () => {
          await api(`/api/social/accounts/${encodeURIComponent(b.dataset.delAcc)}`, { method: "DELETE" });
          loadSocialTab();
        })
      );

      $("pubSchedList").innerHTML = (sched.items || [])
        .map((it) => `
          <div class="item" style="display:flex;justify-content:space-between;align-items:center;gap:8px;">
            <div><strong>${esc(it.clip_id)}</strong> → <span class="tag">${esc(it.platform)}</span> <span class="tag ${it.status === "posted" ? "tag-green" : it.status === "failed" ? "tag-red" : "tag-sky"}">${esc(it.status)}</span>
            <div class="sub mono">${new Date((it.scheduled_for || 0) * 1000).toLocaleString()} ${it.last_error ? `· ${esc(it.last_error)}` : ""}</div></div>
            <button class="btn btn-sm" data-del-ps="${esc(it.id)}">✕</button>
          </div>
        `)
        .join("") || `<div class="sub">Publishing calendar is empty — click Auto-Schedule on any approved clip!</div>`;

      $("pubSchedList").querySelectorAll("[data-del-ps]").forEach((b) =>
        b.addEventListener("click", async () => {
          await api(`/api/publish/schedule/${encodeURIComponent(b.dataset.delPs)}`, { method: "DELETE" });
          loadSocialTab();
        })
      );
    } catch (e) {
      showToast(e.message);
    }
  }

  $("addSocialAccForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    const creds = {};
    if ($("saAccess").value.trim()) creds.access_token = $("saAccess").value.trim();
    if ($("saExtId").value.trim()) creds.ig_user_id = $("saExtId").value.trim();
    if ($("saWebhook").value.trim()) creds.webhook_url = $("saWebhook").value.trim();
    try {
      await api("/api/social/accounts", {
        method: "POST",
        body: JSON.stringify({
          channel_slug: $("saChannel").value,
          platform: $("saPlatform").value,
          account_name: $("saName").value,
          external_id: $("saExtId").value,
          credentials: creds,
          refresh_token: $("saRefresh").value.trim(),
          rate_limit_per_day: Number($("saLimit").value) || 6,
          enabled: true,
        }),
      });
      $("saName").value = ""; $("saAccess").value = ""; $("saRefresh").value = ""; $("saWebhook").value = "";
      showToast("Connected social account (credentials encrypted at rest in SQLite)!");
      loadSocialTab();
    } catch (err) {
      showToast(err.message);
    }
  });

  $("autoSchedForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    const cid = $("asClip").value;
    if (!cid) return showToast("Select a clip first");
    const r = await api(`/api/publish/auto-schedule/${encodeURIComponent(cid)}`, {
      method: "POST",
      body: JSON.stringify({ posts_per_day: Number($("asPerDay").value) || 2, jitter_min: 20 }),
    });
    const n = (r.scheduled || []).length;
    showToast(n ? `Auto-scheduled across ${n} connected account(s)!` : r.why || "Nothing new to schedule. Your accounts already have this clip, or none are connected.");
    loadSocialTab();
  });

  $("recordStatForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    const cid = $("msClip").value;
    if (!cid) return showToast("Select a clip first");
    const r = await api(`/api/clips/${encodeURIComponent(cid)}/metrics`, {
      method: "POST",
      body: JSON.stringify({
        platform: $("msPlatform").value,
        views: Number($("msViews").value) || 0,
        stayed_pct: Number($("msStayed").value) || 0,
        avg_view_sec: Number($("msAvd").value) || 0,
        likes: Number($("msLikes").value) || 0,
        shares: Number($("msShares").value) || 0,
      }),
    });
    showToast(`Stats logged (${r.tier} · Score ${r.retention_score}/100) — AI Critic calibrated!`);
    loadSocialTab();
  });

  // -------------------------------------------------------------------------
  // 4. Clip Review 6-Dimension AI Rater + Pre-Flight
  // -------------------------------------------------------------------------
  // The clip on screen, even when the filter hides its row. An answer that comes back after
  // another clip was opened is dropped, so a score never shows next to the wrong clip.
  const activeClipId = () => window.cutloopStudio.selectedClipId();

  $("btnRate6D")?.addEventListener("click", async () => {
    const cid = activeClipId();
    if (!cid) return showToast("Select a clip in the queue first");
    $("rating6DBox").innerHTML = `<div class="sub">Running 6-Dimension AI Video & Packaging Rating (3 Hooks, Thumbnail, Title, Description, Video, Playlist Fit)...</div>`;
    try {
      const r = await api(`/api/clips/${encodeURIComponent(cid)}/rate`, { method: "POST" });
      if (activeClipId() !== cid) return;
      const d = r.dimensions || {};
      $("rating6DBox").innerHTML = `
        <div style="display:flex;align-items:center;gap:12px;margin-bottom:8px;">
          <div class="grade-badge">${esc(r.grade)}</div>
          <div>
            <strong>Viral Readiness: ${esc(r.overall_score)}/100</strong>
            <div class="sub">${esc(r.ai_coach_note || "")}</div>
          </div>
        </div>
        <div class="rating-grid">
          <div class="rating-pill"><div class="sub">3 Hooks (0-3s)</div><strong>${esc(d.hooks_3s?.score)}/100</strong><div class="sub mono">V:${d.hooks_3s?.visual_hook} A:${d.hooks_3s?.audio_hook} S:${d.hooks_3s?.spoken_hook}</div></div>
          <div class="rating-pill"><div class="sub">Thumbnail</div><strong>${esc(d.thumbnail?.score)}/100</strong></div>
          <div class="rating-pill"><div class="sub">Title CTR</div><strong>${esc(d.title?.score)}/100</strong></div>
          <div class="rating-pill"><div class="sub">Description</div><strong>${esc(d.description?.score)}/100</strong></div>
          <div class="rating-pill"><div class="sub">Video Exec</div><strong>${esc(d.video?.score)}/100</strong></div>
          <div class="rating-pill"><div class="sub">Playlist Fit</div><strong>${esc(d.playlist_fit?.score)}/100</strong></div>
        </div>
      `;
    } catch (e) {
      if (activeClipId() === cid) $("rating6DBox").innerHTML = `<div class="sub">${esc(e.message)}</div>`;
    }
  });

  $("btnPreflight")?.addEventListener("click", async () => {
    const cid = activeClipId();
    if (!cid) return showToast("Select a clip first");
    const r = await api(`/api/clips/${encodeURIComponent(cid)}/preflight?platform=youtube_shorts`);
    if (activeClipId() !== cid) return;
    showToast(r.ok ? `Pre-flight PASSED (${r.issues.length} notice(s))` : `Pre-flight flagged ${(r.issues || []).length} issue(s)`);
    $("rating6DBox").innerHTML = `<pre class="prebox mono">${esc(JSON.stringify(r, null, 2))}</pre>`;
  });

  // -------------------------------------------------------------------------
  // 5. Remote Phone Access Outside Wi-Fi, Cloud Storage Sync & Niche Packs
  // -------------------------------------------------------------------------
  async function loadRemoteTab() {
    try {
      const [rem, packs, workers, prov] = await Promise.all([
        api("/api/remote/status"),
        api("/api/packs"),
        api("/api/workers"),
        api("/api/providers"),
      ]);
      renderRemoteStatus(rem);
      $("csProv").value = prov.cloud_storage_provider || "none";
      $("csRemote").value = prov.cloud_storage_remote || "";

      $("packsGrid").innerHTML = (packs.packs || [])
        .map((p) => `
          <div class="item">
            <strong>${esc(p.name)}</strong>
            <div class="sub" style="margin:4px 0 8px;">${esc(p.description)}</div>
            <button class="btn btn-sm btn-primary" data-install-pack="${esc(p.id)}">Install Brain Pack</button>
          </div>
        `)
        .join("");
      $("packsGrid").querySelectorAll("[data-install-pack]").forEach((b) =>
        b.addEventListener("click", async () => {
          const id = b.dataset.installPack;
          await api("/api/packs/install", { method: "POST", body: JSON.stringify({ pack_id: id, channel_slug: id.replace("-pack", "") }) });
          showToast(`Installed ${id}!`);
          $("refreshBtn")?.click();
        })
      );

      $("workersListBox").innerHTML = (workers.workers || [])
        .map((w) => `<div class="item"><strong>${esc(w.name)}</strong> <span class="tag ${w.status === "online" ? "tag-green" : ""}">${esc(w.status)}</span><div class="sub mono">${esc(JSON.stringify(w.capabilities || {}))}</div></div>`)
        .join("") || `<div class="sub">Single-node mode. Connect extra PCs/servers with <code>cutloop worker --hub http://HQ_IP:8420 --token YOUR_TOKEN</code></div>`;
    } catch (e) {
      showToast(e.message);
    }
  }

  function renderRemoteStatus(r) {
    $("remStatusText").innerHTML = `
      <div><strong>Tunnel Mode:</strong> <code>${esc(r.mode)}</code> · <strong>Status:</strong> ${r.running ? `<span class="tag tag-green">LIVE</span>` : `<span class="tag">Off</span>`}</div>
      <div class="sub mono" style="margin-top:4px;">Public / Phone URL: ${r.public_url ? `<a href="${esc(r.public_url)}" target="_blank" rel="noopener">${esc(r.public_url)}</a>` : "Not active yet"}</div>
      <div class="sub" style="margin-top:4px;">Password Lock: ${r.password_enabled ? "✓ Enabled (Required for public tunnel)" : "⚠ Set a Studio password first!"} · cloudflared: ${r.cloudflared_installed ? "✓" : "not found"} · tailscale: ${r.tailscale_installed ? "✓" : "not found"}</div>
    `;
    $("remQrBox").innerHTML = r.qr_svg ? `<div class="qr-box">${r.qr_svg}</div><div class="sub" style="margin-top:6px;">Scan on iPhone / Android outside Wi-Fi → tap Add to Home Screen!</div>` : `<div class="sub">Start Cloudflare Quick Tunnel or Tailscale to generate your scannable phone QR code.</div>`;
  }

  $("btnStartQuickTunnel")?.addEventListener("click", async () => {
    try {
      const r = await api("/api/remote/start", { method: "POST", body: JSON.stringify({ mode: "cloudflare_quick" }) });
      renderRemoteStatus(r.remote);
      showToast("Starting Cloudflare Quick Tunnel (HTTPS URL appears in ~3s)...");
      setTimeout(async () => renderRemoteStatus(await api("/api/remote/status")), 3500);
    } catch (e) {
      showToast(e.message);
    }
  });
  $("btnStartTailscale")?.addEventListener("click", async () => {
    try {
      const r = await api("/api/remote/start", { method: "POST", body: JSON.stringify({ mode: "tailscale" }) });
      renderRemoteStatus(r.remote);
      showToast("Tailscale phone QR ready!");
    } catch (e) {
      showToast(e.message);
    }
  });
  $("btnStopTunnel")?.addEventListener("click", async () => {
    const r = await api("/api/remote/stop", { method: "POST" });
    renderRemoteStatus(r.remote);
    showToast("Remote tunnel stopped.");
  });
  $("btnRevokeSessions")?.addEventListener("click", async () => {
    await api("/api/auth/revoke-sessions", { method: "POST" });
    showToast("All remote sessions revoked!");
  });

  $("cloudSyncForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    await api("/api/providers", {
      method: "POST",
      body: JSON.stringify({ updates: { CLOUD_STORAGE_PROVIDER: $("csProv").value, CLOUD_STORAGE_REMOTE: $("csRemote").value.trim() } }),
    });
    showToast("Saved Cloud Storage link (Google Drive / OneDrive / Dropbox / S3)!");
  });

  document.querySelectorAll("[data-sync-scope]").forEach((btn) =>
    btn.addEventListener("click", async () => {
      try {
        const r = await api("/api/cloud/sync", { method: "POST", body: JSON.stringify({ scope: btn.dataset.syncScope }) });
        showToast(`Synced ${r.scope} via ${r.provider}!`);
      } catch (e) {
        showToast(e.message);
      }
    })
  );

  $("btnExportDiag")?.addEventListener("click", async () => {
    const d = await api("/api/system/diagnostics");
    const blob = new Blob([JSON.stringify(d, null, 2)], { type: "application/json" });
    const a = document.createElement("a");
    a.href = URL.createObjectURL(blob);
    a.download = "cutloop-diagnostics.json";
    a.click();
    showToast("Exported sanitized diagnostics (zero secrets/PII)");
  });

  $("btnDesktopShutdown")?.addEventListener("click", async () => {
    if (!confirm("Stop the CutLoop background server cleanly?")) return;
    await api("/api/system/shutdown", { method: "POST" });
    showToast("CutLoop stopped cleanly.");
  });

  // -------------------------------------------------------------------------
  // 6. Phase 8 Durable Workflows & Next-10 Power Tools
  // -------------------------------------------------------------------------
  async function loadAutomationsTab() {
    try {
      const [wf, clips] = await Promise.all([api("/api/workflows"), api("/api/clips")]);
      if ($("wfDefSelect")) {
        $("wfDefSelect").innerHTML = (wf.definitions || []).map((d) => `<option value="${esc(d.id)}">${esc(d.name)}</option>`).join("");
        $("wfDefSelect").parentElement.classList.toggle("hidden", (wf.definitions || []).length < 2);
      }
      if ($("wfClipSelect")) {
        $("wfClipSelect").innerHTML = (clips.clips || []).map((c) => `<option value="${esc(c.id)}">${esc(c.title)} (${esc(c.id)})</option>`).join("") || `<option value="">Import or run Demo clip first</option>`;
      }
      const named = Object.fromEntries((clips.clips || []).map((c) => [c.id, c.title]));
      const became = (r) => {
        const n = (r.context?.publish_outcomes || []).filter((o) => o.scheduled_for).length;
        if (r.context?.dry_run) return "Tried it. Nothing was posted.";
        return n ? `Lined up ${n} ${n === 1 ? "post" : "posts"}.` : "Nothing was lined up.";
      };
      $("wfRunsList").innerHTML = (wf.runs || [])
        .map((r) => `
          <div class="item">
            <div style="display:flex;justify-content:space-between;align-items:center;">
              <strong>${esc(named[r.clip_id] || r.clip_id)}</strong>
              <span class="tag ${r.status === "done" ? "tag-green" : r.status === "failed" ? "tag-red" : "tag-sky"}">${esc(r.status)}</span>
            </div>
            ${r.status === "done" ? `<div class="sub" style="margin-top:4px;">${became(r)}</div>` : ""}
            ${r.last_error ? `<div class="sub" style="color:#fca5a5;">${esc(r.last_error)}</div>` : ""}
          </div>
        `)
        .join("") || `<div class="sub">Nothing here yet. Pick a clip and try it.</div>`;
    } catch (e) {
      showToast(e.message);
    }
  }

  /** What a run did, for people: how many posts wait to go out, and who was left out and why. */
  function workflowInWords(r, dryRun) {
    const skipped = r.skipped || [], would = (r.context?.publish_outcomes || []).filter((o) => o.scheduled_for);
    const at = (o) => new Date(o.scheduled_for).toLocaleString([], { dateStyle: "medium", timeStyle: "short" });
    const lines = [];
    if (dryRun && would.length) lines.push("Nothing was posted. This is what a real run would line up:", ...would.map((o) => `• ${o.account}, around ${at(o)}`));
    else if (r.queued) lines.push(`Lined up ${r.queued} ${r.queued === 1 ? "post" : "posts"}:`, ...would.map((o) => `• ${o.account}, ${at(o)}`));
    else lines.push(dryRun ? "Nothing was posted, and a real run wouldn't line anything up." : "Nothing was lined up.");
    if (skipped.length) lines.push("", "Left out:", ...skipped.map((s) => `• ${s.account}: ${s.why}`));
    else if (!would.length) lines.push("This channel has no account that's connected and switched on. You can do that on your clips page.");
    return lines.join("\n");
  }

  async function runSelectedWorkflow(dryRun) {
    const cid = $("wfClipSelect")?.value;
    const wfid = $("wfDefSelect")?.value || "default-shorts-pipeline";
    if (!cid) return showToast("Select a clip first");
    $("powerToolOut").textContent = dryRun ? "Checking the clip..." : "Checking the clip and lining it up...";
    try {
      const r = await api("/api/workflows/run", { method: "POST", body: JSON.stringify({ workflow_id: wfid, clip_id: cid, dry_run: dryRun }) });
      $("powerToolOut").textContent = workflowInWords(r, dryRun);
      showToast(dryRun ? "Tried it. Nothing was posted." : r.queued ? "Lined up" : "Nothing was lined up");
      loadAutomationsTab();
    } catch (e) {
      $("powerToolOut").textContent = e.message;
      showToast(e.message);
    }
  }
  $("btnRunWfDry")?.addEventListener("click", () => runSelectedWorkflow(true));
  $("btnRunWfLive")?.addEventListener("click", () => runSelectedWorkflow(false));

  $("btnMobilePack")?.addEventListener("click", async () => {
    const cid = $("wfClipSelect")?.value;
    if (!cid) return showToast("Select a clip first");
    const r = await api(`/api/publish/${encodeURIComponent(cid)}/mobile-pack?platform=youtube_shorts`);
    if (navigator.clipboard && r.copy_text) {
      navigator.clipboard.writeText(r.copy_text).catch(() => {});
    }
    $("powerToolOut").textContent = JSON.stringify(r, null, 2);
    showToast("Mobile Ready-to-Post Pack generated & caption copied!");
  });

  /** Runs a tool that takes a while: one press at a time, and the "working" line always gives way to a result or a reason. */
  async function slowTool(btn, working, run) {
    btn.disabled = true;
    $("powerToolOut").textContent = working;
    try {
      $("powerToolOut").textContent = JSON.stringify(await run(), null, 2);
    } catch (e) {
      $("powerToolOut").textContent = e.message;
      showToast(e.message);
    } finally {
      btn.disabled = false;
    }
  }

  $("btnDubClip")?.addEventListener("click", async () => {
    const cid = $("wfClipSelect")?.value;
    if (!cid) return showToast("Select a clip first");
    await slowTool($("btnDubClip"), "Translating & auto-dubbing Short...", async () => {
      const r = await api(`/api/clips/${encodeURIComponent(cid)}/dub`, { method: "POST", body: JSON.stringify({ lang: $("dubLang").value }) });
      showToast(`Auto-dubbed into ${r.language}!`);
      return r;
    });
  });

  $("btnBeatDetect")?.addEventListener("click", async () => {
    const cid = $("wfClipSelect")?.value;
    if (!cid) return showToast("Select a clip first");
    const r = await api(`/api/clips/${encodeURIComponent(cid)}/beats`);
    $("powerToolOut").textContent = JSON.stringify(r, null, 2);
    showToast(`Detected ${r.bpm} BPM (${r.beat_count || 0} beat onsets)`);
  });

  $("btnDedupeClip")?.addEventListener("click", async () => {
    const cid = $("wfClipSelect")?.value;
    if (!cid) return showToast("Select a clip first");
    const r = await api(`/api/clips/${encodeURIComponent(cid)}/dedupe`);
    $("powerToolOut").textContent = JSON.stringify(r, null, 2);
    showToast(r.duplicate ? "Near-duplicate found across channels!" : "Unique visual fingerprint — safe to post!");
  });

  $("btnRunArena")?.addEventListener("click", async () => {
    await slowTool($("btnRunArena"), "Benchmarking active local/cloud model (tok/s + JSON validity + CTR score)...", async () => {
      const prov = await api("/api/providers");
      const r = await api("/api/benchmark/run", {
        method: "POST",
        body: JSON.stringify({ models: [{ model: prov.editor_model, base_url: prov.editor_base_url, api_key: "" }] }),
      });
      showToast("Model Arena benchmark complete!");
      return r;
    });
  });

  $("addCtaForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    const ch = $("impChannel")?.value || "general";
    const r = await api("/api/ctas", { method: "POST", body: JSON.stringify({ channel_slug: ch, kind: "cta", text: $("ctaText").value }) });
    $("ctaText").value = "";
    $("powerToolOut").textContent = JSON.stringify(r, null, 2);
    showToast("Added CTA to smart rotator!");
  });

  $("btnPickCta")?.addEventListener("click", async () => {
    const ch = $("impChannel")?.value || "general";
    const r = await api(`/api/ctas/next/${encodeURIComponent(ch)}`, { method: "POST" });
    $("powerToolOut").textContent = JSON.stringify(r, null, 2);
    showToast(r.ok ? "Rotated least-recently-used CTA!" : r.message);
  });

  $("commentAgentForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    const ch = $("impChannel")?.value || "general";
    const r = await api("/api/comments/draft", { method: "POST", body: JSON.stringify({ channel_slug: ch, comments: [$("commSample").value] }) });
    $("powerToolOut").textContent = JSON.stringify(r, null, 2);
    showToast("Drafted witty reply + next Short ideas!");
  });

  // -------------------------------------------------------------------------
  // 7. Detective Red-Pin Board, Shared Agent Message Board & AI Graph Advisor
  // -------------------------------------------------------------------------
  let boardState = { pins: [], edges: [], messages: [], advice_history: [] };
  let draggingPin = null;
  let linkMode = false;
  let linkFromPin = null;
  let latestAdvice = null;

  async function loadBoardTab() {
    try {
      boardState = await api("/api/board");
      renderBoardMessages();
      drawRedPinBoard();
      if ((boardState.advice_history || []).length > 0) {
        latestAdvice = boardState.advice_history[0];
        renderAdvisorCard(latestAdvice.diagnosis, latestAdvice.id);
      }
    } catch (e) {
      showToast(e.message);
    }
  }

  function renderBoardMessages() {
    const feed = $("boardMsgFeed");
    if (!feed) return;
    feed.innerHTML = (boardState.messages || [])
      .map((m) => `
        <div class="item">
          <div style="display:flex;justify-content:space-between;align-items:center;gap:6px;">
            <strong style="color:${m.author_role === "human" ? "#38bdf8" : "#f472b6"};">@${esc(m.author_role)}</strong>
            <span class="sub mono">${new Date((m.created_at || 0) * 1000).toLocaleTimeString()}</span>
          </div>
          <div style="white-space:pre-wrap;margin-top:4px;font-size:13px;">${esc(m.body)}</div>
        </div>
      `)
      .join("") || `<div class="sub">No messages yet.</div>`;
  }

  function drawRedPinBoard() {
    const canvas = $("redPinCanvas");
    if (!canvas) return;
    const ctx = canvas.getContext("2d");
    const W = canvas.width, H = canvas.height;
    ctx.clearRect(0, 0, W, H);

    const pinMap = new Map();
    for (const p of boardState.pins || []) pinMap.set(p.id, p);

    // Draw crimson taut/curved detective yarn strings between connected pins!
    for (const e of boardState.edges || []) {
      const a = pinMap.get(e.from_pin_id);
      const b = pinMap.get(e.to_pin_id);
      if (!a || !b) continue;
      const mx = (a.x + b.x) / 2;
      const my = (a.y + b.y) / 2 + 18;
      ctx.save();
      ctx.shadowColor = "rgba(239, 68, 68, 0.75)";
      ctx.shadowBlur = 10;
      ctx.strokeStyle = e.color || "#ef4444";
      ctx.lineWidth = 2.6;
      ctx.beginPath();
      ctx.moveTo(a.x, a.y - 24);
      ctx.quadraticCurveTo(mx, my, b.x, b.y - 24);
      ctx.stroke();
      ctx.restore();
      if (e.label) {
        ctx.font = "600 11px system-ui, sans-serif";
        const tw = ctx.measureText(e.label).width + 12;
        ctx.fillStyle = "rgba(15, 23, 42, 0.9)";
        ctx.fillRect(mx - tw / 2, my - 10, tw, 18);
        ctx.strokeStyle = "rgba(239, 68, 68, 0.65)";
        ctx.lineWidth = 1;
        ctx.strokeRect(mx - tw / 2, my - 10, tw, 18);
        ctx.fillStyle = "#fecaca";
        ctx.textAlign = "center";
        ctx.fillText(e.label, mx, my + 3);
      }
    }

    // Draw pinned evidence cards with shiny 3D red pushpins on top!
    for (const p of boardState.pins || []) {
      const cw = 184, ch = 74;
      const lx = p.x - cw / 2, ty = p.y - ch / 2;
      ctx.save();
      ctx.fillStyle = linkFromPin === p.id ? "rgba(127, 29, 29, 0.92)" : "rgba(13, 20, 36, 0.94)";
      ctx.strokeStyle = linkFromPin === p.id ? "#f87171" : (p.color || "rgba(148,163,184,0.35)");
      ctx.lineWidth = linkFromPin === p.id ? 2.5 : 1.4;
      ctx.shadowColor = "rgba(0,0,0,0.6)";
      ctx.shadowBlur = 14;
      ctx.beginPath();
      ctx.roundRect(lx, ty, cw, ch, 10);
      ctx.fill();
      ctx.stroke();
      ctx.restore();

      // Shiny 3D Red Pushpin at top-center
      const px = p.x, py = ty + 4;
      const grad = ctx.createRadialGradient(px - 2, py - 2, 1, px, py, 9);
      grad.addColorStop(0, "#fecaca");
      grad.addColorStop(0.35, "#ef4444");
      grad.addColorStop(1, "#7f1d1d");
      ctx.beginPath();
      ctx.arc(px, py, 8, 0, Math.PI * 2);
      ctx.fillStyle = grad;
      ctx.fill();
      ctx.strokeStyle = "#450a0a";
      ctx.lineWidth = 1;
      ctx.stroke();

      // Card text (clean ellipsis truncation, never mid-word chop)
      const clipTxt = (str, max) => {
        const s = String(str || "");
        return s.length > max ? `${s.slice(0, max - 1).trimEnd()}…` : s;
      };
      ctx.fillStyle = "#f8fafc";
      ctx.font = "700 12px system-ui, sans-serif";
      ctx.textAlign = "center";
      ctx.fillText(clipTxt(p.title, 23), p.x, ty + 32);
      ctx.fillStyle = "#94a3b8";
      ctx.font = "11px system-ui, sans-serif";
      ctx.fillText(clipTxt(p.subtitle || p.kind, 27), p.x, ty + 52);
    }
  }

  function canvasCoords(canvas, ev) {
    const r = canvas.getBoundingClientRect();
    return { x: ((ev.clientX - r.left) / r.width) * canvas.width, y: ((ev.clientY - r.top) / r.height) * canvas.height };
  }

  function pinAt(pt) {
    return (boardState.pins || []).slice().reverse().find((p) => Math.abs(pt.x - p.x) <= 92 && Math.abs(pt.y - p.y) <= 38);
  }

  const rpCanvas = $("redPinCanvas");
  if (rpCanvas) {
    rpCanvas.addEventListener("mousedown", async (ev) => {
      const pt = canvasCoords(rpCanvas, ev);
      const hit = pinAt(pt);
      if (!hit) return;
      if (linkMode) {
        if (!linkFromPin) {
          linkFromPin = hit.id;
          drawRedPinBoard();
          showToast(`Selected "${hit.title}" — now click the second pin to tie a red string!`);
        } else if (linkFromPin !== hit.id) {
          const label = prompt("Red string label (e.g. 'drives CTR', 'caused dip'):", "linked") ?? "linked";
          await api("/api/board/edges", { method: "POST", body: JSON.stringify({ from_pin_id: linkFromPin, to_pin_id: hit.id, label, color: "#ef4444" }) });
          linkFromPin = null;
          loadBoardTab();
          showToast("Tied red string between pins!");
        }
        return;
      }
      draggingPin = hit;
    });
    rpCanvas.addEventListener("mousemove", (ev) => {
      if (!draggingPin) return;
      const pt = canvasCoords(rpCanvas, ev);
      draggingPin.x = Math.max(96, Math.min(rpCanvas.width - 96, pt.x));
      draggingPin.y = Math.max(44, Math.min(rpCanvas.height - 44, pt.y));
      drawRedPinBoard();
    });
    window.addEventListener("mouseup", async () => {
      if (!draggingPin) return;
      const p = draggingPin;
      draggingPin = null;
      await api(`/api/board/pins/${encodeURIComponent(p.id)}`, { method: "PUT", body: JSON.stringify({ x: p.x, y: p.y }) }).catch(() => {});
    });
  }

  $("btnBoardLinkMode")?.addEventListener("click", () => {
    linkMode = !linkMode;
    linkFromPin = null;
    $("btnBoardLinkMode").textContent = linkMode ? "🧵 Connect Red String: ON (Click 2 pins)" : "🧵 Connect Red String: OFF";
    drawRedPinBoard();
  });

  $("addPinForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    const kind = $("pinKind").value;
    const colorMap = { insight: "#ef4444", title: "#f59e0b", graph: "#38bdf8", vault: "#10b981" };
    await api("/api/board/pins", {
      method: "POST",
      body: JSON.stringify({
        title: $("pinTitle").value,
        subtitle: $("pinSub").value,
        kind,
        color: colorMap[kind] || "#ef4444",
        x: 150 + Math.random() * 620,
        y: 80 + Math.random() * 290,
      }),
    });
    $("pinTitle").value = ""; $("pinSub").value = "";
    showToast("Pinned to Red-Pin Board!");
    loadBoardTab();
  });

  $("boardMsgForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    const body = $("boardMsgInput").value.trim();
    if (!body) return;
    const ch = $("impChannel")?.value || "";
    const r = await api("/api/board/messages", { method: "POST", body: JSON.stringify({ channel_slug: ch, author_role: "human", body }) });
    $("boardMsgInput").value = "";
    showToast((r.replies || []).length ? `Posted & ${(r.replies || []).length} agent(s) replied!` : "Posted to Agent Message Board");
    loadBoardTab();
  });

  $("btnBoardSync")?.addEventListener("click", async () => {
    const r = await api("/api/board/sync", { method: "POST" });
    showToast(`Auto-synced ${r.pins_synced} clip pin(s) onto the Red-Pin Board!`);
    loadBoardTab();
  });

  function renderAdvisorCard(diag, adviceId) {
    if (!diag) return;
    const box = $("advisorOut");
    if (!box) return;
    const changes = diag.title_changes || [];
    const formulas = diag.new_title_formulas || [];
    box.innerHTML = `
      <div class="item"><strong>📊 ${esc(diag.headline || "Analysis Ready")}</strong></div>
      ${(diag.graph_findings || []).map((f) => `<div class="item sub">• ${esc(f)}</div>`).join("")}
      ${changes.map((c) => `<div class="item"><div class="sub">Old: <del>${esc(c.old_title)}</del></div><div><strong>New: ${esc(c.recommended_title)}</strong></div><div class="sub">${esc(c.why)}</div></div>`).join("")}
      ${formulas.length ? `<div class="item"><strong>Winning Title Formulas:</strong><div class="sub">${formulas.map((f) => `• ${esc(f)}`).join("<br>")}</div></div>` : ""}
    `;
    const btn = $("btnApplyAdvice");
    if (btn && formulas.length) {
      btn.classList.remove("hidden");
      btn.onclick = async () => {
        await api("/api/advisor/apply", { method: "POST", body: JSON.stringify({ advice_id: adviceId || "", channel_slug: $("impChannel")?.value || "", formulas }) });
        showToast("Applied graph-backed title formulas to Taste Vault & Title Maker!");
      };
    }
  }

  $("btnBoardAnalyze")?.addEventListener("click", async () => {
    $("advisorOut").innerHTML = `<div class="sub">AI Graph Advisor is inspecting your Views, Stayed-to-Watch %, AVD & titles...</div>`;
    try {
      const r = await api("/api/advisor/analyze", { method: "POST", body: JSON.stringify({ channel_slug: $("impChannel")?.value || "" }) });
      latestAdvice = r.advice;
      renderAdvisorCard(r.diagnosis, r.advice?.id);
      showToast("AI Graph Diagnosis complete & pinned to Red-Pin Board!");
      loadBoardTab();
    } catch (e) {
      $("advisorOut").innerHTML = `<div class="sub">${esc(e.message)}</div>`;
      showToast(e.message);
    }
  });

  // -------------------------------------------------------------------------
  // 8. ComfyUI Realistic AI Image/Video Generator & 18 Researched Niche Presets
  // -------------------------------------------------------------------------
  let cachedNiches = [];

  async function loadComfyTab() {
    try {
      const [st, np] = await Promise.all([api("/api/comfy/status"), api("/api/niche-presets")]);
      if ($("comfyStatusTag")) {
        $("comfyStatusTag").textContent = st.online ? `✓ ComfyUI Online (${st.base_url})` : `○ ComfyUI Offline (${st.base_url})`;
        $("comfyStatusTag").className = `tag ${st.online ? "tag-green" : ""}`;
      }
      $("comfyMediaList").innerHTML = (st.recent_media || [])
        .map((m) => `<div class="item"><strong>${esc(m.kind.toUpperCase())}</strong> · <span class="tag">${esc(m.engine)}</span><div class="sub">${esc((m.prompt || "").slice(0, 120))}</div><div class="sub mono">${esc(m.file_path)}</div></div>`)
        .join("") || `<div class="sub">No AI images or videos generated yet. Start ComfyUI on port 8188 (or set OpenAI Image URL in Providers) and generate your first realistic asset!</div>`;
      cachedNiches = np.presets || [];
      renderNichePresets("");
    } catch (e) {
      showToast(e.message);
    }
  }

  function renderNichePresets(filter) {
    const q = filter.trim().toLowerCase();
    const list = cachedNiches.filter((n) => !q || `${n.name} ${n.tier} ${n.visual_style}`.toLowerCase().includes(q));
    $("nichePresetsGrid").innerHTML = list
      .map((n) => `
        <div class="niche-card">
          <div style="display:flex;justify-content:space-between;align-items:start;gap:6px;margin-bottom:4px;">
            <strong>${esc(n.name)}</strong>
            <span class="tag tag-sky">${esc(n.cadence)}</span>
          </div>
          <div class="sub" style="color:#a7f3d0;margin-bottom:4px;">${esc(n.tier)}</div>
          <div class="sub" style="margin-bottom:8px;">Hook: "${esc((n.hooks || [])[0] || "")}"</div>
          <div style="display:flex;gap:6px;flex-wrap:wrap;">
            <button class="btn btn-primary btn-sm" data-install-niche="${esc(n.id)}" type="button">🚀 Launch Channel</button>
            <button class="btn btn-sm" data-prompt-niche="${esc(n.id)}" type="button">🎨 Use Visual Style</button>
          </div>
        </div>
      `)
      .join("");
    $("nichePresetsGrid").querySelectorAll("[data-install-niche]").forEach((b) =>
      b.addEventListener("click", async () => {
        const id = b.dataset.installNiche;
        await api("/api/niche-presets/install", { method: "POST", body: JSON.stringify({ preset_id: id }) });
        showToast(`Created "${id}" channel + SKILL.md playbook!`);
        $("refreshBtn")?.click();
      })
    );
    $("nichePresetsGrid").querySelectorAll("[data-prompt-niche]").forEach((b) =>
      b.addEventListener("click", () => {
        const n = cachedNiches.find((x) => x.id === b.dataset.promptNiche);
        if (n && $("cgPrompt")) {
          $("cgPrompt").value = n.visual_style;
          showToast(`Loaded "${n.name}" ComfyUI realistic visual style!`);
        }
      })
    );
  }
  $("nicheFilterInput")?.addEventListener("input", (e) => renderNichePresets(e.target.value));

  $("comfyGenForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    $("btnComfyGen").disabled = true;
    $("comfyResultBox").textContent = "Submitting job to ComfyUI...";
    try {
      const kind = $("cgKind").value;
      const r = await api("/api/comfy/generate", {
        method: "POST",
        body: JSON.stringify({
          channel_slug: $("impChannel")?.value || "",
          kind,
          preset_id: $("cgPreset").value,
          prompt: $("cgPrompt").value,
          model: $("cgModel").value.trim() || null,
          width: kind === "video" ? 512 : 768,
          height: kind === "video" ? 768 : 1344,
          steps: Number($("cgSteps").value) || 8,
        }),
      });
      $("comfyResultBox").textContent = `✓ Saved to ${r.media.file_path}`;
      showToast("Generated realistic AI media straight into B-Roll library!");
      loadComfyTab();
    } catch (err) {
      $("comfyResultBox").textContent = err.message;
      showToast(err.message);
    } finally {
      $("btnComfyGen").disabled = false;
    }
  });

  // Quick presets for Antigravity Native (Opus 5.5 + Gemini 4 Neon), Claude+Gemini API, OpenRouter, and Local GPU/CPU
  const V1_PRESETS = {
    antigravity_native: { prov: "antigravity", url: "antigravity://local", model: "claude-opus-5-5-medium", vprov: "antigravity", vurl: "antigravity://local", vmodel: "gemini-4-neon-medium" },
    antigravity_max: { prov: "antigravity", url: "antigravity://local", model: "claude-opus-5-5-high", vprov: "antigravity", vurl: "antigravity://local", vmodel: "gemini-4-neon-high" },
    claude_gemini_or: { prov: "openrouter", url: "https://openrouter.ai/api/v1", model: "anthropic/claude-sonnet-4", vprov: "openrouter", vurl: "https://openrouter.ai/api/v1", vmodel: "google/gemini-2.5-flash" },
    gemini_direct: { prov: "gemini", url: "https://generativelanguage.googleapis.com/v1beta/openai", model: "gemini-2.5-pro", vprov: "gemini", vurl: "https://generativelanguage.googleapis.com/v1beta/openai", vmodel: "gemini-2.5-flash" },
    llamacpp_p40: { prov: "llamacpp", url: "http://127.0.0.1:8081/v1", model: "qwen3-30b-a3b-q4_k_m.gguf", vprov: "ollama", vurl: "http://127.0.0.1:11434/v1", vmodel: "qwen2.5vl:7b" },
    openrouter: { prov: "openrouter", url: "https://openrouter.ai/api/v1", model: "qwen/qwen3-30b-a3b:free", vprov: "openrouter", vurl: "https://openrouter.ai/api/v1", vmodel: "qwen/qwen2.5-vl-72b-instruct:free" },
  };
  document.querySelectorAll("[data-v1-preset]").forEach((btn) =>
    btn.addEventListener("click", () => {
      const pr = V1_PRESETS[btn.dataset.v1Preset];
      if (!pr) return;
      if ($("pEdProv")) $("pEdProv").value = pr.prov;
      if ($("pEdUrl")) $("pEdUrl").value = pr.url;
      if ($("pEdModel")) $("pEdModel").value = pr.model;
      if ($("pVisProv")) $("pVisProv").value = pr.vprov || pr.prov;
      if ($("pVisUrl")) $("pVisUrl").value = pr.vurl;
      if ($("pVisModel")) $("pVisModel").value = pr.vmodel;
      presetPicked();
      showToast(`Loaded ${btn.dataset.v1Preset} preset — click Save AI Settings`);
    })
  );

  // -------------------------------------------------------------------------
  // Phase 10E: Auto-Adaptive Dual-Mode Swarm Scheduler & 10-Cursor Timeline
  // -------------------------------------------------------------------------
  let activeSwarmMode = "auto";
  const liveCursors = new Map();
  let lastSwarmSlices = [];
  let lastSwarmDurationMs = 45000;

  function setSwarmModeUI(mode) {
    activeSwarmMode = mode || "auto";
    document.querySelectorAll("[data-swarm-mode]").forEach((b) => {
      b.classList.toggle("active", b.dataset.swarmMode === activeSwarmMode);
    });
  }

  document.querySelectorAll("[data-swarm-mode]").forEach((b) =>
    b.addEventListener("click", () => setSwarmModeUI(b.dataset.swarmMode))
  );

  $("swarmAgentsSlider")?.addEventListener("input", (e) => {
    if ($("swarmAgentsVal")) $("swarmAgentsVal").textContent = e.target.value;
  });

  function renderSwarmPartitionBar(slices, durationMs) {
    const bar = $("swarmPartitionBar");
    const legend = $("swarmCursorLegend");
    if (!bar || !legend) return;
    const total = Math.max(durationMs || 1000, 1000);
    if (!slices || !slices.length) {
      bar.innerHTML = `<div class="sub" style="margin:auto;padding:12px;">No active swarm slices yet — click <strong>Run Clip-Swarm Speed-Run</strong> to partition a clip across up to 10 agents.</div>`;
      legend.innerHTML = "";
      return;
    }
    bar.innerHTML = slices
      .map((s) => {
        const wPct = Math.max(4, (((s.end_ms - s.start_ms) / total) * 100));
        const cur = Array.from(liveCursors.values()).find((c) => c.slice_index === s.slice_index);
        const relPct = cur && s.end_ms > s.start_ms
          ? Math.max(2, Math.min(98, ((cur.position_ms - s.start_ms) / (s.end_ms - s.start_ms)) * 100))
          : 100;
        const col = s.color || "#38bdf8";
        return `
          <div class="swarm-slice" style="width:${wPct.toFixed(2)}%;background:linear-gradient(180deg, ${col}24, ${col}0d);">
            <div style="display:flex;justify-content:space-between;align-items:center;gap:4px;">
              <strong style="color:${col};">S${s.slice_index + 1}</strong>
              <span class="mono" style="font-size:10px;color:#cbd5e1;">${(s.start_ms / 1000).toFixed(1)}s–${(s.end_ms / 1000).toFixed(1)}s</span>
            </div>
            <div style="font-size:10px;color:#94a3b8;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;">${esc(cur ? cur.action : (s.narrative_beat || "Ready"))}</div>
            <div class="swarm-cursor-pin" style="left:${relPct.toFixed(1)}%;background:${col};box-shadow:0 0 10px ${col};"></div>
          </div>`;
      })
      .join("");

    legend.innerHTML = slices
      .map((s) => {
        const cur = Array.from(liveCursors.values()).find((c) => c.slice_index === s.slice_index);
        const col = s.color || "#38bdf8";
        const pct = cur ? `${cur.progress_pct}%` : "100%";
        const agent = cur ? cur.agent_id : `swarm-agent-${s.slice_index + 1}`;
        return `<span class="swarm-chip"><span class="swarm-dot" style="background:${col};box-shadow:0 0 6px ${col};"></span><strong>${esc(agent)}</strong> · <span class="mono">${pct}</span></span>`;
      })
      .join("");
  }

  async function loadSwarmPanel() {
    if (!$("swarmPartitionBar")) return;
    try {
      const [cfg, kv, runs, curs] = await Promise.all([
        api("/api/swarm/config"),
        api("/api/providers/kv-slots"),
        api("/api/swarm/runs"),
        api("/api/swarm/cursors"),
      ]);
      setSwarmModeUI(cfg.execution_mode || "auto");
      if ($("swarmAgentsSlider")) $("swarmAgentsSlider").value = cfg.max_agents_per_clip || 6;
      if ($("swarmAgentsVal")) $("swarmAgentsVal").textContent = String(cfg.max_agents_per_clip || 6);
      if ($("swarmKvSlotsInput")) $("swarmKvSlotsInput").value = cfg.max_kv_slots || 4;
      if ($("swarmDecisionNote") && cfg.projected_decision) {
        $("swarmDecisionNote").textContent = cfg.projected_decision.reason;
      }
      if ($("swarmKvBadge")) {
        $("swarmKvBadge").textContent = `KV Slots: ${kv.in_use_slots}/${kv.max_kv_slots} (${kv.provider})`;
      }
      if ($("swarmKvCmdBox") && kv.hardware_recommendation) {
        $("swarmKvCmdBox").textContent = kv.hardware_recommendation.launch_command;
      }
      if ($("swarmKvHint") && kv.hardware_recommendation) {
        $("swarmKvHint").textContent = `${kv.hardware_recommendation.reason} (Safe parallel slots: ${kv.hardware_recommendation.safe_parallel_slots})`;
      }
      liveCursors.clear();
      for (const c of curs.cursors || []) liveCursors.set(c.agent_id, c);
      if ((runs.latest_slices || []).length) {
        lastSwarmSlices = runs.latest_slices.map((s, i) => ({
          ...s,
          color: (curs.palette || [])[i % 10] || "#38bdf8",
        }));
        const maxEnd = Math.max(...lastSwarmSlices.map((s) => s.end_ms || 0), 1000);
        lastSwarmDurationMs = maxEnd;
        renderSwarmPartitionBar(lastSwarmSlices, lastSwarmDurationMs);
      } else {
        renderSwarmPartitionBar([], 45000);
      }
    } catch (e) {
      showToast(e.message);
    }
  }

  $("btnSaveSwarmCfg")?.addEventListener("click", async () => {
    try {
      await api("/api/swarm/config", {
        method: "POST",
        body: JSON.stringify({
          execution_mode: activeSwarmMode,
          max_agents_per_clip: Number($("swarmAgentsSlider")?.value) || 6,
          max_kv_slots: Number($("swarmKvSlotsInput")?.value) || 4,
        }),
      });
      showToast("Saved Auto-Adaptive Swarm & Shared KV-Slot config!");
      loadSwarmPanel();
    } catch (e) {
      showToast(e.message);
    }
  });

  async function runSwarmDemo(urgent) {
    const statusEl = $("swarmRunStatus");
    if (statusEl) statusEl.textContent = urgent ? "🔥 Urgent Live-Drop Clip-Swarm running..." : "⚡ Clip-Swarm Map-Reduce running...";
    try {
      const r = await api("/api/swarm/dispatch", {
        method: "POST",
        body: JSON.stringify({
          mode: urgent ? "auto" : activeSwarmMode === "channel_parallel" ? "clip_swarm" : activeSwarmMode,
          urgent: !!urgent,
          live_stream_drop: !!urgent,
          agents_per_clip: Number($("swarmAgentsSlider")?.value) || 6,
        }),
      });
      liveCursors.clear();
      for (const c of (r.cursors?.cursors || [])) liveCursors.set(c.agent_id, c);
      if (r.blueprint?.slices) {
        lastSwarmSlices = r.blueprint.slices;
        lastSwarmDurationMs = r.blueprint.duration_ms || 45000;
        renderSwarmPartitionBar(lastSwarmSlices, lastSwarmDurationMs);
      }
      if (statusEl) {
        const grade = r.critic?.grade ? ` · 6D Critic: ${r.critic.grade} (${r.critic.overall_score}/100)` : "";
        statusEl.textContent = `✓ ${r.decision?.effective_mode} complete (${r.stitched?.slice_count || 1} slices, ${r.stitched?.seam_count || 0}x 30ms acrossfade seams, ${r.duration_ms}ms${grade})`;
      }
      showToast(`Swarm run ${r.run_id} finished in ${r.duration_ms}ms!`);
    } catch (e) {
      if (statusEl) statusEl.textContent = `Error: ${e.message}`;
      showToast(e.message);
    }
  }

  $("btnSwarmSpeedRun")?.addEventListener("click", () => runSwarmDemo(false));
  $("btnSwarmUrgent")?.addEventListener("click", () => runSwarmDemo(true));

  // Buffer 1-Click Channel Importer
  $("bufferSyncForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    const btn = $("btnBufferSync");
    const st = $("bufferSyncStatus");
    if (btn) btn.disabled = true;
    if (st) st.textContent = "Connecting to Buffer GraphQL API & importing channels...";
    try {
      const r = await api("/api/social/buffer/sync", {
        method: "POST",
        body: JSON.stringify({
          channel_slug: $("saChannel")?.value || "",
          token: $("bufSyncToken")?.value.trim() || "",
          save_token: true,
        }),
      });
      if ($("bufSyncToken")) $("bufSyncToken").value = "";
      if (st) st.textContent = `✓ Imported ${r.imported_count} Buffer channel(s) into Connected Accounts!`;
      showToast(`Imported ${r.imported_count} Buffer channels!`);
      loadSocialTab();
    } catch (err) {
      if (st) st.textContent = err.message;
      showToast(err.message);
    } finally {
      if (btn) btn.disabled = false;
    }
  });

  // Subscribe to live 10-cursor SSE events so the waveform slice bar animates in real time
  if (typeof EventSource !== "undefined") {
    try {
      const swarmEs = new EventSource("/api/events");
      swarmEs.addEventListener("agent_cursor", (ev) => {
        try {
          const payload = JSON.parse(ev.data);
          const cur = payload.data || payload;
          if (!cur || !cur.agent_id) return;
          liveCursors.set(cur.agent_id, cur);
          if (lastSwarmSlices.length) {
            renderSwarmPartitionBar(lastSwarmSlices, lastSwarmDurationMs);
          }
        } catch {}
      });
    } catch {}
  }

  // =========================================================================
  // v1.8 Beginner Studio: Video Style Presets, Channel Quick-Connect & Clips Autopilot
  // =========================================================================
  let v18Packs = [];
  let v18Tools = {};
  let v18Cat = "All";
  let v18SelectedPack = null;

  async function loadStyles() {
    const grid = $("stylesGrid");
    if (!grid) return;
    try {
      const d = await api("/api/studio/packs");
      v18Packs = d.packs || [];
      v18Tools = d.tools || {};
      const tbar = $("stylesToolsBar");
      if (tbar) {
        const pill = (label, ok) => `<span class="tag ${ok ? "tag-green" : ""}">${ok ? "✓" : "○"} ${esc(label)}</span>`;
        tbar.innerHTML = [
          pill("FFmpeg", v18Tools.ffmpeg),
          pill("Git", v18Tools.git),
          pill("Blender", v18Tools.blender),
          pill("yt-dlp", v18Tools.yt_dlp),
        ].join("");
      }
      // Keep Default Video Style dropdown in My Channels synced with all curated + custom packs
      const defSel = $("chDefaultPack");
      if (defSel && v18Packs.length) {
        const keep = defSel.value;
        defSel.innerHTML = v18Packs.map((p) => `<option value="${esc(p.id)}">${esc(p.icon)} ${esc(p.name)}${p.builtin ? " (Built-In)" : ""}</option>`).join("");
        if (keep && [...defSel.options].some((o) => o.value === keep)) defSel.value = keep;
      }
      const cats = ["All", ...new Set(v18Packs.map((p) => p.category))];
      const cbar = $("stylesCatBar");
      if (cbar) {
        cbar.innerHTML = cats.map((c) => `<button type="button" class="pill-tab ${c === v18Cat ? "active" : ""}" data-style-cat="${esc(c)}">${esc(c)}</button>`).join("");
      }
      renderStylesGrid();
    } catch (e) {
      grid.innerHTML = `<div class="card sub">Could not load video styles: ${esc(e.message)}</div>`;
    }
  }

  function renderStylesGrid() {
    const grid = $("stylesGrid");
    if (!grid) return;
    const shown = v18Cat === "All" ? v18Packs : v18Packs.filter((p) => p.category === v18Cat);
    grid.innerHTML = shown.map((p) => {
      const statusTag = p.builtin
        ? `<span class="tag tag-green">✓ Built-In</span>`
        : p.ready
        ? `<span class="tag tag-green">✓ Installed</span>`
        : p.installed
        ? `<span class="tag tag-sky">Installed · Needs ${esc((p.missing_tools || []).join(", "))}</span>`
        : `<span class="tag">${esc(p.badge || "1-Click Install")}</span>`;
      const primaryBtn = p.id === "builtin-vod-clipper"
        ? `<button type="button" class="btn btn-sm btn-primary" data-go-tab="harvester">✂️ Open Auto-Clipper</button>`
        : p.installed
        ? `<button type="button" class="btn btn-sm btn-primary" data-use-pack="${esc(p.id)}">✨ Use This Style</button>`
        : `<button type="button" class="btn btn-sm btn-primary" data-install-pack="${esc(p.id)}">⬇ Install Style</button>`;
      const secondaryBtn = !p.builtin && p.installed
        ? `<button type="button" class="btn btn-sm" data-install-pack="${esc(p.id)}">↻ Update</button>`
        : !p.builtin
        ? `<button type="button" class="btn btn-sm" data-use-pack="${esc(p.id)}">✨ Preview</button>`
        : "";
      const repoLink = p.repo_url
        ? `<a class="btn btn-sm" href="${esc(p.repo_url)}" target="_blank" rel="noopener">GitHub ↗</a>`
        : "";
      const delBtn = p.custom || (!p.builtin && p.installed)
        ? `<button type="button" class="btn btn-sm btn-red" data-del-pack="${esc(p.id)}" title="Remove downloaded pack">🗑</button>`
        : "";
      return `
        <div class="style-card ${v18SelectedPack === p.id ? "selected" : ""}">
          <div class="style-card-top">
            <div style="display:flex;gap:10px;align-items:center;">
              <div class="style-icon">${esc(p.icon || "🎬")}</div>
              <div>
                <h3 class="style-title">${esc(p.name)}</h3>
                <div class="style-meta"><span>${esc(p.category)}</span> · <span>by ${esc(p.author)}</span></div>
              </div>
            </div>
            ${statusTag}
          </div>
          <div class="style-tagline">${esc(p.tagline)}</div>
          <div class="style-desc">${esc(p.description)}</div>
          <div class="style-actions">${primaryBtn}${secondaryBtn}${repoLink}${delBtn}</div>
        </div>`;
    }).join("");
  }

  $("stylesCatBar")?.addEventListener("click", (e) => {
    const b = e.target.closest("[data-style-cat]");
    if (!b) return;
    v18Cat = b.dataset.styleCat;
    $("stylesCatBar").querySelectorAll(".pill-tab").forEach((x) => x.classList.toggle("active", x.dataset.styleCat === v18Cat));
    renderStylesGrid();
  });

  $("stylesGrid")?.addEventListener("click", async (e) => {
    const go = e.target.closest("[data-go-tab]");
    if (go) { document.querySelector(`.nav-btn[data-tab="${go.dataset.goTab}"]`)?.click(); return; }
    const inst = e.target.closest("[data-install-pack]");
    if (inst) {
      const id = inst.dataset.installPack;
      inst.disabled = true;
      inst.textContent = "⏳ Installing…";
      try {
        await api(`/api/studio/packs/${encodeURIComponent(id)}/install`, { method: "POST", body: "{}" });
        showToast("Installing style preset in background — check progress on Home or wait a moment!");
        setTimeout(loadStyles, 4000);
      } catch (err) {
        showToast(err.message);
      } finally {
        inst.disabled = false;
      }
      return;
    }
    const use = e.target.closest("[data-use-pack]");
    if (use) {
      const p = v18Packs.find((x) => x.id === use.dataset.usePack);
      if (!p) return;
      v18SelectedPack = p.id;
      renderStylesGrid();
      $("stPackId").value = p.id;
      $("stActiveTitle").textContent = `${p.icon} Create with "${p.name}"`;
      $("stActiveSub").textContent = p.tagline;
      $("stTopic").placeholder = p.example_prompt || "Describe your video in one sentence...";
      $("stGenResult").textContent = "";
      $("styleStudioBox")?.classList.remove("hidden");
      $("styleStudioBox")?.scrollIntoView({ behavior: "smooth", block: "nearest" });
      $("stTopic")?.focus();
      return;
    }
    const del = e.target.closest("[data-del-pack]");
    if (del) {
      const id = del.dataset.delPack;
      if (!window.confirm("Remove this downloaded style preset from disk?")) return;
      try {
        await api(`/api/studio/packs/${encodeURIComponent(id)}`, { method: "DELETE" });
        showToast("Style preset removed.");
        loadStyles();
      } catch (err) { showToast(err.message); }
    }
  });

  $("btnCloseStyleStudio")?.addEventListener("click", () => {
    v18SelectedPack = null;
    $("styleStudioBox")?.classList.add("hidden");
    renderStylesGrid();
  });

  $("styleGenerateForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    const id = $("stPackId")?.value;
    if (!id) return showToast("Pick a Video Style card first");
    const btn = $("btnStyleGenerate");
    const out = $("stGenResult");
    if (btn) btn.disabled = true;
    if (out) out.textContent = "⏳ Generating script, scenes & blueprint...";
    try {
      const r = await api(`/api/studio/packs/${encodeURIComponent(id)}/generate`, {
        method: "POST",
        body: JSON.stringify({
          channel_slug: $("stChannel")?.value || "starter",
          topic: $("stTopic")?.value.trim(),
          duration_sec: Number($("stDuration")?.value) || 45,
          auto_upload: !!$("stAutoUpload")?.checked,
        }),
      });
      if (out) out.textContent = `✓ Queued job ${r.job?.id || ""}! Your new video blueprint will appear in Review & Fix shortly.`;
      showToast("Video generation queued — opening progress!");
      $("stTopic").value = "";
    } catch (err) {
      if (out) out.textContent = `Error: ${err.message}`;
      showToast(err.message);
    } finally {
      if (btn) btn.disabled = false;
    }
  });

  $("customPackForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    try {
      await api("/api/studio/packs/custom", {
        method: "POST",
        body: JSON.stringify({
          repo_url: $("cpRepoUrl").value.trim(),
          name: $("cpName").value.trim(),
          tagline: $("cpTagline").value.trim(),
        }),
      });
      $("cpRepoUrl").value = "";
      $("cpName").value = "";
      $("cpTagline").value = "";
      showToast("✓ Custom GitHub style preset added! Click Install Style on the new card.");
      loadStyles();
    } catch (err) { showToast(err.message); }
  });

  // --- Channel Quick-Connect (inside My Channels) ---
  async function loadChannelConnectedAccounts() {
    const box = $("chConnectedAccounts");
    if (!box) return;
    try {
      const ch = $("chConnectTarget")?.value || "";
      const d = await api(`/api/social/accounts${ch ? `?channel=${encodeURIComponent(ch)}` : ""}`);
      const list = d.accounts || [];
      box.innerHTML = list.length
        ? list.map((a) => `
            <div class="item" style="display:flex;justify-content:space-between;align-items:center;gap:8px;">
              <div>
                <strong>${esc(a.account_name)}</strong>
                <span class="tag tag-green">${esc(a.platform)}</span>
                <div class="sub">${esc(a.channel_slug)} · max ${a.rate_limit_per_day}/day</div>
              </div>
              <button type="button" class="btn btn-sm btn-red" data-del-quick-acc="${esc(a.id)}">Disconnect</button>
            </div>`).join("")
        : `<div class="item sub">No accounts connected for this channel yet. Pick one above to set it up.</div>`;
    } catch (e) {
      box.innerHTML = `<div class="item sub">${esc(e.message)}</div>`;
    }
  }

  $("chConnectTarget")?.addEventListener("change", loadChannelConnectedAccounts);
  $("chConnectedAccounts")?.addEventListener("click", async (e) => {
    const b = e.target.closest("[data-del-quick-acc]");
    if (!b) return;
    try {
      await api(`/api/social/accounts/${encodeURIComponent(b.dataset.delQuickAcc)}`, { method: "DELETE" });
      showToast("Account disconnected");
      loadChannelConnectedAccounts();
    } catch (err) { showToast(err.message); }
  });

  document.querySelectorAll("[data-quick-connect]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const plat = btn.dataset.quickConnect;
      const ch = $("chConnectTarget")?.value || "";
      if (!ch) return showToast("Create or select a channel on the left first!");
      if (plat === "buffer") {
        document.querySelector('.nav-btn[data-tab="social"]')?.click();
        showToast("Paste your Buffer API token to import all Buffer channels in 1 click!");
        return;
      }
      // The clips page owns connecting accounts. It opens on the channel saved here.
      try { localStorage.setItem("cl.channel", ch); } catch { /* private window */ }
      location.href = "/#connect";
    });
  });

  // --- Clips Auto-Clipper (inside Clips tab) ---
  function syncAutopilotStepCards() {
    $("apStepClip")?.classList.toggle("on", !!$("apAutoClip")?.checked);
    $("apStepUpload")?.classList.toggle("on", !!$("apAutoUpload")?.checked);
  }
  for (const id of ["apAutoClip", "apAutoUpload"]) {
    $(id)?.addEventListener("change", syncAutopilotStepCards);
  }

  /** Shows a saved value even when the list doesn't offer it, so saving again can't change it. */
  function pickSaved(sel, value, label) {
    if (!sel || !value) return;
    sel.querySelector("[data-saved]")?.remove();
    if (![...sel.options].some((o) => o.value === value)) {
      const o = new Option(label, value);
      o.dataset.saved = "1";
      sel.add(o);
    }
    sel.value = value;
  }

  // The channel whose autopilot settings were changed here and not saved yet.
  let apUnsaved = "";
  for (const id of ["apEnabled", "apAutoClip", "apAutoUpload", "apWatchUrls", "apClipCount", "apLengthPreset", "apLayout", "apCheckHours"]) {
    $(id)?.addEventListener("input", () => { apUnsaved = $("apChannel")?.value || ""; });
  }

  async function loadAutopilot() {
    const ch = $("apChannel")?.value || "";
    if (ch && apUnsaved === ch) return;
    try {
      const d = await api(`/api/clips/autopilot${ch ? `?channel=${encodeURIComponent(ch)}` : ""}`);
      if (($("apChannel")?.value || "") !== ch || (ch && apUnsaved === ch)) return;
      apUnsaved = "";
      const c = d.config || {};
      if ($("apToolPill")) {
        $("apToolPill").textContent = d.has_yt_dlp ? "✓ yt-dlp Ready for VOD Downloads" : "⚠ Install yt-dlp in Quick Setup";
        $("apToolPill").className = `tag ${d.has_yt_dlp ? "tag-green" : "tag-red"}`;
      }
      if ($("apAutoClip")) $("apAutoClip").checked = c.auto_clip !== false;
      if ($("apAutoUpload")) $("apAutoUpload").checked = !!c.auto_upload;
      // Older versions had a separate download switch. Off meant "don't fetch", so watching shows as off too.
      if ($("apEnabled")) $("apEnabled").checked = !!c.enabled && c.auto_download !== false;
      if (c.clip_count) pickSaved($("apClipCount"), String(c.clip_count), `Top ${c.clip_count} best moments`);
      if (c.layout_mode) pickSaved($("apLayout"), c.layout_mode, `Keep what I have (${c.layout_mode})`);
      if (c.check_every_hours) pickSaved($("apCheckHours"), String(c.check_every_hours), `${c.check_every_hours} hours`);
      if (c.min_sec && c.max_sec) pickSaved($("apLengthPreset"), `${c.min_sec},${c.max_sec}`, `Keep what I have (${c.min_sec}–${c.max_sec} sec)`);
      if ($("apWatchUrls")) $("apWatchUrls").value = (c.watch_urls || []).join("\n");
      const all = d.connected_accounts || [], accs = all.filter((a) => a.enabled);
      if ($("apUploadStatus")) {
        $("apUploadStatus").textContent = accs.length
          ? `✓ Auto-Upload Ready (${accs.map((a) => a.platform).join(", ")})`
          : all.length ? "Every connected account is paused" : "No upload account connected yet";
        $("apUploadStatus").className = `tag ${accs.length ? "tag-green" : ""}`;
      }
      syncAutopilotStepCards();
    } catch (e) { console.warn("autopilot load:", e); }
  }
  $("apChannel")?.addEventListener("change", loadAutopilot);

  function parseLengthPreset() {
    const parts = ($("apLengthPreset")?.value || "30,75").split(",").map(Number);
    return { min_sec: parts[0] || 30, max_sec: parts[1] || 75 };
  }

  $("autopilotCfgForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    const ch = $("apChannel")?.value || "";
    if (!ch) return showToast("Create a channel in My Channels first!");
    const urls = ($("apWatchUrls")?.value || "").split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
    const { min_sec, max_sec } = parseLengthPreset();
    apUnsaved = "";
    try {
      await api("/api/clips/autopilot/config", {
        method: "POST",
        body: JSON.stringify({
          channel_slug: ch,
          enabled: !!$("apEnabled")?.checked,
          auto_clip: !!$("apAutoClip")?.checked,
          auto_upload: !!$("apAutoUpload")?.checked,
          watch_urls: urls,
          clip_count: Number($("apClipCount")?.value) || 3,
          min_sec,
          max_sec,
          layout_mode: $("apLayout")?.value || "auto",
          check_every_hours: Number($("apCheckHours")?.value) || 6,
        }),
      });
      if ($("apSaveMsg")) $("apSaveMsg").textContent = `✓ Saved Autopilot & Watchlist (${urls.length} creator link${urls.length === 1 ? "" : "s"}).`;
      showToast("✓ Autopilot settings saved!");
    } catch (err) {
      apUnsaved = ch;
      if ($("apSaveMsg")) $("apSaveMsg").textContent = err.message;
      showToast(err.message);
    }
  });

  $("autopilotRunForm")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    const ch = $("apChannel")?.value || "";
    if (!ch) return showToast("Create a channel in My Channels first!");
    const btn = $("btnRunAutopilot");
    const msg = $("apRunMsg");
    const { min_sec, max_sec } = parseLengthPreset();
    if (btn) btn.disabled = true;
    if (msg) msg.textContent = "⏳ Starting Auto-Clipper pipeline (download, clip, line up)…";
    try {
      const r = await api("/api/clips/autopilot/run", {
        method: "POST",
        body: JSON.stringify({
          channel_slug: ch,
          url: $("apUrl")?.value.trim() || "",
          auto_clip: !!$("apAutoClip")?.checked,
          auto_upload: !!$("apAutoUpload")?.checked,
          clip_count: Number($("apClipCount")?.value) || 3,
          min_sec,
          max_sec,
          layout_mode: $("apLayout")?.value || "auto",
        }),
      });
      if (msg) msg.textContent = `✓ Auto-Clipper started (Job ${r.job?.id || ""})! Watch live progress on Home — finished Shorts appear in Review & Fix.`;
      showToast("🚀 Auto-Clipper is running");
      if ($("apUrl")) $("apUrl").value = "";
    } catch (err) {
      if (msg) msg.textContent = `Error: ${err.message}`;
      showToast(err.message);
    } finally {
      if (btn) btn.disabled = false;
    }
  });

  window.cutloopV18 = {
    loadStyles,
    loadAutopilot,
    loadChannelConnectedAccounts,
    refreshChannelMeta() {
      loadChannelConnectedAccounts();
      loadAutopilot();
    },
    onTab(tab) {
      if (tab === "styles") loadStyles();
      if (tab === "channels") loadChannelConnectedAccounts();
      if (tab === "harvester") loadAutopilot();
    },
  };
  setTimeout(() => { loadStyles(); }, 400);
})();
