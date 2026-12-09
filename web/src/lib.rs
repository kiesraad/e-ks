//! WebAssembly entry point of the browser build: what the service worker
//! (`www/sw.js`) runs. It only passes requests and records on to [`Browser`].
//!
//! Build with `bin/build-web`; see `web/README.md`.

use eks::browser::Browser;
use js_sys::{Array, Uint8Array};
use wasm_bindgen::prelude::*;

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
pub struct App(Browser);

#[wasm_bindgen]
impl App {
    /// Start over the stored `records`, an array of `[key, Uint8Array]`
    /// pairs, or nothing when they cannot be read. The application answers
    /// when `secret` is the one they were written under.
    pub async fn open(secret: Option<String>, records: Option<Array>) -> App {
        let pair = |record: JsValue| {
            let record = Array::from(&record);
            // Anything else is not what the worker stored: it will not decrypt.
            let value = record.get(1).dyn_ref().map(Uint8Array::to_vec);
            (
                record.get(0).as_string().unwrap_or_default(),
                value.unwrap_or_default(),
            )
        };
        let records = records.map(|records| records.iter().map(pair).collect());

        let (browser, unreadable) = Browser::open(secret, records).await;
        if let Some(err) = unreadable {
            error(&err.to_string());
        }
        App(browser)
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

        let reply = self.0.handle(&method, &url, headers, body).await;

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
            reply.secret.map_or(JsValue::NULL, JsValue::from),
            reply.erase.into(),
        ])
    }
}
