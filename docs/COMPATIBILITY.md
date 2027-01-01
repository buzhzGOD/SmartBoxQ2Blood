# Совместимость: Blood CLI, Rust core и SmartBoxQ2Tools

Blood CLI `smartbox-q2` реализует ту же спецификацию, что Rust-ядро `smartbox-q2-core` (эталон), и операционно совместим с `q2-cleaner` из SmartBoxQ2Tools. Общие golden-векторы — в `shared/golden/contract.json` и `shared/golden/profile.json`; они проверяются в Rust-тестах (`launcher/core/tests/contract.rs`) и в Blood-тестах (`cli/src/crypto.blood` и др.).

## Команды и аргументы

| Команда | Назначение | Параметры |
| --- | --- | --- |
| `doctor` | Проверка ADB и устройства, версия ADB | `--adb-path` (глобальный `--data-root`) |
| `devices` | Список подключённых устройств | `--adb-path` |
| `diagnose` | Снимок устройства, сохранение диагностики | `--adb-path`, `--serial`, `--data-root` |
| `profile-validate` | Строгая проверка профиля v1 | позиционный `PROFILE` или `--profile` |
| `plan` | План изменений и verification token (dry-run) | `--adb-path`, `--serial`, `--profile` |
| `apply` | Отключение пакетов; без `--apply` — dry-run | `--adb-path`, `--serial`, `--profile`, `--data-root`, `--apply`, `--token` |
| `restore` | Восстановление из бэкапа; без `--apply` — dry-run | `--adb-path`, `--serial`, `--backup`, `--apply`, `--token` |
| `install-launcher` | Установка APK лаунчера; без `--apply` — dry-run | `--adb-path`, `--serial`, `--apk`, `--apply` |
| `open-home-selector` | Открытие системного выбора Home | `--adb-path`, `--serial` |

Общие правила:

- Глобальные параметры: `--adb-path <path>` (явный путь к adb; иначе поиск в `PATH`: `adb`, `adb.exe`), `--data-root <dir>` (корень данных; по умолчанию текущий каталог). Поддерживаются формы `--flag value` и `--flag=value`.
- Успех и dry-run — код выхода `0`; любая ошибка — `2`. Сообщения об ошибках печатаются в stderr как `ОШИБКА: <текст>`.
- `--version` печатает `smartbox-q2 0.2.0`, `--help` — справку, без команды — ошибка с кодом `2`.
- `--serial` обязателен для команд устройства, кроме `devices` и `doctor`; недопустимый для команды флаг — ошибка с кодом `2`.
- Для `plan`/`apply`/`restore` сообщения и тексты ошибок совпадают с Rust-эталоном (включая health-check, откат и restore-ошибки с перечислением восстановленных и оставшихся пакетов).

## Профиль v1

Строгая схема (лишние поля запрещены на всех уровнях, дубликаты и неверные типы отклоняются) — `shared/schemas/profile.schema.json`:

- Обязательные поля: `schemaVersion` (=1), `profileId` (непустая строка), `targetConstraints` (объект, ≥1 поле), `operation` (только `"disable-user"`), `userId` (только `0`), `packages` (массив, ≥1 элемент).
- Необязательные: `name`, `description` (строки).
- `targetConstraints`: только `fingerprint` (непустая строка), `apiLevel` (строка или целое), `manufacturer`, `model` (строки).
- `packages[]`: объекты строго из `package`, `rationale`, `riskLevel`; `package` соответствует `^[A-Za-z][A-Za-z0-9_]*(?:\.[A-Za-z][A-Za-z0-9_]*)+$`; `rationale` — непустая строка; `riskLevel` — `low` или `medium`.
- Политика: запрещённые цели (защищённые системные пакеты и т. п.) отклоняются `assert_safe_target`; пакет, уже отключённый или в неизвестном состоянии, отклоняется сообщением `<pkg>: пакет уже отключён или имеет неизвестное состояние`; несовпадение constraints — `Профиль не подходит этому устройству: <поля через запятую>`.
- Порядок полей и форматирование исходного JSON на `profileHash` не влияют: хэш считается по каноническому JSON.

## Канонический JSON, SHA-256, токены

- Канонический JSON: ключи объектов сортируются лексикографически (UTF-8, как в `serde_json`/BTreeMap), без пробелов, строки экранируются стандартно (RFC 8259, не-ASCII — как UTF-8, без `\u`-экранирования), числа — в исходном текстовом представлении.
- `profileHash = SHA-256(canonicalJson(profile))` в hex (нижний регистр).
- `deviceKey = первые 16 hex SHA-256(serial + 0x00 + fingerprint)`.
- `verification_token(serial, profileHash, count) = первые 12 hex SHA-256(serial + 0x00 + profileHash + 0x00 + decimal(count))` в верхнем регистре. Для `apply` `count` = число пакетов плана; для `restore` `count` = число записей с `changed=true` в `manifest.json`.
- Golden: `deviceKey("Q2GOLDEN0001", "SmartBox/q2/q2:10/Q2.2026/1:user/release-keys") = 5549cf81e5cbf70f`; `profileHash(golden profile) = e4d93bccc97bc77832790798c57eda4aa8926e21d19d72674b882ea4c676e59d`; snapshot-bound apply token для golden-состояния `E031AB1C86DD`; `restore token (1 changed) = 7BAE0C75AAA0` (после apply двух пакетов restore token `30FE972F01FD`).
- Перед построением плана snapshot проверяет accessibility-настройки, активные device-admin и VPN-службы. На Android-вариантах с нераспознанным/недоступным выводом роль-снимок помечается неполным и операции блокируются до проверки совместимости.
- Role-output fixtures покрывают анонимизированные фрагменты Q2 на API 25 и контрактные фрагменты API 29/API 34, сверенные с AOSP: [DevicePolicyManagerService Android 10](https://github.com/aosp-mirror/platform_frameworks_base/blob/android-10.0.0_r1/services/devicepolicy/java/com/android/server/devicepolicy/DevicePolicyManagerService.java), [ActiveServices Android 10](https://github.com/aosp-mirror/platform_frameworks_base/blob/android-10.0.0_r1/services/core/java/com/android/server/am/ActiveServices.java), [ServiceRecord Android 10](https://github.com/aosp-mirror/platform_frameworks_base/blob/android-10.0.0_r1/services/core/java/com/android/server/am/ServiceRecord.java), [DevicePolicyData Android 14](https://github.com/aosp-mirror/platform_frameworks_base/blob/android-14.0.0_r1/services/devicepolicy/java/com/android/server/devicepolicy/DevicePolicyData.java), [ActiveServices Android 14](https://github.com/aosp-mirror/platform_frameworks_base/blob/android-14.0.0_r1/services/core/java/com/android/server/am/ActiveServices.java) и [ServiceRecord Android 14](https://github.com/aosp-mirror/platform_frameworks_base/blob/android-14.0.0_r1/services/core/java/com/android/server/am/ServiceRecord.java). Исходники подтверждают заголовки `Enabled Device Admins` и `ACTIVITY MANAGER SERVICES`, а также поля `packageName` и VPN `permission`. API 29/34 fixtures — источник-верифицированные фрагменты, не снятые дословно с устройства. Read-only `diagnose` runtime-проверка прошла на Q2/API 25 и Google APIs x86_64 эмуляторах API 29/34: во всех случаях обнаружение ролей полное, на чистых эмуляторах активных device-admin/VPN нет. Образы эмуляторов стандартные, не Android TV OS; специфичный для TV образ/устройство на API 29/34 не проверялись. Альтернативные `ComponentInfo`/`packageName` формы покрыты отдельно, нераспознанные источники остаются fail-closed.
- Канонический пример из контракта: `{"a":1,"b":"привет"}` → SHA-256 `7455f6733f88b6e429c7139d381d01e747675f301db77b35b7eb520257e45202`.

## Диагностика

Файл `device-data/<device-key>/diagnostics/<UTC-метка>.json` (метка `YYYYMMDDTHHMMSSZ`), поля:

- `schemaVersion: 1`, `kind: "smartbox-q2-diagnostic"`, `createdAt` (UTC ISO-8601), `adbVersion` (строка версии ADB; в лаунчере — `on-device-shizuku`), `serial`.
- `device`: объект свойств: `ro.build.version.release`, `ro.build.version.sdk`, `ro.build.fingerprint`, `ro.product.manufacturer`, `ro.product.model`, `ro.product.device`, `ro.board.platform`, `ro.product.cpu.abi`.
- `packages`: объект `<package>` → `{ "apkPath": string|null, "enabled": bool, "disabled": bool }` для всех пакетов пользователя 0 (включая системные).
- `currentHomePackage`: строка или `null`; `homePackages`: массив пакетов Home; `activeImePackage`: строка или `null`.
- Канонический JSON и SHA-256 — как выше.

## Бэкап v1

Каталог `device-data/<device-key>/backups/<UTC-метка>/manifest.json` (pretty-JSON, 2 пробела; ключи пишутся в фиксированном порядке Rust-эталона):

```json
{
  "schemaVersion": 1,
  "kind": "smartbox-q2-backup",
  "createdAt": "20261231T103442Z",
  "serial": "Q2GOLDEN0001",
  "fingerprint": "SmartBox/q2/q2:10/Q2.2026/1:user/release-keys",
  "profileHash": "<64 hex>",
  "currentHomePackage": "com.android.launcher3",
  "packages": [
    { "package": "com.example.ads", "originalEnabled": true, "changed": false }
  ]
}
```

- При чтении лишние и отсутствующие поля отклоняются; `schemaVersion` = 1, `kind` = `smartbox-q2-backup`, `createdAt`/`serial`/`fingerprint`/`profileHash` — непустые строки, `currentHomePackage` — строка или `null`, `packages` — массив объектов строго из `package`, `originalEnabled`, `changed`.
- `apply` создаёт бэкап до изменений, после каждого пакета ставит `changed=true` и перезаписывает манифест; при ошибке откатывает изменённые пакеты (`pm enable --user 0`) и сбрасывает `changed=false` только для успешно откаченных.
- `restore` проверяет принадлежность бэкапа устройству (`serial` и `fingerprint` снимка), включает только `changed=true`, после каждого пакета перезаписывает манифест с `changed=false`; при провале health-check сообщение перечисляет подтверждённо восстановленные и оставшиеся пакеты.

## Правило serial

В лаунчере (on-device) serial: `getprop ro.serialno`, иначе `android-<secure android_id>`, иначе `on-device`. В CLI serial берётся из `--serial` и проверяется по списку `adb devices`.

## Общая папка с ПК

`.../files/q2/` (внешний app-specific каталог лаунчера, запасной — внутренний):

- `profiles/` — профили v1 (из ПК и созданные в лаунчере);
- `device-data/<device-key>/diagnostics/` — диагностика;
- `device-data/<device-key>/backups/<UTC-метка>/manifest.json` — бэкапы.

Импортированные профили в лаунчере только проверяются и применяются; новые создаются из выбранных пакетов и текущих constraints. Файлы переносятся между ПК и приставкой через `adb pull`/`adb push` или облачную папку.

## Отличия от SmartBoxQ2Tools

- CLI переписан на Blood 0.0.28; команды, коды выхода, форматы, токены и сообщения сохранены.
- Добавлен `--data-root` для CLI; формат данных тот же.
- Лаунчер получил «Q2 Сервис» (Shizuku), общую папку `q2/` и функции из плана; Rust-ядро осталось источником спецификации.
