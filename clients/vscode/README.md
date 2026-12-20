# Wang LSP — VS Code client

Thin zero-dependency LSP client for `wang-lsp`. It spawns the server over stdio
and maps diagnostics, definition, completion, hover, references, document
symbols, rename, formatting, semantic tokens and workspace symbols to VS Code.

## Local use

1. Build the server: `cargo build --release` at the repository root.
2. Point `wang.lsp.path` at the built binary, or put `wang-lsp` on `PATH`.
3. Press `F5` in this folder (Run Extension) or package it with `vsce package`.

No npm dependencies are required at runtime.