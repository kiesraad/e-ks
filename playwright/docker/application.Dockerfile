FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979

# debian:trixie-slim ships without a CA trust store, but eks needs one: it
# builds a TLS-capable reqwest client at startup (for the BRP client), and
# without ca-certificates that initialization panics before eks can bind a
# port. curl is here for the compose healthcheck below.
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app
USER nobody
CMD ["/app/eks"]
