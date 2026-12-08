//! WebAssembly entry point of the browser build: a thin wrapper that lets the
//! service worker (`www/sw.js`) drive [`BrowserApp`].
//!
//! Build with `bin/build-web`; see `web/README.md`.

use eks::browser::BrowserApp;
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
pub struct App(BrowserApp);

#[wasm_bindgen]
impl App {
    /// Start over the stored `records`, an array of `[key, Uint8Array]`
    /// pairs encrypted under `secret`. Fails when they cannot be read.
    #[wasm_bindgen(constructor)]
    pub fn new(secret: &str, election: &str, records: Array) -> Result<App, JsError> {
        let records = records.iter().map(|record| {
            let record = Array::from(&record);
            let key = record.get(0).as_string().unwrap_or_default();
            (key, Uint8Array::new(&record.get(1)).to_vec())
        });
        BrowserApp::start(secret, election, records)
            .map(App)
            .map_err(|err| JsError::new(&err.to_string()))
    }

    /// Answer a request; `headers` is an array of `[name, value]` pairs.
    ///
    /// Resolves to `[status, headers, body, records]`. The records are new
    /// `[key, Uint8Array]` pairs to store before the response is shown.
    pub async fn handle(
        &self,
        method: String,
        url: String,
        headers: Array,
        body: Vec<u8>,
    ) -> Array {
        let headers = headers.iter().map(|header| {
            let header = Array::from(&header);
            let text = |index| header.get(index).as_string().unwrap_or_default();
            (text(0), text(1))
        });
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

        Array::of4(
            &reply.status.into(),
            &headers,
            &Uint8Array::from(reply.body.as_ref()),
            &records,
        )
    }
}
