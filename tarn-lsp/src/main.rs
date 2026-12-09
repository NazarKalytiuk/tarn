//! `tarn-lsp` — Language Server Protocol implementation for Tarn test files.
//!
//! This binary speaks LSP over stdio. It is the editor-agnostic counterpart to
//! the VS Code extension in `editors/vscode`, and targets LSP clients such as
//! Claude Code, Neovim, Helix, and Emacs. See `docs/TARN_LSP.md`.

const USAGE: &str = "\
tarn-lsp: the Tarn language server. It speaks LSP over stdin/stdout;
start it from an editor.

Usage: tarn-lsp [--version | --help]

Other arguments, such as the `--stdio` that editors pass, are ignored.";

fn main() -> Result<(), Box<dyn std::error::Error + Sync + Send>> {
    let first = std::env::args().nth(1);
    match first.as_deref() {
        Some("-V" | "--version") => println!("tarn-lsp {}", env!("CARGO_PKG_VERSION")),
        Some("-h" | "--help") => println!("{USAGE}"),
        _ => tarn_lsp::run()?,
    }
    Ok(())
}
