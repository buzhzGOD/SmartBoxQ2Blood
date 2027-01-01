use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use android_activity::AndroidApp;
use chrono::{Datelike, Local, Timelike};
use eframe::egui::{
    self, Align, Align2, CentralPanel, Color32, CornerRadius, FontId, Frame, Key, Layout, Pos2,
    Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, Vec2,
};

use crate::android_api::{AndroidApi, AppEntry};
use crate::model::{
    clamp_index, lru_evictions, parse_list, push_recent, restore_selection,
    roles_ready_for_package_actions, toggle_favorite, ICON_CACHE_LIMIT, RECENTS_LIMIT,
};
use crate::navigation::{move_section, Direction, Section};
use crate::service::{
    self, mutation_running, PlanView, Request, RestoreView, ServiceHandle, ServiceState,
    StatusProbe,
};

const BG: Color32 = Color32::from_rgb(11, 15, 21);
const TILE: Color32 = Color32::from_rgb(27, 36, 49);
const TILE_HOVER: Color32 = Color32::from_rgb(39, 54, 75);
const ACCENT: Color32 = Color32::from_rgb(45, 84, 138);
const ACCENT_BORDER: Color32 = Color32::from_rgb(122, 184, 255);
const TEXT: Color32 = Color32::from_rgb(240, 244, 250);
const TEXT_DIM: Color32 = Color32::from_rgb(155, 170, 192);
const TEXT_WARN: Color32 = Color32::from_rgb(255, 190, 120);
const TEXT_OK: Color32 = Color32::from_rgb(130, 220, 160);
const DIALOG_BG: Color32 = Color32::from_rgb(22, 30, 42);
const ICON_SIZE: usize = 96;
const TILE_W: f32 = 190.0;
const TILE_H: f32 = 128.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum TileKind {
    App,
    Settings,
    Service,
}

#[derive(Clone, Copy)]
struct ListItem {
    kind: TileKind,
    app: usize,
}

struct TileView<'a> {
    package: &'a str,
    activity: &'a str,
    label: &'a str,
    kind: TileKind,
    texture: Option<egui::TextureId>,
    hidden: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Home,
    Service,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ServiceScreen {
    Menu,
    Overview,
    Clean,
    Profiles,
    Restore,
    Log,
}

#[derive(Clone, PartialEq)]
enum Modal {
    None,
    BackMenu {
        selected: usize,
    },
    RebootConfirm {
        selected: usize,
    },
    Context {
        selected: usize,
        count: usize,
    },
    Confirm {
        selected: usize,
        title: String,
        message: String,
        token: String,
        action: ConfirmAction,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConfirmAction {
    Apply,
    Restore,
}

struct IconTex {
    handle: egui::TextureHandle,
    last_used: u64,
}

struct Rows {
    favorites: Vec<ListItem>,
    recent: Vec<ListItem>,
    all: Vec<ListItem>,
    favorites_selected: usize,
    recent_selected: usize,
    all_selected: usize,
}

impl Rows {
    fn available(&self) -> [bool; 3] {
        [
            !self.favorites.is_empty(),
            !self.recent.is_empty(),
            !self.all.is_empty(),
        ]
    }

    fn items(&self, section: Section) -> &[ListItem] {
        match section {
            Section::Favorites => &self.favorites,
            Section::Recent => &self.recent,
            Section::All => &self.all,
        }
    }

    fn selected(&self, section: Section) -> usize {
        match section {
            Section::Favorites => self.favorites_selected,
            Section::Recent => self.recent_selected,
            Section::All => self.all_selected,
        }
    }
}

struct TileDraw<'a> {
    textures: &'a BTreeMap<String, IconTex>,
    used: Vec<String>,
    missing: Vec<(String, String)>,
}

pub struct Q2App {
    api: AndroidApi,
    service: ServiceHandle,
    service_state: ServiceState,
    status: StatusProbe,

    apps: Vec<AppEntry>,
    favorites: Vec<String>,
    recents: Vec<String>,
    hidden: Vec<String>,
    show_hidden: bool,
    textures: BTreeMap<String, IconTex>,
    icon_tx: Sender<(String, String)>,
    icon_rx: Receiver<(String, Option<Vec<u8>>)>,
    icon_requested: BTreeSet<String>,
    catalog_tx: Sender<(u64, Vec<AppEntry>)>,
    catalog_rx: Receiver<(u64, Vec<AppEntry>)>,
    catalog_gen: u64,
    restored_focus: bool,
    wanted: [String; 3],
    frame_stamp: u64,

    clock: String,
    date: String,
    section: Section,
    indices: [usize; 3],
    modal: Modal,
    context_package: String,
    context_kind: TileKind,
    context_favorite: bool,
    context_hidden: bool,
    toast: Option<(String, Instant)>,
    enter_down_at: Option<Instant>,
    enter_long_handled: bool,
    was_focused: bool,
    scale_set: bool,
    pending_refresh: bool,

    view: View,
    service_screen: ServiceScreen,
    menu_index: usize,
    service_index: usize,
    clean_selected: BTreeSet<String>,
    clean_offset: usize,
    seen_plan: Option<String>,
    seen_restore: Option<String>,
}

impl Q2App {
    pub fn new(cc: &eframe::CreationContext<'_>, app: AndroidApp) -> Self {
        let ctx = cc.egui_ctx.clone();
        let api = AndroidApi::new(app);
        let favorites = parse_list(&api.load_pref("favorites"));
        let recents = parse_list(&api.load_pref("recents"));
        let hidden = parse_list(&api.load_pref("hidden"));
        let section = api
            .load_pref("section")
            .parse::<usize>()
            .map(Section::from_index)
            .unwrap_or(Section::All);
        let wanted = [
            api.load_pref("sel_favorites"),
            api.load_pref("sel_recent"),
            api.load_pref("sel_all"),
        ];
        let (icon_tx, icon_tx_rx): (Sender<(String, String)>, Receiver<(String, String)>) =
            mpsc::channel();
        let (icon_rx_tx, icon_rx): (
            Sender<(String, Option<Vec<u8>>)>,
            Receiver<(String, Option<Vec<u8>>)>,
        ) = mpsc::channel();
        {
            let api = api.clone();
            let ctx = ctx.clone();
            let _ = thread::Builder::new()
                .name("q2-icons".to_string())
                .spawn(move || {
                    while let Ok((package, activity)) = icon_tx_rx.recv() {
                        let icon = api.load_icon(&package, &activity);
                        if icon_rx_tx.send((package, icon)).is_err() {
                            break;
                        }
                        ctx.request_repaint();
                    }
                });
        }
        let (catalog_tx, catalog_rx) = mpsc::channel();
        let service = service::spawn(api.clone(), ctx.clone());
        let now = Local::now();
        let mut this = Self {
            api,
            service,
            service_state: ServiceState::default(),
            status: StatusProbe::new(),
            apps: Vec::new(),
            favorites,
            recents,
            hidden,
            show_hidden: false,
            textures: BTreeMap::new(),
            icon_tx,
            icon_rx,
            icon_requested: BTreeSet::new(),
            catalog_tx,
            catalog_rx,
            catalog_gen: 0,
            restored_focus: false,
            wanted,
            frame_stamp: 0,
            clock: now.format("%H:%M").to_string(),
            date: format_date(&now),
            section,
            indices: [0, 0, 0],
            modal: Modal::None,
            context_package: String::new(),
            context_kind: TileKind::App,
            context_favorite: false,
            context_hidden: false,
            toast: None,
            enter_down_at: None,
            enter_long_handled: false,
            was_focused: true,
            scale_set: false,
            pending_refresh: false,
            view: View::Home,
            service_screen: ServiceScreen::Menu,
            menu_index: 0,
            service_index: 0,
            clean_selected: BTreeSet::new(),
            clean_offset: 0,
            seen_plan: None,
            seen_restore: None,
        };
        this.spawn_catalog(&ctx);
        this
    }

    fn spawn_catalog(&mut self, ctx: &egui::Context) {
        self.catalog_gen = self.catalog_gen.wrapping_add(1);
        let generation = self.catalog_gen;
        let api = self.api.clone();
        let tx = self.catalog_tx.clone();
        let ctx = ctx.clone();
        let _ = thread::Builder::new()
            .name("q2-catalog".to_string())
            .spawn(move || {
                let apps = api.list_apps();
                let _ = tx.send((generation, apps));
                ctx.request_repaint();
            });
    }

    fn poll_channels(&mut self, ctx: &egui::Context) {
        while let Ok((generation, apps)) = self.catalog_rx.try_recv() {
            if generation == self.catalog_gen {
                self.apply_catalog(apps);
            }
        }
        while let Ok((package, icon)) = self.icon_rx.try_recv() {
            if self.textures.contains_key(&package) {
                continue;
            }
            let Some(bytes) = icon else {
                continue;
            };
            if bytes.len() != ICON_SIZE * ICON_SIZE * 4 {
                continue;
            }
            let image = egui::ColorImage::from_rgba_unmultiplied([ICON_SIZE, ICON_SIZE], &bytes);
            let texture = ctx.load_texture(
                format!("icon:{package}"),
                image,
                egui::TextureOptions::LINEAR,
            );
            let last_used = if self.icon_requested.contains(&package) {
                self.frame_stamp
            } else {
                0
            };
            self.textures.insert(
                package,
                IconTex {
                    handle: texture,
                    last_used,
                },
            );
        }
        self.service_state = self.service.state();
    }

    fn apply_catalog(&mut self, apps: Vec<AppEntry>) {
        let installed: BTreeSet<String> = apps.iter().map(|app| app.package.clone()).collect();
        self.favorites.retain(|name| installed.contains(name));
        self.recents.retain(|name| installed.contains(name));
        self.apps = apps;
        if !self.restored_focus {
            self.restored_focus = true;
            let rows = self.build_rows();
            for section in Section::ORDER {
                let index = section.index();
                let packages = self.section_packages(&rows, section);
                self.indices[index] =
                    restore_selection(&packages, Some(self.wanted[index].as_str()), 0);
            }
        }
        self.normalize_section();
    }

    fn section_packages(&self, rows: &Rows, section: Section) -> Vec<String> {
        rows.items(section)
            .iter()
            .map(|item| self.item_key(*item))
            .collect()
    }

    fn item_key(&self, item: ListItem) -> String {
        match item.kind {
            TileKind::App => self
                .apps
                .get(item.app)
                .map(|app| app.package.clone())
                .unwrap_or_default(),
            TileKind::Settings => "@settings".to_string(),
            TileKind::Service => "@service".to_string(),
        }
    }

    fn is_hidden(&self, package: &str) -> bool {
        self.hidden.iter().any(|item| item == package)
    }

    fn build_rows(&self) -> Rows {
        let favorites: Vec<ListItem> = self
            .apps
            .iter()
            .enumerate()
            .filter(|(_, app)| {
                self.favorites.iter().any(|name| name == &app.package)
                    && (self.show_hidden || !self.is_hidden(&app.package))
            })
            .map(|(app, _)| ListItem {
                kind: TileKind::App,
                app,
            })
            .collect();
        let recent: Vec<ListItem> = self
            .recents
            .iter()
            .filter(|package| self.show_hidden || !self.is_hidden(package))
            .filter_map(|package| {
                self.apps
                    .iter()
                    .position(|app| &app.package == package)
                    .map(|app| ListItem {
                        kind: TileKind::App,
                        app,
                    })
            })
            .take(RECENTS_LIMIT)
            .collect();
        let mut all = Vec::with_capacity(self.apps.len() + 2);
        all.push(ListItem {
            kind: TileKind::Service,
            app: 0,
        });
        all.push(ListItem {
            kind: TileKind::Settings,
            app: 0,
        });
        all.extend(
            self.apps
                .iter()
                .enumerate()
                .filter(|(_, app)| {
                    !self.favorites.iter().any(|name| name == &app.package)
                        && (self.show_hidden || !self.is_hidden(&app.package))
                })
                .map(|(app, _)| ListItem {
                    kind: TileKind::App,
                    app,
                }),
        );
        Rows {
            favorites_selected: self.indices[0],
            recent_selected: self.indices[1],
            all_selected: self.indices[2],
            favorites,
            recent,
            all,
        }
    }

    fn tile_view<'a>(
        &'a self,
        item: ListItem,
        textures: &'a BTreeMap<String, IconTex>,
    ) -> TileView<'a> {
        match item.kind {
            TileKind::App => match self.apps.get(item.app) {
                Some(app) => TileView {
                    package: &app.package,
                    activity: &app.activity,
                    label: &app.label,
                    kind: TileKind::App,
                    texture: textures.get(&app.package).map(|tex| tex.handle.id()),
                    hidden: self.is_hidden(&app.package),
                },
                None => TileView {
                    package: "",
                    activity: "",
                    label: "",
                    kind: TileKind::App,
                    texture: None,
                    hidden: false,
                },
            },
            TileKind::Settings => TileView {
                package: "",
                activity: "",
                label: "Настройки Android",
                kind: TileKind::Settings,
                texture: None,
                hidden: false,
            },
            TileKind::Service => TileView {
                package: "",
                activity: "",
                label: "Q2 Сервис",
                kind: TileKind::Service,
                texture: None,
                hidden: false,
            },
        }
    }

    fn normalize_section(&mut self) {
        let rows = self.build_rows();
        let available = rows.available();
        if available.iter().all(|flag| !flag) {
            return;
        }
        if !available[self.section.index()] {
            for section in Section::ORDER {
                if available[section.index()] {
                    self.section = section;
                    break;
                }
            }
        }
        for section in Section::ORDER {
            let index = section.index();
            let len = rows.items(section).len();
            self.indices[index] = clamp_index(self.indices[index], len);
        }
    }

    fn selected_item(&self, rows: &Rows) -> Option<(Section, usize, ListItem)> {
        let index = rows.selected(self.section);
        rows.items(self.section)
            .get(index)
            .map(|item| (self.section, index, *item))
    }

    fn show_toast(&mut self, message: impl Into<String>) {
        self.toast = Some((message.into(), Instant::now()));
    }

    fn open_settings(&mut self) {
        if !self.api.open_settings() {
            self.show_toast("Настройки Android недоступны");
        }
    }

    fn flush_focus(&mut self) {
        let rows = self.build_rows();
        for section in Section::ORDER {
            let index = section.index();
            let key = match section {
                Section::Favorites => "sel_favorites",
                Section::Recent => "sel_recent",
                Section::All => "sel_all",
            };
            let value = rows
                .items(section)
                .get(rows.selected(section))
                .map(|item| self.item_key(*item))
                .unwrap_or_default();
            let _ = index;
            self.api.save_pref(key, &value);
        }
        self.api
            .save_pref("section", &self.section.index().to_string());
    }

    fn toggle_favorites_for(&mut self, package: &str) {
        let added = toggle_favorite(&mut self.favorites, package);
        self.api.save_pref("favorites", &self.favorites.join("\n"));
        self.show_toast(if added {
            "Добавлено в избранное"
        } else {
            "Удалено из избранного"
        });
    }

    fn set_hidden(&mut self, package: &str, hide: bool) {
        self.hidden.retain(|item| item != package);
        if hide {
            self.hidden.push(package.to_string());
        }
        self.api.save_pref("hidden", &self.hidden.join("\n"));
        self.normalize_section();
        self.show_toast(if hide {
            "Приложение скрыто (Back → Показать скрытые)"
        } else {
            "Приложение снова видно"
        });
    }

    fn activate_item(&mut self, item: ListItem) {
        match item.kind {
            TileKind::Service => {
                self.open_service();
            }
            TileKind::Settings => {
                self.flush_focus();
                self.open_settings();
            }
            TileKind::App => {
                let Some(app) = self.apps.get(item.app) else {
                    return;
                };
                let package = app.package.clone();
                let activity = app.activity.clone();
                let label = app.label.clone();
                push_recent(&mut self.recents, &package, RECENTS_LIMIT);
                self.api.save_pref("recents", &self.recents.join("\n"));
                self.flush_focus();
                if !self.api.launch_app(&package, &activity) {
                    self.show_toast(format!("Не удалось открыть {label}"));
                    self.pending_refresh = true;
                }
            }
        }
    }

    fn open_context_menu(&mut self, rows: &Rows) {
        let Some((_, _, item)) = self.selected_item(rows) else {
            return;
        };
        self.context_kind = item.kind;
        self.context_package = self.item_key(item);
        match item.kind {
            TileKind::App => {
                self.context_favorite = self
                    .favorites
                    .iter()
                    .any(|name| name == &self.context_package);
                self.context_hidden = self.is_hidden(&self.context_package);
            }
            _ => {
                self.context_favorite = false;
                self.context_hidden = false;
            }
        }
        let count = self.context_labels().len();
        self.modal = Modal::Context { selected: 0, count };
    }

    fn context_labels(&self) -> Vec<String> {
        match self.context_kind {
            TileKind::App => vec![
                "Открыть".to_string(),
                if self.context_favorite {
                    "Убрать из избранного".to_string()
                } else {
                    "В избранное".to_string()
                },
                if self.context_hidden {
                    "Показать приложение".to_string()
                } else {
                    "Скрыть приложение".to_string()
                },
                "О приложении".to_string(),
                "Настройки Android".to_string(),
                "Отмена".to_string(),
            ],
            TileKind::Settings => vec![
                "Открыть настройки".to_string(),
                "Wi-Fi".to_string(),
                "Приложения".to_string(),
                "Экран".to_string(),
                "Настройки Home".to_string(),
                "Отмена".to_string(),
            ],
            TileKind::Service => vec!["Открыть Q2 Сервис".to_string(), "Отмена".to_string()],
        }
    }

    fn context_action(&mut self, index: usize) {
        let package = self.context_package.clone();
        match self.context_kind {
            TileKind::App => match index {
                0 => {
                    if let Some(app_index) = self.apps.iter().position(|app| app.package == package)
                    {
                        self.activate_item(ListItem {
                            kind: TileKind::App,
                            app: app_index,
                        });
                    }
                }
                1 => self.toggle_favorites_for(&package),
                2 => {
                    let hide = !self.context_hidden;
                    self.set_hidden(&package, hide);
                }
                3 => {
                    if !self.api.open_app_details(&package) {
                        self.show_toast("Карточка приложения недоступна");
                    }
                }
                4 => self.open_settings(),
                _ => {}
            },
            TileKind::Settings => match index {
                0 => self.open_settings(),
                1 => {
                    if !self.api.open_wifi_settings() {
                        self.show_toast("Настройки Wi-Fi недоступны");
                    }
                }
                2 => {
                    if !self.api.open_app_settings() {
                        self.show_toast("Настройки приложений недоступны");
                    }
                }
                3 => {
                    if !self.api.open_display_settings() {
                        self.show_toast("Настройки экрана недоступны");
                    }
                }
                4 => {
                    if !self.api.open_home_settings() {
                        self.show_toast("Настройки Home недоступны");
                    }
                }
                _ => {}
            },
            TileKind::Service => {
                if index == 0 {
                    self.open_service();
                }
            }
        }
    }

    fn open_service(&mut self) {
        self.flush_focus();
        self.view = View::Service;
        self.service_screen = ServiceScreen::Menu;
        self.menu_index = 0;
        self.service_index = 0;
        self.clean_offset = 0;
        self.status.poll(&self.api, true);
        if self.status.value == 2 {
            self.service.send(Request::Refresh);
        }
    }

    fn modal_action(&mut self, index: usize) {
        match self.modal.clone() {
            Modal::None => {}
            Modal::BackMenu { .. } => match index {
                0 => {
                    self.modal = Modal::None;
                    self.open_service();
                }
                1 => {
                    self.modal = Modal::None;
                    if self.api.request_home_role() {
                        self.show_toast("Выбран Q2 Home в системном меню");
                    } else {
                        self.show_toast("Не удалось открыть выбор Home");
                    }
                }
                2 => {
                    self.modal = Modal::None;
                    self.open_settings();
                }
                3 => {
                    self.show_hidden = !self.show_hidden;
                    self.modal = Modal::None;
                    self.normalize_section();
                    let hidden_count = self.hidden.len();
                    if self.show_hidden {
                        self.show_toast(format!("Показаны скрытые приложения ({hidden_count})"));
                    } else {
                        self.show_toast("Скрытые приложения снова скрыты");
                    }
                }
                4 => {
                    self.favorites.clear();
                    self.api.save_pref("favorites", "");
                    self.modal = Modal::None;
                    self.normalize_section();
                    self.show_toast("Избранное сброшено");
                }
                5 => {
                    self.modal = Modal::RebootConfirm { selected: 0 };
                }
                _ => {}
            },
            Modal::RebootConfirm { .. } => {
                self.modal = Modal::None;
                if index == 1 {
                    self.open_settings();
                }
            }
            Modal::Context { .. } => {
                self.modal = Modal::None;
                self.context_action(index);
            }
            Modal::Confirm { token, action, .. } => {
                self.modal = Modal::None;
                if index == 1 {
                    match action {
                        ConfirmAction::Apply => self.service.send(Request::Apply { token }),
                        ConfirmAction::Restore => self.service.send(Request::Restore { token }),
                    }
                } else {
                    self.service.send(Request::Cancel);
                }
            }
        }
    }

    fn handle_modal_keys(&mut self, keys: &Keys) -> bool {
        let (count, selected, escape) = match self.modal.clone() {
            Modal::None => return false,
            Modal::BackMenu { selected } => (6, selected, keys.escape),
            Modal::RebootConfirm { selected } => (2, selected, keys.escape),
            Modal::Context { selected, count } => (count, selected, keys.escape),
            Modal::Confirm { selected, .. } => (2, selected, keys.escape),
        };
        if count == 0 {
            self.modal = Modal::None;
            return true;
        }
        let previous = (selected + count - 1) % count;
        let next = (selected + 1) % count;
        if keys.left || keys.up {
            self.set_modal_selected(previous);
        } else if keys.right || keys.down {
            self.set_modal_selected(next);
        } else if keys.enter {
            self.modal_action(selected);
        } else if escape {
            match self.modal.clone() {
                Modal::Context { .. } => self.modal = Modal::None,
                Modal::Confirm { .. } => {
                    self.modal = Modal::None;
                    self.service.send(Request::Cancel);
                }
                _ => self.modal = Modal::None,
            }
        }
        true
    }

    fn set_modal_selected(&mut self, value: usize) {
        match &mut self.modal {
            Modal::BackMenu { selected } | Modal::RebootConfirm { selected } => *selected = value,
            Modal::Context { selected, .. } => *selected = value,
            Modal::Confirm { selected, .. } => *selected = value,
            Modal::None => {}
        }
    }

    fn draw_modal(&mut self, ctx: &egui::Context) {
        match self.modal.clone() {
            Modal::None => {}
            Modal::BackMenu { selected } => {
                let hidden_label = if self.show_hidden {
                    format!("Скрыть скрытые приложения ({})", self.hidden.len())
                } else {
                    format!("Показать скрытые приложения ({})", self.hidden.len())
                };
                let labels = [
                    "Q2 Сервис".to_string(),
                    "Использовать как Home".to_string(),
                    "Открыть настройки Android".to_string(),
                    hidden_label,
                    "Сбросить избранное".to_string(),
                    "Перезагрузить приставку".to_string(),
                ];
                let clicked = self.draw_dialog(ctx, "Q2 Home", &labels, selected, None);
                if let Some(index) = clicked {
                    self.modal_action(index);
                }
            }
            Modal::RebootConfirm { selected } => {
                let labels = ["Отмена".to_string(), "Настройки Android".to_string()];
                let message = "Обычное приложение не может перезагрузить приставку на этой прошивке. Откройте настройки Android и выберите «Перезагрузка».";
                let clicked = self.draw_dialog(
                    ctx,
                    "Перезагрузка приставки",
                    &labels,
                    selected,
                    Some(message),
                );
                if let Some(index) = clicked {
                    self.modal_action(index);
                }
            }
            Modal::Context { selected, .. } => {
                let labels = self.context_labels();
                let title = match self.context_kind {
                    TileKind::App => self
                        .apps
                        .iter()
                        .find(|app| app.package == self.context_package)
                        .map(|app| app.label.clone())
                        .unwrap_or_else(|| "Приложение".to_string()),
                    TileKind::Settings => "Настройки Android".to_string(),
                    TileKind::Service => "Q2 Сервис".to_string(),
                };
                let clicked = self.draw_dialog(ctx, &title, &labels, selected, None);
                if let Some(index) = clicked {
                    self.modal = Modal::None;
                    self.context_action(index);
                }
            }
            Modal::Confirm {
                selected,
                title,
                message,
                token,
                ..
            } => {
                let labels = ["Отмена".to_string(), format!("Подтвердить {token}")];
                let clicked = self.draw_dialog(ctx, &title, &labels, selected, Some(&message));
                if let Some(index) = clicked {
                    self.modal_action(index);
                }
            }
        }
    }

    fn draw_dialog(
        &mut self,
        ctx: &egui::Context,
        title: &str,
        labels: &[String],
        selected: usize,
        message: Option<&str>,
    ) -> Option<usize> {
        let mut clicked = None;
        egui::Area::new(egui::Id::unique("q2-dialog-backdrop"))
            .order(egui::Order::Foreground)
            .fixed_pos(Pos2::new(0.0, 0.0))
            .show(ctx, |ui| {
                let screen = ctx.content_rect();
                ui.painter().rect_filled(
                    screen,
                    CornerRadius::ZERO,
                    Color32::from_black_alpha(150),
                );
            });
        egui::Area::new(egui::Id::unique("q2-dialog"))
            .order(egui::Order::Foreground)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(DIALOG_BG)
                    .corner_radius(CornerRadius::same(22))
                    .inner_margin(egui::Margin::symmetric(30, 22))
                    .show(ui, |ui| {
                        ui.set_width(600.0);
                        ui.label(
                            RichText::new(title)
                                .font(FontId::proportional(26.0))
                                .color(TEXT),
                        );
                        if let Some(text) = message {
                            ui.add_space(8.0);
                            ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                                ui.label(
                                    RichText::new(text)
                                        .font(FontId::proportional(17.0))
                                        .color(TEXT_DIM),
                                );
                            });
                        }
                        ui.add_space(12.0);
                        for (index, label) in labels.iter().enumerate() {
                            let button = egui::Button::new(
                                RichText::new(label)
                                    .font(FontId::proportional(21.0))
                                    .color(TEXT),
                            )
                            .fill(if selected == index { ACCENT } else { TILE })
                            .min_size(Vec2::new(600.0, 50.0));
                            if ui.add(button).clicked() {
                                clicked = Some(index);
                            }
                            ui.add_space(6.0);
                        }
                    });
            });
        clicked
    }

    fn draw_home(&mut self, ui: &mut egui::Ui, rows: &Rows) -> Option<(Section, usize, ListItem)> {
        let mut clicked: Option<(Section, usize, ListItem)> = None;
        let mut draw = TileDraw {
            textures: &self.textures,
            used: Vec::new(),
            missing: Vec::new(),
        };
        let app = &*self;
        let inner = CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(BG)
                    .inner_margin(egui::Margin::symmetric(44, 30)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Q2 Home")
                            .font(FontId::proportional(34.0))
                            .color(TEXT),
                    );
                    ui.add_space(18.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(&app.clock)
                                .font(FontId::proportional(28.0))
                                .color(TEXT_DIM),
                        );
                        ui.add_space(14.0);
                        ui.label(
                            RichText::new(&app.date)
                                .font(FontId::proportional(20.0))
                                .color(TEXT_DIM),
                        );
                    });
                });
                ui.add_space(2.0);
                ui.label(
                    RichText::new(
                        "OK — открыть · удерживать OK — меню приложения · Back — меню Home",
                    )
                    .font(FontId::proportional(16.0))
                    .color(TEXT_DIM),
                );
                ui.add_space(18.0);
                let label = match app.section {
                    Section::Favorites => "Избранное",
                    Section::Recent => "Недавние",
                    Section::All => "Все приложения",
                };
                ui.label(
                    RichText::new(label)
                        .font(FontId::proportional(18.0))
                        .color(TEXT_DIM),
                );
                ui.add_space(6.0);
                let items = rows.items(app.section);
                let selected = rows.selected(app.section);
                let id = match app.section {
                    Section::Favorites => "favorites-row",
                    Section::Recent => "recent-row",
                    Section::All => "all-row",
                };
                if app.section == Section::All && items.is_empty() {
                    ui.label(
                        RichText::new("Приложения не найдены")
                            .font(FontId::proportional(18.0))
                            .color(TEXT_DIM),
                    );
                } else {
                    clicked = draw_row(ui, id, app, items, Some(selected), app.section, &mut draw);
                }
            });
        let _ = inner;

        // Иконки: запрашиваем только реально видимые плитки, отмечаем использование для LRU.
        let mut missing = std::mem::take(&mut draw.missing);
        let used: BTreeSet<String> = draw.used.iter().cloned().collect();
        for package in &draw.used {
            if let Some(texture) = self.textures.get_mut(package) {
                texture.last_used = self.frame_stamp;
            }
        }
        missing.sort();
        missing.dedup();
        for (package, activity) in missing {
            if !self.icon_requested.contains(&package)
                && self.icon_requested.insert(package.clone())
            {
                let _ = self.icon_tx.send((package, activity));
            }
        }
        if self.textures.len() > ICON_CACHE_LIMIT {
            let stamps: Vec<(String, u64)> = self
                .textures
                .iter()
                .map(|(package, tex)| (package.clone(), tex.last_used))
                .collect();
            for package in lru_evictions(&stamps, ICON_CACHE_LIMIT, &used) {
                self.textures.remove(&package);
                self.icon_requested.remove(&package);
            }
        }
        clicked
    }

    fn handle_service_keys(&mut self, keys: &Keys) {
        if keys.escape {
            self.service_back();
            return;
        }
        match self.service_screen {
            ServiceScreen::Menu => {
                let count = 6;
                if keys.up {
                    self.menu_index = (self.menu_index + count - 1) % count;
                } else if keys.down {
                    self.menu_index = (self.menu_index + 1) % count;
                } else if keys.enter {
                    self.service_menu_action(self.menu_index);
                }
            }
            ServiceScreen::Overview => {
                let count = overview_labels(self.status.value).len();
                if keys.up {
                    self.service_index = (self.service_index + count - 1) % count;
                } else if keys.down {
                    self.service_index = (self.service_index + 1) % count;
                } else if keys.enter {
                    self.service_overview_action(self.service_index);
                }
            }
            ServiceScreen::Clean => {
                let rows = self.selectable_rows();
                let count = rows.len() + 1;
                if keys.up {
                    self.service_index = (self.service_index + count - 1) % count;
                } else if keys.down {
                    self.service_index = (self.service_index + 1) % count;
                } else if keys.enter {
                    self.service_clean_action(self.service_index);
                }
            }
            ServiceScreen::Profiles => {
                let count = self.service_state.profiles.len();
                if count > 0 {
                    if keys.up {
                        self.service_index = (self.service_index + count - 1) % count;
                    } else if keys.down {
                        self.service_index = (self.service_index + 1) % count;
                    } else if keys.enter {
                        self.service_profile_action(self.service_index);
                    }
                }
            }
            ServiceScreen::Restore => {
                let count = self.service_state.backups.len();
                if count > 0 {
                    if keys.up {
                        self.service_index = (self.service_index + count - 1) % count;
                    } else if keys.down {
                        self.service_index = (self.service_index + 1) % count;
                    } else if keys.enter {
                        self.service_restore_action(self.service_index);
                    }
                }
            }
            ServiceScreen::Log => {}
        }
    }
}

impl Q2App {
    fn roles_ready_for_package_actions(&self) -> bool {
        roles_ready_for_package_actions(
            self.service_state.device.is_some(),
            self.service_state
                .device
                .as_ref()
                .is_some_and(|device| device.role_discovery_complete),
        )
    }

    fn selectable_rows(&self) -> Vec<&service::RowView> {
        let roles_ready = self.roles_ready_for_package_actions();
        self.service_state
            .rows
            .iter()
            .filter(|row| roles_ready && row.enabled && row.blocked.is_none())
            .collect()
    }

    fn service_back(&mut self) {
        if mutation_running(&self.service_state) {
            self.show_toast("Дождитесь завершения операции");
            return;
        }
        if self.service_screen == ServiceScreen::Menu {
            self.view = View::Home;
            self.modal = Modal::None;
            self.clean_selected.clear();
            self.seen_plan = None;
            self.seen_restore = None;
            self.service.send(Request::Cancel);
        } else {
            self.service_screen = ServiceScreen::Menu;
            self.service_index = 0;
        }
    }

    fn service_menu_action(&mut self, index: usize) {
        match index {
            0 => {
                self.service_screen = ServiceScreen::Clean;
                self.service_index = 0;
                self.clean_offset = 0;
            }
            1 => {
                self.service_screen = ServiceScreen::Restore;
                self.service_index = 0;
            }
            2 => {
                self.service_screen = ServiceScreen::Profiles;
                self.service_index = 0;
            }
            3 => {
                self.service_screen = ServiceScreen::Overview;
                self.service_index = 0;
            }
            4 => {
                self.service_screen = ServiceScreen::Log;
            }
            _ => self.service_back(),
        }
    }
}

fn format_date(now: &chrono::DateTime<Local>) -> String {
    let weekdays = ["Пн", "Вт", "Ср", "Чт", "Пт", "Сб", "Вс"];
    let weekday = weekdays[now.weekday().num_days_from_monday() as usize];
    format!(
        "{}, {:02}.{:02}.{}",
        weekday,
        now.day(),
        now.month(),
        now.year()
    )
}

enum ServiceUiAction {
    None,
    Menu(usize),
    Overview(usize),
    Clean(usize),
    Profile(usize),
    Restore(usize),
}

fn overview_labels(status: i32) -> Vec<String> {
    let mut labels = vec![
        "Обновить снимок".to_string(),
        "Сохранить диагностику".to_string(),
    ];
    if status == 1 {
        labels.push("Запросить разрешение Shizuku".to_string());
    } else if status != 2 {
        labels.push("Проверить Shizuku ещё раз".to_string());
    }
    labels
}

impl Q2App {
    fn service_overview_action(&mut self, index: usize) {
        match index {
            0 => {
                self.status.poll(&self.api, true);
                if self.status.value == 2 {
                    self.service.send(Request::Refresh);
                    self.show_toast("Обновляю снимок устройства…");
                } else {
                    self.show_toast("Нужно разрешение Shizuku");
                }
            }
            1 => {
                if self.status.value == 2 {
                    self.service.send(Request::Diagnose);
                    self.show_toast("Сохраняю диагностику…");
                } else {
                    self.show_toast("Диагностика требует разрешения Shizuku");
                }
            }
            2 => {
                if self.status.value == 1 {
                    if self.api.shizuku_request_permission() {
                        self.show_toast("Подтвердите доступ в окне Shizuku");
                    } else {
                        self.show_toast("Не удалось запросить разрешение");
                    }
                } else {
                    self.status.poll(&self.api, true);
                    if self.status.value == 2 {
                        self.service.send(Request::Refresh);
                    }
                    self.show_toast(format!(
                        "Статус Shizuku: {}",
                        status_text(self.status.value)
                    ));
                }
            }
            _ => {}
        }
    }

    fn service_clean_action(&mut self, index: usize) {
        if mutation_running(&self.service_state) {
            self.show_toast("Дождитесь завершения операции");
            return;
        }
        if !self.roles_ready_for_package_actions() {
            self.show_toast("Нужен снимок устройства с проверенными системными ролями");
            return;
        }
        if index == 0 {
            if self.clean_selected.is_empty() {
                self.show_toast("Отметьте пакеты для отключения");
                return;
            }
            if self.status.value != 2 {
                self.show_toast("Создание профиля требует разрешения Shizuku");
                return;
            }
            let packages: Vec<String> = self.clean_selected.iter().cloned().collect();
            self.service.send(Request::CreateProfile { packages });
            self.clean_selected.clear();
            self.show_toast("Сохраняю профиль и строю план…");
            return;
        }
        let rows: Vec<String> = self
            .selectable_rows()
            .into_iter()
            .map(|row| row.name.clone())
            .collect();
        if let Some(package) = rows.get(index - 1) {
            if !self.clean_selected.remove(package) {
                self.clean_selected.insert(package.clone());
            }
        }
    }

    fn service_profile_action(&mut self, index: usize) {
        if mutation_running(&self.service_state) {
            self.show_toast("Дождитесь завершения операции");
            return;
        }
        if !self.roles_ready_for_package_actions() {
            self.show_toast("Нужен снимок устройства с проверенными системными ролями");
            return;
        }
        let Some(profile) = self.service_state.profiles.get(index).cloned() else {
            return;
        };
        if !profile.valid {
            self.show_toast("Профиль повреждён — см. описание ошибки");
            return;
        }
        if self.status.value != 2 {
            self.show_toast("Планирование требует разрешения Shizuku");
            return;
        }
        if !profile.mismatches.is_empty() {
            self.show_toast("Профиль не для этого устройства");
            return;
        }
        self.service.send(Request::Plan { path: profile.path });
        self.show_toast("Строю план…");
    }

    fn service_restore_action(&mut self, index: usize) {
        if mutation_running(&self.service_state) {
            self.show_toast("Дождитесь завершения операции");
            return;
        }
        let Some(backup) = self.service_state.backups.get(index).cloned() else {
            return;
        };
        if self.status.value != 2 {
            self.show_toast("Восстановление требует разрешения Shizuku");
            return;
        }
        if backup.remaining == 0 {
            self.show_toast("Все пакеты из этого бэкапа уже возвращены");
            return;
        }
        self.service
            .send(Request::PreviewRestore { path: backup.path });
        self.show_toast("Проверяю бэкап…");
    }

    fn draw_service(&mut self, ui: &mut egui::Ui, _ctx: &egui::Context) {
        let state = self.service_state.clone();
        let status = self.status.value;
        let screen = self.service_screen;
        let menu_index = self.menu_index;
        let service_index = self.service_index;
        let clean_offset = self.clean_offset;
        let clean_selected = self.clean_selected.clone();
        let labels = overview_labels(status);
        let mut action = ServiceUiAction::None;
        let mut new_offset = clean_offset;

        let inner = CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(BG)
                    .inner_margin(egui::Margin::symmetric(40, 22)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Q2 Сервис")
                            .font(FontId::proportional(30.0))
                            .color(TEXT),
                    );
                    ui.add_space(16.0);
                    ui.label(
                        RichText::new(format!("Shizuku: {}", status_text(status)))
                            .font(FontId::proportional(17.0))
                            .color(status_color(status)),
                    );
                    if let Some(busy) = &state.busy {
                        ui.add_space(16.0);
                        ui.label(
                            RichText::new(format!("⏳ {busy}…"))
                                .font(FontId::proportional(17.0))
                                .color(TEXT_WARN),
                        );
                    }
                });
                ui.add_space(10.0);
                let role_discovery_complete = state
                    .device
                    .as_ref()
                    .is_some_and(|device| device.role_discovery_complete);
                match screen {
                    ServiceScreen::Menu => {
                        if let Some(device) = &state.device {
                            info_line(
                                ui,
                                &format!(
                                    "{} {} · Android {} · Home: {}",
                                    device.manufacturer, device.model, device.android, device.current_home
                                ),
                            );
                        } else if state.busy.is_some() {
                            info_line(ui, "Снимок устройства загружается…");
                        } else if status == 2 {
                            info_line(
                                ui,
                                "Shizuku подключён; если снимка нет, обновите его на экране «Обзор».",
                            );
                        } else if status == 1 {
                            info_line(
                                ui,
                                "Выдайте разрешение Shizuku и обновите снимок на экране «Обзор».",
                            );
                        } else {
                            info_line(
                                ui,
                                "Запустите Shizuku и обновите снимок на экране «Обзор».",
                            );
                        }
                        let selectable = state
                            .rows
                            .iter()
                            .filter(|row| {
                                role_discovery_complete && row.enabled && row.blocked.is_none()
                            })
                            .count();
                        let restore_packages: usize =
                            state.backups.iter().map(|backup| backup.remaining).sum();
                        let restore_backups = state
                            .backups
                            .iter()
                            .filter(|backup| backup.remaining > 0)
                            .count();
                        let clean_label = if state
                            .device
                            .as_ref()
                            .is_some_and(|device| !device.role_discovery_complete)
                        {
                            "Очистка недоступна · роли не проверены".to_string()
                        } else {
                            format!("Очистить приложения · доступно {selectable}")
                        };
                        let restore_label = if restore_packages == 0 {
                            "Восстановить · нет ожидающих пакетов".to_string()
                        } else {
                            format!(
                                "Восстановить · {restore_packages} пакетов в {restore_backups} бэкапах"
                            )
                        };
                        let items = [
                            clean_label,
                            restore_label,
                            "Профили".to_string(),
                            "Обзор и подключение".to_string(),
                            "Журнал".to_string(),
                            "Назад".to_string(),
                        ];
                        for (index, label) in items.iter().enumerate() {
                            if service_button(ui, label, menu_index == index, true) {
                                action = ServiceUiAction::Menu(index);
                            }
                        }
                    }
                    ServiceScreen::Overview => {
                        if let Some(device) = &state.device {
                            info_line(ui, &format!("Устройство: {} {} · Android {} (API {})", device.manufacturer, device.model, device.android, device.sdk));
                            info_line(ui, &format!("Home сейчас: {} · серийный номер: {}", device.current_home, device.serial));
                            info_line(ui, &format!("Пакетов: {} · отключено: {} · защищено: {}", device.total, device.disabled, device.protected));
                            info_line(ui, &format!("Ключ устройства: {} · отпечаток: {}", device.device_key, short_hash(&device.fingerprint)));
                            if device.role_discovery_complete {
                                info_line(
                                    ui,
                                    &format!(
                                        "Системные роли проверены · специальные возможности: {} · администраторы: {} · VPN: {}",
                                        device.active_accessibility_services,
                                        device.active_device_admins,
                                        device.active_vpn_services
                                    ),
                                );
                            } else {
                                ui.label(
                                    RichText::new(
                                        "Не удалось проверить активные системные роли; выбор пакетов и планирование заблокированы.",
                                    )
                                    .color(TEXT_WARN),
                                );
                            }
                        } else {
                            info_line(ui, "Снимок устройства ещё не получен.");
                        }
                        if status == 2 {
                            info_line(ui, "Доступ к shell получен: можно создавать профили и управлять пакетами.");
                        } else if status == 1 {
                            info_line(ui, "Shizuku запущен, но разрешение не выдано. Нажмите кнопку ниже.");
                        } else {
                            info_line(ui, "Shizuku не запущен. Установите Shizuku/Sui, запустите его (на Android 11+ — кнопкой Start, на Android 10 и ниже — командой с ПК из docs/SHIZUKU_RU.md) и нажмите «Проверить Shizuku ещё раз».");
                        }
                        info_line(ui, &format!("Папка обмена: {}", state.data_root));
                        ui.add_space(6.0);
                        for (index, label) in labels.iter().enumerate() {
                            if service_button(ui, label, service_index == index, true) {
                                action = ServiceUiAction::Overview(index);
                            }
                        }
                    }
                    ServiceScreen::Clean => {
                        let rows: Vec<&service::RowView> = state
                            .rows
                            .iter()
                            .filter(|row| row.enabled && row.blocked.is_none())
                            .collect();
                        if status != 2 {
                            info_line(ui, "Нужен доступ Shizuku: экран «Обзор» → разрешение.");
                        }
                        if state.rows.is_empty() {
                            info_line(ui, "Снимок ещё не загружен: экран «Обзор» → «Обновить снимок».");
                        }
                        if state
                            .device
                            .as_ref()
                            .is_some_and(|device| !device.role_discovery_complete)
                        {
                            ui.label(
                                RichText::new(
                                    "Проверка системных ролей не завершена; выбор пакетов заблокирован.",
                                )
                                .color(TEXT_WARN),
                            );
                        }
                        info_line(ui, "Показываются приложения устройства. Название не означает, что пакет безопасно отключать; ручной профиль будет помечен средним риском.");
                        info_line(ui, &format!("Отмечено: {} из {} доступных пакетов. Enter — отметить/снять.", clean_selected.len(), rows.len()));
                        let title = format!(
                            "Сохранить профиль и проверить план ({})",
                            clean_selected.len()
                        );
                        if service_button(
                            ui,
                            &title,
                            service_index == 0,
                            role_discovery_complete && !clean_selected.is_empty(),
                        ) {
                            action = ServiceUiAction::Clean(0);
                        }
                        let selected_row = service_index.saturating_sub(1);
                        let visible = 9usize;
                        if service_index > 0 {
                            if selected_row >= new_offset + visible {
                                new_offset = selected_row + 1 - visible;
                            }
                            if selected_row < new_offset {
                                new_offset = selected_row;
                            }
                        } else {
                            new_offset = 0;
                        }
                        let start = new_offset.min(rows.len());
                        let end = (start + visible).min(rows.len());
                        for (offset, row) in rows[start..end].iter().enumerate() {
                            let index = start + offset;
                            let mark = if clean_selected.contains(&row.name) { "☑" } else { "☐" };
                            let app_label = self
                                .apps
                                .iter()
                                .find(|app| app.package == row.name)
                                .map(|app| app.label.as_str())
                                .filter(|label| *label != row.name)
                                .map(|label| format!("{mark} {label}\n{}", row.name))
                                .unwrap_or_else(|| format!("{mark} {}", row.name));
                            if service_button(
                                ui,
                                &app_label,
                                service_index == index + 1,
                                role_discovery_complete,
                            ) {
                                action = ServiceUiAction::Clean(index + 1);
                            }
                        }
                        if rows.len() > visible {
                            info_line(ui, &format!("Показаны {}-{} из {}", start + 1, end, rows.len()));
                        }
                    }
                    ServiceScreen::Profiles => {
                        if state.profiles.is_empty() {
                            info_line(ui, "Профилей нет. Создайте профиль на экране «Очистка» или положите JSON в папку profiles (см. «Обзор»).");
                        }
                        for (index, profile) in state.profiles.iter().enumerate() {
                            let detail = if !profile.valid {
                                format!("ошибка: {}", profile.error.clone().unwrap_or_default())
                            } else if !profile.mismatches.is_empty() {
                                format!("не подходит устройству: {}", profile.mismatches.join("; "))
                            } else if state.device.is_none() {
                                "сначала обновите снимок устройства".to_string()
                            } else if !role_discovery_complete {
                                "не удалось проверить системные роли".to_string()
                            } else {
                                "готов к планированию · Enter — построить план".to_string()
                            };
                            let label = format!("{} · {} пакет(ов)\n{}", profile.name, profile.packages, detail);
                            if service_button(
                                ui,
                                &label,
                                service_index == index,
                                role_discovery_complete
                                    && profile.valid
                                    && profile.mismatches.is_empty(),
                            ) {
                                action = ServiceUiAction::Profile(index);
                            }
                        }
                        if !state.profiles.is_empty() {
                            info_line(ui, "Импортированные профили только проверяются и применяются; создание — из выбранных пакетов.");
                        }
                    }
                    ServiceScreen::Restore => {
                        if state.backups.is_empty() && state.backup_issues.is_empty() {
                            info_line(ui, "Бэкапов пока нет: они создаются автоматически перед каждым отключением.");
                        }
                        for issue in &state.backup_issues {
                            info_line(ui, &format!("Не удалось прочитать бэкап: {issue}"));
                        }
                        for (index, backup) in state.backups.iter().enumerate() {
                            let label = format!(
                                "Бэкап {} · вернуть {} из {} пакетов\nотпечаток {}",
                                backup.created_at,
                                backup.remaining,
                                backup.total,
                                short_hash(&backup.profile_hash)
                            );
                            if service_button(ui, &label, service_index == index, backup.remaining > 0) {
                                action = ServiceUiAction::Restore(index);
                            }
                        }
                        if !state.backups.is_empty() {
                            info_line(ui, "Восстановление возвращает только реально отключённые пакеты и проверяет каждый шаг.");
                        }
                    }
                    ServiceScreen::Log => {
                        ScrollArea::vertical()
                            .id_salt("service-log")
                            .stick_to_bottom(true)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if state.log.is_empty() {
                                    info_line(ui, "Журнал пуст.");
                                }
                                for line in &state.log {
                                    ui.label(
                                        RichText::new(line)
                                            .font(FontId::monospace(15.0))
                                            .color(TEXT_DIM),
                                    );
                                }
                            });
                    }
                }
            });
        let _ = inner;
        if new_offset != self.clean_offset && self.service_screen == ServiceScreen::Clean {
            self.clean_offset = new_offset;
        }
        match action {
            ServiceUiAction::None => {}
            ServiceUiAction::Menu(index) => self.service_menu_action(index),
            ServiceUiAction::Overview(index) => self.service_overview_action(index),
            ServiceUiAction::Clean(index) => {
                self.service_index = index;
                self.service_clean_action(index);
            }
            ServiceUiAction::Profile(index) => {
                self.service_index = index;
                self.service_profile_action(index);
            }
            ServiceUiAction::Restore(index) => {
                self.service_index = index;
                self.service_restore_action(index);
            }
        }
    }
}

fn status_text(status: i32) -> &'static str {
    match status {
        2 => "разрешение выдано",
        1 => "нет разрешения",
        _ => "не запущен",
    }
}

fn status_color(status: i32) -> Color32 {
    match status {
        2 => TEXT_OK,
        1 => TEXT_WARN,
        _ => Color32::from_rgb(235, 130, 130),
    }
}

fn short_hash(value: &str) -> String {
    value.chars().take(16).collect()
}

fn info_line(ui: &mut egui::Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .font(FontId::proportional(17.0))
            .color(TEXT_DIM),
    );
}

fn service_button(ui: &mut egui::Ui, label: &str, selected: bool, enabled: bool) -> bool {
    let color = if enabled { TEXT } else { TEXT_DIM };
    let button = egui::Button::new(
        RichText::new(label)
            .font(FontId::proportional(20.0))
            .color(color),
    )
    .fill(if selected && enabled { ACCENT } else { TILE })
    .min_size(Vec2::new(ui.available_width().min(1000.0), 46.0));
    let response = ui.add(button);
    if selected {
        response.scroll_to_me(Some(Align::Center));
    }
    enabled && response.clicked()
}

impl Q2App {
    fn open_confirmation_if_needed(&mut self) -> bool {
        if self.view != View::Service || self.modal != Modal::None || self.service_state.mutating {
            return false;
        }
        if self.service_state.plan.is_none() {
            self.seen_plan = None;
        }
        if self.service_state.restore.is_none() {
            self.seen_restore = None;
        }
        if let Some(plan) = self.service_state.plan.clone() {
            if self.seen_plan.as_deref() != Some(plan.token.as_str()) {
                self.seen_plan = Some(plan.token.clone());
                self.modal = Modal::Confirm {
                    selected: 0,
                    title: "Подтвердите обратимое отключение".to_string(),
                    message: plan_message(&plan, &self.apps),
                    token: plan.token.clone(),
                    action: ConfirmAction::Apply,
                };
                return true;
            }
        }
        if let Some(restore) = self.service_state.restore.clone() {
            if self.seen_restore.as_deref() != Some(restore.token.as_str()) {
                self.seen_restore = Some(restore.token.clone());
                self.modal = Modal::Confirm {
                    selected: 0,
                    title: "Подтвердите восстановление".to_string(),
                    message: restore_message(&restore, &self.apps),
                    token: restore.token.clone(),
                    action: ConfirmAction::Restore,
                };
                return true;
            }
        }
        false
    }

    fn draw_toast(&mut self, ctx: &egui::Context) {
        if let Some((message, started)) = self.toast.clone() {
            if started.elapsed() < Duration::from_secs(3) {
                egui::Area::new(egui::Id::unique("toast"))
                    .order(egui::Order::Foreground)
                    .anchor(Align2::CENTER_BOTTOM, Vec2::new(0.0, -30.0))
                    .show(ctx, |ui| {
                        Frame::new()
                            .fill(Color32::from_rgb(40, 52, 70))
                            .corner_radius(CornerRadius::same(16))
                            .inner_margin(egui::Margin::symmetric(24, 12))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(&message)
                                        .font(FontId::proportional(19.0))
                                        .color(TEXT),
                                );
                            });
                    });
                ctx.request_repaint_after(Duration::from_millis(250));
            } else {
                self.toast = None;
            }
        }
    }
}

fn app_title(apps: &[AppEntry], package: &str) -> String {
    apps.iter()
        .find(|app| app.package == package)
        .map(|app| app.label.as_str())
        .filter(|label| *label != package)
        .map(|label| format!("{label} ({package})"))
        .unwrap_or_else(|| package.to_string())
}

fn risk_label(risk: &str) -> &str {
    match risk {
        "low" => "низкий",
        "medium" => "средний",
        _ => "не указан",
    }
}

fn plan_message(plan: &PlanView, apps: &[AppEntry]) -> String {
    let mut lines = vec![
        format!("Профиль: {} ({})", plan.profile_name, plan.profile_id),
        format!("Будет обратимо отключено пакетов: {}", plan.items.len()),
        String::new(),
    ];
    for (package, rationale, risk) in &plan.items {
        let tail = if rationale.trim().is_empty() {
            format!(" — риск: {}", risk_label(risk))
        } else {
            format!(" — {rationale} (риск: {})", risk_label(risk))
        };
        lines.push(format!("• {}{tail}", app_title(apps, package)));
    }
    lines.push(String::new());
    lines.push(format!("Код подтверждения: {}", plan.token));
    lines.push("Уровень риска задан автором профиля и сам по себе не подтверждает совместимость с прошивкой.".to_string());
    lines.push(
        "Перед изменениями создаётся бэкап; при ошибке выполняется автоматический откат."
            .to_string(),
    );
    lines.join("\n")
}

fn restore_message(restore: &RestoreView, apps: &[AppEntry]) -> String {
    let mut lines = vec![
        format!("Бэкап: {}", restore.path),
        format!("Будут включены пакеты из бэкапа: {}", restore.changed),
        String::new(),
    ];
    for (package, changed) in &restore.entries {
        if *changed {
            lines.push(format!("• {}", app_title(apps, package)));
        }
    }
    lines.push(String::new());
    lines.push(format!("Код подтверждения: {}", restore.token));
    lines.push(
        "Будут обработаны только пакеты, отмеченные как изменённые в этом бэкапе.".to_string(),
    );
    lines.join("\n")
}

struct Keys {
    left: bool,
    right: bool,
    up: bool,
    down: bool,
    enter: bool,
    escape: bool,
    menu: bool,
    enter_down: bool,
}

impl eframe::App for Q2App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let ctx = &ctx;
        if !self.scale_set {
            let logical_height = ctx.content_rect().height();
            if logical_height > 0.0 {
                let target = (ctx.pixels_per_point() * logical_height / 640.0).clamp(1.0, 2.25);
                if (ctx.pixels_per_point() - target).abs() > 0.02 {
                    ctx.set_pixels_per_point(target);
                }
                self.scale_set = true;
                ctx.request_repaint();
            }
        }
        self.frame_stamp = self.frame_stamp.wrapping_add(1);
        self.poll_channels(ctx);

        let now = Local::now();
        let clock = now.format("%H:%M").to_string();
        if clock != self.clock {
            self.clock = clock;
        }
        let date = format_date(&now);
        if date != self.date {
            self.date = date;
        }

        let focused = ctx.input(|input| input.viewport().focused.unwrap_or(true));
        if focused && !self.was_focused {
            self.pending_refresh = true;
        }
        self.was_focused = focused;
        if self.pending_refresh {
            self.pending_refresh = false;
            if self.view == View::Home {
                self.spawn_catalog(ctx);
            }
        }

        if self.view == View::Service {
            let previous = self.status.value;
            self.status.poll(&self.api, false);
            if previous != self.status.value && self.status.value == 2 {
                self.service.send(Request::Refresh);
            }
        }
        let opened_confirmation = self.open_confirmation_if_needed();

        if self.status.value == -1 && self.view == View::Service {
            self.status.poll(&self.api, true);
        }

        let keys = ctx.input(|input| Keys {
            left: input.key_pressed(Key::ArrowLeft),
            right: input.key_pressed(Key::ArrowRight),
            up: input.key_pressed(Key::ArrowUp),
            down: input.key_pressed(Key::ArrowDown),
            enter: input.key_pressed(Key::Enter),
            escape: input.key_pressed(Key::Escape) || input.key_pressed(Key::BrowserBack),
            menu: input.key_pressed(Key::Menu),
            enter_down: input.key_down(Key::Enter),
        });

        let modal_was_open = self.modal != Modal::None;
        if modal_was_open {
            if !opened_confirmation {
                self.handle_modal_keys(&keys);
            }
            self.enter_down_at = None;
            self.enter_long_handled = false;
        } else if self.view == View::Service {
            self.handle_service_keys(&keys);
        }

        if self.view == View::Home {
            self.normalize_section();
            let rows = self.build_rows();
            let pointer_dragging = ctx.input(|input| input.pointer.primary_down());
            if !modal_was_open {
                if keys.escape {
                    self.flush_focus();
                    self.modal = Modal::BackMenu { selected: 0 };
                } else if keys.menu {
                    self.open_context_menu(&rows);
                } else if !keys.enter && !pointer_dragging {
                    let direction = if keys.down {
                        Some(Direction::Down)
                    } else if keys.up {
                        Some(Direction::Up)
                    } else {
                        None
                    };
                    let next_section = direction
                        .map(|direction| move_section(self.section, direction, rows.available()));
                    if let Some(next) = next_section.filter(|next| *next != self.section) {
                        self.section = next;
                        self.flush_focus();
                    } else {
                        let section = self.section;
                        let index = section.index();
                        let len = rows.items(section).len();
                        if keys.left && self.indices[index] > 0 {
                            self.indices[index] -= 1;
                        } else if keys.right && self.indices[index] + 1 < len {
                            self.indices[index] += 1;
                        }
                    }
                }
            }
            let clicked = self.draw_home(ui, &rows);
            if !modal_was_open {
                if let Some((section, index, item)) = clicked {
                    self.section = section;
                    self.indices[section.index()] = index;
                    self.activate_item(item);
                } else if self.modal == Modal::None && self.view == View::Home {
                    if keys.enter_down {
                        if self.enter_down_at.is_none() {
                            self.enter_down_at = Some(Instant::now());
                            self.enter_long_handled = false;
                        }
                        let elapsed = self
                            .enter_down_at
                            .map(|at| at.elapsed())
                            .unwrap_or_default();
                        if elapsed >= Duration::from_millis(650) && !self.enter_long_handled {
                            self.enter_long_handled = true;
                            self.open_context_menu(&rows);
                        }
                        ctx.request_repaint_after(Duration::from_millis(50));
                    } else if self.enter_down_at.is_some() {
                        let long = self.enter_long_handled;
                        self.enter_down_at = None;
                        self.enter_long_handled = false;
                        if !long {
                            if let Some((_, _, item)) = self.selected_item(&rows) {
                                self.activate_item(item);
                            }
                        }
                    }
                }
            }
        } else {
            self.draw_service(ui, ctx);
        }

        self.draw_modal(ctx);
        self.draw_toast(ctx);

        let seconds_to_minute = 60u64.saturating_sub(now.second() as u64).max(1);
        ctx.request_repaint_after(Duration::from_secs(seconds_to_minute));
        if self.view == View::Service && self.status.value != 2 {
            ctx.request_repaint_after(Duration::from_millis(900));
        }
    }
}

fn draw_row(
    ui: &mut egui::Ui,
    id: &str,
    app: &Q2App,
    items: &[ListItem],
    selected: Option<usize>,
    section: Section,
    draw: &mut TileDraw<'_>,
) -> Option<(Section, usize, ListItem)> {
    let mut clicked = None;
    ScrollArea::horizontal()
        .id_salt(id)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(16.0, 0.0);
                for (index, item) in items.iter().enumerate() {
                    let tile = app.tile_view(*item, draw.textures);
                    let response = draw_tile(ui, &tile, selected == Some(index), draw);
                    if selected == Some(index) {
                        response.scroll_to_me(Some(Align::Center));
                    }
                    if response.clicked() {
                        clicked = Some((section, index, *item));
                    }
                }
            });
        });
    clicked
}

fn draw_tile(
    ui: &mut egui::Ui,
    tile: &TileView<'_>,
    selected: bool,
    draw: &mut TileDraw<'_>,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(TILE_W, TILE_H), Sense::click());
    if !ui.is_rect_visible(rect) {
        return response;
    }
    if tile.kind == TileKind::App && !tile.package.is_empty() {
        draw.used.push(tile.package.to_string());
        if tile.texture.is_none() {
            draw.missing
                .push((tile.package.to_string(), tile.activity.to_string()));
        }
    }
    let highlighted = selected || response.hovered();
    let painter = ui.painter();
    let fill = if highlighted {
        ACCENT
    } else if tile.hidden {
        Color32::from_rgb(19, 24, 33)
    } else {
        TILE
    };
    painter.rect_filled(rect, CornerRadius::same(18), fill);
    if response.hovered() && !selected {
        painter.rect_stroke(
            rect,
            CornerRadius::same(18),
            Stroke::new(1.5, TILE_HOVER),
            StrokeKind::Inside,
        );
    }

    let icon_center = Pos2::new(rect.center().x, rect.top() + 63.0);
    let icon_rect = Rect::from_center_size(icon_center, Vec2::splat(68.0));
    if let Some(texture) = tile.texture {
        painter.image(
            texture,
            icon_rect,
            Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        let circle = match tile.kind {
            TileKind::Service => Color32::from_rgb(40, 92, 150),
            _ => Color32::from_rgb(52, 72, 100),
        };
        painter.circle_filled(icon_center, 30.0, circle);
        match tile.kind {
            TileKind::Settings => {
                for (offset, knob) in [(-11.0, -5.0), (0.0, 8.0), (11.0, -8.0)] {
                    let y = icon_center.y + offset;
                    painter.line_segment(
                        [
                            Pos2::new(icon_center.x - 17.0, y),
                            Pos2::new(icon_center.x + 17.0, y),
                        ],
                        Stroke::new(2.0, TEXT),
                    );
                    painter.circle_filled(Pos2::new(icon_center.x + knob, y), 4.2, circle);
                    painter.circle_stroke(
                        Pos2::new(icon_center.x + knob, y),
                        4.2,
                        Stroke::new(2.0, TEXT),
                    );
                }
            }
            TileKind::Service => {
                painter.text(
                    icon_center,
                    Align2::CENTER_CENTER,
                    "Q2",
                    FontId::proportional(26.0),
                    TEXT,
                );
            }
            TileKind::App => {
                let fallback = tile.label.chars().next().unwrap_or('?').to_string();
                painter.text(
                    icon_center,
                    Align2::CENTER_CENTER,
                    fallback,
                    FontId::proportional(30.0),
                    TEXT,
                );
            }
        }
    }

    let label = truncate_label(tile.label, 22);
    painter.text(
        Pos2::new(rect.center().x, rect.bottom() - 20.0),
        Align2::CENTER_BOTTOM,
        label,
        FontId::proportional(17.0),
        if tile.hidden { TEXT_DIM } else { TEXT },
    );
    if selected {
        painter.rect_stroke(
            rect,
            CornerRadius::same(18),
            Stroke::new(2.5, ACCENT_BORDER),
            StrokeKind::Inside,
        );
    }
    response
}

fn truncate_label(label: &str, max_chars: usize) -> String {
    let mut chars = label.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}
