//! Прямые JNI-вызовы Android API из Rust. Java-кода в приложении почти нет:
//! PackageManager, Intent, SharedPreferences, Toast, RoleManager и Shizuku
//! вызываются через JNI; Java-мост ShizukuBridge — только для Shizuku SDK.

use std::collections::BTreeMap;

use android_activity::AndroidApp;
use base64::Engine;
use jni::objects::{JClass, JObject, JString, JValue};
use jni::sys::{jint, jobject};
use jni::{JNIEnv, JavaVM};

const SELF_PACKAGE: &str = "local.smartboxq2.launcher";
const ICON_SIZE: usize = 96;
const FLAG_ACTIVITY_NEW_TASK: jint = 0x1000_0000;
const FLAG_ACTIVITY_RESET_TASK_IF_NEEDED: jint = 0x0020_0000;
const BRIDGE_CLASS_NAME: &str = "local.smartboxq2.launcher.ShizukuBridge";

#[derive(Debug, Clone)]
pub struct AppEntry {
    pub package: String,
    pub label: String,
    pub activity: String,
}

#[derive(Debug, Clone)]
pub struct ExecOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Clone)]
pub struct AndroidApi {
    app: AndroidApp,
}

impl AndroidApi {
    pub fn new(app: AndroidApp) -> Self {
        Self { app }
    }

    fn vm(&self) -> JavaVM {
        // SAFETY: `AndroidApp` хранит валидный указатель на JavaVM на всё время жизни приложения.
        unsafe { JavaVM::from_raw(self.app.vm_as_ptr().cast()).expect("valid JavaVM") }
    }

    // SAFETY: activity — валидная глобальная JNI-ссылка, принадлежащая `AndroidApp`.
    fn activity<'a>(&self) -> JObject<'a> {
        unsafe { JObject::from_raw(self.app.activity_as_ptr() as jobject) }
    }

    /// Каталог обмена с ПК: внешний app-specific `.../files/q2`, иначе внутренний.
    pub fn data_root(&self) -> std::path::PathBuf {
        let base = self
            .app
            .external_data_path()
            .or_else(|| self.app.internal_data_path())
            .unwrap_or_else(std::env::temp_dir);
        base.join("q2")
    }

    /// Список приложений без иконок: иконки грузятся лениво в фоне по видимым плиткам.
    pub fn list_apps(&self) -> Vec<AppEntry> {
        let vm = self.vm();
        let Ok(mut env) = vm.attach_current_thread() else {
            return Vec::new();
        };
        let activity = self.activity();
        // Локальные JNI-ссылки в нативном потоке не освобождаются автоматически:
        // ограничиваем кадр, иначе таблица ссылок переполняется на большом списке приложений.
        let result = env.with_local_frame(64, |env| fetch_apps(env, &activity));
        match result {
            Ok(apps) => apps,
            Err(_) => {
                let _ = env.exception_clear();
                Vec::new()
            }
        }
    }

    pub fn load_icon(&self, package: &str, activity_class: &str) -> Option<Vec<u8>> {
        let vm = self.vm();
        let mut env = vm.attach_current_thread().ok()?;
        let activity = self.activity();
        let result = env.with_local_frame(32, |env| -> jni::errors::Result<Option<Vec<u8>>> {
            let package_manager = env
                .call_method(
                    &activity,
                    "getPackageManager",
                    "()Landroid/content/pm/PackageManager;",
                    &[],
                )?
                .l()?;
            let package_string = env.new_string(package)?;
            let class_string = env.new_string(activity_class)?;
            let component = env.new_object(
                "android/content/ComponentName",
                "(Ljava/lang/String;Ljava/lang/String;)V",
                &[
                    JValue::Object(&package_string),
                    JValue::Object(&class_string),
                ],
            )?;
            let drawable = match env
                .call_method(
                    &package_manager,
                    "getActivityIcon",
                    "(Landroid/content/ComponentName;)Landroid/graphics/drawable/Drawable;",
                    &[JValue::Object(&component)],
                )
                .and_then(|value| value.l())
            {
                Ok(drawable) if !drawable.is_null() => drawable,
                _ => {
                    let _ = env.exception_clear();
                    env.call_method(
                        &package_manager,
                        "getApplicationIcon",
                        "(Ljava/lang/String;)Landroid/graphics/drawable/Drawable;",
                        &[JValue::Object(&package_string)],
                    )?
                    .l()?
                }
            };
            load_icon(env, &drawable, ICON_SIZE)
        });
        match result {
            Ok(icon) => icon,
            Err(_) => {
                let _ = env.exception_clear();
                None
            }
        }
    }

    pub fn load_pref(&self, key: &str) -> String {
        let vm = self.vm();
        let Ok(mut env) = vm.attach_current_thread() else {
            return String::new();
        };
        let activity = self.activity();
        let result = env.with_local_frame(16, |env| -> jni::errors::Result<String> {
            let name = env.new_string("launcher")?;
            let prefs = env
                .call_method(
                    &activity,
                    "getSharedPreferences",
                    "(Ljava/lang/String;I)Landroid/content/SharedPreferences;",
                    &[JValue::Object(&name), JValue::Int(0)],
                )?
                .l()?;
            let key = env.new_string(key)?;
            let default = env.new_string("")?;
            let value = env
                .call_method(
                    &prefs,
                    "getString",
                    "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
                    &[JValue::Object(&key), JValue::Object(&default)],
                )?
                .l()?;
            if value.is_null() {
                return Ok(String::new());
            }
            let value = JString::from(value);
            let text = env.get_string(&value)?;
            Ok(text.into())
        });
        match result {
            Ok(value) => value,
            Err(_) => {
                let _ = env.exception_clear();
                String::new()
            }
        }
    }

    pub fn save_pref(&self, key: &str, value: &str) {
        let vm = self.vm();
        let Ok(mut env) = vm.attach_current_thread() else {
            return;
        };
        let activity = self.activity();
        let result = env.with_local_frame(16, |env| -> jni::errors::Result<()> {
            let name = env.new_string("launcher")?;
            let prefs = env
                .call_method(
                    &activity,
                    "getSharedPreferences",
                    "(Ljava/lang/String;I)Landroid/content/SharedPreferences;",
                    &[JValue::Object(&name), JValue::Int(0)],
                )?
                .l()?;
            let editor = env
                .call_method(
                    &prefs,
                    "edit",
                    "()Landroid/content/SharedPreferences$Editor;",
                    &[],
                )?
                .l()?;
            let key = env.new_string(key)?;
            let value = env.new_string(value)?;
            env.call_method(
                &editor,
                "putString",
                "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/SharedPreferences$Editor;",
                &[JValue::Object(&key), JValue::Object(&value)],
            )?;
            env.call_method(&editor, "apply", "()V", &[])?;
            Ok(())
        });
        let _ = jni_clear_on_error(&mut env, result);
    }

    pub fn launch_app(&self, package: &str, activity_class: &str) -> bool {
        let vm = self.vm();
        let Ok(mut env) = vm.attach_current_thread() else {
            return false;
        };
        let activity = self.activity();
        let result = env.with_local_frame(16, |env| -> jni::errors::Result<()> {
            let intent = env.new_object("android/content/Intent", "()V", &[])?;
            let package_string = env.new_string(package)?;
            let class_string = env.new_string(activity_class)?;
            env.call_method(
                &intent,
                "setClassName",
                "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;",
                &[
                    JValue::Object(&package_string),
                    JValue::Object(&class_string),
                ],
            )?;
            env.call_method(
                &intent,
                "addFlags",
                "(I)Landroid/content/Intent;",
                &[JValue::Int(
                    FLAG_ACTIVITY_NEW_TASK | FLAG_ACTIVITY_RESET_TASK_IF_NEEDED,
                )],
            )?;
            env.call_method(
                &activity,
                "startActivity",
                "(Landroid/content/Intent;)V",
                &[JValue::Object(&intent)],
            )?;
            Ok(())
        });
        jni_clear_on_error(&mut env, result).is_some()
    }

    fn start_action(&self, action: &str) -> bool {
        let vm = self.vm();
        let Ok(mut env) = vm.attach_current_thread() else {
            return false;
        };
        let activity = self.activity();
        let result = env.with_local_frame(16, |env| -> jni::errors::Result<()> {
            let action_string = env.new_string(action)?;
            let intent = env.new_object(
                "android/content/Intent",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&action_string)],
            )?;
            env.call_method(
                &intent,
                "addFlags",
                "(I)Landroid/content/Intent;",
                &[JValue::Int(FLAG_ACTIVITY_NEW_TASK)],
            )?;
            env.call_method(
                &activity,
                "startActivity",
                "(Landroid/content/Intent;)V",
                &[JValue::Object(&intent)],
            )?;
            Ok(())
        });
        jni_clear_on_error(&mut env, result).is_some()
    }

    pub fn open_settings(&self) -> bool {
        self.start_action("android.settings.SETTINGS")
    }

    pub fn open_wifi_settings(&self) -> bool {
        self.start_action("android.settings.WIFI_SETTINGS")
    }

    pub fn open_app_settings(&self) -> bool {
        self.start_action("android.settings.APPLICATION_SETTINGS")
    }

    pub fn open_display_settings(&self) -> bool {
        self.start_action("android.settings.DISPLAY_SETTINGS")
    }

    pub fn open_home_settings(&self) -> bool {
        self.start_action("android.settings.HOME_SETTINGS")
    }

    /// Открывает системную карточку приложения «О приложении».
    pub fn open_app_details(&self, package: &str) -> bool {
        let vm = self.vm();
        let Ok(mut env) = vm.attach_current_thread() else {
            return false;
        };
        let activity = self.activity();
        let result = env.with_local_frame(24, |env| -> jni::errors::Result<()> {
            let action = env.new_string("android.settings.APPLICATION_DETAILS_SETTINGS")?;
            let intent = env.new_object(
                "android/content/Intent",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&action)],
            )?;
            let uri_text = env.new_string(format!("package:{package}"))?;
            let uri = env
                .call_static_method(
                    "android/net/Uri",
                    "parse",
                    "(Ljava/lang/String;)Landroid/net/Uri;",
                    &[JValue::Object(&uri_text)],
                )?
                .l()?;
            env.call_method(
                &intent,
                "setData",
                "(Landroid/net/Uri;)Landroid/content/Intent;",
                &[JValue::Object(&uri)],
            )?;
            env.call_method(
                &intent,
                "addFlags",
                "(I)Landroid/content/Intent;",
                &[JValue::Int(FLAG_ACTIVITY_NEW_TASK)],
            )?;
            env.call_method(
                &activity,
                "startActivity",
                "(Landroid/content/Intent;)V",
                &[JValue::Object(&intent)],
            )?;
            Ok(())
        });
        jni_clear_on_error(&mut env, result).is_some()
    }

    /// Пытается открыть системный запрос роли HOME (Android 10+), иначе — настройки Home.
    pub fn request_home_role(&self) -> bool {
        let vm = self.vm();
        let Ok(mut env) = vm.attach_current_thread() else {
            return false;
        };
        let activity = self.activity();
        let role_result = env.with_local_frame(16, |env| -> jni::errors::Result<()> {
            let service = env.new_string("role")?;
            let manager = env
                .call_method(
                    &activity,
                    "getSystemService",
                    "(Ljava/lang/String;)Ljava/lang/Object;",
                    &[JValue::Object(&service)],
                )?
                .l()?;
            if manager.is_null() {
                return Err(jni::errors::Error::NullPtr("RoleManager"));
            }
            let home_role = env.new_string("android.app.role.HOME")?;
            let available = env
                .call_method(
                    &manager,
                    "isRoleAvailable",
                    "(Ljava/lang/String;)Z",
                    &[JValue::Object(&home_role)],
                )?
                .z()?;
            if !available {
                return Err(jni::errors::Error::NullPtr("role unavailable"));
            }
            let request = env
                .call_method(
                    &manager,
                    "createRequestRoleIntent",
                    "(Ljava/lang/String;)Landroid/content/Intent;",
                    &[JValue::Object(&home_role)],
                )?
                .l()?;
            if request.is_null() {
                return Err(jni::errors::Error::NullPtr("role intent"));
            }
            env.call_method(
                &activity,
                "startActivity",
                "(Landroid/content/Intent;)V",
                &[JValue::Object(&request)],
            )?;
            Ok(())
        });
        let opened = jni_clear_on_error(&mut env, role_result).is_some();
        opened || self.open_home_settings()
    }

    #[allow(dead_code)]
    pub fn toast(&self, message: &str) {
        let vm = self.vm();
        let Ok(mut env) = vm.attach_current_thread() else {
            return;
        };
        let activity = self.activity();
        let result = env.with_local_frame(16, |env| -> jni::errors::Result<()> {
            let text = env.new_string(message)?;
            let toast = env
                .call_static_method(
                    "android/widget/Toast",
                    "makeText",
                    "(Landroid/content/Context;Ljava/lang/CharSequence;I)Landroid/widget/Toast;",
                    &[
                        JValue::Object(&activity),
                        JValue::Object(&text),
                        JValue::Int(0),
                    ],
                )?
                .l()?;
            env.call_method(&toast, "show", "()V", &[])?;
            Ok(())
        });
        let _ = jni_clear_on_error(&mut env, result);
    }

    /// Best-effort JNI calls to `ShizukuBridge`: status returns 0 without the Java
    /// class (e.g. a stripped APK build), and every call clears the Java exception
    /// so it never aborts the process.
    fn bridge_static(&self, name: &str, sig: &str, with_string: Option<&str>) -> Option<jint> {
        let vm = self.vm();
        let mut env = vm.attach_current_thread().ok()?;
        let result = env.with_local_frame(8, |env| -> jni::errors::Result<jint> {
            let bridge_class = self.bridge_class(env)?;
            let call = match with_string {
                Some(value) => {
                    let arg = env.new_string(value)?;
                    env.call_static_method(&bridge_class, name, sig, &[JValue::Object(&arg)])?
                }
                None => env.call_static_method(&bridge_class, name, sig, &[])?,
            };
            if sig.ends_with(")V") {
                call.v()?;
                Ok(0)
            } else {
                call.i()
            }
        });
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                log::warn!("Shizuku bridge call {name} failed: {error}");
                let _ = env.exception_describe();
                let _ = env.exception_clear();
                None
            }
        }
    }

    fn bridge_class<'local>(
        &self,
        env: &mut JNIEnv<'local>,
    ) -> jni::errors::Result<JClass<'local>> {
        let activity = self.activity();
        let class_loader = env
            .call_method(
                &activity,
                "getClassLoader",
                "()Ljava/lang/ClassLoader;",
                &[],
            )?
            .l()?;
        let class_name = env.new_string(BRIDGE_CLASS_NAME)?;
        let bridge_class = env
            .call_method(
                &class_loader,
                "loadClass",
                "(Ljava/lang/String;)Ljava/lang/Class;",
                &[JValue::Object(&class_name)],
            )?
            .l()?;
        Ok(JClass::from(bridge_class))
    }

    /// 0 - Shizuku is not running (or the bridge class is missing),
    /// 1 - running without permission, 2 - permission granted.
    pub fn shizuku_status(&self) -> i32 {
        self.bridge_static("status", "()I", None).unwrap_or(0)
    }

    pub fn shizuku_request_permission(&self) -> bool {
        self.bridge_static("requestPermission", "()V", None)
            .is_some()
    }
    /// Запускает argv через Shizuku без shell-строки; вывод декодируется из base64
    /// и обрезается как в ADB-эталоне.
    pub fn shizuku_exec(&self, args: &[&str], timeout_ms: i64) -> Result<ExecOutput, String> {
        let vm = self.vm();
        let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;
        let raw_result = env.with_local_frame(16, |env| -> jni::errors::Result<String> {
            let bridge_class = self.bridge_class(env)?;
            let empty = env.new_string("")?;
            let array =
                env.new_object_array(args.len() as jint, "java/lang/String", JObject::from(empty))?;
            for (index, arg) in args.iter().enumerate() {
                let value = env.new_string(*arg)?;
                env.set_object_array_element(&array, index as jint, &value)?;
            }
            let result = env
                .call_static_method(
                    &bridge_class,
                    "exec",
                    "([Ljava/lang/String;J)Ljava/lang/String;",
                    &[JValue::Object(&array), JValue::Long(timeout_ms)],
                )?
                .l()?;
            if result.is_null() {
                return Err(jni::errors::Error::NullPtr("ShizukuBridge.exec"));
            }
            let string = JString::from(result);
            let value = env.get_string(&string)?;
            Ok(String::from(value))
        });
        let raw = match raw_result {
            Ok(value) => value,
            Err(error) => {
                let _ = env.exception_clear();
                return Err(error.to_string());
            }
        };
        let mut lines = raw.splitn(3, '\n');
        let code: i32 = lines
            .next()
            .and_then(|value| value.trim().parse().ok())
            .ok_or_else(|| "Некорректный ответ ShizukuBridge".to_string())?;
        let decode = |value: &str| -> String {
            base64::engine::general_purpose::STANDARD
                .decode(value.trim())
                .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_string())
                .unwrap_or_default()
        };
        let stdout = decode(lines.next().unwrap_or_default());
        let stderr = decode(lines.next().unwrap_or_default());
        Ok(ExecOutput {
            code,
            stdout,
            stderr,
        })
    }
}

fn jni_clear_on_error<T>(env: &mut JNIEnv<'_>, result: jni::errors::Result<T>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(_) => {
            let _ = env.exception_clear();
            None
        }
    }
}

fn jstring_to_rust(env: &mut JNIEnv<'_>, object: &JObject<'_>) -> Option<String> {
    if object.is_null() {
        return None;
    }
    let string = <&JString>::from(object);
    match env.get_string(string) {
        Ok(value) => Some(value.into()),
        Err(_) => {
            let _ = env.exception_clear();
            None
        }
    }
}

fn fetch_apps(env: &mut JNIEnv<'_>, activity: &JObject<'_>) -> jni::errors::Result<Vec<AppEntry>> {
    let package_manager = env
        .call_method(
            activity,
            "getPackageManager",
            "()Landroid/content/pm/PackageManager;",
            &[],
        )?
        .l()?;

    let mut apps: BTreeMap<String, AppEntry> = BTreeMap::new();
    for category in [
        "android.intent.category.LEANBACK_LAUNCHER",
        "android.intent.category.LAUNCHER",
    ] {
        let action = env.new_string("android.intent.action.MAIN")?;
        let intent = env.new_object(
            "android/content/Intent",
            "(Ljava/lang/String;)V",
            &[JValue::Object(&action)],
        )?;
        let category_string = env.new_string(category)?;
        env.call_method(
            &intent,
            "addCategory",
            "(Ljava/lang/String;)Landroid/content/Intent;",
            &[JValue::Object(&category_string)],
        )?;
        let list = env
            .call_method(
                &package_manager,
                "queryIntentActivities",
                "(Landroid/content/Intent;I)Ljava/util/List;",
                &[JValue::Object(&intent), JValue::Int(0)],
            )?
            .l()?;
        let size = env.call_method(&list, "size", "()I", &[])?.i()?;
        for index in 0..size {
            let entry =
                env.with_local_frame(32, |env| -> jni::errors::Result<Option<AppEntry>> {
                    let resolve = env
                        .call_method(&list, "get", "(I)Ljava/lang/Object;", &[JValue::Int(index)])?
                        .l()?;
                    if resolve.is_null() {
                        return Ok(None);
                    }
                    let activity_info = env
                        .get_field(
                            &resolve,
                            "activityInfo",
                            "Landroid/content/pm/ActivityInfo;",
                        )?
                        .l()?;
                    if activity_info.is_null() {
                        return Ok(None);
                    }
                    let raw_field =
                        env.get_field(&activity_info, "packageName", "Ljava/lang/String;");
                    let package_field = jni_clear_on_error(env, raw_field);
                    let package_obj = match package_field.map(|value| value.l()) {
                        Some(Ok(value)) => Some(value),
                        Some(Err(_)) => {
                            let _ = env.exception_clear();
                            None
                        }
                        None => None,
                    };
                    let package = match package_obj.and_then(|value| jstring_to_rust(env, &value)) {
                        Some(package) if package != SELF_PACKAGE => package,
                        _ => return Ok(None),
                    };
                    if apps.contains_key(&package) {
                        return Ok(None);
                    }
                    let raw_name = env.get_field(&activity_info, "name", "Ljava/lang/String;");
                    let name_field = jni_clear_on_error(env, raw_name);
                    let name_obj = match name_field.map(|value| value.l()) {
                        Some(Ok(value)) => Some(value),
                        Some(Err(_)) => {
                            let _ = env.exception_clear();
                            None
                        }
                        None => None,
                    };
                    let class_name = name_obj
                        .and_then(|value| jstring_to_rust(env, &value))
                        .unwrap_or_default();
                    let raw_label = env.call_method(
                        &resolve,
                        "loadLabel",
                        "(Landroid/content/pm/PackageManager;)Ljava/lang/CharSequence;",
                        &[JValue::Object(&package_manager)],
                    );
                    let label_value = jni_clear_on_error(env, raw_label);
                    let label_char = match label_value.map(|value| value.l()) {
                        Some(Ok(value)) => Some(value),
                        Some(Err(_)) => {
                            let _ = env.exception_clear();
                            None
                        }
                        None => None,
                    };
                    let label_string = label_char.and_then(|label| {
                        let raw = env.call_method(&label, "toString", "()Ljava/lang/String;", &[]);
                        jni_clear_on_error(env, raw)
                    });
                    let label_obj = label_string.and_then(|value| match value.l() {
                        Ok(object) => Some(object),
                        Err(_) => {
                            let _ = env.exception_clear();
                            None
                        }
                    });
                    let label = label_obj
                        .and_then(|value| jstring_to_rust(env, &value))
                        .filter(|label| !label.trim().is_empty())
                        .unwrap_or_else(|| package.clone());
                    Ok(Some(AppEntry {
                        package,
                        label,
                        activity: class_name,
                    }))
                })?;
            if let Some(entry) = entry {
                apps.insert(entry.package.clone(), entry);
            }
        }
    }

    let mut result: Vec<AppEntry> = apps.into_values().collect();
    result.sort_by(|a, b| a.label.to_lowercase().cmp(&b.label.to_lowercase()));
    Ok(result)
}

/// Рисует Drawable в ARGB_8888 Bitmap и копирует пиксели в прямой RGBA-буфер.
fn load_icon(
    env: &mut JNIEnv<'_>,
    drawable: &JObject<'_>,
    size: usize,
) -> jni::errors::Result<Option<Vec<u8>>> {
    if drawable.is_null() {
        return Ok(None);
    }
    let Ok(size_i) = jint::try_from(size) else {
        return Ok(None);
    };
    let bitmap_class = env.find_class("android/graphics/Bitmap")?;
    let config_class = env.find_class("android/graphics/Bitmap$Config")?;
    let config = env
        .get_static_field(
            &config_class,
            "ARGB_8888",
            "Landroid/graphics/Bitmap$Config;",
        )?
        .l()?;
    let bitmap = env
        .call_static_method(
            &bitmap_class,
            "createBitmap",
            "(IILandroid/graphics/Bitmap$Config;)Landroid/graphics/Bitmap;",
            &[
                JValue::Int(size_i),
                JValue::Int(size_i),
                JValue::Object(&config),
            ],
        )?
        .l()?;
    if bitmap.is_null() {
        return Ok(None);
    }
    let canvas_class = match env.find_class("android/graphics/Canvas") {
        Ok(class) => class,
        Err(error) => {
            let _ = env.exception_clear();
            let _ = env.call_method(&bitmap, "recycle", "()V", &[]);
            let _ = env.exception_clear();
            return Err(error);
        }
    };
    let canvas = match env.new_object(
        &canvas_class,
        "(Landroid/graphics/Bitmap;)V",
        &[JValue::Object(&bitmap)],
    ) {
        Ok(canvas) => canvas,
        Err(error) => {
            let _ = env.exception_clear();
            let _ = env.call_method(&bitmap, "recycle", "()V", &[]);
            let _ = env.exception_clear();
            return Err(error);
        }
    };
    let draw_result = (|| -> jni::errors::Result<()> {
        env.call_method(
            drawable,
            "setBounds",
            "(IIII)V",
            &[
                JValue::Int(0),
                JValue::Int(0),
                JValue::Int(size_i),
                JValue::Int(size_i),
            ],
        )?;
        env.call_method(
            drawable,
            "draw",
            "(Landroid/graphics/Canvas;)V",
            &[JValue::Object(&canvas)],
        )?;
        Ok(())
    })();
    if let Err(error) = draw_result {
        let _ = env.exception_clear();
        let _ = env.call_method(&bitmap, "recycle", "()V", &[]);
        let _ = env.exception_clear();
        return Err(error);
    }

    let Some(byte_count) = size
        .checked_mul(size)
        .and_then(|value| value.checked_mul(4))
    else {
        let _ = env.call_method(&bitmap, "recycle", "()V", &[]);
        let _ = env.exception_clear();
        return Ok(None);
    };
    let mut rgba = vec![0_u8; byte_count];
    let copied = (|| -> jni::errors::Result<()> {
        // SAFETY: буфер живёт до конца вызова и не покидает эту функцию.
        let buffer = unsafe { env.new_direct_byte_buffer(rgba.as_mut_ptr(), byte_count)? };
        env.call_method(
            &bitmap,
            "copyPixelsToBuffer",
            "(Ljava/nio/Buffer;)V",
            &[JValue::Object(buffer.as_ref())],
        )?;
        Ok(())
    })();
    let _ = env.exception_clear();
    let _ = env.call_method(&bitmap, "recycle", "()V", &[]);
    let _ = env.exception_clear();
    match copied {
        Ok(()) => Ok(Some(rgba)),
        Err(error) => Err(error),
    }
}
