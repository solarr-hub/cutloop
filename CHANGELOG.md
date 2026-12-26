# Changelog

All notable changes to **CutLoop** are documented in this file.

## [1.9.0] - not released yet

### Added
- **The clip wall** is the front page. Paste a stream, get the best moments as cards, tap Good or Bad.
- **Clips viewers made.** CutLoop finds the Twitch clips people made of a stream, places each one by its sound, and offers those first. It works for recordings and YouTube uploads too, once you type the Twitch name.
- **Clips I like.** Paste a link to a clip you wish you'd made. The AI on your PC reads it before judging new moments.
- **New channel**: five taps to a plan with a niche, names, first videos and settings that suit your PC. "Pick for me" on every question.
- **Numbers**: views, uploads and channels in one place, what to do next, and which habits go with more views. It stays quiet when luck could explain it.
- **Notes**: 48 starter notes on niches, formats, skills and platforms, plus your own. Plain files that open in Obsidian.
- **Study a niche** reads YouTube's public search and says how it looks.
- **Go online** puts the dashboard on your own domain through Cloudflare. It needs a CutLoop password first.
- **Terminal version**: `cutloop start`, `status`, `track`, `study`, `tell`, `notes`, `address` and `ui`.
- **Caption looks**: 16 to pick from, each playing on your own stream. Make your own, use your own fonts, share one as a small file.
- **Change a clip** without starting over: cross out words, fix spelling, another shape, zoom, progress bar, a name, or go back to an older version.
- **The face finder** frames the camera and the game by itself. Draw the box yourself if it's wrong. On Windows it uses the one built into Windows.
- **Search** everything that was said and clip it. **Make all** turns every Good into a clip in one tap.
- **Game mode** waits while a game is full screen. **Free up space** shows what's using the disk.
- **Posting calendar**, **voices**, **titles and first lines**, and a choice of **writing AI**.
- One-line installers for Windows, Windows Server, Mac, Linux, Linux servers and Proxmox. Each checks the download against its checksum.
- Builds for Linux on ARM and Macs with Intel.

### Changed
- **Guesses are called guesses.** When nobody clipped or replayed a stream, CutLoop looks for stretches that stay lively, and an AI that reads what was said nudges the order. On 20 streams it had never seen, 14.5% of these picks were moments viewers had clipped. The old way got 10.5% and luck gets 5.7%, so that's not clearly better than before.
- **The replay graph counts for real.** On YouTube, the parts viewers went back to now come before any guess. They used to be one hint among several, and on a real two-hour stream only two of ten picks used them. Now all ten do.
- **Fewer picks, honest reasons.** Ten a stream instead of 24. A card says who clipped it, or that it's a guess. "Suddenly loud" is gone.
- **YouTube links work again.** YouTube now makes downloaders run its own script. CutLoop fetches the small helper for that (Deno, from its official releases, checksum checked), also if you installed CutLoop before this version. If a download fails, it updates its downloader and tries once more.
- **Captions on a Mac.** Homebrew's usual FFmpeg can't draw them any more, so making a clip failed. CutLoop now installs and uses the full one, and notices when the FFmpeg you have can't do captions.
- **The listener is offered when it's missing.** CutLoop used to assume a speech server was running on your computer, so the Clips page never told you the listener wasn't installed. If you do run your own on port 8080, put its address in the settings.
- A stream that was being scanned when CutLoop closed no longer says "analyzing" forever.
- Twitch and YouTube downloads fetch several pieces at once, about 3.6 times faster on one real stream.
- **New AI picks.** One model now writes and looks, so there's one download, and each pick fits its computer. The old list had two names Ollama doesn't have, and a 9.3 GB model for 8 GB cards.
- **Lighter.** On one real clip with four cuts, making the video went from 2.5 GB of memory to 0.8 GB. Checking a finished 19 second clip takes about a third of the processor time it did. Long streams are listened to ten minutes at a time, helper programs run at low priority, and the AI leaves the graphics card 45 seconds after it's done.
- New installs keep everything in one folder (`%LOCALAPPDATA%\CutLoop`, `~/Library/Application Support/CutLoop` or `~/.local/share/cutloop`). If you already have CutLoop data next to the program or in the folder you start it from, it stays there.
- The Linux server installer sets a password. It used to put CutLoop on your network with no lock.
- CutLoop warns you when it's open to your network without a password.
- The old Studio moved to `/studio`.
- **Automatic posts follow your YouTube privacy setting.** It's private unless you change it.
- **No double posts.** Auto-schedule skips a clip that an account already has or may already have, and CutLoop never sends a post it couldn't mark as being sent.
- **Late posts wait for you.** If the PC was off for days, CutLoop asks for a new time instead of sending them all at once.
- **Upgrading from 1.8.0.** The installers find your old folder and keep using it.
- **Your own AI stays.** Setting up another channel no longer replaces a saved Claude, Gemini or other AI and its key.
- **Learning.** "Perfect" keeps a trim you made by hand, and a complaint about captions, pauses or music no longer counts against the moment.
- **Docker** keeps your own caption looks, fonts, music and AI models when you rebuild it. If you added files to an older container, copy them out before you rebuild.

## [1.8.0] - 2026-12-02

### Added
- **Video Style Presets ("Studio Packs") Gallery (`src/packs.rs`, `src/server_v1.rs`, `assets/web/`):**
  - Added a dedicated beginner-friendly **🎨 Video Styles** tab with 8 curated presets — **Stream & Gaming Clipper** (built-in), **Voiceover Explainer** (built-in), **Stickman Story Director** (`kaomei/stickman-video-director`, MIT), **3D Animated Story World** (`mromidev/claude-animated-shorts`, MIT), **What-If Science & Scenarios** (`iamal38/what-if-animation`, MIT), **Vox Collage & Code Explainers** (`hassancs91/claude-faceless-shorts-creator`, MIT), **Blocky "In This Town" 3D** (`playlikemen/roblox-reels-skill`, MIT), and **Blender 3D Simulation** (`mromidev/claude-blender-skills`, MIT).
  - Supports **1-Click Install** (`git clone --depth 1` + automatic `npm install` when needed into `<data_dir>/packs/<id>`), live runtime status badges (`FFmpeg`, `Git`, `Node.js`, `Blender`, `yt-dlp`), inline 1-sentence **Generate Video Blueprint** runner, and a **Custom GitHub Style Repo** importer (`POST /api/studio/packs/custom`) with strict HTTPS GitHub URL validation.
- **Guided Channel Setup & Quick-Connect (`src/vault.rs`, `src/server.rs`, `assets/web/`):**
  - Upgraded **📺 My Channels** so creators can save their **Channel Name**, **@Handle**, **What it's for (Niche / Audience)**, **What your channel does**, **Channel Info / Bio**, **Vibe / Tone**, **Default Video Style Preset**, and **Target Platforms**, edit any channel inline (`PUT /api/channels/{slug}`), and connect **YouTube**, **TikTok**, **Instagram**, or **Buffer** accounts directly from the Channels page.
- **Full Clips Auto-Clipper Menu (`src/harvester.rs`, `src/jobs.rs`, `src/server_v1.rs`, `assets/web/`):**
  - Redesigned **✂️ Clips (Auto-Clipper)** with a visual 3-step pipeline (**1. Auto-Download VODs → 2. Auto-Clip Best Moments → 3. Auto-Upload to Channel**), automatic latest-VOD resolution for YouTube/Twitch creator links, persistent per-channel **Hands-Free Creator Watchlist** (`GET/POST /api/clips/autopilot`), and 1-click end-to-end `vod_autopilot` execution (`POST /api/clips/autopilot/run`), while keeping the manual VOD picker intact below.

## [1.7.0] - 2026-12-01

### Added
- **Beginner-Friendly Simple Mode (Default) + 1-Click Power Mode Toggle (`assets/web/index.html`, `styles.css`, `app.js`, `studio_v1.js`):**
  - CutLoop now launches in calm, jargon-free **Simple Mode** showing only the 6 everyday tabs (**Home**, **Find & Cut Clips**, **Review & Fix**, **My Channels**, **Post & Schedule**, **Settings**), with a 1-click **⚡ Power Mode** switch in the sidebar to reveal all 13 advanced tools (Taste Vault, Swarm & Agents, Red-Pin Board, ComfyUI AI Gen, Workflows, DPO & LoRA, Phone Remote, Cluster Telemetry).
  - Added a 3-card **Welcome Home Quick-Start Hero** (*Try a 10-Second Sample*, *Paste a YouTube/Stream Link*, *Review & Fix My Clips*) and friendly human status pills in the top bar (full technical model/encoder names shown on hover).
- **Zero-Jargon Setup Wizard & Calm 3-Card AI Settings (`src/onboarding.rs`, `assets/web/index.html`, `studio_v1.js`):**
  - Automatically detects whether Antigravity CLI (`agy`) is installed (`dependencies.agy_installed`) and selects the easiest zero-friction option first (Antigravity Instant or Free Built-In AI 1-click auto-setup).
  - Hides the local auto-installer box when Antigravity or Cloud AI is chosen so users are never confused by unnecessary downloads, and tucks all advanced technical fields (Base URLs, Model IDs, Whisper paths, OpenPipe, Redis, Webhooks) inside clean collapsible **Advanced Settings** drawers.

## [1.6.0] - 2026-12-01

### Added
- **Native Antigravity CLI (`agy`) Integration — Opus 5.5 + Gemini 4 Neon (`src/router.rs`, `src/onboarding.rs`):**
  - CutLoop now natively runs **Claude Opus 5.5** (`claude-opus-5-5-medium` / `claude-opus-5-5-high` / `opus-5.5`) for editing/scripts/titles and **Gemini 4 Neon** (`gemini-4-neon-medium` / `gemini-4-neon-high` / `gemini-4-neon`) for full **multimodal video + audio VL Eyes QA** directly through your signed-in Antigravity CLI (`antigravity://local`) — zero API keys and zero GPU VRAM required.
  - Added automatic `agy` binary discovery (`AGY_EXECUTABLE`, `~/.local/bin/agy`, `PATH`), model alias normalization (`opus-5.5` → `claude-opus-5-5-medium`, `gemini-4-neon` → `gemini-4-neon-medium`), live `agy models` connection probing, and native rendered MP4 inspection via Gemini 4 Neon.
- **Native Anthropic Claude & Google Gemini Direct HTTP APIs (`src/router.rs`, `src/onboarding.rs`):**
  - Added native **Anthropic Messages API (`/v1/messages`)** support (`x-api-key`, `anthropic-version: 2023-06-01`, top-level `system` prompt, consecutive same-role turn merging, native base64 vision `image` blocks, and `/v1/models` connection probing) alongside **Google Gemini Direct** (`https://generativelanguage.googleapis.com/v1beta/openai`) and **OpenRouter** presets.
  - Preserved **100% Free Local Models** (Ollama / `llama.cpp` / LM Studio / vLLM + 1-click Auto-Installer) right alongside as an instant 1-click option.
- **Separate VL Eyes Provider & Key Controls (`assets/web/index.html`, `assets/web/app.js`, `assets/web/studio_v1.js`):**
  - Added dedicated **VL Eyes Provider**, **VL Eyes Base URL**, **VL Eyes API Key**, and **👁️ Test VL Eyes Connection** buttons so Editor and Vision models run cleanly side-by-side.

### Fixed
- **Instant Model Health Telemetry Refresh (`src/telemetry.rs`, `src/server.rs`):** Saving provider credentials immediately invalidates the 15s model health cache, matches Gemini's `models/` prefix, and resolves Antigravity model aliases cleanly.
- **Saved API Key Testing (`src/server.rs`):** `POST /api/providers/test` now falls back to saved `EDITOR_API_KEY` or `VISION_API_KEY` when testing from Settings without re-entering secrets.
- **Settings Password Toast (`assets/web/app.js`):** Kept the active session signed in without an unnecessary reload after setting a Studio password.

## [1.5.1] - 2026-12-01

### Fixed
- **Renders now actually hit the loudness target:** single-pass `loudnorm` left short, peaky speech 3–7 LU too quiet (a −14 LUFS plan typically came out at −17.5 to −21 LUFS). Every vod_clip and faceless render is now measured with EBU R128 after encoding and, if it misses the plan's `target_lufs` by more than ±0.5 LU or its true peak exceeds `true_peak_db`, its audio is corrected with a measured gain into a 4× oversampled true-peak limiter (video stream-copied, no re-encode). A bracketed gain search converges in 1–3 short audio passes; the encoded true peak is checked too, so AAC overshoot can't push it past the ceiling. Real TTS speech: −17.6 → −14.4 LUFS at −1.7 dBTP.
- Render reports (`vl_report.render.loudness`) now show the measured loudness before and after, true peak and passes used. Silent renders are left untouched, and if correction fails the original render is kept.

## [1.5.0] - 2026-12-01

### Added
- **One-click auto-installer (`src/installer.rs`):** the Setup Wizard now installs everything CutLoop needs — **FFmpeg**, **yt-dlp**, **Ollama**, **Whisper** speech-to-text (whisper.cpp + `ggml-base` model) and the **hardware-matched Ollama models** (with automatic fallbacks if a model name is unavailable) — plus optional **cloudflared**. Choosing **Free Local AI** and pressing **Next** starts it automatically with live progress, then continues to the connection test.
  - Official sources only, **SHA-256 verified** downloads (release checksum files or GitHub asset digests; unverifiable files refused), no admin rights (`CUTLOOP_HOME/tools/`), `winget` / Homebrew used for Ollama when available, zip-slip-safe extraction, disk-space check before pulling models.
  - CutLoop starts Ollama hidden when the Studio is configured for local AI (also after a reboot) and stops the copy it started on exit.
  - New API: `GET /api/setup/components`, `POST /api/setup/install` (one install job at a time). New CLI: `cutloop setup [--yes] [--with-remote]`.

### Fixed
- **Real local AI actually reaches the models:** with Ollama, CutLoop now uses Ollama's native chat API with an **8K context window** (`OLLAMA_NUM_CTX`, default 8192), JSON mode and hidden "thinking" disabled for structured replies. Previously VL Eyes' 4 frames + probes exceeded Ollama's 4096-token default and silently fell back to probe-only scoring.
- **Whisper captions:** the installer and config prefer `whisper-cli` over whisper.cpp's deprecated `main` stub (which transcribes nothing); existing setups pointing at the stub are repaired automatically.
- **No more flashing console windows:** every subprocess (FFmpeg, ffprobe, `nvidia-smi` telemetry, yt-dlp, Ollama…) now launches with `CREATE_NO_WINDOW`, so the double-click Windows desktop app no longer pops up black terminal windows during renders and telemetry polling.

## [1.4.1] - 2026-12-01

### Security
- **Fixed `yt-dlp` option injection (remote code execution):** Reference Short and VOD Harvester URLs are now validated (`http(s)://` with a real host, no whitespace / control characters) and passed after a `--` end-of-options separator, so a "URL" like `--exec=...` can never run commands. Validation also runs inside the jobs, covering agent-proposed URLs.
- **DNS-rebinding & CSRF protection in passwordless mode:** requests whose `Host` is not `localhost`, an IP literal, `PUBLIC_BASE_URL`, the active tunnel or `CUTLOOP_ALLOWED_HOSTS` get `403`, and state-changing requests with a foreign or `null` `Origin` are refused (blocks hidden cross-site form uploads).
- **Request body limits:** JSON routes are capped at 2 MB (`413 Payload Too Large`); only the six multipart upload routes keep the large `MAX_UPLOAD_MB` limit, so oversized JSON can no longer be buffered into RAM.
- **One-time media links are really single-use:** `/public/once/{token}` is claimed atomically on first fetch, tolerates platform fetcher retries for 120 s, then dies; revoked or expired links never pass.
- **Tunnel-aware login lockout:** behind the built-in Cloudflare tunnel, lockouts use Cloudflare's client IP, so one internet attacker can no longer lock the owner out.

### Fixed
- **Mobile navigation:** phones hid 7 of 13 Studio sections (Swarm & Agents, Red-Pin Board, AI Gen, Workflows, Auto-Post, DPO, Phone Remote). A new **☰ More** sheet in the bottom bar makes every section reachable.
- Setup Wizard no longer shows a stale "rendering…" message after the demo finishes.

### Added
- `CUTLOOP_ALLOWED_HOSTS` setting and a **Security Model** section in the README; regression tests for every fix (URL validation, host / origin guard, body limits, single-use tokens).

## [1.4.0] - 2026-12-01

### Added
- **Real Native Desktop App Window (`src/desktop.rs`, `tao` + `wry` WebView2/WKWebView):**
  - Double-clicking `cutloop.exe` on Windows (or `cutloop` on macOS) now opens a genuine standalone **1420×880 dark native desktop application window** (`CutLoop Studio`) with zero black console window, zero browser address bar, and graceful server shutdown when the window closes.
  - Headless `--server` / `--headless` / `--no-browser` modes and Linux server deployments remain 100% zero-GUI-dependency.
- **Redesigned 3-Step Setup Wizard & Pro Studio UI (`assets/web/index.html`, `assets/web/sexy.css`, `assets/web/studio_v1.js`):**
  - Replaced the single-page form wall with a crisp **3-Step Guided Setup Wizard** (`1. Hardware & Mode` → `2. Connect & Test AI` → `3. Launch Studio`) featuring 3 clear mode picks (Free Local AI, Free Cloud OpenRouter, All 8 Hardware Presets), live **🧪 Test AI Connection**, **⬇ Pull Model via Ollama**, live Studio Password validation, and working **🎬 Save & Render 30s Demo Short** that opens straight into Clip Review.
  - Fixed sidebar overflow cutoff on laptops (`overflow-y: auto` with grouped `Studio / AI Factory / Auto-Post & Growth / System` sections and custom dark scrollbars).

### Fixed
- **Setup Wizard Password Lockout Bug (`src/server.rs`):** `POST /api/auth/set-password` now immediately issues a valid `HttpOnly` session cookie so setting a password during Setup or Settings never triggers an immediate `401 Unauthorized` lockout.
- **Setup Wizard Demo & Empty POST Bodies (`assets/web/studio_v1.js`):** Fixed `api()` to send valid `{}` JSON bodies on empty `POST`/`PUT` calls and persisted `Skip Setup` cleanly so the wizard never nags on reload.

## [1.3.1] - 2026-12-01

### Fixed
- **Broad Linux Compatibility (`ubuntu-22.04` / GLIBC 2.35+):** Built official `cutloop-linux-x86_64` release binaries on `ubuntu-22.04` so Ubuntu 22.04 LTS, Debian 12+, and Ubuntu 24.04+ servers run out-of-the-box with `AUTO_UPDATE=true`.

## [1.3.0] - 2026-12-01

### Added
- **Auto-Adaptive Dual-Mode Swarm Scheduler (`src/swarm_scheduler.rs`, schema `v7`):**
  - Supports **Channel-Parallel Mode** (1 agent pipeline per queued clip across channels for max Shorts/hour), **Clip-Swarm Mode** (up to 10 agents concurrently editing slices of 1 clip), and **Auto-Adaptive Mode** (switches to Channel-Parallel at queue depth ≥ 5, or pools idle agents into Clip-Swarm when queue depth is 1–2 or a clip is flagged `urgent` / `live_stream_drop`).
- **3-Stage Map-Reduce Pipeline (Zero "Frankenstein Cuts"):**
  - **Stage 1 (Global Director Pass):** Locks a shared `EditBlueprint` in SQLite (global `.ass` preset, global BGM track + `-14 LUFS` ducking target, framing preset, `Setup -> Escalation -> Payoff` arc) and partitions clips strictly at natural Whisper sentence/silence boundaries with a clamped **1.5-second read-only context overlap**.
  - **Stage 2 (Parallel Slice Swarm & Live 10-Cursor Timeline, `src/collab_timeline.rs`, `src/motion.rs`, `src/captions_ass.rs`):** Exclusive `[start_ms..end_ms]` region leases via `TimelineLockManager`, concurrent transcript surgery, 0-VRAM Kalman motion cropping, slice-clamped kinetic `.ass` captions, live 10-color `AgentCursorEvent` SSE broadcasts, and fault-tolerant peer slice reassignment on failure/timeout.
  - **Stage 3 (Global Stitcher & Master Pass):** Chronological continuity validation, `30ms` `acrossfade=d=0.03:c1=tri:c2=tri` audio seam joins, single continuous sidechain-ducked BGM (`-14 LUFS`), `0.35s` Viral Loop Ending, unified `.ass` merge, and 6D VL Quality Critic evaluation.
- **Shared-Weights Multi-Slot KV Concurrency (`src/providers.rs`):**
  - Single-weight multi-slot KV routing for `llama.cpp` (`--parallel` + `--cont-batching`), `vLLM` (continuous batching + optional per-channel LoRA adapters via `VLLM_CHANNEL_LORA_MAP`), and `Ollama` (`OLLAMA_NUM_PARALLEL`), with `MAX_KV_SLOTS` enforcement and hardware-aware safe slot recommendations in `GET /api/onboarding/hardware` (capping 8–12 GB GPUs while unlocking 8–10 parallel 30B slots on 48 GB Dual Tesla P40 and 128 GB+ RAM rigs).
- **Web Studio Controls:** Execution Mode (`Auto` / `Channel-Parallel` / `Clip-Swarm`) toggle, Max Swarm Agents per Clip (1–10) slider, Shared-Weights KV slot badge & launch command card, and live 10-cursor Swarm Slice Partition Bar.
- **First-Class Buffer Support (`src/publisher.rs`, `src/browser_publisher.rs`, `src/workflows.rs`):**
  - Full **Buffer GraphQL API (`https://api.buffer.com/graphql`)** integration (`createPost` with `customScheduled` / `addToQueue`, video + thumbnail assets, YouTube Shorts & Instagram Reels metadata, active HTTPS tunnel `/public/once/{token}` media URLs) with automatic legacy REST v1 fallback.
  - **1-Click Buffer Channel Sync** (`POST /api/social/buffer/sync`, `GET /api/social/buffer/channels`) importing all connected Buffer channels directly into CutLoop's encrypted Social Accounts, plus native `"buffer"` driver support in the Durable Workflow fallback chain (`chrome_cdp → buffer → zernio → official_api → mobile_pack`).

## [1.2.0] - 2026-12-01

### Added
- **AI Graph & Analytics Title Advisor (`src/board.rs`):**
  - Inspects live Views, Stayed-to-Watch %, AVD trends, approval curves, and top/bottom clip titles to produce concrete `Before → After` title rewrites + new title formulas with 1-click **Apply to Taste Vault & Title Maker**.
- **Shared Agent Message Board & Detective "Red Pin & Red String" Evidence Board (`src/board.rs`, `assets/web/studio_v1.js`, `assets/web/sexy.css`):**
  - Interactive dark-cork HTML5 Canvas board with shiny 3D red pushpins, curved glowing crimson yarn strings, drag-to-move pin persistence, click-to-tie red strings, and 1-click auto-sync of clips & analytics.
  - Shared `@mention` Agent Message Board (`@title_maker`, `@niche_finder`, `@graph_advisor`, `@all`) with live agent replies.
- **ComfyUI Realistic AI Image & Video Generator (`src/comfy.rs`):**
  - Pure-Rust client for local/remote ComfyUI (`http://127.0.0.1:8188`) with 9:16 workflows for **Flux.1-Schnell/Dev**, **SDXL/RealVisXL**, **LTX-Video**, **Wan 2.1/2.2**, and **HunyuanVideo GGUF** plus custom workflow JSON injection & OpenAI-compatible image fallback — saving directly into `assets_library/broll/`.
- **18 Researched Popular & High-RPM Niche Presets (`src/comfy.rs`):**
  - Tier 1 High-RPM (Personal Finance, AI & Tech Tools, Business Case Studies), Tier 2 Viral Scale Monsters (3D Body Science/Skeleton, Dark Psychology, Historical What-If), plus Car Engineering, Drag/F1/Track, Gaming VODs, True Crime, Space & Deep Ocean, Aviation/Military Tech, Mega-Engineering, Survival, Sports Stats, Fitness/Biohacking, Satisfying Restorations, and Stoicism — 1-click creates the channel vault, hook formulas, ComfyUI visual style, and `SKILL.md`.
- **Comprehensive Defensive Security & High-Concurrency Stress Test Suite (`tests/security_and_stress.rs`):**
  - Automated checks for path traversal, SQL injection, FTS5 query fuzzing, malformed JSON/headers, HTTP Range abuse, password/session-epoch revocation, remote tunnel security gate, and 120+ concurrent request bursts.

## [1.1.0] - 2026-12-01

### Added
- **Pure-Rust Durable Workflow Engine (`src/workflows.rs`, schema `v5`):**
  - SQLite-checkpointed pipeline (`HookGate → TitleTagAgent → SafeZoneCheck → DedupeCheck → SchedulePost → MetricsSync24h`) that resumes cleanly after crashes, reboots, or auto-updates without double-posting.
  - Per-account sliding-window rate limiter (20 min min spacing + ±7 min jitter + daily cap) and SHA-256 `published_hashes` deduplication guard.
- **Multi-Driver Auto-Scheduler (`src/browser_publisher.rs`):**
  - **Driver 1 (Dedicated Chrome/Edge CDP):** Isolated profile (`data/chrome-profile/`), 1-click **"Open Studio Browser to Log In"** for YouTube Studio, Meta Business Suite/IG Reels, and TikTok Studio Web, headed-minimized `kill_on_drop(true)` execution, resilient ARIA/DOM selectors, diagnostic PNG screenshot on login/2FA walls, and safe `--dry-run` mode.
  - **Driver 2 (Zernio API)**, **Driver 3 (Direct Official APIs)** (YouTube native `status.publishAt`, IG Reels single-use revocable `/public/once/{token}` URL over active tunnel, TikTok `SELF_ONLY` safe draft notice), and **Driver 4 (Mobile PWA 1-Tap Ready-to-Post Export Pack)** with automatic fallback routing.
- **Next-10 Power Features (`src/nextgen.rs`):**
  - Multi-Language Auto-Dubbing (Spanish, Portuguese, French, Hindi, German, Japanese), Live Stream Clipper Monitor (hype spike detection), Competitor Outlier Radar (3×–10× views multiplier), Pure-Rust Beat/BPM Onset Detector & Kinetic Motion Callouts, Per-Channel AI Voice & Avatar Studio, Automated Comment Reply Agent, Cross-Channel 64-bit Perceptual Video Fingerprint Deduplication, One-Click Model Benchmarking Arena (`tok/s` + JSON validity), Smart Sponsor/Affiliate/CTA Rotator (never repeats twice in a row), and One-Tap Mobile Voice Critique.
- **Part A Deep Hardening:**
  - Server-side SQLite `session_epoch` revocation (immediately invalidating all active remote/phone cookies), real piecewise-linear time-varying motion-tracked 9:16 crop trajectory, persistent `clip_ratings` + `critic_sft.jsonl`, automatic `h264_nvenc` → `libx264` fallback on NVENC session limits/legacy GPUs, Pascal `sm_61` (`Tesla P40`) routing hints, and redacted quick-tunnel logging.

## [1.0.0] - 2026-12-01

### Added
- **Multi-Agent Studio & Hermes/OpenClaw Pure-Rust Engine (`src/agents.rs`, `src/scheduler.rs`):**
  - 8 specialized agent roles: **Niche Finder**, **Clip Harvester & Scriptwriter**, **Video Editor**, **VL Quality Critic**, **Title Maker**, **Description & Hashtag Maker**, **Thumbnail/Hook Picker**, and **Vault Memory Curator**.
  - 3 configurable Team Presets (**Solo Creator**, **Growth Squad**, **Media Factory**) with custom Agent Count, Target Channel Count, Concurrent Workers, and Per-Role Model Overrides.
  - Editable Markdown `vault/agents/<role>/SOUL.md` & bounded `MEMORY.md` personas, self-improving procedural `vault/skills/<slug>/SKILL.md` library, SQLite `FTS5` cross-session memory recall, autonomous heartbeat/cron scheduler, and Discord/Telegram remote review card notifications.
- **Unlimited Multi-Account Auto-Posting & Max Stat Tracking (`src/publisher.rs`, `src/db.rs`):**
  - Encrypted per-channel OAuth2 account storage in SQLite supporting **unlimited YouTube Shorts (Data API v3), TikTok (Content Posting API v2), Instagram Reels (Meta Graph API), Webhook, Buffer, and n8n/Zapier accounts**.
  - Auto-Post Schedule Calendar with natural spacing/jitter, automatic token refresh, exponential retry backoff, and daily rate-limit protection.
  - Real Audience Performance Feedback Loop tracking Views, Stayed-to-Watch %, Avg View Duration, Likes, and Shares — automatically feeding wins/misses into the Taste Vault and calibrating the AI Critic.
- **6-Dimension Self-Learning AI Rating & Viral Production Engine (`src/production.rs`):**
  - Self-learning 6D Viral Readiness scorecard rating **The 3 Hooks (Visual 0–3s + Audio + Spoken)**, **Thumbnail**, **Title CTR**, **Description/SEO**, **Video Execution**, and **Playlist/Series Fit** (`0–100` + S/A/B/C grade + AI coaching tip).
  - Pure-Rust motion-tracked 9:16 Auto-Reframe, Platform UI Safe-Zone Guard & Pre-Flight Compliance Check, local + Pexels/Pixabay B-Roll & Ken Burns engine, and multi-voice local TTS (`Kokoro-82M`, `Piper`, `F5-TTS`, `Chatterbox`, `ElevenLabs` + `-14 LUFS`).
- **Guided Hardware-Aware Onboarding Wizard & Model Picker (`src/onboarding.rs`):**
  - Live CPU/RAM/GPU/VRAM/Encoder/Dependency scan recommending ideal models across **8 hardware tiers**: OpenRouter Cloud (zero GPU), CPU 16 GB, CPU 32–64 GB, **CPU 128 GB+ Server**, **Budget/Legacy High-VRAM GPU (NVIDIA Tesla P40 24 GB / P100 / GTX 1080 / RTX 3060 with `llama.cpp` max-token/ctx/ngl tuning)**, 8–12 GB GPU, 16–24 GB GPU, and 48–500 GB VRAM Clusters.
  - 1-click Ollama model pull + **30-Second Interactive Sandbox Demo**.
- **Cluster Worker Mode, Cloud Storage Sync, Brain Packs & Diagnostics (`src/cluster.rs`):**
  - `cutloop worker --hub <url> --token <key>` multi-node cluster heartbeats, Automated DPO/LoRA Eval Gate, **Cloud Storage Linking (Google Drive, Microsoft OneDrive, Dropbox, S3/R2, Desktop Sync Folder)**, 1-click Channel Brain `.zip` Export/Import, starter Niche Packs, and Sanitized Diagnostics Export.
- **Native Desktop App Mode & Remote Phone Access Outside Wi-Fi (`src/remote.rs`, `assets/web/sw.js`, `assets/web/sexy.css`, `assets/web/studio_v1.js`):**
  - `cutloop --desktop` chromeless desktop app window + Windows Desktop shortcut installer option.
  - 1-click Cloudflare Quick/Named Tunnel & Tailscale phone access with mandatory PBKDF2 password gate, **Revoke All Sessions**, pure-Rust scannable **SVG QR Code**, root-scoped mobile PWA service worker (`/sw.js`), and obsidian glassmorphic UI polish + optional donation link.

## [0.2.0] - 2026-12-01

### Added
- **Built-In Native Rust Auto-Updater (`src/updater.rs`):**
  - Automatic background GitHub Releases checker (`UPDATE_CHECK_ENABLED`, configurable `UPDATE_CHECK_INTERVAL_MIN`, configurable `UPDATE_REPO`).
  - Unattended Server Auto-Update mode (`AUTO_UPDATE=true`) that waits until `0` active render jobs are running, downloads the matching platform binary (`cutloop-windows-x86_64.exe`, `cutloop-linux-x86_64`, `cutloop-macos-arm64`), verifies binary magic headers + `SHA256SUMS.txt` checksum, atomically swaps the executable with rollback safety, and performs a graceful shutdown + restart (`CUTLOOP_SUPERVISED=1` for `systemd`/Docker, or direct self-respawn standalone).
  - CLI subcommands: `cutloop version`, `cutloop check-update`, `cutloop update [--force]`.
  - API routes: `GET /api/update/status`, `POST /api/update/check`, `POST /api/update/apply`.
- **Web Studio Auto-Updater UI & 128 GB RAM CPU Preset (`assets/web/index.html`, `assets/web/app.js`):**
  - Live `⬆ Update Available` topbar badge, version tag, dedicated **Auto-Updater** control card with **Check Now**, **Update & Restart** (with automatic reconnect/reload), and **Unattended Auto-Update** toggle.
  - Added **128GB RAM CPU** quick preset (`qwen3:30b-a3b` MoE + `qwen2.5vl:7b` on Ollama).
- **1-Command Linux Server Installer (`scripts/install-server-linux.sh`):**
  - Downloads prebuilt `cutloop-linux-x86_64`, writes server `.env` with `AUTO_UPDATE=true`, and installs a `cutloop.service` `systemd` unit with `Restart=always` and `CUTLOOP_SUPERVISED=1`.
- **CI Release Checksums (`.github/workflows/release.yml`):**
  - Automatically generates and publishes `SHA256SUMS.txt` alongside all Windows, Linux, and macOS release binaries.

## [0.1.0] - 2026-12-01

### Added
- **100% Native Rust Core & Single-Binary Architecture (`src/`, `Cargo.toml`):**
  - Compiled with max-speed release profile (`opt-level = 3`, `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = "symbols"`) and `mimalloc` global allocator.
  - Embeds the entire Desktop-First + Mobile PWA Web Studio (`assets/web/`) directly inside `cutloop.exe` / `cutloop` via `rust-embed` (zero runtime Python/Node dependencies).
- **Hardened Server Auth (`src/auth.rs`):**
  - Optional PBKDF2-HMAC-SHA256 (200k rounds) password lock, `HttpOnly` HMAC-SHA256 session cookies, 5-attempt per-IP brute-force lockout, and Cloudflare/Nginx `X-Forwarded-Proto` support.
- **Bundled SQLite WAL Store (`src/db.rs`):**
  - Zero-config embedded SQLite (`rusqlite` bundled) tracking clips, versions, feedback history, and live agent jobs.
- **Universal OpenAI-Compatible Router & Multimodal Eyes (`src/router.rs`):**
  - Supports Ollama, LM Studio, vLLM Multi-LoRA (GLM-5.2/5.3, Qwen3-Coder-30B-A3B, DeepSeek), OpenPipe logging/inference, CPU+RAM `llama.cpp`, local VL/Omni Eyes (`Qwen2.5-Omni`, `Qwen3-VL`), and optional Frontier Teacher escalation.
- **Obsidian-Compatible Taste Vault (`src/vault.rs`):**
  - Plain-Markdown per-channel vaults (`PROFILE.yaml`, `RULES_COMPILED.md`, `references/`, `mistakes/`, `patterns/`, `episodes/`, `datasets/`) with `[[wikilinks]]`, YAML frontmatter, interactive Knowledge Graph builder, search, and rule consolidation.
- **Pure-Rust 0-VRAM Signal Probes (`src/probes.rs`):**
  - Native Rust 2D Laplacian sharpness analyzer (`image` crate) + FFmpeg LUFS/peak loudness, dead-air silence ratio, and scene-cut cadence (`cuts/min`).
- **Unified Plugin Renderer (`src/renderer.rs`):**
  - Cross-platform hardware encoder auto-detection (`h264_nvenc`, macOS `h264_videotoolbox`, CPU `libx264`).
  - `vod_clip` plugin (`split_facecam`, `full_facecam`, `full_action` per-cut layouts) and `faceless_explainer` beat-sheet plugin.
- **Reference Short Style Cloner & Closed-Loop DPO Learning (`src/learning.rs`):**
  - Clone editing DNA from any YouTube/TikTok/IG Shorts URL or MP4 upload straight into the Taste Vault & channel profile.
  - Closed-loop Student → Probes + Local VL Eyes (up to 2× free local retries) → Human Critique → optional Teacher Distillation → TRL/Unsloth `editor_dpo.jsonl`, `critic_sft.jsonl`, and `openpipe_sft.jsonl`.
- **Server & Cross-Platform Release Tooling:**
  - `Dockerfile` + `docker-compose.yml`, `.github/workflows/release.yml` (automated Windows `.exe`, Linux, and macOS release builds), `scripts/install.ps1`, `scripts/install.sh`, and optional `training/unsloth_dpo.py` LoRA trainer.
  - Full Minimum (CPU+RAM), Recommended, Tested Reference Machine, and 500 GB VRAM Cluster specs documented in `README.md`.
