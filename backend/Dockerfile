# syntax=docker/dockerfile:1

# Debian 13 (trixie) for builder + runtime: bookworm has no fixed ffmpeg (5.1.x); trixie ships ffmpeg 7.1.
FROM rust:1-trixie AS builder
WORKDIR /app

# Build context = project root (docker-compose sets `context: .`).
# Copy workspace manifest + lockfile, then the crate sources.
COPY Cargo.toml Cargo.lock ./
COPY backend ./backend

# Build api + worker. Runtime queries (no sqlx compile-time macros),
# so no DATABASE_URL is needed at build time.
RUN cargo build --release --workspace --bin api --bin worker

FROM debian:trixie-slim
# `apt-get upgrade` pulls Debian security updates even when the base layer is cached by the builder.
RUN apt-get update \
 && apt-get upgrade -y \
 && apt-get install -y --no-install-recommends ffmpeg curl ca-certificates \
 && rm -rf /var/lib/apt/lists/*
COPY --from=builder /app/target/release/api /usr/local/bin/api
COPY --from=builder /app/target/release/worker /usr/local/bin/worker
EXPOSE 3000
# Kaiad ignores pipeline `runtime.command`, so the binary is chosen by env:
# YT_ROLE=worker runs the transcode worker; default is the API server.
CMD ["sh", "-c", "exec \"${YT_ROLE:-api}\""]
