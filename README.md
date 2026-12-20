# wang-LSP

Wang 语言的 [Language Server Protocol](https://microsoft.github.io/language-server-protocol/) 服务器，复用 `neko233-com/wang` 的解析器、类型检查器、格式化器与编辑器符号索引。

## 能力

| LSP 能力 | 方法 | 说明 |
|---|---|---|
| 初始化 | `initialize` / `initialized` / `shutdown` / `exit` | 声明能力、工作区根目录、版本信息 |
| 文档同步 | `textDocument/didOpen` / `didChange` / `didSave` / `didClose` | 全量 + 增量 UTF-16 范围同步 |
| 诊断 | `textDocument/publishDiagnostics` | 语法错误与检查器诊断，复用 `wang-core` 诊断模型、错误码、行号映射与 `source = "wang"`；未保存缓冲通过内存覆盖参与检查 |
| 跳转定义 | `textDocument/definition` | 当前文件走 `wang-core::editor::Index` 解析符号；跨文件通过已加载模块别名与声明解析；无法解析返回 `null` |
| 补全 | `textDocument/completion` | 关键字、内置类型、内置命名空间、当前文件/项目声明、局部符号；`Json.`、`math.` 等点号上下文提供内置成员或导入模块公开声明 |
| 悬停 | `textDocument/hover` | 符号种类与声明签名；内置函数链如 `Json.Parse` |
| 引用 | `textDocument/references` | 当前文件已解析符号的声明与全部使用（含字符串插值） |
| 文档符号 | `textDocument/documentSymbol` | 类/结构体/枚举/接口/函数/字段/方法/变体的层级大纲 |
| 重命名 | `textDocument/prepareRename` / `textDocument/rename` | 与 `wang editor --rename` 相同的安全范围：局部变量、参数、循环变量；拒绝保留名、冲突名和非法标识符 |
| 格式化 | `textDocument/formatting` | 复用 `wang format` 的 `formatter::format_source`，语法错误时拒绝改写 |
| 语义高亮 | `textDocument/semanticTokens/full` | 基于 `editor::highlights` 的 UTF-16 增量编码（关键字/类型/函数/变量/字段/注释/字符串/数字/命名空间/运算符/注解） |
| 工作区符号 | `workspace/symbol` | 扫描工作区 `.wang` 文件顶层声明（跳过 `target`/`build`/`dist`/`.git`/`node_modules` 等目录） |

所有响应使用 LSP 0 基行号与 UTF-16 列号；非法位置或拆分 Unicode 标量返回 JSON-RPC 错误。

## 构建与运行

```bash
cargo build --release
./target/release/wang-lsp --version
./target/release/wang-lsp --stdio
```

`wang-lsp` 通过 stdin/stdout 使用 JSON-RPC 2.0（`Content-Length` 分帧）；日志只写 stderr。核心依赖固定在 `Cargo.toml` 中 `wang-core` 的 Git revision，升级王语言核心时更新该 `rev` 并提交 `Cargo.lock`。

## 编辑器接入

- VS Code：见 [`clients/vscode`](clients/vscode/README.md)。零 npm 依赖，配置 `wang.lsp.path` 指向二进制即可，提供高亮、诊断、补全、跳转、悬停、引用、大纲、重命名、格式化、语义高亮、工作区符号。
- 其他编辑器：任何支持 stdio LSP 的客户端都可直接启动 `wang-lsp --stdio`，按 `file://` URI 打开 `.wang` 文件或包目录。

## 实现边界

- 诊断覆盖普通包与单文件；项目有 `wang.toml` 时使用项目模块策略（默认 profile），缺失或无法加载项目时退化为单文件内存检查。
- 跨文件只做已加载模块别名（文件 import alias）与声明解析；不做跨文件引用列表或跨文件重命名，与 `wang` 的 `tooling-lsp` 规格 R4/R7 边界一致。
- 重命名仅允许局部绑定；函数、类型、全局声明及未解析标识符返回错误而不是猜测修改。
- 不执行用户源码，不运行入口、钩子或插件。

## 开发与验证

```bash
cargo test          # 2 个单元测试 + 3 个 stdio 集成测试（真实子进程走 JSON-RPC）
cargo check
node --check clients/vscode/extension.js
```

集成测试覆盖：能力协商与关闭、增量编辑触发的诊断发布与清除、跨模块/同文件/局部定义、`Json.` 与模块别名补全、悬停、层级文档符号、引用、局部重命名（含插值）、拒绝非局部重命名、格式化、语义高亮、工作区符号。

## 相关仓库

- 语言核心与规格：<https://github.com/neko233-com/wang>（`openspec/specs/tooling-lsp/spec.md` R4）
- 引擎：<https://github.com/neko233-com/BlackEngine>