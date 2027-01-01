use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::error::{Q2Error, Result};
use crate::model::{
    ApplyEvent, BackupEntry, BackupManifest, DeviceSnapshot, PackageFact, Plan, Profile,
    RestoreEvent, RestorePreview, Shell,
};
use crate::policy::{assert_safe_target, PACKAGE_NAME_PATTERN};
use crate::profile::{
    facts_for_profile, missing_and_unexpected, non_empty_string, sorted_keys, validate_constraints,
    PROFILE_HASH_PATTERN,
};
use crate::snapshot::{collect_snapshot, snapshot_json};
use crate::storage::{
    device_key, digest, plan_confirmation_token, read_json, timestamp, verification_token,
    write_json,
};

pub const BACKUP_REQUIRED_KEYS: &[&str] = &[
    "schemaVersion",
    "kind",
    "createdAt",
    "serial",
    "fingerprint",
    "profileHash",
    "currentHomePackage",
    "packages",
];
pub const BACKUP_PACKAGE_KEYS: &[&str] = &["package", "originalEnabled", "changed"];

fn plan_token(
    profile: &Profile,
    snapshot: &DeviceSnapshot,
    facts: &[PackageFact],
) -> Result<String> {
    let mut packages = Vec::with_capacity(facts.len());
    for fact in facts {
        let state = snapshot.packages.get(&fact.name).ok_or_else(|| {
            Q2Error::policy(format!(
                "Пакет {} исчез из snapshot при построении token",
                fact.name
            ))
        })?;
        packages.push(json!({
            "package": fact.name,
            "apkPath": state.apk_path,
            "enabled": state.enabled,
            "disabled": state.disabled,
        }));
    }
    let home_packages: Vec<String> = snapshot.home_packages.iter().cloned().collect();
    let state_hash = digest(&json!({
        "fingerprint": snapshot.fingerprint(),
        "apiLevel": snapshot.api_level(),
        "manufacturer": snapshot.manufacturer(),
        "model": snapshot.model(),
        "currentHome": snapshot.current_home,
        "homePackages": home_packages,
        "activeIme": snapshot.active_ime,
        "activeAccessibilityServices": snapshot.active_accessibility_services,
        "activeDeviceAdmins": snapshot.active_device_admins,
        "activeVpnServices": snapshot.active_vpn_services,
        "roleDiscoveryComplete": snapshot.role_discovery_complete,
        "packages": packages,
    }));
    Ok(plan_confirmation_token(
        &snapshot.serial,
        &digest(&profile.raw),
        &state_hash,
    ))
}

/// Строит план: ограничения устройства, установленность, политика, наличие Home.
pub fn build_plan(profile: &Profile, snapshot: &DeviceSnapshot) -> Result<Plan> {
    validate_constraints(profile, snapshot)?;
    let facts = facts_for_profile(profile, snapshot)?;
    for fact in &facts {
        assert_safe_target(fact)?;
    }
    if snapshot.current_home.is_none() || snapshot.home_packages.is_empty() {
        return Err(Q2Error::policy(
            "не удалось надёжно определить обработчик Home; изменения заблокированы",
        ));
    }
    if !snapshot.role_discovery_complete {
        return Err(Q2Error::policy(
            "Не удалось надёжно определить активные системные роли; изменения заблокированы",
        ));
    }
    let token = plan_token(profile, snapshot, &facts)?;
    Ok(Plan {
        profile: profile.clone(),
        snapshot: snapshot.clone(),
        facts,
        token,
    })
}

pub fn backup_path(data_root: &Path, snapshot: &DeviceSnapshot) -> PathBuf {
    let root = data_root
        .join(device_key(&snapshot.serial, snapshot.fingerprint()))
        .join("backups");
    let stamp = timestamp();
    let mut path = root.join(&stamp);
    let mut suffix = 2u32;
    while path.exists() {
        path = root.join(format!("{stamp}-{suffix}"));
        suffix += 1;
    }
    path
}

pub fn create_backup(
    data_root: &Path,
    profile: &Profile,
    snapshot: &DeviceSnapshot,
    facts: &[PackageFact],
) -> Result<(PathBuf, BackupManifest)> {
    let path = backup_path(data_root, snapshot);
    let manifest = BackupManifest {
        schema_version: 1,
        kind: "smartbox-q2-backup".to_string(),
        created_at: timestamp(),
        serial: snapshot.serial.clone(),
        fingerprint: snapshot.fingerprint().to_string(),
        profile_hash: digest(&profile.raw),
        current_home_package: snapshot.current_home.clone(),
        packages: facts
            .iter()
            .map(|fact| BackupEntry {
                package: fact.name.clone(),
                original_enabled: fact.enabled,
                changed: false,
            })
            .collect(),
    };
    write_json(
        &path.join("manifest.json"),
        &serde_json::to_value(&manifest).expect("сериализация манифеста"),
    )?;
    Ok((path, manifest))
}

fn write_manifest(path: &Path, manifest: &BackupManifest) -> Result<()> {
    write_json(
        path,
        &serde_json::to_value(manifest).expect("сериализация манифеста"),
    )
}

pub fn parse_backup_manifest(raw: Value) -> Result<BackupManifest> {
    let object = raw
        .as_object()
        .ok_or_else(|| Q2Error::data("Бэкап должен быть JSON-объектом"))?;
    let (missing, unexpected) =
        missing_and_unexpected(object, BACKUP_REQUIRED_KEYS, BACKUP_REQUIRED_KEYS);
    if !missing.is_empty() {
        return Err(Q2Error::data(format!(
            "Бэкап не содержит обязательные поля: {}",
            missing.join(", ")
        )));
    }
    if !unexpected.is_empty() {
        return Err(Q2Error::data(format!(
            "Бэкап содержит неподдерживаемые поля: {}",
            unexpected.join(", ")
        )));
    }
    let valid_header = object.get("schemaVersion") == Some(&json!(1))
        && object.get("kind").and_then(Value::as_str) == Some("smartbox-q2-backup");
    if !valid_header {
        return Err(Q2Error::data("Неподдерживаемый формат бэкапа"));
    }
    for field in ["createdAt", "serial", "fingerprint"] {
        if non_empty_string(object.get(field)).is_none() {
            return Err(Q2Error::data(format!(
                "Бэкап содержит недопустимое поле {field}"
            )));
        }
    }
    let Some(profile_hash) = object
        .get("profileHash")
        .and_then(Value::as_str)
        .filter(|value| PROFILE_HASH_PATTERN.is_match(value))
    else {
        return Err(Q2Error::data(
            "Бэкап содержит недопустимое поле profileHash",
        ));
    };
    let current_home_package = match object.get("currentHomePackage") {
        Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        _ => {
            return Err(Q2Error::data(
                "Бэкап содержит недопустимое поле currentHomePackage",
            ));
        }
    };
    let Some(package_values) = object
        .get("packages")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
    else {
        return Err(Q2Error::data(
            "Бэкап должен содержать непустой список packages",
        ));
    };
    let mut names = BTreeSet::new();
    let mut packages = Vec::with_capacity(package_values.len());
    for entry in package_values {
        let Some(entry_object) = entry.as_object() else {
            return Err(Q2Error::data(
                "Каждая запись packages в бэкапе должна содержать только package, originalEnabled и changed",
            ));
        };
        let keys: BTreeSet<&str> = entry_object.keys().map(String::as_str).collect();
        let expected: BTreeSet<&str> = BACKUP_PACKAGE_KEYS.iter().copied().collect();
        if keys != expected {
            return Err(Q2Error::data(
                "Каждая запись packages в бэкапе должна содержать только package, originalEnabled и changed",
            ));
        }
        let Some(name) = entry_object
            .get("package")
            .and_then(Value::as_str)
            .filter(|name| PACKAGE_NAME_PATTERN.is_match(name))
        else {
            return Err(Q2Error::data("Бэкап содержит недопустимое имя пакета"));
        };
        let (Some(original_enabled), Some(changed)) = (
            entry_object.get("originalEnabled").and_then(Value::as_bool),
            entry_object.get("changed").and_then(Value::as_bool),
        ) else {
            return Err(Q2Error::data(
                "Бэкап содержит недопустимые состояния пакета",
            ));
        };
        if !original_enabled {
            return Err(Q2Error::data(
                "Бэкап содержит пакет, который не был включён до применения",
            ));
        }
        if !names.insert(name.to_string()) {
            return Err(Q2Error::data("Бэкап содержит повторяющиеся пакеты"));
        }
        packages.push(BackupEntry {
            package: name.to_string(),
            original_enabled,
            changed,
        });
    }

    Ok(BackupManifest {
        schema_version: 1,
        kind: "smartbox-q2-backup".to_string(),
        created_at: object["createdAt"].as_str().expect("проверено").to_string(),
        serial: object["serial"].as_str().expect("проверено").to_string(),
        fingerprint: object["fingerprint"]
            .as_str()
            .expect("проверено")
            .to_string(),
        profile_hash: profile_hash.to_string(),
        current_home_package,
        packages,
    })
}

pub fn load_backup_manifest(path: &Path) -> Result<BackupManifest> {
    parse_backup_manifest(read_json(path)?)
}

#[derive(Debug, Clone)]
pub struct BackupSummary {
    pub path: PathBuf,
    pub manifest: BackupManifest,
}

#[derive(Debug, Clone)]
pub struct BackupIssue {
    pub path: PathBuf,
    pub message: String,
}

#[derive(Debug, Clone, Default)]
pub struct BackupScan {
    pub backups: Vec<BackupSummary>,
    pub issues: Vec<BackupIssue>,
}

impl BackupSummary {
    pub fn remaining_changed(&self) -> usize {
        self.manifest.remaining_changed()
    }
}

fn backup_directories(parent: &Path, issues: &mut Vec<BackupIssue>) -> Vec<PathBuf> {
    let entries = match fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            issues.push(BackupIssue {
                path: parent.to_path_buf(),
                message: error.to_string(),
            });
            return Vec::new();
        }
    };
    let mut directories = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                issues.push(BackupIssue {
                    path: parent.to_path_buf(),
                    message: error.to_string(),
                });
                continue;
            }
        };
        match entry.file_type() {
            Ok(file_type) if file_type.is_dir() => directories.push(entry.path()),
            Ok(_) => {}
            Err(error) => issues.push(BackupIssue {
                path: entry.path(),
                message: error.to_string(),
            }),
        }
    }
    directories
}

/// Finds readable backups and returns damaged or inaccessible entries for user-visible reporting.
pub fn scan_backups(data_root: &Path) -> BackupScan {
    let mut scan = BackupScan::default();
    for device in backup_directories(data_root, &mut scan.issues) {
        for path in backup_directories(&device.join("backups"), &mut scan.issues) {
            match load_backup_manifest(&path.join("manifest.json")) {
                Ok(manifest) => scan.backups.push(BackupSummary { path, manifest }),
                Err(error) => scan.issues.push(BackupIssue {
                    path: path.join("manifest.json"),
                    message: error.message,
                }),
            }
        }
    }
    scan.backups
        .sort_by(|a, b| b.manifest.created_at.cmp(&a.manifest.created_at));
    scan
}

/// All readable backups in data_root, newest first. Use scan_backups to inspect skipped entries.
pub fn list_backups(data_root: &Path) -> Vec<BackupSummary> {
    scan_backups(data_root).backups
}

/// Пишет диагностику в data_root/<device-key>/diagnostics/<timestamp>.json.
pub fn diagnose(
    shell: &dyn Shell,
    serial: &str,
    data_root: &Path,
    adb_version: &str,
) -> Result<(PathBuf, DeviceSnapshot, Value)> {
    let snapshot = collect_snapshot(shell, serial)?;
    let value = snapshot_json(&snapshot, adb_version);
    let root = data_root
        .join(device_key(&snapshot.serial, snapshot.fingerprint()))
        .join("diagnostics");
    let stamp = timestamp();
    let mut destination = root.join(format!("{stamp}.json"));
    let mut suffix = 2u32;
    while destination.exists() {
        destination = root.join(format!("{stamp}-{suffix}.json"));
        suffix += 1;
    }
    write_json(&destination, &value)?;
    Ok((destination, snapshot, value))
}

fn disable_args(package: &str) -> [&str; 5] {
    ["pm", "disable-user", "--user", "0", package]
}

fn enable_args(package: &str) -> [&str; 5] {
    ["pm", "enable", "--user", "0", package]
}

/// Применяет план. Token проверяется до создания бэкапа и любых изменений.
/// При ошибке или провале health check откатывает уже изменённые пакеты.
pub fn apply_plan(
    shell: &dyn Shell,
    plan: &Plan,
    data_root: &Path,
    token: Option<&str>,
    observer: &mut dyn FnMut(ApplyEvent),
) -> Result<PathBuf> {
    if token != Some(plan.token.as_str()) {
        return Err(Q2Error::policy(
            "Неверный verification token. Выполните plan заново и передайте показанный token.",
        ));
    }
    let snapshot = &plan.snapshot;
    let current = collect_snapshot(shell, &snapshot.serial)?;
    let targets_unchanged = plan.facts.iter().all(|fact| {
        let planned = snapshot.packages.get(&fact.name);
        let observed = current.packages.get(&fact.name);
        planned == observed
    });
    if current.properties != snapshot.properties
        || current.current_home != snapshot.current_home
        || current.home_packages != snapshot.home_packages
        || current.active_ime != snapshot.active_ime
        || current.active_accessibility_services != snapshot.active_accessibility_services
        || current.active_device_admins != snapshot.active_device_admins
        || current.active_vpn_services != snapshot.active_vpn_services
        || current.role_discovery_complete != snapshot.role_discovery_complete
        || !targets_unchanged
    {
        return Err(Q2Error::policy(
            "Состояние устройства изменилось после построения плана. Повторно выполните plan и подтвердите новый token.",
        ));
    }

    let (backup, mut manifest) = create_backup(data_root, &plan.profile, snapshot, &plan.facts)?;
    observer(ApplyEvent::BackupCreated {
        backup_dir: backup.display().to_string(),
    });
    let manifest_path = backup.join("manifest.json");
    let mut changed: Vec<String> = Vec::new();

    let apply_result: Result<()> = (|| {
        for index in 0..plan.facts.len() {
            let name = plan.facts[index].name.clone();
            manifest.packages[index].changed = true;
            write_manifest(&manifest_path, &manifest)?;
            changed.push(name.clone());
            shell.shell(&disable_args(&name), true)?;
            observer(ApplyEvent::PackageDisabled {
                package: name.clone(),
            });
            let refreshed = collect_snapshot(shell, &snapshot.serial)?;
            let updated_enabled = refreshed
                .packages
                .get(&name)
                .map(|state| state.enabled)
                .unwrap_or(true);
            if updated_enabled
                || refreshed.current_home != snapshot.current_home
                || refreshed.home_packages.is_empty()
            {
                return Err(Q2Error::policy(format!(
                    "После изменения {name} health check не пройден; дальнейшие изменения остановлены"
                )));
            }
            observer(ApplyEvent::PackageVerified {
                package: name.clone(),
            });
        }
        Ok(())
    })();

    if let Err(error) = apply_result {
        let mut rollback_failures: Vec<String> = Vec::new();
        let mut rollback_journal_failures: Vec<(String, String)> = Vec::new();
        for package in changed.iter().rev() {
            observer(ApplyEvent::RollingBack {
                package: package.clone(),
            });
            let healthy = match shell.shell(&enable_args(package), false) {
                Ok(result) if result.returncode == 0 => collect_snapshot(shell, &snapshot.serial)
                    .ok()
                    .and_then(|refreshed| {
                        refreshed
                            .packages
                            .get(package)
                            .map(|state| state.enabled && !state.disabled)
                    })
                    .unwrap_or(false),
                _ => false,
            };
            if healthy {
                match clear_rollback_entry_with(&manifest_path, &manifest, package, write_manifest)
                {
                    Ok(updated) => {
                        manifest = updated;
                        observer(ApplyEvent::RolledBack {
                            package: package.clone(),
                        });
                    }
                    Err(write_error) => {
                        rollback_journal_failures.push((package.clone(), write_error.message));
                        observer(ApplyEvent::RecoveryJournalFailed {
                            package: package.clone(),
                        });
                    }
                }
            } else {
                rollback_failures.push(package.clone());
                observer(ApplyEvent::RollbackFailed {
                    package: package.clone(),
                });
            }
        }
        let mut details = Vec::new();
        if rollback_failures.is_empty() && rollback_journal_failures.is_empty() {
            if changed.is_empty() {
                details.push("Пакеты устройства не изменялись; откат не потребовался.".to_string());
            } else {
                details.push(
                    "Автоматический откат успешно восстановил уже изменённые пакеты.".to_string(),
                );
            }
        } else if rollback_failures.is_empty() {
            details.push("Пакеты восстановлены, но журнал отката не обновлён.".to_string());
        } else {
            details.push(format!(
                "Не удалось автоматически восстановить: {}. Используйте restore с созданным бэкапом.",
                rollback_failures.join(", ")
            ));
        }
        if !rollback_journal_failures.is_empty() {
            details.push(format!(
                "Не удалось записать состояние восстановления для: {}. Записи остаются changed=true; повторите restore. Ошибки: {}",
                rollback_journal_failures
                    .iter()
                    .map(|(package, _)| package.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                rollback_journal_failures
                    .iter()
                    .map(|(package, error)| format!("{package}: {error}"))
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        return Err(Q2Error::policy(format!("{error} {}", details.join(" "))));
    }

    observer(ApplyEvent::Completed {
        backup_dir: backup.display().to_string(),
    });
    Ok(backup)
}

fn clear_rollback_entry_with(
    path: &Path,
    manifest: &BackupManifest,
    package: &str,
    write: impl FnOnce(&Path, &BackupManifest) -> Result<()>,
) -> Result<BackupManifest> {
    let mut updated = manifest.clone();
    let entry = updated
        .packages
        .iter_mut()
        .find(|entry| entry.package == package)
        .ok_or_else(|| Q2Error::data(format!("Пакет {package} отсутствует в бэкапе")))?;
    entry.changed = false;
    write(path, &updated)?;
    Ok(updated)
}

/// Готовит восстановление: проверяет манифест и считает token по оставшимся changed.
/// Возвращает None, если менять нечего.
pub fn preview_restore(serial: &str, backup_path: &Path) -> Result<Option<RestorePreview>> {
    let manifest_path = backup_path.join("manifest.json");
    let manifest = load_backup_manifest(&manifest_path)?;
    let changed_entries: Vec<usize> = manifest
        .packages
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| entry.changed.then_some(index))
        .collect();
    if changed_entries.is_empty() {
        return Ok(None);
    }
    let token = verification_token(serial, &manifest.profile_hash, changed_entries.len());
    Ok(Some(RestorePreview {
        manifest,
        manifest_path,
        changed_entries,
        token,
    }))
}

/// Включает только оставшиеся changed-пакеты, подтверждает каждый и сразу сохраняет прогресс.
pub fn execute_restore(
    shell: &dyn Shell,
    serial: &str,
    preview: RestorePreview,
    observer: &mut dyn FnMut(RestoreEvent),
) -> Result<()> {
    let RestorePreview {
        manifest_path,
        mut manifest,
        changed_entries,
        ..
    } = preview;
    let snapshot = collect_snapshot(shell, serial)?;
    if manifest.serial != serial || manifest.fingerprint != snapshot.fingerprint() {
        return Err(Q2Error::policy(
            "Бэкап принадлежит другому устройству или прошивке; восстановление заблокировано",
        ));
    }

    let mut restored: Vec<String> = Vec::new();
    let restore_result: Result<()> = (|| {
        for index in changed_entries {
            let package = manifest.packages[index].package.clone();
            shell.shell(&enable_args(&package), true)?;
            let refreshed = collect_snapshot(shell, serial)?;
            let healthy = refreshed
                .packages
                .get(&package)
                .is_some_and(|state| !state.disabled && state.enabled);
            if !healthy {
                return Err(Q2Error::policy(format!(
                    "После восстановления {package} health check не пройден"
                )));
            }
            let mut updated = manifest.clone();
            updated.packages[index].changed = false;
            write_manifest(&manifest_path, &updated)?;
            manifest = updated;
            restored.push(package.clone());
            observer(RestoreEvent::PackageRestored { package });
        }
        Ok(())
    })();

    if let Err(error) = restore_result {
        let remaining: Vec<&str> = manifest
            .packages
            .iter()
            .filter(|entry| entry.changed)
            .map(|entry| entry.package.as_str())
            .collect();
        let detail = if restored.is_empty() {
            "Подтверждённо восстановленных пакетов нет.".to_string()
        } else {
            format!("Подтверждённо восстановлены: {}.", restored.join(", "))
        };
        return Err(Q2Error::policy(format!(
            "{error} {detail} Повторите restore с этим бэкапом; будут обработаны только оставшиеся: {}",
            remaining.join(", ")
        )));
    }
    observer(RestoreEvent::Completed);
    Ok(())
}

/// Для UI: какие ключи профиля не совпадают с устройством.
pub fn constraint_mismatches(profile: &Profile, snapshot: &DeviceSnapshot) -> Vec<String> {
    let actual = [
        ("fingerprint", snapshot.fingerprint().to_string()),
        (
            "apiLevel",
            snapshot.property("ro.build.version.sdk").to_string(),
        ),
        (
            "manufacturer",
            snapshot.property("ro.product.manufacturer").to_string(),
        ),
        ("model", snapshot.property("ro.product.model").to_string()),
    ];
    let mut mismatches: Vec<String> = profile
        .constraints
        .iter()
        .filter_map(|(key, value)| {
            let matches = actual
                .iter()
                .find(|(name, _)| name == key)
                .is_some_and(|(_, actual_value)| actual_value == value);
            (!matches).then(|| key.clone())
        })
        .collect();
    mismatches.sort();
    mismatches
}

/// Список ключей верхнего уровня для сообщений об ошибках импорта.
pub fn profile_keys(raw: &Value) -> Vec<String> {
    raw.as_object()
        .map(|object| {
            sorted_keys(object)
                .into_iter()
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::clear_rollback_entry_with;
    use crate::error::Q2Error;
    use crate::model::{BackupEntry, BackupManifest};
    use std::path::Path;

    #[test]
    fn rollback_entry_remains_changed_when_journal_write_fails() {
        let manifest = BackupManifest {
            schema_version: 1,
            kind: "smartbox-q2-backup".to_string(),
            created_at: "20270101T000000Z".to_string(),
            serial: "Q2GOLDEN0001".to_string(),
            fingerprint: "SmartBox/q2/q2:10/Q2.2026/1:user/release-keys".to_string(),
            profile_hash: "profile-hash".to_string(),
            current_home_package: Some("com.smartbox.home".to_string()),
            packages: vec![BackupEntry {
                package: "com.example.ads".to_string(),
                original_enabled: true,
                changed: true,
            }],
        };
        let result = clear_rollback_entry_with(
            Path::new("manifest.json"),
            &manifest,
            "com.example.ads",
            |_, _| Err(Q2Error::data("simulated write failure")),
        );

        assert!(result.is_err());
        assert!(manifest.packages[0].changed);
    }
}
