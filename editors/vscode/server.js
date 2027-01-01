const path = require("node:path");

// How to start the server. `setting` is the `sqpt.path` setting, `folder` the first open folder, and `home` the directory of this extension.
//
// Windows looks for a command without a path in the working directory first. So the server must not start in the open folder, where a
// `sqpt.exe` from someone else could be
exports.server = (setting, folder, home) => {
  const relative = /[\\/]/.test(setting) && !path.isAbsolute(setting);
  return {
    command: relative && folder ? path.resolve(folder, setting) : setting,
    args: ["lsp"],
    options: { cwd: home },
  };
};
