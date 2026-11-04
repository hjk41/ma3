# ma3 v2 self-host image. Build from the repository root:
#   docker build -f deploy/self-host/Dockerfile .
#
# The image compiles the real workspace crate with the CI toolchain and offline
# sqlx metadata. Web assets are embedded in the binary, so the runtime image
# contains only `ma3`.
FROM rust:1.99.1-bookworm AS build
WORKDIR /src
ARG HTTP_PROXY
ARG HTTPS_PROXY
ARG NO_PROXY
ARG http_proxy
ARG https_proxy
ARG no_proxy
COPY Cargo.toml Cargo.lock ./
COPY .sqlx .sqlx
COPY crates crates
# Embedded by ma3-web's /connect/skill.md handler.
COPY code/client/skills/ma3/SKILL.md code/client/skills/ma3/SKILL.md
RUN SQLX_OFFLINE=true cargo build --release --locked --jobs 2 -p ma3 --bin ma3

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=build /src/target/release/ma3 /app/bin/ma3
RUN mkdir -p /data
ENV MA3_MODE=selfhost \
    MA3_COMMONS_ENABLED=false \
    MA3_BIND=0.0.0.0:8000
EXPOSE 8000
ENTRYPOINT ["/bin/sh", "-c", "/app/bin/ma3 migrate && exec /app/bin/ma3 serve"]
