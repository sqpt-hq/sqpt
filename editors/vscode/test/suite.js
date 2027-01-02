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
  throw new Error(`timed out: ${what}`);
}

async function test() {
  const root = vscode.workspace.workspaceFolders[0].uri.fsPath;
  const uri = vscode.Uri.file(path.join(root, "grain/grain.sqpt"));
  const doc = await vscode.workspace.openTextDocument(uri);
  const editor = await vscode.window.showTextDocument(doc);
  assert.equal(doc.languageId, "sqpt");
  const other_extension = await vscode.workspace.openTextDocument(vscode.Uri.parse("untitled:new.sqpl"));
  assert.equal(other_extension.languageId, "sqpt");
  // VS Code does not report a missing icon
  const extension = vscode.extensions.getExtension("sqpt.sqpt");
  const { light, dark } = extension.packageJSON.contributes.languages[0].icon;
  for (const icon of [light, dark]) assert.ok(fs.existsSync(path.join(extension.extensionPath, icon)), icon);

  const shown = await until("diagnostics", () => {
    const d = vscode.languages.getDiagnostics(uri);
    return d.length && d;
  });
  assert.equal(shown.length, 1);
  assert.equal(shown[0].severity, vscode.DiagnosticSeverity.Error);
  assert.equal(doc.getText(shown[0].range), "grain order_id");
  assert.equal(doc.getText(shown[0].relatedInformation[0].location.range), "payments p");
  // Problems in files that are not open are listed too. They arrive separately for each file
  const other = vscode.Uri.file(path.join(root, "status/status.sqpt"));
  await until("diagnostics of the other file", () => vscode.languages.getDiagnostics(other).length === 3);

  const at = (text) => doc.positionAt(doc.getText().indexOf(text) + 1);
  const hover = await vscode.commands.executeCommand("vscode.executeHoverProvider", uri, at("payments p on"));
  assert.ok(hover.some((h) => h.contents.some((c) => c.value.includes("payment_id"))), JSON.stringify(hover));
  const to = await vscode.commands.executeCommand("vscode.executeDefinitionProvider", uri, at("payments p on"));
  assert.equal(doc.getText(to[0].range ?? to[0].targetRange), "payments");

  // Fixing it without saving clears the problem
  const start = doc.getText().indexOf("left join payments");
  const text = doc.getText().slice(0, start).replace(", p.paid", "") + ";\n";
  const all = new vscode.Range(doc.positionAt(0), doc.positionAt(doc.getText().length));
  await editor.edit((b) => b.replace(all, text));
  await until("diagnostics to disappear", () => vscode.languages.getDiagnostics(uri).length === 0);
  await vscode.commands.executeCommand("sqpt.restart");
  await until("diagnostics after a restart", () => vscode.languages.getDiagnostics(other).length === 3);
  await vscode.commands.executeCommand("workbench.action.revertAndCloseActiveEditor");
}

exports.run = async () => {
  let result = "passed";
  try {
    await test();
  } catch (e) {
    result = `failed: ${e.stack}`;
  }
  fs.writeFileSync(process.env.SQPT_TEST_RESULT, result);
};
