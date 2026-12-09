//! The key of the stored data: the pages that hand out a new one and ask for
//! it while no tab has it, and what they have the embedder do.
//!
//! The user keeps the key. What the tabs keep and the records are encrypted
//! under is a secret derived from it.

use askama::Template;
use url::form_urlencoded;

use super::Reply;
use crate::{
    Context, Locale, LocaleValues, app::common_router::CONTENT_SECURITY_POLICY, filters,
    store::Record, utils::sha256_hex,
};

/// No I, O, 0 or 1: easy to mix up when read from paper.
const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
/// Characters of 5 bits each: 120 bits.
const LENGTH: usize = 24;

const PAGE_HEADERS: [(&str, &str); 5] = [
    ("content-type", "text/html; charset=utf-8"),
    ("cache-control", "no-store"),
    ("content-security-policy", CONTENT_SECURITY_POLICY),
    // The forms are checked by where they come from (see `own_page`).
    ("referrer-policy", "same-origin"),
    ("x-content-type-options", "nosniff"),
];

/// Hands out a new key when there is one, asks for the user's otherwise.
#[derive(Template)]
#[template(path = "pg/common/pages/browser_key.html")]
struct Page {
    new_key: Option<String>,
    unreadable: bool,
    wrong: bool,
}

/// Answer a request while no tab has the key of what is `stored` (`None`
/// when that cannot be read).
pub(super) fn answer(
    stored: Option<&[Record]>,
    method: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Reply {
    let header = |name: &str| {
        let (_, value) = headers.iter().find(|(key, _)| key == name)?;
        Some(value.as_str())
    };
    let field = |name: &str| {
        let (_, value) = form_urlencoded::parse(body).find(|(key, _)| key == name)?;
        Some(value.into_owned())
    };
    let records = stored.filter(|records| !records.is_empty());

    let page = |wrong| {
        // The language chosen in the application is stored encrypted.
        let english = header("accept-language").is_some_and(|language| !language.starts_with("nl"));
        let locale = if english { Locale::En } else { Locale::Nl };
        let page = Page {
            new_key: records.is_none().then(new_key),
            unreadable: stored.is_none(),
            wrong,
        };
        let html = page.render_with_values(&LocaleValues { locale });
        reply(200, &PAGE_HEADERS, html.unwrap_or_default())
    };
    if method != "POST" {
        return page(false);
    }
    // These pages have no secret to make a CSRF token of: a form counts only
    // when it comes from a page of this application.
    // shortcut: needs a browser that sends referrers; a stored token if not.
    let Some(back) = own_page(header("referer"), header("host")) else {
        return redirect("/");
    };

    let (secret, erase) = if field("erase_all").is_some() {
        (None, true)
    } else if let (Some(key), Some(records)) = (field("key"), records) {
        let secret = secret_of(&key);
        if !super::is_secret_of(&secret, records) {
            return page(true);
        }
        (Some(secret), false)
    } else if let Some(key) = field("new_key")
        // Not over stored data: the page was shown before there was any.
        && records.is_none()
        && normalized(&key).len() == LENGTH
    {
        (Some(secret_of(&key)), true)
    } else {
        // A form of another page: what it sent is lost, the page is loaded again.
        (None, false)
    };
    Reply {
        secret,
        erase,
        ..redirect(&back)
    }
}

fn reply(status: u16, headers: &[(&str, &str)], body: String) -> Reply {
    Reply {
        status,
        headers: headers
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect(),
        body: body.into(),
        ..Reply::default()
    }
}

fn redirect(path: &str) -> Reply {
    reply(303, &[("location", path)], String::new())
}

/// The path of the page a request came from, when that is a page of this
/// application.
fn own_page(referer: Option<&str>, host: Option<&str>) -> Option<String> {
    let (authority, path) = referer?.split_once("://")?.1.split_once('/')?;
    (Some(authority) == host).then(|| format!("/{path}"))
}

/// A new key, in groups of four.
fn new_key() -> String {
    // 256 is a multiple of 32, so every character is as likely as the others.
    let characters =
        rand::random::<[u8; LENGTH]>().map(|byte| char::from(ALPHABET[usize::from(byte % 32)]));
    let groups: Vec<String> = characters.chunks(4).map(String::from_iter).collect();
    groups.join("-")
}

/// A key as typed: neither case nor separators matter.
fn normalized(key: &str) -> String {
    key.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|character| character.to_ascii_uppercase())
        .collect()
}

/// What the tabs keep and the records are encrypted under: never the key.
fn secret_of(key: &str) -> String {
    sha256_hex(format!("e-KS browser key:{}", normalized(key)).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::{super::Browser, *};

    const KEY: &str = "ABCD-EFGH-JKLM-NPRS-TUVW-2345";

    fn send(stored: Option<&[Record]>, method: &str, referer: &str, form: &str) -> Reply {
        let headers = [("host", "eks.test"), ("referer", referer)]
            .map(|(name, value)| (name.to_string(), value.to_string()));
        answer(stored, method, &headers, form.as_bytes())
    }

    /// Post a form of the key page.
    fn post(stored: Option<&[Record]>, form: &str) -> Reply {
        send(stored, "POST", "https://eks.test/page?x=1", form)
    }

    fn body(outcome: &Reply) -> String {
        String::from_utf8_lossy(&outcome.body).into_owned()
    }

    fn changes_nothing(outcome: &Reply) -> bool {
        outcome.secret.is_none() && !outcome.erase
    }

    /// The records of an application started under [`KEY`].
    async fn records() -> Vec<Record> {
        let (app, _) = Browser::open(Some(secret_of(KEY)), Some(Vec::new())).await;
        let reply = app.handle("GET", "/", Vec::new(), Vec::new()).await;
        assert!(!reply.records.is_empty());
        reply.records
    }

    /// The value the first version of the start page derived in JavaScript.
    #[test]
    fn a_key_as_typed_gives_the_same_secret() {
        assert_eq!(
            secret_of("abcd efgh-JKLM-nprs-tuvw-2345"),
            "e14f627f4a7c7322beab8ae47127e541a5c8a4ac8fc9b0064f1ed554ff22868e"
        );
    }

    #[test]
    fn a_first_visit_hands_out_a_key_to_start_under() {
        let shown = send(Some(&[]), "GET", "", "");
        let page = body(&shown);
        let marker = r#"name="new_key" value=""#;
        let start = page.find(marker).expect("new key") + marker.len();
        let key = &page[start..start + LENGTH + 5];

        assert_eq!(shown.status, 200);
        assert!(changes_nothing(&shown));
        assert_eq!(normalized(key).len(), LENGTH, "{key}");
        assert!(
            key.bytes()
                .all(|byte| byte == b'-' || ALPHABET.contains(&byte))
        );

        let started = post(Some(&[]), &format!("new_key={key}"));

        assert_eq!(started.status, 303);
        assert_eq!(started.headers[0].1, "/page?x=1");
        assert_eq!(started.secret, Some(secret_of(key)));
        assert!(started.erase);
        // Too short to be a key of this page.
        assert!(changes_nothing(&post(Some(&[]), "new_key=ABCD")));
    }

    #[test]
    fn unreadable_data_can_only_be_erased() {
        let shown = send(None, "GET", "", "");

        assert!(body(&shown).contains(r#"id="broken""#));
        assert!(post(None, &format!("new_key={KEY}")).erase);
    }

    #[tokio::test]
    async fn stored_data_asks_for_its_key() {
        let records = records().await;
        let stored = Some(records.as_slice());

        assert!(body(&send(stored, "GET", "", "")).contains(r#"id="locked""#));

        let wrong = post(stored, "key=AAAA-AAAA-AAAA-AAAA-AAAA-AAAA");
        assert!(body(&wrong).contains(r#"id="wrong""#));
        assert!(changes_nothing(&wrong));

        let right = post(stored, "key=abcd+efgh+jklm+nprs+tuvw+2345");
        assert_eq!(right.secret, Some(secret_of(KEY)));
        assert!(!right.erase);

        // A page from before there was data does not start over it.
        assert!(changes_nothing(&post(stored, &format!("new_key={KEY}"))));
        let erased = post(stored, "key=&erase_all=true");
        assert!(erased.secret.is_none() && erased.erase);
    }

    #[tokio::test]
    async fn a_form_from_elsewhere_changes_nothing() {
        let records = records().await;
        let stored = Some(records.as_slice());

        for referer in ["https://evil.test/page", "https://eks.test.evil.test/", ""] {
            for form in ["erase_all=true", &format!("key={KEY}")] {
                let outcome = send(stored, "POST", referer, form);

                assert_eq!(outcome.status, 303, "{referer}");
                assert!(changes_nothing(&outcome), "{referer} {form}");
            }
        }
    }
}
