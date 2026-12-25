# CutLoop

**100% Open-Source, Native Rust Multi-Channel AI Video Studio** that teaches local LLMs and multimodal Vision-Language models how to edit great short-form videos from your feedback and reference Shorts.

Built in **Rust** (`opt-level = 3`, fat LTO, `mimalloc`, `tokio` + `axum`, bundled SQLite, embedded Web Studio PWA via `rust-embed`) so the entire backend + web dashboard compiles into **one standalone native executable** (`cutloop.exe` on Windows, `cutloop` on Linux & macOS) with **zero Python or Node.js required at runtime**.

---

## Key Features

- **100% Free & Open-Source (MIT, Optional Donations):** Zero paywalls, zero subscriptions required. Run 100% free locally on Ollama, LM Studio, or `llama.cpp` (with advanced `max_tokens`, `ctx_size`, and `n_gpu_layers` controls) — OR connect **OpenRouter** (if you have no GPU/weak PC) or an optional paid Teacher API.
- **Hardware-Aware Setup Wizard (CPU → Tesla P40 → RTX 4070/4090 → 500 GB Cluster):** Live hardware scan recommends optimal models for your exact RAM & VRAM — including first-class **`llama.cpp` GGUF support for budget high-VRAM GPUs like NVIDIA Tesla P40 (24 GB)**, **128 GB RAM CPU-only servers**, and **500 GB VRAM vLLM clusters (GLM-5.2 / GLM-5.3)**.
- **Multi-Agent Teams + Auto-Adaptive Dual-Mode Swarm Scheduler & Shared-Weights KV Concurrency:** Choose **Solo Creator**, **Growth Squad**, or **Media Factory** (1–100+ agents across 1–40+ channels) with **Auto-Adaptive** execution that switches seamlessly between **Channel-Parallel Mode** (max Shorts/hour when queue ≥ 5) and **Clip-Swarm Mode** (up to 10 agents editing slices of **1 video concurrently** via 3-Stage Map-Reduce: Global Director Blueprint → Exclusive `TimelineLockManager` Leases + 0-VRAM Kalman Motion + Kinetic `.ass` Captions + Live 10-Cursor Waveform Timeline → Global Stitcher with `30ms` `acrossfade`, continuous `-14 LUFS` BGM & `0.35s` Viral Loop). All concurrent agents share **1 loaded model** through parallel KV-cache slots (`llama.cpp --parallel`, `vLLM` continuous batching + per-channel LoRA, or `Ollama` parallel slots) with hardware-aware slot capping (safe on 12 GB GPUs, unlocking 8–10 parallel 30B slots on 48 GB Dual Tesla P40 or 128 GB RAM systems).
- **Self-Learning 6-Dimension AI Video Rater & Max Stat Tracking:** Rates **The 3 Hooks (0–3s Visual + Audio + Spoken)**, **Thumbnail**, **Title CTR**, **Description/SEO**, **Video Execution**, and **Playlist Fit** — and continuously calibrates from human critiques AND real posted metrics (Views, Stayed-to-Watch %, AVD, Likes, Shares).
- **Posting, free or connected:** Tap **Post it** on a finished clip and pick where and when. CutLoop keeps one calendar on your computer with no limit on how much you line up. The built-in reminder is free and needs no account: when it's time, it hands you the video and the words and you tap Post. Or connect Buffer, Zernio, vidIQ, Upload-Post, Postiz or your own Google project and clips post by themselves, even with the PC off once the service has them. When a service is full, CutLoop holds the rest and tops it up. A post only counts as posted when the service says so, and one that might already be out is never sent again by itself. Platforms and services keep their own daily and monthly limits.
- **Detective Red-Pin Evidence Board, Shared Agent Message Board & AI Graph Advisor:** Visually map clips, analytics spikes/dips, titles, and Vault rules with draggable red pushpins & glowing crimson yarn strings, coordinate agents via `@mentions`, and let the **AI Graph Advisor** inspect your Views / Stayed-to-Watch % charts to recommend concrete `Before → After` title rewrites.
- **ComfyUI Realistic AI Image & Video Studio + 18 Researched Niche Presets:** Native pure-Rust ComfyUI integration (**Flux.1**, **SDXL/RealVisXL**, **LTX-Video**, **Wan 2.1/2.2**, **HunyuanVideo**) generating 9:16 assets straight into your B-Roll library, plus **18 researched High-RPM & Viral Niche Presets** (Finance, AI/Tech, Business Case Studies, 3D Body Science, Dark Psychology, Historical What-If, Car Engineering, Drag/F1, Gaming, True Crime, Space/Ocean, Aviation, Survival, and more).
- **Next-10 Power Tools Built-In:** Multi-Language Auto-Dubbing (ES/PT/FR/HI/DE/JA), Live Stream Hype Clipper Monitor, Competitor Outlier Radar, Pure-Rust Beat/BPM Onset Detector & Kinetic Callouts, Per-Channel AI Voice/Avatar Studio, Automated Comment Reply Agent, Cross-Channel Perceptual pHash Deduplication, Model Benchmarking Arena, Smart Non-Repeating CTA/Sponsor Rotator, and 1-Tap Mobile Voice Critique!
- **Native Desktop App Mode & Remote Phone Access Outside Wi-Fi:** Launch cleanly with `cutloop --desktop` on your PC, and scan the built-in **pure-SVG QR Code** (Cloudflare Tunnel or Tailscale, behind mandatory PBKDF2 password lock) to install CutLoop as an iPhone/Android PWA over 5G anywhere!
- **Reference Short Style Cloner & Obsidian-Compatible Taste Vault (`vault/`):** Clone editing DNA from any Short URL or MP4 into isolated plain-Markdown vaults with `[[wikilinks]]`, BM25 ranking, contradiction supersession, interactive Knowledge Graph, and 1-click Channel Brain `.zip` Export/Import.
- **Built-In Auto-Updater (GitHub Releases + SHA-256 Verification):** Checks GitHub Releases automatically, verifies `SHA256SUMS.txt` + executable headers, swaps the binary atomically with rollback protection, and restarts cleanly when idle (`AUTO_UPDATE=true` on servers).

---

## The Clip Wall

Open CutLoop and paste a stream link (or drop in a video). The best moments show up as cards you can play, trim, rate and turn into finished clips.

- **Good / Bad** teaches it which moments you like. Say why in your own words or tap a reason, then re-sort. "Forget what I like" starts over.
- **Fix it** on a finished clip ("music too loud") also changes how your next clips start. Each learned change can be forgotten on its own.
- **Watchlist** scans new streams from creators you add while CutLoop is open.
- **Titles and first lines** come from what was said in the clip. You can also put a few words on screen for the first two seconds.
- **Beat your usual** compares each post with that account's normal post. Type the views in or paste the link.
- **Writing AI** picks who writes: the free AI on your PC (default), your own OpenRouter key, or a Claude Code, Codex or Antigravity CLI you already have and are signed in to. CutLoop runs the official program with its tools off and never sees your login. With anything but the local one, the clip's words are sent to that company.
- **Voices** adds a spoken line to a clip: Microsoft voices built into Windows, Fish Audio, Microsoft Azure, ElevenLabs, or a local Kokoro/Piper server.
- **All tools** opens the full Studio at `/studio`.

`cutloop bench links.txt folder` scores the picker on real YouTube streams against the parts viewers replayed most.

## Hardware Specs & Requirements

### Minimum Specs (CPU + System RAM Only — No GPU Required!)
Yes — you can run CutLoop and local models **100% on CPU + RAM** with zero GPU:
- **CPU:** Modern 6+ core x86_64 or Apple Silicon CPU (AVX2 recommended)
- **RAM:** **16 GB minimum** (32 GB recommended for 14B–30B MoE GGUF models)
- **GPU:** None required (FFmpeg automatically uses `libx264` CPU encoding; Ollama / LM Studio / `llama.cpp` run quantized `Q4_K_M` models directly in system RAM)
- **Suggested CPU+RAM Models:** `qwen3:4b` or `qwen3:8b` (16 GB RAM), or `qwen3:30b-a3b` MoE (~3B active params — fast even on CPU with 32–64 GB RAM!) + `qwen2.5vl:3b` / `qwen2.5vl:7b`
- **Storage:** 20 GB free SSD space
- **OS:** Windows 10/11, Linux (Ubuntu 22.04+/Debian), or macOS (Apple Silicon / Intel)

### High-RAM CPU-Only Server (64–128 GB RAM — Zero GPU Needed!)
If you have a **128 GB RAM server** without a GPU, CutLoop + Ollama runs surprisingly strong models directly in system RAM with zero swapping:
- **RAM:** 64–128 GB DDR4/DDR5
- **CPU:** 8–32+ cores (Xeon / EPYC / Ryzen / Core i7/i9)
- **Suggested Models (kept loaded simultaneously in 128 GB RAM!):**
  - **Editor Brain:** `qwen3:30b-a3b` (~19 GB RAM — Mixture-of-Experts with only 3B active parameters, very fast on CPU!), `qwen3:32b` (~20 GB RAM), or `llama3.3:70b` (~43 GB RAM)
  - **VL Eyes:** `qwen2.5vl:7b` (~6 GB RAM) or `qwen2.5vl:32b` (~21 GB RAM)
- **Encoding:** Automatic multi-threaded CPU `libx264`
- **Auto-Updates:** Enable `AUTO_UPDATE=true` + `systemd` (`scripts/install-server-linux.sh`) so your server checks GitHub Releases automatically, waits until `0` renders are active, verifies SHA-256, swaps the binary, and restarts itself unattended!

### Recommended Specs (Fast Single-Machine Studio)
- **CPU:** 8–16+ cores (Intel i7 / AMD Ryzen 7 / Apple M-Series Pro/Max)
- **RAM:** 32–64 GB
- **GPU:** **12–24 GB VRAM** NVIDIA RTX (e.g. RTX 4070 / 3090 / 4090 / 5090 with NVENC) or 32–64 GB Apple Silicon Unified Memory
- **Models:** `Qwen3-14B` / `Qwen3-Coder-30B-A3B` (Editor) + `Qwen2.5-Omni-7B` / `Qwen3-VL-8B` (Multimodal Eyes)
- **Throughput:** ~5–25 Shorts/day across 1–9 channels (YouTube Shorts + TikTok + IG Reels)

### Tested Reference Machine Specs
CutLoop `v0.1.0` was compiled and end-to-end verified on:
- **CPU:** Intel Core i7-14700KF (20 cores / 28 threads)
- **RAM:** 64 GB
- **GPU:** NVIDIA GeForce RTX 4070 (12 GB VRAM, `h264_nvenc` verified)
- **OS:** Windows 11 (64-bit)
- **Toolchain:** Rust `1.100.1` (`opt-level = 3`, `lto = "fat"`, `mimalloc`), FFmpeg `9.0.1`

### High-Scale / Server Cluster Specs (20–40+ Channels, 100s of Agents)
- **VRAM:** 48 GB → **500 GB+ VRAM** (multi-GPU NVIDIA server, 4× H200 / 8× A100, or 512 GB Mac Studio cluster)
- **Serving:** `vLLM` Multi-LoRA hosting flagship open models (**GLM-5.2 / GLM-5.3**, **Qwen3-Coder-30B-A3B**, **Qwen3-VL-32B/72B**, **Qwen3.5-Omni**) with hot-swapped per-channel LoRA adapters (~60 MB each)
- **Deployment:** Run `cutloop --host 0.0.0.0 --port 8420` behind Cloudflare Tunnel / Nginx with password lock enabled, or deploy via `docker compose up -d`.

---

## Quickstart (Windows, Linux, macOS & Server)

### Option A: Prebuilt Native Binary (Recommended)
1. Download the binary for your OS from **GitHub Releases** (`cutloop-windows-x86_64.exe`, `cutloop-linux-x86_64`, or `cutloop-macos-arm64`).
2. Run `cutloop.exe` (or `./cutloop`). The **Setup Wizard** opens automatically.
3. Pick **Free Local AI** and press **Next** — CutLoop installs everything it needs by itself:
   **FFmpeg**, **yt-dlp**, **Ollama**, **Whisper speech-to-text** (whisper.cpp + model) and the **AI models matched to your RAM/VRAM** (e.g. `qwen3:14b` + `qwen2.5vl:7b` on a 12 GB GPU), with live progress. Optional: **Cloudflare Tunnel** for phone access.

**Headless servers:** `cutloop setup` shows what is missing; `cutloop setup --yes` installs it all unattended (add `--with-remote` for `cloudflared`).

**How the auto-installer stays safe:** downloads come only from each project's official GitHub releases, Hugging Face and the official Ollama package (`winget` on Windows / Homebrew on macOS when available); every file is **SHA-256 verified** (anything without a published checksum is refused); portable tools live in `CUTLOOP_HOME/tools/` with no admin rights; archives are extracted with zip-slip protection. CutLoop starts Ollama hidden in the background when needed and stops the copy it started when it exits. Linux has no prebuilt whisper.cpp — point `STT_BASE_URL` at a faster-whisper / whisper.cpp server for captions there.

### Option B: Build & Run via One-Command Script

**Windows (PowerShell):**
```powershell
.\scripts\install.ps1
```

**Linux & macOS:**
```bash
chmod +x scripts/install.sh
./scripts/install.sh
```

### Option C: 1-Command Linux Server Setup (128 GB RAM / Headless Server + Auto-Update)
Installs the prebuilt native Linux binary to `/opt/cutloop`, registers a `systemd` service (`Restart=always`), and turns on **unattended auto-updates**:
```bash
curl -fsSL https://raw.githubusercontent.com/solarr-hub/cutloop/main/scripts/install-server-linux.sh | bash
```
Or run manually / with Docker:
```bash
cp .env.example .env
# Lock the Studio with a password before exposing publicly:
cutloop set-password "YourStrongPassword"
# Run on all interfaces (behind Cloudflare Tunnel or Nginx HTTPS):
cutloop --host 0.0.0.0 --port 8420
# Or via Docker:
docker compose up -d --build
```

---

## Security Model
- **Passwordless local mode** (default) answers only requests addressed to `localhost` / IP literals and rejects cross-site `POST`s, so a malicious website cannot drive your Studio via DNS rebinding or hidden forms. Reaching it by hostname needs a password or `CUTLOOP_ALLOWED_HOSTS=my-pc.lan`.
- **Password mode** (`cutloop set-password`) adds PBKDF2-SHA256 login, `HttpOnly` + `SameSite=Lax` session cookies (`Secure` behind HTTPS), 5-attempt lockout and server-side **Revoke All Sessions**. Public Cloudflare tunnels refuse to start until a password is set; behind your own tunnel the lockout uses Cloudflare's real client IP.
- Remote media URLs are validated before reaching `yt-dlp`; JSON request bodies are capped at 2 MB (uploads keep `MAX_UPLOAD_MB`); one-time public media links die 2 minutes after first use.

## Built-In Auto-Updater (Zero-Hassle Server & Desktop Updates)
CutLoop checks GitHub Releases automatically and updates itself safely in-place:
- **In the Web Studio:** A **`⬆ Update vX.Y.Z`** badge appears in the top bar whenever a new release ships. Go to **Providers → Auto-Updater** to click **Update & Restart** or toggle **Unattended Auto-Update** (`AUTO_UPDATE=true`, ideal for headless servers — waits until `0` active renders are running before swapping and restarting!).
- **From the CLI (Windows / Linux / macOS):**
  ```bash
  cutloop check-update   # Check GitHub Releases
  cutloop update         # Download, verify SHA-256 + binary magic, swap atomically
  cutloop version        # Print current version & hardware encoder
  ```
- **Safety Guarantees:** Every update verifies the binary format (`MZ` / `ELF` / `Mach-O`) and `SHA256SUMS.txt` checksum, keeps a `.old` backup with automatic rollback on error, and never interrupts an active render job.

---

## Running Models on CPU + RAM Only (No GPU)
1. Install [Ollama](https://ollama.com) or [LM Studio](https://lmstudio.ai).
2. Pull a fast CPU-friendly model (e.g. `ollama pull qwen3:8b` or on 32–64 GB RAM `ollama pull qwen3:30b-a3b`, plus `ollama pull qwen2.5vl:7b`).
3. In CutLoop Studio → **Providers**, click the **Ollama** or **LM Studio** preset, enter your model name, and click **Save Providers**. CutLoop automatically uses CPU `libx264` rendering if no NVIDIA/VideoToolbox GPU is present.

---

## Local Fine-Tuning (Optional Unsloth DPO / LoRA)
Once a channel collects 15–50+ preference pairs in `vault/channels/<slug>/datasets/editor_dpo.jsonl`, train a custom per-channel LoRA adapter on your GPU:
```bash
pip install unsloth trl datasets
python training/unsloth_dpo.py --channel your-channel --base-model unsloth/Qwen3-14B-unsloth-bnb-4bit --export-gguf
```

## License
MIT License — see [LICENSE](LICENSE).
