//! MAX uses RS256 for the ID token and inner UserInfo JWT. The latter is
//! wrapped in a compact RSA-OAEP / A128CBC-HS256 JWE for this client.
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use josekit::{jwe, jwk::JwkSet, jws, jwt};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::{B64, Error, MaxClient, Tokens, random};

fn now() -> Result<u64, Error> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| Error::Invalid)
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    Single(String),
    Multiple(Vec<String>),
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: Audience,
    sub: String,
    azp: Option<String>,
    exp: u64,
    nbf: Option<u64>,
    iat: Option<u64>,
    nonce: Option<String>,
    at_hash: Option<String>,
    bsn: Option<SecretString>,
    loa_authn: Option<String>,
}

impl MaxClient {
    pub(super) fn client_assertion(&self, audience: &str) -> Result<String, Error> {
        let issued = now()?;
        let payload = json!({
            "iss": self.client_id, "sub": self.client_id, "aud": audience,
            "iat": issued, "exp": issued + 60, "jti": random(),
        });
        jws::serialize_compact(
            payload.to_string().as_bytes(),
            &jws::JwsHeader::new(),
            &self.signer,
        )
        .map_err(|_| Error::Key)
    }

    fn verify(&self, keys: &JwkSet, signed: &[u8]) -> Result<Claims, Error> {
        // The untrusted header may only select a key from the issuer's JWKS.
        let header = jwt::decode_header(signed).map_err(|_| Error::Invalid)?;
        let kid = header
            .claim("kid")
            .and_then(|v| v.as_str())
            .ok_or(Error::Invalid)?;
        let matches = keys.get(kid);
        let [key] = matches.as_slice() else {
            return Err(Error::Invalid);
        };
        let verifier = jws::RS256
            .verifier_from_jwk(key)
            .map_err(|_| Error::Invalid)?;
        let (payload, _) =
            jws::deserialize_compact(signed, &verifier).map_err(|_| Error::Invalid)?;
        let claims: Claims = serde_json::from_slice(&payload).map_err(|_| Error::Invalid)?;
        let now = now()?;
        let audience_matches = match &claims.aud {
            Audience::Single(id) => id == &self.client_id,
            Audience::Multiple(ids) => ids.as_slice() == std::slice::from_ref(&self.client_id),
        };
        if claims.iss != self.issuer()
            || !audience_matches
            || claims.sub.is_empty()
            || claims.azp.as_ref().is_some_and(|id| id != &self.client_id)
            || claims.exp <= now
            || claims.nbf.is_some_and(|t| t > now)
            || claims.iat.is_some_and(|t| t > now + 30 || t >= claims.exp)
        {
            return Err(Error::Invalid);
        }
        Ok(claims)
    }

    pub(super) fn verify_id_token(
        &self,
        keys: &JwkSet,
        tokens: &Tokens,
        nonce: &str,
    ) -> Result<String, Error> {
        let claims = self.verify(keys, tokens.id_token.expose_secret().as_bytes())?;
        if claims.nonce.as_deref() != Some(nonce) || claims.iat.is_none() {
            return Err(Error::Invalid);
        }
        if let Some(hash) = claims.at_hash {
            let digest = Sha256::digest(tokens.access_token.expose_secret());
            if hash != B64.encode(&digest[..16]) {
                return Err(Error::Invalid);
            }
        }
        Ok(claims.sub)
    }

    pub(super) fn verify_userinfo(
        &self,
        keys: &JwkSet,
        subject: &str,
        encrypted: &[u8],
    ) -> Result<super::Identity, Error> {
        let raw = std::str::from_utf8(encrypted).map_err(|_| Error::Invalid)?;
        let (signed, _) = jwe::deserialize_compact_with_selector(raw, |header| {
            if header.content_encryption() == Some("A128CBC-HS256")
                && header.content_type() == Some("JWT")
                && header.compression().is_none()
            {
                Ok(Some(&self.decrypter))
            } else {
                Ok(None)
            }
        })
        .map_err(|_| Error::Invalid)?;
        let claims = self.verify(keys, &signed)?;
        if claims.sub != subject || claims.nbf.is_none() {
            return Err(Error::Invalid);
        }
        Ok(super::Identity {
            bsn: claims.bsn.ok_or(Error::Invalid)?,
            loa_authn: claims.loa_authn.ok_or(Error::Invalid)?,
        })
    }
}
