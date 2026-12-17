use std::path::Path;
use windows_sys::core::PCWSTR;
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ,
};

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const VALUE_NAME: &str = "AnimeOrganizerTray";

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn open_run_key(access: u32) -> Result<HKEY, String> {
    let subkey = wide(RUN_KEY);
    let mut key: HKEY = std::ptr::null_mut();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr() as PCWSTR,
            0,
            access,
            &mut key,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(format!("打开开机自启注册表项失败（错误 {status}）"));
    }
    Ok(key)
}

pub(crate) fn is_enabled() -> bool {
    let Ok(key) = open_run_key(KEY_QUERY_VALUE) else {
        return false;
    };
    let name = wide(VALUE_NAME);
    let mut size = 0u32;
    let status = unsafe {
        RegQueryValueExW(
            key,
            name.as_ptr() as PCWSTR,
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    unsafe { RegCloseKey(key) };
    status == ERROR_SUCCESS
}

pub(crate) fn set_enabled(enabled: bool) -> Result<(), String> {
    let key = open_run_key(KEY_SET_VALUE | KEY_QUERY_VALUE)?;
    let name = wide(VALUE_NAME);
    let status = if enabled {
        let exe =
            std::env::current_exe().map_err(|error| format!("找不到当前程序路径：{error}"))?;
        let command = quoted_command(&exe);
        let data = wide(&command);
        let bytes: Vec<u8> = data.iter().flat_map(|unit| unit.to_le_bytes()).collect();
        unsafe {
            RegSetValueExW(
                key,
                name.as_ptr() as PCWSTR,
                0,
                REG_SZ,
                bytes.as_ptr(),
                bytes.len() as u32,
            )
        }
    } else {
        unsafe { RegDeleteValueW(key, name.as_ptr() as PCWSTR) }
    };
    unsafe { RegCloseKey(key) };
    if status == ERROR_SUCCESS || (!enabled && status == ERROR_FILE_NOT_FOUND) {
        Ok(())
    } else {
        Err(format!("更新开机自启设置失败（错误 {status}）"))
    }
}

pub(crate) fn quoted_command(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_quotes_paths_with_spaces() {
        let path = Path::new(r"C:\Program Files\anime organizer\aniorg-tray.exe");
        assert_eq!(
            quoted_command(path),
            "\"C:\\Program Files\\anime organizer\\aniorg-tray.exe\""
        );
    }
}
