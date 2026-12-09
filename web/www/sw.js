// Service worker of the browser build. It runs the application (WebAssembly,
// see web/src/lib.rs) and answers the page's requests with it, so nothing the
// user enters leaves the browser.
//
// The application keeps its state in memory, and the browser stops an idle
// worker within a minute. What survives are the encrypted records it hands
// back with every response: they go to IndexedDB, and to the application
// again on the next start. Their key is derived from one only the user has
// (see boot.js) and lives in the sessionStorage of the open tabs (see key.js),
// which a worker cannot read: after a restart it asks them for it. Once the
// tabs are closed nobody has it, and the next visit asks the user.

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

// What is stored cannot be read at all, as with a database that lacks the
// record store: only erasing it helps, which boot.js offers.
class Broken extends Error {}

const broken = (error) => {
  console.error(error);
  throw new Broken();
};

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

// No tab has the key, or the stored data is not of the key they have.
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
  // boot.js asks what to show, logs out when nothing else works, erases
  // everything, or hands over the key the user made or entered.
  const commands = {
    state,
    lock: () => lock().then(() => "locked"),
    erase: () =>
      clearRecords()
        .then(lock)
        .then(() => "empty"),
  };
  const answer = (commands[event.data] ?? unlock)(event.data);
  event.waitUntil(
    answer
      .catch((error) => {
        console.error(error);
        return "error";
      })
      .then((result) => port.postMessage(result)),
  );
});

async function start() {
  const secretKey = await secret();
  await wasm_bindgen({ module_or_path: cached("/eks_web_bg.wasm") });
  const stored = await readRecords().catch(broken);
  try {
    return new wasm_bindgen.App(secretKey, stored);
  } catch (error) {
    // The application refuses a key the stored data was not written under.
    console.error(error);
    key = undefined;
    throw new NoKey();
  }
}

// "open": the application runs. "locked": data is stored, and no tab has its
// key. "empty": nothing is stored. "broken": what is stored cannot be read.
async function state() {
  try {
    app ??= start();
    await app;
    return "open";
  } catch (error) {
    app = undefined;
    if (error instanceof Broken) {
      return "broken";
    }
    if (!(error instanceof NoKey)) {
      throw error;
    }
  }
  try {
    const count = await records("readonly", (store) => store.count());
    return count.result > 0 ? "locked" : "empty";
  } catch (error) {
    console.error(error);
    return "broken";
  }
}

// Start with the key of boot.js. A `fresh` one it has just made, so what is
// stored can never be read again.
async function unlock({ key: handed, fresh }) {
  if (fresh) {
    await clearRecords();
  }
  key = handed;
  app = start();
  try {
    await app;
  } catch (error) {
    app = undefined;
    if (error instanceof NoKey) {
      return "locked";
    }
    throw error;
  }
  // The other tabs keep it too, for when the worker restarts.
  for (const tab of await pages()) {
    tab.postMessage({ key });
  }
  return "open";
}

// Logging out: the stored data stays, and nobody keeps its key.
async function lock() {
  app = undefined;
  key = undefined;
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

    // The application logs out this way (see `browser_logout.rs`).
    const logout = replyHeaders.some(([name]) => name === "clear-site-data");
    if (written.length > 0) {
      // Before answering: the records are the only durable copy of the change.
      // Logging out changes nothing, and has to work when storing does not.
      await writeRecords(written).catch((error) => {
        if (!logout) {
          throw error;
        }
        console.error(error);
      });
    }
    if (logout) {
      await lock();
    }

    return new Response(NULL_BODY.has(status) ? null : replyBody, { status, headers: replyHeaders });
  } catch (error) {
    console.error(error);
    // A panic leaves the instance unusable: start anew on the next request.
    app = undefined;
    // The first page sorts it out, then loads this page again: it asks for
    // the key, offers to erase what cannot be read, or shows a way out when
    // the page keeps failing.
    if (request.mode === "navigate" && request.method === "GET") {
      return cached("/index.html");
    }
    // What a form sent is lost: reloading a failed post would only repeat it,
    // so the page it came from is loaded.
    if ((error instanceof NoKey || error instanceof Broken) && request.mode === "navigate") {
      return Response.redirect(request.referrer || "/", 303);
    }
    return new Response("De toepassing kon dit verzoek niet verwerken. Laad de pagina opnieuw.", {
      status: 500,
      headers: { "content-type": "text/plain; charset=utf-8" },
    });
  }
}
