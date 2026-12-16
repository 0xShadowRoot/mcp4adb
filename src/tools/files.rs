//! File transfer between host and device, and app-sandbox extraction.

use super::{Hints, RegistryBuilder, Target, Tool, ToolContext, ToolOutput, ToolSpec, Toolset};
use crate::adb::{sh_quote, validate_package};
use anyhow::{bail, Context, Result};
use schemars::JsonSchema;
use serde::Deserialize;
use std::path::PathBuf;

pub fn register(r: &mut RegistryBuilder) {
    r.add(PullFile).add(PushFile).add(ExtractAppData);
}

#[derive(Deserialize, JsonSchema)]
pub struct PullArgs {
    /// Absolute path on the device, e.g. /sdcard/Download/file.txt (directories allowed).
    remote_path: String,
    /// Destination path on the host machine.
    local_path: String,
}

pub struct PullFile;
impl Tool for PullFile {
    type Args = PullArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_pull_file",
        title: "Pull file",
        description: "Copy a file or directory from the device to the host.",
        toolset: Toolset::Files,
        hints: Hints::IDEMPOTENT,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: PullArgs) -> Result<ToolOutput> {
        let out = ctx.device()?.host_adb(&["pull", &a.remote_path, &a.local_path])?;
        Ok(ToolOutput::text(format!("Pulled {} -> {}.\n{out}", a.remote_path, a.local_path)))
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct PushArgs {
    /// Source path on the host machine.
    local_path: String,
    /// Destination path on the device, e.g. /sdcard/Download/
    remote_path: String,
}

pub struct PushFile;
impl Tool for PushFile {
    type Args = PushArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_push_file",
        title: "Push file",
        description: "Copy a file or directory from the host to the device (overwrites existing files).",
        toolset: Toolset::Files,
        hints: Hints::IDEMPOTENT,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: PushArgs) -> Result<ToolOutput> {
        if !std::path::Path::new(&a.local_path).exists() {
            bail!("Host path not found: {}", a.local_path);
        }
        let out = ctx.device()?.host_adb(&["push", &a.local_path, &a.remote_path])?;
        Ok(ToolOutput::text(format!("Pushed {} -> {}.\n{out}", a.local_path, a.remote_path)))
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct ExtractArgs {
    /// Package of a debuggable app.
    package_name: String,
    /// Sub-directory of the app's data dir to extract: `databases` (default), `shared_prefs`, `files`, `cache`, ...
    #[serde(default = "default_sub_dir")]
    sub_dir: String,
    /// Host directory to write `<package>_<sub_dir>.tar` into (default: current directory).
    #[serde(default = "default_local_dir")]
    local_dir: String,
}

fn default_sub_dir() -> String {
    "databases".into()
}
fn default_local_dir() -> String {
    ".".into()
}

pub struct ExtractAppData;
impl Tool for ExtractAppData {
    type Args = ExtractArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_extract_app_data",
        title: "Extract app sandbox data",
        description: "Export a directory from a debuggable app's private sandbox (SQLite databases, shared_prefs, files) to a .tar on the host using run-as. No root required.",
        toolset: Toolset::Files,
        hints: Hints::IDEMPOTENT, // writes a file on the host
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: ExtractArgs) -> Result<ToolOutput> {
        validate_package(&a.package_name)?;
        if a.sub_dir.is_empty()
            || a.sub_dir.starts_with('/')
            || a.sub_dir.split('/').any(|seg| seg == "..")
            || !a.sub_dir.chars().all(|c| c.is_ascii_alphanumeric() || "_-./".contains(c))
        {
            bail!("sub_dir must be a relative path inside the app data dir (got '{}')", a.sub_dir);
        }
        let mut d = ctx.device()?;
        // Stream the tarball straight over `exec:` - no temp files on the device.
        let data = d.exec_out(&format!(
            "run-as {} tar -cf - {}",
            sh_quote(&a.package_name),
            sh_quote(&a.sub_dir)
        ))?;
        let head = String::from_utf8_lossy(&data[..data.len().min(300)]);
        if data.len() < 512 || head.starts_with("run-as:") || head.contains("tar:") && data.len() < 1024 {
            bail!("Extraction failed (is the app debuggable and does '{}' exist?): {}", a.sub_dir, head.trim());
        }
        let file_name = format!("{}_{}.tar", a.package_name, a.sub_dir.replace('/', "_"));
        let dest: PathBuf = PathBuf::from(&a.local_dir).join(file_name);
        std::fs::create_dir_all(&a.local_dir).with_context(|| format!("Cannot create {}", a.local_dir))?;
        std::fs::write(&dest, &data).with_context(|| format!("Cannot write {}", dest.display()))?;
        Ok(ToolOutput::text(format!(
            "Extracted {}/{} ({} bytes) to {}",
            a.package_name,
            a.sub_dir,
            data.len(),
            dest.display()
        ))
        .with_structured(serde_json::json!({ "local_path": dest, "bytes": data.len() })))
    }
}
