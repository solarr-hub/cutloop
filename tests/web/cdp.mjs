// Drives a real browser over its own debugging port. Always headless and muted, with a new profile each time.
import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import os from "node:os";

/** CUTLOOP_BROWSER, or the first Edge, Chrome or Chromium in the usual places. */
export function findBrowser() {
  if (process.env.CUTLOOP_BROWSER) return process.env.CUTLOOP_BROWSER;
  const at = [];
  if (process.platform === "win32") {
    for (const root of [process.env["ProgramFiles(x86)"], process.env.ProgramFiles, process.env.LOCALAPPDATA].filter(Boolean)) {
      at.push(path.join(root, "Microsoft/Edge/Application/msedge.exe"), path.join(root, "Google/Chrome/Application/chrome.exe"), path.join(root, "Chromium/Application/chrome.exe"));
      const core = path.join(root, "Microsoft/EdgeCore");
      if (fs.existsSync(core)) for (const v of fs.readdirSync(core)) at.push(path.join(core, v, "msedge.exe"));
    }
  } else if (process.platform === "darwin") {
    at.push("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome", "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge", "/Applications/Chromium.app/Contents/MacOS/Chromium");
  } else {
    for (const dir of (process.env.PATH || "").split(":")) for (const n of ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "microsoft-edge"]) at.push(path.join(dir, n));
  }
  return at.find((p) => fs.existsSync(p));
}

export const sleep = (ms) => new Promise((k) => setTimeout(k, ms));
export async function browser(exe) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "cutloop-web-"));
  const p = spawn(exe, ["--headless=new", "--mute-audio", `--user-data-dir=${dir}`, "--remote-debugging-port=0", "--no-first-run", "--no-default-browser-check", "--disable-sync", "--disable-extensions", "--disable-background-networking", "--disable-component-update", "--autoplay-policy=no-user-gesture-required", "about:blank"], { stdio: ["ignore", "ignore", "pipe"] });
  const url = await new Promise((k, x) => { let b = ""; p.stderr.on("data", (d) => { b += d; const m = /ws:\/\/\S+/.exec(b); if (m) k(m[0]); }); p.on("exit", (c) => x(new Error("browser left " + c + b))); setTimeout(() => x(new Error("no browser " + b)), 30000); });
  const ws = new WebSocket(url); await new Promise((k) => { ws.onopen = k; });
  let n = 0; const wait = new Map(), subs = new Set();
  ws.onmessage = (e) => { const m = JSON.parse(e.data); if (m.id) { const w = wait.get(m.id); wait.delete(m.id); m.error ? w[1](new Error(JSON.stringify(m.error))) : w[0](m.result); } else for (const f of subs) f(m); };
  const send = (method, params = {}, sessionId) => new Promise((k, x) => { const id = ++n; wait.set(id, [k, x]); ws.send(JSON.stringify({ id, method, params, sessionId })); });
  return {
    async page(w = 1280, h = 900, scheme = "dark") {
      const { browserContextId } = await send("Target.createBrowserContext"), { targetId } = await send("Target.createTarget", { url: "about:blank", browserContextId }), { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
      const s = (m, q) => send(m, q, sessionId), errors = [];
      subs.add((m) => { if (m.sessionId !== sessionId) return; if (m.method === "Runtime.exceptionThrown") errors.push(m.params.exceptionDetails.exception?.description || m.params.exceptionDetails.text); if (m.method === "Runtime.consoleAPICalled" && m.params.type === "error") errors.push(JSON.stringify(m.params.args.map((a) => a.value))); if (m.method === "Log.entryAdded" && m.params.entry.level === "error") errors.push(`${m.params.entry.text} ${m.params.entry.url || ""}`); if (m.method === "Page.javascriptDialogOpening") { P.dialogs.push(m.params.message); s("Page.handleJavaScriptDialog", { accept: true }); } });
      await s("Runtime.enable"); await s("Page.enable"); await s("Log.enable"); await s("Network.enable"); await s("Emulation.setFocusEmulationEnabled", { enabled: true });
      await s("Emulation.setDeviceMetricsOverride", { width: w, height: h, deviceScaleFactor: 1, mobile: w < 700 }); await s("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: scheme }] });
      const keys = { " ": ["Space", 32], Enter: ["Enter", 13], ArrowRight: ["ArrowRight", 39], ArrowLeft: ["ArrowLeft", 37], Escape: ["Escape", 27], Tab: ["Tab", 9] };
      const P = {
        errors, dialogs: [], s, targetId, onFetch(f) { subs.add((m) => { if (m.sessionId === sessionId && m.method === 'Fetch.requestPaused') f(m.params); }); },
        async ev(f, ...a) { const r = await s("Runtime.evaluate", { expression: typeof f === "string" ? f : `(${f})(...${JSON.stringify(a)})`, awaitPromise: true, returnByValue: true }); if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text); return r.result.value; },
        async until(f, ms = 6000, ...a) { const t = Date.now(); for (;;) { const v = await P.ev(f, ...a).catch(() => null); if (v) return v; if (Date.now() - t > ms) throw new Error(`waited for ${f}`); await sleep(40); } },
        async go(u) { await s("Page.navigate", { url: u }); await sleep(150); },
        async key(k) { const [code, vk] = keys[k] || [`Key${k.toUpperCase()}`, k.toUpperCase().charCodeAt(0)], text = k === "Enter" ? "\r" : k.length === 1 ? k : undefined; await s("Input.dispatchKeyEvent", { type: text ? "keyDown" : "rawKeyDown", key: k, code, windowsVirtualKeyCode: vk, text }); await s("Input.dispatchKeyEvent", { type: "keyUp", key: k, code, windowsVirtualKeyCode: vk }); await sleep(30); },
        async type(t) { await s("Input.insertText", { text: t }); },
        async mouse(type, x, y) { await s("Input.dispatchMouseEvent", { type, x, y, button: type === "mouseMoved" ? "none" : "left", clickCount: 1 }); },
        async box(sel) { return P.ev((q) => { const e = document.querySelector(q); if (!e) return null; const b = e.getBoundingClientRect(); return { x: b.x + b.width / 2, y: b.y + b.height / 2, top: b.top, bottom: b.bottom, left: b.left, right: b.right, w: b.width, h: b.height }; }, sel); },
        async click(sel) { await P.ev((q) => document.querySelector(q).scrollIntoView({ block: "center", behavior: "instant" }), sel); const b = await P.box(sel); await P.mouse("mousePressed", b.x, b.y); await P.mouse("mouseReleased", b.x, b.y); await sleep(30); },
        async size(w2, h2) { await s("Emulation.setDeviceMetricsOverride", { width: w2, height: h2, deviceScaleFactor: 1, mobile: w2 < 700 }); },
        async shot(name) { const to = process.env.CUTLOOP_WEB_SHOTS; if (!to) return; const r = await s("Page.captureScreenshot", { format: "png" }); fs.mkdirSync(to, { recursive: true }); fs.writeFileSync(path.join(to, `${name}.png`), Buffer.from(r.data, "base64")); },
        async close() { await send("Target.closeTarget", { targetId }); await send("Target.disposeBrowserContext", { browserContextId }).catch(() => {}); },
      };
      return P;
    },
    async close() { await send("Browser.close").catch(() => {}); await sleep(800); if (p.exitCode === null) p.kill(); await sleep(300); fs.rmSync(dir, { recursive: true, force: true, maxRetries: 5 }); },
  };
}
