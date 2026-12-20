//! `wang-lsp`: Language Server Protocol server for the Wang language.
//!
//! Communicates over stdio using JSON-RPC 2.0 with `Content-Length` framing.
//! All compiler facts come from `wang-core` (parser, checker, formatter and
//! editor index); this crate only adapts them to LSP.

mod analysis;
mod builtins;
mod protocol;
mod server;
mod text;

fn main() {
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--version" | "-V" => {
                println!("wang-lsp {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--help" | "-h" => {
                println!(
                    "wang-lsp {}\n\nLanguage Server Protocol server for Wang (stdio).\n\nUSAGE:\n    wang-lsp [--stdio]\n\nOPTIONS:\n    --stdio      Communicate over stdin/stdout (default)\n    --version    Print version and exit\n    --help       Print this help and exit",
                    env!("CARGO_PKG_VERSION")
                );
                return;
            }
            _ => {}
        }
    }
    let code = server::run();
    std::process::exit(code);
}