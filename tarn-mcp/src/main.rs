use std::io::{self, BufRead, Write};
use tarn_mcp::server;

const USAGE: &str = "\
tarn-mcp: the Tarn MCP server. It speaks JSON-RPC over stdin/stdout;
start it from an MCP client.

Usage: tarn-mcp [--version | --help]

Other arguments are ignored.";

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("-V" | "--version") => println!("tarn-mcp {}", env!("CARGO_PKG_VERSION")),
        Some("-h" | "--help") => println!("{USAGE}"),
        _ => serve(),
    }
}

fn serve() {
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else {
            break;
        };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(reply) = server::handle_line(line) {
            let _ = writeln!(stdout, "{reply}");
            let _ = stdout.flush();
        }
    }
}
