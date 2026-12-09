// Service worker of the browser build. It runs the application (WebAssembly,
// see web/src/lib.rs) and answers the page's requests with it, so nothing the
// user enters leaves the browser.
//
// The application keeps its state in memory, and the browser stops an idle
// worker within a minute. What survives are the encrypted records it hands
// back with every response: they go to IndexedDB, and to the application
// again on the next start. Their key lives in the sessionStorage of the open
// tabs (see key.js), which a worker cannot read: after a restart it asks them
// for it. Once the tabs are closed nobody has the key, and what is stored is
// dropped on the next visit.

importScripts("/config.js", "/eks_web.js");

// Not answered by the application: the worker's own files and the frontend bundle.
const STATIC = /^\/(static\/|(sw|boot|key|config|eks_web)\.js$|index\.html$|eks_web_bg\.wasm$)/;
// Statuses a Response may not carry a body with.
const NULL_BODY = new Set([101, 204, 205, 304]);

// The files the application needs after its start, kept per build so the site
// works without a network. The worker's own scripts are kept by the browser.
const CACHE = `eks-${self.EKS_BUILD}`;

// Files that are not kept (another build's) come from the network.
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
// In memory only; the open tabs keep it for when the worker restarts.
let key;

const pages = () => self.clients.matchAll({ type: "window", includeUncontrolled: true });

// Ask the open tabs (key.js); resolves with the first answer that is not empty.
async function ask(message) {
  const tabs = await pages();
  return new Promise((resolve) => {
    let waiting = tabs.length;
    if (waiting === 0) {
      resolve(null);
    }
    for (const tab of tabs) {
      const { port1, port2 } = new MessageChannel();
      port1.onmessage = ({ data }) => {
        waiting -= 1;
        if (data || waiting === 0) {
          resolve(data);
        }
      };
      tab.postMessage(message, [port2]);
    }
    // A tab that is frozen or still loading does not answer.
    setTimeout(() => resolve(null), 1000);
  });
}

class NoKey extends Error {}

async function secret() {
  key ??= await ask("key");
  if (!key) {
    throw new NoKey();
  }
  return key;
}

self.addEventListener("message", (event) => {
  const [port] = event.ports;
  // A tab opened next to another one asks for the key.
  if (event.data === "key") {
    port.postMessage(key ?? null);
    return;
  }
  // boot.js hands over the key of its tab; a `fresh` one it has just made,
  // so what is stored can never be read again.
  const { key: handed, fresh } = event.data;
  if (fresh || handed !== key) {
    key = handed;
    app = undefined;
  }
  event.waitUntil(
    (async () => {
      if (fresh) {
        await clearRecords();
        // Tabs that still hold the previous key would start the application with it.
        for (const tab of await pages()) {
          tab.postMessage({ key });
        }
      }
      port.postMessage(null);
    })(),
  );
});

async function start() {
  const secretKey = await secret();
  await wasm_bindgen({ module_or_path: cached("/eks_web_bg.wasm") });
  return new wasm_bindgen.App(secretKey, self.EKS_ELECTION, await readRecords());
}

async function erase() {
  app = undefined;
  key = undefined;
  await clearRecords();
  // The tabs forget the key; the next page makes a new one.
  await ask({ key: null });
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
    // No tab has the key: the first page makes one, then loads this page again.
    if (error instanceof NoKey && request.mode === "navigate" && request.method === "GET") {
      return cached("/index.html");
    }
    return new Response("De toepassing kon dit verzoek niet verwerken. Laad de pagina opnieuw.", {
      status: 500,
      headers: { "content-type": "text/plain; charset=utf-8" },
    });
  }
}
