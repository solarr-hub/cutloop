// Clicks through the front page in a real browser, against a pretend CutLoop. Nothing here touches a real one.
//
//   node tests/web/run.mjs             everything
//   node tests/web/run.mjs stop        only the tests with "stop" in their name
//
// Needs Node 22 or newer, FFmpeg, and Edge, Chrome or Chromium (CUTLOOP_BROWSER says which). Without
// one of them it says so and skips. CUTLOOP_WEB_SHOTS=<folder> also keeps pictures of the page.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { browser, findBrowser } from "./cdp.mjs";
import { Mock, fresh } from "./mock.mjs";
import { T, setU } from "./kit.mjs";
import "./wall.mjs";
import "./controls.mjs";

const skip = (why) => { console.log(`skipped: ${why}`); process.exit(0); };
const only = process.argv[2] && new RegExp(process.argv[2], "i"), exe = findBrowser();
if (typeof WebSocket === "undefined") skip("this needs Node 22 or newer.");
if (!exe || !fs.existsSync(exe)) skip("no Edge, Chrome or Chromium found. Set CUTLOOP_BROWSER to one.");
if (spawnSync("ffmpeg", ["-version"]).error) skip("FFmpeg isn't installed, so there is no video to test with.");

const media = fs.mkdtempSync(path.join(os.tmpdir(), "cutloop-media-"));
function ffmpeg(...args) { const r = spawnSync("ffmpeg", ["-v", "error", "-y", ...args], { cwd: media, encoding: "utf8" }); if (r.status !== 0) throw new Error(`ffmpeg: ${r.stderr}`); }
const video = (name, size, sec) => ffmpeg("-f", "lavfi", "-i", `testsrc2=s=${size}:r=10:d=${sec}`, "-f", "lavfi", "-i", `sine=f=220:d=${sec}`, "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-g", "20", "-c:a", "aac", "-b:a", "32k", "-movflags", "+faststart", name);

let failed = 0, ran = 0, m, b;
try {
  video("stream.mp4", "640x360", 300); video("clip.mp4", "360x640", 12);
  ffmpeg("-i", "stream.mp4", "-vn", "-c", "copy", "audio.m4a"); ffmpeg("-ss", "3", "-i", "stream.mp4", "-frames:v", "1", "frame.jpg");
  m = new Mock(path.join(import.meta.dirname, "../../assets/web"), media); setU(await m.start()); b = await browser(exe);
  for (const [name, run, o] of T) {
    if (only && !only.test(name)) continue;
    ran++; m.s = fresh(); m.log = []; m.sent = []; m.down = null; m.cut = false; m.n = 0; m.n2 = 1; for (const r of m.es) r.destroy(); m.es.clear();
    const p = await b.page();
    try { await run(m, p); if (!o.errors) assert.deepEqual(p.errors, []); console.log(`ok    ${name}`); }
    catch (e) { failed++; console.log(`FAIL  ${name}\n      ${String(e.message).split("\n").slice(0, 8).join(" | ").slice(0, 600)}`, p.errors.slice(0, 2)); }
    await p.close();
  }
} finally { await b?.close(); await m?.stop().catch(() => {}); fs.rmSync(media, { recursive: true, force: true, maxRetries: 5 }); }
console.log(failed ? `${failed} of ${ran} failed` : `all ${ran} passed`);
process.exit(failed ? 1 : 0);
