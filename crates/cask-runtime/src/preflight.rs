//! Host preflight checks for the macOS VM backend (whitepaper section 11, Version 1.5).
//!
//! Before any VM work starts, cask checks that the host can run one: it is macOS, the
//! hardware supports virtualization, the macOS version is at least [`MINIMUM_MACOS`], and the
//! running binary carries the Hypervisor entitlement. Each failure is a [`PreflightError`]
//! that says what to fix. Linux hosts skip the checks: their containers use namespaces and
//! cgroups, and the kernel floor is checked elsewhere.
//!
//! [`evaluate`] is pure and runs on every platform, so its tests run on Linux too. Only
//! [`check_host`] reads the machine.

use std::env;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Output};

/// The entitlement that lets a process create VMs with Hypervisor.framework.
pub const HYPERVISOR_ENTITLEMENT: &str = "com.apple.security.hypervisor";

/// The oldest macOS the VM backend supports. The same value is recorded in
/// `docs/macos-vm.md`, and the two must change together.
pub const MINIMUM_MACOS: MacosVersion = MacosVersion {
    major: 14,
    minor: 0,
    patch: 0,
};

/// A macOS version such as `15.4` or `26.0`. A missing patch number is zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MacosVersion {
    /// The major version, such as 15 for macOS 15.4.
    pub major: u32,
    /// The minor version, such as 4 for macOS 15.4.
    pub minor: u32,
    /// The patch version, zero when the version has two parts.
    pub patch: u32,
}

impl fmt::Display for MacosVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.patch == 0 {
            write!(f, "{}.{}", self.major, self.minor)
        } else {
            write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
        }
    }
}

/// Parses the text `sw_vers -productVersion` prints, such as `15.4` or `26.0.1`.
pub fn parse_macos_version(text: &str) -> Result<MacosVersion, PreflightError> {
    let trimmed = text.trim();
    let unreadable = || PreflightError::UnreadableVersion(trimmed.to_owned());
    let mut fields = trimmed.split('.').map(|field| field.parse::<u32>());
    let major = fields
        .next()
        .ok_or_else(unreadable)?
        .map_err(|_| unreadable())?;
    let minor = fields
        .next()
        .ok_or_else(unreadable)?
        .map_err(|_| unreadable())?;
    let patch = match fields.next() {
        None => 0,
        Some(field) => field.map_err(|_| unreadable())?,
    };
    if fields.next().is_some() {
        return Err(unreadable());
    }
    Ok(MacosVersion {
        major,
        minor,
        patch,
    })
}

/// What cask needs to know about the host, gathered before the checks run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostFacts {
    /// The operating system name, as `std::env::consts::OS` reports it.
    pub os: String,
    /// The text `sw_vers -productVersion` printed, if it ran.
    pub macos_version: Option<String>,
    /// Whether `kern.hv_support` is set, so the hardware can run Hypervisor.framework VMs.
    pub hypervisor_supported: bool,
    /// The running binary.
    pub executable: PathBuf,
    /// The entitlements plist `codesign` printed for the binary. Empty when it is unsigned.
    pub entitlements: String,
}

/// Why the host cannot run the macOS VM backend. Each message says what to fix.
#[derive(Debug, thiserror::Error)]
pub enum PreflightError {
    /// The host is neither macOS nor Linux, so the macOS backend cannot run on it.
    #[error(
        "the macOS VM backend needs macOS, but this host runs {os}; run it on a Mac with Apple silicon"
    )]
    NotMacos {
        /// The operating system the host reports.
        os: String,
    },
    /// The hardware cannot run Hypervisor.framework VMs.
    #[error(
        "this Mac does not support virtualization (sysctl kern.hv_support is 0); cask needs Apple silicon hardware, and a Mac that is itself a virtual machine cannot run nested VMs here"
    )]
    NoVirtualization,
    /// macOS is older than [`MINIMUM_MACOS`].
    #[error(
        "macOS {found} is older than the minimum supported version {minimum}; update macOS to {minimum} or later"
    )]
    MacosTooOld {
        /// The version the host runs.
        found: MacosVersion,
        /// The oldest version cask supports.
        minimum: MacosVersion,
    },
    /// The macOS version text could not be parsed.
    #[error(
        "cannot read a macOS version from {0:?}; `sw_vers -productVersion` should print a version such as 15.4"
    )]
    UnreadableVersion(String),
    /// The binary does not carry the Hypervisor entitlement.
    #[error(
        "{path} lacks the com.apple.security.hypervisor entitlement, which Hypervisor.framework requires; sign it with an entitlements file that grants it, for example `codesign --force --sign - --entitlements hv.entitlements {path}`"
    )]
    MissingEntitlement {
        /// The binary that lacks the entitlement.
        path: PathBuf,
    },
    /// A tool the probe needs could not be started.
    #[error("cannot run {tool}, which the macOS checks need: {source}")]
    Tool {
        /// The program that failed to start.
        tool: &'static str,
        /// Why it failed to start.
        source: io::Error,
    },
}

/// Checks the host the process runs on. Linux hosts skip the macOS checks.
pub fn check_host() -> Result<(), PreflightError> {
    let os = env::consts::OS;
    let facts = if os == "macos" {
        probe_macos()?
    } else {
        HostFacts {
            os: os.to_owned(),
            ..HostFacts::default()
        }
    };
    evaluate(&facts)
}

/// Runs the checks against gathered facts. A Linux host passes without any check.
pub fn evaluate(facts: &HostFacts) -> Result<(), PreflightError> {
    match facts.os.as_str() {
        "linux" => return Ok(()),
        "macos" => {}
        other => {
            return Err(PreflightError::NotMacos {
                os: other.to_owned(),
            });
        }
    }
    if !facts.hypervisor_supported {
        return Err(PreflightError::NoVirtualization);
    }
    let version = parse_macos_version(facts.macos_version.as_deref().unwrap_or(""))?;
    if version < MINIMUM_MACOS {
        return Err(PreflightError::MacosTooOld {
            found: version,
            minimum: MINIMUM_MACOS,
        });
    }
    if !entitlement_granted(&facts.entitlements, HYPERVISOR_ENTITLEMENT) {
        return Err(PreflightError::MissingEntitlement {
            path: facts.executable.clone(),
        });
    }
    Ok(())
}

/// Whether an entitlements plist grants `key`, meaning the key is followed by `<true/>`.
pub fn entitlement_granted(plist: &str, key: &str) -> bool {
    let marker = format!("<key>{key}</key>");
    match plist.find(&marker) {
        Some(at) => plist[at + marker.len()..]
            .trim_start()
            .starts_with("<true/>"),
        None => false,
    }
}

/// Reads the facts the macOS checks need. A tool that runs and fails is a missing fact, not
/// an error; a tool that cannot start at all is an error.
fn probe_macos() -> Result<HostFacts, PreflightError> {
    let executable = env::current_exe().map_err(|source| PreflightError::Tool {
        tool: "current_exe",
        source,
    })?;
    let macos_version = run("sw_vers", &["-productVersion"])?
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned());
    let hypervisor_supported = run("sysctl", &["-n", "kern.hv_support"])?
        .is_some_and(|out| String::from_utf8_lossy(&out.stdout).trim() == "1");
    let entitlements = Command::new("codesign")
        .arg("-d")
        .arg("--entitlements")
        .arg(":-")
        .arg(&executable)
        .output()
        .map_err(|source| PreflightError::Tool {
            tool: "codesign",
            source,
        })?;
    Ok(HostFacts {
        os: "macos".to_owned(),
        macos_version,
        hypervisor_supported,
        executable,
        entitlements: String::from_utf8_lossy(&entitlements.stdout).into_owned(),
    })
}

/// Runs a program, returning `None` when it is not on the PATH. Any other failure to start
/// is an error.
fn run(tool: &'static str, args: &[&str]) -> Result<Option<Output>, PreflightError> {
    match Command::new(tool).args(args).output() {
        Ok(out) => Ok(Some(out)),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(PreflightError::Tool { tool, source }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRANTED: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\n\t<key>com.apple.security.hypervisor</key>\n\t<true/>\n</dict>\n</plist>\n";
    const REVOKED: &str = "<dict>\n\t<key>com.apple.security.hypervisor</key>\n\t<false/>\n</dict>";

    fn mac(version: &str) -> HostFacts {
        HostFacts {
            os: "macos".into(),
            macos_version: Some(version.into()),
            hypervisor_supported: true,
            executable: PathBuf::from("/usr/local/bin/cask"),
            entitlements: GRANTED.into(),
        }
    }

    fn version(major: u32, minor: u32, patch: u32) -> MacosVersion {
        MacosVersion {
            major,
            minor,
            patch,
        }
    }

    #[test]
    fn parses_two_part_versions() {
        assert_eq!(parse_macos_version("15.4").unwrap(), version(15, 4, 0));
        assert_eq!(parse_macos_version("26.0").unwrap(), version(26, 0, 0));
    }

    #[test]
    fn parses_three_part_versions_and_trims_whitespace() {
        assert_eq!(parse_macos_version("14.6.1\n").unwrap(), version(14, 6, 1));
    }

    #[test]
    fn rejects_malformed_versions() {
        for bad in ["", "15", "abc", "15.x", "15..4", "15.4.1.2", "15.4-beta"] {
            assert!(
                matches!(
                    parse_macos_version(bad),
                    Err(PreflightError::UnreadableVersion(_))
                ),
                "{bad:?} should not parse"
            );
        }
    }

    #[test]
    fn versions_order_by_number_not_text() {
        assert!(version(15, 4, 0) < version(26, 0, 0));
        assert!(version(9, 0, 0) < version(14, 0, 0));
        assert!(version(14, 0, 1) > version(14, 0, 0));
        assert_eq!(version(15, 4, 0).to_string(), "15.4");
        assert_eq!(version(14, 6, 1).to_string(), "14.6.1");
    }

    #[test]
    fn supported_macos_versions_pass() {
        assert!(evaluate(&mac("15.4")).is_ok());
        assert!(evaluate(&mac("26.0")).is_ok());
        assert!(evaluate(&mac("14.0")).is_ok());
    }

    #[test]
    fn a_macos_older_than_the_minimum_fails_with_both_versions() {
        let err = evaluate(&mac("13.7")).unwrap_err();
        assert!(matches!(err, PreflightError::MacosTooOld { .. }));
        let text = err.to_string();
        assert!(text.contains("13.7"), "{text}");
        assert!(text.contains("14.0"), "{text}");
    }

    #[test]
    fn a_binary_without_the_entitlement_fails_and_names_it() {
        let facts = HostFacts {
            entitlements: String::new(),
            ..mac("15.4")
        };
        let err = evaluate(&facts).unwrap_err();
        assert!(matches!(err, PreflightError::MissingEntitlement { .. }));
        let text = err.to_string();
        assert!(text.contains(HYPERVISOR_ENTITLEMENT), "{text}");
        assert!(text.contains("/usr/local/bin/cask"), "{text}");
    }

    #[test]
    fn an_entitlement_set_to_false_is_missing() {
        let facts = HostFacts {
            entitlements: REVOKED.into(),
            ..mac("15.4")
        };
        assert!(matches!(
            evaluate(&facts),
            Err(PreflightError::MissingEntitlement { .. })
        ));
    }

    #[test]
    fn the_entitlement_is_found_among_other_keys() {
        let plist = "<dict><key>com.apple.security.app-sandbox</key><true/><key>com.apple.security.hypervisor</key><true/></dict>";
        assert!(entitlement_granted(plist, HYPERVISOR_ENTITLEMENT));
        assert!(!entitlement_granted(
            plist,
            "com.apple.security.network.client.x"
        ));
    }

    #[test]
    fn a_host_without_hypervisor_support_fails() {
        let facts = HostFacts {
            hypervisor_supported: false,
            ..mac("15.4")
        };
        let err = evaluate(&facts).unwrap_err();
        assert!(matches!(err, PreflightError::NoVirtualization));
        assert!(err.to_string().contains("kern.hv_support"));
    }

    #[test]
    fn an_unreadable_version_fails_and_quotes_the_text() {
        let facts = HostFacts {
            macos_version: None,
            ..mac("15.4")
        };
        let err = evaluate(&facts).unwrap_err();
        assert!(matches!(err, PreflightError::UnreadableVersion(ref s) if s.is_empty()));
        assert!(err.to_string().contains("sw_vers"));
    }

    #[test]
    fn a_non_macos_host_fails_and_names_the_os() {
        let facts = HostFacts {
            os: "windows".into(),
            ..HostFacts::default()
        };
        let err = evaluate(&facts).unwrap_err();
        assert!(matches!(err, PreflightError::NotMacos { .. }));
        assert!(err.to_string().contains("windows"));
    }

    #[test]
    fn a_linux_host_skips_the_macos_checks() {
        // No version, no hypervisor, no entitlement: a Linux host has none of them and passes.
        let facts = HostFacts {
            os: "linux".into(),
            ..HostFacts::default()
        };
        assert!(evaluate(&facts).is_ok());
    }

    #[test]
    fn a_tool_that_cannot_start_names_the_tool() {
        let err = PreflightError::Tool {
            tool: "codesign",
            source: io::Error::other("denied"),
        };
        let text = err.to_string();
        assert!(text.contains("codesign"), "{text}");
        assert!(text.contains("denied"), "{text}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn check_host_passes_on_linux() {
        assert!(check_host().is_ok());
    }
}
