use crate::http_client::{self, Health};
use crate::logging;
use crate::{WM_APP_EXIT_READY, WM_APP_NOTIFY, WM_APP_STATUS};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

const UPDATE_GRACE: Duration = Duration::from_secs(15);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
const HEALTHY_RESET: Duration = Duration::from_secs(30);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
const TICK: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Stopped,
    Starting,
    Running,
    Stopping,
    Restarting,
    PortConflict,
    Error,
}

#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    pub(crate) phase: Phase,
    pub(crate) version: Option<String>,
    pub(crate) detail: String,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            phase: Phase::Starting,
            version: None,
            detail: String::new(),
        }
    }
}

impl Snapshot {
    pub(crate) fn status_label(&self) -> String {
        match self.phase {
            Phase::Stopped => "已停止".to_string(),
            Phase::Starting => "启动中…".to_string(),
            Phase::Running => match &self.version {
                Some(version) => format!("运行中 · v{version}"),
                None => "运行中".to_string(),
            },
            Phase::Stopping => "停止中…".to_string(),
            Phase::Restarting => "重启中…".to_string(),
            Phase::PortConflict => "端口 32145 被占用".to_string(),
            Phase::Error => "异常".to_string(),
        }
    }

    pub(crate) fn tooltip(&self) -> String {
        format!("anime-organizer · {}", self.status_label())
    }

    pub(crate) fn is_running(&self) -> bool {
        self.phase == Phase::Running
    }

    pub(crate) fn can_start(&self) -> bool {
        matches!(
            self.phase,
            Phase::Stopped | Phase::Error | Phase::PortConflict
        )
    }

    pub(crate) fn can_stop(&self) -> bool {
        matches!(self.phase, Phase::Running | Phase::Starting)
    }

    pub(crate) fn can_restart(&self) -> bool {
        matches!(self.phase, Phase::Running | Phase::Stopped | Phase::Error)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Notification {
    pub(crate) title: String,
    pub(crate) message: String,
}

pub(crate) struct Shared {
    snapshot: Mutex<Snapshot>,
    notifications: Mutex<Vec<Notification>>,
    hwnd: AtomicUsize,
}

impl Shared {
    pub(crate) fn new() -> Self {
        Self {
            snapshot: Mutex::new(Snapshot::default()),
            notifications: Mutex::new(Vec::new()),
            hwnd: AtomicUsize::new(0),
        }
    }

    pub(crate) fn set_hwnd(&self, hwnd: HWND) {
        self.hwnd.store(hwnd as usize, Ordering::SeqCst);
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        self.snapshot
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub(crate) fn set_snapshot(&self, phase: Phase, version: Option<String>, detail: String) {
        let changed = {
            let mut snapshot = self
                .snapshot
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let changed =
                snapshot.phase != phase || snapshot.version != version || snapshot.detail != detail;
            if changed {
                snapshot.phase = phase;
                snapshot.version = version;
                snapshot.detail = detail;
            }
            changed
        };
        if changed {
            self.post(WM_APP_STATUS);
        }
    }

    pub(crate) fn notify(&self, title: &str, message: &str) {
        self.notifications
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(Notification {
                title: title.to_string(),
                message: message.to_string(),
            });
        self.post(WM_APP_NOTIFY);
    }

    pub(crate) fn take_notifications(&self) -> Vec<Notification> {
        std::mem::take(
            &mut *self
                .notifications
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        )
    }

    pub(crate) fn post(&self, message: u32) {
        let hwnd = self.hwnd.load(Ordering::SeqCst) as HWND;
        if !hwnd.is_null() {
            unsafe {
                PostMessageW(hwnd, message, 0, 0);
            }
        }
    }

    pub(crate) fn post_exit_ready(&self) {
        self.post(WM_APP_EXIT_READY);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Desired {
    Running,
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrayCommand {
    Start,
    Stop,
    Restart,
    Exit,
}

pub(crate) fn daemon_exe_path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|error| format!("找不到当前程序路径：{error}"))?;
    let directory = exe
        .parent()
        .ok_or_else(|| "当前程序路径没有父目录".to_string())?;
    Ok(directory.join("aniorg.exe"))
}

pub(crate) fn start(hwnd: HWND, shared: Arc<Shared>) -> Sender<TrayCommand> {
    let (sender, receiver) = mpsc::channel();
    shared.set_hwnd(hwnd);
    std::thread::Builder::new()
        .name("aniorg-tray-supervisor".to_string())
        .spawn(move || {
            let daemon_exe = match daemon_exe_path() {
                Ok(path) => path,
                Err(error) => {
                    logging::log_tray(&error);
                    shared.notify("anime-organizer", &error);
                    return;
                }
            };
            let mut supervisor = Supervisor {
                shared,
                daemon_exe,
                desired: Desired::Running,
                child: None,
                child_deadline: None,
                backoff: Duration::from_secs(1),
                next_attempt: Instant::now(),
                healthy_since: None,
                update_grace_until: None,
            };
            supervisor.run(receiver);
        })
        .expect("failed to start daemon supervisor thread");
    sender
}

struct Supervisor {
    shared: Arc<Shared>,
    daemon_exe: PathBuf,
    desired: Desired,
    child: Option<Child>,
    child_deadline: Option<Instant>,
    backoff: Duration,
    next_attempt: Instant,
    healthy_since: Option<Instant>,
    update_grace_until: Option<Instant>,
}

impl Supervisor {
    fn run(&mut self, receiver: Receiver<TrayCommand>) {
        loop {
            match receiver.recv_timeout(TICK) {
                Ok(command) => {
                    if self.handle_command(command) {
                        return;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
            self.tick();
        }
    }

    fn handle_command(&mut self, command: TrayCommand) -> bool {
        match command {
            TrayCommand::Start => {
                self.desired = Desired::Running;
                self.next_attempt = Instant::now();
                self.update_grace_until = None;
                self.backoff = Duration::from_secs(1);
                self.tick();
                false
            }
            TrayCommand::Stop => {
                if !self.stop_requested() {
                    return false;
                }
                self.shared.notify("anime-organizer", "daemon 已停止。");
                false
            }
            TrayCommand::Restart => {
                match self.check_idle_before_stop() {
                    Ok(true) => {}
                    Ok(false) => {
                        self.shared.notify(
                            "有任务正在运行",
                            "请先在 WebUI 等待任务结束或取消任务，再重启 daemon。",
                        );
                        return false;
                    }
                    Err(error) => {
                        self.shared.notify("无法重启 daemon", &error);
                        return false;
                    }
                }
                self.desired = Desired::Stopped;
                self.shared
                    .set_snapshot(Phase::Stopping, None, String::new());
                if let Err(error) = self.stop_current() {
                    logging::log_tray(&format!("重启前停止 daemon 失败：{error}"));
                    self.shared
                        .set_snapshot(Phase::Stopped, None, error.clone());
                    self.shared.notify("重启 daemon 失败", &error);
                    return false;
                }
                self.desired = Desired::Running;
                self.child = None;
                self.child_deadline = None;
                self.healthy_since = None;
                self.update_grace_until = None;
                self.backoff = Duration::from_secs(1);
                self.next_attempt = Instant::now();
                self.shared
                    .set_snapshot(Phase::Starting, None, String::new());
                self.tick();
                self.shared.notify("anime-organizer", "正在重启 daemon。");
                false
            }
            TrayCommand::Exit => {
                match self.check_idle_before_stop() {
                    Ok(true) => {}
                    Ok(false) => {
                        self.shared.notify(
                            "无法退出",
                            "有任务正在运行，请先在 WebUI 等待任务结束或取消任务。",
                        );
                        return false;
                    }
                    Err(error) => {
                        self.shared.notify("无法退出", &error);
                        return false;
                    }
                }
                self.desired = Desired::Stopped;
                self.shared
                    .set_snapshot(Phase::Stopping, None, String::new());
                if let Err(error) = self.stop_current() {
                    logging::log_tray(&format!("退出前停止 daemon 失败：{error}"));
                    self.shared
                        .set_snapshot(Phase::Stopped, None, error.clone());
                    self.shared.notify("退出失败", &error);
                    return false;
                }
                self.shared
                    .set_snapshot(Phase::Stopped, None, String::new());
                self.shared.post_exit_ready();
                true
            }
        }
    }

    fn stop_requested(&mut self) -> bool {
        match self.check_idle_before_stop() {
            Ok(true) => {}
            Ok(false) => {
                self.shared.notify(
                    "有任务正在运行",
                    "请先在 WebUI 等待任务结束或取消任务，再停止 daemon。",
                );
                return false;
            }
            Err(error) => {
                self.shared.notify("无法停止 daemon", &error);
                return false;
            }
        }
        self.desired = Desired::Stopped;
        self.shared
            .set_snapshot(Phase::Stopping, None, String::new());
        if let Err(error) = self.stop_current() {
            logging::log_tray(&format!("停止 daemon 失败：{error}"));
            self.shared
                .set_snapshot(Phase::Stopped, None, error.clone());
            self.shared.notify("停止 daemon 失败", &error);
            return false;
        }
        self.desired = Desired::Stopped;
        self.child = None;
        self.child_deadline = None;
        self.healthy_since = None;
        self.update_grace_until = None;
        self.shared
            .set_snapshot(Phase::Stopped, None, String::new());
        true
    }

    fn check_idle_before_stop(&self) -> Result<bool, String> {
        match http_client::health() {
            Health::Online { .. } => {
                let status = http_client::status()?;
                Ok(status.current_job_id.is_none())
            }
            _ => Ok(true),
        }
    }

    fn stop_current(&mut self) -> Result<(), String> {
        if matches!(http_client::health(), Health::Online { .. }) {
            if let Err(error) = http_client::shutdown() {
                if matches!(http_client::health(), Health::Online { .. }) {
                    return Err(format!("发送停止请求失败：{error}"));
                }
            }
        }
        if self.wait_daemon_stopped(Duration::from_secs(15)) {
            Ok(())
        } else {
            Err("等待 daemon 退出超时".to_string())
        }
    }

    fn wait_daemon_stopped(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let health_down = !matches!(http_client::health(), Health::Online { .. });
            let mut exited = false;
            if let Some(child) = &mut self.child {
                match child.try_wait() {
                    Ok(Some(_)) | Err(_) => exited = true,
                    Ok(None) => {}
                }
            }
            if exited {
                self.child = None;
            }
            if health_down && self.child.is_none() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        match http_client::health() {
            Health::Online { version } => {
                self.reap_child_if_exited();
                self.healthy_since.get_or_insert(now);
                self.update_grace_until = None;
                self.child_deadline = None;
                if self
                    .healthy_since
                    .map(|since| now.duration_since(since) >= HEALTHY_RESET)
                    .unwrap_or(false)
                {
                    self.backoff = Duration::from_secs(1);
                }
                self.shared
                    .set_snapshot(Phase::Running, Some(version), String::new());
            }
            Health::Invalid(reason) => {
                self.reap_child_if_exited();
                if let Some(deadline) = self.child_deadline {
                    if self.child.is_some() && now >= deadline {
                        logging::log_tray("daemon 启动超时，结束子进程并重试");
                        if let Some(child) = &mut self.child {
                            let _ = child.kill();
                            let _ = child.wait();
                        }
                        self.child = None;
                        self.child_deadline = None;
                        self.next_attempt = now + self.backoff;
                        self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
                    }
                }
                self.healthy_since = None;
                self.shared.set_snapshot(
                    Phase::PortConflict,
                    None,
                    format!("端口 32145 被占用或 daemon 未响应：{reason}"),
                );
            }
            Health::Unreachable(_) => {
                let previous = self.shared.snapshot().phase;
                let exited = self.reap_child_if_exited();
                if exited {
                    if previous == Phase::Running || self.healthy_since.is_some() {
                        if self.update_grace_until.is_none() {
                            self.update_grace_until = Some(now + UPDATE_GRACE);
                        }
                    } else {
                        self.next_attempt = now + self.backoff;
                        self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
                    }
                }
                if self.child.is_some() {
                    if let Some(deadline) = self.child_deadline {
                        if now >= deadline {
                            logging::log_tray("daemon 启动超时，结束子进程并重试");
                            if let Some(child) = &mut self.child {
                                let _ = child.kill();
                                let _ = child.wait();
                            }
                            self.child = None;
                            self.child_deadline = None;
                            self.next_attempt = now + self.backoff;
                            self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
                        }
                    }
                }
                if self.desired == Desired::Stopped {
                    self.healthy_since = None;
                    self.update_grace_until = None;
                    self.child_deadline = None;
                    self.shared
                        .set_snapshot(Phase::Stopped, None, String::new());
                    return;
                }
                if previous == Phase::Running && self.update_grace_until.is_none() {
                    self.update_grace_until = Some(now + UPDATE_GRACE);
                }
                self.healthy_since = None;
                if let Some(until) = self.update_grace_until {
                    if now < until {
                        self.shared.set_snapshot(
                            Phase::Restarting,
                            None,
                            "等待 daemon 重启".to_string(),
                        );
                        return;
                    }
                    self.update_grace_until = None;
                }
                if self.child.is_some() {
                    self.shared
                        .set_snapshot(Phase::Starting, None, String::new());
                    return;
                }
                if now < self.next_attempt {
                    self.shared
                        .set_snapshot(Phase::Starting, None, String::new());
                    return;
                }
                match self.spawn_daemon(now) {
                    Ok(()) => {}
                    Err(error) => {
                        logging::log_tray(&error);
                        self.next_attempt = now + self.backoff;
                        self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
                        self.shared.set_snapshot(Phase::Error, None, error.clone());
                        self.shared.notify("daemon 启动失败", &error);
                    }
                }
            }
        }
    }

    fn reap_child_if_exited(&mut self) -> bool {
        let mut message = None;
        if let Some(child) = &mut self.child {
            match child.try_wait() {
                Ok(Some(status)) => message = Some(format!("daemon 子进程退出：{status}")),
                Ok(None) => {}
                Err(error) => message = Some(format!("等待 daemon 子进程失败：{error}")),
            }
        }
        if let Some(message) = message {
            logging::log_tray(&message);
            self.child = None;
            self.child_deadline = None;
            true
        } else {
            false
        }
    }

    fn spawn_daemon(&mut self, now: Instant) -> Result<(), String> {
        if !self.daemon_exe.is_file() {
            return Err(format!("找不到 daemon 程序：{}", self.daemon_exe.display()));
        }
        let log = logging::open_daemon_log()?;
        let error_log = log
            .try_clone()
            .map_err(|error| format!("复制日志句柄失败：{error}"))?;
        let mut command = Command::new(&self.daemon_exe);
        command
            .arg("--daemon")
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(error_log));
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
        let child = command
            .spawn()
            .map_err(|error| format!("启动 {} 失败：{error}", self.daemon_exe.display()))?;
        logging::log_tray(&format!("已启动 daemon 子进程 pid={}", child.id()));
        self.child = Some(child);
        self.child_deadline = Some(now + STARTUP_TIMEOUT);
        self.healthy_since = None;
        self.update_grace_until = None;
        self.shared
            .set_snapshot(Phase::Starting, None, String::new());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_labels_cover_phases() {
        let running = Snapshot {
            phase: Phase::Running,
            version: Some("1.0.0+124".into()),
            detail: String::new(),
        };
        assert_eq!(running.status_label(), "运行中 · v1.0.0+124");
        assert!(running.can_stop());
        assert!(!running.can_start());
        let stopped = Snapshot {
            phase: Phase::Stopped,
            version: None,
            detail: String::new(),
        };
        assert!(stopped.can_start());
        assert!(stopped.can_restart());
        assert!(!stopped.can_stop());
    }
}
