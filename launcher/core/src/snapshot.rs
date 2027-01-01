use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Map, Value};

use crate::error::Result;
use crate::model::{DeviceSnapshot, PackageFact, PackageState, Shell};
use crate::policy::{protection_reason, PACKAGE_NAME_PATTERN};
use crate::storage::timestamp;

pub fn package_from_component(text: &str) -> Option<String> {
    for line in text.lines().rev() {
        let candidate = line.trim();
        if candidate.contains('/') && !candidate.starts_with("Warning") {
            return candidate
                .split_once('/')
                .map(|(package, _)| package.to_string());
        }
    }
    None
}

fn package_from_component_token(text: &str) -> Option<String> {
    let token = text.split_whitespace().last()?;
    let token = token.rsplit_once('{').map_or(token, |(_, rest)| rest);
    let token = token.trim_end_matches('}').trim_end_matches(':');
    let package = token.split_once('/')?.0;
    PACKAGE_NAME_PATTERN
        .is_match(package)
        .then(|| package.to_string())
}

pub fn active_accessibility_services(output: &str) -> BTreeSet<String> {
    output
        .split(':')
        .filter_map(package_from_component_token)
        .collect()
}

pub fn active_device_admins(output: &str) -> BTreeSet<String> {
    let mut in_admin_section = false;
    let mut packages = BTreeSet::new();
    for line in output.lines() {
        if line.contains("Enabled Device Admins") {
            in_admin_section = true;
            continue;
        }
        if in_admin_section && line.trim().is_empty() {
            in_admin_section = false;
        }
        if in_admin_section {
            if let Some(package) = package_from_component_token(line) {
                packages.insert(package);
            }
        }
    }
    packages
}

pub fn active_vpn_services(output: &str) -> BTreeSet<String> {
    let mut current_package = None;
    let mut packages = BTreeSet::new();
    for line in output.lines() {
        if line.contains("ServiceRecord{") {
            current_package = package_from_component_token(line);
        }
        if let Some((_, package)) = line.split_once("packageName=") {
            let package = package.trim();
            if PACKAGE_NAME_PATTERN.is_match(package) {
                current_package = Some(package.to_string());
            }
        }
        if line.contains("permission=android.permission.BIND_VPN_SERVICE") {
            if let Some(package) = &current_package {
                packages.insert(package.clone());
            }
        }
    }
    packages
}

fn property_value(shell: &dyn Shell, name: &str) -> Result<String> {
    Ok(shell
        .shell(&["getprop", name], true)?
        .stdout
        .trim()
        .to_string())
}

fn package_paths(shell: &dyn Shell) -> Result<BTreeMap<String, String>> {
    let output = shell
        .shell(&["pm", "list", "packages", "-f", "--user", "0"], true)?
        .stdout;
    let mut paths = BTreeMap::new();
    for line in output.lines() {
        let Some(rest) = line.strip_prefix("package:") else {
            continue;
        };
        let Some((apk_path, package_name)) = rest.rsplit_once('=') else {
            continue;
        };
        paths.insert(package_name.to_string(), apk_path.to_string());
    }
    Ok(paths)
}

fn package_set(shell: &dyn Shell, flag: &str) -> Result<BTreeSet<String>> {
    let output = shell
        .shell(&["pm", "list", "packages", flag, "--user", "0"], true)?
        .stdout;
    Ok(output
        .lines()
        .filter_map(|line| line.strip_prefix("package:"))
        .map(str::to_string)
        .collect())
}

fn home_handlers(shell: &dyn Shell) -> Result<BTreeSet<String>> {
    let output = shell
        .shell(
            &[
                "cmd",
                "package",
                "query-activities",
                "--brief",
                "-a",
                "android.intent.action.MAIN",
                "-c",
                "android.intent.category.HOME",
            ],
            false,
        )?
        .stdout;
    Ok(output.lines().filter_map(package_from_component).collect())
}

pub fn collect_snapshot(shell: &dyn Shell, serial: &str) -> Result<DeviceSnapshot> {
    let mut properties = BTreeMap::new();
    for name in [
        "ro.build.version.release",
        "ro.build.version.sdk",
        "ro.build.fingerprint",
        "ro.product.manufacturer",
        "ro.product.model",
        "ro.product.device",
        "ro.board.platform",
        "ro.product.cpu.abi",
    ] {
        properties.insert(name.to_string(), property_value(shell, name)?);
    }

    let current_home_output = shell
        .shell(
            &[
                "cmd",
                "package",
                "resolve-activity",
                "--brief",
                "-a",
                "android.intent.action.MAIN",
                "-c",
                "android.intent.category.HOME",
            ],
            false,
        )?
        .stdout;
    let current_home = package_from_component(&current_home_output);

    let paths = package_paths(shell)?;
    let disabled = package_set(shell, "-d")?;
    let enabled = package_set(shell, "-e")?;
    let active_ime_output = shell
        .shell(
            &["settings", "get", "secure", "default_input_method"],
            false,
        )?
        .stdout;
    let active_ime = package_from_component(&active_ime_output);
    let handlers = home_handlers(shell)?;
    let accessibility_result = shell.shell(
        &[
            "settings",
            "get",
            "secure",
            "enabled_accessibility_services",
        ],
        false,
    )?;
    let device_policy_result = shell.shell(&["dumpsys", "device_policy"], false)?;
    let activity_services_result = shell.shell(&["dumpsys", "activity", "services"], false)?;
    let role_discovery_complete = accessibility_result.returncode == 0
        && !accessibility_result.stdout.trim().is_empty()
        && device_policy_result.returncode == 0
        && device_policy_result
            .stdout
            .contains("Enabled Device Admins")
        && activity_services_result.returncode == 0
        && activity_services_result
            .stdout
            .contains("ACTIVITY MANAGER SERVICES");
    let active_accessibility_services = active_accessibility_services(&accessibility_result.stdout);
    let active_device_admins = active_device_admins(&device_policy_result.stdout);
    let active_vpn_services = active_vpn_services(&activity_services_result.stdout);

    let packages = paths
        .into_iter()
        .map(|(name, apk_path)| {
            let is_disabled = disabled.contains(&name);
            let is_enabled = enabled.contains(&name) && !is_disabled;
            (
                name,
                PackageState {
                    apk_path: Some(apk_path),
                    enabled: is_enabled,
                    disabled: is_disabled,
                },
            )
        })
        .collect();

    Ok(DeviceSnapshot {
        serial: serial.to_string(),
        properties,
        current_home,
        home_packages: handlers,
        active_ime,
        active_accessibility_services,
        active_device_admins,
        active_vpn_services,
        role_discovery_complete,
        packages,
    })
}

pub fn snapshot_json(snapshot: &DeviceSnapshot, adb_version: &str) -> Value {
    let packages: Map<String, Value> = snapshot
        .packages
        .iter()
        .map(|(name, state)| {
            (
                name.clone(),
                json!({
                    "apkPath": state.apk_path,
                    "enabled": state.enabled,
                    "disabled": state.disabled,
                }),
            )
        })
        .collect();
    json!({
        "schemaVersion": 1,
        "kind": "smartbox-q2-diagnostic",
        "createdAt": timestamp(),
        "adbVersion": adb_version,
        "serial": snapshot.serial,
        "device": snapshot.properties,
        "currentHomePackage": snapshot.current_home,
        "homePackages": snapshot.home_packages,
        "activeImePackage": snapshot.active_ime,
        "activeAccessibilityServices": snapshot.active_accessibility_services,
        "activeDeviceAdmins": snapshot.active_device_admins,
        "activeVpnServices": snapshot.active_vpn_services,
        "roleDiscoveryComplete": snapshot.role_discovery_complete,
        "packages": packages,
    })
}

/// Факт о конкретном пакете для показа в списке «Очистка».
pub fn fact_for(snapshot: &DeviceSnapshot, name: &str) -> Option<PackageFact> {
    let state = snapshot.packages.get(name)?;
    Some(PackageFact {
        name: name.to_string(),
        apk_path: state.apk_path.clone(),
        is_home_handler: snapshot.home_packages.contains(name),
        is_current_home: snapshot.current_home.as_deref() == Some(name),
        is_active_ime: snapshot.active_ime.as_deref() == Some(name),
        is_active_accessibility_service: snapshot.active_accessibility_services.contains(name),
        is_active_device_admin: snapshot.active_device_admins.contains(name),
        is_active_vpn_service: snapshot.active_vpn_services.contains(name),
        enabled: state.enabled,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageRow {
    pub name: String,
    pub apk_path: String,
    pub enabled: bool,
    pub disabled: bool,
    pub blocked_reason: Option<String>,
}

/// Все пакеты пользователя 0 с причиной блокировки; выбирать можно только enabled без причины.
pub fn package_rows(snapshot: &DeviceSnapshot) -> Vec<PackageRow> {
    let mut rows: Vec<PackageRow> = snapshot
        .packages
        .iter()
        .map(|(name, state)| {
            let reason = fact_for(snapshot, name).and_then(|fact| {
                protection_reason(&fact)
                    .map(str::to_string)
                    .or_else(|| (!fact.enabled).then(|| "пакет уже отключён".to_string()))
            });
            PackageRow {
                name: name.clone(),
                apk_path: state.apk_path.clone().unwrap_or_default(),
                enabled: state.enabled,
                disabled: state.disabled,
                blocked_reason: reason,
            }
        })
        .collect();
    rows.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });
    rows
}
