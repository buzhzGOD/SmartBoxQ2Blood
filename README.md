# SmartBoxQ2Blood

Переосмысленный репозиторий для Smart Box Q2 (SmartQ2): CLI `smartbox-q2` на языке [Blood](https://blood-lang.org) 0.0.28 и ускоренный нативный лаунчер Q2 Home на Rust с встроенным сервисом **«Q2 Сервис»** — диагностика, проверка профилей, планирование, обратимое отключение пакетов и восстановление прямо на приставке через Shizuku.

Репозиторий объединяет лучшие наработки SmartBoxQ2Tools и полезные идеи аналогов (UAD-ng, Canta, App Manager, Projectivy/FLauncher/LTvLauncher/Q Launcher, tv-cleaner/android-tv-debloat) без копирования GPL-кода. Репозиторий: `https://github.com/buzhzGOD/SmartBoxQ2Blood`, лицензия MIT.

## Состав

| Путь | Что это |
| --- | --- |
| `cli/` | Blood CLI `smartbox-q2`: все 9 команд, строгий разбор аргументов, коды выхода `0`/`2`, ошибки в stderr в формате `ОШИБКА: <текст>`. |
| `launcher/core/` | Чистый Rust `smartbox-q2-core`: эталон спецификации (разбор/проверка профилей, политика, канонический JSON, SHA-256, `device_key`, `verification_token`, снимок, план, apply с health-check и откатом, restore, диагностика). |
| `launcher/` | Q2 Home: Rust/eframe/egui_glow, Android API через JNI, фоновый каталог приложений, ленивые иконки, «Q2 Сервис». |
| `launcher/android/` | Тонкий Gradle-хост `local.smartboxq2.launcher` (minSdk 23, targetSdk 35, версия 0.3.0): NativeActivity, `ShizukuProvider`, Java-мост `ShizukuBridge`. |
| `profiles/`, `shared/` | Примеры профилей, JSON-схема v1, golden-данные (профиль + контракт). |
| `vendor/` | Vendored eframe/egui_glow/winit с правками для Mali-400/GLES2 и Android suspend (MIT, из SmartBoxQ2Tools). |
| `docs/` | [Архитектура](docs/ARCHITECTURE.md), [Shizuku на Q2](docs/SHIZUKU_RU.md), [справочник по сборке](docs/SETUP_REFERENCE_RU.md), [совместимость](docs/COMPATIBILITY.md). |
| `.github/workflows/ci.yml` | CI: Rust core/host тесты, проверка Android-таргетов, сборка APK с обеими ABI, Blood `check`/`test`/`build`. |

CLI и лаунчер работают с одной и той же моделью данных, поэтому профиль или бэкап, созданный на ПК через CLI, применим в «Q2 Сервисе» и наоборот.

## CLI `smartbox-q2` (Blood)

Команды: `doctor`, `devices`, `diagnose`, `profile-validate`, `plan`, `apply`, `restore`, `install-launcher`, `open-home-selector`. Глобальные параметры: `--adb-path <path>`, `--data-root <dir>`; для команд устройства — `--serial <serial>`, для профиля — `--profile <file>`, для бэкапа — `--backup <dir>`, для установки — `--apk <file>` и `--apply`.

- Успех (включая dry-run без `--apply`) — код выхода `0`, ошибка — `2`.
- `plan`/`apply` печатают план и `Verification token: <12 hex>`; изменения выполняются только с `--apply --token <token>`.
- `apply` заново считывает состояние устройства и валидирует профиль непосредственно перед изменениями, затем делает бэкап, отключает пакеты через `pm disable-user --user 0 <pkg>`, после каждого шага переснимает снимок и при провале health-check (пакет остался включён, сменился Home, пропали Home-приложения) автоматически откатывает уже изменённые пакеты. Лаунчер дополнительно сравнивает свежий снимок со снимком из показанного плана.
- `restore` печатает список подлежащих восстановлению пакетов (`Будут восстановлены: ...`) и token; с `--apply --token` включает только пакеты с `changed=true` в `manifest.json`, после каждого пакета проверяет здоровье и сбрасывает `changed` в `false`.
- `diagnose` сохраняет `diagnostics/<UTC>.json` в `device-data/<device-key>/` и печатает сводку: `Android: <release> (API <sdk>)`, `Устройство: <manufacturer> <model>`, `Home: <pkg>; candidates: ...`.
- `install-launcher` проверяет, что файл — APK (ZIP с `AndroidManifest.xml` и `classes.dex`), и ставит его через `adb install -r`; без `--apply` — только dry-run.

Сборка (Linux; на Windows нужен Clang/LLVM в `PATH`):

```sh
curl -fsSL https://blood-lang.org/install.sh | sh
export PATH="$HOME/.blood/bin:$PATH"
cd cli
blood check
blood test
blood build
./smartbox_q2 --version
```

`blood build` кладёт бинарник `smartbox_q2` (имя пакета из `package.blood`). Переименуйте в `smartbox-q2` или вызывайте `smartbox_q2`. Проверить на реальном устройстве:

```sh
./smartbox_q2 doctor
./smartbox_q2 devices
./smartbox_q2 plan --serial <SERIAL> --profile ../profiles/templates/q2-profile.template.json
./smartbox_q2 apply --serial <SERIAL> --profile ../profiles/templates/q2-profile.template.json --apply --token <TOKEN>
./smartbox_q2 restore --serial <SERIAL> --backup <BACKUP_DIR> --apply --token <TOKEN>
```

Шаблон профиля — `profiles/templates/q2-profile.template.json`, golden-профиль и контракт — в `shared/golden/`.

## Q2 Home и «Q2 Сервис»

Q2 Home — нативный Rust-лаунчер для приставки (arm64-v8a и armeabi-v7a, OpenGL ES 2.0). Что внутри:

- **«Q2 Сервис»** — плитка на главном экране и пункт Back-меню. На первом экране — очистка и восстановление с числами доступных пакетов, а технический обзор подключения доступен отдельно. Обзор показывает полноту проверки активных системных ролей; при неполной проверке очистка и планирование профилей заблокированы. Выбор приложений сразу сохраняется как профиль и строит план: пользователь проверяет его и подтверждает отдельным действием, автоматического применения нет. Перед отключением в прокручиваемом подтверждении показан полный список пакетов с именем приложения, package ID, причиной и риском; перед восстановлением — полный список пакетов из бэкапа. Бэкап другой прошивки не предлагается к подтверждению, ошибки чтения бэкапов показываются в списке. Подтверждение требует token («Подтвердить <token>»).
- **Шизуку-режим**: при выдаче доступа Shizuku (`moe.shizuku.privileged.api`) лаунчер выполняет `pm disable-user`/`pm enable` через `IShizukuService.newProcess(cmd, null, null)` из Java-моста `ShizukuBridge` (Shizuku API 13.1.5). Без Shizuku «Q2 Сервис» работает в read-only режиме: диагностика и проверка профилей доступны, изменения — нет.
- **Общая папка с ПК**: `.../files/q2/` (внешний app-specific каталог, запасной — внутренний) с `profiles/` и `device-data/<device-key>/diagnostics|backups`. Профили из ПК проверяются и применяются; новые профили создаются в лаунчере из выбранных пакетов и привязываются к точному fingerprint устройства. В списке очистки показываются имена приложений, если Android их предоставляет; ручной выбор явно помечен средним риском, пока совместимость пакетов с прошивкой не подтверждена каталогом модели.
- **Полезные функции**: «Недавние» (до 8), локальное скрытие приложений, контекстное меню по долгому OK/Menu (Открыть, Избранное, Скрыть, О приложении, Настройки; для плитки Settings — быстрые переходы Wi-Fi/Приложения/Экран), дата и день недели, настройки в SharedPreferences, Back-меню (Q2 Сервис, Использовать как Home, Настройки Android, Скрыть/Показать скрытые, Сбросить избранное, Перезагрузить приставку через безопасный диалог → настройки).
- **Производительность**: фоновый каталог приложений и ленивые иконки видимых плиток, декодирование в прямой RGBA-буфер (`Bitmap.copyPixelsToBuffer`), LRU-кеш до 64 текстур, индексация плиток без клонов, событийная отрисовка (`request_repaint()` только при изменениях), опрос Shizuku ~0.9 с и только на экране сервиса вне granted.

Пошаговая установка и выдача Shizuku — в [docs/SHIZUKU_RU.md](docs/SHIZUKU_RU.md).

## Сборка лаунчера

Нужны Rust stable, Android SDK (platforms;android-35, build-tools;35.0.0), NDK 27.2.12479018, JDK 17, Gradle 8.9, `cargo-ndk`.

```sh
cargo ndk -t arm64-v8a -t armeabi-v7a \
  -o launcher/android/app/src/main/jniLibs \
  build --release -p smartbox-q2-launcher
gradle --no-daemon -p launcher/android assembleDebug
```

APK появится в `launcher/android/app/build/outputs/apk/debug/app-debug.apk` (обе ABI `libmain.so` внутри). Готовый APK из CI — артефакт `SmartBoxQ2Home-debug` (файл `SmartBoxQ2Home-debug.apk` + `.sha256`).

Тесты и проверки:

```sh
cargo fmt --all -- --check
cargo clippy -p smartbox-q2-core -- -D warnings
cargo test -p smartbox-q2-core -p smartbox-q2-launcher
```

## Проверка Blood CLI без устройства

`cli/tests/fake-adb.sh` — POSIX-эмулятор adb (устройство `Q2GOLDEN0001`: Android 10/API 29, SmartBox Q2, `com.example.ads`, `com.example.store`, `com.android.settings`, `com.example.home`). `cli/tests/e2e.ps1` запускается под PowerShell 7 на POSIX-системах и включён в CI; он требует пустой отдельный `WorkDir` и не удаляет переданное содержимое.

Golden-значения (`shared/golden/`): `deviceKey = 5549cf81e5cbf70f`, `profileHash = e4d93bccc97bc77832790798c57eda4aa8926e21d19d72674b882ea4c676e59d`, snapshot-bound apply token для golden-состояния `E031AB1C86DD`, restore token после apply двух пакетов `30FE972F01FD`.


## Лицензия

MIT, см. [LICENSE](LICENSE). Vendored-компоненты сохраняют свои лицензии (MIT); GPL-код не используется.
