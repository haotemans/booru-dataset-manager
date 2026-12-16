//! Effective per-instance resource limits for BDM's local Agent adapter.
//! None of these limits authorizes network activity or budgets machine RSS.
use serde::Serialize;
use std::env;

const MODE: &str = "BDM_AGENT_RESOURCE_PROFILE";
const WORK: &str = "BDM_AGENT_WORK_SLOTS";
const PREVIEW_CACHE: &str = "BDM_AGENT_PREVIEW_CACHE_MIB";
const PREVIEW_DISK: &str = "BDM_AGENT_PREVIEW_DISK_MIB";
const MIB: usize = 1024 * 1024;

#[derive(Debug, Copy, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentResourceMode {
    Eco,
    #[default]
    Balanced,
    Performance,
}

impl AgentResourceMode {
    const fn defaults(self) -> (usize, usize) {
        match self {
            Self::Eco => (1, 16),
            Self::Balanced => (2, 32),
            Self::Performance => (3, 64),
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct AgentResources {
    mode: AgentResourceMode,
    work_slots: usize,
    preview_cache_mib: usize,
    preview_disk_mib: usize,
    overridden: bool,
}

impl Default for AgentResources {
    fn default() -> Self {
        let mode = AgentResourceMode::default();
        let (work_slots, preview_cache_mib) = mode.defaults();
        Self {
            mode,
            work_slots,
            preview_cache_mib,
            preview_disk_mib: 0,
            overridden: false,
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AgentResourceError {
    #[error("BDM_AGENT_RESOURCE_PROFILE must be eco, balanced or performance")]
    Profile,
    #[error("BDM_AGENT_WORK_SLOTS must be an integer in 1..=4")]
    WorkSlots,
    #[error("BDM_AGENT_PREVIEW_CACHE_MIB must be an integer in 0..=64")]
    PreviewCache,
    #[error("BDM_AGENT_PREVIEW_DISK_MIB must be an integer in 0..=2048")]
    PreviewDisk,
}

impl AgentResources {
    /// Parse operator-provided values. An absent mode means balanced, 0 MiB
    /// disables the encoded cache. Reject invalid values instead of clamping.
    pub fn parse(
        mode: Option<&str>,
        work_slots: Option<&str>,
        preview_cache_mib: Option<&str>,
    ) -> Result<Self, AgentResourceError> {
        use AgentResourceError as Error;

        fn bounded(value: &str, min: usize, max: usize) -> Option<usize> {
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            value.parse().ok().filter(|n| (min..=max).contains(n))
        }

        let mode = match mode {
            Some("eco") => AgentResourceMode::Eco,
            None | Some("balanced") => AgentResourceMode::Balanced,
            Some("performance") => AgentResourceMode::Performance,
            _ => return Err(Error::Profile),
        };
        let (work, cache) = mode.defaults();
        let overridden = work_slots.is_some() || preview_cache_mib.is_some();
        let work_slots = work_slots.map_or(Ok(work), |value| {
            bounded(value, 1, 4).ok_or(Error::WorkSlots)
        })?;
        let preview_cache_mib = preview_cache_mib.map_or(Ok(cache), |value| {
            bounded(value, 0, 64).ok_or(Error::PreviewCache)
        })?;

        Ok(Self {
            mode,
            work_slots,
            preview_cache_mib,
            preview_disk_mib: 0,
            overridden,
        })
    }

    /// Independent opt-in for retaining local display bytes across restarts.
    pub fn with_preview_disk(mut self, mib: &str) -> Result<Self, AgentResourceError> {
        self.preview_disk_mib = mib
            .parse::<usize>()
            .ok()
            .filter(|n| *n <= 2048 && mib.bytes().all(|b| b.is_ascii_digit()))
            .ok_or(AgentResourceError::PreviewDisk)?;
        self.overridden = true;
        Ok(self)
    }

    pub const fn preview_disk_max_bytes(self, writes: bool) -> usize {
        if writes && self.preview_cache_mib > 0 {
            self.preview_disk_mib * MIB
        } else {
            0
        }
    }

    pub fn from_environment() -> Result<Self, AgentResourceError> {
        use AgentResourceError as Error;
        fn read(key: &str, invalid: Error) -> Result<Option<String>, Error> {
            match env::var(key) {
                Ok(value) => Ok(Some(value)),
                Err(env::VarError::NotPresent) => Ok(None),
                Err(env::VarError::NotUnicode(_)) => Err(invalid),
            }
        }
        let resources = Self::parse(
            read(MODE, Error::Profile)?.as_deref(),
            read(WORK, Error::WorkSlots)?.as_deref(),
            read(PREVIEW_CACHE, Error::PreviewCache)?.as_deref(),
        )?;
        match read(PREVIEW_DISK, Error::PreviewDisk)? {
            Some(mib) => resources.with_preview_disk(&mib),
            None => Ok(resources),
        }
    }

    pub const fn mode(self) -> AgentResourceMode {
        self.mode
    }

    pub const fn work_slots(self) -> usize {
        self.work_slots
    }

    pub const fn preview_cache_max_bytes(self) -> usize {
        self.preview_cache_mib * MIB
    }

    pub const fn overridden(self) -> bool {
        self.overridden
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_profiles_and_overrides_have_fixed_bounded_values() {
        assert_eq!(
            AgentResources::parse(None, None, None).unwrap(),
            AgentResources::default()
        );
        for (mode, work, cache) in [("eco", 1, 16), ("balanced", 2, 32), ("performance", 3, 64)] {
            let config = AgentResources::parse(Some(mode), None, None).unwrap();
            assert_eq!(config.work_slots(), work);
            assert_eq!(config.preview_cache_max_bytes(), cache * MIB);
            assert!(!config.overridden());
        }
        let config = AgentResources::parse(Some("eco"), Some("4"), Some("0")).unwrap();
        assert_eq!(config.mode(), AgentResourceMode::Eco);
        assert_eq!(config.work_slots(), 4);
        assert_eq!(config.preview_cache_max_bytes(), 0);
        assert!(config.overridden());
    }

    #[test]
    fn persistent_previews_require_both_operator_and_write_permission() {
        let resources = AgentResources::default();
        assert_eq!(resources.preview_disk_max_bytes(true), 0);
        let enabled = resources.with_preview_disk("2048").unwrap();
        assert_eq!(enabled.preview_disk_max_bytes(false), 0);
        assert_eq!(enabled.preview_disk_max_bytes(true), 2048 * MIB);
        assert_eq!(
            AgentResources::parse(None, None, Some("0"))
                .unwrap()
                .with_preview_disk("256")
                .unwrap()
                .preview_disk_max_bytes(true),
            0
        );
        for input in ["-1", "2049", "", "secret", "+4", " 4"] {
            assert_eq!(
                resources.with_preview_disk(input),
                Err(AgentResourceError::PreviewDisk)
            );
        }
    }
    #[test]
    fn malformed_and_out_of_range_values_fail_without_echoing_input() {
        for invalid in ["", "0", "5", "300", " 2", "2.0", "+2", "secret"] {
            let error = AgentResources::parse(None, Some(invalid), None).unwrap_err();
            assert_eq!(error, AgentResourceError::WorkSlots);
            assert!(!error.to_string().contains("secret"));
        }
        for invalid in ["", "-1", "65", "99999999999999999999999999999"] {
            assert_eq!(
                AgentResources::parse(None, None, Some(invalid)),
                Err(AgentResourceError::PreviewCache)
            );
        }
        assert_eq!(
            AgentResources::parse(Some("custom"), None, None),
            Err(AgentResourceError::Profile)
        );
    }
}
