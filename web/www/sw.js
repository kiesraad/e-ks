// Service worker of the browser build. It runs the application (WebAssembly,
// see web/src/lib.rs) and answers the page's requests with it, so nothing the
// user enters leaves the browser. It decides nothing itself: the application
// says what to store, erase and keep.
//
// The application keeps its state in memory, and the browser stops an idle
// worker within a minute. What survives are the encrypted records it hands
// back with every response: they go to IndexedDB, and to the application
// again on the next start. They are encrypted under a secret derived from a
// key only the user has. The open tabs keep it in their sessionStorage (see
// key.js), which a worker cannot read: after a restart it asks them for it.
// Once the tabs are closed nobody has it, and the application asks the user.

importScripts("/config.js", "/eks_web.js");

// Not answered by the application: the worker's own files and the frontend bundle.
const STATIC = /^\/(static\/|(sw|boot|key|config|eks_web)\.js$|index\.html$|eks_web_bg\.wasm$)/;
// Statuses a Response may not carry a body with.
const NULL_BODY = new Set([101, 204, 205, 304]);

// The files the application needs after its start, kept per build so the site
// works without a network. The worker's own scripts are kept by the browser.
const CACHE = `eks-${self.EKS_BUILD}`;

// Files that are not kept (another build's, or the cache was cleared) come
// from the network.
const cached = async (path) =>
  (await caches
    .open(CACHE)
    .then((cache) => cache.match(path))
    .catch(() => undefined)) ?? fetch(path);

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

// Forget the connection, so the next use opens a new one.
function closeDatabase() {
  database?.then((connection) => connection.close()).catch(() => {});
  database = undefined;
}

function open() {
  database ??= new Promise((resolve, reject) => {
    const request = indexedDB.open("eks", 1);
    request.onupgradeneeded = () => request.result.createObjectStore("records");
    request.onsuccess = () => {
      // The browser closes the connection when the user clears the site's
      // data, and wants it closed when the database is deleted. What the
      // application has in memory is then no longer what is stored.
      request.result.onclose = request.result.onversionchange = () => {
        closeDatabase();
        app = undefined;
      };
      resolve(request.result);
    };
    request.onerror = request.onblocked = () => reject(request.error);
  });
  return database;
}

async function transact(mode, work) {
  const transaction = (await open()).transaction("records", mode);
  const result = work(transaction.objectStore("records"));
  await new Promise((resolve, reject) => {
    transaction.oncomplete = resolve;
    transaction.onerror = transaction.onabort = () => reject(transaction.error);
  });
  return result;
}

// Run `work` on the record store in one transaction; resolves once committed.
// `work` may run twice: a connection that was closed fails on its next use.
async function records(mode, work) {
  try {
    return await transact(mode, work);
  } catch (error) {
    console.error(error);
    closeDatabase();
    return transact(mode, work);
  }
}

async function readRecords() {
  const [keys, values] = await records("readonly", (store) => [store.getAllKeys(), store.getAll()]);
  return keys.result.map((key, index) => [key, values.result[index]]);
}

const writeRecords = (pairs) =>
  records("readwrite", (store) => pairs.forEach(([key, value]) => store.put(value, key)));

// Erase everything that is stored, whatever state it is in.
async function clearRecords() {
  closeDatabase();
  await new Promise((resolve, reject) => {
    const request = indexedDB.deleteDatabase("eks");
    request.onsuccess = resolve;
    request.onerror = () => reject(request.error);
  });
}

// --- application ---

let app;
// The secret of the stored records, in memory only.
let key = null;

// Ask the open tabs (key.js); resolves with the first answer that is not empty.
async function ask(message) {
  const tabs = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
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

// Have the tabs keep `secret`, or forget theirs when there is none. The next
// request starts the application anew, with that secret.
async function keep(secret) {
  app = undefined;
  key = secret;
  await ask({ key });
}

self.addEventListener("message", (event) => {
  const [port] = event.ports;
  // A tab opened next to another one asks for the secret.
  if (event.data === "key") {
    port.postMessage(key);
  }
  // boot.js, for a page that keeps failing: without the secret the key page
  // answers, which can erase what is stored.
  if (event.data === "lock") {
    event.waitUntil(keep(null).then(() => port.postMessage(null)));
  }
});

// The application, and the secret it was started with.
async function start() {
  key ??= await ask("key");
  const secret = key;
  const load = (source) => wasm_bindgen({ module_or_path: source });
  // A damaged copy: take the host's.
  await load(cached("/eks_web_bg.wasm")).catch(() => load(fetch("/eks_web_bg.wasm")));
  // Without records the application offers to erase what cannot be read.
  const stored = await readRecords().catch((error) => {
    console.error(error);
    return null;
  });
  return [await wasm_bindgen.App.open(secret, stored), secret];
}

async function respond(request, url) {
  try {
    app ??= start();
    const [instance, started] = await app;

    // The browser adds these on the network only, and the application wants them.
    const headers = [...request.headers, ["host", url.host], ["accept-language", navigator.language]];
    if (request.referrer) {
      headers.push(["referer", request.referrer]);
    }
    const body = new Uint8Array(await request.arrayBuffer());

    const [status, replyHeaders, replyBody, written, secret, erase] = await instance.handle(
      request.method,
      url.pathname + url.search,
      headers,
      body,
    );

    // All of this before answering: the records are the only durable copy of
    // a change.
    if (erase) {
      await clearRecords();
    }
    if (written.length > 0) {
      await writeRecords(written).catch((error) => {
        // Logging out changes nothing, and has to work when storing does not.
        if (secret) {
          throw error;
        }
        console.error(error);
      });
    }
    if (erase || secret !== started) {
      await keep(secret);
    }

    return new Response(NULL_BODY.has(status) ? null : replyBody, { status, headers: replyHeaders });
  } catch (error) {
    console.error(error);
    // A panic leaves the instance unusable: start anew on the next request.
    app = undefined;
    // The first page loads this page again, and shows a way out when that
    // keeps failing.
    if (request.mode === "navigate" && request.method === "GET") {
      return cached("/index.html");
    }
    return new Response("De toepassing kon dit verzoek niet verwerken. Laad de pagina opnieuw.", {
      status: 500,
      headers: { "content-type": "text/plain; charset=utf-8" },
    });
  }
}
