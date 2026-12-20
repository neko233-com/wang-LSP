//! Compiler-backed document analysis for the Wang language server.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use wang_core::ast::*;
use wang_core::checker::{self, ModuleUnit};
use wang_core::editor::Index;
use wang_core::lexer::{self, TokenKind};
use wang_core::manifest::Project;
use wang_core::source::{Diagnostic, Severity, SourceFile, Span};
use wang_core::{driver, loader, parser};

#[derive(Clone)]
pub struct ModuleInfo {
    pub path: PathBuf,
    pub source: Arc<SourceFile>,
    pub ast: ModuleAst,
    pub aliases: HashMap<String, usize>,
    #[allow(dead_code)]
    pub is_dep: bool,
}

#[derive(Clone, Debug)]
pub struct Decl {
    pub name: String,
    /// One of `fn`, `struct`, `class`, `enum`, `interface`, `global`, `field`, `method`, `variant`.
    pub kind: &'static str,
    pub module: usize,
    pub file: PathBuf,
    pub name_span: Span,
    pub item_span: Span,
    pub is_pub: bool,
    pub container: Option<String>,
}

#[derive(Clone)]
pub struct ProjectView {
    #[allow(dead_code)]
    pub root: PathBuf,
    pub current: usize,
    pub modules: Vec<ModuleInfo>,
    pub decls: Vec<Decl>,
}

pub struct Analysis {
    pub diagnostics: Vec<Diagnostic>,
    pub view: Option<ProjectView>,
    pub ast: ModuleAst,
    pub index: Option<Index>,
}

pub fn analyze(path: &Path, text: &str) -> Analysis {
    let file = SourceFile::new(path.to_path_buf(), text.to_string());
    let (ast, parse_diagnostics) = parser::parse_file(file.clone());
    let has_parse_error = parse_diagnostics
        .iter()
        .any(|d| d.severity == Severity::Error);
    let index = if has_parse_error {
        None
    } else {
        Index::new(text).ok()
    };
    let mut diagnostics = parse_diagnostics;
    if has_parse_error {
        let mut view = single_view(path, file.clone(), &ast);
        if let Ok(project) = Project::discover(path) {
            if let Ok(loaded) = loader::load(&project, None) {
                if let Some(current) = loaded
                    .modules
                    .iter()
                    .position(|module| same_file(&module.source.path, path))
                {
                    let mut loaded_view =
                        build_view(project.root.clone(), &loaded.modules, current);
                    augment_aliases(&mut loaded_view, path, &ast);
                    view = loaded_view;
                }
            }
        }
        return Analysis {
            diagnostics,
            view: Some(view),
            ast,
            index,
        };
    }

    let view: Option<ProjectView>;
    match Project::discover(path) {
        Ok(project) => match loader::load(&project, None) {
            Ok(mut loaded) => {
                let mut current = None;
                for (id, module) in loaded.modules.iter_mut().enumerate() {
                    if same_file(&module.source.path, path) {
                        module.source = file.clone();
                        module.ast = ast.clone();
                        current = Some(id);
                        break;
                    }
                }
                if let Some(current) = current {
                    let allowed = if project.manifest.modules.is_default() {
                        None
                    } else {
                        Some(project.manifest.modules.effective_allow(None))
                    };
                    let built_view =
                        build_view(project.root.clone(), &loaded.modules, current);
                    match checker::check(loaded.modules, loaded.entry, allowed.as_ref()) {
                        Ok(_) => {}
                        Err(errors) => diagnostics.extend(errors),
                    }
                    view = Some(built_view);
                } else {
                    diagnostics.extend(check_standalone(path, text, &ast));
                    view = Some(single_view(path, file.clone(), &ast));
                }
            }
            Err(errors) => {
                diagnostics.extend(errors);
                view = Some(single_view(path, file.clone(), &ast));
            }
        },
        Err(_) => {
            diagnostics.extend(check_standalone(path, text, &ast));
            view = Some(single_view(path, file.clone(), &ast));
        }
    }

    dedup_diagnostics(&mut diagnostics);
    Analysis {
        diagnostics,
        view,
        ast,
        index,
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(left), Ok(right)) => left == right,
        _ => {
            let a = a.to_string_lossy().replace('\\', "/");
            let b = b.to_string_lossy().replace('\\', "/");
            a == b
        }
    }
}

fn dedup_diagnostics(diagnostics: &mut Vec<Diagnostic>) {
    let mut seen = HashSet::new();
    diagnostics.retain(|d| {
        let file = d
            .file
            .as_ref()
            .map(|f| f.path.to_string_lossy().to_string())
            .unwrap_or_default();
        let span = d.span.unwrap_or_default();
        seen.insert((
            file,
            span.start,
            span.end,
            d.code.clone(),
            d.message.clone(),
        ))
    });
}

fn check_standalone(path: &Path, text: &str, ast: &ModuleAst) -> Vec<Diagnostic> {
    if ast.items.iter().any(|item| matches!(item, Item::Import(_))) {
        return Vec::new();
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| n.ends_with(".wang"))
        .unwrap_or("main.wang")
        .to_string();
    match driver::build_sources(&name.clone(), &[(name, text.to_string())]) {
        Ok(_) => Vec::new(),
        Err(diagnostics) => diagnostics,
    }
}

fn build_view(root: PathBuf, modules: &[ModuleUnit], current: usize) -> ProjectView {
    let infos: Vec<ModuleInfo> = modules
        .iter()
        .map(|module| ModuleInfo {
            path: module.source.path.clone(),
            source: module.source.clone(),
            ast: module.ast.clone(),
            aliases: module.aliases.clone(),
            is_dep: module.is_dep,
        })
        .collect();
    let decls = collect_decls(&infos);
    ProjectView {
        root,
        current,
        modules: infos,
        decls,
    }
}

fn single_view(path: &Path, source: Arc<SourceFile>, ast: &ModuleAst) -> ProjectView {
    let infos = vec![ModuleInfo {
        path: path.to_path_buf(),
        source,
        ast: ast.clone(),
        aliases: HashMap::new(),
        is_dep: false,
    }];
    let decls = collect_decls(&infos);
    let root = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    ProjectView {
        root,
        current: 0,
        modules: infos,
        decls,
    }
}

fn augment_aliases(view: &mut ProjectView, path: &Path, ast: &ModuleAst) {
    let current = view.current;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut additions = Vec::new();
    for item in &ast.items {
        let Item::Import(import) = item else { continue };
        let alias = match (&import.alias, &import.path) {
            (Some(alias), _) => alias.clone(),
            (None, ImportPath::Package(alias)) => alias.clone(),
            (None, ImportPath::File(file)) => Path::new(file)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string(),
        };
        if let ImportPath::File(relative) = &import.path {
            let target = parent.join(relative);
            if let Some(id) = view
                .modules
                .iter()
                .position(|module| same_file(&module.path, &target))
            {
                additions.push((alias, id));
            }
        }
    }
    for (alias, id) in additions {
        view.modules[current].aliases.insert(alias, id);
    }
}

fn collect_decls(modules: &[ModuleInfo]) -> Vec<Decl> {
    let mut decls = Vec::new();
    for (module_id, module) in modules.iter().enumerate() {
        for item in &module.ast.items {
            match item {
                Item::Fn(f) => push_decl(
                    &mut decls,
                    module_id,
                    module,
                    "fn",
                    &f.name,
                    f.is_pub,
                    f.span,
                    None,
                    f.body.as_ref().map(|b| b.span.start as usize),
                ),
                Item::Struct(s) => {
                    let kind = if s.is_value { "struct" } else { "class" };
                    push_decl(
                        &mut decls,
                        module_id,
                        module,
                        kind,
                        &s.name,
                        s.is_pub,
                        s.span,
                        None,
                        None,
                    );
                    for field in &s.fields {
                        push_decl(
                            &mut decls,
                            module_id,
                            module,
                            "field",
                            &field.name,
                            true,
                            field.span,
                            Some(&s.name),
                            None,
                        );
                    }
                    for method in s.methods.iter().chain(s.associated.iter()) {
                        push_decl(
                            &mut decls,
                            module_id,
                            module,
                            "method",
                            &method.name,
                            method.is_pub,
                            method.span,
                            Some(&s.name),
                            method.body.as_ref().map(|b| b.span.start as usize),
                        );
                    }
                }
                Item::Enum(e) => {
                    push_decl(
                        &mut decls,
                        module_id,
                        module,
                        "enum",
                        &e.name,
                        e.is_pub,
                        e.span,
                        None,
                        None,
                    );
                    for variant in &e.variants {
                        push_decl(
                            &mut decls,
                            module_id,
                            module,
                            "variant",
                            &variant.name,
                            e.is_pub,
                            variant.span,
                            Some(&e.name),
                            None,
                        );
                    }
                }
                Item::Interface(i) => {
                    push_decl(
                        &mut decls,
                        module_id,
                        module,
                        "interface",
                        &i.name,
                        i.is_pub,
                        i.span,
                        None,
                        None,
                    );
                    for method in &i.methods {
                        push_decl(
                            &mut decls,
                            module_id,
                            module,
                            "method",
                            &method.name,
                            method.is_pub,
                            method.span,
                            Some(&i.name),
                            method.body.as_ref().map(|b| b.span.start as usize),
                        );
                    }
                }
                Item::Global(g) => push_decl(
                    &mut decls,
                    module_id,
                    module,
                    "global",
                    &g.name,
                    g.is_pub,
                    g.span,
                    None,
                    None,
                ),
                Item::Import(_) => {}
            }
        }
    }
    decls
}

fn push_decl(
    decls: &mut Vec<Decl>,
    module_id: usize,
    module: &ModuleInfo,
    kind: &'static str,
    name: &str,
    is_pub: bool,
    item_span: Span,
    container: Option<&str>,
    _body_start: Option<usize>,
) {
    let name_span = find_name_span(&module.source, item_span, name);
    decls.push(Decl {
        name: name.to_string(),
        kind,
        module: module_id,
        file: module.path.clone(),
        name_span,
        item_span,
        is_pub,
        container: container.map(str::to_string),
    });
}

pub fn find_name_span(source: &Arc<SourceFile>, span: Span, name: &str) -> Span {
    let start = span.start as usize;
    let end = span.end as usize;
    if start < end && end <= source.text.len() {
        let (tokens, _) = lexer::lex_range(source.clone(), start, end);
        for token in tokens {
            if let TokenKind::Ident(ident) = &token.kind {
                if ident == name {
                    return token.span;
                }
            }
        }
    }
    span
}


impl ProjectView {
    pub fn current_module(&self) -> &ModuleInfo {
        &self.modules[self.current]
    }

    fn visible_top_decl(&self, name: &str) -> Option<&Decl> {
        if let Some(decl) = self.decls.iter().find(|d| {
            d.module == self.current && d.container.is_none() && d.name == name
        }) {
            return Some(decl);
        }
        let imported = self.imported_modules();
        let mut found: Vec<&Decl> = Vec::new();
        for module in imported {
            if let Some(decl) = self.decls.iter().find(|d| {
                d.module == module
                    && d.container.is_none()
                    && d.name == name
                    && d.is_pub
            }) {
                found.push(decl);
            }
        }
        if found.len() == 1 {
            Some(found[0])
        } else {
            None
        }
    }

    fn imported_modules(&self) -> Vec<usize> {
        let mut modules: Vec<usize> = self.current_module().aliases.values().copied().collect();
        modules.sort_unstable();
        modules.dedup();
        modules
    }

    /// Resolve a declaration through loaded module alias metadata and
    /// declarations. Returns `None` when ambiguous or unresolved.
    pub fn resolve_decl(&self, name: &str, qualifier: Option<&[String]>) -> Option<&Decl> {
        match qualifier {
            Some(segments) if !segments.is_empty() => {
                let root = &segments[0];
                if let Some(&target) = self.current_module().aliases.get(root) {
                    return self.decls.iter().find(|d| {
                        d.module == target
                            && d.container.is_none()
                            && d.name == name
                            && (target == self.current || d.is_pub)
                    });
                }
                let owner = segments.last()?;
                let owner_decl = self.visible_top_decl(owner)?;
                if !matches!(owner_decl.kind, "class" | "struct" | "interface" | "enum") {
                    return None;
                }
                return self.decls.iter().find(|d| {
                    d.container.as_deref() == Some(owner_decl.name.as_str())
                        && d.name == name
                        && (d.module == self.current || d.is_pub)
                });
            }
            _ => self.visible_top_decl(name),
        }
    }

    pub fn visible_top_decls(&self) -> Vec<&Decl> {
        let mut out: Vec<&Decl> = self
            .decls
            .iter()
            .filter(|d| d.module == self.current && d.container.is_none())
            .collect();
        for module in self.imported_modules() {
            for decl in self.decls.iter().filter(|d| {
                d.module == module && d.container.is_none() && d.is_pub
            }) {
                if !out.iter().any(|d| d.name == decl.name && d.kind == decl.kind) {
                    out.push(decl);
                }
            }
        }
        out
    }

    pub fn member_decls(&self, qualifier: &[String]) -> Vec<&Decl> {
        if qualifier.is_empty() {
            return Vec::new();
        }
        let root = &qualifier[0];
        if let Some(&target) = self.current_module().aliases.get(root) {
            return self
                .decls
                .iter()
                .filter(|d| {
                    d.module == target
                        && d.container.is_none()
                        && (target == self.current || d.is_pub)
                })
                .collect();
        }
        let Some(owner) = qualifier.last() else {
            return Vec::new();
        };
        let Some(owner_decl) = self.visible_top_decl(owner) else {
            return Vec::new();
        };
        if !matches!(owner_decl.kind, "class" | "struct" | "interface" | "enum") {
            return Vec::new();
        }
        let mut out: Vec<&Decl> = self
            .decls
            .iter()
            .filter(|d| {
                d.container.as_deref() == Some(owner_decl.name.as_str())
                    && (d.module == self.current || d.is_pub)
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }
}

/// Resolve a dotted builtin name around a byte offset for hover.
pub fn builtin_chain_at(text: &str, byte_offset: usize) -> Option<(String, Span)> {
    let (word_start, _) = crate::text::word_range_at(text, byte_offset)?;
    let mut start = word_start;
    let mut parts: Vec<String> = Vec::new();
    let bytes = text.as_bytes();
    loop {
        while start > 0 && bytes[start - 1].is_ascii_whitespace() {
            start -= 1;
        }
        if start > 0 && bytes[start - 1] == b'.' {
            let dot = start - 1;
            let mut prev_end = dot;
            while prev_end > 0 && bytes[prev_end - 1].is_ascii_whitespace() {
                prev_end -= 1;
            }
            let mut ident_start = prev_end;
            while ident_start > 0 {
                let ch = text[..ident_start].chars().next_back()?;
                if crate::text::is_ident_char(ch) {
                    ident_start -= ch.len_utf8();
                } else {
                    break;
                }
            }
            if ident_start == prev_end {
                break;
            }
            parts.push(text[ident_start..prev_end].to_string());
            start = ident_start;
        } else {
            break;
        }
    }
    let (_, word_end) = crate::text::word_range_at(text, byte_offset)?;
    let mut full_parts: Vec<String> = parts.into_iter().rev().collect();
    full_parts.push(text[word_start..word_end].to_string());
    if full_parts.len() < 2 {
        return None;
    }
    Some((full_parts.join("."), Span::new(start, word_end)))
}

pub struct WorkspaceDecl {
    pub name: String,
    pub kind: &'static str,
    pub file: PathBuf,
    pub start_line: u32,
    pub start_char: u32,
    pub end_line: u32,
    pub end_char: u32,
}

pub fn collect_workspace_decls(root: &Path, query: &str) -> Vec<WorkspaceDecl> {
    let needle = query.to_ascii_lowercase();
    let mut files = Vec::new();
    walk_wang_files(root, &mut files, 0);
    let mut out = Vec::new();
    for file in files {
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        let source = SourceFile::new(file.clone(), text);
        let (ast, diagnostics) = parser::parse_file(source.clone());
        if diagnostics.iter().any(|d| d.severity == Severity::Error) {
            continue;
        }
        for item in &ast.items {
            let (name, kind, span) = match item {
                Item::Fn(f) => (&f.name, "fn", f.span),
                Item::Struct(s) => (&s.name, if s.is_value { "struct" } else { "class" }, s.span),
                Item::Enum(e) => (&e.name, "enum", e.span),
                Item::Interface(i) => (&i.name, "interface", i.span),
                Item::Global(g) => (&g.name, "global", g.span),
                Item::Import(_) => continue,
            };
            if !needle.is_empty() && !name.to_ascii_lowercase().contains(&needle) {
                continue;
            }
            let name_span = find_name_span(&source, span, name);
            let (start_line, start_char) =
                crate::text::offset_to_position(&source.text, name_span.start as usize);
            let (end_line, end_char) =
                crate::text::offset_to_position(&source.text, name_span.end as usize);
            out.push(WorkspaceDecl {
                name: name.clone(),
                kind,
                file: file.clone(),
                start_line,
                start_char,
                end_line,
                end_char,
            });
            if out.len() >= 512 {
                return out;
            }
        }
    }
    out
}

fn walk_wang_files(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > 24 || out.len() >= 4000 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        if path.is_dir() {
            if matches!(name, "target" | "build" | "dist" | ".git" | "node_modules" | ".deploy" | ".idea" | ".vscode") {
                continue;
            }
            walk_wang_files(&path, out, depth + 1);
        } else if name.ends_with(".wang") && out.len() < 4000 {
            out.push(path);
        }
    }
}

/// Signature text from a declaration's start offset, bounded to a few lines.
pub fn signature_at(text: &str, byte_offset: usize) -> String {
    let offset = byte_offset.min(text.len());
    let mut line_start = text[..offset].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let mut collected = String::new();
    for _ in 0..8 {
        let line_end = text[line_start..]
            .find('\n')
            .map(|i| line_start + i)
            .unwrap_or(text.len());
        let line = text[line_start..line_end].trim();
        let without_brace = line.trim_end_matches('{').trim();
        if !collected.is_empty() {
            collected.push(' ');
        }
        if line.contains('{') {
            let before = line.split('{').next().unwrap_or("").trim();
            if !before.is_empty() {
                collected.push_str(without_brace);
            }
            break;
        }
        collected.push_str(without_brace);
        if line.ends_with(';') || line.ends_with('}') || line_end >= text.len() {
            break;
        }
        line_start = line_end + 1;
    }
    collected.trim().to_string()
}