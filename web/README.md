# Browser build

The political group section of e-KS, running entirely in the browser: no
server, no login, no database. A user can enter candidate lists and download
the documents. Nothing they enter leaves their browser.

## Build and serve

```bash
bin/build-web
```

The result is `web/dist`: static files for any web server. Needs the
`wasm32-unknown-unknown` target (`rustup target add wasm32-unknown-unknown`);
the matching `wasm-bindgen` CLI is installed into `target/web-tools`.

To try it locally:

```bash
python3 -m http.server 8377 --bind 127.0.0.1 --directory web/dist
```

Hosting notes:

- Serve over https: browsers run a service worker only there, and on localhost.
- Serve `index.html` for paths that are not files, so a forced reload or a
  first visit on a deep link lands on the page that starts the worker.
- Do not cache `sw.js`, `config.js` and `eks_web.js` for long: a new deploy is
  picked up when one of them changes, and `config.js` does with every build.

## How it works

- `web/src/lib.rs` compiles the `eks` crate to WebAssembly. `build.rs` sets
  `cfg(web)` for that target, which leaves out what a browser cannot or need
  not run: the HTTP server, the auth-service, sessions with an expiry, the CSB
  section, the BRP client.
- `www/sw.js`, a service worker, answers every request of the site with that
  application (`eks::browser::BrowserApp`), except for the static files. The
  pages are the same server-rendered pages, forms and downloads.
- What the browser build adds to the application is in `src/app/browser.rs` of
  the `eks` crate: the decisions about what to store, erase and keep, the
  state (`browser/state.rs`) and the pages around the user's key
  (`browser/key.rs`). `web/src/lib.rs` only passes requests on. The JavaScript (`www/`) only calls what Rust cannot reach in a worker:
  the worker's events, Cache Storage, IndexedDB and the tabs.
- There is one local user and no login. The user chooses the election, and
  can switch between elections, as on the server.
- On its install the worker stores the application and the frontend bundle
  (Cache Storage, one cache per build), so after the first visit the site works
  without a network. Only a forced reload still needs the host.

## Storage

- Every change is an event, as on the server. Each one is encrypted
  (AES-256-GCM) inside the application and stored in IndexedDB before the
  response is returned.
- On the first visit the application shows the user a new key
  (`src/app/browser/key.rs`): 24 random characters (120 bits) in groups of four, without
  I, O, 0 and 1. The user has to keep it; it is stored nowhere.
- What encrypts the data is derived from that key (SHA-256, then HKDF in the
  application). The derived value sits in the `sessionStorage` of the tab
  (`www/key.js`) and is never sent to the host. A worker cannot read
  `sessionStorage`: when the browser has stopped it, the new instance asks the
  open tabs. A second tab gets the key from the worker.
- When no tab has the key (the browser was closed, or the user logged out with
  "Afmelden"), every page is answered by the key page. It asks for the key, or
  offers to erase everything and start over with a new key. That button
  erases at once.
- A wrong key is refused: the application checks it against a record it wrote
  under the right one.
- The key page has no secret to make a CSRF token of. Its forms count only
  when the browser says they come from a page of the site (the referrer).
- Data that cannot be read although the key is right, such as events written
  by an older version, leaves only the page that hands out a new key and
  starts over. Everything is read at the start. There is no migration.

### When what is stored is damaged

The user can always get back to a working, empty application:

- The browser closes the worker's database connection when the user clears
  the site's data. The worker then opens a new one and starts the application
  from what is stored now.
- A database that cannot be read at all (no record store, a newer version)
  makes the key page offer to erase it and start over with a new key.
  Starting over deletes the whole database, whatever state it is in.
- Records that are damaged show as a wrong key or as data that cannot be read;
  both pages offer to erase everything.
- A page that keeps failing for another reason ends on the start page
  (`www/index.html`, `www/boot.js`), with a link to the first page and a
  logout that works without the application. Logging out also works when
  storing fails.
- A failed form post is not repeated: the user sees an error and what was sent
  is not stored.
- When the stored copy of the application (Cache Storage) is missing or
  damaged, the worker takes it from the host. It does not repair the copy.

The key page and the start page are in Dutch or English, after the language
of the browser: the language chosen in the application is stored encrypted.

A browser that restores a closed tab or its last session also restores
`sessionStorage`: the user is then not asked for the key.

## Tests

The Rust side is tested natively (in `src/app/browser.rs`,
`src/app/browser/key.rs` and `src/store/journal.rs`).
The Playwright specs run against a served `web/dist`:

```bash
cd playwright
PLAYWRIGHT_TEST_BASE_URL=http://127.0.0.1:8377 EKS_BROWSER_BUILD=1 \
  npx playwright test browser-build e2e --project=chromium --project=firefox --project=webkit
```

Specs that use a login or the CSB
section do not apply.
