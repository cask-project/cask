//! The process configuration the guest init receives (V1.5-3, `guest/init`).
//!
//! The init reads one record per line: `arg=`, `env=`, `cwd=`, `uid=`, `gid=` and `mount=`,
//! ended by `end`. This module builds those records from an OCI runtime config, which is what a
//! bundle's `config.json` holds, and what `container_config` writes for an image.

use std::fmt::Write as _;

use serde_json::Value;

/// The most arguments the init accepts.
pub const MAX_ARGS: usize = 256;
/// The most environment entries the init accepts.
pub const MAX_ENV: usize = 256;
/// The most bytes the init reads for its configuration.
pub const MAX_BYTES: usize = 64 * 1024;

/// The filesystems the init mounts before the entrypoint runs.
const MOUNTS: [&str; 2] = ["mount=proc /proc", "mount=sysfs /sys"];

/// Why a process configuration cannot be sent to the guest.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ConfigError {
    /// The configuration has no command to run.
    #[error("the process has no args; set process.args in config.json")]
    NoArgs,
    /// A field has the wrong type or value.
    #[error("process.{0} must be {1}")]
    Invalid(&'static str, &'static str),
    /// A value holds a newline or NUL byte, which the guest protocol cannot carry.
    #[error("process.{0} holds a newline or NUL byte, which the guest cannot take: {1:?}")]
    BadValue(&'static str, String),
    /// A list has more entries than the guest accepts.
    #[error("process.{0} has {1} entries; the guest accepts at most {2}")]
    TooMany(&'static str, usize, usize),
    /// The whole configuration does not fit in the guest's buffer.
    #[error("the guest configuration is {0} bytes; the guest accepts at most 65536")]
    TooLarge(usize),
    /// A resource limit has the wrong type or is out of range. The field is the full name, such
    /// as `linux.resources.memory.limit`.
    #[error("{0} must be {1}")]
    Limit(&'static str, &'static str),
}

/// Builds the records the guest init reads, from an OCI runtime config.
///
/// The command is `process.args`, the environment is `process.env`, the working directory is
/// `process.cwd` (default `/`), and the user is `process.user.uid` and `gid` (default 0). The init
/// also mounts `/proc` and `/sys`.
pub fn init_records(oci: &Value) -> Result<Vec<u8>, ConfigError> {
    let process = &oci["process"];
    let args = string_list(process, "args")?;
    if args.is_empty() {
        return Err(ConfigError::NoArgs);
    }
    let env = string_list(process, "env")?;
    check_count("args", args.len(), MAX_ARGS)?;
    check_count("env", env.len(), MAX_ENV)?;

    let cwd = match process.get("cwd") {
        None | Some(Value::Null) => "/".to_owned(),
        Some(value) => value
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(ConfigError::Invalid("cwd", "a non-empty string"))?
            .to_owned(),
    };
    let user = &process["user"];
    let uid = user_id(user, "uid", "user.uid")?;
    let gid = user_id(user, "gid", "user.gid")?;

    let mut out = String::new();
    for arg in &args {
        record(&mut out, "arg", "args", arg)?;
    }
    for entry in &env {
        record(&mut out, "env", "env", entry)?;
    }
    record(&mut out, "cwd", "cwd", &cwd)?;
    let _ = writeln!(out, "uid={uid}");
    let _ = writeln!(out, "gid={gid}");
    for mount in MOUNTS {
        out.push_str(mount);
        out.push('\n');
    }
    out.push_str("end\n");
    if out.len() > MAX_BYTES {
        return Err(ConfigError::TooLarge(out.len()));
    }
    Ok(out.into_bytes())
}

/// The size of a container's VM. It is fixed when the VM boots, so it cannot change while the
/// container runs (V1.5-8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VmSize {
    /// The number of virtual CPUs.
    pub vcpus: u8,
    /// The memory size, in MiB.
    pub ram_mib: u32,
}

/// The size of a VM whose bundle sets no limits.
pub const DEFAULT_SIZE: VmSize = VmSize {
    vcpus: 1,
    ram_mib: 512,
};

const MAX_VCPUS: i64 = 16;
const MIN_RAM_MIB: i64 = 64;
const MAX_RAM_MIB: i64 = 16 * 1024;

/// The VM size for a bundle's resource limits. A CPU quota gives the vCPU count, rounded up. With
/// no quota, the CPU list `cpus` (such as `0-3`) gives it. Memory comes from `memory.limit`, in
/// bytes. Limits that are not set give the default size.
pub fn vm_size(oci: &Value) -> Result<VmSize, ConfigError> {
    let resources = &oci["linux"]["resources"];
    let cpu = &resources["cpu"];
    let quota = optional_int(cpu, "quota", "linux.resources.cpu.quota")?;
    let period = optional_int(cpu, "period", "linux.resources.cpu.period")?;
    let vcpus = match (quota, period) {
        // A negative or zero quota means no quota.
        (Some(quota), Some(period)) if quota > 0 && period > 0 => (quota + period - 1) / period,
        (Some(quota), None) if quota > 0 => {
            return Err(ConfigError::Limit(
                "linux.resources.cpu.period",
                "set with the quota",
            ));
        }
        _ => match cpu.get("cpus") {
            None | Some(Value::Null) => i64::from(DEFAULT_SIZE.vcpus),
            Some(value) => cpu_list_count(value)?,
        },
    };
    if !(1..=MAX_VCPUS).contains(&vcpus) {
        return Err(ConfigError::Limit("linux.resources.cpu", "1 to 16 vCPUs"));
    }

    let memory = optional_int(
        &resources["memory"],
        "limit",
        "linux.resources.memory.limit",
    )?;
    let ram_mib = match memory {
        Some(bytes) if bytes > 0 => (bytes + MIB - 1) / MIB,
        _ => i64::from(DEFAULT_SIZE.ram_mib),
    };
    if !(MIN_RAM_MIB..=MAX_RAM_MIB).contains(&ram_mib) {
        return Err(ConfigError::Limit(
            "linux.resources.memory.limit",
            "64 MiB to 16 GiB",
        ));
    }
    Ok(VmSize {
        vcpus: vcpus as u8,
        ram_mib: ram_mib as u32,
    })
}

const MIB: i64 = 1024 * 1024;

/// An integer under `key`. A missing or null value is `None`.
fn optional_int(
    parent: &Value,
    key: &str,
    field: &'static str,
) -> Result<Option<i64>, ConfigError> {
    match parent.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .map(Some)
            .ok_or(ConfigError::Limit(field, "a number")),
    }
}

/// The number of CPUs in a CPU list such as `0-3,5`: 4 + 1 here.
fn cpu_list_count(value: &Value) -> Result<i64, ConfigError> {
    let invalid = || ConfigError::Limit("linux.resources.cpu.cpus", "a CPU list such as 0-3");
    let text = value.as_str().ok_or_else(invalid)?;
    let mut count = 0;
    for part in text.split(',') {
        let (first, last) = match part.split_once('-') {
            Some((first, last)) => (first, last),
            None => (part, part),
        };
        let first: i64 = first.trim().parse().map_err(|_| invalid())?;
        let last: i64 = last.trim().parse().map_err(|_| invalid())?;
        if last < first {
            return Err(invalid());
        }
        count += last - first + 1;
    }
    Ok(count)
}

/// A list of strings under `key`. A missing list is empty.
fn string_list(parent: &Value, key: &'static str) -> Result<Vec<String>, ConfigError> {
    let invalid = || ConfigError::Invalid(key, "an array of strings");
    match parent.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().map(str::to_owned).ok_or_else(invalid))
            .collect(),
        Some(_) => Err(invalid()),
    }
}

/// A 32-bit user or group ID under `key`. A missing ID is 0.
fn user_id(user: &Value, key: &'static str, field: &'static str) -> Result<u32, ConfigError> {
    match user.get(key) {
        None | Some(Value::Null) => Ok(0),
        Some(value) => value
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or(ConfigError::Invalid(field, "a 32-bit number")),
    }
}

fn check_count(field: &'static str, count: usize, max: usize) -> Result<(), ConfigError> {
    if count > max {
        return Err(ConfigError::TooMany(field, count, max));
    }
    Ok(())
}

/// Appends one `key=value` record. A value may not hold a newline or NUL byte.
fn record(
    out: &mut String,
    key: &str,
    field: &'static str,
    value: &str,
) -> Result<(), ConfigError> {
    if value.contains(['\n', '\0']) {
        return Err(ConfigError::BadValue(field, value.to_owned()));
    }
    out.push_str(key);
    out.push('=');
    out.push_str(value);
    out.push('\n');
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn text(records: Vec<u8>) -> String {
        String::from_utf8(records).unwrap()
    }

    #[test]
    fn builds_the_records_the_init_reads() {
        let oci = json!({
            "process": {
                "args": ["/bin/echo", "hello"],
                "env": ["PATH=/usr/bin:/bin", "HOME=/root"],
                "cwd": "/work",
                "user": { "uid": 1000, "gid": 100 }
            }
        });
        let records = text(init_records(&oci).unwrap());
        assert_eq!(
            records,
            "arg=/bin/echo\narg=hello\nenv=PATH=/usr/bin:/bin\nenv=HOME=/root\ncwd=/work\nuid=1000\ngid=100\nmount=proc /proc\nmount=sysfs /sys\nend\n"
        );
    }

    #[test]
    fn the_working_directory_and_user_default_to_root_and_slash() {
        let oci = json!({ "process": { "args": ["sh"] } });
        let records = text(init_records(&oci).unwrap());
        assert!(records.contains("\ncwd=/\n"), "{records}");
        assert!(records.contains("\nuid=0\ngid=0\n"), "{records}");
        assert!(records.ends_with("end\n"));
    }

    #[test]
    fn a_config_without_args_is_refused() {
        let oci = json!({ "process": { "args": [] } });
        assert_eq!(init_records(&oci), Err(ConfigError::NoArgs));
        assert_eq!(init_records(&json!({})), Err(ConfigError::NoArgs));
    }

    #[test]
    fn a_newline_in_a_value_is_refused() {
        let oci = json!({ "process": { "args": ["sh"], "env": ["A=b\nc=d"] } });
        assert!(matches!(
            init_records(&oci),
            Err(ConfigError::BadValue("env", _))
        ));
        let oci = json!({ "process": { "args": ["sh", "x\0y"] } });
        assert!(matches!(
            init_records(&oci),
            Err(ConfigError::BadValue("args", _))
        ));
    }

    #[test]
    fn too_many_arguments_are_refused() {
        let args: Vec<String> = (0..=MAX_ARGS).map(|i| i.to_string()).collect();
        let oci = json!({ "process": { "args": args } });
        assert_eq!(
            init_records(&oci),
            Err(ConfigError::TooMany("args", MAX_ARGS + 1, MAX_ARGS))
        );
    }

    #[test]
    fn a_wrong_type_is_refused_with_its_field() {
        let oci = json!({ "process": { "args": "sh" } });
        assert_eq!(
            init_records(&oci),
            Err(ConfigError::Invalid("args", "an array of strings"))
        );
        let oci = json!({ "process": { "args": ["sh"], "user": { "uid": "root" } } });
        assert_eq!(
            init_records(&oci),
            Err(ConfigError::Invalid("user.uid", "a 32-bit number"))
        );
        let oci = json!({ "process": { "args": ["sh"], "cwd": "" } });
        assert_eq!(
            init_records(&oci),
            Err(ConfigError::Invalid("cwd", "a non-empty string"))
        );
    }

    #[test]
    fn an_oversized_configuration_is_refused() {
        let big = "x".repeat(MAX_BYTES);
        let oci = json!({ "process": { "args": ["sh", big] } });
        assert!(matches!(init_records(&oci), Err(ConfigError::TooLarge(n)) if n > MAX_BYTES));
    }

    #[test]
    fn a_bundle_without_limits_gets_the_default_size() {
        let oci = json!({ "process": { "args": ["sh"] } });
        assert_eq!(vm_size(&oci), Ok(DEFAULT_SIZE));
    }

    #[test]
    fn a_cpu_quota_gives_the_vcpu_count_rounded_up() {
        let oci =
            json!({ "linux": { "resources": { "cpu": { "quota": 150000, "period": 100000 } } } });
        assert_eq!(vm_size(&oci).unwrap().vcpus, 2);
        let oci =
            json!({ "linux": { "resources": { "cpu": { "quota": 400000, "period": 100000 } } } });
        assert_eq!(vm_size(&oci).unwrap().vcpus, 4);
    }

    #[test]
    fn a_cpu_list_gives_the_vcpu_count_when_there_is_no_quota() {
        let oci = json!({ "linux": { "resources": { "cpu": { "cpus": "0-3,5" } } } });
        assert_eq!(vm_size(&oci).unwrap().vcpus, 5);
        // A negative quota means no quota, so the default applies.
        let oci = json!({ "linux": { "resources": { "cpu": { "quota": -1, "period": 100000 } } } });
        assert_eq!(vm_size(&oci).unwrap().vcpus, DEFAULT_SIZE.vcpus);
    }

    #[test]
    fn memory_limit_is_rounded_up_to_whole_mebibytes() {
        let oci = json!({ "linux": { "resources": { "memory": { "limit": 1073741824_i64 } } } });
        assert_eq!(vm_size(&oci).unwrap().ram_mib, 1024);
        // One byte over 65 MiB rounds up to 66 MiB.
        let oci =
            json!({ "linux": { "resources": { "memory": { "limit": 65 * 1024 * 1024 + 1 } } } });
        assert_eq!(vm_size(&oci).unwrap().ram_mib, 66);
    }

    #[test]
    fn out_of_range_or_mistyped_limits_are_refused() {
        let oci = json!({ "linux": { "resources": { "memory": { "limit": 1024 } } } });
        assert!(matches!(
            vm_size(&oci),
            Err(ConfigError::Limit("linux.resources.memory.limit", _))
        ));
        let oci =
            json!({ "linux": { "resources": { "cpu": { "quota": 3200000, "period": 100000 } } } });
        assert!(matches!(
            vm_size(&oci),
            Err(ConfigError::Limit("linux.resources.cpu", _))
        ));
        let oci = json!({ "linux": { "resources": { "cpu": { "cpus": "3-1" } } } });
        assert!(matches!(
            vm_size(&oci),
            Err(ConfigError::Limit("linux.resources.cpu.cpus", _))
        ));
        let oci = json!({ "linux": { "resources": { "memory": { "limit": "lots" } } } });
        assert!(matches!(
            vm_size(&oci),
            Err(ConfigError::Limit("linux.resources.memory.limit", _))
        ));
    }
}
