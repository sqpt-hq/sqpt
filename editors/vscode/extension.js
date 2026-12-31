const vscode = require("vscode");
const { LanguageClient } = require("vscode-languageclient/node");

let client;

async function start() {
  const settings = vscode.workspace.getConfiguration("sqpt");
  const command = settings.get("path");
  client = new LanguageClient(
    "sqpt",
    "sqpt",
    { command, args: ["lsp"] },
    {
      documentSelector: [{ scheme: "file", language: "sqpt" }],
      synchronize: { fileEvents: vscode.workspace.createFileSystemWatcher("**/{*.sqpt,sqpt.toml}") },
      initializationOptions: { projects: settings.get("projects"), dialect: settings.get("dialect") },
    },
  );
  try {
    await client.start();
  } catch (e) {
    client = undefined;
    vscode.window.showErrorMessage(
      `Cannot start sqpt (${command}). Check the sqpt.path setting: ${e.message ?? e}`,
    );
  }
}

async function stop() {
  const old = client;
  client = undefined;
  await old?.dispose();
}

// Restart one at a time, so that restarts do not overlap
let queue = Promise.resolve();
function restart() {
  queue = queue.then(stop).then(start);
  return queue;
}

exports.activate = async (context) => {
  context.subscriptions.push(
    vscode.commands.registerCommand("sqpt.restart", restart),
    vscode.workspace.onDidChangeConfiguration((e) => {
      if (e.affectsConfiguration("sqpt")) restart();
    }),
  );
  await restart();
};

exports.deactivate = stop;
