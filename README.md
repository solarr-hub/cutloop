# CutLoop

**100% Open-Source, Native Rust Multi-Channel AI Video Studio** that teaches local LLMs and multimodal Vision-Language models how to edit great short-form videos from your feedback and reference Shorts.

Built in **Rust** (`opt-level = 3`, fat LTO, `mimalloc`, `tokio` + `axum`, bundled SQLite, embedded Web Studio PWA via `rust-embed`) so the entire backend + web dashboard compiles into **one standalone native executable** (`cutloop.exe` on Windows, `cutloop` on Linux & macOS) with **zero Python or Node.js required at runtime**.

---

## Key Features

- **100% Free-First Local Execution (\$0 API Fees):** Works out of the box with **Ollama**, **LM Studio**, or **`llama.cpp`** — runs on a single consumer GPU **or 100% on CPU + System RAM**!
- **Scales to 100s of Agents & 500 GB VRAM Clusters:** Universal OpenAI-compatible router supports **Ollama**, **LM Studio**, **vLLM Multi-LoRA** (including future large models like **GLM-5.2 / GLM-5.3**, **Qwen3-Coder-30B-A3B**, **Qwen2.5-Omni / Qwen3-VL**), **OpenPipe**, optional **ElevenLabs** TTS, and optional Frontier Teacher escalation.
- **Reference Short Style Cloner:** Send CutLoop any YouTube Shorts / TikTok / Instagram Reels URL or `.mp4` — it dissects cut cadence (`cuts/min`), audio loudness, sharpness, and visual style, saves a linked note in the Taste Vault, and updates the channel's DNA so your local model imitates its style.
- **Obsidian-Compatible Taste Vault (`vault/`):** Every channel stores isolated plain-Markdown memory with YAML frontmatter and `[[wikilinks]]`. Browse and edit the interactive **Knowledge Graph** right inside CutLoop Studio — or open `vault/` directly inside Obsidian.
- **Unified Plugin Renderer + Pure-Rust 0-VRAM Signal Probes:**
  - `vod_clip` plugin: per-cut `split_facecam`, `full_facecam`, and `full_action` layouts (gaming, car clips, F1/drag, podcasts).
  - `faceless_explainer` plugin: beat-sheet vertical explainers (engineering, documentaries, how-things-work).
  - Deterministic FFmpeg + pure-Rust Laplacian sharpness probes give small 7B–30B models ground-truth LUFS, peak dB, dead-air, cut-rate, and blur metrics.
- **Closed-Loop Self-Learning & DPO/LoRA Export:** Local Student edits → 0-VRAM Probes + Local VL Eyes auto-retry up to 2× locally → Human reviews in Studio → On reject, applies fix (with optional Frontier Teacher distillation on 2nd reject) and logs TRL/Unsloth **`editor_dpo.jsonl`**, **`critic_sft.jsonl`**, and **`openpipe_sft.jsonl`**.
- **Built-In Auto-Updater (GitHub Releases + SHA-256 Verification):** Checks GitHub Releases automatically, verifies `SHA256SUMS.txt` + executable headers, swaps the binary atomically with rollback protection, and restarts cleanly when idle (1-click in the Web Studio, `cutloop update` via CLI, or 100% unattended via `AUTO_UPDATE=true` on servers!).
- **Server-Ready & Password-Protected:** PBKDF2-SHA256 salted password lock, `HttpOnly` HMAC cookies, 5-attempt IP lockout, HTTP `206` Range video streaming, 1-command Linux `systemd` server installer, `Dockerfile` + `docker-compose.yml`, and Cloudflare Tunnel / Nginx `X-Forwarded-Proto` support.

---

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
2. Make sure **FFmpeg** is installed on your PATH.
3. Run `cutloop.exe` (or `./cutloop`) and open **`http://127.0.0.1:8420`**.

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
