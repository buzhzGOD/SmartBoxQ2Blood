use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{json, Map, Value};

use crate::error::{Q2Error, Result};
use crate::model::{DeviceSnapshot, PackageFact, Profile, ProfilePackage};
use crate::policy::{is_valid_package_name, PACKAGE_NAME_PATTERN};
use crate::storage::{device_key, read_json, timestamp};

pub const PROFILE_REQUIRED_KEYS: &[&str] = &[
    "schemaVersion",
    "profileId",
    "targetConstraints",
    "operation",
    "userId",
    "packages",
];
pub const PROFILE_ALLOWED_KEYS: &[&str] = &[
    "schemaVersion",
    "profileId",
    "targetConstraints",
    "operation",
    "userId",
    "packages",
    "name",
    "description",
];
pub const PROFILE_CONSTRAINT_KEYS: &[&str] = &["fingerprint", "apiLevel", "manufacturer", "model"];
pub const PROFILE_PACKAGE_KEYS: &[&str] = &["package", "rationale", "riskLevel"];

pub(crate) static PROFILE_HASH_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9a-f]{64}$").expect("корректный regex"));

pub(crate) fn sorted_keys(value: &Map<String, Value>) -> Vec<&str> {
    let mut keys: Vec<&str> = value.keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys
}

pub(crate) fn missing_and_unexpected(
    map: &Map<String, Value>,
    required: &[&str],
    allowed: &[&str],
) -> (Vec<String>, Vec<String>) {
    let missing = required
        .iter()
        .filter(|key| !map.contains_key(**key))
        .map(|key| (*key).to_string())
        .collect();
    let unexpected = sorted_keys(map)
        .into_iter()
        .filter(|key| !allowed.contains(key))
        .map(str::to_string)
        .collect();
    (missing, unexpected)
}

pub(crate) fn non_empty_string(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
}

pub fn load_profile(path: &Path) -> Result<Profile> {
    let raw = read_json(path)?;
    parse_profile(raw)
}

/// Строгая проверка профиля v1; неизвестные поля запрещены на всех уровнях.
pub fn parse_profile(raw: Value) -> Result<Profile> {
    let object = raw
        .as_object()
        .ok_or_else(|| Q2Error::data("Профиль должен быть JSON-объектом"))?;

    let (missing, unexpected) =
        missing_and_unexpected(object, PROFILE_REQUIRED_KEYS, PROFILE_ALLOWED_KEYS);
    if !missing.is_empty() {
        return Err(Q2Error::data(format!(
            "Профиль не содержит обязательные поля: {}",
            missing.join(", ")
        )));
    }
    if !unexpected.is_empty() {
        return Err(Q2Error::data(format!(
            "Профиль содержит неподдерживаемые поля: {}",
            unexpected.join(", ")
        )));
    }
    let valid_header = object.get("schemaVersion") == Some(&json!(1))
        && object.get("operation").and_then(Value::as_str) == Some("disable-user")
        && object.get("userId") == Some(&json!(0));
    if !valid_header {
        return Err(Q2Error::data(
            "MVP принимает только profile schemaVersion=1, operation=disable-user, userId=0",
        ));
    }
    let Some(profile_id) = non_empty_string(object.get("profileId")) else {
        return Err(Q2Error::data("profileId должен быть непустой строкой"));
    };
    for field in ["name", "description"] {
        if let Some(value) = object.get(field) {
            if !value.is_string() {
                return Err(Q2Error::data(format!("{field} должен быть строкой")));
            }
        }
    }

    let Some(constraints_object) = object
        .get("targetConstraints")
        .and_then(Value::as_object)
        .filter(|map| !map.is_empty())
    else {
        return Err(Q2Error::data(
            "targetConstraints должен содержать fingerprint устройства",
        ));
    };
    if non_empty_string(constraints_object.get("fingerprint")).is_none() {
        return Err(Q2Error::data(
            "targetConstraints.fingerprint должен быть непустой строкой",
        ));
    }
    let unsupported: Vec<&str> = sorted_keys(constraints_object)
        .into_iter()
        .filter(|key| !PROFILE_CONSTRAINT_KEYS.contains(key))
        .collect();
    if !unsupported.is_empty() {
        return Err(Q2Error::data(format!(
            "targetConstraints содержит неподдерживаемые поля: {}",
            unsupported.join(", ")
        )));
    }
    let mut constraints = BTreeMap::new();
    for (key, value) in constraints_object {
        let text = if key == "apiLevel" {
            match value {
                Value::String(text) if !text.trim().is_empty() => text.clone(),
                Value::Number(number) if number.is_i64() || number.is_u64() => number.to_string(),
                _ => {
                    return Err(Q2Error::data(format!(
                        "targetConstraints.{key} имеет недопустимое значение"
                    )));
                }
            }
        } else {
            match non_empty_string(Some(value)) {
                Some(text) => text.to_string(),
                None => {
                    return Err(Q2Error::data(format!(
                        "targetConstraints.{key} имеет недопустимое значение"
                    )));
                }
            }
        };
        constraints.insert(key.clone(), text);
    }

    let Some(package_values) = object.get("packages").and_then(Value::as_array) else {
        return Err(Q2Error::data(
            "packages должен быть непустым списком объектов",
        ));
    };
    if package_values.is_empty() || !package_values.iter().all(Value::is_object) {
        return Err(Q2Error::data(
            "packages должен быть непустым списком объектов",
        ));
    }
    let mut names = BTreeSet::new();
    for item in package_values {
        let Some(name) = item.get("package").and_then(Value::as_str) else {
            return Err(Q2Error::data(
                "каждая запись packages должна иметь уникальное корректное поле package",
            ));
        };
        if !PACKAGE_NAME_PATTERN.is_match(name) || !names.insert(name.to_string()) {
            return Err(Q2Error::data(
                "каждая запись packages должна иметь уникальное корректное поле package",
            ));
        }
    }
    let mut packages = Vec::with_capacity(package_values.len());
    for item in package_values {
        let Some(item_object) = item.as_object() else {
            return Err(Q2Error::data("каждая запись packages должна быть объектом"));
        };
        let keys: BTreeSet<&str> = item_object.keys().map(String::as_str).collect();
        let expected: BTreeSet<&str> = PROFILE_PACKAGE_KEYS.iter().copied().collect();
        if keys != expected {
            return Err(Q2Error::data(
                "каждая запись packages должна содержать только package, rationale и riskLevel",
            ));
        }
        let package = item_object["package"]
            .as_str()
            .expect("проверено выше")
            .to_string();
        let Some(rationale) = non_empty_string(item_object.get("rationale")) else {
            return Err(Q2Error::data("rationale должен быть непустым текстом"));
        };
        let Some(risk_level) = item_object
            .get("riskLevel")
            .and_then(Value::as_str)
            .filter(|value| matches!(*value, "low" | "medium"))
        else {
            return Err(Q2Error::data("riskLevel должен быть low или medium"));
        };
        packages.push(ProfilePackage {
            package,
            rationale: rationale.to_string(),
            risk_level: risk_level.to_string(),
        });
    }

    let id = profile_id.to_string();
    Ok(Profile {
        raw,
        id,
        constraints,
        packages,
    })
}

pub fn validate_constraints(profile: &Profile, snapshot: &DeviceSnapshot) -> Result<()> {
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
    let mismatches: Vec<&str> = profile
        .constraints
        .iter()
        .filter_map(|(key, value)| {
            let matches = actual
                .iter()
                .find(|(name, _)| name == key)
                .is_some_and(|(_, actual_value)| actual_value == value);
            (!matches).then_some(key.as_str())
        })
        .collect();
    if !mismatches.is_empty() {
        return Err(Q2Error::policy(format!(
            "Профиль не подходит этому устройству: {}",
            mismatches.join(", ")
        )));
    }
    Ok(())
}

pub fn facts_for_profile(profile: &Profile, snapshot: &DeviceSnapshot) -> Result<Vec<PackageFact>> {
    let mut facts = Vec::with_capacity(profile.packages.len());
    for item in &profile.packages {
        let Some(package) = snapshot.packages.get(&item.package) else {
            return Err(Q2Error::policy(format!(
                "{}: пакет не установлен для пользователя 0",
                item.package
            )));
        };
        facts.push(PackageFact {
            name: item.package.clone(),
            apk_path: package.apk_path.clone(),
            is_home_handler: snapshot.home_packages.contains(&item.package),
            is_current_home: snapshot.current_home.as_deref() == Some(item.package.as_str()),
            is_active_ime: snapshot.active_ime.as_deref() == Some(item.package.as_str()),
            is_active_accessibility_service: snapshot
                .active_accessibility_services
                .contains(&item.package),
            is_active_device_admin: snapshot.active_device_admins.contains(&item.package),
            is_active_vpn_service: snapshot.active_vpn_services.contains(&item.package),
            enabled: package.enabled,
        });
    }
    Ok(facts)
}

/// Профиль, собранный в лаунчере из отмеченных пользователем пакетов.
pub fn build_user_profile(
    snapshot: &DeviceSnapshot,
    selected: &[String],
    profile_id: Option<&str>,
) -> Result<Value> {
    let mut unique = BTreeSet::new();
    let mut packages = Vec::new();
    for name in selected {
        if !is_valid_package_name(name) || !unique.insert(name.as_str()) {
            return Err(Q2Error::data(format!(
                "Недопустимый или повторяющийся пакет: {name}"
            )));
        }
        packages.push(json!({
            "package": name,
            "rationale": "Выбрано пользователем; совместимость не подтверждена каталогом модели",
            "riskLevel": "medium",
        }));
    }
    if packages.is_empty() {
        return Err(Q2Error::data("Не выбрано ни одного пакета"));
    }
    let generated_id = format!(
        "q2-home-{}-{}",
        device_key(&snapshot.serial, snapshot.fingerprint()),
        timestamp().to_lowercase()
    );
    let raw = json!({
        "schemaVersion": 1,
        "profileId": profile_id.filter(|id| !id.trim().is_empty()).unwrap_or(&generated_id),
        "name": format!("Ручной выбор · {} {}", snapshot.manufacturer(), snapshot.model()),
        "description": "Создан на устройстве из выбранных приложений; пакетам назначен средний риск до проверки для этой прошивки",
        "targetConstraints": {
            "fingerprint": snapshot.fingerprint(),
            "apiLevel": snapshot.api_level(),
            "manufacturer": snapshot.manufacturer(),
            "model": snapshot.model(),
        },
        "operation": "disable-user",
        "userId": 0,
        "packages": packages,
    });
    parse_profile(raw.clone())?;
    Ok(raw)
}
