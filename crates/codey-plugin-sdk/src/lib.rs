//! Codey 原生插件 ABI v1。仅可信插件：动态库与宿主拥有相同进程权限。
//! Rust trait 只用于插件内部，跨动态库边界只使用下列 C 布局类型。
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;

pub mod appserver;
pub mod config;
pub mod host;
pub mod lifecycle;
pub mod provider;
pub mod transport;

pub use serde_json;
use serde_json::Value;
use std::{fs, io::Write, path::PathBuf};

pub const ABI_VERSION: u32 = 1;
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

/// 宿主提供的持久目录。目录约定不限制原生代码访问其他位置。
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginContext {
    pub plugin_id: String,
    pub plugin_dir: PathBuf,
    pub data_dir: PathBuf,
    pub log_dir: PathBuf,
}

impl PluginContext {
    /// 写入 plugin.log；最多保留当前文件与一个 1 MiB 备份。
    /// 文件锁保护跨实例轮转；日志忙时返回错误，不阻塞等待。
    pub fn log(&self, event: &str) -> Result<(), String> {
        append_log(&self.log_dir, "plugin.log", event)
    }
}

#[derive(Clone, Copy)]
struct LocalDateTime {
    year: i32,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
    millis: u16,
    offset_seconds: i32,
}

#[cfg(windows)]
fn local_now() -> LocalDateTime {
    #[repr(C)]
    struct SystemTimeWin {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    #[repr(C)]
    struct TzInfo {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: SystemTimeWin,
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: SystemTimeWin,
        daylight_bias: i32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocalTime(lp_system_time: *mut SystemTimeWin);
        fn GetTimeZoneInformation(lp_tz: *mut TzInfo) -> u32;
    }
    let mut st = std::mem::MaybeUninit::<SystemTimeWin>::zeroed();
    let mut tz = std::mem::MaybeUninit::<TzInfo>::zeroed();
    unsafe {
        GetLocalTime(st.as_mut_ptr());
        let tz_id = GetTimeZoneInformation(tz.as_mut_ptr());
        let st = st.assume_init();
        let tz = tz.assume_init();
        let total_bias_min = tz.bias
            + match tz_id {
                1 => tz.standard_bias,
                2 => tz.daylight_bias,
                _ => 0,
            };
        LocalDateTime {
            year: i32::from(st.year),
            month: st.month as u8,
            day: st.day as u8,
            hour: st.hour as u8,
            minute: st.minute as u8,
            second: st.second as u8,
            millis: st.milliseconds,
            offset_seconds: -total_bias_min * 60,
        }
    }
}

#[cfg(not(windows))]
fn local_now() -> LocalDateTime {
    let dur = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = dur.as_secs() as i64;
    let millis = dur.subsec_millis() as u16;
    #[cfg(unix)]
    {
        #[repr(C)]
        struct Tm {
            tm_sec: i32,
            tm_min: i32,
            tm_hour: i32,
            tm_mday: i32,
            tm_mon: i32,
            tm_year: i32,
            tm_wday: i32,
            tm_yday: i32,
            tm_isdst: i32,
            tm_gmtoff: isize,
            tm_zone: *const i8,
        }
        unsafe extern "C" {
            fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
        }
        let mut tm = std::mem::MaybeUninit::<Tm>::zeroed();
        let ptr = unsafe { localtime_r(&secs, tm.as_mut_ptr()) };
        if !ptr.is_null() {
            let tm = unsafe { tm.assume_init() };
            return LocalDateTime {
                year: tm.tm_year + 1900,
                month: (tm.tm_mon + 1).clamp(1, 12) as u8,
                day: tm.tm_mday.clamp(1, 31) as u8,
                hour: tm.tm_hour.clamp(0, 23) as u8,
                minute: tm.tm_min.clamp(0, 59) as u8,
                second: tm.tm_sec.clamp(0, 59) as u8,
                millis,
                offset_seconds: tm.tm_gmtoff as i32,
            };
        }
    }
    // UTC fallback
    let days = secs.div_euclid(86_400);
    let sec_of_day = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u8;
    let year = (y + i64::from(month <= 2)) as i32;
    LocalDateTime {
        year,
        month,
        day,
        hour: (sec_of_day / 3_600) as u8,
        minute: ((sec_of_day % 3_600) / 60) as u8,
        second: (sec_of_day % 60) as u8,
        millis,
        offset_seconds: 0,
    }
}

/// 带本地时区与毫秒的标准时间，供文件日志和插件事件复用。
pub fn timestamp_rfc3339() -> String {
    let t = local_now();
    let sign = if t.offset_seconds < 0 { '-' } else { '+' };
    let abs = t.offset_seconds.unsigned_abs();
    let off_h = abs / 3600;
    let off_m = (abs % 3600) / 60;
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}{}{:02}:{:02}",
        t.year, t.month, t.day, t.hour, t.minute, t.second, t.millis, sign, off_h, off_m
    )
}

/// Local log timestamp in the compact format used by plugin.log and events.
pub fn timestamp_log() -> String {
    let t = local_now();
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        t.year, t.month, t.day, t.hour, t.minute, t.second
    )
}

/// 有界事件日志；目录必须由宿主预先创建，不创建或重建目录。
pub fn append_log(directory: &std::path::Path, name: &str, event: &str) -> Result<(), String> {
    static LOG_LOCK: Mutex<()> = Mutex::new(());
    if !matches!(name, "plugin.log" | "host.log") {
        return Err("日志文件名仅支持 plugin.log 或 host.log".into());
    }
    if event.len() > 4096 {
        return Err(format!(
            "事件长度为 {} 字节，超过 4096 字节上限",
            event.len()
        ));
    }
    let _guard = LOG_LOCK.lock().map_err(|_| "日志锁已损坏")?;
    if !fs::symlink_metadata(directory)
        .map_err(|e| format!("读取日志目录失败，{e}"))?
        .is_dir()
    {
        return Err("日志目录必须是普通目录".into());
    }
    let path = directory.join(name);
    let backup = directory.join(format!("{name}.1"));
    let lock_path = directory.join(format!("{name}.lock"));
    let file_size = |file: &std::path::Path| match fs::symlink_metadata(file) {
        Ok(meta) if meta.is_file() => Ok(meta.len()),
        Ok(_) => Err(format!("日志文件必须是普通文件，{}", file.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(format!("读取日志文件属性失败，{}，{e}", file.display())),
    };
    // 宿主和不同版本的插件各有独立的互斥锁，跨实例轮转依靠同一把文件锁。
    file_size(&lock_path)?;
    let mut lock_options = fs::OpenOptions::new();
    lock_options
        .create(true)
        .read(true)
        .write(true)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        lock_options.mode(0o600);
    }
    let lock = lock_options
        .open(lock_path)
        .map_err(|e| format!("打开 {name} 的日志锁失败，{e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = lock
            .metadata()
            .map_err(|e| format!("读取 {name} 的日志锁权限失败，{e}"))?
            .permissions();
        permissions.set_mode(0o600);
        lock.set_permissions(permissions)
            .map_err(|e| format!("设置 {name} 的日志锁权限失败，{e}"))?;
    }
    lock.try_lock()
        .map_err(|e| format!("{name} 正被占用或无法锁定，{e}"))?;
    let timestamp = timestamp_log();
    let line = format!("{timestamp} {}\n", event.replace(['\r', '\n'], " "));
    file_size(&backup)?;
    let current_size = file_size(&path)?;
    if current_size > 0 && current_size + line.len() as u64 > 1024 * 1024 {
        #[cfg(windows)]
        match fs::symlink_metadata(&backup) {
            Ok(_) => {
                fs::remove_file(&backup).map_err(|e| format!("替换 {name} 的日志备份失败，{e}"))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("读取 {name} 的日志备份失败，{e}")),
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let before = fs::symlink_metadata(&path)
                .map_err(|e| format!("读取 {name} 的轮转日志属性失败，{e}"))?;
            if !before.file_type().is_file() {
                return Err(format!("日志文件必须是普通文件，{}", path.display()));
            }
            let opened = fs::File::open(&path)
                .map_err(|e| format!("打开 {name} 的轮转日志失败，{e}"))?;
            let meta = opened
                .metadata()
                .map_err(|e| format!("读取 {name} 的轮转日志元数据失败，{e}"))?;
            if meta.dev() != before.dev() || meta.ino() != before.ino() {
                return Err(format!("轮转期间 {name} 已发生变化"));
            }
            let mut permissions = meta.permissions();
            permissions.set_mode(0o600);
            opened
                .set_permissions(permissions)
                .map_err(|e| format!("设置 {name} 的轮转日志权限失败，{e}"))?;
        }
        fs::rename(&path, &backup).map_err(|e| format!("轮转 {name} 失败，{e}"))?;
    }
    let mut log_options = fs::OpenOptions::new();
    log_options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        log_options.mode(0o600);
    }
    let mut file = log_options
        .open(&path)
        .map_err(|e| format!("打开 {name} 失败，{e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = file
            .metadata()
            .map_err(|e| format!("读取 {name} 的日志权限失败，{e}"))?
            .permissions();
        permissions.set_mode(0o600);
        file.set_permissions(permissions)
            .map_err(|e| format!("设置 {name} 的日志权限失败，{e}"))?;
    }
    file.write_all(line.as_bytes())
        .map_err(|e| format!("追加 {name} 失败，{e}"))
}

#[repr(C)]
pub struct Buffer {
    pub data: *mut u8,
    pub len: usize,
}

impl Default for Buffer {
    fn default() -> Self {
        Self {
            data: std::ptr::null_mut(),
            len: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PluginApiV1 {
    pub abi_version: u32,
    pub struct_size: u32,
    pub create: unsafe extern "C" fn(*const u8, usize, *mut *mut c_void, *mut Buffer) -> i32,
    pub invoke: unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut Buffer) -> i32,
    pub destroy: unsafe extern "C" fn(*mut c_void),
    pub free_buffer: unsafe extern "C" fn(Buffer),
}

pub type EntryPoint = unsafe extern "C" fn() -> *const PluginApiV1;

/// 单个实例的调用被串行化。插件必须在 Drop 中结束自己启动的任务。
pub trait Plugin: Send + 'static + Sized {
    fn create(config: Value, context: PluginContext) -> Result<Self, String>;
    fn invoke(&mut self, method: &str, params: Value) -> Result<Value, String>;
}

unsafe fn read_json(data: *const u8, len: usize) -> Result<Value, String> {
    if len == 0 || len > MAX_MESSAGE_BYTES || data.is_null() {
        return Err("插件消息长度无效".into());
    }
    serde_json::from_slice(unsafe { std::slice::from_raw_parts(data, len) })
        .map_err(|e| e.to_string())
}

fn output(result: Result<Value, String>, out: *mut Buffer) -> i32 {
    if out.is_null() {
        return 1;
    }
    let (code, value) = match result {
        Ok(v) => (0, v),
        Err(e) => (1, serde_json::json!({"error":e})),
    };
    let mut bytes = serde_json::to_vec(&value).unwrap_or_else(|_| b"null".to_vec());
    let code = if bytes.len() > MAX_MESSAGE_BYTES {
        bytes = b"{\"error\":\"plugin output exceeds limit\"}".to_vec();
        1
    } else {
        code
    };
    let bytes = bytes.into_boxed_slice();
    let len = bytes.len();
    let data = Box::into_raw(bytes).cast::<u8>();
    unsafe {
        *out = Buffer { data, len };
    }
    code
}

/// # Safety
/// 输入必须包含 config 与 context；指针须在调用期间有效。
pub unsafe extern "C" fn create<P: Plugin>(
    data: *const u8,
    len: usize,
    instance: *mut *mut c_void,
    out: *mut Buffer,
) -> i32 {
    if instance.is_null() {
        return output(Err("实例输出指针为空".into()), out);
    }
    unsafe {
        *instance = std::ptr::null_mut();
    }
    let result = catch_unwind(AssertUnwindSafe(|| {
        let input = unsafe { read_json(data, len)? };
        let fields = input.as_object().ok_or("初始化参数必须是对象")?;
        if fields.keys().any(|key| key != "config" && key != "context") {
            return Err("初始化参数只允许 config 和 context".into());
        }
        let context = serde_json::from_value(input.get("context").cloned().ok_or("缺少 context")?)
            .map_err(|e| e.to_string())?;
        let plugin = P::create(input.get("config").cloned().ok_or("缺少 config")?, context)?;
        unsafe {
            *instance = Box::into_raw(Box::new(Mutex::new(plugin))).cast();
        }
        Ok(Value::Null)
    }))
    .unwrap_or_else(|_| Err("插件初始化发生 panic".into()));
    output(result, out)
}

/// # Safety
/// instance 必须由同一个插件的 create 返回，且尚未销毁。
pub unsafe extern "C" fn invoke<P: Plugin>(
    instance: *mut c_void,
    data: *const u8,
    len: usize,
    out: *mut Buffer,
) -> i32 {
    let result = catch_unwind(AssertUnwindSafe(|| {
        if instance.is_null() {
            return Err("插件实例为空".into());
        }
        let request = unsafe { read_json(data, len)? };
        let method = request
            .get("method")
            .and_then(Value::as_str)
            .ok_or("缺少 method")?;
        let plugin = unsafe { &*instance.cast::<Mutex<P>>() };
        plugin.lock().map_err(|_| "插件实例锁已损坏")?.invoke(
            method,
            request.get("params").cloned().unwrap_or(Value::Null),
        )
    }))
    .unwrap_or_else(|_| Err("插件调用发生 panic".into()));
    output(result, out)
}

/// # Safety
/// instance 必须由同一个插件的 create 返回，只能销毁一次且不能有并发调用。
pub unsafe extern "C" fn destroy<P: Plugin>(instance: *mut c_void) {
    if !instance.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
            drop(Box::from_raw(instance.cast::<Mutex<P>>()));
        }));
    }
}

/// # Safety
/// buffer 必须由本动态库返回，只能释放一次。宿主不能通过自己的分配器释放它。
pub unsafe extern "C" fn free_buffer(buffer: Buffer) {
    if !buffer.data.is_null() {
        unsafe {
            drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                buffer.data,
                buffer.len,
            )));
        }
    }
}

#[macro_export]
macro_rules! export_plugin {
    ($plugin:ty) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn codey_plugin_entry_v1() -> *const $crate::PluginApiV1 {
            static API: $crate::PluginApiV1 = $crate::PluginApiV1 {
                abi_version: $crate::ABI_VERSION,
                struct_size: std::mem::size_of::<$crate::PluginApiV1>() as u32,
                create: $crate::create::<$plugin>,
                invoke: $crate::invoke::<$plugin>,
                destroy: $crate::destroy::<$plugin>,
                free_buffer: $crate::free_buffer,
            };
            &API
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn logger_does_not_rotate_while_another_instance_holds_the_lock() {
        let root = tempfile::tempdir().unwrap();
        let current = root.path().join("plugin.log");
        fs::write(&current, vec![b'x'; 1024 * 1024]).unwrap();
        let lock = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(root.path().join("plugin.log.lock"))
            .unwrap();
        lock.lock().unwrap();
        assert!(append_log(root.path(), "plugin.log", "blocked").is_err());
        assert_eq!(fs::metadata(&current).unwrap().len(), 1024 * 1024);
        assert!(!root.path().join("plugin.log.1").exists());
        drop(lock);
        append_log(root.path(), "plugin.log", "rotated").unwrap();
        assert_eq!(
            fs::metadata(root.path().join("plugin.log.1"))
                .unwrap()
                .len(),
            1024 * 1024
        );
        assert!(fs::read_to_string(current).unwrap().contains("rotated"));
    }

    struct PanicPlugin;
    impl Plugin for PanicPlugin {
        fn create(_: Value, _: PluginContext) -> Result<Self, String> {
            Ok(Self)
        }
        fn invoke(&mut self, _: &str, _: Value) -> Result<Value, String> {
            panic!("fixture panic")
        }
    }

    #[test]
    fn panic_stays_inside_abi_and_buffers_are_released_by_plugin() {
        let mut instance = std::ptr::null_mut();
        let mut result = Buffer::default();
        let input = br#"{"config":{},"context":{"pluginId":"test","pluginDir":"plugin","dataDir":"data","logDir":"logs"}}"#;
        assert_eq!(
            unsafe {
                create::<PanicPlugin>(input.as_ptr(), input.len(), &mut instance, &mut result)
            },
            0
        );
        unsafe {
            free_buffer(result);
        }
        let input = br#"{"method":"panic","params":null}"#;
        let mut result = Buffer::default();
        assert_eq!(
            unsafe { invoke::<PanicPlugin>(instance, input.as_ptr(), input.len(), &mut result) },
            1
        );
        let value: Value =
            serde_json::from_slice(unsafe { std::slice::from_raw_parts(result.data, result.len) })
                .unwrap();
        assert!(value["error"].as_str().unwrap().contains("panic"));
        unsafe {
            free_buffer(result);
            destroy::<PanicPlugin>(instance);
        }
    }

    #[test]
    fn invalid_input_is_reported_without_creating_instance() {
        let mut instance = std::ptr::null_mut();
        let mut result = Buffer::default();
        assert_eq!(
            unsafe { create::<PanicPlugin>(std::ptr::null(), 10, &mut instance, &mut result) },
            1
        );
        assert!(instance.is_null());
        unsafe {
            free_buffer(result);
        }
    }

    #[test]
    fn initialization_requires_the_complete_envelope_without_extra_fields() {
        let context = serde_json::json!({
            "pluginId": "test", "pluginDir": "plugin", "dataDir": "data", "logDir": "logs"
        });
        for input in [
            serde_json::json!({}),
            serde_json::json!({"config": {}}),
            serde_json::json!({"context": context}),
            serde_json::json!({"config": {}, "context": null}),
            serde_json::json!({"config": {}, "context": {"pluginId": "test"}}),
            serde_json::json!({"config": {}, "context": context, "extra": true}),
            serde_json::json!([]),
        ] {
            let bytes = serde_json::to_vec(&input).unwrap();
            let mut instance = std::ptr::null_mut();
            let mut result = Buffer::default();
            assert_eq!(
                unsafe {
                    create::<PanicPlugin>(bytes.as_ptr(), bytes.len(), &mut instance, &mut result)
                },
                1,
                "{input}"
            );
            assert!(instance.is_null());
            unsafe {
                free_buffer(result);
            }
        }
    }

    #[test]
    fn event_logs_are_bounded_and_do_not_recreate_directories() {
        let temp = tempfile::tempdir().unwrap();
        let current = temp.path().join("plugin.log");
        fs::write(&current, vec![b'x'; 1024 * 1024]).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&current, fs::Permissions::from_mode(0o644)).unwrap();
        }
        append_log(temp.path(), "plugin.log", "rotated\nentry").unwrap();
        let backup = temp.path().join("plugin.log.1");
        assert_eq!(fs::metadata(&backup).unwrap().len(), 1024 * 1024);
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(
            fs::read_to_string(temp.path().join("plugin.log"))
                .unwrap()
                .contains("rotated entry")
        );
        assert!(append_log(temp.path(), "plugin.log", &"x".repeat(4097)).is_err());
        let missing = temp.path().join("missing");
        assert!(append_log(&missing, "plugin.log", "event").is_err());
        assert!(!missing.exists());
    }

    #[test]
    fn event_log_timestamp_uses_compact_local_format() {
        let temp = tempfile::tempdir().unwrap();
        append_log(temp.path(), "plugin.log", "timestamp-check").unwrap();
        let line = fs::read_to_string(temp.path().join("plugin.log")).unwrap();
        let (date, rest) = line.split_once(' ').unwrap();
        assert_eq!(date.len(), 10);
        let time = rest.split_once(' ').unwrap().0;
        assert_eq!(time.len(), 8);
        assert_eq!(&time[2..3], ":");
        assert_eq!(&time[5..6], ":");
    }

    #[cfg(unix)]
    #[test]
    fn event_log_symlinks_are_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let outside = temp.path().join("outside");
        fs::write(&outside, b"preserve").unwrap();
        std::os::unix::fs::symlink(&outside, temp.path().join("plugin.log")).unwrap();
        assert!(append_log(temp.path(), "plugin.log", "event").is_err());
        assert_eq!(fs::read(outside).unwrap(), b"preserve");
    }
}
