//! Фоновый работник «Q2 Сервис»: все команды Shizuku и файловые операции идут
//! в отдельном потоке, UI только читает снимок состояния и шлёт запросы.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use chrono::Local;
use eframe::egui;
use smartbox_q2_core::model::Shell;
use smartbox_q2_core::model::{
    ApplyEvent, DeviceSnapshot, Plan, Profile, RestoreEvent, RestorePreview,
};
use smartbox_q2_core::snapshot::{package_rows, PackageRow};
use smartbox_q2_core::storage::{device_key, write_json};
use smartbox_q2_core::workflow::{
    apply_plan, build_plan, constraint_mismatches, diagnose, execute_restore, preview_restore,
    scan_backups,
};
use smartbox_q2_core::{profile as core_profile, ErrorKind, Q2Error};

use crate::android_api::AndroidApi;
use crate::shell::ShizukuShell;

const LOG_LIMIT: usize = 300;
const ADB_VERSION: &str = "on-device-shizuku";

#[derive(Clone, Debug)]
pub struct DeviceView {
    pub serial: String,
    pub device_key: String,
    pub model: String,
    pub manufacturer: String,
    pub android: String,
    pub sdk: String,
    pub fingerprint: String,
    pub current_home: String,
    pub total: usize,
    pub disabled: usize,
    pub protected: usize,
    pub role_discovery_complete: bool,
    pub active_accessibility_services: usize,
    pub active_device_admins: usize,
    pub active_vpn_services: usize,
}

#[derive(Clone, Debug)]
pub struct RowView {
    pub name: String,
    #[allow(dead_code)]
    pub apk_path: String,
    pub enabled: bool,
    pub disabled: bool,
    pub blocked: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ProfileView {
    pub path: String,
    #[allow(dead_code)]
    pub id: String,
    pub name: String,
    pub packages: usize,
    pub valid: bool,
    pub error: Option<String>,
    pub mismatches: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct PlanView {
    #[allow(dead_code)]
    pub path: String,
    pub profile_id: String,
    pub profile_name: String,
    pub items: Vec<(String, String, String)>,
    pub token: String,
}

#[derive(Clone, Debug)]
pub struct RestoreView {
    pub path: String,
    #[allow(dead_code)]
    pub profile_hash: String,
    pub entries: Vec<(String, bool)>,
    pub changed: usize,
    pub token: String,
}

#[derive(Clone, Debug)]
pub struct BackupView {
    pub path: String,
    pub created_at: String,
    pub profile_hash: String,
    pub remaining: usize,
    pub total: usize,
}

#[derive(Clone, Debug, Default)]
pub struct ServiceState {
    pub shizuku: i32,
    pub busy: Option<String>,
    pub mutating: bool,
    pub device: Option<DeviceView>,
    pub rows: Vec<RowView>,
    pub profiles: Vec<ProfileView>,
    pub backups: Vec<BackupView>,
    pub backup_issues: Vec<String>,
    pub plan: Option<PlanView>,
    pub restore: Option<RestoreView>,
    pub log: Vec<String>,
    pub data_root: String,
}

pub enum Request {
    Refresh,
    Diagnose,
    CreateProfile { packages: Vec<String> },
    Plan { path: String },
    Apply { token: String },
    PreviewRestore { path: String },
    Restore { token: String },
    Cancel,
}

#[derive(Clone)]
pub struct ServiceHandle {
    tx: Sender<Request>,
    state: Arc<Mutex<ServiceState>>,
}

impl ServiceHandle {
    pub fn send(&self, request: Request) {
        let _ = self.tx.send(request);
    }

    pub fn state(&self) -> ServiceState {
        lock(&self.state).clone()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn spawn(api: AndroidApi, ctx: egui::Context) -> ServiceHandle {
    let (tx, rx) = mpsc::channel();
    let data_root = api.data_root();
    let state = Arc::new(Mutex::new(ServiceState {
        data_root: data_root.display().to_string(),
        ..Default::default()
    }));
    let worker_state = Arc::clone(&state);
    let _ = thread::Builder::new()
        .name("q2-service".to_string())
        .spawn(move || {
            let mut worker = Worker {
                api: api.clone(),
                shell: ShizukuShell::new(api),
                data_root,
                serial: String::new(),
                snapshot: None,
                pending_plan: None,
                pending_restore: None,
                state: worker_state,
                ctx,
            };
            for request in rx {
                worker.handle(request);
                worker.ctx.request_repaint();
            }
        });
    ServiceHandle { tx, state }
}

struct Worker {
    api: AndroidApi,
    shell: ShizukuShell,
    data_root: PathBuf,
    serial: String,
    snapshot: Option<DeviceSnapshot>,
    pending_plan: Option<Plan>,
    pending_restore: Option<RestorePreview>,
    state: Arc<Mutex<ServiceState>>,
    ctx: egui::Context,
}

impl Worker {
    fn log(&self, line: impl Into<String>) {
        let line = format!("{} {}", Local::now().format("%H:%M:%S"), line.into());
        let mut state = lock(&self.state);
        state.log.push(line);
        if state.log.len() > LOG_LIMIT {
            let overflow = state.log.len() - LOG_LIMIT;
            state.log.drain(0..overflow);
        }
    }

    fn fail(&self, context: &str, error: smartbox_q2_core::Q2Error) {
        let kind = match error.kind {
            ErrorKind::Data => "ошибка данных",
            ErrorKind::Policy => "запрещено политикой",
            ErrorKind::Adb => "ошибка команды",
        };
        self.log(format!("✗ {context}: {kind}: {}", error.message));
    }

    fn handle(&mut self, request: Request) {
        match request {
            Request::Refresh => {
                self.refresh();
            }
            Request::Diagnose => self.diagnose(),
            Request::CreateProfile { packages } => self.create_profile(&packages),
            Request::Plan { path } => self.plan(&path),
            Request::Apply { token } => self.apply(&token),
            Request::PreviewRestore { path } => self.preview_restore(&path),
            Request::Restore { token } => self.restore(&token),
            Request::Cancel => self.cancel(),
        }
    }

    fn cancel(&mut self) {
        self.pending_plan = None;
        self.pending_restore = None;
        let mut state = lock(&self.state);
        if state.plan.take().is_some() || state.restore.take().is_some() {
            state.log.push(format!(
                "{} Подготовленная операция отменена пользователем",
                Local::now().format("%H:%M:%S")
            ));
        }
    }

    fn resolve_serial(&mut self) -> String {
        if !self.serial.is_empty() {
            return self.serial.clone();
        }
        let serial = self
            .shell
            .shell(&["getprop", "ro.serialno"], false)
            .map(|result| result.stdout.trim().to_string())
            .unwrap_or_default();
        if !serial.is_empty() {
            self.serial = serial.clone();
            return serial;
        }
        let android_id = self
            .shell
            .shell(&["settings", "get", "secure", "android_id"], false)
            .map(|result| result.stdout.trim().to_string())
            .unwrap_or_default();
        if android_id.is_empty() {
            return "on-device".to_string();
        }
        format!("android-{android_id}")
    }

    fn refresh(&mut self) {
        let status = self.api.shizuku_status();
        lock(&self.state).shizuku = status;
        self.load_profiles();
        self.load_backups();
        self.pending_plan = None;
        self.pending_restore = None;
        if status != 2 {
            self.snapshot = None;
            let mut state = lock(&self.state);
            state.rows.clear();
            state.device = None;
            state.plan = None;
            state.restore = None;
            state.busy = None;
            state.mutating = false;
            drop(state);
            self.log("Shizuku: нет доступа. Выдайте разрешение в «Q2 Сервис → Обзор».");
            return;
        }
        {
            let mut state = lock(&self.state);
            state.plan = None;
            state.restore = None;
            state.busy = Some("Сбор снимка устройства".to_string());
        }
        let serial = self.resolve_serial();
        match smartbox_q2_core::snapshot::collect_snapshot(&self.shell, &serial) {
            Ok(snapshot) => {
                let rows: Vec<RowView> =
                    package_rows(&snapshot).into_iter().map(row_view).collect();
                let view = device_view(&snapshot, &rows);
                let mut state = lock(&self.state);
                state.rows = rows;
                state.device = Some(view);
                state.busy = None;
                drop(state);
                self.snapshot = Some(snapshot);
                self.load_profiles();
                self.load_backups();
                let (total, disabled) = {
                    let state = lock(&self.state);
                    let device = state.device.as_ref();
                    (
                        device.map(|d| d.total).unwrap_or(0),
                        device.map(|d| d.disabled).unwrap_or(0),
                    )
                };
                self.log(format!(
                    "Снимок обновлён: пакетов {total}, отключено {disabled}"
                ));
            }
            Err(error) => {
                self.snapshot = None;
                {
                    let mut state = lock(&self.state);
                    state.rows.clear();
                    state.device = None;
                    state.plan = None;
                    state.restore = None;
                    state.busy = None;
                }
                self.fail("снимок устройства", error);
            }
        }
    }

    fn load_profiles(&self) {
        let directory = self.data_root.join("profiles");
        let mut views = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&directory) {
            let mut paths: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
                .collect();
            paths.sort();
            for path in paths {
                views.push(self.profile_view(&path));
            }
        }
        lock(&self.state).profiles = views;
    }

    fn profile_view(&self, path: &Path) -> ProfileView {
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        match core_profile::load_profile(path) {
            Ok(profile) => {
                let mismatches = self
                    .snapshot
                    .as_ref()
                    .map(|snapshot| constraint_mismatches(&profile, snapshot))
                    .unwrap_or_default();
                let name = profile
                    .raw
                    .get("name")
                    .and_then(|value| value.as_str())
                    .unwrap_or("Без названия")
                    .to_string();
                ProfileView {
                    path: path.display().to_string(),
                    id: profile.id.clone(),
                    name,
                    packages: profile.packages.len(),
                    valid: true,
                    error: None,
                    mismatches,
                }
            }
            Err(error) => ProfileView {
                path: path.display().to_string(),
                id: file_name,
                name: "Повреждённый профиль".to_string(),
                packages: 0,
                valid: false,
                error: Some(error.message),
                mismatches: Vec::new(),
            },
        }
    }

    fn load_backups(&self) {
        let scan = scan_backups(&self.data_root);
        let views: Vec<BackupView> = scan
            .backups
            .into_iter()
            .map(|summary| {
                let remaining = summary.remaining_changed();
                let manifest = summary.manifest;
                BackupView {
                    path: summary.path.display().to_string(),
                    created_at: manifest.created_at,
                    profile_hash: manifest.profile_hash,
                    remaining,
                    total: manifest.packages.len(),
                }
            })
            .collect();
        let issues: Vec<String> = scan
            .issues
            .into_iter()
            .map(|issue| format!("{}: {}", issue.path.display(), issue.message))
            .collect();
        let mut state = lock(&self.state);
        state.backups = views;
        state.backup_issues = issues;
    }

    fn diagnose(&mut self) {
        let status = self.api.shizuku_status();
        lock(&self.state).shizuku = status;
        if status != 2 {
            self.log("✗ Диагностика требует разрешения Shizuku");
            return;
        }
        let serial = self.resolve_serial();
        match diagnose(&self.shell, &serial, &self.data_root, ADB_VERSION) {
            Ok((path, snapshot, _)) => {
                let rows: Vec<RowView> =
                    package_rows(&snapshot).into_iter().map(row_view).collect();
                let view = device_view(&snapshot, &rows);
                {
                    let mut state = lock(&self.state);
                    state.rows = rows;
                    state.device = Some(view);
                }
                self.snapshot = Some(snapshot);
                self.log(format!("Диагностика сохранена: {}", path.display()));
                self.load_profiles();
            }
            Err(error) => self.fail("диагностика", error),
        }
    }

    fn create_profile(&mut self, selected: &[String]) {
        let status = self.api.shizuku_status();
        lock(&self.state).shizuku = status;
        if status != 2 {
            self.log("✗ Создание профиля требует разрешения Shizuku");
            return;
        }
        if self.snapshot.is_none() {
            self.refresh();
        }
        let Some(snapshot) = self.snapshot.as_ref() else {
            self.log("✗ Нет снимка устройства");
            return;
        };
        let base_raw = match core_profile::build_user_profile(snapshot, selected, None) {
            Ok(raw) => raw,
            Err(error) => {
                self.fail("создание профиля", error);
                return;
            }
        };
        let base_id = base_raw
            .get("profileId")
            .and_then(|value| value.as_str())
            .unwrap_or("profile")
            .to_string();
        let directory = self.data_root.join("profiles");
        let mut id = base_id.clone();
        let mut suffix = 2u32;
        while directory.join(format!("{id}.json")).exists() {
            id = format!("{base_id}-{suffix}");
            suffix += 1;
        }
        let raw = if id == base_id {
            base_raw
        } else {
            match core_profile::build_user_profile(snapshot, selected, Some(&id)) {
                Ok(raw) => raw,
                Err(error) => {
                    self.fail("создание профиля", error);
                    return;
                }
            }
        };
        let path = directory.join(format!("{id}.json"));
        match write_json(&path, &raw) {
            Ok(()) => {
                self.log(format!(
                    "Профиль создан: {} (пакетов {})",
                    path.display(),
                    selected.len()
                ));
                self.load_profiles();
                self.plan(&path.display().to_string());
            }
            Err(error) => self.fail("сохранение профиля", error),
        }
    }

    fn plan(&mut self, path: &str) {
        let status = self.api.shizuku_status();
        lock(&self.state).shizuku = status;
        if status != 2 {
            self.log("✗ Планирование требует разрешения Shizuku");
            return;
        }
        {
            let mut state = lock(&self.state);
            state.busy = Some("Построение плана".to_string());
            state.plan = None;
            state.restore = None;
        }
        self.pending_plan = None;
        self.pending_restore = None;
        let result = (|| {
            let serial = self.resolve_serial();
            let snapshot = smartbox_q2_core::snapshot::collect_snapshot(&self.shell, &serial)?;
            let profile = core_profile::load_profile(Path::new(path))?;
            let plan = build_plan(&profile, &snapshot)?;
            Ok::<_, smartbox_q2_core::Q2Error>((plan, snapshot))
        })();
        lock(&self.state).busy = None;
        match result {
            Ok((plan, snapshot)) => {
                let items: Vec<(String, String, String)> = plan
                    .facts
                    .iter()
                    .map(|fact| {
                        let source = plan
                            .profile
                            .packages
                            .iter()
                            .find(|item| item.package == fact.name);
                        (
                            fact.name.clone(),
                            source
                                .map(|item| item.rationale.clone())
                                .unwrap_or_default(),
                            source
                                .map(|item| item.risk_level.clone())
                                .unwrap_or_default(),
                        )
                    })
                    .collect();
                let view = PlanView {
                    path: path.to_string(),
                    profile_id: plan.profile.id.clone(),
                    profile_name: profile_name(&plan.profile),
                    items,
                    token: plan.token.clone(),
                };
                self.snapshot = Some(snapshot);
                self.pending_plan = Some(plan);
                let (count, token) = (view.items.len(), view.token.clone());
                lock(&self.state).plan = Some(view);
                self.log(format!(
                    "План готов: {count} пакет(ов), подтвердите код {token}"
                ));
            }
            Err(error) => self.fail("план", error),
        }
    }

    fn apply(&mut self, token: &str) {
        let Some(plan) = self.pending_plan.take() else {
            self.log("✗ Нет активного плана");
            return;
        };
        if plan.token != token {
            self.log("✗ Код подтверждения не совпадает — план отменён");
            lock(&self.state).plan = None;
            return;
        }
        self.pending_restore = None;
        {
            let mut state = lock(&self.state);
            state.mutating = true;
            state.busy = Some("Обратимое отключение пакетов".to_string());
            state.restore = None;
        }
        self.log(format!(
            "Применение плана «{}»: {} пакет(ов), код {}",
            profile_name(&plan.profile),
            plan.facts.len(),
            plan.token
        ));
        let state = Arc::clone(&self.state);
        let ctx = self.ctx.clone();
        let mut observer = |event: ApplyEvent| {
            let line = apply_event_text(&event);
            push_external_log(&state, &ctx, line);
        };
        let result = apply_plan(
            &self.shell,
            &plan,
            &self.data_root,
            Some(token),
            &mut observer,
        );
        match result {
            Ok(path) => {
                self.log(format!("✓ Готово. Бэкап: {}", path.display()));
            }
            Err(error) => self.fail("применение плана", error),
        }
        {
            let mut state = lock(&self.state);
            state.mutating = false;
            state.busy = None;
            state.plan = None;
        }
        self.snapshot = None;
        self.refresh();
    }

    fn preview_restore(&mut self, path: &str) {
        let status = self.api.shizuku_status();
        lock(&self.state).shizuku = status;
        if status != 2 {
            self.pending_plan = None;
            self.pending_restore = None;
            let mut state = lock(&self.state);
            state.plan = None;
            state.restore = None;
            drop(state);
            self.log("✗ Восстановление требует разрешения Shizuku");
            return;
        }
        self.pending_plan = None;
        {
            let mut state = lock(&self.state);
            state.plan = None;
            state.busy = Some("Проверка бэкапа".to_string());
        }
        let serial = self.resolve_serial();
        let result = (|| {
            let snapshot = smartbox_q2_core::snapshot::collect_snapshot(&self.shell, &serial)?;
            let Some(preview) = preview_restore(&serial, Path::new(path))? else {
                return Ok(None);
            };
            if preview.manifest.serial != serial
                || preview.manifest.fingerprint != snapshot.fingerprint()
            {
                return Err(Q2Error::policy(
                    "Бэкап принадлежит другому устройству или прошивке; выберите бэкап текущего устройства",
                ));
            }
            Ok(Some(preview))
        })();
        lock(&self.state).busy = None;
        match result {
            Ok(Some(preview)) => {
                let changed = preview.changed_entries.len();
                let entries: Vec<(String, bool)> = preview
                    .manifest
                    .packages
                    .iter()
                    .map(|entry| (entry.package.clone(), entry.changed))
                    .collect();
                let view = RestoreView {
                    path: path.to_string(),
                    profile_hash: preview.manifest.profile_hash.clone(),
                    entries,
                    changed,
                    token: preview.token.clone(),
                };
                self.log(format!(
                    "Восстановление: пакетов к возврату {changed}, код {}",
                    view.token
                ));
                self.pending_restore = Some(preview);
                lock(&self.state).restore = Some(view);
            }
            Ok(None) => {
                self.log("Восстановление не требуется: все пакеты уже возвращены");
                lock(&self.state).restore = None;
                self.pending_restore = None;
            }
            Err(error) => {
                lock(&self.state).restore = None;
                self.pending_restore = None;
                self.fail("проверка бэкапа", error);
            }
        }
    }

    fn restore(&mut self, token: &str) {
        let Some(preview) = self.pending_restore.take() else {
            self.log("✗ Нет активного восстановления");
            return;
        };
        if preview.token != token {
            self.log("✗ Код подтверждения не совпадает — восстановление отменено");
            lock(&self.state).restore = None;
            return;
        }
        self.pending_plan = None;
        {
            let mut state = lock(&self.state);
            state.mutating = true;
            state.busy = Some("Восстановление пакетов".to_string());
            state.plan = None;
        }
        let serial = self.resolve_serial();
        self.log(format!(
            "Восстановление {} пакет(ов), код {}",
            preview.changed_entries.len(),
            preview.token
        ));
        let state = Arc::clone(&self.state);
        let ctx = self.ctx.clone();
        let mut observer = |event: RestoreEvent| {
            let line = restore_event_text(&event);
            push_external_log(&state, &ctx, line);
        };
        match execute_restore(&self.shell, &serial, preview, &mut observer) {
            Ok(()) => self.log("✓ Восстановление завершено"),
            Err(error) => self.fail("восстановление", error),
        }
        {
            let mut state = lock(&self.state);
            state.mutating = false;
            state.busy = None;
            state.restore = None;
        }
        self.refresh();
    }
}

fn push_external_log(state: &Arc<Mutex<ServiceState>>, ctx: &egui::Context, line: String) {
    {
        let mut state = lock(state);
        state
            .log
            .push(format!("{} {}", Local::now().format("%H:%M:%S"), line));
        if state.log.len() > LOG_LIMIT {
            let overflow = state.log.len() - LOG_LIMIT;
            state.log.drain(0..overflow);
        }
    }
    ctx.request_repaint();
}

fn profile_name(profile: &Profile) -> String {
    profile
        .raw
        .get("name")
        .and_then(|value| value.as_str())
        .unwrap_or("Без названия")
        .to_string()
}

fn row_view(row: PackageRow) -> RowView {
    RowView {
        name: row.name,
        apk_path: row.apk_path,
        enabled: row.enabled,
        disabled: row.disabled,
        blocked: row.blocked_reason,
    }
}

fn device_view(snapshot: &DeviceSnapshot, rows: &[RowView]) -> DeviceView {
    DeviceView {
        serial: snapshot.serial.clone(),
        device_key: device_key(&snapshot.serial, snapshot.fingerprint()),
        model: snapshot.model().to_string(),
        manufacturer: snapshot.manufacturer().to_string(),
        android: snapshot.property("ro.build.version.release").to_string(),
        sdk: snapshot.api_level().to_string(),
        fingerprint: snapshot.fingerprint().to_string(),
        current_home: snapshot
            .current_home
            .clone()
            .unwrap_or_else(|| "—".to_string()),
        total: rows.len(),
        disabled: rows.iter().filter(|row| row.disabled).count(),
        protected: rows.iter().filter(|row| row.blocked.is_some()).count(),
        role_discovery_complete: snapshot.role_discovery_complete,
        active_accessibility_services: snapshot.active_accessibility_services.len(),
        active_device_admins: snapshot.active_device_admins.len(),
        active_vpn_services: snapshot.active_vpn_services.len(),
    }
}

fn apply_event_text(event: &ApplyEvent) -> String {
    match event {
        ApplyEvent::BackupCreated { backup_dir } => format!("Бэкап создан: {backup_dir}"),
        ApplyEvent::PackageDisabled { package } => format!("Отключён: {package}"),
        ApplyEvent::PackageVerified { package } => format!("Проверен: {package}"),
        ApplyEvent::RollingBack { package } => format!("Откат: {package}"),
        ApplyEvent::RolledBack { package } => format!("Возвращён: {package}"),
        ApplyEvent::RecoveryJournalFailed { package } => {
            format!("⚠ Восстановлен, но журнал отката не обновлён: {package}")
        }
        ApplyEvent::RollbackFailed { package } => format!("✗ Откат не удался: {package}"),
        ApplyEvent::Completed { backup_dir } => format!("✓ Завершено, бэкап: {backup_dir}"),
    }
}

fn restore_event_text(event: &RestoreEvent) -> String {
    match event {
        RestoreEvent::PackageRestored { package } => format!("Возвращён: {package}"),
        RestoreEvent::Completed => "✓ Восстановление завершено".to_string(),
    }
}

/// Применение и восстановление не должны прерываться уходом с экрана.
pub fn mutation_running(state: &ServiceState) -> bool {
    state.mutating
}

/// Запрашивает обновление статуса не чаще раза в секунду.
pub struct StatusProbe {
    last: Option<std::time::Instant>,
    pub value: i32,
}

impl StatusProbe {
    pub fn new() -> Self {
        Self {
            last: None,
            value: -1,
        }
    }

    pub fn poll(&mut self, api: &AndroidApi, force: bool) -> bool {
        let now = std::time::Instant::now();
        let due = self
            .last
            .map(|last| now.duration_since(last) >= Duration::from_millis(900))
            .unwrap_or(true);
        if !force && !due {
            return false;
        }
        self.last = Some(now);
        let previous = self.value;
        self.value = api.shizuku_status();
        previous != self.value
    }
}
