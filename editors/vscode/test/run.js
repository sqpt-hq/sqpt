// Starts the local VS Code, separate from the usual settings and extensions, and runs suite.js.
// Run cargo build first.
const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const root = path.resolve(__dirname, "../../..");
const temp = fs.mkdtempSync(path.join(os.tmpdir(), "sqpt-"));
const workspace = path.join(temp, "workspace");
fs.cpSync(path.join(root, "examples"), workspace, { recursive: true });
fs.mkdirSync(path.join(temp, "user/User"), { recursive: true });
fs.writeFileSync(
  path.join(temp, "user/User/settings.json"),
  JSON.stringify({ "sqpt.path": path.join(root, "target/debug/sqpt"), "sqpt.projects": ["*"] }),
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
  { stdio: "inherit", timeout: 90_000, env: { ...process.env, SQPT_TEST_RESULT: result } },
);
const text = fs.existsSync(result) ? fs.readFileSync(result, "utf8") : `no result (exit code ${r.status})`;
console.log(text);
fs.rmSync(temp, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
process.exit(text.startsWith("passed") ? 0 : 1);
