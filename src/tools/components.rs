//! Android components: broadcasts, services, scheduled jobs, alarms,
//! enabling/disabling components and power/background policies.

use super::{Hints, PackageArgs, RegistryBuilder, Target, Tool, ToolContext, ToolOutput, ToolSpec, Toolset};
use crate::adb::{sh_quote, validate_package};
use anyhow::{bail, Result};
use schemars::JsonSchema;
use serde::Deserialize;
use std::collections::BTreeMap;

pub fn register(r: &mut RegistryBuilder) {
    r.add(DumpPackage)
        .add(GetPackagePath)
        .add(InjectBroadcast)
        .add(StartService)
        .add(RunScheduledJob)
        .add(TriggerAlarms)
        .add(SetComponentState)
        .add(SetStandbyBucket)
        .add(SetBackgroundRestrictions);
}

/// `com.example/.Receiver` or `com.example/com.example.Receiver`.
pub fn validate_component(c: &str) -> Result<()> {
    let ok = c.split_once('/').is_some_and(|(pkg, cls)| {
        validate_package(pkg).is_ok()
            && !cls.is_empty()
            && cls.chars().all(|ch| ch.is_ascii_alphanumeric() || "._$".contains(ch))
    });
    if !ok {
        bail!("'{c}' is not a component name (expected package/.ClassName, e.g. com.example/.MyReceiver)");
    }
    Ok(())
}

fn validate_action(a: &str) -> Result<()> {
    if a.is_empty() || !a.chars().all(|c| c.is_ascii_alphanumeric() || "._".contains(c)) {
        bail!("Invalid intent action '{a}'");
    }
    Ok(())
}

// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct BroadcastArgs {
    /// Intent action, e.g. `android.intent.action.BOOT_COMPLETED` or a custom app action.
    action: String,
    /// Explicit receiver component (package/.Receiver). Recommended on Android 8+ for manifest receivers.
    component: Option<String>,
    /// String extras to attach (`--es key value`).
    #[serde(default)]
    extras: BTreeMap<String, String>,
}

pub struct InjectBroadcast;
impl Tool for InjectBroadcast {
    type Args = BroadcastArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_inject_broadcast",
        title: "Send broadcast intent",
        description: "Send a broadcast intent (optionally to an explicit receiver, with string extras) to exercise BroadcastReceivers. System-protected actions need root.",
        toolset: Toolset::App,
        hints: Hints::ACTION,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: BroadcastArgs) -> Result<ToolOutput> {
        validate_action(&a.action)?;
        let mut cmd = format!("am broadcast -a {}", a.action);
        if let Some(c) = &a.component {
            validate_component(c)?;
            cmd.push_str(&format!(" -n {}", sh_quote(c)));
        }
        for (k, v) in &a.extras {
            cmd.push_str(&format!(" --es {} {}", sh_quote(k), sh_quote(v)));
        }
        let out = ctx.device()?.shell(&cmd)?;
        if out.contains("SecurityException") {
            bail!("Broadcast rejected: '{}' is a protected system broadcast (root required).\n{}", a.action, out.trim());
        }
        Ok(ToolOutput::text(out.trim().to_string()))
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct ServiceArgs {
    /// Service component (package/.ServiceClass).
    component: String,
    /// Start as a foreground service (Android 8+ requirement for background apps).
    #[serde(default)]
    foreground: bool,
}

pub struct StartService;
impl Tool for StartService {
    type Args = ServiceArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_start_service",
        title: "Start service",
        description: "Start an app Service component directly (am start-service / start-foreground-service).",
        toolset: Toolset::App,
        hints: Hints::ACTION,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: ServiceArgs) -> Result<ToolOutput> {
        validate_component(&a.component)?;
        let verb = if a.foreground { "start-foreground-service" } else { "start-service" };
        let out = ctx.device()?.shell(format!("am {verb} -n {}", sh_quote(&a.component)))?;
        if out.contains("Error") || out.contains("Exception") {
            bail!("Service start failed: {}", out.trim());
        }
        Ok(ToolOutput::text(out.trim().to_string()))
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct JobArgs {
    /// Package that owns the job.
    package_name: String,
    /// JobScheduler job id.
    job_id: i64,
}

pub struct RunScheduledJob;
impl Tool for RunScheduledJob {
    type Args = JobArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_run_scheduled_job",
        title: "Force-run scheduled job",
        description: "Force a JobScheduler / WorkManager job to run now, ignoring its constraints (cmd jobscheduler run -f).",
        toolset: Toolset::App,
        hints: Hints::ACTION,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: JobArgs) -> Result<ToolOutput> {
        validate_package(&a.package_name)?;
        let out = ctx
            .device()?
            .shell(format!("cmd jobscheduler run -f {} {}", sh_quote(&a.package_name), a.job_id))?;
        Ok(ToolOutput::text(out.trim().to_string()))
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct AlarmArgs {
    /// Only show alarms belonging to this package.
    package_name: Option<String>,
}

pub struct TriggerAlarms;
impl Tool for TriggerAlarms {
    type Args = AlarmArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_trigger_alarms",
        title: "Inspect pending alarms",
        description: "List pending AlarmManager alarms (dumpsys alarm), optionally for one package. Combine with adb_set_time to make alarms fire.",
        toolset: Toolset::App,
        hints: Hints::READ_ONLY,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: AlarmArgs) -> Result<ToolOutput> {
        let mut d = ctx.device()?;
        let out = match &a.package_name {
            Some(pkg) => {
                validate_package(pkg)?;
                d.shell(format!("dumpsys alarm | grep -F -A3 {}", sh_quote(pkg)))?
            }
            None => d.shell("dumpsys alarm")?,
        };
        Ok(ToolOutput::text(if out.trim().is_empty() { "No matching alarms.".into() } else { out }))
    }
}

// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct ComponentStateArgs {
    /// Component (package/.Class) or a whole package name.
    component_name: String,
    /// true = enable, false = disable.
    enabled: bool,
}

pub struct SetComponentState;
impl Tool for SetComponentState {
    type Args = ComponentStateArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_set_component_state",
        title: "Enable/disable component",
        description: "Enable or disable an activity, service, receiver or provider (or a whole package) via pm enable/disable-user.",
        toolset: Toolset::App,
        hints: Hints::DESTRUCTIVE,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: ComponentStateArgs) -> Result<ToolOutput> {
        if a.component_name.contains('/') {
            validate_component(&a.component_name)?;
        } else {
            validate_package(&a.component_name)?;
        }
        let verb = if a.enabled { "enable" } else { "disable-user" };
        let out = ctx.device()?.shell(format!("pm {verb} {}", sh_quote(&a.component_name)))?;
        if out.contains("Exception") || out.contains("Error") {
            bail!("pm {verb} failed: {}", out.trim());
        }
        Ok(ToolOutput::text(out.trim().to_string()))
    }
}

#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum StandbyBucket {
    Active,
    WorkingSet,
    Frequent,
    Rare,
    Restricted,
}

impl StandbyBucket {
    fn as_str(self) -> &'static str {
        match self {
            StandbyBucket::Active => "active",
            StandbyBucket::WorkingSet => "working_set",
            StandbyBucket::Frequent => "frequent",
            StandbyBucket::Rare => "rare",
            StandbyBucket::Restricted => "restricted",
        }
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct StandbyArgs {
    /// Target package.
    package_name: String,
    /// App standby bucket.
    bucket: StandbyBucket,
}

pub struct SetStandbyBucket;
impl Tool for SetStandbyBucket {
    type Args = StandbyArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_set_standby_bucket",
        title: "Set app standby bucket",
        description: "Force an app into an App Standby bucket to test job/alarm/network throttling under Doze policies.",
        toolset: Toolset::App,
        hints: Hints::IDEMPOTENT,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: StandbyArgs) -> Result<ToolOutput> {
        validate_package(&a.package_name)?;
        let mut d = ctx.device()?;
        d.shell(format!("am set-standby-bucket {} {}", sh_quote(&a.package_name), a.bucket.as_str()))?;
        let now = d.shell_trim(format!("am get-standby-bucket {}", sh_quote(&a.package_name)))?;
        Ok(ToolOutput::text(format!("{} -> {} (reported: {now})", a.package_name, a.bucket.as_str())))
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct BgRestrictArgs {
    /// Target package.
    package_name: String,
    /// true = block running in background, false = allow.
    restricted: bool,
}

pub struct SetBackgroundRestrictions;
impl Tool for SetBackgroundRestrictions {
    type Args = BgRestrictArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_set_background_restrictions",
        title: "Restrict background execution",
        description: "Restrict or allow an app running in the background (appops RUN_ANY_IN_BACKGROUND).",
        toolset: Toolset::App,
        hints: Hints::IDEMPOTENT,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: BgRestrictArgs) -> Result<ToolOutput> {
        validate_package(&a.package_name)?;
        let mode = if a.restricted { "ignore" } else { "allow" };
        let out = ctx
            .device()?
            .shell(format!("cmd appops set {} RUN_ANY_IN_BACKGROUND {mode}", sh_quote(&a.package_name)))?;
        Ok(ToolOutput::text(format!("Background execution for {}: {mode}. {}", a.package_name, out.trim())))
    }
}

// Package inspection lives here too since it is component-centric.
pub struct DumpPackage;
impl Tool for DumpPackage {
    type Args = PackageArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_dump_package",
        title: "Dump package details",
        description: "Full package report (dumpsys package): version, permissions, activities, services, receivers, providers and intent filters.",
        toolset: Toolset::App,
        hints: Hints::READ_ONLY,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: PackageArgs) -> Result<ToolOutput> {
        validate_package(&a.package_name)?;
        let out = ctx.device()?.shell(format!("dumpsys package {}", sh_quote(&a.package_name)))?;
        if out.trim().is_empty() || out.contains("Unable to find package") {
            bail!("Package {} is not installed.", a.package_name);
        }
        Ok(ToolOutput::text(out))
    }
}

pub struct GetPackagePath;
impl Tool for GetPackagePath {
    type Args = PackageArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_get_package_path",
        title: "Get APK path",
        description: "Return on-device paths of an app's APK(s), including splits. Pull them with adb_pull_file.",
        toolset: Toolset::App,
        hints: Hints::READ_ONLY,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: PackageArgs) -> Result<ToolOutput> {
        validate_package(&a.package_name)?;
        let out = ctx.device()?.shell(format!("pm path {}", sh_quote(&a.package_name)))?;
        let paths: Vec<&str> = out.lines().filter_map(|l| l.trim().strip_prefix("package:")).collect();
        if paths.is_empty() {
            bail!("Package {} is not installed.", a.package_name);
        }
        Ok(ToolOutput::text(paths.join("\n")).with_structured(serde_json::json!({ "paths": paths })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn components() {
        assert!(validate_component("com.example/.MyReceiver").is_ok());
        assert!(validate_component("com.example/com.example.Svc$Inner").is_ok());
        assert!(validate_component("com.example").is_err());
        assert!(validate_component("com.example/.X;reboot").is_err());
    }
}
