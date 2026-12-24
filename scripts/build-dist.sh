#!/usr/bin/env bash
# 构建并打包发布产物到 dist/ 目录（与 GitHub Release 资产保持一致）。
#
# 发布格式统一为「静态 musl 二进制」（x86_64-linux-musl，任意 Linux 直接运行，
# 不依赖 glibc 版本），在 rust:1-alpine 容器里编译。
#
# 产出：
#   dist/cloud-mail-smtp-v<版本>-x86_64-linux-musl           可直接运行的二进制
#   dist/cloud-mail-smtp-v<版本>-x86_64-linux-musl.tar.gz    解压即用：cloud-mail-smtp + config.env.example
#   dist/config.env.example                                  配置模板
#   dist/SHA256SUMS                                          所有产物的 SHA-256
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION=$(grep -m1 '^version' Cargo.toml | sed -E 's/.*"(.*)".*/\1/')
OUT=dist
TARGET=x86_64-linux-musl
NAME="cloud-mail-smtp-v${VERSION}-${TARGET}"
mkdir -p "$OUT"

CONTAINER=$(command -v podman || command -v docker || true)
if [ -z "$CONTAINER" ]; then
    echo "错误：需要 podman 或 docker 来构建静态 musl 版本（rust:1-alpine 容器）" >&2
    exit 1
fi

echo "==> $CONTAINER build (${TARGET}, static)"
DOCKERFILE=$(mktemp)
cat > "$DOCKERFILE" <<'EOF'
FROM rust:1-alpine
RUN apk add --no-cache build-base musl-dev perl cmake linux-headers pkgconf
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked
EOF
"$CONTAINER" build -f "$DOCKERFILE" -t cm-smtp-musl .
rm -f "$DOCKERFILE"

# 先导出到临时目录，再由宿主机用户移动到 dist/（避免容器内覆盖/权限问题）
TMPDIR_DIST=$(mktemp -d)
"$CONTAINER" run --rm \
    -v "$TMPDIR_DIST:/out:z" cm-smtp-musl \
    cp /src/target/release/cloud-mail-smtp /out/cloud-mail-smtp
mv -f "$TMPDIR_DIST/cloud-mail-smtp" "$OUT/$NAME"
chmod +x "$OUT/$NAME"
rm -rf "$TMPDIR_DIST"

# 打包：解压后文件名统一为 cloud-mail-smtp
STAGE=$(mktemp -d)
cp "$OUT/$NAME" "$STAGE/cloud-mail-smtp"
chmod +x "$STAGE/cloud-mail-smtp"
cp config.env.example "$STAGE/config.env.example"
tar -czf "$OUT/${NAME}.tar.gz" -C "$STAGE" cloud-mail-smtp config.env.example
rm -rf "$STAGE"

cp config.env.example "$OUT/config.env.example"
( cd "$OUT" && sha256sum "$NAME" "${NAME}.tar.gz" config.env.example > SHA256SUMS )
echo "==> 完成："
ls -lh "$OUT"
