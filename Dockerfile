FROM ubuntu:noble

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    tzdata \
    curl \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

# 复制已嵌入完整前端资源的 Rust 二进制
COPY mcs-backend/target/release/mcs-backend /app/mcs-backend

ENV PORT=8080 \
    TZ=Asia/Shanghai \
    RUST_LOG=info

EXPOSE 8080

CMD ["/app/mcs-backend"]
