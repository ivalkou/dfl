const vscode = require('vscode');
const { execFile } = require('child_process');

function provideDocumentFormattingEdits(document, _options, token) {
  if (!vscode.workspace.isTrusted || token.isCancellationRequested) return [];
  const version = document.version;
  const input = document.getText();
  return new Promise((resolve, reject) => {
    const child = execFile('dfl', ['fmt', '--stdin'], {
      timeout: 10000,
      maxBuffer: 16 * 1024 * 1024,
    }, (error, output, stderr) => {
      cancel.dispose();
      if (token.isCancellationRequested || document.isClosed || document.version !== version) {
        return resolve([]);
      }
      if (error || (!output && input.trim())) {
        return reject(new Error(stderr.trim() || error?.message || 'dfl fmt returned no text'));
      }
      if (output === input) return resolve([]);
      const range = new vscode.Range(document.positionAt(0), document.positionAt(input.length));
      resolve([vscode.TextEdit.replace(range, output)]);
    });
    const cancel = token.onCancellationRequested(() => child.kill());
    child.stdin.on('error', reject);
    child.stdin.end(input);
  });
}

exports.activate = context => {
  context.subscriptions.push(vscode.languages.registerDocumentFormattingEditProvider(
    'dfl', { provideDocumentFormattingEdits }
  ));
};
