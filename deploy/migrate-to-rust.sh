#!/bin/bash
# shoppinglist: systemd ユニットを Node 版起動から Rust 版起動へ移行する。
#
# - ユニットの ExecStart が Node 版 (server.js) の場合のみ書き換える。
#   それ以外の行 (サンドボックス設定・Environment など) はそのまま保持する。
# - 既に Rust バイナリ起動なら何もしない (冪等)。
# - 書き換え前に元のユニットを <unit>.bak-node へバックアップする
#   (既に .bak-node がある場合は上書きしない)。
# - 書き換え前に Rust バイナリの起動確認 (スモークテスト) を行い、
#   失敗した場合はユニットを変更せず終了コード 1 で終わる
#   (呼び出し側は Node 版のまま継続できる)。
# - 書き換え後は daemon-reload し、サービスを再起動する。
#   SHOPPINGLIST_MIGRATE_NO_RESTART=1 の場合は再起動しない
#   (install.sh やアップデート処理が後で再起動する場合用)。
#
# 環境変数:
#   SHOPPINGLIST_APP_DIR          アプリのディレクトリ (既定: このスクリプトの親)
#   SHOPPINGLIST_SERVICE_UNIT     ユニット名 (既定: shoppinglist.service)
#   SHOPPINGLIST_UNIT_PATH        ユニットファイルのパス (テスト用に上書き可能)
#   SHOPPINGLIST_MIGRATE_NO_RESTART=1  再起動しない
#   SHOPPINGLIST_MIGRATE_SKIP_SMOKE=1  起動確認を省略する (テスト用)
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP_DIR="${SHOPPINGLIST_APP_DIR:-$(cd "${SCRIPT_DIR}/.." && pwd)}"
SERVICE_UNIT="${SHOPPINGLIST_SERVICE_UNIT:-shoppinglist.service}"
UNIT_PATH="${SHOPPINGLIST_UNIT_PATH:-/etc/systemd/system/${SERVICE_UNIT}}"
BINARY="${APP_DIR}/rust/shoppinglist"
BACKUP_PATH="${UNIT_PATH}.bak-node"

log() { echo "[migrate-to-rust] $*"; }
fail() { log "移行しませんでした: $*"; exit 1; }

[ -f "${UNIT_PATH}" ] || fail "ユニットファイルがありません: ${UNIT_PATH}"
[ -x "${BINARY}" ] || fail "Rust バイナリが無いか実行できません: ${BINARY}"

# ExecStart 行を取得する (複数ある場合は安全のため触らない)
mapfile -t EXEC_LINES < <(grep -E '^ExecStart=' "${UNIT_PATH}" || true)
[ "${#EXEC_LINES[@]}" -eq 1 ] || fail "ExecStart が ${#EXEC_LINES[@]} 件あるため自動移行しません"
EXEC_VALUE="${EXEC_LINES[0]#ExecStart=}"
# systemd のプレフィックス記号 (- @ + !) を除いた先頭トークン
EXEC_FIRST="$(echo "${EXEC_VALUE}" | sed -E 's/^[[:space:]]*[-@+!]*//' | awk '{print $1}')"

if [ "${EXEC_FIRST}" = "${BINARY}" ]; then
  log "既に Rust 版で起動する設定です。何もしません。"
  exit 0
fi

# Node 版起動かどうか判定する
case "${EXEC_VALUE}" in
  *"${APP_DIR}/server.js"*|*" server.js"*|*/node\ *|*node\ *)
    ;;
  *)
    fail "ExecStart が Node 版とも Rust 版とも判定できないため変更しません: ${EXEC_VALUE}"
    ;;
esac

# このチェックアウトを指すユニットかどうか確認する
# (別ディレクトリのインストールを誤って書き換えないため)
WORKDIR_LINE="$(grep -E '^WorkingDirectory=' "${UNIT_PATH}" | head -n 1 || true)"
WORKDIR_VALUE="${WORKDIR_LINE#WorkingDirectory=}"
case "${EXEC_VALUE}" in
  *"${APP_DIR}/server.js"*) ;;
  *)
    if [ "${WORKDIR_VALUE}" != "${APP_DIR}" ]; then
      fail "ユニットがこのアプリ (${APP_DIR}) を指していないため変更しません"
    fi
    ;;
esac

# サービス内から呼ばれた場合、ProtectSystem=full などで /etc が読み取り専用に
# なっていることがある。その場合は systemd-run でサンドボックス外の
# 一時ユニットとして自分自身を実行し直す。
if [ "${SHOPPINGLIST_MIGRATE_DELEGATED:-}" != "1" ] && [ ! -w "$(dirname "${UNIT_PATH}")" ]; then
  if command -v systemd-run >/dev/null 2>&1; then
    SCRIPT_PATH="${SCRIPT_DIR}/$(basename "${BASH_SOURCE[0]}")"
    SYSTEMD_RUN_ARGS=(
      --collect
      --setenv="SHOPPINGLIST_MIGRATE_DELEGATED=1"
      --setenv="SHOPPINGLIST_APP_DIR=${APP_DIR}"
      --setenv="SHOPPINGLIST_SERVICE_UNIT=${SERVICE_UNIT}"
      --setenv="SHOPPINGLIST_UNIT_PATH=${UNIT_PATH}"
      --setenv="SHOPPINGLIST_MIGRATE_NO_RESTART=${SHOPPINGLIST_MIGRATE_NO_RESTART:-}"
      --setenv="SHOPPINGLIST_MIGRATE_SKIP_SMOKE=${SHOPPINGLIST_MIGRATE_SKIP_SMOKE:-}"
    )
    if [ "${SHOPPINGLIST_MIGRATE_NO_RESTART:-}" = "1" ]; then
      # 呼び出し側が後で再起動する場合は、移行完了まで待って結果を返す
      log "ユニットが書き込み不可のため systemd-run で移行を実行します"
      systemd-run --wait --pipe "${SYSTEMD_RUN_ARGS[@]}" /bin/bash "${SCRIPT_PATH}"
      exit $?
    else
      # 再起動まで行う場合は、依頼だけして戻る (自プロセスが止められるため待たない)
      log "ユニットが書き込み不可のため systemd-run で移行と再起動を依頼します"
      if systemd-run --no-block "${SYSTEMD_RUN_ARGS[@]}" /bin/bash "${SCRIPT_PATH}" >/dev/null 2>&1; then
        exit 0
      fi
      fail "systemd-run で移行を依頼できませんでした"
    fi
  fi
  fail "ユニットのあるディレクトリに書き込めません: $(dirname "${UNIT_PATH}")"
fi

# Rust バイナリの起動確認。失敗したらユニットを変更しない。
if [ "${SHOPPINGLIST_MIGRATE_SKIP_SMOKE:-}" != "1" ]; then
  if ! "${BINARY}" --version >/dev/null 2>&1; then
    fail "Rust バイナリを実行できません (--version が失敗): ${BINARY}"
  fi
  SMOKE_DIR="$(mktemp -d)"
  SMOKE_PID=""
  cleanup_smoke() {
    [ -n "${SMOKE_PID}" ] && kill "${SMOKE_PID}" 2>/dev/null
    rm -rf "${SMOKE_DIR}"
  }
  trap cleanup_smoke EXIT
  SMOKE_OK=0
  for attempt in 1 2 3; do
    SMOKE_PORT=$(( (RANDOM % 20000) + 20000 ))
    PORT="${SMOKE_PORT}" HOST=127.0.0.1 SHOPPINGLIST_DATA_DIR="${SMOKE_DIR}" \
      "${BINARY}" >/dev/null 2>&1 &
    SMOKE_PID=$!
    for _ in $(seq 1 50); do
      kill -0 "${SMOKE_PID}" 2>/dev/null || break
      SMOKE_RESPONSE="$(
        exec 3<>"/dev/tcp/127.0.0.1/${SMOKE_PORT}" 2>/dev/null || exit 1
        printf 'GET /api/health HTTP/1.0\r\n\r\n' >&3
        head -c 200 <&3
      )" || SMOKE_RESPONSE=""
      if [ -n "${SMOKE_RESPONSE}" ]; then
        case "${SMOKE_RESPONSE}" in
          *'"ok":true'*) SMOKE_OK=1 ;;
        esac
        break
      fi
      sleep 0.1
    done
    kill "${SMOKE_PID}" 2>/dev/null
    wait "${SMOKE_PID}" 2>/dev/null
    SMOKE_PID=""
    [ "${SMOKE_OK}" = "1" ] && break
  done
  trap - EXIT
  cleanup_smoke
  [ "${SMOKE_OK}" = "1" ] || fail "Rust バイナリの起動確認に失敗しました"
  log "Rust バイナリの起動確認ができました"
fi

# 元のユニットをバックアップする (既存の .bak-node は上書きしない)
if [ -e "${BACKUP_PATH}" ]; then
  log "既存のバックアップを保持します: ${BACKUP_PATH}"
else
  cp -p "${UNIT_PATH}" "${BACKUP_PATH}" || fail "バックアップを作成できません: ${BACKUP_PATH}"
  log "元のユニットをバックアップしました: ${BACKUP_PATH}"
fi

# ExecStart 行だけを書き換え、他の行はそのまま保持する
TMP_UNIT="$(mktemp "$(dirname "${UNIT_PATH}")/.shoppinglist-unit.XXXXXX")" || fail "一時ファイルを作成できません"
if ! sed -E "s|^ExecStart=.*|ExecStart=${BINARY}|" "${UNIT_PATH}" > "${TMP_UNIT}"; then
  rm -f "${TMP_UNIT}"
  fail "ユニットの書き換えに失敗しました"
fi
chmod --reference="${UNIT_PATH}" "${TMP_UNIT}" 2>/dev/null || chmod 644 "${TMP_UNIT}"
if ! mv "${TMP_UNIT}" "${UNIT_PATH}"; then
  rm -f "${TMP_UNIT}"
  fail "ユニットを置き換えられませんでした"
fi
log "ExecStart を Rust バイナリに切り替えました: ${BINARY}"

if [ "${SHOPPINGLIST_MIGRATE_NO_RESTART:-}" = "1" ]; then
  log "再起動は呼び出し側に任せます"
  exit 0
fi

systemctl daemon-reload || fail "daemon-reload に失敗しました (ユニットは書き換え済みです)"
# サービス内 (Node 版プロセス) から呼ばれた場合でも再起動が確実に実行されるよう、
# 可能なら systemd-run で別ユニットとして再起動を依頼する。
if command -v systemd-run >/dev/null 2>&1; then
  systemd-run --no-block --collect systemctl restart "${SERVICE_UNIT}" >/dev/null 2>&1 \
    || systemctl restart "${SERVICE_UNIT}" \
    || fail "サービスの再起動に失敗しました"
else
  systemctl restart "${SERVICE_UNIT}" || fail "サービスの再起動に失敗しました"
fi
log "Rust 版で再起動を依頼しました: ${SERVICE_UNIT}"
exit 0
