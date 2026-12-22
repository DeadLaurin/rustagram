# syntax=docker/dockerfile:1
#
# Rustagram – self-hosted Instagram download API with a headless Chromium fallback.
#
# Build:  docker build -t rustagram:latest .
# Run:    docker run --rm -p 127.0.0.1:3000:3000 --env-file .env rustagram:latest

# ---------------------------------------------------------------------------
# Builder
# ---------------------------------------------------------------------------
FROM rust:1-bookworm AS builder

WORKDIR /app

# Cache dependency downloads separately from the application sources.
COPY Cargo.toml Cargo.lock ./
RUN cargo fetch --locked

# Application sources (the binary embeds static/ui.html at compile time).
COPY src ./src
COPY static ./static

RUN cargo build --release --locked

# ---------------------------------------------------------------------------
# Runtime
# ---------------------------------------------------------------------------
FROM debian:bookworm-slim

ENV DEBIAN_FRONTEND=noninteractive

# Chromium is required for the headless fallback (gated / JS-only posts).
# chromium pulls in its own shared libraries; ca-certificates is needed for
# TLS to Instagram, fonts-liberation avoids missing-font rendering issues.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        chromium \
        fonts-liberation \
    && rm -rf /var/lib/apt/lists/* \
    && (command -v chromium >/dev/null || command -v chromium-browser >/dev/null) \
    && ln -sf "$(command -v chromium || command -v chromium-browser)" /usr/bin/chromium

# Dedicated unprivileged system user (fixed uid for host volume permissions).
RUN groupadd --system --gid 10001 rustagram \
    && useradd --system --uid 10001 --gid rustagram \
        --home-dir /home/rustagram --create-home --shell /usr/sbin/nologin rustagram

COPY --from=builder /app/target/release/rustagram /usr/local/bin/rustagram
RUN chmod 0755 /usr/local/bin/rustagram

ENV HOST=0.0.0.0 \
    PORT=3000 \
    RUSTAGRAM_LOG_LEVEL=info \
    RUSTAGRAM_HEADLESS=1 \
    HEADLESS_NO_SANDBOX=1 \
    CHROME_PATH=/usr/bin/chromium \
    TMPDIR=/tmp

USER rustagram
WORKDIR /home/rustagram

EXPOSE 3000

# Uses the binary's own healthcheck subcommand (GET /health, exit 0 on 2xx).
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD ["/usr/local/bin/rustagram", "healthcheck", "--url", "http://127.0.0.1:3000/health"]

CMD ["/usr/local/bin/rustagram", "serve"]
