# syntax=docker/dockerfile:1

# ---------- 构建阶段 ----------
FROM rust:1-bookworm AS builder
WORKDIR /src

# 先只拷贝依赖清单，利用分层缓存预编译依赖
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src && echo 'fn main() {}' > src/main.rs \
    && cargo build --release --locked \
    && rm -rf src

# 再拷贝真实源码构建
COPY src ./src
RUN touch src/main.rs && cargo build --release --locked

# ---------- 运行阶段 ----------
FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /src/target/release/cloud-mail-smtp /usr/local/bin/cloud-mail-smtp

# 默认监听全部端口；可用环境变量覆盖（置空表示禁用）
ENV IMAP_ADDR=:993 \
    SMTP_ADDR=:465 \
    SUBMISSION_ADDR=:587 \
    STATE_FILE=/data/cloud-mail-smtp-state.json \
    RUST_LOG=info

VOLUME ["/data", "/certs"]
EXPOSE 993 465 587

ENTRYPOINT ["/usr/local/bin/cloud-mail-smtp"]
