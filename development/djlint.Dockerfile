FROM python:3.13-slim@sha256:168d3a5d10f2152f8e8d77b6843ac82c22a846cfefeef7afdf9aa630404e82a7

ARG UID=1000
ARG GID=1000

ENV PYTHONDONTWRITEBYTECODE=1 \
    PIP_DISABLE_PIP_VERSION_CHECK=1

WORKDIR /work/

RUN addgroup --system --gid "${GID}" djlint \
    && adduser --system --uid "${UID}" --ingroup djlint --home /home/djlint djlint \
    && chown -R djlint:djlint /work \
    && pip install --no-cache-dir --only-binary :all: "djlint==1.39.2"

USER djlint

CMD ["djlint", "--ignore=H025", "--reformat", "--lint", "--extension=html", "--indent=2", "templates"]
