//! OIDC authorization-code client for nl-rdo-max's `cc` UserInfo service.
//! The application stores the flow cookie and consumes its pending ID once.
//! Only a verified BSN crosses back into application session handling.

mod tokens;

use std::{path::PathBuf, time::Duration};

use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD as B64};
use josekit::{jwe, jwk::JwkSet, jws};
use reqwest::{Client, RequestBuilder, redirect::Policy};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::OnceCell;
use url::Url;

pub const CALLBACK: &str = "/oidc/callback";

#[derive(Debug, Clone)]
pub struct Settings {
    pub issuer: String,
    pub base_url: String,
    pub client_id: String,
    pub private_key: PathBuf,
    pub ca_cert: Option<PathBuf>,
}

/// Deliberately omit HTTP bodies, tokens, key material and upstream error text.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid MAX_ISSUER, MAX_CLIENT_ID or BASE_URL")]
    Config,
    #[error("cannot load MAX_PRIVATE_KEY as an RSA private key")]
    Key,
    #[error("cannot load MAX_CA_CERT as a PEM certificate")]
    Certificate,
    #[error("MAX is unavailable")]
    Unavailable,
    #[error("invalid MAX response")]
    Invalid,
}

#[derive(Deserialize)]
struct Metadata {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    userinfo_endpoint: String,
}

#[derive(Deserialize)]
struct Tokens {
    token_type: String,
    access_token: SecretString,
    id_token: SecretString,
}

pub struct MaxClient {
    http: Client,
    issuer: Url,
    redirect_uri: Url,
    client_id: String,
    metadata: OnceCell<Metadata>,
    signer: jws::alg::rsassa::RsassaJwsSigner,
    decrypter: jwe::alg::rsaes::RsaesJweDecrypter,
}

/// The front channel carries state, the HttpOnly cookie carries nonce and PKCE
/// verifier. Only their joint digest needs to be shared between app instances.
pub struct Flow {
    state: String,
    nonce: String,
    verifier: SecretString,
}

fn random() -> String {
    B64.encode(rand::random::<[u8; 32]>())
}

impl Flow {
    pub fn from_callback(state: &str, cookie: &str) -> Option<Self> {
        let (nonce, verifier) = cookie.split_once('.')?;
        if ![state, nonce, verifier]
            .iter()
            .all(|s| s.len() == 43 && B64.decode(s).is_ok())
        {
            return None;
        }
        Some(Self {
            state: state.into(),
            nonce: nonce.into(),
            verifier: verifier.into(),
        })
    }

    pub fn cookie(&self) -> String {
        format!("{}.{}", self.nonce, self.verifier.expose_secret())
    }

    pub fn pending_id(&self, user_agent_hash: &str) -> String {
        let binding = Sha256::new()
            .chain_update(&self.state)
            .chain_update(&self.nonce)
            .chain_update(self.verifier.expose_secret())
            .chain_update(user_agent_hash)
            .finalize();
        format!("max:{}", B64.encode(binding))
    }
}

fn origin(input: &str, allow_local_http: bool) -> Result<Url, Error> {
    let url = Url::parse(input).map_err(|_| Error::Config)?;
    let local = allow_local_http
        && url.scheme() == "http"
        && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if (!local && url.scheme() != "https")
        || input.strip_suffix('/').unwrap_or(input) != url.origin().ascii_serialization()
        || url.domain().is_some_and(|host| {
            !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
        })
    {
        return Err(Error::Config);
    }
    Ok(url)
}

impl MaxClient {
    pub async fn new(settings: &Settings, allow_local_http: bool) -> Result<Self, Error> {
        let issuer = origin(&settings.issuer, false)?;
        let mut redirect_uri = origin(&settings.base_url, allow_local_http)?;
        if settings.client_id.trim().is_empty() || issuer.origin() == redirect_uri.origin() {
            return Err(Error::Config);
        }
        redirect_uri.set_path(CALLBACK);
        let pem = SecretString::from(
            tokio::fs::read_to_string(&settings.private_key)
                .await
                .map_err(|_| Error::Key)?,
        );
        let mut http = Client::builder()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(10));
        if let Some(path) = &settings.ca_cert {
            let cert = tokio::fs::read(path)
                .await
                .map_err(|_| Error::Certificate)?;
            http = http.tls_certs_only([
                reqwest::Certificate::from_pem(&cert).map_err(|_| Error::Certificate)?
            ]);
        }
        Ok(Self {
            http: http.build().map_err(|_| Error::Config)?,
            issuer,
            redirect_uri,
            client_id: settings.client_id.clone(),
            metadata: OnceCell::new(),
            signer: jws::RS256
                .signer_from_pem(pem.expose_secret())
                .map_err(|_| Error::Key)?,
            decrypter: jwe::RSA_OAEP
                .decrypter_from_pem(pem.expose_secret())
                .map_err(|_| Error::Key)?,
        })
    }

    pub fn secure_cookie(&self) -> bool {
        self.redirect_uri.scheme() == "https"
    }

    pub fn issuer(&self) -> &str {
        self.issuer.as_str().trim_end_matches('/')
    }

    /// MAX publishes all endpoints on its own origin. Never send a code,
    /// assertion or bearer token elsewhere, including via an HTTP redirect.
    async fn discover(&self) -> Result<&Metadata, Error> {
        self.metadata
            .get_or_try_init(|| async {
                let url = format!("{}/.well-known/openid-configuration", self.issuer());
                let bytes = request(self.http.get(url)).await?;
                let metadata: Metadata =
                    serde_json::from_slice(&bytes).map_err(|_| Error::Invalid)?;
                if metadata.issuer != self.issuer() {
                    return Err(Error::Invalid);
                }
                for endpoint in [
                    &metadata.authorization_endpoint,
                    &metadata.token_endpoint,
                    &metadata.jwks_uri,
                    &metadata.userinfo_endpoint,
                ] {
                    let url = Url::parse(endpoint).map_err(|_| Error::Invalid)?;
                    if url.origin() != self.issuer.origin()
                        || url.fragment().is_some()
                        || url.query().is_some()
                        || !url.username().is_empty()
                        || url.password().is_some()
                    {
                        return Err(Error::Invalid);
                    }
                }
                Ok(metadata)
            })
            .await
    }

    pub async fn authorize(&self) -> Result<(Url, Flow), Error> {
        let metadata = self.discover().await?;
        let flow = Flow {
            state: random(),
            nonce: random(),
            verifier: random().into(),
        };
        let challenge = B64.encode(Sha256::digest(flow.verifier.expose_secret()));
        let mut url = Url::parse(&metadata.authorization_endpoint).map_err(|_| Error::Invalid)?;
        url.query_pairs_mut().extend_pairs([
            ("response_type", "code"),
            ("scope", "openid"),
            ("client_id", self.client_id.as_str()),
            ("redirect_uri", self.redirect_uri.as_str()),
            ("state", &flow.state),
            ("nonce", &flow.nonce),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ]);
        Ok((url, flow))
    }

    /// Call only after atomically consuming the browser's pending flow.
    pub async fn authenticate(&self, flow: Flow, code: &str) -> Result<Identity, Error> {
        let metadata = self.discover().await?;
        let assertion = self.client_assertion(&metadata.token_endpoint)?;
        let body = request(self.http.post(&metadata.token_endpoint).form(&[
            ("grant_type", "authorization_code"),
            ("client_id", self.client_id.as_str()),
            ("redirect_uri", self.redirect_uri.as_str()),
            ("code", code),
            ("code_verifier", flow.verifier.expose_secret()),
            (
                "client_assertion_type",
                "urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
            ),
            ("client_assertion", &assertion),
        ]))
        .await?;
        let tokens: Tokens = serde_json::from_slice(&body).map_err(|_| Error::Invalid)?;
        if !tokens.token_type.eq_ignore_ascii_case("bearer")
            || tokens.access_token.expose_secret().is_empty()
        {
            return Err(Error::Invalid);
        }

        // Load both signing keys together for each exchange, including after rotation.
        let keys = JwkSet::from_bytes(request(self.http.get(&metadata.jwks_uri)).await?)
            .map_err(|_| Error::Invalid)?;
        let subject = self.verify_id_token(&keys, &tokens, &flow.nonce)?;
        let encrypted = request(
            self.http
                .get(&metadata.userinfo_endpoint)
                .bearer_auth(tokens.access_token.expose_secret()),
        )
        .await?;
        self.verify_userinfo(&keys, &subject, &encrypted)
    }
}

async fn request(request: RequestBuilder) -> Result<Vec<u8>, Error> {
    let mut response = request.send().await.map_err(|_| Error::Unavailable)?;
    if response.status().is_server_error() {
        return Err(Error::Unavailable);
    }
    if !response.status().is_success() {
        return Err(Error::Invalid);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Unavailable)? {
        if bytes.len() + chunk.len() > 128 * 1024 {
            return Err(Error::Invalid);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// The application must enforce its own minimum assurance level and BSN format.
pub struct Identity {
    pub bsn: SecretString,
    pub loa_authn: String,
}

#[cfg(test)]
mod tests;
