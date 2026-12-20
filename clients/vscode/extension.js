'use strict';

const cp = require('child_process');
const vscode = require('vscode');

const TOKEN_TYPES = [
  'keyword', 'type', 'function', 'variable', 'property', 'comment',
  'string', 'number', 'namespace', 'operator', 'decorator',
];

let serverProcess = null;
let pending = new Map();
let nextId = 1;
let readBuffer = Buffer.alloc(0);
let diagnosticCollection = null;
let output = null;

function send(message) {
  if (!serverProcess || !serverProcess.stdin.writable) return;
  const body = Buffer.from(JSON.stringify(message), 'utf8');
  const header = Buffer.from(`Content-Length: ${body.length}\r\n\r\n`, 'utf8');
  serverProcess.stdin.write(Buffer.concat([header, body]));
}

function request(method, params) {
  return new Promise((resolve, reject) => {
    const id = nextId++;
    pending.set(id, { resolve, reject });
    send({ jsonrpc: '2.0', id, method, params });
  });
}

function notify(method, params) {
  send({ jsonrpc: '2.0', method, params });
}

function toRange(range) {
  return new vscode.Range(
    range.start.line, range.start.character,
    range.end.line, range.end.character
  );
}

function toRangeJson(range) {
  return {
    start: { line: range.start.line, character: range.start.character },
    end: { line: range.end.line, character: range.end.character },
  };
}

function toSeverity(severity) {
  switch (severity) {
    case 1: return vscode.DiagnosticSeverity.Error;
    case 2: return vscode.DiagnosticSeverity.Warning;
    case 3: return vscode.DiagnosticSeverity.Information;
    case 4: return vscode.DiagnosticSeverity.Hint;
    default: return vscode.DiagnosticSeverity.Error;
  }
}

function publishDiagnostics(params) {
  const uri = vscode.Uri.parse(params.uri);
  const diagnostics = (params.diagnostics || []).map((d) => {
    const diagnostic = new vscode.Diagnostic(toRange(d.range), d.message, toSeverity(d.severity));
    if (d.source) diagnostic.source = d.source;
    if (d.code !== undefined) diagnostic.code = d.code;
    return diagnostic;
  });
  diagnosticCollection.set(uri, diagnostics);
}

function dispatch(message) {
  if (message.method) {
    if (message.method === 'textDocument/publishDiagnostics') {
      publishDiagnostics(message.params);
    } else if (message.id !== undefined) {
      send({ jsonrpc: '2.0', id: message.id, result: null });
    }
    return;
  }
  if (message.id !== undefined && pending.has(message.id)) {
    const entry = pending.get(message.id);
    pending.delete(message.id);
    if (message.error) {
      entry.reject(new Error(message.error.message));
    } else {
      entry.resolve(message.result);
    }
  }
}

function handleData(chunk) {
  readBuffer = Buffer.concat([readBuffer, chunk]);
  for (;;) {
    const headerEnd = readBuffer.indexOf('\r\n\r\n');
    if (headerEnd < 0) return;
    const header = readBuffer.slice(0, headerEnd).toString('utf8');
    const match = /content-length:\s*(\d+)/i.exec(header);
    if (!match) {
      readBuffer = readBuffer.slice(headerEnd + 4);
      continue;
    }
    const length = parseInt(match[1], 10);
    const total = headerEnd + 4 + length;
    if (readBuffer.length < total) return;
    const body = readBuffer.slice(headerEnd + 4, total).toString('utf8');
    readBuffer = readBuffer.slice(total);
    try {
      dispatch(JSON.parse(body));
    } catch (error) {
      output.appendLine(`wang-lsp: invalid message: ${error}`);
    }
  }
}

function sendDidOpen(document) {
  notify('textDocument/didOpen', {
    textDocument: {
      uri: document.uri.toString(),
      languageId: 'wang',
      version: document.version,
      text: document.getText(),
    },
  });
}

function startServer() {
  const config = vscode.workspace.getConfiguration('wang');
  const command = config.get('lsp.path', 'wang-lsp');
  const args = config.get('lsp.args', []);
  const cwd = vscode.workspace.workspaceFolders && vscode.workspace.workspaceFolders.length > 0
    ? vscode.workspace.workspaceFolders[0].uri.fsPath
    : undefined;
  output.appendLine(`Starting ${command} ${args.join(' ')}`);
  serverProcess = cp.spawn(command, args, {
    cwd,
    stdio: ['pipe', 'pipe', 'pipe'],
  });
  serverProcess.stdout.on('data', handleData);
  serverProcess.stderr.on('data', (data) => output.append(data.toString()));
  serverProcess.on('error', (error) => {
    output.appendLine(`wang-lsp failed to start: ${error.message}`);
    vscode.window.showErrorMessage(`wang-lsp failed to start: ${error.message}`);
  });
  serverProcess.on('exit', (code) => {
    output.appendLine(`wang-lsp exited with code ${code}`);
    serverProcess = null;
    for (const entry of pending.values()) {
      entry.reject(new Error('wang-lsp exited'));
    }
    pending.clear();
  });
}

async function initializeServer() {
  const folders = vscode.workspace.workspaceFolders
    ? vscode.workspace.workspaceFolders.map((f) => ({ uri: f.uri.toString(), name: f.name }))
    : null;
  const root = folders && folders.length > 0 ? folders[0] : null;
  await request('initialize', {
    processId: process.pid,
    rootUri: root ? root.uri : null,
    rootPath: root ? vscode.Uri.parse(root.uri).fsPath : null,
    workspaceFolders: folders,
    capabilities: {},
  });
  notify('initialized', {});
  for (const document of vscode.workspace.textDocuments) {
    if (document.languageId === 'wang') sendDidOpen(document);
  }
}

function completionKind(kind) {
  const map = {
    2: vscode.CompletionItemKind.Method,
    3: vscode.CompletionItemKind.Function,
    5: vscode.CompletionItemKind.Field,
    6: vscode.CompletionItemKind.Variable,
    7: vscode.CompletionItemKind.Class,
    8: vscode.CompletionItemKind.Interface,
    9: vscode.CompletionItemKind.Module,
    13: vscode.CompletionItemKind.Enum,
    14: vscode.CompletionItemKind.Keyword,
    20: vscode.CompletionItemKind.EnumMember,
    22: vscode.CompletionItemKind.Struct,
  };
  return map[kind] || vscode.CompletionItemKind.Text;
}

function symbolKind(kind) {
  const map = {
    5: vscode.SymbolKind.Class,
    6: vscode.SymbolKind.Method,
    8: vscode.SymbolKind.Field,
    10: vscode.SymbolKind.Enum,
    11: vscode.SymbolKind.Interface,
    12: vscode.SymbolKind.Function,
    13: vscode.SymbolKind.Variable,
    14: vscode.SymbolKind.Constant,
    22: vscode.SymbolKind.EnumMember,
    23: vscode.SymbolKind.Struct,
  };
  return map[kind] || vscode.SymbolKind.Variable;
}

function toLocation(location) {
  return new vscode.Location(vscode.Uri.parse(location.uri), toRange(location.range));
}

function toDocumentSymbol(symbol) {
  const result = new vscode.DocumentSymbol(
    symbol.name,
    symbol.detail || '',
    symbolKind(symbol.kind),
    toRange(symbol.range),
    toRange(symbol.selectionRange)
  );
  result.children = (symbol.children || []).map(toDocumentSymbol);
  return result;
}

function registerProviders(context) {
  context.subscriptions.push(
    vscode.languages.registerDefinitionProvider('wang', {
      async provideDefinition(document, position) {
        const result = await request('textDocument/definition', {
          textDocument: { uri: document.uri.toString() },
          position: { line: position.line, character: position.character },
        });
        if (!result) return null;
        return (Array.isArray(result) ? result : [result]).map(toLocation);
      },
    }),
    vscode.languages.registerCompletionItemProvider('wang', {
      async provideCompletionItems(document, position) {
        const result = await request('textDocument/completion', {
          textDocument: { uri: document.uri.toString() },
          position: { line: position.line, character: position.character },
        });
        const items = Array.isArray(result) ? result : (result && result.items) || [];
        return items.map((item) => {
          const completion = new vscode.CompletionItem(item.label, completionKind(item.kind));
          completion.detail = item.detail;
          completion.insertText = item.insertText || item.label;
          completion.sortText = item.sortText;
          return completion;
        });
      },
    }, '.'),
    vscode.languages.registerHoverProvider('wang', {
      async provideHover(document, position) {
        const result = await request('textDocument/hover', {
          textDocument: { uri: document.uri.toString() },
          position: { line: position.line, character: position.character },
        });
        if (!result) return null;
        const contents = result.contents && result.contents.value !== undefined
          ? result.contents.value
          : String(result.contents || '');
        const hover = new vscode.Hover(new vscode.MarkdownString(contents));
        if (result.range) hover.range = toRange(result.range);
        return hover;
      },
    }),
    vscode.languages.registerReferenceProvider('wang', {
      async provideReferences(document, position, contextInfo) {
        const result = await request('textDocument/references', {
          textDocument: { uri: document.uri.toString() },
          position: { line: position.line, character: position.character },
          context: { includeDeclaration: contextInfo.includeDeclaration },
        });
        return (result || []).map(toLocation);
      },
    }),
    vscode.languages.registerDocumentSymbolProvider('wang', {
      async provideDocumentSymbols(document) {
        const result = await request('textDocument/documentSymbol', {
          textDocument: { uri: document.uri.toString() },
        });
        return (result || []).map(toDocumentSymbol);
      },
    }),
    vscode.languages.registerRenameProvider('wang', {
      async prepareRename(document, position) {
        const result = await request('textDocument/prepareRename', {
          textDocument: { uri: document.uri.toString() },
          position: { line: position.line, character: position.character },
        });
        if (!result) return null;
        return { range: toRange(result.range), placeholder: result.placeholder };
      },
      async provideRenameEdits(document, position, newName) {
        const result = await request('textDocument/rename', {
          textDocument: { uri: document.uri.toString() },
          position: { line: position.line, character: position.character },
          newName,
        });
        if (!result) return null;
        const edit = new vscode.WorkspaceEdit();
        for (const [uri, edits] of Object.entries(result.changes || {})) {
          for (const item of edits) {
            edit.replace(vscode.Uri.parse(uri), toRange(item.range), item.newText);
          }
        }
        return edit;
      },
    }),
    vscode.languages.registerDocumentFormattingEditProvider('wang', {
      async provideDocumentFormattingEdits(document, options) {
        const result = await request('textDocument/formatting', {
          textDocument: { uri: document.uri.toString() },
          options: {
            tabSize: Number(options.tabSize) || 4,
            insertSpaces: options.insertSpaces !== false,
          },
        });
        return (result || []).map((item) => new vscode.TextEdit(toRange(item.range), item.newText));
      },
    }),
    vscode.languages.registerWorkspaceSymbolProvider({
      async provideWorkspaceSymbols(query) {
        const result = await request('workspace/symbol', { query });
        return (result || []).map((symbol) => new vscode.SymbolInformation(
          symbol.name,
          symbolKind(symbol.kind),
          '',
          toLocation(symbol.location)
        ));
      },
    }),
    vscode.languages.registerDocumentSemanticTokensProvider('wang', {
      async provideDocumentSemanticTokens(document) {
        const result = await request('textDocument/semanticTokens/full', {
          textDocument: { uri: document.uri.toString() },
        });
        return new vscode.SemanticTokens(new Uint32Array((result && result.data) || []));
      },
    }, new vscode.SemanticTokensLegend(TOKEN_TYPES, []))
  );

  context.subscriptions.push(
    vscode.workspace.onDidOpenTextDocument((document) => {
      if (document.languageId === 'wang') sendDidOpen(document);
    }),
    vscode.workspace.onDidChangeTextDocument((event) => {
      if (event.document.languageId !== 'wang' || event.contentChanges.length === 0) return;
      notify('textDocument/didChange', {
        textDocument: {
          uri: event.document.uri.toString(),
          version: event.document.version,
        },
        contentChanges: event.contentChanges.map((change) => ({
          range: toRangeJson(change.range),
          text: change.text,
        })),
      });
    }),
    vscode.workspace.onDidCloseTextDocument((document) => {
      if (document.languageId === 'wang') {
        notify('textDocument/didClose', { textDocument: { uri: document.uri.toString() } });
      }
    }),
    vscode.workspace.onDidSaveTextDocument((document) => {
      if (document.languageId === 'wang') {
        notify('textDocument/didSave', { textDocument: { uri: document.uri.toString() } });
      }
    })
  );
}

async function activate(context) {
  output = vscode.window.createOutputChannel('Wang LSP');
  diagnosticCollection = vscode.languages.createDiagnosticCollection('wang-lsp');
  context.subscriptions.push(output, diagnosticCollection);
  startServer();
  try {
    await initializeServer();
  } catch (error) {
    output.appendLine(`Initialization failed: ${error.message}`);
    vscode.window.showErrorMessage(`Wang LSP initialization failed: ${error.message}`);
  }
  registerProviders(context);
}

function deactivate() {
  if (!serverProcess) return;
  try {
    request('shutdown', null).catch(() => {});
    notify('exit', null);
  } catch (_) {
    // Ignore shutdown errors while tearing down.
  }
  const child = serverProcess;
  setTimeout(() => {
    if (child && child.exitCode === null) child.kill();
  }, 500);
}

module.exports = { activate, deactivate };