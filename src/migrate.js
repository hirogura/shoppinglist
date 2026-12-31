'use strict';

// Node 版で起動した場合に、systemd ユニットを Rust 版起動へ自動移行する。
//
// 旧 Node 版のアップデートは「git で最新版を取得して再起動」するため、
// アップデート後の再起動では新しい Node コード (このファイルを含む) が
// 一度だけ起動する。その起動時に deploy/migrate-to-rust.sh を実行して
// ユニットの ExecStart を同梱の Rust バイナリへ切り替え、再起動させることで、
// アップデート 1 回で Rust 版への移行が完了する。
//
// 移行に失敗した場合は例外を投げず、そのまま Node 版として起動を続ける。

const { execFileSync } = require('child_process');
const fs = require('fs');
const path = require('path');

function maybeMigrateToRust(appRoot) {
  if (process.env.SHOPPINGLIST_NO_RUST_MIGRATION === '1') return;
  // systemd から起動された場合のみ移行する (手動起動・テストでは触らない)
  if (!process.env.INVOCATION_ID) return;

  const script = path.join(appRoot, 'deploy', 'migrate-to-rust.sh');
  const binary = path.join(appRoot, 'rust', 'shoppinglist');
  if (!fs.existsSync(script) || !fs.existsSync(binary)) return;

  try {
    const out = execFileSync('bash', [script], {
      cwd: appRoot,
      timeout: 60000,
      encoding: 'utf8',
      env: { ...process.env, SHOPPINGLIST_APP_DIR: appRoot },
    });
    if (out.trim()) console.log(out.trim());
  } catch (e) {
    const out = `${e.stdout || ''}${e.stderr || ''}`.trim();
    console.error(`[migrate-to-rust] 自動移行できませんでした。Node 版のまま起動します。${out ? `\n${out}` : ''}`);
  }
}

module.exports = { maybeMigrateToRust };
