---
scope: global
updated: 2026-12-01
tags: [global, rules, audio, visuals]
---
# Global Video Physics & Baseline Rules

These rules apply across all CutLoop channels unless overridden in a channel's `PROFILE.yaml`.

- **Format:** Vertical 9:16 (`1080x1920`), `60 fps` (or `30 fps` for lightweight faceless renders).
- **Audio Safety:** Normalize dialogue to `-14.0 LUFS` with true peak `<= -1.5 dBTP`. Never clip above `-0.5 dB`.
- **BGM Balance:** Background music should sit cleanly below voice (typically `-12 dB` to `-18 dB` below active speech).
- **Visual Sharpness:** Reject stock clips below `720p` or with low Laplacian sharpness scores before rendering.
- **0-3s Hook Rule:** Never open with dead air or static menus; fire visual motion + verbal hook immediately on frame 1.
- **Safe Zones:** Keep captions centered inside the mobile safe zone (`y = 1240..1380`) away from YouTube/TikTok/Reels right-hand buttons.
