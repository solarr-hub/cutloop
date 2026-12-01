# Changelog

All notable changes to **CutLoop** are documented in this file.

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
