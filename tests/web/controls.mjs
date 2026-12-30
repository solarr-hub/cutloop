// The controls that came later: stop, make it again, connect again, languages, the yes-or-no box, big files.
import assert from "node:assert/strict";
import { vod, moment, clip, post } from "./mock.mjs";
import { sleep } from "./cdp.mjs";
import { t, U, load, cards, toast, work } from "./kit.mjs";

const text = (p, sel) => p.ev((q) => { const n = document.querySelector(q); return n && !n.closest("[hidden]") ? n.textContent : ""; }, sel);
const says = (p, re, ms) => p.until((r) => { const n = document.querySelector("#toast"); return !n.hidden && new RegExp(r).test(n.textContent); }, ms, re.source);
const focus = (p) => p.ev(() => document.activeElement?.id || document.activeElement?.textContent);
const tab = (p, name) => p.click(`[data-tab="${name}"]`);
const later = Date.now() / 1000 + 9e4;
const evil = `<img src=x onerror="window.hurt=1">`;
const unhurt = async (p) => { await sleep(150); assert.equal(await p.ev(() => window.hurt), undefined); };
const buffer = (o = {}) => ({ id: "b1", service: "buffer", service_name: "Buffer", platform: "youtube", name: "NightShift", auto: true, tiktok_choices: false, auto_post: false, needs_signin: false, ...o });
const signIn = (m, id = "buffer") => { m.s.services.find((s) => s.id === id).connected = true; };

// ------------------------------------------------------------ yes or no
t("ask: by keyboard only, starts on Cancel, Tab stays inside, Escape and Cancel do nothing", async (m, p) => {
  await load(p); const open = () => document.querySelector("#sure").open;
  await p.ev(() => document.querySelector("#dropStream").focus()); await p.key("Enter"); await p.until(open);
  assert.match(await text(p, "#qTitle"), /Delete “Stream A”/); assert.equal(await focus(p), "qNo");
  await p.key("Tab"); assert.equal(await focus(p), "qYes"); await p.key("Tab"); assert.equal(await focus(p), "qNo"); await p.key("Tab"); await p.key("Tab");
  await p.key("Enter"); await sleep(200); assert.ok(!(await p.ev(open))); assert.deepEqual(m.sent, []); assert.equal(await focus(p), "dropStream");
  await p.key("Enter"); await p.until(open); await p.key("Tab"); await p.key("Escape"); await sleep(200); assert.ok(!(await p.ev(open))); assert.deepEqual(m.sent, []);
  await p.key("Enter"); await p.until(open); await p.key("Tab"); await p.key("Enter"); await sleep(300); assert.deepEqual(m.sent.map((x) => `${x.method} ${x.path}`), ["DELETE /api/wall/streams/A"]); assert.deepEqual(p.dialogs, []);
});
t("ask: a yes isn't remembered, a click beside it is no, a double click can't say yes", async (m, p) => {
  const rated = async () => { m.s.taste = { good: 3, bad: 1, learned: [], edits: [] }; await load(p); }; await rated();
  await p.click("#forgetAll"); await p.until(() => document.querySelector("#sure").open); await p.click("#qYes"); await sleep(300); assert.equal(m.sent.length, 1); await rated();
  await p.click("#forgetAll"); await p.until(() => document.querySelector("#sure").open); await p.mouse("mousePressed", 5, 5); await p.mouse("mouseReleased", 5, 5); await sleep(200);
  assert.ok(!(await p.ev(() => document.querySelector("#sure").open))); assert.equal(m.sent.length, 1);
  await p.click("#forgetAll"); await p.until(() => document.querySelector("#sure").open);
  await p.ev(() => document.querySelector("#qYes").dispatchEvent(new MouseEvent("click", { detail: 2, bubbles: true, cancelable: true }))); await sleep(200); assert.equal(m.sent.length, 1); assert.ok(await p.ev(() => document.querySelector("#sure").open));
});
t("ask: never over the player", async (m, p) => {
  await load(p); await p.click(".card .shot"); await p.until(() => document.querySelector("#player").open);
  assert.equal(await p.ev(() => window.cutloop.ask("a", "b", "c")), false); assert.ok(!(await p.ev(() => document.querySelector("#sure").open)));
});
t("ask: looks, leftovers, a stream's video and a post that may be up all use it", async (m, p) => {
  m.s.posts = [post("p1", { status: "unknown", note: "Buffer never said whether this went out. Look there." })]; await load(p);
  const no = async (re) => { await p.until(() => document.querySelector("#sure").open); assert.match(await text(p, "#sure"), re); await p.key("Escape"); await sleep(150); };
  await p.click("#looksBtn"); await p.until(() => document.querySelector('[data-l="drop"]')); await p.click('[data-l="drop"]'); await no(/Delete the look “Mine”/); await p.ev(() => document.querySelector("dialog[open]").close());
  await p.click("#spaceBtn"); await p.until(() => document.querySelector('[data-sp="tidy"]')); await p.click('[data-sp="tidy"]'); await no(/Clear the leftovers/); await p.click('[data-sp="A"]'); await no(/Delete this stream's video/); await p.ev(() => document.querySelector("dialog[open]").close());
  await tab(p, "posts"); await p.click('[data-post="again"]'); await no(/post it twice/); assert.deepEqual(m.sent.filter((x) => !/preview/.test(x.path)), []); assert.deepEqual(p.dialogs, []);
});

// ------------------------------------------------------------ jobs
t("stop: a scan stops, says so calmly, and stays that way after a reload", async (m, p) => {
  m.s.vods.push(vod("B", { status: "analyzing" })); m.s.jobs = [{ id: "h1", kind: "vod_harvest", clip_id: "", vod_id: "B", status: "running", pct: 12, text: "Listening" }]; await load(p);
  await p.click('[data-stop="h1"]'); await says(p, /Stopped/); assert.deepEqual(m.sent.map((x) => x.path), ["/api/wall/jobs/h1/stop"]); await sleep(700);
  for (let i = 0; i < 2; i++) { assert.match(await p.ev(work), /You stopped this before it finished/); assert.ok(!(await p.ev(() => document.querySelector("#work .err,[data-stop]")))); await load(p); }
});
t("stop: a rescan that's stopped isn't called ready, and the page stays on the stream it was on", async (m, p) => {
  m.s.vods.push(vod("B", { status: "analyzing" })); m.s.moments.push(moment("B", 33, 5)); m.s.jobs = [{ id: "h1", kind: "vod_harvest", clip_id: "", vod_id: "B", status: "running", pct: 12, text: "Listening" }]; await load(p); await tab(p, "clips");
  await p.click('[data-stop="h1"]'); await says(p, /Stopped/); await p.until(() => !document.querySelector("[data-stop]")); await sleep(900); assert.equal(await p.ev(toast), "Stopped."); await tab(p, "new"); assert.equal(await p.ev(() => document.querySelector("[data-stream][aria-pressed=true]").dataset.stream), "");
});
t("jobs: an install that failed is still said on another channel, a clip that failed isn't", async (m, p) => {
  await load(p); m.emit("job", { job_id: "i1", kind: "install_deps", clip_id: "", channel_slug: "", status: "failed", error: "The disk is full" }); m.emit("job", { job_id: "r1", kind: "import_render", clip_id: "x", channel_slug: "mine", status: "failed", error: "It broke" });
  await p.until(() => /disk is full.*It broke/s.test(document.querySelector("#work").textContent)); m.s.channel = "other"; m.emit("clip", {}); await sleep(900); assert.match(await p.ev(work), /disk is full/); assert.doesNotMatch(await p.ev(work), /It broke/);
});
t("stop: too late says why, and the row goes with the job", async (m, p) => {
  m.s.jobs = [{ id: "r1", kind: "import_render", clip_id: "zz", vod_id: null, status: "running", pct: 90, text: "Rendering" }]; await load(p); m.s.jobs = [];
  await p.click('[data-stop="r1"]'); await says(p, /already finished/); await p.until(() => !document.querySelector("[data-stop]"));
}, { errors: true });
t("stop: a file being copied, with nothing said about a failure", async (m, p) => {
  m.s.uploadDelay = 4000; await load(p); await p.ev(() => { const f = new File([new Uint8Array(2e6)], "night.mp4"), d = new DataTransfer(); d.items.add(f); const i = document.querySelector("#file"); i.files = d.files; i.dispatchEvent(new Event("change")); });
  await p.until(() => document.querySelector("[data-stop^=up-]")); await p.click("[data-stop^=up-]"); await sleep(300); assert.equal(await p.ev(work), ""); assert.equal(m.count(/\/stop$/), 0);
}, { errors: true });
t("jobs: what one is waiting for, and the channel it's on", async (m, p) => {
  m.s.jobs = [{ id: "q1", kind: "vod_harvest", clip_id: "", vod_id: "A", channel: "mine", channel_name: "Mine", status: "queued", pct: 0, text: "", waiting_for: "The parts it needs are still being installed" }, { id: "q2", kind: "import_render", clip_id: "x", vod_id: null, channel: "other", channel_name: evil, status: "running", pct: 9, text: "x" }, { id: "q3", kind: "install_deps", clip_id: "", vod_id: null, channel: "", channel_name: null, status: "running", pct: 9, text: "x" }];
  await load(p); const l = await p.ev(() => [...document.querySelectorAll("#work .job")].map((x) => x.textContent)); assert.equal(l.length, 3);
  assert.ok(l.some((x) => /^Finding clips: Stream A.*still being installed/.test(x)), l.join()); assert.ok(l.some((x) => x.startsWith(`On ${evil}: Making a clip`))); assert.ok(l.some((x) => /^Installing/.test(x))); await unhurt(p);
  m.s.jobs = []; m.emit("job", { job_id: "q2", kind: "import_render", clip_id: "x", channel_slug: "other", status: "done", result: {} }); await says(p, /Clip finished on Other/);
});
t("stop: the keyboard stays on the same Stop while rows move and come and go", async (m, p) => {
  const j = (id, o) => ({ id, kind: "import_render", clip_id: id, vod_id: null, status: "queued", pct: 0, text: "", ...o }); m.s.jobs = [j("a", { status: "running" }), j("b"), j("c")]; await load(p); await p.ev(() => document.querySelector('[data-stop="c"]').focus());
  const on = () => document.activeElement.dataset.stop; m.s.jobs[2].status = "running"; m.emit("job", { job_id: "c", kind: "import_render", clip_id: "c", channel_slug: "mine", status: "running", pct: 1 }); await sleep(200); assert.equal(await p.ev(on), "c");
  m.s.clips = [clip("c", { title: "Now it has a name" })]; m.s.jobs.shift(); m.emit("clip", {}); await sleep(900); assert.equal(await p.ev(on), "c"); m.s.jobs.pop(); m.emit("clip", {}); await sleep(900); assert.equal(await p.ev(on), undefined);
});
t("jobs: a long line folds up and opens", async (m, p) => {
  m.s.jobs = Array.from({ length: 9 }, (_, i) => ({ id: `q${i}`, kind: "import_render", clip_id: `x${i}`, vod_id: null, status: i ? "queued" : "running", pct: 0, text: "" })); await load(p);
  const n = () => document.querySelectorAll("#work .job").length; assert.equal(await p.ev(n), 3); assert.match(await p.ev(work), /Show 6 more waiting/);
  await p.ev(() => document.querySelector("[data-queue]").focus()); await p.key("Enter"); await sleep(100); assert.equal(await p.ev(n), 9); assert.equal(await focus(p), "Show fewer");
});

// ------------------------------------------------------------ clips
t("captions: a clip that got none can be made again, a loud one says it louder, a fine one says nothing", async (m, p) => {
  m.s.clips = [clip("a", { captions: { state: "failed", bleep_missing: false, can_redo: true } }), clip("b", { captions: { state: "failed", bleep_missing: true, can_redo: true } }), clip("c", { captions: { state: "ok", bleep_missing: false, can_redo: false } }), clip("d"), clip("e", { captions: { state: "failed", bleep_missing: false, can_redo: false } })];
  await load(p); await tab(p, "clips"); const of = (id) => text(p, `[data-clip="${id}"] .miss`);
  assert.match(await of("a"), /No captions on this one.*Make it again/); assert.match(await of("b"), /Swearing isn't bleeped.*no captions either/); assert.ok(await p.ev(() => document.querySelector('[data-clip="b"] .miss.loud'))); assert.equal(await of("c"), ""); assert.equal(await of("d"), ""); assert.match(await of("e"), /stream's video is gone, so it can't be made again/); assert.doesNotMatch(await of("e"), /Make it again/);
  await p.ev(() => document.querySelector('[data-clip="b"] [data-do="post"]').click()); await p.until(() => document.querySelector("dialog[open]")); assert.match(await text(p, "#oLoud"), /isn't bleeped/); assert.ok(await p.ev(() => document.querySelector("#oLoud").getBoundingClientRect().bottom < document.querySelector("#oWhere").getBoundingClientRect().top), "seen before anything is chosen"); await p.key("Escape"); await sleep(100);
  await p.click('[data-clip="a"] [data-do="redo"]'); await says(p, /Making it again/); assert.equal(m.sent.at(-1).path, "/api/wall/clips/a/redo"); await load(p); await tab(p, "clips"); assert.match(await text(p, '[data-clip="a"]'), /Updating a clip/);
});
t("captions: busy says why, and with nothing to listen with it offers the listener", async (m, p) => {
  m.s.clips = [clip("a", { captions: { state: "failed", bleep_missing: false, can_redo: true } }), clip("b", { captions: { state: "skipped", bleep_missing: true, can_redo: false } })]; m.s.fail = { "/api/wall/clips/a/redo": [409, "This clip is already being changed. Try again when that's done."] };
  await load(p); await tab(p, "clips"); await p.click('[data-do="redo"]'); await says(p, /already being changed/); assert.ok(!(await p.ev(() => document.querySelector('[data-do="redo"]').disabled)));
  // The listener can go missing after it failed, when an antivirus takes it.
  m.s.tools.words = false; m.s.clips[0].captions.can_redo = false; await load(p); await tab(p, "clips"); assert.match(await text(p, '[data-clip="a"] .miss'), /Install the listener/);
  await p.click('[data-clip="b"] [data-do="listener"]'); await says(p, /Installing/); assert.deepEqual(m.sent.at(-1).body, { components: ["whisper"] });
}, { errors: true });
t("fix it: promises only what's done, then says what carried over or why nothing changed", async (m, p) => {
  m.s.clips = [clip("a")]; await load(p); await tab(p, "clips"); await p.click('[data-do="fix"]'); await p.type("music too loud"); await p.click('[data-do="sendfix"]'); await p.until(() => document.querySelector("#toast").textContent === "Fixing it.");
  const done = (result) => m.emit("job", { job_id: "f-a", kind: "critique", clip_id: "a", channel_slug: "mine", status: "done", result });
  done({ clip: {}, carried_over: ["Music volume"] }); await says(p, /updated. New clips will start this way too/); done({ clip: {}, carried_over: [] }); await says(p, /is updated.$/); done({ summary: "It was already that quiet." }); await says(p, /already that quiet/);
});
t("words: Don't bleep this word is sent for every time it's said, and is there next time", async (m, p) => {
  m.s.clips = [clip("a")]; m.s.words.a = ["oh", "Shit!", "well", "shit"].map((w, i) => ({ at: i, end: i + 0.5, heard: w, text: w, cut: false, um: false, bleep: /shit/i.test(w) }));
  await load(p); await tab(p, "clips"); const open = async () => { await p.ev(() => document.querySelector('[data-do="words"]').click()); await p.until(() => document.querySelector("#script").open); };
  await open(); assert.equal(await p.ev(() => document.querySelectorAll("#wWords .loud").length), 2);
  await p.ev(() => document.querySelector('[data-w="0"]').focus()); await p.key("e"); assert.ok(await p.ev(() => document.querySelector("#wLetRow").hidden)); await p.key("Enter");
  await p.ev(() => document.querySelector('[data-w="1"]').focus()); await p.key("e"); await p.ev(() => document.querySelector("#wLet").focus()); await p.key(" "); await p.click("#wSet"); assert.equal(await p.ev(() => document.querySelectorAll("#wWords .loud").length), 0);
  await p.click("#wGo"); await sleep(300); assert.deepEqual(m.sent.at(-1).body.no_bleep, ["Shit!", "shit"]); m.s.noBleep = ["shit"]; for (const w of m.s.words.a) w.bleep = false;
  await load(p); await tab(p, "clips"); await open(); await p.ev(() => document.querySelector('[data-w="3"]').focus()); await p.key("e"); assert.ok(await p.ev(() => document.querySelector("#wLet").checked));
});
t("words: a word with vowel signs is still known as not bleeped next time", async (m, p) => {
  m.s.clips = [clip("a")]; m.s.noBleep = ["हिन्दी".replace("्", "")]; m.s.words.a = [{ at: 0, end: 0.5, heard: "हिन्दी!", text: "हिन्दी!", cut: false, um: false, bleep: false }]; await load(p); await tab(p, "clips");
  await p.ev(() => document.querySelector('[data-do="words"]').click()); await p.until(() => document.querySelector("#script").open); await p.click("#wGo"); await sleep(300); assert.deepEqual(m.sent.at(-1).body.no_bleep, ["हिन्दी!"]);
});
t("words: half-done work is still there after logging in again", async (m, p) => {
  m.s.clips = [clip("a")]; m.s.words.a = ["one", "two"].map((w, i) => ({ at: i, end: i + 0.5, heard: w, text: w, cut: false, um: false, bleep: false })); await load(p); await tab(p, "clips");
  await p.ev(() => document.querySelector('[data-do="words"]').click()); await p.until(() => document.querySelector("#script").open); await p.ev(() => document.querySelector('[data-w="1"]').focus()); await p.key(" "); m.s.auth = false; await p.click("#wGo");
  await p.until(() => !document.querySelector("#lock").hidden); assert.ok(!(await p.ev(() => document.querySelector("dialog[open]")))); await p.click("#lockPass"); await p.type("test"); await p.key("Enter");
  await p.until(() => document.querySelector("#script").open); assert.equal(await p.ev(() => document.querySelector('[data-w="1"]').getAttribute("aria-pressed")), "true"); await p.click("#wGo"); await sleep(300); assert.deepEqual(m.sent.at(-1).body.crossed, [1]);
}, { errors: true });

// ------------------------------------------------------------ streams
t("they speak: saved, still there after a reload, and put back when it can't be saved", async (m, p) => {
  await load(p); const pick = (v) => p.ev((x) => { const s = document.querySelector("#speak"); s.value = x; s.dispatchEvent(new Event("change", { bubbles: true })); }, v), now = () => document.querySelector("#speak").value;
  assert.equal(await p.ev(now), ""); await pick("es"); await says(p, /Spanish/); assert.deepEqual([m.sent.at(-1).path, m.sent.at(-1).body], ["/api/wall/streams/A/language", { language: "es" }]); await load(p); assert.equal(await p.ev(now), "es");
  m.s.fail = { "/api/wall/streams/A/language": [409, "This stream's video isn't on this computer."] }; await pick("fr"); await says(p, /isn't on this computer/); assert.equal(await p.ev(now), "es");
  m.s.fail = {}; await pick(""); await sleep(200); assert.deepEqual(m.sent.at(-1).body, { language: "" });
}, { errors: true });
t("they speak: the choice stays when the page refreshes while it's being saved", async (m, p) => {
  await load(p); m.s.slowly = 1200; await p.ev(() => { const s = document.querySelector("#speak"); s.value = "es"; s.dispatchEvent(new Event("change", { bubbles: true })); }); await sleep(100); m.emit("clip", {}); await says(p, /Spanish/); assert.equal(await p.ev(() => document.querySelector("#speak").value), "es");
});
t("more: only the stream on screen is used up", async (m, p) => {
  m.s.vods.push(vod("B")); m.s.moments = [moment("B", 30, 50)]; await load(p); await p.click('[data-stream="A"]'); await p.click("#more"); await says(p, /This stream is used up/); assert.ok(await p.ev(() => document.querySelector("#more").hidden));
  await p.click('[data-stream="B"]'); await sleep(100); assert.deepEqual(await p.ev(cards), ["30"]);
});
t("add: a stream that's here already is shown and said", async (m, p) => {
  m.s.vods.push(vod("B")); m.s.moments.push(moment("B", 33, 5)); m.s.already = "B"; await load(p); await p.ev(() => { document.querySelector("#link").value = "https://youtu.be/B"; }); await p.click("#addBtn"); await says(p, /already here/); await sleep(500); assert.deepEqual(await p.ev(cards), ["33"]);
});
const pickBig = (p, bytes) => p.ev((n) => { const f = new File(["x"], "ten <b>hours</b>.mp4"); Object.defineProperty(f, "size", { value: n }); const i = document.querySelector("#file"); Object.defineProperty(i, "files", { value: [f], configurable: true }); i.dispatchEvent(new Event("change")); }, bytes);
t("too big: refused with nothing sent, on the PC and through a web address", async (m, p) => {
  await load(p); await pickBig(p, 9 * 2 ** 30); assert.match(await p.ev(work), /This video is 9 GB\. CutLoop takes up to 8 GB/); assert.equal(m.count(/upload/), 0);
  m.s.maxMb = 95; await load(p); await p.ev(() => { document.querySelector("#work").textContent = ""; }); await pickBig(p, 200 * 2 ** 20); assert.match(await p.ev(work), /This video is 200 MB/); assert.equal(m.count(/upload/), 0); assert.deepEqual(m.sent, []);
  await p.go(U.replace("127.0.0.1", "pc.localhost")); await p.until(() => !document.querySelector("#app").hidden); await pickBig(p, 200 * 2 ** 20); assert.match(await p.ev(work), /Through your web address the limit is about 95 MB\. Add it on your PC/); assert.deepEqual(m.sent, []);
});
t("too big: said in plain words when only the web address noticed", async (m, p) => { m.s.cloudflare413 = true; await load(p); await pickBig(p, 9e6); await p.until(() => /too big to send through this address/.test(document.querySelector("#work").textContent)); assert.doesNotMatch(await p.ev(work), /413/); }, { errors: true });

// ------------------------------------------------------------ posting
t("signed out: said with how many wait, Connect again goes straight there and clears it", async (m, p) => {
  signIn(m); m.s.accounts = [buffer({ needs_signin: true })]; m.s.posts = [post("w1", { status: "scheduled", when: later, note: "" }), post("w2", { status: "scheduled", when: later, note: "" })]; await load(p);
  assert.match(await text(p, "#signedOut"), /Buffer signed CutLoop out, so 2 posts are waiting/); await p.click("[data-again]"); await p.until(() => document.querySelector("#services").open); assert.equal(await p.ev(() => document.activeElement.name), "key");
  await p.type("abc"); await p.key("Enter"); await p.until(() => document.querySelector("#signedOut").hidden); assert.equal(m.sent.at(-1).body.service, "buffer"); assert.equal(m.count(/disconnect/), 0); await load(p); assert.equal(await text(p, "#signedOut"), "");
});
t("connect again: also for one that's connected, and a refused key says why", async (m, p) => {
  signIn(m); m.s.accounts = [buffer()]; m.s.fail = { "/api/wall/posting/connect": [400, "Buffer didn't accept that key."] }; await load(p); await tab(p, "posts"); await p.click("#calServices"); await p.until(() => document.querySelector("#services").open);
  await p.click('[data-s="on"][data-id="buffer"]'); await p.type("bad"); await p.key("Enter"); await p.until(() => /didn't accept that key/.test(document.querySelector("#sErr").textContent)); assert.ok(await p.ev(() => document.querySelector("#services").open));
}, { errors: true });
t("post by itself: one switch for each account, kept after a reload, put back when it fails", async (m, p) => {
  signIn(m); m.s.accounts = [buffer({ name: evil }), buffer({ id: "b2", platform: "tiktok", name: "two", auto_post: true }), { id: "r1", service: "reminder", service_name: "Free reminders", platform: "youtube", name: "YouTube", auto: false, auto_post: null }];
  const open = async () => { await load(p); await tab(p, "posts"); await p.click("#calServices"); await p.until(() => document.querySelector("#services").open); }, on = () => [...document.querySelectorAll("[data-auto]")].map((x) => x.checked);
  await open(); await unhurt(p); assert.deepEqual(await p.ev(on), [false, true]); await p.ev(() => document.querySelector("[data-auto=b1]").focus()); await p.key(" "); await sleep(200); assert.deepEqual([m.sent.at(-1).path, m.sent.at(-1).body], ["/api/wall/posting/auto", { account: "b1", on: true }]);
  await open(); assert.deepEqual(await p.ev(on), [true, true]); m.s.fail = { "/api/wall/posting/auto": [400, "That account isn't connected any more."] }; await p.click("[data-auto=b2]"); await p.until(() => /isn't connected any more/.test(document.querySelector("#sErr").textContent)); assert.deepEqual(await p.ev(on), [true, true]);
}, { errors: true });
t("disconnect: says how many waiting posts stop, and Cancel keeps it", async (m, p) => {
  signIn(m); m.s.accounts = [buffer()]; m.s.posts = [post("w1", { status: "scheduled", when: later, note: "" })]; await load(p); await tab(p, "posts"); await p.click("#calServices"); await p.until(() => document.querySelector("#services").open);
  await p.click('[data-s="off"]'); await p.until(() => document.querySelector("#sure").open); assert.match(await text(p, "#qText"), /1 post still waiting here won't go out unless you connect it again\. Posts it already has still go out, .*same goes for your other channels/); await p.key("Enter"); await sleep(150); assert.deepEqual(m.sent, []); assert.ok(await p.ev(() => document.querySelector("#services").open));
  m.s.posts = []; await load(p); await tab(p, "posts"); await p.click("#calServices"); await p.until(() => document.querySelector("#services").open); await p.click('[data-s="off"]'); await p.until(() => document.querySelector("#sure").open); assert.match(await text(p, "#qText"), /^Posts it already has still go out, but CutLoop can't check on them/);
});
t("automatic posting: an account TikTok wants a person for has no switch, and says why", async (m, p) => {
  signIn(m); m.s.accounts = [buffer({ platform: "tiktok", tiktok_choices: true, auto_post: null })]; await load(p); await tab(p, "posts"); await p.click("#calServices"); await p.until(() => document.querySelector("#services").open);
  assert.match(await text(p, ".accts"), /Not for automatic posting.*choose who can watch/); assert.ok(!(await p.ev(() => document.querySelector("[data-auto]")))); assert.equal(await text(p, "#sAuto"), "");
});
t("posts: one from a clip you threw away isn't news", async (m, p) => {
  m.s.posts = [post("p1", { note: "You threw this clip away, so it wasn't posted." })]; await load(p); assert.ok(await p.ev(() => document.querySelector("#missed").hidden)); await tab(p, "posts"); assert.match(await text(p, "#cal"), /threw this clip away/); assert.ok(!(await p.ev(() => document.querySelector('[data-post="again"]'))));
});

// ------------------------------------------------------------ the rest
t("clips on a phone: every button stays inside its card, with everything a card can say", async (m, p) => {
  m.s.clips = [clip("a"), clip("b", { captions: { state: "failed", bleep_missing: true, can_redo: true } })]; m.s.posts = [post("w", { clip_id: "b", status: "handed", when: later, note: "", older_version: true })];
  for (const w of [375, 360, 320]) {
    await p.size(w, 800); await load(p); await tab(p, "clips"); await sleep(100);
    assert.deepEqual(await p.ev(() => [...document.querySelectorAll(".clip .act>*,.clip .miss")].filter((n) => { const r = n.getBoundingClientRect(), c = n.closest(".body").getBoundingClientRect(); return r.right > c.right || r.width < 40 || n.scrollWidth > n.clientWidth + 1; }).map((n) => n.textContent)), [], `${w}`);
  }
});
t("writing AI: says when there's none on this PC, and where to set one up", async (m, p) => {
  m.s.brain.brains[0].installed = false; await load(p); await p.click("#brainBtn"); await p.until(() => document.querySelector("#brain").open); assert.match(await text(p, "#brain"), /No AI is answering on this PC yet/); assert.equal(await p.ev(() => document.querySelector("#bSetup a").getAttribute("href")), "/start?setup=1"); assert.ok(await p.ev(() => document.querySelector("#bTry").disabled));
});
t("everything new, wide and narrow, light and dark: no errors, no sideways scroll, nothing too small to tap", async (m, p) => {
  const set = () => { signIn(m); m.s.accounts = [buffer({ needs_signin: true }), buffer({ id: "b2", platform: "tiktok", name: "a_really_long_account_name_that_goes_on_and_on" })]; m.s.clips = [clip("a", { captions: { state: "failed", bleep_missing: true, can_redo: true } }), clip("b", { captions: { state: "failed", bleep_missing: false, can_redo: true } })]; m.s.posts = [post("w", { status: "handed", when: later, note: "", older_version: true })]; m.s.jobs = [1, 2, 3, 4, 5].map((i) => ({ id: `q${i}`, kind: "import_render", clip_id: `x${i}`, vod_id: null, channel_name: "Other", status: i > 1 ? "queued" : "running", pct: 0, text: "" })); };
  set();
  for (const [w, h] of [[1280, 900], [375, 812]]) for (const scheme of ["light", "dark"]) {
    await p.size(w, h); await p.s("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: scheme }] }); await load(p);
    const ok = async (what) => { const r = await p.ev(() => ({ wide: Math.max(0, document.documentElement.scrollWidth - innerWidth), small: [...document.querySelectorAll("[data-stop],[data-again],[data-queue],#speak,.miss button,#sure button,[data-s]")].filter((n) => n.offsetParent && n.getBoundingClientRect().height < 40).map((n) => n.outerHTML), out: [...document.querySelectorAll("dialog[open] *")].filter((n) => n.offsetParent && n.getBoundingClientRect().right > innerWidth + 1).length })); assert.deepEqual(r, { wide: 0, small: [], out: 0 }, `${what} ${w} ${scheme}`); await p.shot(`new-${what}-${w}-${scheme}`); };
    await ok("top"); await tab(p, "clips"); await ok("clips"); await tab(p, "posts"); await ok("posts"); await p.click("#calServices"); await p.until(() => document.querySelector("#services").open); await ok("services"); await p.click('[data-s="off"]'); await p.until(() => document.querySelector("#sure").open); await ok("sure");
  }
});
