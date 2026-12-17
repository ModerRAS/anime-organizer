#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod autostart;
#[cfg(windows)]
mod daemon;
#[cfg(windows)]
mod http_client;
#[cfg(windows)]
mod logging;
#[cfg(windows)]
mod win32;

#[cfg(windows)]
pub(crate) const APP_WINDOW_CLASS: &str = "AniorgTrayHiddenWindow";
#[cfg(windows)]
pub(crate) const WM_APP_TRAY: u32 = 0x8000 + 1;
#[cfg(windows)]
pub(crate) const WM_APP_STATUS: u32 = 0x8000 + 2;
#[cfg(windows)]
pub(crate) const WM_APP_NOTIFY: u32 = 0x8000 + 3;
#[cfg(windows)]
pub(crate) const WM_APP_OPEN_WEBUI: u32 = 0x8000 + 4;
#[cfg(windows)]
pub(crate) const WM_APP_STOP: u32 = 0x8000 + 5;
#[cfg(windows)]
pub(crate) const WM_APP_EXIT_READY: u32 = 0x8000 + 6;

fn main() {
    #[cfg(windows)]
    {
        std::process::exit(win32::run());
    }
    #[cfg(not(windows))]
    {
        eprintln!("aniorg-tray is only supported on Windows");
        std::process::exit(1);
    }
}
