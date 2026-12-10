use crate::{
    BUILD_ID, DockClient, DockIdentity, DockInfo, Error, Result,
    artifacts::{self, Artifacts},
    native,
};
use std::{
    os::fd::OwnedFd,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[derive(Debug)]
pub struct Preflight {
    pub macos: String,
    pub sip: String,
    pub boot_args: String,
    pub dock: DockIdentity,
    pub competing_processes: Vec<String>,
}
fn output(program: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| Error::io("read system prerequisites", e))?;
    if !out.status.success() {
        return Err(Error::Precondition(
            String::from_utf8_lossy(&out.stderr).trim().into(),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().into())
}
impl Preflight {
    pub fn inspect() -> Result<Self> {
        let mut competing = Vec::new();
        for name in [
            "yabai",
            "skhd",
            "AeroSpace",
            "aerospace",
            "Amethyst",
            "glide",
            "Glide",
        ] {
            let status = Command::new("/usr/bin/pgrep")
                .args(["-x", name])
                .output()
                .map_err(|e| Error::io("check competing window managers", e))?;
            match status.status.code() {
                Some(0) => competing.push(name.to_owned()),
                Some(1) => (),
                _ => {
                    return Err(Error::Precondition(
                        "could not check competing window managers".into(),
                    ));
                }
            }
        }
        Ok(Self {
            macos: output("/usr/bin/sw_vers", &["-productVersion"])?,
            sip: output("/usr/bin/csrutil", &["status"])?,
            boot_args: output("/usr/sbin/sysctl", &["-n", "kern.bootargs"])?,
            dock: native::current_dock()?,
            competing_processes: competing,
        })
    }
    pub fn validate(&self) -> Result<()> {
        // Developed on 26.2; reported to work on 27 too, so only older releases are refused.
        let major = self.macos.split('.').next().and_then(|m| m.parse::<u32>().ok());
        if !major.is_some_and(|m| m >= 26) {
            return Err(Error::Precondition(format!(
                "this injector needs macOS 26 or later; found {}",
                self.macos
            )));
        }
        let sip_fully_disabled = self.sip.lines().next().map(str::trim)
            == Some("System Integrity Protection status: disabled.");
        if !sip_fully_disabled
            && ![
                "Debugging Restrictions: disabled",
                "NVRAM Protections: disabled",
                "Boot-arg Restrictions: disabled",
            ]
            .into_iter()
            .all(|required| self.sip.lines().any(|line| line.trim() == required))
        {
            return Err(Error::Precondition(
                "Dock injection requires Debugging Restrictions, NVRAM Protections, and Boot-arg Restrictions to be disabled"
                    .into(),
            ));
        }
        if !self
            .boot_args
            .split_whitespace()
            .any(|v| v == "-arm64e_preview_abi")
        {
            return Err(Error::Precondition("the running kernel must have -arm64e_preview_abi; configure and reboot before injection".into()));
        }
        if !self.competing_processes.is_empty() {
            return Err(Error::Precondition(format!(
                "stop competing window managers first: {}",
                self.competing_processes.join(", ")
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PARTIAL_SIP: &str = "System Integrity Protection status: unknown (Custom Configuration).\n\
        \n\
        Configuration:\n\
        \tFilesystem Protections: enabled\n\
        \tDebugging Restrictions: disabled\n\
        \tNVRAM Protections: disabled\n\
        \tBoot-arg Restrictions: disabled\n\
        \tAuthenticated Root Requirement: enabled";

    fn preflight(sip: &str) -> Preflight {
        Preflight {
            macos: "26.2".into(),
            sip: sip.into(),
            boot_args: "-arm64e_preview_abi".into(),
            dock: DockIdentity::default(),
            competing_processes: Vec::new(),
        }
    }

    #[test]
    fn accepts_macos_27_with_partial_sip() {
        let mut preflight = preflight(PARTIAL_SIP);
        preflight.macos = "27.2.1".into();
        preflight.validate().unwrap();
    }

    #[test]
    fn rejects_macos_before_26() {
        for version in ["15.7.2", "garbage", ""] {
            let mut preflight = preflight(PARTIAL_SIP);
            preflight.macos = version.into();
            assert!(preflight.validate().is_err(), "{version}");
        }
    }

    #[test]
    fn accepts_partial_sip_with_the_three_required_protections_disabled() {
        preflight(PARTIAL_SIP).validate().unwrap();
    }

    #[test]
    fn accepts_fully_disabled_sip() {
        preflight("System Integrity Protection status: disabled.")
            .validate()
            .unwrap();
    }

    #[test]
    fn rejects_partial_sip_if_a_required_protection_is_enabled_or_missing() {
        for protection in [
            "Debugging Restrictions",
            "NVRAM Protections",
            "Boot-arg Restrictions",
        ] {
            let disabled = format!("\t{protection}: disabled\n");
            let enabled = PARTIAL_SIP.replace(&disabled, &format!("\t{protection}: enabled\n"));
            let missing = PARTIAL_SIP.replace(&disabled, "");

            assert!(preflight(&enabled).validate().is_err(), "{protection}");
            assert!(preflight(&missing).validate().is_err(), "{protection}");
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub enum SudoMode {
    #[default]
    Interactive,
    Stdin,
    /// sudo never asks (`-n`): it runs the helper only when no password is needed,
    /// as under launchd, which gives no terminal to ask on.
    NonInteractive,
}
/// Preparation does not inject.
#[derive(Debug)]
pub struct PreparedInjection {
    pub dock: DockIdentity,
    pub injector: PathBuf,
    pub payload: PathBuf,
}
impl PreparedInjection {
    pub fn command(&self, sudo: SudoMode) -> Command {
        let mut command = Command::new("/usr/bin/sudo");
        match sudo {
            SudoMode::Interactive => (),
            SudoMode::Stdin => {
                command.args(["-S", "-p", ""]);
            }
            SudoMode::NonInteractive => {
                command.arg("-n");
            }
        }
        command
            .arg("--")
            .arg(&self.injector)
            .arg("--pid")
            .arg(self.dock.pid.to_string())
            .arg("--uid")
            .arg(self.dock.uid.to_string())
            .arg("--start-us")
            .arg(self.dock.start_us.to_string())
            .arg("--payload")
            .arg(&self.payload);
        command
    }
}
pub struct DockBridge;
impl DockBridge {
    pub fn prepare() -> Result<PreparedInjection> {
        let preflight = Preflight::inspect()?;
        preflight.validate()?;
        let artifacts = Artifacts::prepare()?;
        Ok(PreparedInjection {
            dock: preflight.dock,
            injector: artifacts.injector,
            payload: artifacts.payload,
        })
    }
    /// Idempotent for a matching payload. Re-discovers Dock on every call.
    /// A Dock restart needs another privileged injection, not a reused old PID.
    pub fn ensure_injected(sudo: SudoMode) -> Result<DockClient> {
        let prepared = Self::prepare()?;
        let _lock = lock()?;
        if native::current_dock()? != prepared.dock {
            return Err(Error::Precondition(
                "Dock changed while preparing injection; retry".into(),
            ));
        }
        let path = artifacts::socket(prepared.dock.uid, prepared.dock.pid);
        match DockClient::connect_to(&path, prepared.dock) {
            Ok(mut client) => {
                let info = client.info()?;
                if info.build_id != BUILD_ID {
                    return Err(Error::BuildMismatch {
                        running: info.build_id,
                        expected: BUILD_ID,
                    });
                }
                return Ok(client);
            }
            Err(e) if e.absent_socket() => artifacts::remove_stale_socket(&path)?,
            Err(e) => return Err(e),
        }
        let mut command = prepared.command(sudo);
        if matches!(sudo, SudoMode::NonInteractive) {
            // Tell a password sudo wanted from a failure of the helper, which also
            // exits with 1: only sudo says this.
            let out = command
                .stdout(Stdio::inherit())
                .stderr(Stdio::piped())
                .output()
                .map_err(|e| Error::io("run privileged injector helper", e))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                if stderr.contains("a password is required") {
                    return Err(Error::PasswordRequired);
                }
                eprint!("{stderr}");
                return Err(Error::HelperFailed(out.status));
            }
        } else {
            let status = command
                .status()
                .map_err(|e| Error::io("run privileged injector helper", e))?;
            if !status.success() {
                return Err(Error::HelperFailed(status));
            }
        }
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            if native::current_dock()? != prepared.dock {
                return Err(Error::Precondition(
                    "Dock restarted during injection; retry against its new identity".into(),
                ));
            }
            match DockClient::connect_to(&path, prepared.dock) {
                Ok(mut client) => {
                    let info = client.info()?;
                    if info.build_id != BUILD_ID {
                        return Err(Error::BuildMismatch {
                            running: info.build_id,
                            expected: BUILD_ID,
                        });
                    }
                    return Ok(client);
                }
                Err(e) if e.absent_socket() => (),
                Err(e) => return Err(e),
            }
            if Instant::now() >= until {
                return Err(Error::Timeout("Dock payload handshake"));
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
    pub fn status() -> Result<DockInfo> {
        DockClient::connect()?.info()
    }
    pub fn stop() -> Result<()> {
        // Serialize with injection, and wait for endpoint removal before returning.
        artifacts::validate_directory(&artifacts::root(native::uid()))?;
        let _lock = lock()?;
        let dock = native::current_dock()?;
        DockClient::connect_to(&artifacts::socket(dock.uid, dock.pid), dock)?.stop()?;
        let path = artifacts::socket(dock.uid, dock.pid);
        let until = Instant::now() + Duration::from_secs(3);
        while path.exists() {
            if Instant::now() >= until {
                return Err(Error::Timeout("Dock bridge shutdown"));
            }
            thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }
}
fn lock() -> Result<OwnedFd> {
    let path = artifacts::root(native::uid()).join("inject.lock");
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        match native::try_lock(&path) {
            Ok(fd) => return Ok(fd),
            Err(Error::Io { source, .. }) if source.kind() == std::io::ErrorKind::WouldBlock => (),
            Err(e) => return Err(e),
        }
        if Instant::now() >= until {
            return Err(Error::Timeout("another injection operation"));
        }
        thread::sleep(Duration::from_millis(20));
    }
}
