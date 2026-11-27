# Stage 1: Build the web frontend assets (mcs-web/dist)
FROM node:22-bookworm-slim AS web-build
WORKDIR /src/mcs-web
COPY mcs-web/package.json mcs-web/package-lock.json ./
RUN npm ci
COPY mcs-web/ ./
RUN npm run build

# Stage 2: Build mcs-backend (with embedded mcs-web/dist) and tools/fake_player
FROM rust:1.95-slim-bookworm@sha256:d7482085ff5b415f84dba5647ae71606650bdef00db7aeb69f4b3d170c3e4082 AS rust-build
WORKDIR /src

# Embedded frontend assets required by rust-embed (../mcs-web/dist)
COPY --from=web-build /src/mcs-web/dist /src/mcs-web/dist

# Build mcs-backend
WORKDIR /src/mcs-backend
COPY mcs-backend/Cargo.toml mcs-backend/Cargo.lock ./
COPY mcs-backend/src ./src
RUN cargo build --locked --release --bin mcs-backend

# Build standalone validation player probe
WORKDIR /src/tools/fake_player
COPY tools/fake_player/Cargo.toml tools/fake_player/Cargo.lock ./
COPY tools/fake_player/src ./src
RUN cargo build --locked --release --bin fake_player

# Stage 3: Minimal Ubuntu runtime running as dedicated non-root user
FROM ubuntu:noble

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    tzdata \
    curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system mcs \
    && useradd --system --gid mcs --home-dir /app --shell /usr/sbin/nologin mcs \
    && mkdir -p /app /data /opt/mcs-validation-player \
    && chown -R mcs:mcs /app /data /opt/mcs-validation-player

COPY --from=rust-build --chown=mcs:mcs /src/tools/fake_player/target/release/fake_player /opt/mcs-validation-player/probe
COPY --from=rust-build --chown=mcs:mcs /src/mcs-backend/target/release/mcs-backend /app/mcs-backend

WORKDIR /app

ENV PORT=8080 \
    TZ=Asia/Shanghai \
    RUST_LOG=info \
    MCS_DATA_PATH=/data

EXPOSE 8080

USER mcs

HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
    CMD curl -fsS "http://127.0.0.1:${PORT:-8080}/api/health" >/dev/null || exit 1

CMD ["/app/mcs-backend"]
