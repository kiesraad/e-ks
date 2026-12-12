# MAX login for e-KS

This crate implements an OIDC client for [minvws/nl-rdo-max](https://github.com/minvws/nl-rdo-max).
Upstream has deprecated that repository. The development image pins revision
[`69d98ef`](https://github.com/minvws/nl-rdo-max/tree/69d98eff42859ded890660030cb7e55f542d0ddf).
Only use the mock with synthetic data. Anyone who can reach the mock can choose a BSN.

## Try it locally

After the usual [development setup](../README.md#development-setup), run the
following from the repository root with OpenSSL and Docker Compose available.

```sh
development/max/start.sh bin/dev
```

The script refreshes outdated development binaries without resetting the database.
It generates a client key pair and a local TLS certificate under `tmp/max/`,
starts MAX and Redis, and runs `bin/dev` with the MAX settings.
The client private key stays on the host. MAX receives its public certificate
and generates its own signing key on startup. Restarting MAX invalidates
in-flight logins.

1. Open [MAX discovery](https://127.0.0.1:8006/.well-known/openid-configuration)
   in your browser. For this local site only, accept the generated certificate
   after comparing its fingerprint with the one printed by the launcher or by
   `openssl x509 -in tmp/max/tls.crt -noout -fingerprint -sha256`.
2. Open [e-KS login](http://localhost:3000/login) and choose DigiD. Use
   `localhost` for e-KS and `127.0.0.1` for MAX so the two sites have separate
   cookies and the redirect matches the client registration.
3. Submit the mock BSN `999991772`. Select an election, log out, and sign in
   again with that BSN to return to the same election.

To stop the extra services, run `docker compose --profile max stop max max-redis`.
Running `bin/dev` directly without MAX variables retains the shared TVS mock.

## Registering an e-KS client

Set these variables in the e-KS process. Setting any MAX variable selects MAX.
Incomplete settings fail at startup. `DISABLE_AUTH_SERVICE=true` disables both
providers. No TVS configuration or SAML certificate bundle is required in MAX mode.

| Variable | Development value | Purpose |
| --- | --- | --- |
| `BASE_URL` | `http://localhost:3000` | Public e-KS origin. HTTPS is required except for loopback in a development build. |
| `MAX_ISSUER` | `https://127.0.0.1:8006` | HTTPS issuer origin, without a path. |
| `MAX_CLIENT_ID` | `eks` | Client registered in MAX. |
| `MAX_PRIVATE_KEY` | `tmp/max/client.key` | Path to the unencrypted RSA PEM for client authentication and UserInfo decryption. |
| `MAX_CA_CERT` | `tmp/max/tls.crt` | Optional PEM trust anchor used only for MAX, replacing system roots for that client. Omit for a publicly trusted issuer. |

See the [development registration](../development/max/clients.json). Register
`<BASE_URL>/oidc/callback` exactly, response type `code`, the e-KS public
certificate, `token_endpoint_auth_method: none` for PyOP and
`client_authentication_method: private_key_jwt` for MAX. Use the `cc` UserInfo
service with the appropriate DigiD method. Restrict mock methods to local
development. Publish the ID token and UserInfo signing keys in MAX's JWKS.
If the signing certificates differ, include the UserInfo certificate in
MAX's `certificates_directory`.

## Login and logout

- `POST /login` discovers MAX on first use and redirects to its authorization
  endpoint with scope `openid` and S256 PKCE. The browser holds a short-lived
  HttpOnly cookie. The shared pending-request store binds it to the random
  state and user agent.
- `GET /oidc/callback` consumes that binding once before exchanging the code.
  e-KS verifies the RS256 ID token and nonce, calls UserInfo with the access
  token, decrypts the JWE and verifies its inner RS256 signature. Both tokens
  must match the issuer and client, be current and identify the same subject.
- The [app handlers](../src/app/max.rs) check the BSN and the same minimum
  assurance level as direct TVS. Only the BSN feeds the existing stream ID
  derivation. The session contains no OIDC tokens.
- `POST /logout` ends the e-KS session locally. This MAX version advertises
  no end-session endpoint. The app mounts no SAML routes in MAX mode.

## Tests

```sh
cargo test -p max-auth-service
cargo test -p eks --lib app::max
# Include the upstream MAX mock and encrypted UserInfo exchange.
development/max/start.sh
cargo test -p max-auth-service docker_max_login -- --ignored
```
