//! WebAssembly entry point of the browser build: what the service worker
//! (`www/sw.js`) runs. It answers with the application ([`BrowserApp`]) once
//! it has the key of the stored data, and with the key pages (`key.rs`)
//! until then.
//!
//! Build with `bin/build-web`; see `web/README.md`.

mod key;

use eks::browser::BrowserApp;
use js_sys::{Array, Uint8Array};
use key::Outcome;
use wasm_bindgen::prelude::*;

/// A stored record: its key and its encrypted value.
type Record = (String, Vec<u8>);

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = console)]
    fn error(message: &str);
}

/// Show panics in the console; without this they are a bare `unreachable`.
#[wasm_bindgen(start)]
fn init() {
    std::panic::set_hook(Box::new(|info| error(&info.to_string())));
}

#[wasm_bindgen]
pub struct App(State);

enum State {
    /// The application, and the secret its records are encrypted under.
    Open(BrowserApp, String),
    /// No tab has the key of what is stored (`None`: that cannot be read).
    Shut(Option<Vec<Record>>),
}

#[wasm_bindgen]
impl App {
    /// Start over the stored `records`, an array of `[key, Uint8Array]`
    /// pairs, or nothing when they cannot be read. The application answers
    /// when `secret` is the one they were written under.
    #[wasm_bindgen(constructor)]
    pub fn new(secret: Option<String>, records: Option<Array>) -> App {
        let pair = |record: JsValue| {
            let record = Array::from(&record);
            // Anything else is not what the worker stored: it will not decrypt.
            let value = record.get(1).dyn_ref().map(Uint8Array::to_vec);
            (
                record.get(0).as_string().unwrap_or_default(),
                value.unwrap_or_default(),
            )
        };
        let records: Option<Vec<Record>> =
            records.map(|records| records.iter().map(pair).collect());

        let open = secret.zip(records.clone()).and_then(|(secret, records)| {
            BrowserApp::start(&secret, records)
                .inspect_err(|err| error(&err.to_string()))
                .ok()
                .map(|app| State::Open(app, secret))
        });
        App(open.unwrap_or(State::Shut(records)))
    }

    /// Answer a request; `headers` is an array of `[name, value]` pairs.
    ///
    /// Resolves to `[status, headers, body, records, secret, erase]`. Before
    /// the response is shown the worker erases everything stored if `erase`,
    /// stores the records (new `[key, Uint8Array]` pairs), and has the tabs
    /// keep `secret`, or forget theirs when it is null.
    pub async fn handle(
        &self,
        method: String,
        url: String,
        headers: Array,
        body: Vec<u8>,
    ) -> Array {
        let headers: Vec<(String, String)> = headers
            .iter()
            .map(|header| {
                let header = Array::from(&header);
                let text = |index| header.get(index).as_string().unwrap_or_default();
                (text(0), text(1))
            })
            .collect();

        let Outcome {
            reply,
            secret,
            erase,
        } = match &self.0 {
            State::Open(app, secret) => {
                let reply = app.handle(&method, &url, headers, body).await;
                // How the application logs out: nobody keeps the secret.
                let logout = reply
                    .headers
                    .iter()
                    .any(|(name, _)| name == "clear-site-data");
                Outcome {
                    reply,
                    secret: (!logout).then(|| secret.clone()),
                    erase: false,
                }
            }
            State::Shut(stored) => key::answer(stored.as_deref(), &method, &headers, &body),
        };

        let pair = |name: &str, value: JsValue| JsValue::from(Array::of2(&name.into(), &value));
        let headers: Array = reply
            .headers
            .iter()
            .map(|(name, value)| pair(name, value.into()))
            .collect();
        let records: Array = reply
            .records
            .iter()
            .map(|(key, value)| pair(key, Uint8Array::from(value.as_slice()).into()))
            .collect();

        Array::from_iter([
            reply.status.into(),
            headers.into(),
            Uint8Array::from(reply.body.as_ref()).into(),
            records.into(),
            secret.map_or(JsValue::NULL, JsValue::from),
            erase.into(),
        ])
    }
}
