# syntax=docker/dockerfile:1

ARG RUST_VERSION=1.99.0

FROM --platform=$BUILDPLATFORM node:24.21.0-bookworm-slim AS node

FROM --platform=$BUILDPLATFORM rust:${RUST_VERSION}-slim-bookworm AS web-builder
ARG BUN_VERSION=1.4.2

RUN apt-get update \
    && apt-get install -y --no-install-recommends build-essential ca-certificates curl pkg-config unzip \
    && rm -rf /var/lib/apt/lists/*
COPY deploy/install-binaryen.sh /usr/local/bin/install-binaryen
RUN bash /usr/local/bin/install-binaryen /usr/local/bin \
    && curl -fsSL --retry 3 https://bun.com/install -o /tmp/install-bun \
    && BUN_INSTALL=/usr/local bash /tmp/install-bun "bun-v${BUN_VERSION}" \
    && rm /tmp/install-bun
RUN rustup target add wasm32-unknown-unknown \
    && cargo install --locked --version '=0.2.129' wasm-bindgen-cli \
    && cargo install --locked --version '=1.58.0' just

COPY --from=node /usr/local/bin/node /usr/local/bin/node

WORKDIR /src
COPY Cargo.toml Cargo.lock Justfile package.json bun.lock ./
COPY crates ./crates
COPY packages ./packages
COPY web ./web
# mobile is a bun workspace, and web imports mobile/plugins.ts. .dockerignore drops mobile/ios.
COPY mobile ./mobile
RUN just web-install web-build

FROM rust:${RUST_VERSION}-slim-bookworm AS release-builder
RUN apt-get update \
    && apt-get install -y --no-install-recommends build-essential ca-certificates pkg-config \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
# The demo shows these guides as documents.
COPY docs ./docs
COPY --from=web-builder /src/web/dist ./web/dist
RUN cargo build --release --locked --bin paraph

FROM debian:bookworm-slim AS runtime
LABEL org.opencontainers.image.title="Paraph" \
      org.opencontainers.image.description="Self-hosted collaborative Markdown editor with real-time redlines, review sign-off, and MCP agent access" \
      org.opencontainers.image.url="https://paraph.page" \
      org.opencontainers.image.source="https://github.com/mr-karan/paraph" \
      org.opencontainers.image.licenses="AGPL-3.0-only"
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl git \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 paraph \
    && useradd --uid 10001 --gid 10001 --no-create-home --shell /usr/sbin/nologin paraph \
    && install -d -o 10001 -g 10001 /data /data/attachments
COPY --from=release-builder /src/target/release/paraph /usr/local/bin/paraph

ENV PARAPH__SERVER__LISTEN=0.0.0.0:8080 \
    PARAPH__DB__URL=sqlite:///data/paraph.db?mode=rwc \
    PARAPH__STORAGE__DATA_DIR=/data/attachments
USER 10001:10001
WORKDIR /data
VOLUME ["/data"]
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
    CMD ["curl", "--fail", "--silent", "--show-error", "--max-time", "4", "http://127.0.0.1:8080/api/v1/health"]
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/paraph"]
CMD ["serve"]
