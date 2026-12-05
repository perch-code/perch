//! Pluggable forge driver registry decoupling `perch-engine` from concrete
//! provider adapter crates (`perch-forge-github`, `perch-forge-gitlab`,
//! `perch-forge-bitbucket`).

use std::sync::Arc;

use jiff::Timestamp;
use perch_core::{
    BuiltinForgeValidationRules, CheckRunState, ForgeConfig, ForgeKind, ForgeValidationRules,
    RepoKey, Thread,
};

use crate::{Forge, ForgeError};

/// Parsed CI workflow run metadata and announced verdict extracted from a
/// check-suite notification thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckThreadInfo {
    pub repo: RepoKey,
    pub workflow: String,
    pub branch: String,
    pub at: Timestamp,
    pub verdict: Option<CheckRunState>,
}

/// Provider driver registered at startup (by `perch-forges` or tests).
pub trait ForgeDriver: Send + Sync {
    fn kind(&self) -> ForgeKind;

    /// Build a live forge client from configuration.
    ///
    /// Returning `Ok(None)` indicates an optional unconfigured account (such as
    /// the implicit `github.com` account when no ambient or explicit credential
    /// exists) that should be surfaced as `Unconfigured` without error.
    fn build(&self, config: &ForgeConfig) -> Result<Option<Arc<dyn Forge>>, ForgeError>;

    /// Validation rules for authentication and repository paths on this forge.
    fn validation_rules(&self) -> &dyn ForgeValidationRules;

    /// Whether `id` is a syntactically valid native notification thread ID.
    fn is_valid_notification_id(&self, id: &str) -> bool {
        let _ = id;
        false
    }

    /// Extract check-suite run query info and verdict from a notification thread.
    fn parse_check_thread(&self, thread: &Thread) -> Option<CheckThreadInfo> {
        let _ = thread;
        None
    }

    /// Whether `config` denotes an ambient public account whose token may be
    /// discovered from the host environment rather than explicit config fields.
    fn is_ambient_public(&self, config: &ForgeConfig) -> bool {
        let _ = config;
        false
    }

    /// Whether repositories on this forge permit more than two path segments.
    fn allows_nested_repo_paths(&self) -> bool {
        crate::web::dialect(self.kind()).allows_nested_repo_paths()
    }

    /// Validate a resolved repository key for cloning/adding as a remote repo.
    fn validate_repo_source(&self, key: &RepoKey) -> Result<(), String> {
        if self
            .validation_rules()
            .validate_repo_path(self.kind(), key.path())
        {
            Ok(())
        } else {
            Err(format!("Invalid repository path in {key}"))
        }
    }
}

/// Collection of registered [`ForgeDriver`]s indexed by [`ForgeKind`].
#[derive(Default, Clone)]
pub struct ForgeDriverRegistry {
    drivers: Vec<Arc<dyn ForgeDriver>>,
}

impl ForgeDriverRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, driver: Arc<dyn ForgeDriver>) -> &mut Self {
        let kind = driver.kind();
        if let Some(slot) = self.drivers.iter_mut().find(|d| d.kind() == kind) {
            *slot = driver;
        } else {
            self.drivers.push(driver);
        }
        self
    }

    pub fn with(mut self, driver: Arc<dyn ForgeDriver>) -> Self {
        self.register(driver);
        self
    }

    pub fn driver(&self, kind: ForgeKind) -> Option<&dyn ForgeDriver> {
        self.drivers
            .iter()
            .find(|d| d.kind() == kind)
            .map(|d| d.as_ref())
    }

    pub fn build(&self, config: &ForgeConfig) -> Result<Option<Arc<dyn Forge>>, ForgeError> {
        if config.connection.kind.is_local() {
            return Ok(None);
        }
        // A missing driver is a wiring mistake, not a feature the forge
        // reports false, so it is not `Unsupported`.
        let Some(driver) = self.driver(config.connection.kind) else {
            return Err(ForgeError::InvalidRequest(format!(
                "no {} forge driver is registered",
                config.connection.kind.descriptor().display_name
            )));
        };
        driver.build(config)
    }

    pub fn is_valid_notification_id(&self, kind: ForgeKind, id: &str) -> bool {
        self.driver(kind)
            .is_some_and(|d| d.is_valid_notification_id(id))
    }

    /// Parse a check-suite notification thread across registered drivers,
    /// or with a specific forge kind when known.
    pub fn parse_check_thread(&self, thread: &Thread) -> Option<CheckThreadInfo> {
        self.drivers
            .iter()
            .find_map(|d| d.parse_check_thread(thread))
    }

    pub fn parse_check_thread_for(
        &self,
        kind: ForgeKind,
        thread: &Thread,
    ) -> Option<CheckThreadInfo> {
        self.driver(kind)?.parse_check_thread(thread)
    }

    pub fn is_ambient_public(&self, config: &ForgeConfig) -> bool {
        self.driver(config.connection.kind)
            .is_some_and(|d| d.is_ambient_public(config))
    }

    pub fn allows_nested_repo_paths(&self, kind: ForgeKind) -> bool {
        self.driver(kind).map_or_else(
            || crate::web::dialect(kind).allows_nested_repo_paths(),
            |d| d.allows_nested_repo_paths(),
        )
    }

    pub fn validate_repo_source(&self, kind: ForgeKind, key: &RepoKey) -> Result<(), String> {
        if kind.is_local() {
            return Err("Enter the local checkout's folder path".into());
        }
        match self.driver(kind) {
            Some(driver) => driver.validate_repo_source(key),
            None => BuiltinForgeValidationRules
                .validate_repo_path(kind, key.path())
                .then_some(())
                .ok_or_else(|| format!("Invalid repository path in {key}")),
        }
    }
}

impl ForgeValidationRules for ForgeDriverRegistry {
    fn validate_auth(
        &self,
        kind: ForgeKind,
        auth: &perch_core::ForgeAuthConfig,
    ) -> Result<(), String> {
        match self.driver(kind) {
            Some(driver) => driver.validation_rules().validate_auth(kind, auth),
            None => BuiltinForgeValidationRules.validate_auth(kind, auth),
        }
    }

    fn validate_repo_path(&self, kind: ForgeKind, path: &str) -> bool {
        match self.driver(kind) {
            Some(driver) => driver.validation_rules().validate_repo_path(kind, path),
            None => BuiltinForgeValidationRules.validate_repo_path(kind, path),
        }
    }
}
