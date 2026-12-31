use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use smartbox_q2_core::error::{Q2Error, Result};
use smartbox_q2_core::model::{ApplyEvent, CommandResult, Shell};
use smartbox_q2_core::profile::{build_user_profile, load_profile, validate_constraints};
use smartbox_q2_core::snapshot::package_rows;
use smartbox_q2_core::storage::{canonical_json, device_key, digest, verification_token};
use smartbox_q2_core::workflow::{
    apply_plan, build_plan, execute_restore, list_backups, load_backup_manifest, preview_restore,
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
        smartbox_q2_core::workflow::plan_token(SERIAL, &profile, 2),
        golden["profile"]["applyTokenCount2"].as_str().unwrap()
    );
    assert_eq!(
        verification_token(SERIAL, golden["profile"]["hash"].as_str().unwrap(), 1),
        golden["profile"]["restoreTokenCount1"].as_str().unwrap()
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
            enabled: true,
        };
        assert!(
            smartbox_q2_core::policy::assert_safe_target(&fact).is_err(),
            "{protected} должен быть защищён"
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
