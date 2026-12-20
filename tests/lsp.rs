use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{json, Value};

fn uri(path: &Path) -> String {
    format!("file://{}", path.display())
}

struct Client {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
    notifications: Vec<Value>,
}

impl Client {
    fn start() -> Self {
        let exe = env!("CARGO_BIN_EXE_wang-lsp");
        let mut child = Command::new(exe)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn wang-lsp");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
            next_id: 1,
            notifications: Vec::new(),
        }
    }

    fn send(&mut self, message: &Value) {
        let body = serde_json::to_string(message).unwrap();
        write!(
            self.stdin,
            "Content-Length: {}\r\n\r\n{}",
            body.len(),
            body
        )
        .unwrap();
        self.stdin.flush().unwrap();
    }

    fn read_message(&mut self) -> Option<Value> {
        let mut content_length = None;
        loop {
            let mut line = String::new();
            let read = self.stdout.read_line(&mut line).ok()?;
            if read == 0 {
                return None;
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                if content_length.is_some() {
                    break;
                }
                continue;
            }
            if let Some((key, value)) = trimmed.split_once(':') {
                if key.trim().eq_ignore_ascii_case("content-length") {
                    content_length = Some(value.trim().parse::<usize>().unwrap());
                }
            }
        }
        let mut body = vec![0u8; content_length.unwrap()];
        self.stdout.read_exact(&mut body).ok()?;
        serde_json::from_slice(&body).ok()
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }));
        loop {
            let message = self.read_message().expect("server closed stdout");
            if message.get("id") == Some(&json!(id)) {
                return message;
            }
            if message.get("method").is_some() {
                self.notifications.push(message);
            }
        }
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        }));
    }

    fn initialize(&mut self, root: &Path) -> Value {
        let response = self.request(
            "initialize",
            json!({
                "processId": null,
                "rootUri": uri(root),
                "capabilities": {}
            }),
        );
        self.notify("initialized", json!({}));
        response
    }

    fn wait_diagnostics(&mut self, document_uri: &str) -> Value {
        if let Some(index) = self.notifications.iter().position(|message| {
            message.get("method").and_then(Value::as_str)
                == Some("textDocument/publishDiagnostics")
                && message["params"]["uri"].as_str() == Some(document_uri)
        }) {
            return self.notifications.remove(index)["params"].clone();
        }
        loop {
            let message = self.read_message().expect("server closed stdout");
            if message.get("method").and_then(Value::as_str)
                == Some("textDocument/publishDiagnostics")
                && message["params"]["uri"].as_str() == Some(document_uri)
            {
                return message["params"].clone();
            }
            if message.get("method").is_some() {
                self.notifications.push(message);
            }
        }
    }

    fn open(&mut self, path: &Path, text: &str) -> Value {
        self.notify(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": uri(path),
                    "languageId": "wang",
                    "version": 1,
                    "text": text
                }
            }),
        );
        self.wait_diagnostics(&uri(path))
    }

    fn shutdown(mut self) {
        let response = self.request("shutdown", Value::Null);
        assert!(response.get("error").is_none(), "shutdown failed: {response}");
        self.notify("exit", Value::Null);
        let status = self.child.wait().unwrap();
        assert!(status.success(), "server exited with {status}");
    }
}

fn temp_root(name: &str) -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("lsp-test")
        .join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, content).unwrap();
}

fn demo_project(root: &Path) -> (PathBuf, PathBuf) {
    write_file(
        &root.join("wang.toml"),
        "[package]\nname = \"lsp-demo\"\nversion = \"0.1.0\"\nentry = \"src/main.wang\"\n",
    );
    let math = root.join("src/math.wang");
    write_file(
        &math,
        "pub fn add(a: int, b: int) -> int {\n    return a + b;\n}\n\npub let Limit: int = 42;\n",
    );
    let main = root.join("src/main.wang");
    write_file(&main, MAIN_SOURCE);
    (main, math)
}

const MAIN_SOURCE: &str = r#"import "math.wang" as math;

fn greet(name: string) -> string {
    return name;
}

fn main() {
    let total = math.add(1, 2);
    let message = greet("ok");
    let copy = total;
    let parsed = Json.Parse("[]");
    Io.Println("{total} {message} {copy}");
}
"#;

#[test]
fn initialize_declares_expected_capabilities_and_shuts_down() {
    let root = temp_root("initialize");
    let mut client = Client::start();
    let response = client.initialize(&root);
    let caps = &response["result"]["capabilities"];
    assert_eq!(caps["textDocumentSync"]["change"], 2);
    assert_eq!(caps["textDocumentSync"]["openClose"], true);
    assert_eq!(caps["definitionProvider"], true);
    assert_eq!(caps["referencesProvider"], true);
    assert_eq!(caps["hoverProvider"], true);
    assert_eq!(caps["documentSymbolProvider"], true);
    assert_eq!(caps["renameProvider"]["prepareProvider"], true);
    assert_eq!(caps["documentFormattingProvider"], true);
    assert_eq!(caps["workspaceSymbolProvider"], true);
    assert_eq!(caps["completionProvider"]["resolveProvider"], false);
    assert!(caps["completionProvider"]["triggerCharacters"]
        .as_array()
        .unwrap()
        .contains(&json!(".")));
    assert_eq!(caps["semanticTokensProvider"]["full"], true);
    assert_eq!(
        caps["semanticTokensProvider"]["legend"]["tokenTypes"][0],
        "keyword"
    );
    assert_eq!(response["result"]["serverInfo"]["name"], "wang-lsp");
    client.shutdown();
}

#[test]
fn diagnostics_publish_and_clear_incrementally() {
    let root = temp_root("diagnostics");
    let main = root.join("main.wang");
    let initial = "fn main() {\n    let x: int = 1;\n}\n";
    write_file(&main, initial);
    let mut client = Client::start();
    client.initialize(&root);

    let published = client.open(&main, initial);
    assert_eq!(published["version"], 1);
    assert_eq!(published["diagnostics"].as_array().unwrap().len(), 0);

    client.notify(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": uri(&main), "version": 2 },
            "contentChanges": [{
                "range": {
                    "start": { "line": 1, "character": 17 },
                    "end": { "line": 1, "character": 18 }
                },
                "text": "\"oops\""
            }]
        }),
    );
    let published = client.wait_diagnostics(&uri(&main));
    assert_eq!(published["version"], 2);
    let diagnostics = published["diagnostics"].as_array().unwrap();
    assert!(!diagnostics.is_empty(), "type mismatch must publish diagnostics");
    assert_eq!(diagnostics[0]["severity"], 1);
    assert_eq!(diagnostics[0]["source"], "wang");
    assert_eq!(diagnostics[0]["range"]["start"]["line"], 1);

    client.notify(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": uri(&main), "version": 3 },
            "contentChanges": [{
                "range": {
                    "start": { "line": 1, "character": 17 },
                    "end": { "line": 1, "character": 23 }
                },
                "text": "2"
            }]
        }),
    );
    let published = client.wait_diagnostics(&uri(&main));
    assert_eq!(published["version"], 3);
    assert_eq!(
        published["diagnostics"].as_array().unwrap().len(),
        0,
        "fixing the edit must clear diagnostics"
    );
    client.shutdown();
}

#[test]
fn definition_completion_hover_symbols_references_rename_format_and_tokens() {
    let root = temp_root("features");
    let (main, math) = demo_project(&root);
    let mut client = Client::start();
    client.initialize(&root);
    let published = client.open(&main, MAIN_SOURCE);
    assert_eq!(
        published["diagnostics"].as_array().unwrap().len(),
        0,
        "demo project must check cleanly: {published}"
    );

    // Cross-module definition through the checked/file-module alias.
    let response = client.request(
        "textDocument/definition",
        json!({
            "textDocument": { "uri": uri(&main) },
            "position": { "line": 7, "character": 22 }
        }),
    );
    let location = &response["result"];
    assert_eq!(location["uri"], uri(&math), "definition response: {response}");
    assert_eq!(location["range"]["start"]["line"], 0);
    assert_eq!(location["range"]["start"]["character"], 7);
    assert_eq!(location["range"]["end"]["character"], 10);

    // Same-file function definition.
    let response = client.request(
        "textDocument/definition",
        json!({
            "textDocument": { "uri": uri(&main) },
            "position": { "line": 8, "character": 19 }
        }),
    );
    let location = &response["result"];
    assert_eq!(location["uri"], uri(&main));
    assert_eq!(location["range"]["start"]["line"], 2);
    assert_eq!(location["range"]["start"]["character"], 3);

    // Local binding definition.
    let response = client.request(
        "textDocument/definition",
        json!({
            "textDocument": { "uri": uri(&main) },
            "position": { "line": 9, "character": 16 }
        }),
    );
    assert_eq!(response["result"]["range"]["start"]["line"], 7);
    assert_eq!(response["result"]["range"]["start"]["character"], 8);

    // Builtin namespace completion (`Json.`).
    let mut scratch = "import \"math.wang\" as math;\nfn main() {\n    Json.\n}\n".to_string();
    client.notify(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": uri(&main), "version": 2 },
            "contentChanges": [{ "text": scratch }]
        }),
    );
    let _ = client.wait_diagnostics(&uri(&main));
    let response = client.request(
        "textDocument/completion",
        json!({
            "textDocument": { "uri": uri(&main) },
            "position": { "line": 2, "character": 9 }
        }),
    );
    let labels: Vec<&str> = response["result"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["label"].as_str())
        .collect();
    for expected in ["Parse", "Stringify", "Pretty", "Order"] {
        assert!(labels.contains(&expected), "Json. completion missing {expected}: {labels:?}");
    }

    // Module alias completion (`math.`).
    scratch = "import \"math.wang\" as math;\nfn main() {\n    math.\n}\n".to_string();
    client.notify(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": uri(&main), "version": 3 },
            "contentChanges": [{ "text": scratch }]
        }),
    );
    let _ = client.wait_diagnostics(&uri(&main));
    let response = client.request(
        "textDocument/completion",
        json!({
            "textDocument": { "uri": uri(&main) },
            "position": { "line": 2, "character": 9 }
        }),
    );
    let labels: Vec<&str> = response["result"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["label"].as_str())
        .collect();
    for expected in ["add", "Limit"] {
        assert!(labels.contains(&expected), "math. completion missing {expected}: {labels:?}");
    }

    // Restore the clean source for the remaining requests.
    client.notify(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": uri(&main), "version": 4 },
            "contentChanges": [{ "text": MAIN_SOURCE }]
        }),
    );
    let published = client.wait_diagnostics(&uri(&main));
    assert_eq!(published["diagnostics"].as_array().unwrap().len(), 0);

    // Unqualified completion includes locals, declarations, namespaces and keywords.
    scratch = MAIN_SOURCE.to_string();
    client.notify(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": uri(&main), "version": 5 },
            "contentChanges": [{ "text": scratch.replace("let copy = total;", "let copy = total;\n    gre") }]
        }),
    );
    let _ = client.wait_diagnostics(&uri(&main));
    let response = client.request(
        "textDocument/completion",
        json!({
            "textDocument": { "uri": uri(&main) },
            "position": { "line": 10, "character": 7 }
        }),
    );
    let labels: Vec<&str> = response["result"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["label"].as_str())
        .collect();
    assert!(labels.contains(&"greet"), "missing declaration candidate: {labels:?}");
    let response = client.request(
        "textDocument/completion",
        json!({
            "textDocument": { "uri": uri(&main) },
            "position": { "line": 10, "character": 4 }
        }),
    );
    let labels: Vec<&str> = response["result"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["label"].as_str())
        .collect();
    assert!(labels.contains(&"greet"), "missing declaration candidate: {labels:?}");
    assert!(labels.contains(&"Json"), "missing namespace candidate: {labels:?}");
    assert!(labels.contains(&"return"), "missing keyword candidate: {labels:?}");

    // Restore again.
    client.notify(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": uri(&main), "version": 6 },
            "contentChanges": [{ "text": MAIN_SOURCE }]
        }),
    );
    let _ = client.wait_diagnostics(&uri(&main));

    // Hover on the cross-module function call and on a builtin call.
    let response = client.request(
        "textDocument/hover",
        json!({
            "textDocument": { "uri": uri(&main) },
            "position": { "line": 7, "character": 22 }
        }),
    );
    let hover = response["result"]["contents"]["value"].as_str().unwrap_or("");
    assert!(hover.contains("fn add"), "hover: {hover:?}");
    assert!(hover.contains("Wang fn `add`"), "hover: {hover:?}");

    let response = client.request(
        "textDocument/hover",
        json!({
            "textDocument": { "uri": uri(&main) },
            "position": { "line": 10, "character": 23 }
        }),
    );
    let hover = response["result"]["contents"]["value"].as_str().unwrap_or("");
    assert!(hover.contains("Json.Parse"), "builtin hover: {hover:?}");

    // Document symbols are hierarchical and carry UTF-16 ranges.
    let response = client.request(
        "textDocument/documentSymbol",
        json!({ "textDocument": { "uri": uri(&main) } }),
    );
    let symbols = response["result"].as_array().unwrap();
    let names: Vec<&str> = symbols.iter().filter_map(|s| s["name"].as_str()).collect();
    assert_eq!(names, vec!["greet", "main"]);
    assert_eq!(symbols[0]["selectionRange"]["start"]["line"], 2);
    assert_eq!(symbols[0]["selectionRange"]["start"]["character"], 3);

    // References for greet: declaration plus call.
    let response = client.request(
        "textDocument/references",
        json!({
            "textDocument": { "uri": uri(&main) },
            "position": { "line": 2, "character": 4 },
            "context": { "includeDeclaration": true }
        }),
    );
    assert_eq!(response["result"].as_array().unwrap().len(), 2);
    let response = client.request(
        "textDocument/references",
        json!({
            "textDocument": { "uri": uri(&main) },
            "position": { "line": 2, "character": 4 },
            "context": { "includeDeclaration": false }
        }),
    );
    assert_eq!(response["result"].as_array().unwrap().len(), 1);

    // Local rename.
    let response = client.request(
        "textDocument/prepareRename",
        json!({
            "textDocument": { "uri": uri(&main) },
            "position": { "line": 7, "character": 9 }
        }),
    );
    assert_eq!(response["result"]["placeholder"], "total");
    let response = client.request(
        "textDocument/rename",
        json!({
            "textDocument": { "uri": uri(&main) },
            "position": { "line": 7, "character": 9 },
            "newName": "sum"
        }),
    );
    let edits = response["result"]["changes"][uri(&main)].as_array().unwrap();
    assert_eq!(edits.len(), 3, "rename must cover declaration, use and interpolation: {response}");
    assert!(edits.iter().all(|e| e["newText"] == "sum"));
    let rename_lines: Vec<u64> = edits
        .iter()
        .map(|e| e["range"]["start"]["line"].as_u64().unwrap())
        .collect();
    assert_eq!(rename_lines, vec![7, 9, 11]);

    // Renaming a function is refused rather than guessed.
    let response = client.request(
        "textDocument/rename",
        json!({
            "textDocument": { "uri": uri(&main) },
            "position": { "line": 2, "character": 4 },
            "newName": "hello"
        }),
    );
    assert!(response["error"]["message"]
        .as_str()
        .unwrap()
        .contains("Only local bindings"));

    // Formatting returns one full-document edit for an unformatted buffer.
    let unformatted = "fn main() {\nlet x = 1;\n}\n";
    client.notify(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": uri(&main), "version": 7 },
            "contentChanges": [{ "text": unformatted }]
        }),
    );
    let _ = client.wait_diagnostics(&uri(&main));
    let response = client.request(
        "textDocument/formatting",
        json!({
            "textDocument": { "uri": uri(&main) },
            "options": { "tabSize": 4, "insertSpaces": true }
        }),
    );
    let edits = response["result"].as_array().unwrap();
    assert_eq!(edits.len(), 1);
    assert!(edits[0]["newText"].as_str().unwrap().contains("    let x = 1;"));

    // Semantic tokens cover keywords/identifiers without panicking.
    let response = client.request(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": uri(&main) } }),
    );
    let data = response["result"]["data"].as_array().unwrap();
    assert!(!data.is_empty());
    assert_eq!(data.len() % 5, 0);

    // Workspace symbols search the project root.
    let response = client.request("workspace/symbol", json!({ "query": "greet" }));
    let items = response["result"].as_array().unwrap();
    assert!(items.iter().any(|item| item["name"] == "greet"));
    assert!(items
        .iter()
        .any(|item| item["location"]["uri"] == uri(&main)));

    client.shutdown();
}