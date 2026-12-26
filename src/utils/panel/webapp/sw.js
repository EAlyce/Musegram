/* Musegram Panel Service Worker — optimistic shell cache.
 * Telegram mini-app / browser: panel shell opens from cache instantly,
 * background revalidation downloads only changed files (ETag compare)
 * and notifies the page to reload once when an update lands.
 * API requests are never cached here (home data cache lives in app.js).
 */
const CACHE = "musegram-shell-v21";
const SHELL = ["/", "/index.html", "/app.js", "/styles.css", "/logo-circle.png"];

self.addEventListener("install", (e) => {
  e.waitUntil(
    caches.open(CACHE)
      .then((c) => Promise.allSettled(SHELL.map((u) => c.add(u))))
      .then(() => self.skipWaiting())
  );
});

self.addEventListener("activate", (e) => {
  e.waitUntil(
    caches.keys()
      .then((keys) => Promise.all(
        keys.filter((k) => k !== CACHE).map((k) => caches.delete(k))))
      .then(() => self.clients.claim())
      .then(() => notifyUpdated())
  );
});

async function notifyUpdated() {
  const clients = await self.clients.matchAll({ type: "window" });
  for (const client of clients) client.postMessage({ type: "shell-updated" });
}

async function staleWhileRevalidate(req, cacheKey) {
  const cache = await caches.open(CACHE);
  const cached = await cache.match(cacheKey);
  const network = fetch(req, { cache: "no-store" })
    .then(async (res) => {
      if (res && (res.ok || res.type === "opaque")) {
        const oldEtag = cached && cached.headers.get("etag");
        const newEtag = res.headers.get("etag");
        await cache.put(cacheKey, res.clone());
        if (cached && oldEtag && newEtag && oldEtag !== newEtag) {
          await notifyUpdated();
        }
      }
      return res;
    })
    .catch(() => null);
  // Network-first for the shell: a deployed update is visible on the
  // next open, never stuck behind a stale cached index/app.js.
  // Cache is only the offline fallback.
  const res = await network;
  if (!res && cached) return cached;
  if (res) return res;
  // Offline with no cache for this file: fall back to cached index for
  // navigations so the shell still opens.
  if (req.mode === "navigate") {
    const index = await cache.match("/index.html");
    if (index) return index;
  }
  return new Response("离线且无缓存", { status: 503, statusText: "Offline" });
}

self.addEventListener("fetch", (e) => {
  const req = e.request;
  if (req.method !== "GET") return;
  const url = new URL(req.url);

  if (url.origin === self.location.origin) {
    if (url.pathname.startsWith("/api/") || url.pathname === "/app-manifest.json") {
      return; // data: network only, never shell cache
    }
    if (req.mode === "navigate" || SHELL.includes(url.pathname)) {
      const key = req.mode === "navigate" ? "/index.html" : url.pathname;
      e.respondWith(staleWhileRevalidate(req, key));
      return;
    }
    return;
  }

  // Cross-origin shell dependencies (Telegram script, Material Icons):
  // cache-first with background refresh so repeat opens skip them.
  if (url.hostname === "telegram.org" ||
      url.hostname === "fonts.googleapis.com" ||
      url.hostname === "fonts.gstatic.com") {
    e.respondWith(staleWhileRevalidate(req, req.url));
  }
});
