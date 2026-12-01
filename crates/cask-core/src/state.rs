//! Container lifecycle states (whitepaper section 5). Transition logic lives in cask-manager (V3-6).

use serde::{Deserialize, Serialize};

/// The states a container moves through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerState {
    /// Created but not started.
    Created,
    /// Running.
    Running,
    /// Suspended.
    Paused,
    /// A stop was requested and the container has not exited yet.
    Stopping,
    /// Exited on its own or after a stop. Logs and exit code are kept until removal.
    Exited,
    /// Removed.
    Removed,
}

impl ContainerState {
    /// Every state, in lifecycle order.
    pub const ALL: [ContainerState; 6] = [
        ContainerState::Created,
        ContainerState::Running,
        ContainerState::Paused,
        ContainerState::Stopping,
        ContainerState::Exited,
        ContainerState::Removed,
    ];

    /// The lowercase name used in API output.
    pub fn as_str(self) -> &'static str {
        match self {
            ContainerState::Created => "created",
            ContainerState::Running => "running",
            ContainerState::Paused => "paused",
            ContainerState::Stopping => "stopping",
            ContainerState::Exited => "exited",
            ContainerState::Removed => "removed",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_lowercase_and_match_serde() {
        for s in ContainerState::ALL {
            let json = serde_json::to_string(&s).unwrap();
            assert_eq!(json, format!("\"{}\"", s.as_str()));
            let back: ContainerState = serde_json::from_str(&json).unwrap();
            assert_eq!(back, s);
        }
    }

    #[test]
    fn all_lists_every_state_once() {
        assert_eq!(ContainerState::ALL.len(), 6);
    }
}
