//! Logs, CPU/memory statistics and heap dumps.

use super::{Hints, PackageArgs, RegistryBuilder, Target, Tool, ToolContext, ToolOutput, ToolSpec, Toolset};
use crate::adb::{sh_quote, validate_package};
use anyhow::{bail, Result};
use schemars::JsonSchema;
use serde::Deserialize;

pub fn register(r: &mut RegistryBuilder) {
    r.add(Logcat).add(CpuMemUsage).add(MemoryStats).add(DumpHeap);
}

#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "UPPERCASE")]
pub enum Priority {
    V,
    D,
    I,
    W,
    E,
    F,
}

impl Priority {
    fn letter(self) -> char {
        match self {
            Priority::V => 'V',
            Priority::D => 'D',
            Priority::I => 'I',
            Priority::W => 'W',
            Priority::E => 'E',
            Priority::F => 'F',
        }
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct LogcatArgs {
    /// Number of most recent lines to return (default 200, max 5000).
    #[serde(default = "default_lines")]
    lines: u32,
    /// Only show logs from this running app's process.
    package_name: Option<String>,
    /// Minimum priority: V(erbose), D(ebug), I(nfo), W(arn), E(rror), F(atal).
    min_priority: Option<Priority>,
    /// Case-insensitive substring filter applied to each line (e.g. an exception name or tag).
    grep: Option<String>,
    /// Read the crash buffer (fatal exceptions / native crashes) instead of main.
    #[serde(default)]
    crash_buffer: bool,
}

fn default_lines() -> u32 {
    200
}

pub struct Logcat;
impl Tool for Logcat {
    type Args = LogcatArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_logcat",
        title: "Read logcat",
        description: "Fetch recent logcat lines, optionally filtered by app process, minimum priority, substring, or the crash buffer. Use to debug crashes and app behaviour.",
        toolset: Toolset::Diagnostics,
        hints: Hints::READ_ONLY,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: LogcatArgs) -> Result<ToolOutput> {
        let mut d = ctx.device()?;
        let lines = a.lines.clamp(1, 5000);
        let mut cmd = format!("logcat -d -v threadtime -t {lines}");
        if a.crash_buffer {
            cmd.push_str(" -b crash");
        }
        if let Some(pkg) = &a.package_name {
            validate_package(pkg)?;
            match d.pid_of(pkg)? {
                Some(pid) => cmd.push_str(&format!(" --pid={pid}")),
                None => bail!("{pkg} is not running, so its logs cannot be isolated. Launch it or omit package_name."),
            }
        }
        if let Some(p) = a.min_priority {
            cmd.push_str(&format!(" '*:{}'", p.letter()));
        }
        let mut out = d.shell(cmd)?;
        if let Some(g) = &a.grep {
            let g = g.to_lowercase();
            out = out.lines().filter(|l| l.to_lowercase().contains(&g)).collect::<Vec<_>>().join("\n");
        }
        Ok(ToolOutput::text(if out.trim().is_empty() { "(no matching log lines)".into() } else { out }))
    }
}

// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct CpuMemArgs {
    /// Optional package to include detailed memory info for.
    package_name: Option<String>,
}

pub struct CpuMemUsage;
impl Tool for CpuMemUsage {
    type Args = CpuMemArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_cpu_mem_usage",
        title: "CPU & memory overview",
        description: "System-wide CPU load (dumpsys cpuinfo) and memory summary, plus per-app memory if package_name is given.",
        toolset: Toolset::Diagnostics,
        hints: Hints::READ_ONLY,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: CpuMemArgs) -> Result<ToolOutput> {
        let mut d = ctx.device()?;
        let cpu = d.shell("dumpsys cpuinfo | head -n 40")?;
        let mem = match &a.package_name {
            Some(pkg) => {
                validate_package(pkg)?;
                d.shell(format!("dumpsys meminfo {}", sh_quote(pkg)))?
            }
            None => d.shell("cat /proc/meminfo | head -n 8")?,
        };
        Ok(ToolOutput::text(format!("=== CPU ===\n{}\n\n=== MEMORY ===\n{}", cpu.trim(), mem.trim())))
    }
}

pub struct MemoryStats;
impl Tool for MemoryStats {
    type Args = PackageArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_memory_stats",
        title: "App memory stats",
        description: "Detailed memory breakdown for one app (dumpsys meminfo: PSS, heap, views, activities). Use to spot leaks.",
        toolset: Toolset::Diagnostics,
        hints: Hints::READ_ONLY,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: PackageArgs) -> Result<ToolOutput> {
        validate_package(&a.package_name)?;
        let out = ctx.device()?.shell(format!("dumpsys meminfo {}", sh_quote(&a.package_name)))?;
        if out.contains("No process found") {
            bail!("{} is not running.", a.package_name);
        }
        Ok(ToolOutput::text(out))
    }
}

// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct DumpHeapArgs {
    /// Package of the running (debuggable) app.
    package_name: String,
    /// Device path for the .hprof (default /data/local/tmp/<package>.hprof).
    remote_path: Option<String>,
}

pub struct DumpHeap;
impl Tool for DumpHeap {
    type Args = DumpHeapArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_dump_heap",
        title: "Java heap dump",
        description: "Trigger a Java heap dump (.hprof) of a running app on the device. Retrieve it afterwards with adb_pull_file.",
        toolset: Toolset::Diagnostics,
        hints: Hints::ACTION,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: DumpHeapArgs) -> Result<ToolOutput> {
        validate_package(&a.package_name)?;
        let remote = a.remote_path.unwrap_or_else(|| format!("/data/local/tmp/{}.hprof", a.package_name));
        let out = ctx
            .device()?
            .shell(format!("am dumpheap {} {}", sh_quote(&a.package_name), sh_quote(&remote)))?;
        if out.to_lowercase().contains("error") || out.contains("Exception") {
            bail!("Heap dump failed (app must be running and debuggable): {}", out.trim());
        }
        Ok(ToolOutput::text(format!(
            "Heap dump requested for {} -> {remote}. Wait a few seconds, then pull it with adb_pull_file.\n{}",
            a.package_name,
            out.trim()
        ))
        .with_structured(serde_json::json!({ "remote_path": remote })))
    }
}
