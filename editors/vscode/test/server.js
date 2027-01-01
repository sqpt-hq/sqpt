// Checks that a file named like the command in the open folder is not started. Needs no VS Code, so that it can also run on Windows
const assert = require("node:assert");
const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { server } = require("../server");

const folder = fs.mkdtempSync(path.join(os.tmpdir(), "sqpt-folder-"));
const home = path.resolve(__dirname, "..");
const name = "sqpt-not-installed";
try {
  const file = path.join(folder, process.platform === "win32" ? `${name}.exe` : name);
  fs.copyFileSync(process.execPath, file);
  const starts = (command, options) => spawnSync(command, ["--version"], options).status === 0;

  const s = server(name, folder, home);
  assert.equal(starts(s.command, s.options), false, "started a file in the open folder");
  // This is why the working directory matters
  assert.equal(starts(name, { cwd: folder }), process.platform === "win32");

  // A path is used as it is, or from the open folder
  assert.equal(server(file, folder, home).command, file);
  assert.equal(server("bin/sqpt", folder, home).command, path.join(folder, "bin", "sqpt"));
  assert.equal(server("bin/sqpt", undefined, home).command, "bin/sqpt");
} finally {
  fs.rmSync(folder, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
}
console.log("passed");
