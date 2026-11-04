# syntax=docker/dockerfile:1
# Rust production image. Build from the repository root so the workspace
# manifest, lockfile and ma3 crate are available:
#   docker build -f deploy/self-host/Dockerfile .
#
# The build is a real locked Cargo build against the toolchain exercised by CI
# and local testing (1.99.1). There is intentionally no dummy-source cache
# stage: the image always compiles the actual crate and its declared sources.
FROM rust:1.99.1-bookworm AS build
WORKDIR /src
# BuildKit/compose can pass HTTP(S)_PROXY as build args so Cargo reaches crates.io.
ARG HTTP_PROXY
ARG HTTPS_PROXY
ARG NO_PROXY
ARG http_proxy
ARG https_proxy
ARG no_proxy
COPY Cargo.toml Cargo.lock ./
COPY code/rust/ma3/Cargo.toml code/rust/ma3/Cargo.toml
COPY code/rust/ma3/src code/rust/ma3/src
RUN cargo build --release --locked --jobs 2 -p ma3 --bin ma3

# Publish the real native client binary at the layout consumed by
# MA3_RUST_DIST_DIR at runtime. The archive is a convenience mirror of
# deploy/rust/build-artifacts.sh for this image architecture.
RUN set -eux; \
    arch="$(uname -m)"; \
    case "$arch" in \
      x86_64) target="x86_64-unknown-linux-gnu" ;; \
      aarch64|arm64) target="aarch64-unknown-linux-gnu" ;; \
      *) echo "unsupported build architecture: $arch" >&2; exit 1 ;; \
    esac; \
    dist="/out/code/rust/dist/$target"; \
    mkdir -p "$dist"; \
    cp target/release/ma3 "$dist/ma3"; \
    chmod 0755 "$dist/ma3"; \
    cd "$dist"; \
    sha256sum ma3 > SHA256SUMS; \
    tar -czf "../ma3-client-$target.tar.gz" ma3 SHA256SUMS

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=build /src/target/release/ma3 /app/bin/ma3
COPY --from=build /out/code/rust/dist /app/code/rust/dist
COPY code/client /app/client
RUN mkdir -p /data
ENV MA3_CLIENT_DIR=/app/client \
    MA3_RUST_DIST_DIR=/app/code/rust/dist \
    MA3_LISTEN=0.0.0.0:8000 \
    MA3_BOOTSTRAP_KEY_FILE=/data/bootstrap_api_key.txt \
    MA3_DEV_AUTH=0
EXPOSE 8000
CMD ["/app/bin/ma3", "serve"]
