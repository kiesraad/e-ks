FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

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
