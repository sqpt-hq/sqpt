const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const vscode = require("vscode");

async function until(what, get) {
  for (let i = 0; i < 150; i++) {
    const v = await get();
    if (v) return v;
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error(`時間切れ: ${what}`);
}

async function test() {
  const root = vscode.workspace.workspaceFolders[0].uri.fsPath;
  const uri = vscode.Uri.file(path.join(root, "grain/grain.esql"));
  const doc = await vscode.workspace.openTextDocument(uri);
  const editor = await vscode.window.showTextDocument(doc);
  assert.equal(doc.languageId, "ensuresql");

  const shown = await until("診断", () => {
    const d = vscode.languages.getDiagnostics(uri);
    return d.length && d;
  });
  assert.equal(shown.length, 1);
  assert.equal(shown[0].severity, vscode.DiagnosticSeverity.Error);
  assert.equal(doc.getText(shown[0].range), "grain order_id");
  assert.equal(doc.getText(shown[0].relatedInformation[0].location.range), "payments p");
  // 開いていないファイルの問題も一覧に出る
  const other = vscode.Uri.file(path.join(root, "status/status.esql"));
  assert.equal(vscode.languages.getDiagnostics(other).length, 3);

  const at = (text) => doc.positionAt(doc.getText().indexOf(text) + 1);
  const hover = await vscode.commands.executeCommand("vscode.executeHoverProvider", uri, at("payments p on"));
  assert.ok(hover.some((h) => h.contents.some((c) => c.value.includes("payment_id"))), JSON.stringify(hover));
  const to = await vscode.commands.executeCommand("vscode.executeDefinitionProvider", uri, at("payments p on"));
  assert.equal(doc.getText(to[0].range ?? to[0].targetRange), "payments");

  // 保存せずに直すと、表示が消える
  const start = doc.getText().indexOf("left join payments");
  const text = doc.getText().slice(0, start).replace(", p.paid", "") + ";\n";
  const all = new vscode.Range(doc.positionAt(0), doc.positionAt(doc.getText().length));
  await editor.edit((b) => b.replace(all, text));
  await until("診断が消える", () => vscode.languages.getDiagnostics(uri).length === 0);
  await vscode.commands.executeCommand("ensuresql.restart");
  await until("起動し直した後の診断", () => vscode.languages.getDiagnostics(other).length === 3);
  await vscode.commands.executeCommand("workbench.action.revertAndCloseActiveEditor");
}

exports.run = async () => {
  let result = "合格";
  try {
    await test();
  } catch (e) {
    result = `失敗: ${e.stack}`;
  }
  fs.writeFileSync(process.env.ENSURESQL_TEST_RESULT, result);
};
