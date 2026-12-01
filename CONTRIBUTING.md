# Contributing to CutLoop

Contributions are welcome!

## Adding a Renderer Plugin
1. Create a subclass of `RendererPlugin` in `engine/plugins/your_plugin.py` implementing `default_plan()` and `render()`.
2. Register it in `engine/registry.py`.
3. Add a unit test verifying JSON plan validation and output MP4 probing.

## Privacy & Security Rules
- Never commit `.env`, API keys, personal media files, or user `vault/channels/*` data (only `vault/channels/_template/` belongs in Git).
- Keep all external model calls routed through `core/router/` so local-first compatibility is preserved.
