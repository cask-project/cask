//! Linux kernel floor check (whitepaper sections 10 and 11: minimum kernel 5.11).
//!
//! The floor exists for rootless overlayfs and cgroups v2. Only the parsing and
//! comparison live here. Callers pass in the release string, for example from
//! `/proc/sys/kernel/osrelease`.

use std::fmt;

/// The minimum supported Linux kernel, as (major, minor).
pub const MINIMUM_KERNEL: (u32, u32) = (5, 11);

/// A parsed kernel version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct KernelVersion {
    /// Major version.
    pub major: u32,
    /// Minor version.
    pub minor: u32,
    /// Patch version, or 0 when the release string has none.
    pub patch: u32,
}

impl fmt::Display for KernelVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Errors from the kernel check.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KernelError {
    /// The release string does not start with `major.minor`.
    #[error("cannot parse kernel release {0:?}")]
    Parse(String),
    /// The running kernel is older than the minimum.
    #[error("kernel {detected} is older than the required {required_major}.{required_minor}")]
    TooOld {
        /// The kernel version that was detected.
        detected: KernelVersion,
        /// Required major version.
        required_major: u32,
        /// Required minor version.
        required_minor: u32,
    },
}

/// Parses a release string such as `5.11.0-27-generic`, `6.1.0` or `4.19`.
///
/// The major and minor numbers are required. The patch number is optional and
/// defaults to 0. Anything after the patch number is ignored.
pub fn parse_kernel_release(release: &str) -> Result<KernelVersion, KernelError> {
    let parse_err = || KernelError::Parse(release.to_owned());
    let core = release.split(['-', '+', ' ']).next().unwrap_or("");
    let mut parts = core.split('.');
    let major = parts
        .next()
        .ok_or_else(parse_err)?
        .parse::<u32>()
        .map_err(|_| parse_err())?;
    let minor = parts
        .next()
        .ok_or_else(parse_err)?
        .parse::<u32>()
        .map_err(|_| parse_err())?;
    let patch = match parts.next() {
        Some(p) => p.parse::<u32>().map_err(|_| parse_err())?,
        None => 0,
    };
    Ok(KernelVersion {
        major,
        minor,
        patch,
    })
}

/// Checks that a release string meets [`MINIMUM_KERNEL`].
pub fn check_minimum_kernel(release: &str) -> Result<KernelVersion, KernelError> {
    let detected = parse_kernel_release(release)?;
    if (detected.major, detected.minor) < MINIMUM_KERNEL {
        return Err(KernelError::TooOld {
            detected,
            required_major: MINIMUM_KERNEL.0,
            required_minor: MINIMUM_KERNEL.1,
        });
    }
    Ok(detected)
}

/// Reads the running kernel's release string on Linux.
///
/// Returns `None` on other platforms, or when the file cannot be read.
#[cfg(target_os = "linux")]
pub fn running_kernel_release() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .map(|s| s.trim().to_owned())
}

/// Reads the running kernel's release string on Linux.
///
/// Returns `None` on other platforms, or when the file cannot be read.
#[cfg(not(target_os = "linux"))]
pub fn running_kernel_release() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_release_strings() {
        assert_eq!(
            parse_kernel_release("5.11.0-27-generic").unwrap(),
            KernelVersion {
                major: 5,
                minor: 11,
                patch: 0
            }
        );
        assert_eq!(
            parse_kernel_release("6.1.0").unwrap(),
            KernelVersion {
                major: 6,
                minor: 1,
                patch: 0
            }
        );
        assert_eq!(
            parse_kernel_release("5.10.200").unwrap(),
            KernelVersion {
                major: 5,
                minor: 10,
                patch: 200
            }
        );
        assert_eq!(
            parse_kernel_release("4.19").unwrap(),
            KernelVersion {
                major: 4,
                minor: 19,
                patch: 0
            }
        );
    }

    #[test]
    fn rejects_unparseable_strings() {
        assert!(matches!(
            parse_kernel_release(""),
            Err(KernelError::Parse(_))
        ));
        assert!(matches!(
            parse_kernel_release("five.eleven"),
            Err(KernelError::Parse(_))
        ));
        assert!(matches!(
            parse_kernel_release("5"),
            Err(KernelError::Parse(_))
        ));
    }

    #[test]
    fn accepts_the_floor_and_newer() {
        assert!(check_minimum_kernel("5.11.0-27-generic").is_ok());
        assert!(check_minimum_kernel("6.1.0").is_ok());
    }

    #[test]
    fn rejects_older_kernels_with_the_detected_version() {
        let err = check_minimum_kernel("5.10.200").unwrap_err();
        match err {
            KernelError::TooOld {
                detected,
                required_major,
                required_minor,
            } => {
                assert_eq!(detected.to_string(), "5.10.200");
                assert_eq!((required_major, required_minor), (5, 11));
            }
            other => panic!("unexpected error: {other:?}"),
        }
        assert!(check_minimum_kernel("4.19").is_err());
    }
}
