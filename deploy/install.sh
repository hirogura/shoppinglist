#!/bin/bash
# 買い物リスト管理シート のインストールスクリプト (Rust 版)
# Rust バイナリ (rust/shoppinglist, musl 静的リンク) はリポジトリに同梱されているため、
# Node.js / cargo は不要。
set -euo pipefail

APP_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SERVICE_NAME="${SHOPPINGLIST_SERVICE_UNIT:-shoppinglist.service}"
UNIT_PATH="/etc/systemd/system/${SERVICE_NAME}"
DATA_DIR="${SHOPPINGLIST_DATA_DIR:-/opt/shoppinglist-data}"
BINARY="${APP_DIR}/rust/shoppinglist"

if [ ! -x "${BINARY}" ]; then
  echo "[install] Rust バイナリがありません: ${BINARY}" >&2
  echo "[install] deploy/build-binary.sh でビルドするか、リポジトリを更新してください" >&2
  exit 1
fi
"${BINARY}" --version >/dev/null

echo "[install] データ保存ディレクトリを作成しています: ${DATA_DIR}"
install -d -m 700 "${DATA_DIR}"

if [ -f "${UNIT_PATH}" ]; then
  # 既存ユニットがある場合は、サンドボックス設定や Environment を保持したまま
  # ExecStart だけを Rust バイナリへ切り替える (Node 版なら .bak-node にバックアップ)。
  echo "[install] 既存の systemd ユニットを Rust 版へ移行します: ${UNIT_PATH}"
  SHOPPINGLIST_APP_DIR="${APP_DIR}" \
  SHOPPINGLIST_SERVICE_UNIT="${SERVICE_NAME}" \
  SHOPPINGLIST_MIGRATE_NO_RESTART=1 \
    "${APP_DIR}/deploy/migrate-to-rust.sh"
else
  echo "[install] systemd ユニットを配置しています: ${UNIT_PATH}"
  sed -e "s|/opt/shoppinglist-data|${DATA_DIR}|g" \
      -e "s|/opt/shoppinglist|${APP_DIR}|g" \
      "${APP_DIR}/deploy/shoppinglist.service" > "${UNIT_PATH}"
fi

systemctl daemon-reload
systemctl enable "${SERVICE_NAME}"
systemctl restart "${SERVICE_NAME}"

sleep 2
systemctl --no-pager --lines=5 status "${SERVICE_NAME}" || true

# Tailnet 経由での公開 (他のサービスと同様の構成)
if command -v tailscale >/dev/null 2>&1; then
  echo "[install] tailscale serve で 3368 番ポートを公開します"
  tailscale serve --https=3368 --bg http://127.0.0.1:3368 || echo "[install] tailscale serve の設定に失敗しました (手動で設定してください)"
  tailscale serve status || true
fi

echo "[install] 完了しました: http://127.0.0.1:3368/"
