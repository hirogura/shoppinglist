'use strict';

// deploy/migrate-to-rust.sh のテスト。
// ダミーのユニットファイルとダミーの Rust バイナリを使い、
// Node 版 -> Rust 版の書き換え、冪等性、バックアップ保持を確認する。

const test = require('node:test');
const assert = require('node:assert');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { execFileSync } = require('child_process');

const APP_ROOT = path.join(__dirname, '..');
const SCRIPT = path.join(APP_ROOT, 'deploy', 'migrate-to-rust.sh');

function setup(execStart, extra = '') {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'shoppinglist-migrate-'));
  const appDir = path.join(tmp, 'app');
  fs.mkdirSync(path.join(appDir, 'rust'), { recursive: true });
  const binary = path.join(appDir, 'rust', 'shoppinglist');
  fs.writeFileSync(binary, '#!/bin/sh\necho dummy\n');
  fs.chmodSync(binary, 0o755);
  const unitPath = path.join(tmp, 'shoppinglist.service');
  const unit = [
    '[Unit]',
    'Description=dummy',
    '',
    '[Service]',
    'Type=simple',
    'User=root',
    `WorkingDirectory=${appDir}`,
    `ExecStart=${execStart.replaceAll('__APP__', appDir)}`,
    'NoNewPrivileges=true',
    'PrivateTmp=true',
    'ProtectSystem=full',
    'Environment=PORT=3368',
    'Environment=SHOPPINGLIST_DATA_DIR=/opt/shoppinglist-data',
    extra,
    '',
    '[Install]',
    'WantedBy=multi-user.target',
    '',
  ].join('\n');
  fs.writeFileSync(unitPath, unit);
  return { tmp, appDir, binary, unitPath, unit };
}

function run(env) {
  try {
    const stdout = execFileSync('bash', [SCRIPT], {
      encoding: 'utf8',
      env: {
        ...process.env,
        SHOPPINGLIST_MIGRATE_NO_RESTART: '1',
        SHOPPINGLIST_MIGRATE_SKIP_SMOKE: '1',
        ...env,
      },
    });
    return { code: 0, stdout };
  } catch (e) {
    return { code: e.status, stdout: `${e.stdout || ''}${e.stderr || ''}` };
  }
}

test('Node 版ユニットは ExecStart だけが Rust バイナリに書き換わる', () => {
  const { appDir, binary, unitPath, unit } = setup('/usr/bin/node __APP__/server.js');
  const result = run({ SHOPPINGLIST_APP_DIR: appDir, SHOPPINGLIST_UNIT_PATH: unitPath });
  assert.strictEqual(result.code, 0, result.stdout);
  const after = fs.readFileSync(unitPath, 'utf8');
  assert.strictEqual(after, unit.replace(`ExecStart=/usr/bin/node ${appDir}/server.js`, `ExecStart=${binary}`));
  // サンドボックス設定と Environment が保持されている
  assert.match(after, /NoNewPrivileges=true/);
  assert.match(after, /ProtectSystem=full/);
  assert.match(after, /Environment=PORT=3368/);
  // 元のユニットが .bak-node にバックアップされている
  assert.strictEqual(fs.readFileSync(`${unitPath}.bak-node`, 'utf8'), unit);
});

test('既に Rust 版なら何もしない (冪等)', () => {
  const { appDir, unitPath, unit } = setup('__APP__/rust/shoppinglist');
  const result = run({ SHOPPINGLIST_APP_DIR: appDir, SHOPPINGLIST_UNIT_PATH: unitPath });
  assert.strictEqual(result.code, 0, result.stdout);
  assert.strictEqual(fs.readFileSync(unitPath, 'utf8'), unit);
  assert.ok(!fs.existsSync(`${unitPath}.bak-node`));
});

test('2回実行しても結果が変わらず、既存の .bak-node を上書きしない', () => {
  const { appDir, unitPath, unit } = setup('/usr/bin/node __APP__/server.js');
  fs.writeFileSync(`${unitPath}.bak-node`, 'previous backup\n');
  const env = { SHOPPINGLIST_APP_DIR: appDir, SHOPPINGLIST_UNIT_PATH: unitPath };
  assert.strictEqual(run(env).code, 0);
  const afterFirst = fs.readFileSync(unitPath, 'utf8');
  assert.strictEqual(run(env).code, 0);
  assert.strictEqual(fs.readFileSync(unitPath, 'utf8'), afterFirst);
  assert.strictEqual(fs.readFileSync(`${unitPath}.bak-node`, 'utf8'), 'previous backup\n');
  assert.notStrictEqual(afterFirst, unit);
});

test('判定できない ExecStart は変更しない', () => {
  const { appDir, unitPath, unit } = setup('/usr/bin/python3 __APP__/server.py');
  const result = run({ SHOPPINGLIST_APP_DIR: appDir, SHOPPINGLIST_UNIT_PATH: unitPath });
  assert.strictEqual(result.code, 1);
  assert.strictEqual(fs.readFileSync(unitPath, 'utf8'), unit);
});

test('別ディレクトリを指すユニットは変更しない', () => {
  const { appDir, unitPath, unit } = setup('/usr/bin/node /somewhere/else/server.js');
  // WorkingDirectory も別ディレクトリにする
  fs.writeFileSync(unitPath, unit.replace(`WorkingDirectory=${appDir}`, 'WorkingDirectory=/somewhere/else'));
  const result = run({ SHOPPINGLIST_APP_DIR: appDir, SHOPPINGLIST_UNIT_PATH: unitPath });
  assert.strictEqual(result.code, 1);
  assert.match(fs.readFileSync(unitPath, 'utf8'), /\/somewhere\/else\/server\.js/);
});

test('Rust バイナリが無い場合は変更しない', () => {
  const { appDir, binary, unitPath, unit } = setup('/usr/bin/node __APP__/server.js');
  fs.rmSync(binary);
  const result = run({ SHOPPINGLIST_APP_DIR: appDir, SHOPPINGLIST_UNIT_PATH: unitPath });
  assert.strictEqual(result.code, 1);
  assert.strictEqual(fs.readFileSync(unitPath, 'utf8'), unit);
});
