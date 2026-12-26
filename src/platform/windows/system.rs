//! Small questions to Windows.

use std::{
    ffi::c_void,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HWND, RECT},
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
            Gdi::{
                GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromWindow,
            },
        },
        Storage::FileSystem::GetDiskFreeSpaceExW,
        System::{
            Com::CoTaskMemFree,
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            Power::{ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState},
            Registry::{
                HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegDeleteKeyValueW,
                RegGetValueW, RegSetKeyValueW,
            },
            SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW, GetLocalTime},
            Threading::GetCurrentProcessId,
        },
        UI::{
            Shell::{FOLDERID_Videos, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellExecuteW},
            WindowsAndMessaging::{
                FindWindowW, GW_HWNDNEXT, GetClassNameW, GetForegroundWindow, GetWindow,
                GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
                SW_RESTORE, SW_SHOWNORMAL, SetForegroundWindow, ShowWindow,
            },
        },
    },
    core::{HSTRING, PCWSTR, PWSTR, w},
};

use super::Target;
use crate::{platform::BACKGROUND, settings::Source};

/// The name of the system on the page.
pub const SYSTEM: &str = "Windows";

/// The clock of pictures and sound in steps of 100 nanoseconds.
pub fn now() -> i64 {
    let (mut count, mut rate) = (0, 0);
    // SAFETY: Both calls write one number and cannot fail since Windows XP.
    unsafe {
        let _ = QueryPerformanceCounter(&mut count);
        let _ = QueryPerformanceFrequency(&mut rate);
    }
    (i128::from(count) * 10_000_000 / i128::from(rate.max(1))) as i64
}

/// Local date and time for a file name.
pub fn stamp() -> String {
    // SAFETY: The call only returns a value.
    let time = unsafe { GetLocalTime() };
    format!(
        "{}-{:02}-{:02} {:02}-{:02}-{:02}",
        time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond
    )
}

/// Free bytes on the disk that holds this path, which may not exist yet.
pub fn free_space(path: &Path) -> Option<u64> {
    let folder = path.ancestors().find(|folder| folder.is_dir())?;
    let name: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    // SAFETY: The name ends with a zero and lives longer than the call.
    unsafe {
        GetDiskFreeSpaceExW(PCWSTR(name.as_ptr()), Some(&mut free), None, None).ok()?;
    }
    Some(free)
}

pub fn videos() -> PathBuf {
    // SAFETY: The returned text is copied and then freed as documented.
    let known = unsafe {
        SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT, None).map(|text| {
            let path = text.to_string();
            CoTaskMemFree(Some(text.0 as *const c_void));
            path
        })
    };
    match known {
        Ok(Ok(path)) => path.into(),
        _ => std::env::home_dir().unwrap_or_default().join("Videos"),
    }
}

pub fn config_folder() -> PathBuf {
    let data = std::env::var_os("APPDATA").map(PathBuf::from);
    data.unwrap_or_else(|| std::env::home_dir().unwrap_or_default())
        .join("AruanREC")
}

pub fn computer() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into())
}

/// The name under which this computer can be found in the home network. It stays
/// the same when the router gives out a new address.
pub fn network_name() -> Option<String> {
    let mut name = [0; 256];
    let mut length = name.len() as u32;
    // SAFETY: The buffer is ours and its length is given.
    unsafe {
        let start = Some(PWSTR(name.as_mut_ptr()));
        GetComputerNameExW(ComputerNameDnsHostname, start, &mut length).ok()?;
    }
    let name = String::from_utf16(&name[..length as usize]).ok()?;
    (!name.is_empty()).then(|| format!("{}.local", name.to_lowercase()))
}

const STARTS: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
/// Here Windows notes which of them the user has switched off in its settings.
const SWITCHES: PCWSTR =
    w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run");
const ENTRY: PCWSTR = w!("AruanREC");

/// Whether the recorder starts together with Windows.
pub fn autostart() -> bool {
    let mut switch = [0u8; 12];
    let mut size = switch.len() as u32;
    // SAFETY: All names end with a zero. The buffer is ours and its size given.
    unsafe {
        let user = HKEY_CURRENT_USER;
        if RegGetValueW(user, STARTS, ENTRY, RRF_RT_REG_SZ, None, None, None).is_err() {
            return false;
        }
        let data = Some(switch.as_mut_ptr().cast());
        let known = RegGetValueW(
            user,
            SWITCHES,
            ENTRY,
            RRF_RT_REG_BINARY,
            None,
            data,
            Some(&mut size),
        );
        // An odd first number means off.
        known.is_err() || switch[0] & 1 == 0
    }
}

pub fn set_autostart(on: bool) -> Result<(), String> {
    let program = std::env::current_exe().map_err(|error| error.to_string())?;
    let command = format!("\"{}\" {BACKGROUND}", program.display());
    let command: Vec<u16> = command.encode_utf16().chain([0]).collect();
    // SAFETY: All texts end with a zero and live longer than the calls.
    let result = unsafe {
        let user = HKEY_CURRENT_USER;
        // Forgets an earlier choice in the settings of Windows.
        let _ = RegDeleteKeyValueW(user, SWITCHES, ENTRY);
        if on {
            let size = size_of_val(&command[..]) as u32;
            let data = Some(command.as_ptr().cast());
            RegSetKeyValueW(user, STARTS, ENTRY, REG_SZ.0, data, size)
        } else {
            match RegDeleteKeyValueW(user, STARTS, ENTRY) {
                ERROR_FILE_NOT_FOUND => ERROR_SUCCESS,
                other => other,
            }
        }
    };
    result.ok().map_err(|error| error.message())
}

/// Opens a folder or a page with the program the user has chosen for it.
pub fn open(target: &str) {
    let target = HSTRING::from(target);
    // SAFETY: Both texts end with a zero and live longer than the call.
    unsafe {
        ShellExecuteW(None, w!("open"), &target, None, None, SW_SHOWNORMAL);
    }
}

/// Shows the page in a window of its own.
///
/// Edge is a part of Windows and can show a page without tabs and address. It
/// gets its own folder, so it does not mix with the browser of the user and
/// everything of it ends when the window is closed.
pub fn open_window(page: &str) {
    // SAFETY: All texts end with a zero and live longer than the calls. A
    // window that disappears in between only makes a call fail.
    unsafe {
        // An Explorer window may show a folder with the same name.
        if let Ok(window) = FindWindowW(w!("Chrome_WidgetWin_1"), w!("AruanREC"))
            && IsWindowVisible(window).as_bool()
        {
            let _ = ShowWindow(window, SW_RESTORE);
            let _ = SetForegroundWindow(window);
            return;
        }
        let data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        let data = data.unwrap_or_else(config_folder).join("AruanREC");
        let options = HSTRING::from(format!(
            "--app={page} --user-data-dir=\"{}\" --window-size=1080,760 \
             --no-first-run --no-default-browser-check --disable-extensions \
             --disable-background-mode --disable-sync",
            data.join("Window").display()
        ));
        let result = ShellExecuteW(
            None,
            w!("open"),
            w!("msedge.exe"),
            &options,
            None,
            SW_SHOWNORMAL,
        );
        // Up to 32 is an error.
        if result.0 as usize <= 32 {
            open(page);
        }
    }
}

/// Keeps the computer from falling asleep. Counts for the calling thread.
pub fn keep_awake(awake: bool) {
    let state = if awake {
        ES_CONTINUOUS | ES_SYSTEM_REQUIRED
    } else {
        ES_CONTINUOUS
    };
    // SAFETY: The call only sets a flag.
    unsafe {
        SetThreadExecutionState(state);
    }
}

/// Finds the window that the user is looking at.
///
/// The recorder itself may be in front because the user has just clicked on
/// it. Then the next window behind it counts.
///
/// Tests name their own window in `ARUANREC_WINDOW`, so that they never record
/// anything else. For the whole screen, that window has to cover it.
pub fn target(source: Source) -> Result<Target, String> {
    if let Some(name) = std::env::var_os("ARUANREC_WINDOW") {
        // SAFETY: The text ends with a zero and lives longer than the call.
        let window = unsafe { FindWindowW(None, &HSTRING::from(&*name)) };
        let window = window.map_err(|_| "The test window is not open")?;
        return Ok(Target {
            // SAFETY: Accepts any handle.
            monitor: unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTOPRIMARY) },
            window: Target::wanted(source).then_some(window),
            title: Some(name.to_string_lossy().into()),
        });
    }
    // SAFETY: Window handles may become invalid at any time. All these calls
    // accept that and report nothing.
    unsafe {
        let mut window = GetForegroundWindow();
        let mut rest = 200;
        while !window.is_invalid() && !is_program(window) && rest > 0 {
            window = GetWindow(window, GW_HWNDNEXT).unwrap_or_default();
            rest -= 1;
        }
        let window = Some(window).filter(|window| !window.is_invalid() && rest > 0);
        let monitor = MonitorFromWindow(window.unwrap_or_default(), MONITOR_DEFAULTTOPRIMARY);
        let single = Target::wanted(source);
        // On the whole screen, only a game that fills it gives the name.
        let named = window.filter(|window| single || fills(*window, monitor));
        Ok(Target {
            monitor,
            window: window.filter(|_| single),
            title: named.map(|window| title(window)),
        })
    }
}

unsafe fn title(window: HWND) -> String {
    let mut text = [0; 256];
    let length = unsafe { GetWindowTextW(window, &mut text) };
    String::from_utf16_lossy(&text[..length.max(0) as usize])
}

unsafe fn is_program(window: HWND) -> bool {
    unsafe {
        let mut process = 0;
        GetWindowThreadProcessId(window, Some(&mut process));
        let mut area = RECT::default();
        let mut hidden = 0u32;
        let _ = DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            (&raw mut hidden).cast(),
            size_of_val(&hidden) as u32,
        );
        if process == GetCurrentProcessId()
            || !IsWindowVisible(window).as_bool()
            || IsIconic(window).as_bool()
            || hidden != 0
            || GetWindowRect(window, &mut area).is_err()
            || area.right - area.left < 200
            || area.bottom - area.top < 150
        {
            return false;
        }
        let mut class = [0; 64];
        let length = GetClassNameW(window, &mut class);
        let class = String::from_utf16_lossy(&class[..length.max(0) as usize]);
        let shell = [
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "Progman",
            "WorkerW",
            "NotifyIconOverflowWindow",
            "TopLevelWindowForOverflowXamlIsland",
            "XamlExplorerHostIslandWindow",
        ];
        let title = title(window);
        // The settings page in the browser carries the name of the recorder.
        !shell.contains(&class.as_str()) && !title.is_empty() && !title.starts_with("AruanREC")
    }
}

unsafe fn fills(window: HWND, monitor: HMONITOR) -> bool {
    let mut area = RECT::default();
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let known = unsafe {
        GetWindowRect(window, &mut area).is_ok() && GetMonitorInfoW(monitor, &mut info).as_bool()
    };
    let screen = info.rcMonitor;
    known
        && area.left <= screen.left
        && area.top <= screen.top
        && area.right >= screen.right
        && area.bottom >= screen.bottom
}
