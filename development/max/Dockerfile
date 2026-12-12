FROM python:3.12-bookworm@sha256:d1f53c761efb83cc3c238a8ee02e85384c7482f2b282fcbc817e5a38e3d55cd7
WORKDIR /max
RUN apt-get update && apt-get install -y --no-install-recommends libxmlsec1-dev pkg-config \
    && pip install --no-cache-dir poetry==2.2.1
ADD https://github.com/minvws/nl-rdo-max.git#69d98eff42859ded890660030cb7e55f542d0ddf /max
RUN poetry install --only main --no-root --no-interaction
COPY configure.py clients.json ./
CMD ["sh", "-c", "python configure.py && exec poetry run uvicorn app.application:create_fastapi_app --factory --host 0.0.0.0 --port 8006 --no-access-log --ssl-keyfile tls.key --ssl-certfile tls.crt"]
