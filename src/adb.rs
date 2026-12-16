//! Thin, synchronous ADB access layer shared by every tool.
//!
//! * `list_devices` talks to the ADB server directly (`host:devices-l`).
//! * `resolve_device` implements multi-device targeting with agent-friendly errors.
//! * `Device` wraps `radb::AdbDevice` and adds raw `exec:` streaming, host `adb`
//!   fallbacks (push/pull/install/emu) and consistent error context.

use crate::config::Config;
use crate::logger::log_info;
use anyhow::{bail, Context, Result};
use radb::prelude::*;
use radb::protocols::AdbProtocol;
use serde::Serialize;
use std::io::Read;
use std::process::Command;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DeviceInfo {
    pub serial: String,
    /// `device`, `offline`, `unauthorized`, `recovery`, ...
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport_id: Option<String>,
    pub is_emulator: bool,
}

pub fn list_devices(cfg: &Config) -> Result<Vec<DeviceInfo>> {
    let mut client = AdbClient::connect(cfg.adb_server.as_str()).with_context(|| {
        format!(
            "Cannot reach the ADB server at {}. Start it with `adb start-server` (or set MCP4ADB_ADB_SERVER).",
            cfg.adb_server
        )
    })?;
    client.stream.send_cmd_then_check_okay("host:devices-l")?;
    let resp = client.stream.read_response()?;
    Ok(parse_devices_l(&resp))
}

pub fn parse_devices_l(raw: &str) -> Vec<DeviceInfo> {
    raw.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let serial = parts.next()?.to_string();
            let state = parts.next()?.to_string();
            let mut info = DeviceInfo {
                is_emulator: serial.starts_with("emulator-"),
                serial,
                state,
                model: None,
                product: None,
                device: None,
                transport_id: None,
            };
            for kv in parts {
                if let Some((k, v)) = kv.split_once(':') {
                    let v = Some(v.to_string());
                    match k {
                        "model" => info.model = v,
                        "product" => info.product = v,
                        "device" => info.device = v,
                        "transport_id" => info.transport_id = v,
                        _ => {}
                    }
                }
            }
            Some(info)
        })
        .collect()
}

/// Pick the target device: explicit `serial` > configured default > the only
/// online device. Ambiguity is reported back so the agent can self-correct.
pub fn resolve_device(cfg: &Config, requested: Option<&str>) -> Result<Device> {
    if let Some(serial) = requested.or(cfg.default_serial.as_deref()) {
        return Ok(Device::new(serial, cfg));
    }
    let devices = list_devices(cfg)?;
    let online: Vec<&DeviceInfo> = devices.iter().filter(|d| d.state == "device").collect();
    match online.as_slice() {
        [only] => Ok(Device::new(&only.serial, cfg)),
        [] if devices.is_empty() => bail!(
            "No Android devices connected. Start an emulator or connect a device with USB debugging enabled, then retry."
        ),
        [] => bail!(
            "No device is ready. Found: {}. Unauthorized devices need the USB-debugging prompt accepted on screen.",
            devices.iter().map(|d| format!("{} ({})", d.serial, d.state)).collect::<Vec<_>>().join(", ")
        ),
        many => bail!(
            "Multiple devices connected: {}. Pass the `serial` argument to choose one.",
            many.iter().map(|d| d.serial.as_str()).collect::<Vec<_>>().join(", ")
        ),
    }
}

pub struct Device {
    pub serial: String,
    inner: AdbDevice<String>,
    adb_path: String,
}

impl Device {
    pub fn new(serial: &str, cfg: &Config) -> Self {
        Self {
            serial: serial.to_string(),
            inner: AdbDevice::new(serial, cfg.adb_server.clone()),
            adb_path: cfg.adb_path.clone(),
        }
    }

    /// Run a shell command and return combined output.
    pub fn shell(&mut self, cmd: impl AsRef<str>) -> Result<String> {
        let cmd = cmd.as_ref();
        log_info("ADB", &format!("[{}] shell: {}", self.serial, cmd));
        self.inner
            .shell(cmd)
            .with_context(|| format!("`adb shell {cmd}` failed on {}", self.serial))
    }

    pub fn shell_trim(&mut self, cmd: impl AsRef<str>) -> Result<String> {
        Ok(self.shell(cmd)?.trim().to_string())
    }

    /// Binary-safe equivalent of `adb exec-out <cmd>` (no PTY, no CRLF mangling).
    pub fn exec_out(&mut self, cmd: &str) -> Result<Vec<u8>> {
        log_info("ADB", &format!("[{}] exec-out: {}", self.serial, cmd));
        let mut stream = self
            .inner
            .open_transport(None)
            .with_context(|| format!("Cannot open transport to {}", self.serial))?;
        stream.send_cmd_then_check_okay(&format!("exec:{cmd}"))?;
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf)?;
        Ok(buf)
    }

    /// Run the host `adb` binary against this device (`adb -s <serial> ...`).
    pub fn host_adb(&self, args: &[&str]) -> Result<String> {
        log_info("ADB", &format!("[{}] host: adb {}", self.serial, args.join(" ")));
        let out = Command::new(&self.adb_path)
            .arg("-s")
            .arg(&self.serial)
            .args(args)
            .output()
            .with_context(|| {
                format!("Failed to execute `{}`. Install platform-tools or set MCP4ADB_ADB_PATH.", self.adb_path)
            })?;
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if !out.status.success() {
            bail!("adb {} failed: {}", args.join(" "), if stderr.is_empty() { &stdout } else { &stderr });
        }
        Ok(if stderr.is_empty() { stdout } else { format!("{stdout}\n{stderr}").trim().to_string() })
    }

    /// Emulator console command (`adb emu ...`). Only works on emulators.
    pub fn emu(&self, args: &[&str]) -> Result<String> {
        if !self.serial.starts_with("emulator-") {
            bail!("This tool requires an Android emulator; '{}' is not an emulator serial.", self.serial);
        }
        let mut full = vec!["emu"];
        full.extend_from_slice(args);
        let out = self.host_adb(&full)?;
        if out.lines().any(|l| l.starts_with("KO")) {
            bail!("Emulator console rejected the command: {out}");
        }
        Ok(out)
    }

    /// PID of a running package, if any.
    pub fn pid_of(&mut self, package: &str) -> Result<Option<String>> {
        let out = self.shell_trim(format!("pidof {}", sh_quote(package)))?;
        Ok(out.split_whitespace().next().map(str::to_string))
    }
}

/// POSIX single-quote escaping for values interpolated into device shell commands.
pub fn sh_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c)) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Android package names: dot-separated Java identifiers.
pub fn validate_package(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.split('.').all(|seg| {
            !seg.is_empty() && seg.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
    if !ok {
        bail!("'{name}' is not a valid Android package name (expected e.g. com.example.app)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_devices_l() {
        let raw = "emulator-5554 device product:sdk_gphone64 model:Pixel_7 device:emu64a transport_id:1\n\
                   R58M123 unauthorized transport_id:2\n";
        let d = parse_devices_l(raw);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].model.as_deref(), Some("Pixel_7"));
        assert!(d[0].is_emulator);
        assert_eq!(d[1].state, "unauthorized");
        assert!(!d[1].is_emulator);
    }

    #[test]
    fn quotes_shell_args() {
        assert_eq!(sh_quote("com.example.app"), "com.example.app");
        assert_eq!(sh_quote("hello world"), "'hello world'");
        assert_eq!(sh_quote("it's; rm -rf /"), r"'it'\''s; rm -rf /'");
        assert_eq!(sh_quote(""), "''");
    }

    #[test]
    fn validates_packages() {
        assert!(validate_package("com.example.app").is_ok());
        assert!(validate_package("com.example;reboot").is_err());
        assert!(validate_package("com..x").is_err());
    }
}
