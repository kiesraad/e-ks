# Browser build

The political group section of e-KS, running entirely in the browser: no
server, no login, no database. A user can enter candidate lists and download
the documents. Nothing they enter leaves their browser.

## Build and serve

```bash
bin/build-web                 # for EK27
ELECTION=PS27 bin/build-web   # any value DEFAULT_ELECTION accepts
```

The result is `web/dist`: static files for any web server. Needs the
`wasm32-unknown-unknown` target (`rustup target add wasm32-unknown-unknown`);
the matching `wasm-bindgen` CLI is installed into `target/web-tools`.

To try it locally:

```bash
python3 -m http.server 8377 --bind 127.0.0.1 --directory web/dist
```

Hosting notes:

- Serve over https. Safari keeps the key cookie on https only, also on
  localhost; without it the application refuses to start.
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
- There is one election, fixed at build time, and one local user.
- On its install the worker stores the application and the frontend bundle
  (Cache Storage, one cache per build), so after the first visit the site works
  without a network. Only a forced reload still needs the host.

## Storage

- Every change is an event, as on the server. Each one is encrypted
  (AES-256-GCM) inside the application and stored in IndexedDB before the
  response is returned.
- The key is 32 random bytes in the session cookie `eks-key`, made on the first
  visit. It never leaves the browser's cookie jar other than as a cookie on
  requests to the static host.
- When the worker starts and the cookie is gone (the browser was closed), the
  stored data is unreadable: it is erased and the user starts empty.
- "Gegevens wissen" in the menu erases the stored data and the key on request.
- Data that cannot be read for another reason, such as events written by an
  older version, leads to that same erase page. There is no migration.

A browser that restores its session at startup also restores session cookies,
and with them the data.

## Tests

The Rust side is tested natively (`src/app/browser.rs`, `src/store/journal.rs`).
The Playwright specs run against a served `web/dist`:

```bash
cd playwright
PLAYWRIGHT_TEST_BASE_URL=http://127.0.0.1:8377 EKS_BROWSER_BUILD=1 \
  npx playwright test browser-build e2e --project=chromium --project=firefox
```

WebKit needs an https origin for these. Specs that use a login or the CSB
section do not apply.
