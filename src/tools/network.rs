//! Network interception helpers: global HTTP proxy and packet capture.

use super::{Hints, RegistryBuilder, Target, Tool, ToolContext, ToolOutput, ToolSpec, Toolset};
use crate::adb::sh_quote;
use anyhow::{bail, Result};
use schemars::JsonSchema;
use serde::Deserialize;

pub fn register(r: &mut RegistryBuilder) {
    r.add(SetProxy).add(TcpdumpCapture);
}

#[derive(Deserialize, JsonSchema)]
pub struct ProxyArgs {
    /// Proxy host/IP (e.g. 10.0.2.2 for the host machine from an emulator). Omit or leave empty to clear the proxy.
    host: Option<String>,
    /// Proxy port (default 8080).
    #[serde(default = "default_port")]
    port: u16,
}

fn default_port() -> u16 {
    8080
}

pub struct SetProxy;
impl Tool for SetProxy {
    type Args = ProxyArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_set_proxy",
        title: "Set HTTP proxy",
        description: "Set or clear the device-wide HTTP proxy (for mitmproxy, Charles, Burp...). Omit host to clear.",
        toolset: Toolset::Network,
        hints: Hints::IDEMPOTENT,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: ProxyArgs) -> Result<ToolOutput> {
        let mut d = ctx.device()?;
        match a.host.as_deref().map(str::trim).filter(|h| !h.is_empty()) {
            None => {
                d.shell("settings put global http_proxy :0")?;
                Ok(ToolOutput::text("Global HTTP proxy cleared."))
            }
            Some(host) => {
                if !host.chars().all(|c| c.is_ascii_alphanumeric() || ".-:".contains(c)) {
                    bail!("Invalid proxy host '{host}'");
                }
                d.shell(format!("settings put global http_proxy {}", sh_quote(&format!("{host}:{}", a.port))))?;
                Ok(ToolOutput::text(format!("Global HTTP proxy set to {host}:{}.", a.port)))
            }
        }
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct TcpdumpArgs {
    /// Capture duration in seconds (default 10, max 240).
    #[serde(default = "default_duration")]
    duration_secs: u32,
    /// Output .pcap path on the device.
    #[serde(default = "default_pcap")]
    output_path: String,
    /// tcpdump binary on the device.
    #[serde(default = "default_tcpdump")]
    tcpdump_path: String,
}

fn default_duration() -> u32 {
    10
}
fn default_pcap() -> String {
    "/data/local/tmp/capture.pcap".into()
}
fn default_tcpdump() -> String {
    "/data/local/tmp/tcpdump".into()
}

pub struct TcpdumpCapture;
impl Tool for TcpdumpCapture {
    type Args = TcpdumpArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_tcpdump_capture",
        title: "Capture packets",
        description: "Capture raw network packets to a .pcap on the device for a fixed duration (requires a tcpdump binary on the device and usually root). Pull the file with adb_pull_file.",
        toolset: Toolset::Network,
        hints: Hints::ACTION,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: TcpdumpArgs) -> Result<ToolOutput> {
        let secs = a.duration_secs.clamp(1, 240);
        let out = ctx.device()?.shell(format!(
            "timeout {secs} {} -i any -s 0 -w {} 2>&1",
            sh_quote(&a.tcpdump_path),
            sh_quote(&a.output_path)
        ))?;
        if out.contains("not found") || out.contains("Permission denied") {
            bail!("tcpdump failed: {}", out.trim());
        }
        Ok(ToolOutput::text(format!(
            "Captured {secs}s of traffic to {} on device. Use adb_pull_file to retrieve it.\n{}",
            a.output_path,
            out.trim()
        ))
        .with_structured(serde_json::json!({ "remote_path": a.output_path })))
    }
}
