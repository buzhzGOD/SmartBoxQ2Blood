use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use smartbox_q2_core::error::{Q2Error, Result};
use smartbox_q2_core::model::{ApplyEvent, CommandResult, DeviceSnapshot, PackageState, Shell};
use smartbox_q2_core::profile::{build_user_profile, load_profile, validate_constraints};
use smartbox_q2_core::snapshot::{
    active_accessibility_services, active_device_admins, active_vpn_services, package_rows,
};
use smartbox_q2_core::storage::{
    canonical_json, device_key, digest, plan_confirmation_token, verification_token,
};
use smartbox_q2_core::workflow::{
    apply_plan, build_plan, create_backup, execute_restore, list_backups, load_backup_manifest,
    preview_restore, scan_backups,
};

const SERIAL: &str = "Q2GOLDEN0001";
const FINGERPRINT: &str = "SmartBox/q2/q2:10/Q2.2026/1:user/release-keys";

fn golden() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shared/golden/contract.json");
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

fn golden_profile_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shared/golden/profile.json")
}

struct TempData(PathBuf);

impl TempData {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("q2-core-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempData {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct FakeState {
    current_home: String,
    handlers: Vec<String>,
    active_ime: String,
    packages: BTreeMap<String, (String, bool, bool)>, // path, enabled, disabled
    fail_disable: BTreeSet<String>,
    ignore_disable: BTreeSet<String>,
    panic_after_disable: BTreeSet<String>,
    panic_after_enable: BTreeSet<String>,
    incomplete_accessibility_discovery: bool,
    incomplete_device_policy_discovery: bool,
    incomplete_activity_services_discovery: bool,
    fail_enable: BTreeSet<String>,
    commands: Vec<Vec<String>>,
    mutating_shell_calls: usize,
    fingerprint: String,
}

impl FakeState {
    fn device() -> Self {
        let mut packages = BTreeMap::new();
        packages.insert(
            "com.example.ads".to_string(),
            (
                "/data/app/com.example.ads/base.apk".to_string(),
                true,
                false,
            ),
        );
        packages.insert(
            "com.example.store".to_string(),
            (
                "/data/app/com.example.store/base.apk".to_string(),
                true,
                false,
            ),
        );
        packages.insert(
            "com.android.settings".to_string(),
            (
                "/system/priv-app/Settings/Settings.apk".to_string(),
                true,
                false,
            ),
        );
        packages.insert(
            "com.smartbox.home".to_string(),
            ("/system/priv-app/Home/Home.apk".to_string(), true, false),
        );
        Self {
            current_home: "com.smartbox.home".to_string(),
            handlers: vec![
                "com.smartbox.home/.Home".to_string(),
                "com.android.settings/.FallbackHome".to_string(),
            ],
            active_ime: "com.smartbox.ime/.Keyboard".to_string(),
            packages,
            fail_disable: BTreeSet::new(),
            ignore_disable: BTreeSet::new(),
            panic_after_disable: BTreeSet::new(),
            panic_after_enable: BTreeSet::new(),
            incomplete_accessibility_discovery: false,
            incomplete_device_policy_discovery: false,
            incomplete_activity_services_discovery: false,
            fail_enable: BTreeSet::new(),
            commands: Vec::new(),
            mutating_shell_calls: 0,
            fingerprint: FINGERPRINT.to_string(),
        }
    }
}

struct FakeShell {
    state: RefCell<FakeState>,
}

impl FakeShell {
    fn device() -> Self {
        Self {
            state: RefCell::new(FakeState::device()),
        }
    }
}

impl Shell for FakeShell {
    fn shell(&self, args: &[&str], check: bool) -> Result<CommandResult> {
        let mut state = self.state.borrow_mut();
        state
            .commands
            .push(args.iter().map(|s| s.to_string()).collect());
        let text = args.join(" ");
        let (returncode, stdout): (i32, String) = match args {
            ["getprop", name] => {
                let value = match *name {
                    "ro.build.version.release" => "10".to_string(),
                    "ro.build.version.sdk" => "29".to_string(),
                    "ro.build.fingerprint" => state.fingerprint.clone(),
                    "ro.product.manufacturer" => "SmartBox".to_string(),
                    "ro.product.model" => "Q2".to_string(),
                    "ro.product.device" => "q2".to_string(),
                    "ro.board.platform" => "amlogic".to_string(),
                    "ro.product.cpu.abi" => "armeabi-v7a".to_string(),
                    _ => String::new(),
                };
                (0, format!("{value}\n"))
            }
            ["pm", "list", "packages", "-f", "--user", "0"] => {
                let mut output = String::new();
                for (name, (path, _, _)) in &state.packages {
                    output.push_str(&format!("package:{path}={name}\n"));
                }
                (0, output)
            }
            ["pm", "list", "packages", "-d", "--user", "0"] => (
                0,
                state
                    .packages
                    .iter()
                    .filter(|(_, (_, _, disabled))| *disabled)
                    .map(|(name, _)| format!("package:{name}\n"))
                    .collect(),
            ),
            ["pm", "list", "packages", "-e", "--user", "0"] => (
                0,
                state
                    .packages
                    .iter()
                    .filter(|(_, (_, enabled, _))| *enabled)
                    .map(|(name, _)| format!("package:{name}\n"))
                    .collect(),
            ),
            ["settings", "get", "secure", "default_input_method"] => {
                (0, format!("{}\n", state.active_ime))
            }
            ["settings", "get", "secure", "enabled_accessibility_services"] => {
                if state.incomplete_accessibility_discovery {
                    (1, String::new())
                } else {
                    (0, "null\n".to_string())
                }
            }
            ["dumpsys", "device_policy"] => (
                0,
                if state.incomplete_device_policy_discovery {
                    "Current Device Policy Manager state:\n".to_string()
                } else {
                    "Current Device Policy Manager state:\nEnabled Device Admins (User 0):\n\n"
                        .to_string()
                },
            ),
            ["dumpsys", "activity", "services"] => (
                0,
                if state.incomplete_activity_services_discovery {
                    String::new()
                } else {
                    "ACTIVITY MANAGER SERVICES (dumpsys activity services)\n".to_string()
                },
            ),
            ["cmd", "package", "resolve-activity", ..] => (
                0,
                format!(
                    "priority=0 preferredOrder=0\n{}/.Home\n",
                    state.current_home
                ),
            ),
            ["cmd", "package", "query-activities", ..] => {
                let mut output = String::from("priority=0\n");
                for handler in &state.handlers {
                    output.push_str(handler);
                    output.push('\n');
                }
                (0, output)
            }
            ["pm", "disable-user", "--user", "0", package] => {
                state.mutating_shell_calls += 1;
                if state.fail_disable.contains(*package) {
                    (1, String::new())
                } else {
                    if !state.ignore_disable.contains(*package) {
                        if let Some(entry) = state.packages.get_mut(*package) {
                            entry.1 = false;
                            entry.2 = true;
                        }
                    }
                    if state.panic_after_disable.contains(*package) {
                        panic!("simulated abrupt termination after package mutation");
                    }
                    (0, format!("Package {package} new state: disabled-user\n"))
                }
            }
            ["pm", "enable", "--user", "0", package] => {
                state.mutating_shell_calls += 1;
                if state.fail_enable.contains(*package) {
                    (1, String::new())
                } else {
                    if let Some(entry) = state.packages.get_mut(*package) {
                        entry.1 = true;
                        entry.2 = false;
                    }
                    if state.panic_after_enable.contains(*package) {
                        panic!("simulated abrupt termination after package recovery");
                    }
                    (0, format!("Package {package} new state: enabled\n"))
                }
            }
            _ => (0, String::new()),
        };
        if check && returncode != 0 {
            return Err(Q2Error::adb(format!(
                "Команда ADB завершилась с кодом {returncode}: {text}"
            )));
        }
        Ok(CommandResult {
            returncode,
            stdout,
            stderr: String::new(),
        })
    }
}

fn snapshot(shell: &FakeShell) -> smartbox_q2_core::model::DeviceSnapshot {
    smartbox_q2_core::snapshot::collect_snapshot(shell, SERIAL).unwrap()
}

fn plan(shell: &FakeShell) -> smartbox_q2_core::model::Plan {
    let profile = load_profile(&golden_profile_path()).unwrap();
    build_plan(&profile, &snapshot(shell)).unwrap()
}

#[test]
fn golden_vectors_match_independent_node_oracle() {
    let golden = golden();
    let input: Value = golden["canonical"]["input"].clone();
    assert_eq!(
        canonical_json(&input),
        golden["canonical"]["json"].as_str().unwrap()
    );
    assert_eq!(
        digest(&input),
        golden["canonical"]["sha256"].as_str().unwrap()
    );
    assert_eq!(
        device_key(SERIAL, FINGERPRINT),
        golden["deviceKey"]["value"].as_str().unwrap()
    );
    let profile_raw: Value =
        serde_json::from_str(&fs::read_to_string(golden_profile_path()).unwrap()).unwrap();
    assert_eq!(
        canonical_json(&profile_raw),
        golden["profile"]["canonical"].as_str().unwrap()
    );
    assert_eq!(
        digest(&profile_raw),
        golden["profile"]["hash"].as_str().unwrap()
    );
    let profile = load_profile(&golden_profile_path()).unwrap();
    assert_eq!(
        verification_token(SERIAL, &digest(&profile.raw), 2),
        golden["profile"]["verificationTokenCount2"]
            .as_str()
            .unwrap()
    );
    assert_eq!(
        verification_token(SERIAL, golden["profile"]["hash"].as_str().unwrap(), 1),
        golden["profile"]["restoreTokenCount1"].as_str().unwrap()
    );
}

#[test]
fn plan_confirmation_token_matches_independent_snapshot_vector() {
    let vectors = golden();
    let state = &vectors["profile"]["planState"];
    let mut snapshot = DeviceSnapshot {
        serial: SERIAL.to_string(),
        current_home: state["currentHome"].as_str().map(str::to_string),
        active_ime: state["activeIme"].as_str().map(str::to_string),
        role_discovery_complete: state["roleDiscoveryComplete"].as_bool().unwrap(),
        ..DeviceSnapshot::default()
    };
    for (field, property) in [
        ("fingerprint", "ro.build.fingerprint"),
        ("apiLevel", "ro.build.version.sdk"),
        ("manufacturer", "ro.product.manufacturer"),
        ("model", "ro.product.model"),
    ] {
        snapshot.properties.insert(
            property.to_string(),
            state[field].as_str().unwrap().to_string(),
        );
    }
    for home in state["homePackages"].as_array().unwrap() {
        snapshot
            .home_packages
            .insert(home.as_str().unwrap().to_string());
    }
    for package in state["activeAccessibilityServices"].as_array().unwrap() {
        snapshot
            .active_accessibility_services
            .insert(package.as_str().unwrap().to_string());
    }
    for package in state["activeDeviceAdmins"].as_array().unwrap() {
        snapshot
            .active_device_admins
            .insert(package.as_str().unwrap().to_string());
    }
    for package in state["activeVpnServices"].as_array().unwrap() {
        snapshot
            .active_vpn_services
            .insert(package.as_str().unwrap().to_string());
    }
    for package in state["packages"].as_array().unwrap() {
        snapshot.packages.insert(
            package["package"].as_str().unwrap().to_string(),
            PackageState {
                apk_path: package["apkPath"].as_str().map(str::to_string),
                enabled: package["enabled"].as_bool().unwrap(),
                disabled: package["disabled"].as_bool().unwrap(),
            },
        );
    }
    let profile = load_profile(&golden_profile_path()).unwrap();
    let plan = build_plan(&profile, &snapshot).unwrap();
    assert_eq!(
        digest(state),
        vectors["profile"]["planStateHash"].as_str().unwrap()
    );
    assert_eq!(
        plan.token,
        vectors["profile"]["applyToken"].as_str().unwrap()
    );
    assert_eq!(
        plan.token,
        plan_confirmation_token(SERIAL, &digest(&profile.raw), &digest(state),)
    );
}

#[test]
fn snapshot_parses_active_android_roles() {
    assert_eq!(
        active_accessibility_services(
            "com.example.access/.Service:ComponentInfo{com.example.second/.Assist}"
        ),
        BTreeSet::from([
            "com.example.access".to_string(),
            "com.example.second".to_string()
        ])
    );
    assert_eq!(
        active_device_admins(
            "Enabled Device Admins (User 0):\n  com.example.admin/.Receiver:\n    policies:\n\nmPasswordOwner=-1\n",
        ),
        BTreeSet::from(["com.example.admin".to_string()])
    );
    assert_eq!(
        active_vpn_services(
            "ACTIVITY MANAGER SERVICES\n  * ServiceRecord{abc u0 com.example.vpn/.VpnService}\n    packageName=com.example.vpn\n    permission=android.permission.BIND_VPN_SERVICE\n",
        ),
        BTreeSet::from(["com.example.vpn".to_string()])
    );
}

#[test]
fn snapshot_parses_api25_role_fixtures() {
    assert!(active_accessibility_services(include_str!(
        "fixtures/android-api25/accessibility.txt"
    ))
    .is_empty());
    assert_eq!(
        active_device_admins(include_str!("fixtures/android-api25/device-policy.txt")),
        BTreeSet::from(["com.example.admin".to_string()])
    );
    assert_eq!(
        active_vpn_services(include_str!("fixtures/android-api25/activity-services.txt")),
        BTreeSet::from(["com.example.vpn".to_string()])
    );
}

#[test]
fn snapshot_parses_aosp_android_10_and_14_role_fixtures() {
    let fixtures = [
        (
            include_str!("fixtures/android-api29/device-policy.txt"),
            include_str!("fixtures/android-api29/activity-services.txt"),
        ),
        (
            include_str!("fixtures/android-api34/device-policy.txt"),
            include_str!("fixtures/android-api34/activity-services.txt"),
        ),
    ];

    for (device_policy, activity_services) in fixtures {
        assert_eq!(
            active_device_admins(device_policy),
            BTreeSet::from(["com.example.admin".to_string()])
        );
        assert_eq!(
            active_vpn_services(activity_services),
            BTreeSet::from(["com.example.vpn".to_string()])
        );
    }
}

#[test]
fn snapshot_parses_component_info_role_fixtures() {
    assert_eq!(
        active_accessibility_services(include_str!("fixtures/component-info/accessibility.txt")),
        BTreeSet::from([
            "com.example.access".to_string(),
            "com.example.second".to_string()
        ])
    );
    assert_eq!(
        active_device_admins(include_str!("fixtures/component-info/device-policy.txt")),
        BTreeSet::from(["com.example.admin".to_string()])
    );
    assert_eq!(
        active_vpn_services(include_str!(
            "fixtures/component-info/activity-services.txt"
        )),
        BTreeSet::from(["com.example.vpn".to_string()])
    );
}

#[test]
fn profile_validation_accepts_golden_and_rejects_strict_violations() {
    let valid = load_profile(&golden_profile_path()).unwrap();
    assert_eq!(valid.id, "golden-q2-profile");
    assert_eq!(valid.packages.len(), 2);
    assert_eq!(valid.constraints["apiLevel"], "29");

    let base: Value =
        serde_json::from_str(&fs::read_to_string(golden_profile_path()).unwrap()).unwrap();
    let mut unknown = base.clone();
    unknown["extra"] = json!(true);
    assert!(smartbox_q2_core::profile::parse_profile(unknown).is_err());

    let mut wrong_op = base.clone();
    wrong_op["operation"] = json!("uninstall");
    assert!(smartbox_q2_core::profile::parse_profile(wrong_op).is_err());

    let mut wrong_user = base.clone();
    wrong_user["userId"] = json!(1);
    assert!(smartbox_q2_core::profile::parse_profile(wrong_user).is_err());

    let mut duplicate = base.clone();
    let first = duplicate["packages"][0].clone();
    duplicate["packages"][1] = first;
    assert!(smartbox_q2_core::profile::parse_profile(duplicate).is_err());

    let mut bad_risk = base.clone();
    bad_risk["packages"][0]["riskLevel"] = json!("high");
    assert!(smartbox_q2_core::profile::parse_profile(bad_risk).is_err());

    let mut bad_name = base.clone();
    bad_name["packages"][0]["package"] = json!("nodots");
    assert!(smartbox_q2_core::profile::parse_profile(bad_name).is_err());

    let mut bad_item = base.clone();
    bad_item["packages"][0]["note"] = json!("лишнее");
    assert!(smartbox_q2_core::profile::parse_profile(bad_item).is_err());

    let mut bad_constraints = base.clone();
    bad_constraints["targetConstraints"] = json!({});
    assert!(smartbox_q2_core::profile::parse_profile(bad_constraints).is_err());

    let mut missing_fingerprint = base.clone();
    missing_fingerprint["targetConstraints"]
        .as_object_mut()
        .unwrap()
        .remove("fingerprint");
    assert!(smartbox_q2_core::profile::parse_profile(missing_fingerprint).is_err());

    let mut empty_fingerprint = base.clone();
    empty_fingerprint["targetConstraints"]["fingerprint"] = json!(" ");
    assert!(smartbox_q2_core::profile::parse_profile(empty_fingerprint).is_err());

    let mut numeric_api = base.clone();
    numeric_api["targetConstraints"]["apiLevel"] = json!(29);
    assert!(smartbox_q2_core::profile::parse_profile(numeric_api).is_ok());

    let mut bool_api = base;
    bool_api["targetConstraints"]["apiLevel"] = json!(true);
    assert!(smartbox_q2_core::profile::parse_profile(bool_api).is_err());
}

#[test]
fn plan_blocks_protected_system_home_ime_and_disabled_packages() {
    let shell = FakeShell::device();
    let snap = snapshot(&shell);
    let rows = package_rows(&snap);
    let reason = |name: &str| {
        rows.iter()
            .find(|row| row.name == name)
            .and_then(|row| row.blocked_reason.clone())
    };
    assert!(reason("com.example.ads").is_none());
    assert!(reason("com.android.settings").is_some());
    assert!(reason("com.smartbox.home").is_some());

    for protected in [
        "com.android.systemui",
        "com.google.android.gms",
        "com.vendor.wifi.service",
        "com.vendor.ota",
        "com.vendor.setupwizard",
    ] {
        let fact = smartbox_q2_core::model::PackageFact {
            name: protected.to_string(),
            apk_path: Some("/data/app/x/base.apk".to_string()),
            is_home_handler: false,
            is_current_home: false,
            is_active_ime: false,
            is_active_accessibility_service: false,
            is_active_device_admin: false,
            is_active_vpn_service: false,
            enabled: true,
        };
        assert!(
            smartbox_q2_core::policy::assert_safe_target(&fact).is_err(),
            "{protected} должен быть защищён"
        );
    }

    for (role, blocked) in [("accessibility", 0u8), ("device admin", 1u8), ("VPN", 2u8)] {
        let fact = smartbox_q2_core::model::PackageFact {
            name: format!("com.example.role{blocked}"),
            apk_path: Some("/data/app/x/base.apk".to_string()),
            is_home_handler: false,
            is_current_home: false,
            is_active_ime: false,
            is_active_accessibility_service: blocked == 0,
            is_active_device_admin: blocked == 1,
            is_active_vpn_service: blocked == 2,
            enabled: true,
        };
        assert!(
            smartbox_q2_core::policy::assert_safe_target(&fact).is_err(),
            "active {role} must be blocked"
        );
    }
}

#[test]
fn plan_rejects_constraint_mismatch_and_missing_home() {
    let shell = FakeShell::device();
    let profile = load_profile(&golden_profile_path()).unwrap();
    let mut snap = snapshot(&shell);
    snap.properties
        .insert("ro.build.fingerprint".to_string(), "Other/fp".to_string());
    assert!(build_plan(&profile, &snap).is_err());

    let mut snap = snapshot(&shell);
    snap.current_home = None;
    assert!(build_plan(&profile, &snap).is_err());
    let mut snap = snapshot(&shell);
    snap.home_packages.clear();
    assert!(build_plan(&profile, &snap).is_err());

    for source in ["accessibility", "device policy", "activity services"] {
        let shell = FakeShell::device();
        {
            let mut state = shell.state.borrow_mut();
            match source {
                "accessibility" => state.incomplete_accessibility_discovery = true,
                "device policy" => state.incomplete_device_policy_discovery = true,
                "activity services" => state.incomplete_activity_services_discovery = true,
                _ => unreachable!(),
            }
        }
        let error = build_plan(&profile, &snapshot(&shell)).unwrap_err();
        assert!(
            error.message.contains("активные системные роли"),
            "incomplete {source} discovery must fail closed"
        );
    }
}

#[test]
fn apply_wrong_token_changes_nothing_and_creates_no_backup() {
    let data = TempData::new("wrong-token");
    let shell = FakeShell::device();
    let p = plan(&shell);
    let mut events = Vec::new();
    let error = apply_plan(&shell, &p, data.path(), Some("BADTOKEN"), &mut |e| {
        events.push(e)
    })
    .unwrap_err();
    assert!(error.message.contains("token"));
    assert_eq!(shell.state.borrow().mutating_shell_calls, 0);
    assert!(list_backups(data.path()).is_empty());
    assert!(events.is_empty());
}

#[test]
fn scan_backups_keeps_valid_entries_and_reports_corrupt_manifests() {
    let data = TempData::new("backup-scan");
    let shell = FakeShell::device();
    let p = plan(&shell);
    create_backup(data.path(), &p.profile, &p.snapshot, &p.facts).unwrap();

    let corrupt = data
        .path()
        .join(device_key(SERIAL, FINGERPRINT))
        .join("backups")
        .join("corrupt");
    fs::create_dir_all(&corrupt).unwrap();
    fs::write(corrupt.join("manifest.json"), "{not json").unwrap();

    let scan = scan_backups(data.path());
    assert_eq!(scan.backups.len(), 1);
    assert_eq!(scan.issues.len(), 1);
    assert!(scan.issues[0].path.ends_with("manifest.json"));
}

#[test]
fn apply_rejects_stale_package_state_before_backup_or_mutation() {
    let data = TempData::new("stale-package");
    let shell = FakeShell::device();
    let p = plan(&shell);
    {
        let mut state = shell.state.borrow_mut();
        let package = state.packages.get_mut("com.example.ads").unwrap();
        package.1 = false;
        package.2 = true;
    }

    let error = apply_plan(&shell, &p, data.path(), Some(&p.token), &mut |_| {}).unwrap_err();
    assert!(error.message.contains("Состояние устройства изменилось"));
    assert_eq!(shell.state.borrow().mutating_shell_calls, 0);
    assert!(list_backups(data.path()).is_empty());
}

#[test]
fn apply_rejects_stale_home_state_before_backup_or_mutation() {
    let data = TempData::new("stale-home");
    let shell = FakeShell::device();
    let p = plan(&shell);
    shell.state.borrow_mut().current_home = "com.android.settings".to_string();
    assert_ne!(p.token, plan(&shell).token);

    let error = apply_plan(&shell, &p, data.path(), Some(&p.token), &mut |_| {}).unwrap_err();
    assert!(error.message.contains("Состояние устройства изменилось"));
    assert_eq!(shell.state.borrow().mutating_shell_calls, 0);
    assert!(list_backups(data.path()).is_empty());
}

#[test]
fn apply_success_writes_manifest_after_each_package_and_is_restorable() {
    let data = TempData::new("apply");
    let shell = FakeShell::device();
    let p = plan(&shell);
    let mut events = Vec::new();
    let backup = apply_plan(&shell, &p, data.path(), Some(&p.token), &mut |e| {
        events.push(e)
    })
    .unwrap();
    assert!(events.contains(&ApplyEvent::Completed {
        backup_dir: backup.display().to_string()
    }));
    let manifest = load_backup_manifest(&backup.join("manifest.json")).unwrap();
    assert_eq!(manifest.kind, "smartbox-q2-backup");
    assert_eq!(manifest.serial, SERIAL);
    assert_eq!(manifest.fingerprint, FINGERPRINT);
    assert_eq!(
        manifest.profile_hash,
        golden()["profile"]["hash"].as_str().unwrap()
    );
    assert_eq!(
        manifest.current_home_package.as_deref(),
        Some("com.smartbox.home")
    );
    assert!(manifest
        .packages
        .iter()
        .all(|e| e.original_enabled && e.changed));
    let state = shell.state.borrow();
    assert!(!state.packages["com.example.ads"].1 && state.packages["com.example.ads"].2);
    assert!(!state.packages["com.example.store"].1 && state.packages["com.example.store"].2);
    assert_eq!(state.packages["com.smartbox.home"].1, true);
}

#[test]
fn apply_journals_intent_and_restore_recovers_after_interruption() {
    let data = TempData::new("apply-journal");
    let shell = FakeShell::device();
    shell
        .state
        .borrow_mut()
        .panic_after_disable
        .insert("com.example.ads".to_string());
    let p = plan(&shell);

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = apply_plan(&shell, &p, data.path(), Some(&p.token), &mut |_| {});
    }));
    assert!(result.is_err());

    let backup = list_backups(data.path()).remove(0);
    let manifest = load_backup_manifest(&backup.path.join("manifest.json")).unwrap();
    assert!(manifest.packages[0].changed);
    assert!(!manifest.packages[1].changed);
    {
        let state = shell.state.borrow();
        assert!(!state.packages["com.example.ads"].1);
    }
    let recovery = preview_restore(SERIAL, &backup.path).unwrap().unwrap();
    assert_eq!(recovery.changed_entries, vec![0]);
    execute_restore(&shell, SERIAL, recovery, &mut |_| {}).unwrap();
    let state = shell.state.borrow();
    assert!(state.packages["com.example.ads"].1);
    assert!(preview_restore(SERIAL, &backup.path).unwrap().is_none());
}

#[test]
fn restore_retry_is_safe_after_interruption_between_enable_and_journal_write() {
    let data = TempData::new("restore-interruption");
    let shell = FakeShell::device();
    let p = plan(&shell);
    let backup = apply_plan(&shell, &p, data.path(), Some(&p.token), &mut |_| {}).unwrap();
    shell
        .state
        .borrow_mut()
        .panic_after_enable
        .insert("com.example.ads".to_string());
    let preview = preview_restore(SERIAL, &backup).unwrap().unwrap();

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = execute_restore(&shell, SERIAL, preview, &mut |_| {});
    }));
    assert!(result.is_err());
    {
        let manifest = load_backup_manifest(&backup.join("manifest.json")).unwrap();
        assert!(manifest.packages.iter().all(|entry| entry.changed));
        let state = shell.state.borrow();
        assert!(state.packages["com.example.ads"].1);
        assert!(state.packages["com.example.store"].2);
    }

    shell
        .state
        .borrow_mut()
        .panic_after_enable
        .remove("com.example.ads");
    let retry = preview_restore(SERIAL, &backup).unwrap().unwrap();
    execute_restore(&shell, SERIAL, retry, &mut |_| {}).unwrap();
    assert!(preview_restore(SERIAL, &backup).unwrap().is_none());
    let manifest = load_backup_manifest(&backup.join("manifest.json")).unwrap();
    assert!(manifest.packages.iter().all(|entry| !entry.changed));
}

#[test]
fn apply_rolls_back_changed_packages_on_failure() {
    let data = TempData::new("rollback");
    let shell = FakeShell::device();
    shell
        .state
        .borrow_mut()
        .fail_disable
        .insert("com.example.store".to_string());
    let p = plan(&shell);
    let error = apply_plan(&shell, &p, data.path(), Some(&p.token), &mut |_| {}).unwrap_err();
    assert!(error.message.contains("откат"));
    {
        let state = shell.state.borrow();
        assert!(
            state.packages["com.example.ads"].1,
            "первый пакет возвращён"
        );
        assert!(!state.packages["com.example.ads"].2);
    }
    let backup = &list_backups(data.path())[0];
    let manifest = load_backup_manifest(&backup.path.join("manifest.json")).unwrap();
    assert!(manifest.packages.iter().all(|e| !e.changed));
    assert!(preview_restore(SERIAL, &backup.path).unwrap().is_none());
}

#[test]
fn apply_health_check_failure_rolls_back() {
    let data = TempData::new("health");
    let shell = FakeShell::device();
    // disable-user возвращает 0, но пакет остаётся включённым: health check обязан откатить.
    shell
        .state
        .borrow_mut()
        .ignore_disable
        .insert("com.example.ads".to_string());
    let p = plan(&shell);
    let error = apply_plan(&shell, &p, data.path(), Some(&p.token), &mut |_| {}).unwrap_err();
    assert!(error.message.contains("health check"));
    let backup = &list_backups(data.path())[0];
    let manifest = load_backup_manifest(&backup.path.join("manifest.json")).unwrap();
    assert!(manifest.packages.iter().all(|e| !e.changed));
}

#[test]
fn apply_rollback_failure_keeps_changed_flag_and_reports_package() {
    let data = TempData::new("rollback-fail");
    let shell = FakeShell::device();
    {
        let mut state = shell.state.borrow_mut();
        state.fail_disable.insert("com.example.store".to_string());
        state.fail_enable.insert("com.example.ads".to_string());
    }
    let p = plan(&shell);
    let error = apply_plan(&shell, &p, data.path(), Some(&p.token), &mut |_| {}).unwrap_err();
    assert!(error.message.contains("com.example.ads"));
    let backup = &list_backups(data.path())[0];
    let manifest = load_backup_manifest(&backup.path.join("manifest.json")).unwrap();
    assert!(
        manifest.packages[0].changed,
        "неоткаченный пакет остаётся changed"
    );
    assert!(!manifest.packages[1].changed);
    let preview = preview_restore(SERIAL, &backup.path).unwrap().unwrap();
    assert_eq!(preview.changed_entries, vec![0]);
}

#[test]
fn restore_partial_then_retry_continues_from_remaining() {
    let data = TempData::new("restore");
    let shell = FakeShell::device();
    let p = plan(&shell);
    let backup = apply_plan(&shell, &p, data.path(), Some(&p.token), &mut |_| {}).unwrap();
    let preview = preview_restore(SERIAL, &backup).unwrap().unwrap();
    assert_eq!(preview.changed_entries.len(), 2);
    assert_eq!(
        preview.token,
        verification_token(SERIAL, golden()["profile"]["hash"].as_str().unwrap(), 2)
    );
    shell
        .state
        .borrow_mut()
        .fail_enable
        .insert("com.example.store".to_string());
    let error = execute_restore(&shell, SERIAL, preview, &mut |_| {}).unwrap_err();
    assert!(error.message.contains("com.example.store"));
    {
        let state = shell.state.borrow();
        assert!(state.packages["com.example.ads"].1);
        assert!(
            state.packages["com.example.store"].2,
            "второй остался отключён"
        );
    }
    let manifest = load_backup_manifest(&backup.join("manifest.json")).unwrap();
    assert!(!manifest.packages[0].changed);
    assert!(manifest.packages[1].changed);

    shell
        .state
        .borrow_mut()
        .fail_enable
        .remove("com.example.store");
    let retry = preview_restore(SERIAL, &backup).unwrap().unwrap();
    assert_eq!(retry.changed_entries, vec![1]);
    assert_eq!(
        retry.token,
        golden()["profile"]["restoreTokenCount1"].as_str().unwrap()
    );
    execute_restore(&shell, SERIAL, retry, &mut |_| {}).unwrap();
    assert!(preview_restore(SERIAL, &backup).unwrap().is_none());
    let manifest = load_backup_manifest(&backup.join("manifest.json")).unwrap();
    assert!(manifest.packages.iter().all(|e| !e.changed));
    assert!(manifest.packages.iter().all(|e| e.original_enabled));
}

#[test]
fn restore_rejects_foreign_fingerprint() {
    let data = TempData::new("foreign");
    let shell = FakeShell::device();
    let p = plan(&shell);
    let backup = apply_plan(&shell, &p, data.path(), Some(&p.token), &mut |_| {}).unwrap();
    let preview = preview_restore(SERIAL, &backup).unwrap().unwrap();
    shell.state.borrow_mut().fingerprint = "Other/fp".to_string();
    let error = execute_restore(&shell, SERIAL, preview, &mut |_| {}).unwrap_err();
    assert!(error.message.contains("другому устройству"));
}

#[test]
fn generated_profile_is_valid_and_bound_to_device() {
    let shell = FakeShell::device();
    let snap = snapshot(&shell);
    let raw =
        build_user_profile(&snap, &["com.example.ads".to_string()], Some("ui-profile")).unwrap();
    let profile = smartbox_q2_core::profile::parse_profile(raw).unwrap();
    validate_constraints(&profile, &snap).unwrap();
    assert_eq!(profile.packages[0].package, "com.example.ads");
    assert!(build_user_profile(&snap, &[], None).is_err());
    assert!(build_user_profile(
        &snap,
        &["com.example.ads".to_string(), "com.example.ads".to_string()],
        None
    )
    .is_err());
}
