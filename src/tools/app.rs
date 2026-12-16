//! Application lifecycle: install, launch, stop, clear, uninstall, list.

use super::{Hints, PackageArgs, RegistryBuilder, Target, Tool, ToolContext, ToolOutput, ToolSpec, Toolset};
use crate::adb::{sh_quote, validate_package};
use anyhow::{bail, Result};
use schemars::JsonSchema;
use serde::Deserialize;

pub fn register(r: &mut RegistryBuilder) {
    r.add(ListPackages)
        .add(InstallApp)
        .add(InstallMultiple)
        .add(LaunchApp)
        .add(ForceStop)
        .add(ClearAppData)
        .add(UninstallApp);
}

// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema, Clone, Copy, Default)]
#[serde(rename_all = "snake_case")]
pub enum PackageScope {
    #[default]
    All,
    ThirdParty,
    System,
    Enabled,
    Disabled,
}

#[derive(Deserialize, JsonSchema)]
pub struct ListPackagesArgs {
    /// Only return packages whose name contains this substring.
    filter: Option<String>,
    /// Which packages to list (default all).
    #[serde(default)]
    scope: PackageScope,
    /// Shortcut for scope=third_party.
    #[serde(default)]
    third_party_only: bool,
}

pub struct ListPackages;
impl Tool for ListPackages {
    type Args = ListPackagesArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_list_packages",
        title: "List packages",
        description: "List installed application package names, filtered by substring and/or scope (third-party, system, enabled, disabled).",
        toolset: Toolset::App,
        hints: Hints::READ_ONLY,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: ListPackagesArgs) -> Result<ToolOutput> {
        let scope = if a.third_party_only { PackageScope::ThirdParty } else { a.scope };
        let flag = match scope {
            PackageScope::All => "",
            PackageScope::ThirdParty => " -3",
            PackageScope::System => " -s",
            PackageScope::Enabled => " -e",
            PackageScope::Disabled => " -d",
        };
        let out = ctx.device()?.shell(format!("pm list packages{flag}"))?;
        let needle = a.filter.map(|f| f.to_lowercase());
        let mut pkgs: Vec<&str> = out
            .lines()
            .filter_map(|l| l.trim().strip_prefix("package:"))
            .filter(|p| needle.as_ref().is_none_or(|n| p.to_lowercase().contains(n)))
            .collect();
        pkgs.sort_unstable();
        let text = if pkgs.is_empty() { "No matching packages.".into() } else { pkgs.join("\n") };
        Ok(ToolOutput::text(text).with_structured(serde_json::json!({ "packages": pkgs })))
    }
}

// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct InstallArgs {
    /// Path to the .apk file on the host machine.
    apk_path: String,
    /// Allow replacing an existing install (default true).
    #[serde(default = "yes")]
    reinstall: bool,
    /// Grant all runtime permissions at install time.
    #[serde(default)]
    grant_permissions: bool,
    /// Allow installing an older version over a newer one (-d).
    #[serde(default)]
    allow_downgrade: bool,
    /// Allow test-only APKs (android:testOnly) (-t).
    #[serde(default)]
    test_only: bool,
}

fn yes() -> bool {
    true
}

pub struct InstallApp;
impl Tool for InstallApp {
    type Args = InstallArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_install_app",
        title: "Install APK",
        description: "Install or update an APK from the host filesystem onto the device.",
        toolset: Toolset::App,
        hints: Hints::IDEMPOTENT,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: InstallArgs) -> Result<ToolOutput> {
        if !std::path::Path::new(&a.apk_path).is_file() {
            bail!("APK not found on host: {}", a.apk_path);
        }
        let d = ctx.device()?;
        let mut args = vec!["install"];
        if a.reinstall {
            args.push("-r");
        }
        if a.grant_permissions {
            args.push("-g");
        }
        if a.allow_downgrade {
            args.push("-d");
        }
        if a.test_only {
            args.push("-t");
        }
        args.push(&a.apk_path);
        let out = d.host_adb(&args)?;
        if !out.contains("Success") {
            bail!("Install did not report success: {out}");
        }
        Ok(ToolOutput::text(format!("Installed {} on {}.\n{out}", a.apk_path, d.serial)))
    }
}

// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct InstallMultipleArgs {
    /// Host paths of the base APK and all split APKs of one app.
    apk_paths: Vec<String>,
    /// Grant all runtime permissions at install time.
    #[serde(default)]
    grant_permissions: bool,
}

pub struct InstallMultiple;
impl Tool for InstallMultiple {
    type Args = InstallMultipleArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_install_multiple",
        title: "Install split APKs",
        description: "Install an app delivered as a base APK plus split APKs (adb install-multiple), e.g. extracted from an App Bundle.",
        toolset: Toolset::App,
        hints: Hints::IDEMPOTENT,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: InstallMultipleArgs) -> Result<ToolOutput> {
        if a.apk_paths.is_empty() {
            bail!("`apk_paths` must contain at least one APK");
        }
        if let Some(missing) = a.apk_paths.iter().find(|p| !std::path::Path::new(p).is_file()) {
            bail!("APK not found on host: {missing}");
        }
        let d = ctx.device()?;
        let mut args = vec!["install-multiple", "-r"];
        if a.grant_permissions {
            args.push("-g");
        }
        args.extend(a.apk_paths.iter().map(String::as_str));
        let out = d.host_adb(&args)?;
        if !out.contains("Success") {
            bail!("install-multiple did not report success: {out}");
        }
        Ok(ToolOutput::text(format!("Installed {} APK(s) on {}.\n{out}", a.apk_paths.len(), d.serial)))
    }
}

// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct LaunchArgs {
    /// Application package name, e.g. com.example.app
    package_name: String,
    /// Specific activity to start (e.g. `.MainActivity` or fully qualified). Defaults to the launcher activity.
    activity: Option<String>,
}

pub struct LaunchApp;
impl Tool for LaunchApp {
    type Args = LaunchArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_launch_app",
        title: "Launch app",
        description: "Launch an installed app by package name (launcher activity by default, or a specific activity).",
        toolset: Toolset::App,
        hints: Hints::ACTION,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: LaunchArgs) -> Result<ToolOutput> {
        validate_package(&a.package_name)?;
        let mut d = ctx.device()?;
        let out = match &a.activity {
            Some(act) => d.shell(format!("am start -W -n {}", sh_quote(&format!("{}/{}", a.package_name, act))))?,
            None => d.shell(format!(
                "monkey -p {} -c android.intent.category.LAUNCHER 1",
                sh_quote(&a.package_name)
            ))?,
        };
        if out.contains("Error") || out.contains("No activities found") || out.contains("monkey aborted") {
            bail!("Failed to launch {}: {}", a.package_name, out.trim());
        }
        Ok(ToolOutput::text(format!("Launched {}.\n{}", a.package_name, out.trim())))
    }
}

// ---------------------------------------------------------------------------

pub struct ForceStop;
impl Tool for ForceStop {
    type Args = PackageArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_force_stop",
        title: "Force stop app",
        description: "Force-stop a running application by package name.",
        toolset: Toolset::App,
        hints: Hints::IDEMPOTENT,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: PackageArgs) -> Result<ToolOutput> {
        validate_package(&a.package_name)?;
        let out = ctx.device()?.shell(format!("am force-stop {}", sh_quote(&a.package_name)))?;
        Ok(ToolOutput::text(format!("Force-stopped {}. {}", a.package_name, out.trim())))
    }
}

pub struct ClearAppData;
impl Tool for ClearAppData {
    type Args = PackageArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_clear_app_data",
        title: "Clear app data",
        description: "Delete all user data and cache of an app (`pm clear`), resetting it to a fresh-install state. Irreversible.",
        toolset: Toolset::App,
        hints: Hints::DESTRUCTIVE,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: PackageArgs) -> Result<ToolOutput> {
        validate_package(&a.package_name)?;
        let out = ctx.device()?.shell_trim(format!("pm clear {}", sh_quote(&a.package_name)))?;
        if !out.contains("Success") {
            bail!("pm clear failed for {}: {out}", a.package_name);
        }
        Ok(ToolOutput::text(format!("Cleared data for {}.", a.package_name)))
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct UninstallArgs {
    /// Application package name, e.g. com.example.app
    package_name: String,
    /// Keep the app's data and cache directories.
    #[serde(default)]
    keep_data: bool,
}

pub struct UninstallApp;
impl Tool for UninstallApp {
    type Args = UninstallArgs;
    const SPEC: ToolSpec = ToolSpec {
        name: "adb_uninstall_app",
        title: "Uninstall app",
        description: "Uninstall an application package from the device.",
        toolset: Toolset::App,
        hints: Hints::DESTRUCTIVE,
        target: Target::Device,
    };
    fn run(&self, ctx: &ToolContext, a: UninstallArgs) -> Result<ToolOutput> {
        validate_package(&a.package_name)?;
        let keep = if a.keep_data { "-k " } else { "" };
        let out = ctx.device()?.shell_trim(format!("pm uninstall {keep}{}", sh_quote(&a.package_name)))?;
        if !out.contains("Success") {
            bail!("Uninstall failed for {}: {out}", a.package_name);
        }
        Ok(ToolOutput::text(format!("Uninstalled {}.", a.package_name)))
    }
}
