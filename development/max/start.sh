#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
# Old cached launchers stopped every running container, including MAX.
case "${1:-}" in
    bin/dev|./bin/dev|"$PWD/bin/dev") bin/init --build-only ;;
esac
mkdir -p tmp/max
if [ ! -f tmp/max/client.key ] || [ ! -f tmp/max/client.crt ]; then
    openssl req -x509 -newkey rsa:2048 -nodes -days 365 -subj /CN=eks-dev \
        -keyout tmp/max/client.key -out tmp/max/client.crt
fi
if [ ! -f tmp/max/tls.key ] || [ ! -f tmp/max/tls.crt ]; then
    openssl req -x509 -newkey rsa:2048 -nodes -days 365 -subj /CN=127.0.0.1 \
        -addext "subjectAltName=IP:127.0.0.1" -addext "basicConstraints=critical,CA:FALSE" \
        -keyout tmp/max/tls.key -out tmp/max/tls.crt
fi
docker compose up --wait --build max
echo "MAX is ready at https://127.0.0.1:8006/.well-known/openid-configuration"
echo "If your browser asks, compare the local certificate fingerprint below."
openssl x509 -in tmp/max/tls.crt -noout -fingerprint -sha256

# Optionally launch the usual development command with the MAX registration.
if [ "$#" -gt 0 ]; then
    export BIND_ADDRESS=127.0.0.1:3000
    export BASE_URL=http://localhost:3000
    export MAX_ISSUER=https://127.0.0.1:8006
    export MAX_CLIENT_ID=eks
    export MAX_PRIVATE_KEY="$PWD/tmp/max/client.key"
    export MAX_CA_CERT="$PWD/tmp/max/tls.crt"
    echo "Use http://localhost:3000/login with mock BSN 999991772."
    exec "$@"
fi
