// Service worker of the browser build. It runs the application (WebAssembly,
// see web/src/lib.rs) and answers the page's requests with it, so nothing the
// user enters leaves the browser.
//
// The application keeps its state in memory, and the browser stops an idle
// worker within a minute. What survives are the encrypted records it hands
// back with every response: they go to IndexedDB, and to the application
// again on the next start. Their key lives in a session cookie, so closing the
// browser leaves records nobody can read; they are dropped on the next visit.

importScripts("/config.js", "/eks_web.js");

const KEY_COOKIE = "eks-key";
// Not answered by the application: the worker's own files and the frontend bundle.
const STATIC = /^\/(static\/|(sw|boot|config|eks_web)\.js$|eks_web_bg\.wasm$)/;
// Statuses a Response may not carry a body with.
const NULL_BODY = new Set([101, 204, 205, 304]);

// The files the application needs after its start, kept per build so the site
// works without a network. The worker's own scripts are kept by the browser.
const CACHE = `eks-${self.EKS_BUILD}`;

// Files that are not kept (boot.js, another build's) come from the network.
const cached = async (path) => (await (await caches.open(CACHE)).match(path)) ?? fetch(path);

self.addEventListener("install", (event) =>
  event.waitUntil(
    caches
      .open(CACHE)
      // Past the HTTP cache, which may still hold the previous build's files.
      .then((cache) => cache.addAll(self.EKS_ASSETS.map((path) => new Request(path, { cache: "reload" }))))
      .then(() => self.skipWaiting()),
  ),
);
self.addEventListener("activate", (event) =>
  event.waitUntil(
    caches
      .keys()
      .then((names) => Promise.all(names.filter((name) => name !== CACHE).map((name) => caches.delete(name))))
      .then(() => self.clients.claim()),
  ),
);
self.addEventListener("fetch", (event) => {
  const url = new URL(event.request.url);
  if (url.origin !== location.origin) {
    return;
  }
  event.respondWith(STATIC.test(url.pathname) ? cached(event.request) : respond(event.request, url));
});

// --- records (IndexedDB) ---

let database;

function open() {
  database ??= new Promise((resolve, reject) => {
    const request = indexedDB.open("eks", 1);
    request.onupgradeneeded = () => request.result.createObjectStore("records");
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
  return database;
}

// Run `work` on the record store in one transaction; resolves once committed.
async function records(mode, work) {
  const transaction = (await open()).transaction("records", mode);
  const result = work(transaction.objectStore("records"));
  await new Promise((resolve, reject) => {
    transaction.oncomplete = resolve;
    transaction.onerror = transaction.onabort = () => reject(transaction.error);
  });
  return result;
}

async function readRecords() {
  const [keys, values] = await records("readonly", (store) => [store.getAllKeys(), store.getAll()]);
  return keys.result.map((key, index) => [key, values.result[index]]);
}

const writeRecords = (pairs) =>
  records("readwrite", (store) => pairs.forEach(([key, value]) => store.put(value, key)));

const clearRecords = () => records("readwrite", (store) => store.clear());

// --- application ---

let app;

async function secret() {
  const cookie = await cookieStore.get(KEY_COOKIE);
  if (cookie) {
    return cookie.value;
  }
  // No key (any more): what is stored can never be read again. Start fresh.
  await clearRecords();
  const bytes = crypto.getRandomValues(new Uint8Array(32));
  const value = Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
  // No expiry: a session cookie, gone when the browser closes.
  await cookieStore.set({ name: KEY_COOKIE, value, sameSite: "strict" });
  // A browser that does not keep the cookie (cookies blocked, or no https)
  // would lose everything each time the worker restarts: refuse to start.
  if ((await cookieStore.get(KEY_COOKIE))?.value !== value) {
    throw new KeyNotKept();
  }
  return value;
}

class KeyNotKept extends Error {}

async function start() {
  const key = await secret();
  await wasm_bindgen({ module_or_path: cached("/eks_web_bg.wasm") });
  return new wasm_bindgen.App(key, self.EKS_ELECTION, await readRecords());
}

async function erase() {
  app = undefined;
  await clearRecords();
  await cookieStore.delete(KEY_COOKIE);
}

async function respond(request, url) {
  try {
    app ??= start();
    const instance = await app;

    // The browser adds these on the network only, and the application wants them.
    const headers = [...request.headers, ["host", url.host]];
    if (request.referrer) {
      headers.push(["referer", request.referrer]);
    }
    const body = new Uint8Array(await request.arrayBuffer());

    const [status, replyHeaders, replyBody, written] = await instance.handle(
      request.method,
      url.pathname + url.search,
      headers,
      body,
    );

    // The application asks for its data to be erased this way (see
    // `erase_data.rs`); a worker's own response does not make the browser do it.
    if (replyHeaders.some(([name]) => name === "clear-site-data")) {
      await erase();
    } else if (written.length > 0) {
      // Before answering: the records are the only durable copy of the change.
      await writeRecords(written);
    }

    return new Response(NULL_BODY.has(status) ? null : replyBody, { status, headers: replyHeaders });
  } catch (error) {
    console.error(error);
    // A panic leaves the instance unusable: start anew on the next request.
    app = undefined;
    const message =
      error instanceof KeyNotKept
        ? "Deze toepassing bewaart de sleutel van uw gegevens in een cookie, maar uw browser slaat die niet op. Sta cookies voor deze website toe en laad de pagina opnieuw."
        : "De toepassing kon dit verzoek niet verwerken. Laad de pagina opnieuw.";
    return new Response(message, {
      status: 500,
      headers: { "content-type": "text/plain; charset=utf-8" },
    });
  }
}
