const vscode = require("vscode");
const { LanguageClient } = require("vscode-languageclient/node");

let client;

async function start() {
  const settings = vscode.workspace.getConfiguration("ensuresql");
  const command = settings.get("path");
  client = new LanguageClient(
    "ensuresql",
    "ensuresql",
    { command, args: ["lsp"] },
    {
      documentSelector: [{ scheme: "file", language: "ensuresql" }],
      synchronize: { fileEvents: vscode.workspace.createFileSystemWatcher("**/*.esql") },
      initializationOptions: { projects: settings.get("projects"), dialect: settings.get("dialect") },
    },
  );
  try {
    await client.start();
  } catch (e) {
    client = undefined;
    vscode.window.showErrorMessage(
      `ensuresql を起動できません（${command}）。設定の ensuresql.path を確認してください: ${e.message ?? e}`,
    );
  }
}

async function stop() {
  const old = client;
  client = undefined;
  await old?.dispose();
}

// 起動し直しが重ならないように、順番に行う
let queue = Promise.resolve();
function restart() {
  queue = queue.then(stop).then(start);
  return queue;
}

exports.activate = async (context) => {
  context.subscriptions.push(
    vscode.commands.registerCommand("ensuresql.restart", restart),
    vscode.workspace.onDidChangeConfiguration((e) => {
      if (e.affectsConfiguration("ensuresql")) restart();
    }),
  );
  await restart();
};

exports.deactivate = stop;
