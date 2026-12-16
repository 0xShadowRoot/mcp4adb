mod adb;
mod config;
mod logger;
mod protocol;
mod server;
mod tools;

use anyhow::Result;
use config::Config;
use logger::{log_error, log_info};
use server::Server;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

#[tokio::main]
async fn main() -> Result<()> {
    let config = Config::from_env();

    // `mcp4adb --list-tools` prints the generated tool catalogue (handy for docs/CI).
    if std::env::args().any(|a| a == "--list-tools") {
        let server = Server::new(config);
        println!("{}", serde_json::to_string_pretty(server.tools_list())?);
        return Ok(());
    }

    let server = Arc::new(Server::new(config));
    log_info("MAIN", "MCP4ADB listening on stdio (newline-delimited JSON-RPC).");

    // Single writer task: concurrent requests never interleave bytes on stdout.
    let (tx, mut rx) = mpsc::channel::<String>(64);
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(msg) = rx.recv().await {
            if stdout.write_all(msg.as_bytes()).await.is_err()
                || stdout.write_all(b"\n").await.is_err()
                || stdout.flush().await.is_err()
            {
                log_error("MAIN", "stdout closed; stopping writer");
                break;
            }
        }
    });

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let server = server.clone();
        let tx = tx.clone();
        // Each request runs independently so a slow tool (tcpdump, heap dump)
        // does not block `ping`, `tools/list` or other calls.
        tokio::spawn(async move {
            if let Some(response) = server.handle_line(&line).await {
                let _ = tx.send(response).await;
            }
        });
    }

    log_info("MAIN", "stdin closed; shutting down.");
    drop(tx);
    let _ = writer.await;
    Ok(())
}
