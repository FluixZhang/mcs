FROM rust:1.95-slim-bookworm@sha256:d7482085ff5b415f84dba5647ae71606650bdef00db7aeb69f4b3d170c3e4082 AS player-build
WORKDIR /player
COPY tools/fake_player/Cargo.toml tools/fake_player/Cargo.lock ./
COPY tools/fake_player/src ./src
RUN cargo build --locked --release --bin fake_player

FROM ubuntu:noble

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    tzdata \
    curl \
    && rm -rf /var/lib/apt/lists/*

COPY --from=player-build /player/target/release/fake_player /opt/mcs-validation-player/probe

WORKDIR /app

# 复制已嵌入完整前端资源的 Rust 二进制
COPY mcs-backend/target/release/mcs-backend /app/mcs-backend

ENV PORT=8080 \
    TZ=Asia/Shanghai \
    RUST_LOG=info

EXPOSE 8080

CMD ["/app/mcs-backend"]
