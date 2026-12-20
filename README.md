# wang-LSP

Wang 语言的 Language Server Protocol（LSP）支持仓库。

## 目标

- 为 Wang 语言提供标准 LSP 语言服务器，接入 VS Code / JetBrains / OpenIDEA 等编辑器。
- 复用 `neko233-com/wang` 的解析器、诊断与符号能力，不重复实现语言前端。
- 后续在这里落地补全、跳转定义、查找引用、重命名、诊断与格式化等能力。

## 状态

初始化仓库，实现待接入。语言侧契约见 `neko233-com/wang` 的 `openspec/specs/tooling-lsp/spec.md`。
