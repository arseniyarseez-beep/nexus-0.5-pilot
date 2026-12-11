# Build the NEXUS signaling server (Rust) and ship a slim runtime image that
# also serves the static web client. Build context must be the repo root:
#   docker build -f server/Dockerfile .
FROM rust:1-bookworm AS builder
WORKDIR /app

# Cache dependencies first.
COPY server/Cargo.toml server/Cargo.lock ./
RUN mkdir src && echo "fn main() {}" > src/main.rs \
    && cargo build --release \
    && rm -rf src

# Build the real sources.
COPY server/src ./src
RUN touch src/main.rs && cargo build --release

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=builder /app/target/release/nexus-server /usr/local/bin/nexus-server
COPY web /app/web

ENV PORT=8787
ENV NEXUS_STATIC_DIR=/app/web
EXPOSE 8787
CMD ["nexus-server"]
