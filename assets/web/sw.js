// CutLoop service worker: lets the page be installed like an app, and shows a plain page when CutLoop isn't running.
// It keeps no copies. Older versions did, under names starting with "cutloop-shell-v", so those are cleared out.
self.addEventListener("install", () => self.skipWaiting());

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches.keys()
      .then((keys) => Promise.all(keys.filter((k) => k.startsWith("cutloop-shell-v")).map((k) => caches.delete(k))))
      .then(() => self.clients.claim())
  );
});

// What an address on the internet answers when the PC behind it doesn't
const unreachable = (status) => (status >= 502 && status <= 504) || (status >= 520 && status <= 530);

self.addEventListener("fetch", (event) => {
  const url = new URL(event.request.url);
  // Only opening a page. Videos, downloads and everything the page asks for go straight through.
  if (event.request.mode !== "navigate" || url.origin !== self.location.origin || /^\/(api|media|public)\//.test(url.pathname)) return;
  event.respondWith(
    fetch(event.request)
      .then((res) => (unreachable(res.status) ? closed() : res))
      .catch(closed)
  );
});

function closed() {
  const here = /^(localhost|127\.0\.0\.1|\[::1\])$/.test(self.location.hostname);
  const [title, text] = here
    ? ["CutLoop isn't running", "Open it on this computer and this page will carry on by itself."]
    : ["CutLoop isn't running on your PC", "The PC may be off or asleep, or CutLoop may be closed. This page keeps checking and opens by itself."];
  const page = `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>CutLoop</title>
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="theme-color" content="#24101d">
<style>
body{margin:0;background:#24101d;color:#fdeee4;font:17px/1.5 "Segoe UI",system-ui,sans-serif;color-scheme:dark}
main{max-width:420px;margin:16vh auto;padding:0 20px;display:grid;gap:14px;justify-items:start}
h1{font-size:32px;line-height:1.1;margin:0}p{margin:0}
button{min-height:46px;padding:0 20px;border:0;border-radius:10px;background:#ff5b38;color:#240a05;font:inherit;font-weight:650;cursor:pointer}
button:focus-visible{outline:3px solid #f6e3cf;outline-offset:2px}
</style>
</head>
<body>
<main><h1>${title}</h1><p>${text}</p><button type="button">Try now</button></main>
<script>
const look = () => fetch("/health").then((r) => { if (r.ok) location.reload(); }).catch(() => {});
document.querySelector("button").onclick = () => location.reload();
setInterval(() => { if (!document.hidden) look(); }, 5000);
document.addEventListener("visibilitychange", () => { if (!document.hidden) look(); });
</script>
</body>
</html>`;
  return new Response(page, { status: 503, headers: { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store" } });
}
