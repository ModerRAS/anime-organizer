use crate::autostart;
use crate::daemon::{self, Shared, Snapshot, TrayCommand as SupervisorCommand};
use crate::http_client::{self, Health};
use crate::logging;
use crate::{
    APP_WINDOW_CLASS, WM_APP_EXIT_READY, WM_APP_NOTIFY, WM_APP_OPEN_WEBUI, WM_APP_STATUS,
    WM_APP_STOP, WM_APP_TRAY,
};
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::core::PCWSTR;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, SetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW,
    FindWindowW, GetCursorPos, GetMessageW, GetSystemMetrics, LoadCursorW, LoadIconW, LoadImageW,
    MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW,
    SetForegroundWindow, TrackPopupMenuEx, TranslateMessage, IDC_ARROW, IDI_APPLICATION,
    IMAGE_ICON, LR_DEFAULTCOLOR, MB_ICONERROR, MB_OK, MF_CHECKED, MF_DISABLED, MF_GRAYED,
    MF_SEPARATOR, MF_STRING, MSG, SM_CXSMICON, SM_CYSMICON, SW_SHOWNORMAL, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL,
    WM_RBUTTONUP, WNDCLASSEXW,
};

const TRAY_ICON_ID: u32 = 1;
const WEBUI_URL: &str = "http://127.0.0.1:32145/";
const ID_OPEN: usize = 1;
const ID_START: usize = 2;
const ID_STOP: usize = 3;
const ID_RESTART: usize = 4;
const ID_LOGS: usize = 5;
const ID_AUTOSTART: usize = 6;
const ID_EXIT: usize = 7;

struct AppContext {
    shared: Arc<Shared>,
    sender: Sender<SupervisorCommand>,
    hicon: usize,
    taskbar_created: u32,
}

static APP: OnceLock<Mutex<AppContext>> = OnceLock::new();

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn copy_wide<const N: usize>(destination: &mut [u16; N], value: &str) {
    destination.fill(0);
    for (slot, unit) in destination
        .iter_mut()
        .take(N.saturating_sub(1))
        .zip(value.encode_utf16())
    {
        *slot = unit;
    }
}

fn context_clone() -> Option<(Arc<Shared>, Sender<SupervisorCommand>, usize, u32)> {
    let lock = APP.get()?;
    let guard = lock.lock().unwrap_or_else(|error| error.into_inner());
    Some((
        guard.shared.clone(),
        guard.sender.clone(),
        guard.hicon,
        guard.taskbar_created,
    ))
}

pub(crate) fn run() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--version") {
        println!("aniorg-tray {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }
    if args.iter().any(|arg| arg == "--stop") {
        return stop_cli();
    }
    run_tray()
}

fn stop_cli() -> i32 {
    let class = wide(APP_WINDOW_CLASS);
    let existing = unsafe { FindWindowW(class.as_ptr(), null()) };
    if !existing.is_null() {
        unsafe {
            PostMessageW(existing, WM_APP_STOP, 0, 0);
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            let hwnd = unsafe { FindWindowW(class.as_ptr(), null()) };
            let online = matches!(http_client::health(), Health::Online { .. });
            if hwnd.is_null() && !online {
                return 0;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        logging::log_tray("--stop 等待托盘退出超时");
        return 1;
    }
    if matches!(http_client::health(), Health::Online { .. }) {
        if let Err(error) = http_client::shutdown() {
            logging::log_tray(&format!("--stop 发送停止请求失败：{error}"));
            return 1;
        }
    } else {
        return 0;
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if !matches!(http_client::health(), Health::Online { .. }) {
            return 0;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    logging::log_tray("--stop 等待 daemon 退出超时");
    1
}

fn run_tray() -> i32 {
    let mutex_name = wide("Local\\aniorg-tray");
    unsafe { SetLastError(0) };
    let mutex = unsafe { CreateMutexW(null(), 0, mutex_name.as_ptr()) };
    if !mutex.is_null() && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        let class = wide(APP_WINDOW_CLASS);
        let existing = unsafe { FindWindowW(class.as_ptr(), null()) };
        if !existing.is_null() {
            unsafe {
                PostMessageW(existing, WM_APP_OPEN_WEBUI, 0, 0);
            }
        }
        unsafe { CloseHandle(mutex) };
        return 0;
    }
    if let Err(error) = daemon::daemon_exe_path().and_then(|path| {
        if path.is_file() {
            Ok(())
        } else {
            Err(format!("找不到同目录的 aniorg.exe：{}", path.display()))
        }
    }) {
        logging::log_tray(&error);
        show_error_message(&error);
        if !mutex.is_null() {
            unsafe { CloseHandle(mutex) };
        }
        return 1;
    }

    let class_name = wide(APP_WINDOW_CLASS);
    let window_title = wide("anime-organizer");
    let taskbar_created = unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) };
    let icon = load_icon();
    let hinstance = unsafe { GetModuleHandleW(null()) };
    let cursor = unsafe { LoadCursorW(null_mut(), IDC_ARROW) };
    let mut window_class: WNDCLASSEXW = unsafe { std::mem::zeroed() };
    window_class.cbSize = size_of::<WNDCLASSEXW>() as u32;
    window_class.lpfnWndProc = Some(window_proc);
    window_class.hInstance = hinstance;
    window_class.hIcon = icon;
    window_class.hIconSm = icon;
    window_class.hCursor = cursor;
    window_class.lpszClassName = class_name.as_ptr();
    let atom = unsafe { RegisterClassExW(&window_class) };
    if atom == 0 {
        let error = format!("注册托盘窗口类失败（错误 {}）", unsafe {
            GetLastError()
        });
        logging::log_tray(&error);
        show_error_message(&error);
        if !mutex.is_null() {
            unsafe { CloseHandle(mutex) };
        }
        return 1;
    }
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            window_title.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinstance,
            null(),
        )
    };
    if hwnd.is_null() {
        let error = format!("创建托盘隐藏窗口失败（错误 {}）", unsafe {
            GetLastError()
        });
        logging::log_tray(&error);
        show_error_message(&error);
        if !mutex.is_null() {
            unsafe { CloseHandle(mutex) };
        }
        return 1;
    }

    let shared = Arc::new(Shared::new());
    let sender = daemon::start(hwnd, shared.clone());
    let _ = APP.set(Mutex::new(AppContext {
        shared,
        sender,
        hicon: icon as usize,
        taskbar_created,
    }));
    add_tray_icon(hwnd);

    let mut message: MSG = unsafe { std::mem::zeroed() };
    loop {
        let result = unsafe { GetMessageW(&mut message, null_mut(), 0, 0) };
        if result <= 0 {
            break;
        }
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    remove_tray_icon(hwnd);
    logging::log_tray("托盘应用退出");
    if !mutex.is_null() {
        unsafe { CloseHandle(mutex) };
    }
    0
}

fn load_icon() -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
    unsafe {
        let module = GetModuleHandleW(null());
        let cx = GetSystemMetrics(SM_CXSMICON);
        let cy = GetSystemMetrics(SM_CYSMICON);
        let icon = LoadImageW(
            module,
            1usize as PCWSTR,
            IMAGE_ICON,
            cx,
            cy,
            LR_DEFAULTCOLOR,
        ) as windows_sys::Win32::UI::WindowsAndMessaging::HICON;
        if icon.is_null() {
            LoadIconW(null_mut(), IDI_APPLICATION)
        } else {
            icon
        }
    }
}

fn show_error_message(message: &str) {
    let text = wide(message);
    let title = wide("anime-organizer");
    unsafe {
        MessageBoxW(
            null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn notify_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = TRAY_ICON_ID;
    data
}

fn add_tray_icon(hwnd: HWND) {
    let Some((shared, _, hicon, _)) = context_clone() else {
        return;
    };
    let mut data = notify_data(hwnd);
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = WM_APP_TRAY;
    data.hIcon = hicon as _;
    copy_wide(&mut data.szTip, &shared.snapshot().tooltip());
    let added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) };
    if added == 0 {
        logging::log_tray("添加托盘图标失败，等待 TaskbarCreated 重试");
    }
}

fn update_tray_tip(hwnd: HWND) {
    let Some((shared, _, _, _)) = context_clone() else {
        return;
    };
    let mut data = notify_data(hwnd);
    data.uFlags = NIF_TIP;
    copy_wide(&mut data.szTip, &shared.snapshot().tooltip());
    unsafe {
        Shell_NotifyIconW(NIM_MODIFY, &data);
    }
}

fn remove_tray_icon(hwnd: HWND) {
    let data = notify_data(hwnd);
    unsafe {
        Shell_NotifyIconW(NIM_DELETE, &data);
    }
}

fn show_balloons(hwnd: HWND) {
    let Some((shared, _, _, _)) = context_clone() else {
        return;
    };
    for notification in shared.take_notifications() {
        logging::log_tray(&format!("{}: {}", notification.title, notification.message));
        let mut data = notify_data(hwnd);
        data.uFlags = NIF_INFO;
        copy_wide(&mut data.szInfoTitle, &notification.title);
        copy_wide(&mut data.szInfo, &notification.message);
        data.dwInfoFlags = NIIF_INFO;
        unsafe {
            Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }
}

fn append_menu(menu: *mut c_void, flags: u32, id: usize, text: Option<&str>) {
    match text {
        Some(text) => {
            let text = wide(text);
            unsafe {
                AppendMenuW(menu, flags, id, text.as_ptr());
            }
        }
        None => unsafe {
            AppendMenuW(menu, flags, id, null());
        },
    }
}

fn show_popup_menu(hwnd: HWND) {
    let Some((shared, sender, _, _)) = context_clone() else {
        return;
    };
    let snapshot: Snapshot = shared.snapshot();
    let menu = unsafe { CreatePopupMenu() };
    if menu.is_null() {
        return;
    }
    append_menu(
        menu,
        MF_STRING | MF_DISABLED | MF_GRAYED,
        0,
        Some(&format!("状态：{}", snapshot.status_label())),
    );
    append_menu(menu, MF_SEPARATOR, 0, None);
    append_menu(menu, MF_STRING, ID_OPEN, Some("打开 WebUI"));
    append_menu(
        menu,
        if snapshot.can_start() {
            MF_STRING
        } else {
            MF_STRING | MF_DISABLED | MF_GRAYED
        },
        ID_START,
        Some("启动 daemon"),
    );
    append_menu(
        menu,
        if snapshot.can_stop() {
            MF_STRING
        } else {
            MF_STRING | MF_DISABLED | MF_GRAYED
        },
        ID_STOP,
        Some("停止 daemon"),
    );
    append_menu(
        menu,
        if snapshot.can_restart() {
            MF_STRING
        } else {
            MF_STRING | MF_DISABLED | MF_GRAYED
        },
        ID_RESTART,
        Some("重启 daemon"),
    );
    append_menu(menu, MF_SEPARATOR, 0, None);
    append_menu(menu, MF_STRING, ID_LOGS, Some("打开日志"));
    let autostart_flags = if autostart::is_enabled() {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    };
    append_menu(menu, autostart_flags, ID_AUTOSTART, Some("开机自动启动"));
    append_menu(menu, MF_SEPARATOR, 0, None);
    append_menu(menu, MF_STRING, ID_EXIT, Some("退出"));

    let mut point = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
    unsafe {
        GetCursorPos(&mut point);
        SetForegroundWindow(hwnd);
    }
    let selected = unsafe {
        TrackPopupMenuEx(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            point.x,
            point.y,
            hwnd,
            null(),
        )
    } as usize;
    unsafe {
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
    }

    match selected {
        ID_OPEN => open_webui_request(),
        ID_START => {
            let _ = sender.send(SupervisorCommand::Start);
        }
        ID_STOP => {
            let _ = sender.send(SupervisorCommand::Stop);
        }
        ID_RESTART => {
            let _ = sender.send(SupervisorCommand::Restart);
        }
        ID_LOGS => open_logs(),
        ID_AUTOSTART => {
            let enabled = !autostart::is_enabled();
            if let Err(error) = autostart::set_enabled(enabled) {
                logging::log_tray(&error);
                shared.notify("开机自动启动设置失败", &error);
            }
        }
        ID_EXIT => {
            let _ = sender.send(SupervisorCommand::Exit);
        }
        _ => {}
    }
}

fn open_webui_request() {
    let Some((shared, sender, _, _)) = context_clone() else {
        return;
    };
    if shared.snapshot().is_running() {
        open_url(WEBUI_URL);
        return;
    }
    if shared.snapshot().can_start() {
        let _ = sender.send(SupervisorCommand::Start);
    }
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if matches!(http_client::health(), Health::Online { .. }) {
                open_url(WEBUI_URL);
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        shared.notify("无法打开 WebUI", "daemon 没有在 10 秒内就绪，请查看日志。");
    });
}

fn open_logs() {
    let logs = logging::logs_dir();
    let _ = std::fs::create_dir_all(&logs);
    let file = logging::daemon_log_path();
    let target = if file.is_file() { file } else { logs };
    let target_text = target.to_string_lossy().to_string();
    open_path(&target_text);
}

fn open_url(url: &str) {
    open_path(url);
}

fn open_path(target: &str) {
    let operation = wide("open");
    let target = wide(target);
    let result = unsafe {
        ShellExecuteW(
            null_mut(),
            operation.as_ptr(),
            target.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    if result as isize <= 32 {
        logging::log_tray(&format!("打开失败（ShellExecuteW={}）", result as isize));
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_APP_TRAY {
        let event = (lparam as u32) & 0xFFFF;
        if event == WM_LBUTTONUP || event == WM_LBUTTONDBLCLK {
            open_webui_request();
        } else if event == WM_RBUTTONUP {
            show_popup_menu(hwnd);
        }
        return 0;
    }
    if message == WM_APP_STATUS {
        update_tray_tip(hwnd);
        return 0;
    }
    if message == WM_APP_NOTIFY {
        show_balloons(hwnd);
        return 0;
    }
    if message == WM_APP_OPEN_WEBUI {
        open_webui_request();
        return 0;
    }
    if message == WM_APP_STOP {
        if let Some((_, sender, _, _)) = context_clone() {
            let _ = sender.send(SupervisorCommand::Exit);
        }
        return 0;
    }
    if message == WM_APP_EXIT_READY {
        remove_tray_icon(hwnd);
        PostQuitMessage(0);
        return 0;
    }
    let taskbar_created = context_clone()
        .map(|(_, _, _, message)| message)
        .unwrap_or(0);
    if taskbar_created != 0 && message == taskbar_created {
        add_tray_icon(hwnd);
        return 0;
    }
    if message == WM_DESTROY {
        PostQuitMessage(0);
        return 0;
    }
    DefWindowProcW(hwnd, message, wparam, lparam)
}
