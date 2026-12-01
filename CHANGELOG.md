# Changelog

All notable changes to **CutLoop** are documented in this file.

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
