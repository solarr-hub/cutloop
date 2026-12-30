# Multi-stage server-ready Dockerfile for CutLoop (Rust native binary + FFmpeg)
FROM rust:1-slim-bookworm AS builder
WORKDIR /build
RUN apt-get update && apt-get install -y --no-install-recommends build-essential pkg-config && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock build.rs ./
COPY src ./src
COPY assets ./assets
RUN cargo build --release --locked

FROM debian:bookworm-slim
WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg ca-certificates curl fonts-dejavu tzdata zstd && rm -rf /var/lib/apt/lists/*
COPY --from=builder /build/target/release/cutloop /usr/local/bin/cutloop
COPY vault/_global /app/vault/_global
COPY vault/channels/_template /app/vault/channels/_template
COPY .env.example /app/.env.example
ENV CUTLOOP_HOME=/app
ENV CUTLOOP_HOST=0.0.0.0
ENV CUTLOOP_PORT=8420
EXPOSE 8420
CMD ["cutloop", "--host", "0.0.0.0", "--port", "8420"]
