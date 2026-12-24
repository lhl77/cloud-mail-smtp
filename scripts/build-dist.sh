#!/usr/bin/env bash
# 构建并打包发布产物到 dist/ 目录（与 GitHub Release 资产保持一致）。
#
# 产出（每个平台一份裸二进制 + 一个含 config.env.example 的 tar.gz）：
#   dist/cloud-mail-smtp-v<版本>-<target>           可直接运行的二进制
#   dist/cloud-mail-smtp-v<版本>-<target>.tar.gz    解压即用：cloud-mail-smtp + config.env.example
#   dist/config.env.example                         配置模板
#   dist/SHA256SUMS                                 所有产物的 SHA-256
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION=$(grep -m1 '^version' Cargo.toml | sed -E 's/.*"(.*)".*/\1/')
OUT=dist
mkdir -p "$OUT"

# 把二进制与 config.env.example 打成一个 tar.gz（解压后文件名统一为 cloud-mail-smtp）
package() {
    local bin="$1" target="$2"
    local stage
    stage=$(mktemp -d)
    cp "$bin" "$stage/cloud-mail-smtp"
    chmod +x "$stage/cloud-mail-smtp"
    cp config.env.example "$stage/config.env.example"
    tar -czf "$OUT/cloud-mail-smtp-v${VERSION}-${target}.tar.gz" \
        -C "$stage" cloud-mail-smtp config.env.example
    rm -rf "$stage"
}

echo "==> cargo build --release (x86_64-linux-gnu)"
cargo build --release --locked
GNUC="cloud-mail-smtp-v${VERSION}-x86_64-linux-gnu"
cp target/release/cloud-mail-smtp "$OUT/$GNUC"
package "$OUT/$GNUC" x86_64-linux-gnu

# 可选：用容器构建静态 musl 版本（无 podman/docker 则跳过）
CONTAINER=$(command -v podman || command -v docker || true)
MUSLC="cloud-mail-smtp-v${VERSION}-x86_64-linux-musl"
if [ -n "$CONTAINER" ]; then
    echo "==> $CONTAINER build (x86_64-linux-musl, static)"
    DOCKERFILE=$(mktemp)
    cat > "$DOCKERFILE" <<'EOF'
FROM rust:1-alpine
RUN apk add --no-cache build-base musl-dev perl cmake linux-headers pkgconf
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked
EOF
    if "$CONTAINER" build -f "$DOCKERFILE" -t cm-smtp-musl . >/dev/null; then
        # 先导出到临时目录，再由宿主机用户移动到 dist/（避免容器内覆盖已有文件的权限问题）
        TMPDIR_DIST=$(mktemp -d)
        # 以容器默认用户运行（rootless podman 映射为当前用户；docker 则为 root，
        # 生成的文件仍可被下面的 mv 移动）
        "$CONTAINER" run --rm \
            -v "$TMPDIR_DIST:/out:z" cm-smtp-musl \
            cp /src/target/release/cloud-mail-smtp /out/cloud-mail-smtp
        mv -f "$TMPDIR_DIST/cloud-mail-smtp" "$OUT/$MUSLC"
        chmod +x "$OUT/$MUSLC"
        rm -rf "$TMPDIR_DIST"
        package "$OUT/$MUSLC" x86_64-linux-musl
    else
        echo "    跳过：容器构建失败" >&2
    fi
    rm -f "$DOCKERFILE"
else
    echo "==> 未找到 podman/docker，跳过静态版本"
fi

cp config.env.example "$OUT/config.env.example"
( cd "$OUT" && sha256sum cloud-mail-smtp-v"${VERSION}"-* config.env.example > SHA256SUMS )
echo "==> 完成："
ls -lh "$OUT"
