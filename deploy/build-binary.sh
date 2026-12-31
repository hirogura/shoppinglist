#!/bin/bash
# Rust バイナリ (x86_64 musl 静的リンク) をビルドして rust/shoppinglist に配置する。
# バイナリはリポジトリに同梱する運用のため、rust/src を変更したら
# このスクリプトで再ビルドし、バイナリも一緒にコミットすること。
#
# 必要なもの: cargo / rustc と x86_64-unknown-linux-musl ターゲット、
#             musl 用 C コンパイラ (musl-gcc、無ければ zig cc を使う)
set -euo pipefail

APP_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET="x86_64-unknown-linux-musl"

cd "${APP_DIR}"
if command -v rustup >/dev/null 2>&1; then
  rustup target add "${TARGET}" >/dev/null
fi

# rusqlite (bundled) の C コンパイルとリンクに使うコンパイラを選ぶ
if command -v musl-gcc >/dev/null 2>&1; then
  export CC_x86_64_unknown_linux_musl="musl-gcc"
  export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="musl-gcc"
elif command -v zig >/dev/null 2>&1; then
  WRAPPER="$(mktemp -d)/zig-cc-musl"
  # cc-rs が渡す --target=x86_64-unknown-linux-musl は zig が解釈できないため除去する
  cat > "${WRAPPER}" <<'WRAPPER_EOF'
#!/bin/bash
args=()
for a in "$@"; do
  case "$a" in
    --target=*) ;;
    *) args+=("$a") ;;
  esac
done
exec zig cc -target x86_64-linux-musl "${args[@]}"
WRAPPER_EOF
  chmod +x "${WRAPPER}"
  export CC_x86_64_unknown_linux_musl="${WRAPPER}"
  # リンクは zig cc だと crt が二重になるため rust-lld を使う
  RUST_LLD="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/rust-lld"
  if [ -x "${RUST_LLD}" ]; then
    export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="${RUST_LLD}"
  else
    export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="${WRAPPER}"
  fi
else
  echo "[build] musl-gcc か zig が必要です" >&2
  exit 1
fi

cargo build --release --locked --target "${TARGET}" --manifest-path rust/Cargo.toml
install -m 755 "rust/target/${TARGET}/release/shoppinglist" rust/shoppinglist.new
mv rust/shoppinglist.new rust/shoppinglist
./rust/shoppinglist --version
echo "[build] 完了: rust/shoppinglist ($(stat -c %s rust/shoppinglist) bytes)"
