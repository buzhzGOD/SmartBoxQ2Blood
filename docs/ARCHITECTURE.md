# Архитектура SmartBoxQ2Blood

## Состав

| Путь | Назначение |
| --- | --- |
| `cli/` | Blood 0.0.28 CLI `smartbox-q2`: те же 9 команд, форматы, токены и коды выхода `0`/`2`. |
| `launcher/core/` | Чистый Rust `smartbox-q2-core`: снимок устройства, профили, политика, план, apply с бэкапом/health-check/откатом, restore, диагностика. Используется лаунчером на устройстве и как эталон для CLI. |
| `launcher/` | Q2 Home: Rust/eframe/egui_glow, тонкий Gradle-хост и Java-мост `ShizukuBridge`. |
| `launcher/android/` | Gradle-проект (`local.smartboxq2.launcher`, minSdk 23, targetSdk 35): NativeActivity, ShizukuProvider, jniLibs обеих ABI. |
| `profiles/`, `shared/` | Шаблон профиля, JSON-схема v1, golden-векторы (профиль + независимый Node-оракул). |
| `vendor/` | Патчи eframe/egui_glow/winit для Mali-400/GLES2 и Android suspend (из SmartBoxQ2Tools, MIT). |
| `docs/` | Shizuku, совместимость, архитектура, справочная инструкция. |

## Поток данных

```
ПК (ADB)                         Q2 Home (Android)
smartbox-q2 (Blood)              Rust UI (egui) ── JNI ── Android API (PackageManager, Intent, SharedPreferences)
      │                                │
      │                                ├── «Q2 Сервис» worker thread
      │                                │      └── smartbox-q2-core ── Shell trait ── ShizukuShell ── JNI ── ShizukuBridge ── Shizuku binder
      │                                │
      └────────── общая папка q2/ (profiles, device-data: diagnostics/backups) ── Android/data/.../files/q2/
```

Ядро не знает, откуда пришёл shell: CLI передаёт ADB-реализацию, лаунчер — Shizuku. Обе реализации возвращают уже обрезанные stdout/stderr; ошибки с ненулевым кодом при `check=true` становятся `Q2Error(Adb)`.

## Ключевые инварианты

- Канонический JSON и SHA-256 для `profileHash`, `device_key`, `verification_token` — как в Rust-эталоне и golden-векторах.
- `apply_plan` проверяет token до любых изменений, создаёт бэкап v1, после каждого `pm disable-user --user 0` перечитывает состояние и пишет `manifest.json`; при ошибке откатывает уже отключённые пакеты.
- `preview_restore` возвращает `None`, если возвращать нечего; token привязан к числу оставшихся `changed=true`.
- Политика: запрещены Home-пакеты, текущий Home, активная IME, `pm`/`am`/`settings`, Shizuku и сам Q2 Home; операция только `disable-user`, `userId=0`.

## Q2 Home: производительность

- Каталог приложений загружается в фоновом потоке; иконки — лениво, только для реально видимых плиток (проверка `is_rect_visible`), в отдельном потоке через `Bitmap.copyPixelsToBuffer` в прямой RGBA-буфер.
- LRU-кеш текстур ≤ 64; при переполнении вытесняются самые старые невидимые.
- Плитки индексируются без клонирования строк в кадре.
- Отрисовка событийная: нет постоянного таймера 10 с; перерисовка по вводу, смене минуты, тостам, событиям воркера. Опрос статуса Shizuku — раз в ~0.9 с и только на экране сервиса.
- Зажатие OK опрашивается только пока кнопка удерживается.

## Реализация Shizuku

Shizuku SDK 13.1.5 (`dev.rikka.shizuku:api/provider`) подключается в Gradle. Java-мост `ShizukuBridge`:

- `status()` → 0 нет binder / 1 нет разрешения / 2 разрешено;
- `requestPermission()`;
- `exec(String[] cmd, long timeoutMs)` → `"код\nbase64(stdout)\nbase64(stderr)"`, запуск через `IShizukuService.newProcess(cmd, null, null)`, чтение потоков в двух потоках, таймаут с `destroy()` и кодом 124.

Rust вызывает мост через JNI, декодирует base64 и обрезает вывод. `ShizukuShell` реализует `smartbox_q2_core::model::Shell`.
