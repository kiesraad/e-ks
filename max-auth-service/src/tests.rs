use std::time::{SystemTime, UNIX_EPOCH};

use josekit::{jwk::KeyPair, jws::JwsHeader};
use serde_json::{Value, json};

use super::*;

const CLIENT_KEY: &str = "../auth-service/fixtures/dv-encryption-1-key.pem";
const PROVIDER_KEY: &[u8] = include_bytes!("../../auth-service/fixtures/rd-signing-1-key.pem");

async fn client() -> MaxClient {
    let settings = Settings {
        issuer: "https://max.example".into(),
        base_url: "https://eks.example".into(),
        client_id: "eks".into(),
        private_key: CLIENT_KEY.into(),
        ca_cert: None,
    };
    let client = MaxClient::new(&settings, false).await.expect("test client");
    client
        .metadata
        .get_or_init(|| async {
            Metadata {
                issuer: settings.issuer,
                authorization_endpoint: "https://max.example/authorize".into(),
                token_endpoint: "https://max.example/token".into(),
                jwks_uri: "https://max.example/jwks".into(),
                userinfo_endpoint: "https://max.example/userinfo".into(),
            }
        })
        .await;
    client
}

#[test]
fn only_development_callbacks_can_use_loopback_http() {
    for url in ["http://localhost:3000", "http://127.0.0.1:3000"] {
        assert!(origin(url, true).is_ok());
        assert!(origin(url, false).is_err());
    }
    for url in [
        "http://max.example",
        "https://max.example/path",
        "https://*.example",
        "https://max.example;foo",
        "https://max.example?x",
        "https://user@max.example",
        "https://max.example#fragment",
    ] {
        assert!(origin(url, true).is_err());
    }
}

#[tokio::test]
async fn authorization_binds_state_cookie_user_agent_and_pkce() {
    let client = client().await;
    let (url, flow) = client.authorize().await.expect("authorization");
    assert_eq!(url.path(), "/authorize");
    let params: std::collections::HashMap<_, _> = url.query_pairs().collect();
    assert_eq!(params["redirect_uri"], "https://eks.example/oidc/callback");
    assert_eq!(params["response_type"], "code");
    assert_eq!(params["scope"], "openid");
    assert_eq!(params["nonce"], flow.nonce);
    assert_eq!(params["code_challenge_method"], "S256");
    assert_eq!(
        params["code_challenge"],
        B64.encode(Sha256::digest(flow.verifier.expose_secret()))
    );
    assert!(!url.as_str().contains(flow.verifier.expose_secret()));
    let restored = Flow::from_callback(&params["state"], &flow.cookie()).expect("cookie");
    let pending = flow.pending_id("ua");
    assert_eq!(pending, restored.pending_id("ua"));
    assert_ne!(pending, restored.pending_id("other"));
    let (_, second) = client.authorize().await.expect("second");
    let mixed = Flow::from_callback(&second.state, &flow.cookie()).expect("cookie");
    assert_ne!(pending, mixed.pending_id("ua"));
    assert_ne!(second.pending_id("ua"), mixed.pending_id("ua"));
    assert!(Flow::from_callback(&flow.state, "malformed").is_none());
}

fn keys() -> JwkSet {
    let mut keys = JwkSet::new();
    let mut key = jws::RS256
        .key_pair_from_pem(PROVIDER_KEY)
        .expect("key")
        .to_jwk_public_key();
    key.set_key_id("provider");
    keys.push_key(key);
    keys
}

fn signed(claims: &Value, pem: &[u8]) -> String {
    let mut header = JwsHeader::new();
    header.set_key_id("provider");
    let signer = jws::RS256.signer_from_pem(pem).expect("signer");
    jws::serialize_compact(claims.to_string().as_bytes(), &header, &signer).expect("signature")
}

fn claims() -> Value {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_secs();
    json!({"iss":"https://max.example", "aud":["eks"], "sub":"subject", "exp":now+60, "iat":now, "nonce":"nonce"})
}

#[tokio::test]
async fn id_token_requires_a_trusted_signature_and_matching_claims() {
    let client = client().await;
    let keys = keys();
    let verify = |jwt: String| {
        let tokens = Tokens {
            id_token: jwt.into(),
            access_token: "access".into(),
            token_type: "Bearer".into(),
        };
        client.verify_id_token(&keys, &tokens, "nonce")
    };
    assert_eq!(
        verify(signed(&claims(), PROVIDER_KEY)).expect("valid"),
        "subject"
    );
    assert!(
        verify(signed(
            &claims(),
            include_bytes!("../../auth-service/fixtures/dv-signing-1-key.pem")
        ))
        .is_err()
    );
    for (field, invalid) in [
        ("iss", json!("https://other.example")),
        ("aud", json!(["eks", "other"])),
        ("azp", json!("other")),
        ("sub", json!("")),
        ("exp", json!(1)),
        ("iat", Value::Null),
        ("nbf", json!(9999999999u64)),
        ("nonce", json!("other")),
        ("at_hash", json!("wrong")),
    ] {
        let mut payload = claims();
        payload[field] = invalid;
        assert!(verify(signed(&payload, PROVIDER_KEY)).is_err(), "{field}");
    }
}

#[tokio::test]
async fn only_signed_encrypted_userinfo_for_the_same_subject_is_accepted() {
    let client = client().await;
    let keys = keys();
    let pem = std::fs::read(CLIENT_KEY).expect("key");
    let public = jwe::RSA_OAEP
        .key_pair_from_pem(&pem)
        .expect("key")
        .to_pem_public_key();
    let encrypter = jwe::RSA_OAEP.encrypter_from_pem(public).expect("encrypter");
    let encrypt = |jwt: &str| {
        let mut header = jwe::JweHeader::new();
        header.set_content_encryption("A128CBC-HS256");
        header.set_content_type("JWT");
        jwe::serialize_compact(jwt.as_bytes(), &header, &encrypter).expect("encrypt")
    };
    let mut payload = claims();
    payload["aud"] = json!("eks");
    payload["iat"] = Value::Null;
    payload["nonce"] = Value::Null;
    payload["nbf"] = json!(1);
    payload["bsn"] = json!("999991772");
    payload["loa_authn"] = json!("http://eidas.europa.eu/LoA/substantial");
    let jwt = signed(&payload, PROVIDER_KEY);
    let encrypted = encrypt(&jwt);
    let verify = |subject, data: &str| client.verify_userinfo(&keys, subject, data.as_bytes());
    assert_eq!(
        verify("subject", &encrypted)
            .expect("verified")
            .bsn
            .expose_secret(),
        "999991772"
    );
    assert!(verify("other", &encrypted).is_err());
    assert!(verify("subject", &jwt).is_err());
    assert!(verify("subject", &encrypt(&signed(&payload, &pem))).is_err());
    payload["bsn"] = Value::Null;
    assert!(verify("subject", &encrypt(&signed(&payload, PROVIDER_KEY))).is_err());
}

/// Uses the actual MAX code, token endpoint, JWKS and encrypted UserInfo.
/// The only simulated step is submitting the synthetic BSN to its DigiD mock.
#[tokio::test]
#[ignore = "start development/max/start.sh first"]
async fn docker_max_login() -> Result<(), Box<dyn std::error::Error>> {
    let settings = Settings {
        issuer: "https://127.0.0.1:8006".into(),
        base_url: "http://localhost:3000".into(),
        client_id: "eks".into(),
        private_key: "../tmp/max/client.key".into(),
        ca_cert: Some("../tmp/max/tls.crt".into()),
    };
    let max = MaxClient::new(&settings, true).await?;
    let (url, flow) = max.authorize().await?;
    let form = max
        .http
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let relay = form
        .split_once(r#"name="RelayState" value=""#)
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(value, _)| value)
        .ok_or("missing MAX mock relay state")?;
    let url = Url::parse_with_params(
        &format!("{}/acs", max.issuer()),
        [
            ("RelayState", relay),
            ("SAMLart", "999991772"),
            ("mocking", "1"),
        ],
    )?;
    let response = max.http.get(url).send().await?;
    let location = response
        .headers()
        .get("location")
        .ok_or("missing callback")?;
    let callback = Url::parse(location.to_str()?)?;
    assert_eq!(callback.path(), CALLBACK);
    let params: std::collections::HashMap<_, _> = callback.query_pairs().collect();
    assert_eq!(params["state"], flow.state);
    let identity = max.authenticate(flow, &params["code"]).await?;
    assert_eq!(identity.bsn.expose_secret(), "999991772");
    assert_eq!(identity.loa_authn, "http://eidas.europa.eu/LoA/substantial");
    Ok(())
}
