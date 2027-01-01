use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandResult {
    pub returncode: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Узкая абстракция над shell: ADB на ПК или Shizuku на устройстве.
pub trait Shell {
    fn shell(&self, args: &[&str], check: bool) -> Result<CommandResult>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageState {
    pub apk_path: Option<String>,
    pub enabled: bool,
    pub disabled: bool,
}

#[derive(Debug, Clone, Default)]
pub struct DeviceSnapshot {
    pub serial: String,
    pub properties: BTreeMap<String, String>,
    pub current_home: Option<String>,
    pub home_packages: BTreeSet<String>,
    pub active_ime: Option<String>,
    pub active_accessibility_services: BTreeSet<String>,
    pub active_device_admins: BTreeSet<String>,
    pub active_vpn_services: BTreeSet<String>,
    pub role_discovery_complete: bool,
    pub packages: BTreeMap<String, PackageState>,
}

impl DeviceSnapshot {
    pub fn fingerprint(&self) -> &str {
        self.property("ro.build.fingerprint")
    }

    pub fn property(&self, name: &str) -> &str {
        self.properties.get(name).map(String::as_str).unwrap_or("")
    }

    pub fn api_level(&self) -> &str {
        self.property("ro.build.version.sdk")
    }

    pub fn manufacturer(&self) -> &str {
        self.property("ro.product.manufacturer")
    }

    pub fn model(&self) -> &str {
        self.property("ro.product.model")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageFact {
    pub name: String,
    pub apk_path: Option<String>,
    pub is_home_handler: bool,
    pub is_current_home: bool,
    pub is_active_ime: bool,
    pub is_active_accessibility_service: bool,
    pub is_active_device_admin: bool,
    pub is_active_vpn_service: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfilePackage {
    pub package: String,
    pub rationale: String,
    pub risk_level: String,
}

#[derive(Debug, Clone)]
pub struct Profile {
    pub raw: Value,
    pub id: String,
    pub constraints: BTreeMap<String, String>,
    pub packages: Vec<ProfilePackage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupEntry {
    pub package: String,
    pub original_enabled: bool,
    pub changed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupManifest {
    pub schema_version: u32,
    pub kind: String,
    pub created_at: String,
    pub serial: String,
    pub fingerprint: String,
    pub profile_hash: String,
    pub current_home_package: Option<String>,
    pub packages: Vec<BackupEntry>,
}

impl BackupManifest {
    pub fn remaining_changed(&self) -> usize {
        self.packages.iter().filter(|entry| entry.changed).count()
    }

    pub fn changed_indices(&self) -> Vec<usize> {
        self.packages
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| entry.changed.then_some(index))
            .collect()
    }
}

/// Token плана привязан к serial, хешу профиля и состоянию, показанному пользователю.
#[derive(Debug, Clone)]
pub struct Plan {
    pub profile: Profile,
    pub snapshot: DeviceSnapshot,
    pub facts: Vec<PackageFact>,
    pub token: String,
}

impl Plan {
    pub fn profile_hash(&self) -> String {
        crate::storage::digest(&self.profile.raw)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyEvent {
    BackupCreated { backup_dir: String },
    PackageDisabled { package: String },
    PackageVerified { package: String },
    RollingBack { package: String },
    RolledBack { package: String },
    RecoveryJournalFailed { package: String },
    RollbackFailed { package: String },
    Completed { backup_dir: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreEvent {
    PackageRestored { package: String },
    Completed,
}

#[derive(Debug, Clone)]
pub struct RestorePreview {
    pub manifest: BackupManifest,
    pub manifest_path: std::path::PathBuf,
    pub changed_entries: Vec<usize>,
    pub token: String,
}
