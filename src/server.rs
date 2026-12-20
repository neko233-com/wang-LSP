//! LSP server implementation and request dispatch.

use std::collections::{HashMap, HashSet};
use std::io::{self, BufReader, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Value};
use wang_core::ast::*;
use wang_core::editor::{self, Index, Symbol};
use wang_core::formatter;
use wang_core::source::{Diagnostic, Severity, SourceFile, Span};

use crate::analysis::{self, ProjectView};
use crate::{builtins, protocol, text};

const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "class", "continue", "else", "enum", "extern", "false",
    "fn", "for", "hot", "if", "implements", "import", "in", "interface", "let", "new", "pub",
    "readonly", "return", "struct", "true", "val", "var", "wang", "while",
];

const BUILTIN_TYPES: &[&str] = &[
    "bool", "string", "json", "bytes", "void", "int", "int8", "int16", "int32", "int64",
    "uint8", "uint16", "uint32", "uint64", "float32", "float64",
];

const TOKEN_TYPES: &[&str] = &[
    "keyword", "type", "function", "variable", "property", "comment", "string", "number",
    "namespace", "operator", "decorator",
];

struct Document {
    uri: String,
    path: PathBuf,
    text: String,
    version: i64,
    ast: ModuleAst,
    view: Option<ProjectView>,
    index: Option<Index>,
    published: HashSet<String>,
}

impl Document {
    fn new(uri: String, path: PathBuf, text: String, version: i64) -> Self {
        Self {
            uri,
            path,
            text,
            version,
            ast: ModuleAst::default(),
            view: None,
            index: None,
            published: HashSet::new(),
        }
    }

    fn refresh(&mut self) -> Vec<Diagnostic> {
        let analysis = analysis::analyze(&self.path, &self.text);
        self.ast = analysis.ast;
        self.view = analysis.view;
        self.index = analysis.index;
        analysis.diagnostics
    }
}

pub struct Server {
    out: BufWriter<io::StdoutLock<'static>>,
    docs: HashMap<String, Document>,
    root: Option<PathBuf>,
    shutdown: bool,
}

pub fn run() -> i32 {
    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut server = Server {
        out: BufWriter::new(io::stdout().lock()),
        docs: HashMap::new(),
        root: None,
        shutdown: false,
    };
    loop {
        match protocol::read_message(&mut reader) {
            Ok(Some(message)) => {
                if !server.handle(message) {
                    return if server.shutdown { 0 } else { 1 };
                }
            }
            Ok(None) => return 0,
            Err(error) => {
                eprintln!("wang-lsp: {error}");
                return 1;
            }
        }
    }
}

impl Server {
    fn send(&mut self, value: &Value) {
        let _ = protocol::write_message(&mut self.out, value);
    }

    fn handle(&mut self, message: Value) -> bool {
        let Some(method) = message.get("method").and_then(Value::as_str).map(str::to_string) else {
            return true;
        };
        let id = message.get("id").cloned();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        if method == "exit" {
            return false;
        }
        if let Some(id) = id {
            if self.shutdown && method != "shutdown" {
                self.send(&protocol::error_response(id, -32600, "server is shutting down"));
                return true;
            }
            match self.request(&method, &params) {
                Ok(result) => self.send(&protocol::response(id, result)),
                Err((code, message)) => self.send(&protocol::error_response(id, code, message)),
            }
        } else {
            self.notify(&method, params);
        }
        true
    }

    fn request(&mut self, method: &str, params: &Value) -> Result<Value, (i64, String)> {
        match method {
            "initialize" => {
                self.root = initialize_root(params);
                Ok(initialize_result())
            }
            "shutdown" => {
                self.shutdown = true;
                Ok(Value::Null)
            }
            "textDocument/definition" => {
                let key = document_key(params)?;
                let byte = position_byte(&self.docs, &key, params)?;
                let doc = self.docs.get(&key).ok_or_else(missing_document)?;
                Ok(definition_value(doc, byte).unwrap_or(Value::Null))
            }
            "textDocument/completion" => {
                let key = document_key(params)?;
                let byte = position_byte(&self.docs, &key, params)?;
                let doc = self.docs.get(&key).ok_or_else(missing_document)?;
                Ok(completion_value(doc, byte))
            }
            "textDocument/hover" => {
                let key = document_key(params)?;
                let byte = position_byte(&self.docs, &key, params)?;
                let doc = self.docs.get(&key).ok_or_else(missing_document)?;
                Ok(hover_value(doc, byte).unwrap_or(Value::Null))
            }
            "textDocument/references" => {
                let key = document_key(params)?;
                let byte = position_byte(&self.docs, &key, params)?;
                let include_declaration = params
                    .get("context")
                    .and_then(|c| c.get("includeDeclaration"))
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let doc = self.docs.get(&key).ok_or_else(missing_document)?;
                Ok(references_value(doc, byte, include_declaration))
            }
            "textDocument/documentSymbol" => {
                let key = document_key(params)?;
                let doc = self.docs.get(&key).ok_or_else(missing_document)?;
                Ok(document_symbols_value(doc))
            }
            "textDocument/prepareRename" => {
                let key = document_key(params)?;
                let byte = position_byte(&self.docs, &key, params)?;
                let doc = self.docs.get(&key).ok_or_else(missing_document)?;
                Ok(prepare_rename_value(doc, byte)?)
            }
            "textDocument/rename" => {
                let key = document_key(params)?;
                let byte = position_byte(&self.docs, &key, params)?;
                let new_name = params
                    .get("newName")
                    .and_then(Value::as_str)
                    .ok_or_else(|| (-32602, "missing newName".to_string()))?;
                let doc = self.docs.get(&key).ok_or_else(missing_document)?;
                Ok(rename_value(doc, byte, new_name)?)
            }
            "textDocument/formatting" => {
                let key = document_key(params)?;
                let doc = self.docs.get(&key).ok_or_else(missing_document)?;
                Ok(formatting_value(doc))
            }
            "textDocument/semanticTokens/full" => {
                let key = document_key(params)?;
                let doc = self.docs.get(&key).ok_or_else(missing_document)?;
                Ok(semantic_tokens_value(doc))
            }
            "workspace/symbol" => {
                let query = params.get("query").and_then(Value::as_str).unwrap_or("");
                let root = self
                    .root
                    .clone()
                    .or_else(|| self.docs.values().next().and_then(|d| d.path.parent().map(Path::to_path_buf)))
                    .unwrap_or_else(|| PathBuf::from("."));
                Ok(workspace_symbols_value(&root, query))
            }
            _ => Err((-32601, format!("method not found: {method}"))),
        }
    }

    fn notify(&mut self, method: &str, params: Value) {
        match method {
            "textDocument/didOpen" => {
                let Some(td) = params.get("textDocument") else { return };
                let Some(raw_uri) = td.get("uri").and_then(Value::as_str) else { return };
                let Some(content) = td.get("text").and_then(Value::as_str) else { return };
                let version = td.get("version").and_then(Value::as_i64).unwrap_or(0);
                let path = text::uri_to_path(raw_uri).unwrap_or_else(|| PathBuf::from(raw_uri));
                let key = text::path_to_uri(&path);
                let mut doc = Document::new(key.clone(), path, content.to_string(), version);
                let diagnostics = doc.refresh();
                self.docs.insert(key.clone(), doc);
                self.publish_for_document(&key, diagnostics);
            }
            "textDocument/didChange" => {
                let Some(raw_uri) = params
                    .get("textDocument")
                    .and_then(|t| t.get("uri"))
                    .and_then(Value::as_str)
                else {
                    return;
                };
                let key = canonical_key(raw_uri);
                let Some(doc) = self.docs.get_mut(&key) else { return };
                if let Some(version) = params
                    .get("textDocument")
                    .and_then(|t| t.get("version"))
                    .and_then(Value::as_i64)
                {
                    doc.version = version;
                }
                if let Some(changes) = params.get("contentChanges").and_then(Value::as_array) {
                    for change in changes {
                        let new_text = change.get("text").and_then(Value::as_str).unwrap_or("");
                        if let Some(range) = change.get("range") {
                            let start = (
                                range["start"]["line"].as_u64().unwrap_or(0) as u32,
                                range["start"]["character"].as_u64().unwrap_or(0) as u32,
                            );
                            let end = (
                                range["end"]["line"].as_u64().unwrap_or(0) as u32,
                                range["end"]["character"].as_u64().unwrap_or(0) as u32,
                            );
                            if let (Some(s), Some(e)) = (
                                text::position_to_byte(&doc.text, start.0, start.1),
                                text::position_to_byte(&doc.text, end.0, end.1),
                            ) {
                                if s <= e {
                                    doc.text.replace_range(s..e, new_text);
                                }
                            }
                        } else {
                            doc.text = new_text.to_string();
                        }
                    }
                }
                let diagnostics = doc.refresh();
                self.publish_for_document(&key, diagnostics);
            }
            "textDocument/didClose" => {
                let Some(raw_uri) = params
                    .get("textDocument")
                    .and_then(|t| t.get("uri"))
                    .and_then(Value::as_str)
                else {
                    return;
                };
                let key = canonical_key(raw_uri);
                let Some(doc) = self.docs.remove(&key) else { return };
                let mut uris = doc.published;
                uris.insert(key);
                uris.insert(doc.uri);
                for uri in uris {
                    self.send(&protocol::notification(
                        "textDocument/publishDiagnostics",
                        json!({ "uri": uri, "diagnostics": [] }),
                    ));
                }
            }
            "textDocument/didSave" => {
                let Some(raw_uri) = params
                    .get("textDocument")
                    .and_then(|t| t.get("uri"))
                    .and_then(Value::as_str)
                else {
                    return;
                };
                let key = canonical_key(raw_uri);
                let Some(doc) = self.docs.get_mut(&key) else { return };
                let diagnostics = doc.refresh();
                self.publish_for_document(&key, diagnostics);
            }
            _ => {}
        }
    }

    fn publish_for_document(&mut self, key: &str, diagnostics: Vec<Diagnostic>) {
        let Some(doc) = self.docs.get_mut(key) else { return };
        let doc_uri = doc.uri.clone();
        let doc_version = doc.version;
        let doc_path = doc.path.clone();
        let doc_text = doc.text.clone();
        let mut grouped: HashMap<String, Vec<Value>> = HashMap::new();
        for diagnostic in diagnostics {
            let (target_uri, range_text): (String, String) = match &diagnostic.file {
                Some(file) => {
                    let uri = if same_path(&file.path, &doc_path) {
                        doc_uri.clone()
                    } else {
                        text::path_to_uri(&file.path)
                    };
                    (uri, file.text.clone())
                }
                None => (doc_uri.clone(), doc_text.clone()),
            };
            let range = match diagnostic.span {
                Some(span) => {
                    text::range_from_bytes(&range_text, span.start as usize, span.end as usize)
                }
                None => text::zero_range(),
            };
            let mut message = diagnostic.message.clone();
            for note in &diagnostic.notes {
                message.push('\n');
                message.push_str(note);
            }
            let mut item = json!({
                "range": range,
                "severity": if diagnostic.severity == Severity::Error { 1 } else { 2 },
                "source": "wang",
                "message": message,
            });
            if let Some(code) = &diagnostic.code {
                item["code"] = json!(code);
            }
            grouped.entry(target_uri).or_default().push(item);
        }
        grouped.entry(doc_uri.clone()).or_default();
        let new_uris: HashSet<String> = grouped.keys().cloned().collect();
        let stale: Vec<String> = doc.published.difference(&new_uris).cloned().collect();
        doc.published = new_uris;

        let mut messages = Vec::new();
        for (uri, items) in grouped {
            let mut payload = json!({ "uri": uri, "diagnostics": items });
            if uri == doc_uri {
                payload["version"] = json!(doc_version);
            }
            messages.push(protocol::notification(
                "textDocument/publishDiagnostics",
                payload,
            ));
        }
        for uri in stale {
            messages.push(protocol::notification(
                "textDocument/publishDiagnostics",
                json!({ "uri": uri, "diagnostics": [] }),
            ));
        }
        for message in messages {
            self.send(&message);
        }
    }
}

fn canonical_key(uri: &str) -> String {
    text::uri_to_path(uri)
        .map(|path| text::path_to_uri(&path))
        .unwrap_or_else(|| uri.to_string())
}

fn missing_document() -> (i64, String) {
    (-32602, "document is not open".to_string())
}

fn document_key(params: &Value) -> Result<String, (i64, String)> {
    let uri = params
        .get("textDocument")
        .and_then(|t| t.get("uri"))
        .and_then(Value::as_str)
        .ok_or_else(|| (-32602, "missing textDocument.uri".to_string()))?;
    Ok(canonical_key(uri))
}

fn position_byte(
    docs: &HashMap<String, Document>,
    key: &str,
    params: &Value,
) -> Result<usize, (i64, String)> {
    let line = params
        .get("position")
        .and_then(|p| p.get("line"))
        .and_then(Value::as_u64)
        .ok_or_else(|| (-32602, "missing position.line".to_string()))? as u32;
    let character = params
        .get("position")
        .and_then(|p| p.get("character"))
        .and_then(Value::as_u64)
        .ok_or_else(|| (-32602, "missing position.character".to_string()))? as u32;
    let doc = docs.get(key).ok_or_else(missing_document)?;
    text::position_to_byte(&doc.text, line, character)
        .ok_or_else(|| (-32602, "invalid position (outside document or split scalar)".to_string()))
}

fn initialize_root(params: &Value) -> Option<PathBuf> {
    if let Some(folders) = params.get("workspaceFolders").and_then(Value::as_array) {
        for folder in folders {
            if let Some(uri) = folder.get("uri").and_then(Value::as_str) {
                if let Some(path) = text::uri_to_path(uri) {
                    return Some(path);
                }
            }
        }
    }
    if let Some(uri) = params.get("rootUri").and_then(Value::as_str) {
        if let Some(path) = text::uri_to_path(uri) {
            return Some(path);
        }
    }
    params
        .get("rootPath")
        .and_then(Value::as_str)
        .map(PathBuf::from)
}

fn initialize_result() -> Value {
    json!({
        "capabilities": {
            "positionEncoding": "utf-16",
            "textDocumentSync": {
                "openClose": true,
                "change": 2,
                "save": { "includeText": false }
            },
            "completionProvider": {
                "triggerCharacters": [".", ":"],
                "resolveProvider": false
            },
            "hoverProvider": true,
            "definitionProvider": true,
            "referencesProvider": true,
            "documentSymbolProvider": true,
            "renameProvider": { "prepareProvider": true },
            "documentFormattingProvider": true,
            "semanticTokensProvider": {
                "legend": { "tokenTypes": TOKEN_TYPES, "tokenModifiers": [] },
                "full": true
            },
            "workspaceSymbolProvider": true
        },
        "serverInfo": { "name": "wang-lsp", "version": env!("CARGO_PKG_VERSION") }
    })
}

fn same_path(a: &Path, b: &Path) -> bool {
    text::path_to_uri(a) == text::path_to_uri(b)
}

fn location_value(uri: &str, source_text: &str, start: usize, end: usize) -> Value {
    json!({
        "uri": uri,
        "range": text::range_from_bytes(source_text, start, end)
    })
}

fn definition_value(doc: &Document, byte: usize) -> Option<Value> {
    if let Some(index) = &doc.index {
        let utf16 = text::byte_to_utf16(&doc.text, byte);
        if let Ok(symbol) = index.query(utf16, None) {
            let first = *symbol.offsets.first()?;
            let length = symbol.name.encode_utf16().count();
            if let (Some(start), Some(end)) = (
                text::utf16_to_byte(&doc.text, first),
                text::utf16_to_byte(&doc.text, first + length),
            ) {
                return Some(location_value(&doc.uri, &doc.text, start, end));
            }
        }
    }
    let (word_start, word_end) = text::word_range_at(&doc.text, byte)?;
    let name = &doc.text[word_start..word_end];
    let qualifier = qualifier_before(&doc.text, word_start);
    let view = doc.view.as_ref()?;
    let decl = view.resolve_decl(name, qualifier.as_deref())?;
    let source = &view.modules[decl.module].source;
    Some(location_value(
        &text::path_to_uri(&decl.file),
        &source.text,
        decl.name_span.start as usize,
        decl.name_span.end as usize,
    ))
}

fn qualifier_before(text: &str, word_start: usize) -> Option<Vec<String>> {
    let bytes = text.as_bytes();
    let mut position = word_start;
    let mut parts = Vec::new();
    loop {
        let mut cursor = position;
        while cursor > 0 && bytes[cursor - 1].is_ascii_whitespace() {
            cursor -= 1;
        }
        if cursor == 0 || bytes[cursor - 1] != b'.' {
            break;
        }
        cursor -= 1;
        while cursor > 0 && bytes[cursor - 1].is_ascii_whitespace() {
            cursor -= 1;
        }
        let end = cursor;
        while cursor > 0 {
            let Some(ch) = text[..cursor].chars().next_back() else { break };
            if text::is_ident_char(ch) {
                cursor -= ch.len_utf8();
            } else {
                break;
            }
        }
        if cursor == end {
            break;
        }
        parts.push(text[cursor..end].to_string());
        position = cursor;
    }
    if parts.is_empty() {
        None
    } else {
        parts.reverse();
        Some(parts)
    }
}

fn occurrence_range(doc: &Document, symbol: &Symbol, utf16: usize) -> Option<Value> {
    let length = symbol.name.encode_utf16().count();
    let start = *symbol
        .offsets
        .iter()
        .find(|&&p| p <= utf16 && utf16 < p + length)?;
    let start_byte = text::utf16_to_byte(&doc.text, start)?;
    let end_byte = text::utf16_to_byte(&doc.text, start + length)?;
    Some(text::range_from_bytes(&doc.text, start_byte, end_byte))
}

fn prepare_rename_value(doc: &Document, byte: usize) -> Result<Value, (i64, String)> {
    let index = doc
        .index
        .as_ref()
        .ok_or_else(|| (-32602, "document has syntax errors".to_string()))?;
    let utf16 = text::byte_to_utf16(&doc.text, byte);
    let symbol = index.query(utf16, None).map_err(|e| (-32602, e))?;
    let range = occurrence_range(doc, symbol, utf16)
        .ok_or_else(|| (-32602, "no symbol occurrence at position".to_string()))?;
    Ok(json!({ "range": range, "placeholder": symbol.name }))
}

fn rename_value(doc: &Document, byte: usize, new_name: &str) -> Result<Value, (i64, String)> {
    let index = doc
        .index
        .as_ref()
        .ok_or_else(|| (-32602, "document has syntax errors".to_string()))?;
    let utf16 = text::byte_to_utf16(&doc.text, byte);
    let symbol = index
        .query(utf16, Some(new_name))
        .map_err(|e| (-32602, e))?;
    let length = symbol.name.encode_utf16().count();
    let mut edits = Vec::new();
    for offset in &symbol.offsets {
        let (Some(start), Some(end)) = (
            text::utf16_to_byte(&doc.text, *offset),
            text::utf16_to_byte(&doc.text, *offset + length),
        ) else {
            return Err((-32602, "rename offset splits a Unicode scalar".to_string()));
        };
        edits.push(json!({
            "range": text::range_from_bytes(&doc.text, start, end),
            "newText": new_name
        }));
    }
    let mut changes = serde_json::Map::new();
    changes.insert(doc.uri.clone(), Value::Array(edits));
    Ok(json!({ "changes": Value::Object(changes) }))
}

fn references_value(doc: &Document, byte: usize, include_declaration: bool) -> Value {
    if let Some(index) = &doc.index {
        let utf16 = text::byte_to_utf16(&doc.text, byte);
        if let Ok(symbol) = index.query(utf16, None) {
            let length = symbol.name.encode_utf16().count();
            let mut locations = Vec::new();
            for (position, offset) in symbol.offsets.iter().enumerate() {
                if position == 0 && !include_declaration {
                    continue;
                }
                if let (Some(start), Some(end)) = (
                    text::utf16_to_byte(&doc.text, *offset),
                    text::utf16_to_byte(&doc.text, *offset + length),
                ) {
                    locations.push(location_value(&doc.uri, &doc.text, start, end));
                }
            }
            return Value::Array(locations);
        }
    }
    if !include_declaration {
        return json!([]);
    }
    let Some((word_start, word_end)) = text::word_range_at(&doc.text, byte) else {
        return json!([]);
    };
    let name = &doc.text[word_start..word_end];
    let qualifier = qualifier_before(&doc.text, word_start);
    let Some(view) = doc.view.as_ref() else { return json!([]) };
    let Some(decl) = view.resolve_decl(name, qualifier.as_deref()) else {
        return json!([]);
    };
    if !same_path(&decl.file, &doc.path) {
        return json!([]);
    }
    let source = &view.modules[decl.module].source;
    json!([location_value(
        &text::path_to_uri(&decl.file),
        &source.text,
        decl.name_span.start as usize,
        decl.name_span.end as usize,
    )])
}

fn signature_or_name(source_text: &str, offset: usize, name: &str) -> String {
    let signature = analysis::signature_at(source_text, offset);
    if signature.is_empty() {
        name.to_string()
    } else {
        signature
    }
}

fn hover_value(doc: &Document, byte: usize) -> Option<Value> {
    if let Some(index) = &doc.index {
        let utf16 = text::byte_to_utf16(&doc.text, byte);
        if let Ok(symbol) = index.query(utf16, None) {
            if let Some(decl_offset) = symbol.offsets.first().copied() {
                if let Some(decl_byte) = text::utf16_to_byte(&doc.text, decl_offset) {
                    let signature = signature_or_name(&doc.text, decl_byte, &symbol.name);
                    let content = format!(
                        "```wang\n{}\n```\n\nWang {} `{}`",
                        signature, symbol.kind, symbol.name
                    );
                    let mut hover = json!({
                        "contents": { "kind": "markdown", "value": content }
                    });
                    if let Some(range) = occurrence_range(doc, symbol, utf16) {
                        hover["range"] = range;
                    }
                    return Some(hover);
                }
            }
        }
    }
    if let Some((chain, span)) = analysis::builtin_chain_at(&doc.text, byte) {
        if builtins::BUILTINS.contains(&chain.as_str()) || builtins::is_namespace(&chain) {
            let content = format!(
                "```wang\n{}\n```\n\nWang builtin `{}`",
                chain, chain
            );
            return Some(json!({
                "contents": { "kind": "markdown", "value": content },
                "range": text::range_from_bytes(&doc.text, span.start as usize, span.end as usize)
            }));
        }
    }
    let (word_start, word_end) = text::word_range_at(&doc.text, byte)?;
    let name = &doc.text[word_start..word_end];
    let qualifier = qualifier_before(&doc.text, word_start);
    let view = doc.view.as_ref()?;
    let decl = view.resolve_decl(name, qualifier.as_deref())?;
    let source = &view.modules[decl.module].source;
    let signature = signature_or_name(&source.text, decl.item_span.start as usize, &decl.name);
    let content = format!(
        "```wang\n{}\n```\n\nWang {} `{}`",
        signature, decl.kind, decl.name
    );
    Some(json!({
        "contents": { "kind": "markdown", "value": content },
        "range": text::range_from_bytes(&doc.text, word_start, word_end)
    }))
}

fn symbol_kind_from_decl(kind: &str) -> u32 {
    match kind {
        "fn" => 12,
        "method" => 6,
        "class" => 5,
        "struct" => 23,
        "enum" => 10,
        "interface" => 11,
        "global" => 13,
        "field" => 8,
        "variant" => 22,
        _ => 13,
    }
}

fn completion_kind_from_decl(kind: &str) -> u32 {
    match kind {
        "fn" => 3,
        "method" => 2,
        "class" => 7,
        "struct" => 22,
        "enum" => 13,
        "interface" => 8,
        "global" => 6,
        "field" => 5,
        "variant" => 20,
        _ => 6,
    }
}

fn completion_kind_from_index(kind: &str) -> u32 {
    match kind {
        "function" => 3,
        "method" => 2,
        "field" => 5,
        "class" => 7,
        "struct" => 22,
        "enum" => 13,
        "variant" => 20,
        "interface" => 8,
        "global" => 6,
        "parameter" | "local" | "loop" => 6,
        _ => 6,
    }
}

fn completion_item(label: &str, kind: u32, detail: Option<&str>, sort_text: &str) -> Value {
    let mut item = json!({
        "label": label,
        "kind": kind,
        "insertText": label,
        "sortText": sort_text
    });
    if let Some(detail) = detail {
        item["detail"] = json!(detail);
    }
    item
}

fn starts_with_ci(label: &str, prefix: &str) -> bool {
    if prefix.is_empty() {
        return true;
    }
    label
        .to_ascii_lowercase()
        .starts_with(&prefix.to_ascii_lowercase())
}

struct CompletionCollector {
    entries: Vec<(u8, String, String, Value)>,
    prefix: String,
}

impl CompletionCollector {
    fn push(&mut self, label: &str, kind: u32, detail: &str, priority: u8) {
        if !starts_with_ci(label, &self.prefix) {
            return;
        }
        let sort_text = format!("{priority}{label}");
        self.entries.push((
            priority,
            label.to_string(),
            detail.to_string(),
            completion_item(label, kind, Some(detail), &sort_text),
        ));
    }

    fn finish(mut self) -> Vec<Value> {
        self.entries
            .sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for (_, label, _, item) in self.entries {
            if seen.insert(label) {
                out.push(item);
            }
        }
        out
    }
}

fn completion_value(doc: &Document, byte: usize) -> Value {
    let offset = byte.min(doc.text.len());
    let mut word_start = offset;
    while word_start > 0 {
        let Some(ch) = doc.text[..word_start].chars().next_back() else { break };
        if text::is_ident_char(ch) {
            word_start -= ch.len_utf8();
        } else {
            break;
        }
    }
    let prefix = doc.text[word_start..offset.min(doc.text.len())].to_string();
    let qualifier = qualifier_before(&doc.text, word_start);
    let mut collector = CompletionCollector {
        entries: Vec::new(),
        prefix: prefix.clone(),
    };

    if let Some(segments) = &qualifier {
        let joined = segments.join(".");
        if builtins::is_namespace(&segments[0]) {
            for (label, nested, full) in builtins::members_after(&joined, &prefix) {
                collector.push(
                    &label,
                    if nested { 9 } else { 3 },
                    &full,
                    0,
                );
            }
        } else if let Some(view) = &doc.view {
            for decl in view.member_decls(segments) {
                collector.push(
                    &decl.name,
                    completion_kind_from_decl(decl.kind),
                    decl.kind,
                    0,
                );
            }
        }
        return Value::Array(collector.finish());
    }

    if let Some(index) = &doc.index {
        for symbol in &index.symbols {
            collector.push(
                &symbol.name,
                completion_kind_from_index(symbol.kind),
                symbol.kind,
                0,
            );
        }
    }
    if let Some(view) = &doc.view {
        for decl in view.visible_top_decls() {
            collector.push(
                &decl.name,
                completion_kind_from_decl(decl.kind),
                decl.kind,
                0,
            );
        }
    }
    for namespace in builtins::NAMESPACES {
        collector.push(namespace, 9, "builtin namespace", 1);
    }
    for ty in BUILTIN_TYPES {
        collector.push(ty, 14, "builtin type", 1);
    }
    for keyword in KEYWORDS {
        collector.push(keyword, 14, "keyword", 2);
    }
    Value::Array(collector.finish())
}

fn make_document_symbol(
    name: &str,
    kind: u32,
    item_span: Span,
    name_span: Span,
    source: &Arc<SourceFile>,
    children: Vec<Value>,
) -> Value {
    let range = text::range_from_bytes(&source.text, item_span.start as usize, item_span.end as usize);
    let selection = text::range_from_bytes(&source.text, name_span.start as usize, name_span.end as usize);
    let mut symbol = json!({
        "name": name,
        "kind": kind,
        "range": range,
        "selectionRange": selection
    });
    if !children.is_empty() {
        symbol["children"] = Value::Array(children);
    }
    symbol
}

fn fn_symbol(
    function: &FnDecl,
    source: &Arc<SourceFile>,
    kind: u32,
) -> Value {
    let name_span = analysis::find_name_span(source, function.span, &function.name);
    make_document_symbol(&function.name, kind, function.span, name_span, source, Vec::new())
}

fn item_symbol(item: &Item, source: &Arc<SourceFile>) -> Option<Value> {
    match item {
        Item::Fn(f) => Some(fn_symbol(f, source, 12)),
        Item::Struct(s) => {
            let kind = if s.is_value { 23 } else { 5 };
            let name_span = analysis::find_name_span(source, s.span, &s.name);
            let mut children = Vec::new();
            for field in &s.fields {
                let field_span = analysis::find_name_span(source, field.span, &field.name);
                children.push(make_document_symbol(
                    &field.name,
                    8,
                    field.span,
                    field_span,
                    source,
                    Vec::new(),
                ));
            }
            for method in s.methods.iter().chain(s.associated.iter()) {
                children.push(fn_symbol(method, source, 6));
            }
            Some(make_document_symbol(&s.name, kind, s.span, name_span, source, children))
        }
        Item::Enum(e) => {
            let name_span = analysis::find_name_span(source, e.span, &e.name);
            let mut children = Vec::new();
            for variant in &e.variants {
                let variant_span = analysis::find_name_span(source, variant.span, &variant.name);
                children.push(make_document_symbol(
                    &variant.name,
                    22,
                    variant.span,
                    variant_span,
                    source,
                    Vec::new(),
                ));
            }
            Some(make_document_symbol(&e.name, 10, e.span, name_span, source, children))
        }
        Item::Interface(i) => {
            let name_span = analysis::find_name_span(source, i.span, &i.name);
            let mut children = Vec::new();
            for method in &i.methods {
                children.push(fn_symbol(method, source, 6));
            }
            Some(make_document_symbol(&i.name, 11, i.span, name_span, source, children))
        }
        Item::Global(g) => {
            let name_span = analysis::find_name_span(source, g.span, &g.name);
            let kind = if g.mutable { 13 } else { 14 };
            Some(make_document_symbol(&g.name, kind, g.span, name_span, source, Vec::new()))
        }
        Item::Import(_) => None,
    }
}

fn document_symbols_value(doc: &Document) -> Value {
    let source = SourceFile::new(doc.path.clone(), doc.text.clone());
    let mut symbols = Vec::new();
    for item in &doc.ast.items {
        if let Some(symbol) = item_symbol(item, &source) {
            symbols.push(symbol);
        }
    }
    Value::Array(symbols)
}

fn formatting_value(doc: &Document) -> Value {
    if formatter::validate_syntax(&doc.path, &doc.text).is_err() {
        return Value::Null;
    }
    let result = formatter::format_source(&doc.text);
    if !result.changed {
        return Value::Array(Vec::new());
    }
    json!([{
        "range": text::range_from_bytes(&doc.text, 0, doc.text.len()),
        "newText": result.text
    }])
}

fn semantic_token_type(kind: &str) -> Option<u32> {
    Some(match kind {
        "keyword" => 0,
        "type" => 1,
        "function" => 2,
        "variable" | "parameter" => 3,
        "field" => 4,
        "comment" => 5,
        "string" => 6,
        "number" | "constant" => 7,
        "namespace" => 8,
        "operator" => 9,
        "annotation" => 10,
        _ => return None,
    })
}

fn semantic_tokens_value(doc: &Document) -> Value {
    let mut highlights = editor::highlights(&doc.text);
    highlights.sort_by_key(|(start, end, _)| (*start, *end));
    let mut data: Vec<u32> = Vec::new();
    let mut previous_line = 0u32;
    let mut previous_start = 0u32;
    for (start, end, kind) in highlights {
        let Some(token_type) = semantic_token_type(kind) else { continue };
        if start >= end || end > doc.text.len() {
            continue;
        }
        let mut position = start;
        while position < end {
            let mut segment_end = doc.text[position..end]
                .find('\n')
                .map(|relative| position + relative)
                .unwrap_or(end);
            if segment_end > position && doc.text.as_bytes()[segment_end - 1] == b'\r' {
                segment_end -= 1;
            }
            if segment_end > position {
                let (line, start_char) = text::offset_to_position(&doc.text, position);
                let (_, end_char) = text::offset_to_position(&doc.text, segment_end);
                let length = end_char.saturating_sub(start_char);
                if length > 0 {
                    let delta_line = line - previous_line;
                    let delta_start = if delta_line == 0 {
                        start_char.saturating_sub(previous_start)
                    } else {
                        start_char
                    };
                    data.extend_from_slice(&[delta_line, delta_start, length, token_type, 0]);
                    previous_line = line;
                    previous_start = start_char;
                }
            }
            position = if segment_end < end && doc.text.as_bytes().get(segment_end) == Some(&b'\n') {
                segment_end + 1
            } else {
                end
            };
        }
    }
    json!({ "data": data })
}

fn workspace_symbols_value(root: &Path, query: &str) -> Value {
    let decls = analysis::collect_workspace_decls(root, query);
    let items: Vec<Value> = decls
        .into_iter()
        .map(|decl| {
            json!({
                "name": decl.name,
                "kind": symbol_kind_from_decl(decl.kind),
                "location": {
                    "uri": text::path_to_uri(&decl.file),
                    "range": {
                        "start": { "line": decl.start_line, "character": decl.start_char },
                        "end": { "line": decl.end_line, "character": decl.end_char }
                    }
                }
            })
        })
        .collect();
    Value::Array(items)
}