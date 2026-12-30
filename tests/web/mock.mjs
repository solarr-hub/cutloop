// A pretend CutLoop: the front page's real files, and made-up answers for everything it asks.
import http from "node:http"; import fs from "node:fs"; import path from "node:path";
const types = { ".js": "text/javascript", ".css": "text/css", ".html": "text/html", ".svg": "image/svg+xml", ".json": "application/json" };
export const REASONS = [["not_funny", "Not funny"], ["nothing_happens", "Nothing happens"], ["too_long", "Too long"], ["too_short", "Too short"], ["started_late", "Started too late"], ["started_early", "Slow start"], ["cut_off", "Cut off the ending"], ["ends_late", "Drags at the end"], ["no_context", "Needs context"]].map(([id, label]) => ({ id, label }));
export const vod = (id, o = {}) => ({ id, title: `Stream ${id}`, status: "ready", duration: 300, url: `https://youtube.com/watch?v=${id}`, curve: Array.from({ length: 100 }, (_, i) => Math.abs(Math.sin(i / 7))), error: null, created_at: 1, has_chat: false, viewer_clips: 0, viewer_clips_from: null, viewer_clips_failed: false, words_failed: false, has_replay: false, has_words: true, ...o });
export const post = (id, o) => ({ id, clip_id: "a", when: Date.now() / 1000 - 3600, status: "failed", note: "Buffer said no.", url: "", platform: "tiktok", service: "buffer", service_name: "Buffer", account: "me", title: "Big win", caption: "", clip_title: "Clip a", seen: null, thumb: null, video: null, ...o });
export const moment = (vod_id, start, score, o = {}) => ({ vod_id, start, end: start + 20, duration: 20, score, peak: start + 7, why: ["Loud bit"], text: `Words at ${start}`, taste: 0, state: "new", reasons: [], note: "", clip_id: null, ...o });
export const clip = (id, o = {}) => ({ id, title: `Clip ${id}`, status: "pending", version: 1, url: `/media/${id}?ver=${o.version || 1}`, thumb: `/media/${id}/thumb?ver=1`, duration: 20, ready: true, voice: null, opener: null, shape: "fit", extras: {}, updated_at: 1, ...o });
export function fresh() {
  return { auth: true, vods: [vod("A")], moments: [60, 100, 140, 180, 220, 260].map((s, i) => moment("A", s, 90 - i * 10)), clips: [], jobs: [], posts: [], channel: "mine",
    services: [{ id: "reminder", name: "Free reminders", about: "x", connect: "", key_page: "", connected: true }, { id: "buffer", name: "Buffer", about: "x", connect: "key", key_page: "https://buffer.com", connected: false }], accounts: [], taste: { good: 0, bad: 0, learned: [], edits: [] }, allJobs: [], hits: [], file: {}, eventsMode: "ok", wallDelay: 0, maxMb: 8192, tools: { links: true, video: true, words: true }, words: {}, brain: { brain: "local", brains: [{ id: "local", name: "On this computer", about: "Free.", program: false, ready: true, installed: true }], openrouter_model: "" }, space: { free_gb: 120, leftovers: 5e8, streams: [{ id: "A", title: "Stream A", bytes: 4e9, clips: 2 }] }, looks: [{ id: "pop", name: "Pop", mine: false, style: { font: "Arial" } }, { id: "own", name: "Mine", mine: true, style: { font: "Arial" } }] };
}
export class Mock {
  constructor(dir, media) { this.dir = dir; this.media = media; this.s = fresh(); this.log = []; this.sent = []; this.es = new Set(); this.down = null; this.n = 0; this.n2 = 1; }
  wall() { const s = this.s; return structuredClone({ channel: s.channel, first_time: false, channels: [{ slug: "mine", name: "Mine" }, { slug: "other", name: "Other" }], vods: s.vods, moments: s.moments, clips: s.clips, taste: s.taste, liked: [], watch: { enabled: false, every_hours: 6, creators: [] }, twitch: null, calm: { on: false, waiting: false, game: null, can: true }, jobs: s.jobs, reasons: REASONS, tools: s.tools }); }
  emit(kind, data) { for (const r of this.es) r.write(`event: ${kind}\ndata: ${JSON.stringify({ kind, data })}\n\n`); }
  async start() { this.srv = http.createServer((q, r) => this.on(q, r).catch((e) => { console.log("mock", e); r.destroy(); })); await new Promise((k) => this.srv.listen(this.port || 0, "127.0.0.1", k)); this.port = this.srv.address().port; return `http://127.0.0.1:${this.port}/`; }
  async stop() { for (const r of this.es) r.destroy(); this.es.clear(); this.srv.closeAllConnections(); await new Promise((k) => this.srv.close(k)); }
  count(re) { return this.log.filter((l) => re.test(l)).length; }
  async on(q, r) {
    const u = new URL(q.url, "http://x"), p = u.pathname; this.log.push(`${q.method} ${p}`);
    let body = ""; for await (const c of q) if (body.length < 1e6) body += c;
    const J = (v, c = 200) => { r.writeHead(c, { "content-type": "application/json" }); r.end(JSON.stringify(v)); };
    if (this.down) { r.writeHead(this.down, { "content-type": "text/html" }); return r.end("<h1>Cloudflare 530</h1>"); }
    const s = this.s, b = body && body[0] === "{" ? JSON.parse(body) : {};
    if (q.method !== "GET") { this.last = b; this.sent.push({ method: q.method, path: p, body: b }); }
    if (s.fail?.[p]) return J({ ok: false, error: s.fail[p][1] }, s.fail[p][0]);
    if (p === "/health") return J({ ok: true });
    if (p === "/" ) { r.writeHead(200, { "content-type": "text/html" }); return r.end(fs.readFileSync(path.join(this.dir, "wall.html"))); }
    if (p === "/numbers") { r.writeHead(200, { "content-type": "text/html" }); return r.end(fs.readFileSync(path.join(this.dir, "hub.html"))); }
    if (p === "/sw.js" || p.startsWith("/static/")) { const f = path.join(this.dir, path.basename(p)); r.writeHead(200, { "content-type": types[path.extname(f)] || "text/plain", "cache-control": "no-cache" }); return r.end(fs.readFileSync(f)); }
    if (p === "/api/auth/status") return J({ password_enabled: true, authenticated: s.auth, ...(s.auth ? { upload_max_mb: s.maxMb } : {}) });
    if (p === "/api/auth/login") { if (b.password !== "test") return J({ error: "Incorrect password." }, 401); s.auth = true; return J({ ok: true }); }
    if (!s.auth && !p.startsWith("/public")) return J({ error: "Locked" }, 401);
    if (p === "/api/events") {
      if (s.eventsMode === "502once") { s.eventsMode = "ok"; r.writeHead(502, { "content-type": "text/html" }); return r.end("bad"); }
      r.writeHead(200, { "content-type": "text/event-stream" }); if (s.eventsMode === "held") { r.flushHeaders(); this.es.add(r); this.held = true; r.write = () => true; return; }
      r.write(`event: hello\ndata: {}\n\n`); this.es.add(r); r.on("close", () => this.es.delete(r)); return;
    }
    if (p === "/api/wall") { const w = this.wall(); if (s.wallDelay) await new Promise((k) => setTimeout(k, s.wallDelay)); return J(w); }
    if (p === "/api/wall/posting" && q.method === "GET") return J({ services: s.services, accounts: s.accounts, posts: s.posts, top: null });
    if (p === "/api/jobs") return J({ jobs: s.allJobs });
    const at = (k) => s.moments.find((m) => m.vod_id === k.vod_id && m.start === k.start && m.end === k.end);
    if (p === "/api/wall/judge") {
      if (s.judgeDelay) await new Promise((k) => setTimeout(k, s.judgeDelay));
      const m = at(b); if (!m) return J({ error: "That suggestion is no longer on the wall. Refresh and try again." }, 400);
      m.state = b.verdict === "clear" ? "new" : b.verdict; m.reasons = b.reasons || []; m.note = b.note || ""; if (b.verdict !== "clear") s.taste[b.verdict]++;
      return J({ ok: true, understood: m.reasons, note_missed: false, taste: s.taste });
    }
    if (p === "/api/wall/make") { if (s.makeFails) return J({ error: "The disk is full." }, 500); const id = `c${++this.n}`; const m = at({ vod_id: b.vod_id, start: b.from[0], end: b.from[1] }); if (m) { m.state = "good"; m.clip_id = id; } s.jobs.push({ id: `j${this.n}`, kind: "import_render", clip_id: id, vod_id: null, status: "queued", pct: 0, text: "" }); return J({ ok: true, clip_id: id, job_id: `j${this.n}` }, 202); }
    if (p === "/api/wall/add") { if (s.already) return J({ ok: true, vod_id: s.already, job_id: null, existing: true, note: "That stream is already here." }); const v = vod(`N${this.n2++}`, { status: "new", title: "New stream" }); s.vods.unshift(v); s.jobs.push({ id: `h-${v.id}`, kind: "vod_harvest", clip_id: "", vod_id: v.id, status: "running", pct: 5, text: "Downloading" }); return J({ ok: true, vod_id: v.id, job_id: `h-${v.id}` }, 202); }
    if (p === "/api/wall/resort") { for (const m of s.more || []) s.moments.push(m); s.more = []; return J({ ok: true, sorted: 1, skipped: 0, wall: this.wall() }); }
    if (p === "/api/wall/search") return J({ hits: s.hits, streams: 1 });
    let x = p.match(/^\/api\/clips\/(.+)\/critique$/);
    if (x) { if (s.critiqueDelay) await new Promise((k) => setTimeout(k, s.critiqueDelay)); const c = s.clips.find((y) => y.id === x[1]); if (b.verdict === "TRASH") { s.clips = s.clips.filter((y) => y !== c); return J({ ok: true, ...(s.still ? { still_up: s.still } : {}) }); } if (b.verdict === "APPROVE") { c.status = "approved"; return J({ ok: true }); } s.jobs.push({ id: `f-${c.id}`, kind: "critique", clip_id: c.id, vod_id: null, status: "running", pct: 1, text: "Thinking" }); return J({ ok: true }, 202); }
    if (/^\/api\/wall\/streams\/.+\/rescan$/.test(p)) { const id = p.split("/")[4], v = s.vods.find((y) => y.id === id); v.status = "analyzing"; s.jobs.push({ id: `h-${id}`, kind: "vod_harvest", clip_id: "", vod_id: id, status: "running", pct: 1, text: "x" }); return J({ ok: true }); }
    if (/^\/media\/.*\/(frame|thumb)$/.test(p)) { r.writeHead(200, { "content-type": "image/jpeg", "cache-control": "max-age=999" }); return r.end(fs.readFileSync(path.join(this.media, "frame.jpg"))); }
    x = p.match(/^\/media\/(vod\/)?([^/]+)$/);
    if (x) {
      const f = s.file[x[2]] === undefined ? (x[1] ? "stream.mp4" : "clip.mp4") : s.file[x[2]]; if (!f) return J({ error: "gone" }, 404);
      const d = fs.readFileSync(path.join(this.media, f)), m = /bytes=(\d+)-(\d*)/.exec(q.headers.range || ""), a = m ? +m[1] : 0, z = m && m[2] ? +m[2] : d.length - 1;
      r.writeHead(m ? 206 : 200, { "content-type": f.endsWith("m4a") ? "audio/mp4" : "video/mp4", "accept-ranges": "bytes", "content-length": z - a + 1, ...(m ? { "content-range": `bytes ${a}-${z}/${d.length}` } : {}) }); if (this.cut && x[1]) { const half = Math.min(z + 1, a + Math.floor(d.length / 6)); r.write(d.subarray(a, half)); setTimeout(() => r.destroy(), 1500); return; } return r.end(d.subarray(a, z + 1));
    }
    x = p.match(/^\/api\/wall\/jobs\/(.+)\/stop$/);
    if (x) { const j = s.jobs.find((y) => y.id === x[1]); if (!j) return J({ ok: false, error: "That's already finished." }, 409); s.jobs = s.jobs.filter((y) => y !== j); const v = s.vods.find((y) => y.id === j.vod_id); if (v) Object.assign(v, s.moments.some((y) => y.vod_id === v.id) ? { status: "ready" } : { status: "failed", error: "You stopped this before it finished." }); this.emit("job", { job_id: j.id, kind: j.kind, clip_id: j.clip_id, channel_slug: s.channel, status: "cancelled", text: "Stopped" }); return J({ ok: true }); }
    x = p.match(/^\/api\/wall\/clips\/(.+)\/redo$/);
    if (x) { if (s.jobs.some((j) => j.clip_id === x[1])) return J({ ok: false, error: "This clip is already being changed. Try again when that's done." }, 409); s.jobs.push({ id: `r-${x[1]}`, kind: "manual_edit", clip_id: x[1], vod_id: null, status: "queued", pct: 0, text: "" }); return J({ ok: true, job_id: `r-${x[1]}` }, 202); }
    x = p.match(/^\/api\/wall\/streams\/([^/]+)\/language$/);
    if (x) { if (s.slowly) await new Promise((k) => setTimeout(k, s.slowly)); s.vods.find((y) => y.id === x[1]).language = b.language || null; return J({ ok: true, language: b.language || null }); }
    x = p.match(/^\/api\/wall\/streams\/([^/]+)$/);
    if (x && q.method === "DELETE") { s.vods = s.vods.filter((y) => y.id !== x[1]); s.moments = s.moments.filter((y) => y.vod_id !== x[1]); s.space.streams = s.space.streams.filter((y) => y.id !== x[1]); return J({ ok: true }); }
    if (p === "/api/wall/posting/auto") { s.accounts.find((y) => y.id === b.account).auto_post = b.on; return J({ ok: true }); }
    if (p === "/api/wall/posting/connect") { const v = s.services.find((y) => y.id === b.service); if (v.connect === "login") return J({ ok: true, open: "http://127.0.0.1:1/sign-in" }); v.connected = true; for (const a of s.accounts) if (a.service === v.id) a.needs_signin = false; return J({ services: s.services, accounts: s.accounts, posts: s.posts, top: null }); }
    if (p === "/api/wall/posting/disconnect") { s.services.find((y) => y.id === b.service).connected = false; s.accounts = s.accounts.filter((y) => y.service !== b.service); return J({ services: s.services, accounts: s.accounts, posts: s.posts, top: null }); }
    x = p.match(/^\/api\/clips\/([^/]+)\/words$/);
    if (x && q.method === "GET") return J({ ok: true, no_bleep: s.noBleep || [], words: s.words[x[1]] || [], start: 0, source: "A" });
    if (x) { s.noBleep = b.no_bleep; return J({ ok: true, job_id: "w1", remembered: 0 }); }
    if (p === "/api/wall/brain") return J(s.brain);
    if (p === "/api/wall/space") { if (q.method === "POST") { s.space = { ...s.space, leftovers: 0, freed: 5e8 }; } return J(s.space); }
    if (p === "/api/looks") return J({ looks: s.looks, fonts: ["Arial"], current: "pop" });
    x = p.match(/^\/api\/looks\/([^/]+)$/);
    if (x && q.method === "DELETE") { s.looks = s.looks.filter((y) => y.id !== x[1]); return J({ ok: true }); }
    if (p === "/api/looks/preview") { r.writeHead(200, { "content-type": "video/mp4" }); return r.end(fs.readFileSync(path.join(this.media, "clip.mp4"))); }
    if (p === "/api/wall/forget") { if (b.what === "moments") { for (const m of s.moments) m.state = "new"; s.taste = { good: 0, bad: 0, learned: [], edits: [] }; } return J({ ok: true, changed: true, taste: s.taste }); }
    if (p === "/api/vods/upload") { if (s.cloudflare413) { r.writeHead(413, { "content-type": "text/html" }); return r.end("<h1>413 Payload Too Large</h1>"); } if (s.uploadDelay) await new Promise((k) => setTimeout(k, s.uploadDelay)); const v = vod("U1", { title: "Uploaded" }); s.vods.unshift(v); return J({ ok: true, vod: v }); }
    return J({ ok: true });
  }
}
