// 手元の VS Code を、普段の設定や拡張機能と分けて起動し、suite.js を動かす。
// 先に cargo build を実行しておく。
const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const root = path.resolve(__dirname, "../../..");
const temp = fs.mkdtempSync(path.join(os.tmpdir(), "esql-"));
const workspace = path.join(temp, "workspace");
fs.cpSync(path.join(root, "examples"), workspace, { recursive: true });
fs.mkdirSync(path.join(temp, "user/User"), { recursive: true });
fs.writeFileSync(
  path.join(temp, "user/User/settings.json"),
  JSON.stringify({ "ensuresql.path": path.join(root, "target/debug/ensuresql"), "ensuresql.projects": ["*"] }),
);
const result = path.join(temp, "result.txt");
const r = spawnSync(
  process.env.VSCODE ?? "code",
  [
    "--wait",
    "--new-window",
    "--disable-workspace-trust",
    "--skip-welcome",
    "--skip-release-notes",
    `--user-data-dir=${path.join(temp, "user")}`,
    `--extensions-dir=${path.join(temp, "extensions")}`,
    `--extensionDevelopmentPath=${path.resolve(__dirname, "..")}`,
    `--extensionTestsPath=${path.join(__dirname, "suite.js")}`,
    workspace,
  ],
  { stdio: "inherit", timeout: 90_000, env: { ...process.env, ENSURESQL_TEST_RESULT: result } },
);
const text = fs.existsSync(result) ? fs.readFileSync(result, "utf8") : `結果がありません（終了コード ${r.status}）`;
console.log(text);
fs.rmSync(temp, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
process.exit(text.startsWith("合格") ? 0 : 1);
