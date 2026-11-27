// Offline support: network first (so a new deploy shows up on the next load), the cache when offline
// or when the network is slow to answer.
const CACHE = 'sonicast-v2';
const FILES = ['./', 'index.html', 'sonicast.wasm', 'manifest.webmanifest', 'icon.svg', 'icon-192.png', 'icon-512.png', 'icon-maskable-512.png'];
const SLOW_MS = 4000;

self.addEventListener('install', e => e.waitUntil(caches.open(CACHE).then(c => c.addAll(FILES)).then(() => self.skipWaiting())));
self.addEventListener('activate', e => e.waitUntil(
  caches.keys().then(ks => Promise.all(ks.filter(k => k !== CACHE).map(k => caches.delete(k)))).then(() => self.clients.claim())));

self.addEventListener('fetch', e => {
  const req = e.request;
  if (req.method !== 'GET' || new URL(req.url).origin !== location.origin) return;
  e.respondWith(caches.open(CACHE).then(async c => {
    const fresh = fetch(req, { cache: 'no-cache' }).then(r => { if (r.ok) c.put(req, r.clone()); return r; });
    e.waitUntil(fresh.catch(() => {}));
    const hit = await c.match(req, { ignoreSearch: true });
    if (!hit) return fresh;
    // the network answer if it comes in time; otherwise (offline, slow) the cached copy
    const slow = new Promise(res => setTimeout(() => res(hit), SLOW_MS));
    return Promise.race([fresh.catch(() => hit), slow]);
  }));
});
