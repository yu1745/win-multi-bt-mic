use mic_panel::{
    config::{Paths, Result},
    engine,
    ipc::*,
};
use std::process::{Child, Command};
use windows::{
    Win32::{
        Foundation::*,
        System::{LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
        UI::{Shell::*, WindowsAndMessaging::*},
    },
    core::{HSTRING, PCWSTR, w},
};
use windows_registry::CURRENT_USER;

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const ENTRY: &str = "WinMultiBTMic";
const CLASS: PCWSTR = w!("WinMultiBTMic.Tray.v1");
const EVENT: u32 = WM_APP + 10;
const SHOW: u32 = WM_APP + 11;
const REFRESH: u32 = WM_APP + 12;
use std::sync::atomic::{AtomicU32, Ordering};
static TASKBAR: AtomicU32 = AtomicU32::new(0);
fn command() -> Result<String> {
    Ok(format!(
        "\"{}\" --startup",
        std::env::current_exe()?.display()
    ))
}
pub fn enabled() -> bool {
    CURRENT_USER
        .open(RUN)
        .and_then(|k| k.get_string(ENTRY))
        .is_ok_and(|s| command().is_ok_and(|c| c == s))
}
pub fn startup(on: bool) -> Result<()> {
    let key = CURRENT_USER.create(RUN)?;
    if on {
        key.set_string(ENTRY, command()?)?
    } else if enabled() {
        key.remove_value(ENTRY)?
    }
    Ok(())
}

unsafe extern "system" fn window(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        // Broadcast messages and some shell events are sent directly to
        // the window procedure rather than queued in GetMessage.
        if msg != 0 && msg == TASKBAR.load(Ordering::Relaxed) {
            let _ = PostMessageW(Some(hwnd), REFRESH, WPARAM(0), LPARAM(0));
            return LRESULT(0);
        }
        if msg == EVENT {
            let _ = PostMessageW(Some(hwnd), EVENT, w, l);
            return LRESULT(0);
        }
        if msg == WM_DESTROY {
            PostQuitMessage(0);
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, msg, w, l)
    }
}
unsafe extern "system" fn find(hwnd: HWND, param: LPARAM) -> windows::core::BOOL {
    unsafe {
        let pair = &mut *(param.0 as *mut (u32, HWND));
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == pair.0 && IsWindowVisible(hwnd).as_bool() && GetWindowTextLengthW(hwnd) > 0 {
            pair.1 = hwnd;
            return false.into();
        }
        true.into()
    }
}
fn panel_window(child: &Child) -> HWND {
    find_window(child.id())
}
fn find_window(pid: u32) -> HWND {
    let mut pair = (pid, HWND::default());
    unsafe {
        let _ = EnumWindows(Some(find), LPARAM(&mut pair as *mut _ as isize));
    }
    pair.1
}
fn show_panel(child: &mut Option<Child>) -> Result<()> {
    if let Some(p) = child
        && p.try_wait()?.is_none()
    {
        let h = panel_window(p);
        if !h.is_invalid() {
            unsafe {
                if IsIconic(h).as_bool() {
                    let _ = ShowWindow(h, SW_RESTORE);
                }
                let _ = SetForegroundWindow(h);
            }
        }
        return Ok(());
    }
    *child = Some(
        Command::new(std::env::current_exe()?)
            .arg("--panel")
            .spawn()?,
    );
    Ok(())
}
fn icon(mute: bool) -> Result<HICON> {
    unsafe {
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        let id = PCWSTR(if mute { 2usize } else { 1usize } as *const u16);
        let size = GetSystemMetrics(SM_CXSMICON);
        Ok(HICON(
            LoadImageW(Some(instance), id, IMAGE_ICON, size, size, LR_DEFAULTCOLOR)?.0,
        ))
    }
}
fn status() -> (String, bool) {
    if let Ok(s) = Shared::open(false) {
        let muted = s.get(MUTE) != 0;
        let label = match s.get(STATE) {
            2 if muted => "已静音",
            2 => match s.get(RATE) {
                48000 => "LC3 · 48 kHz",
                16000 => "mSBC · 16 kHz",
                8000 => "CVSD · 8 kHz",
                _ => "接收中",
            },
            3 => "搜索中",
            4 => "正在重试",
            5 => "正在停止",
            _ => "连接中",
        };
        (format!("Wireless Mic · {label}"), muted)
    } else {
        ("Wireless Mic · 已停止".into(), false)
    }
}
fn menu(hwnd: HWND) -> Result<i32> {
    unsafe {
        let m = CreatePopupMenu()?;
        let running = Shared::open(false).ok();
        let muted = running.as_ref().is_some_and(|s| s.get(MUTE) != 0);
        let result = (|| -> Result<i32> {
            AppendMenuW(m, MF_GRAYED, 0, &HSTRING::from(status().0))?;
            AppendMenuW(m, MF_STRING, 1, w!("打开麦克风设置"))?;
            AppendMenuW(
                m,
                MF_STRING,
                2,
                if running.is_some() {
                    w!("停止接收")
                } else {
                    w!("开始接收")
                },
            )?;
            AppendMenuW(
                m,
                if running.is_none() {
                    MF_GRAYED
                } else {
                    MF_STRING
                },
                3,
                if muted {
                    w!("取消静音")
                } else {
                    w!("静音")
                },
            )?;
            AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null())?;
            AppendMenuW(
                m,
                if enabled() { MF_CHECKED } else { MF_STRING },
                4,
                w!("登录时自动启动"),
            )?;
            AppendMenuW(m, MF_STRING, 5, w!("退出并停止接收"))?;
            let mut pt = POINT::default();
            GetCursorPos(&mut pt)?;
            let _ = SetForegroundWindow(hwnd);
            let id = TrackPopupMenu(
                m,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                pt.x,
                pt.y,
                None,
                hwnd,
                None,
            )
            .0;
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            Ok(id)
        })();
        let _ = DestroyMenu(m);
        result
    }
}
pub fn run(paths: &Paths, login: bool) -> Result<()> {
    unsafe {
        let lock = CreateMutexW(None, false, w!("Local\\WinMultiBTMic.Tray.v1"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(lock);
            if !login {
                for _ in 0..30 {
                    if let Ok(h) = FindWindowW(CLASS, PCWSTR::null()) {
                        PostMessageW(Some(h), SHOW, WPARAM(0), LPARAM(0))?;
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
            return Ok(());
        }
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        let class = WNDCLASSW {
            lpfnWndProc: Some(window),
            hInstance: instance,
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(windows::core::Error::from_thread().into());
        }
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS,
            w!("Wireless Mic Tray"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )?;
        let icons = [icon(false)?, icon(true)?];
        let mut info = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE,
            uCallbackMessage: EVENT,
            ..Default::default()
        };
        let taskbar = RegisterWindowMessageW(w!("TaskbarCreated"));
        TASKBAR.store(taskbar, Ordering::Relaxed);
        SetTimer(Some(hwnd), 1, 1000, None);
        let mut child = None;
        if !login || paths.selected().is_empty() {
            show_panel(&mut child)?
        }
        if login && !paths.selected().is_empty() && Shared::open(false).is_err() {
            engine::start()?
        }
        let mut last = String::new();
        let mut msg = MSG::default();
        loop {
            let (label, muted) = status();
            if label != last {
                info.hIcon = icons[muted as usize];
                info.szTip.fill(0);
                for (p, c) in info.szTip.iter_mut().zip(label.encode_utf16()) {
                    *p = c
                }
                let op = if last.is_empty() { NIM_ADD } else { NIM_MODIFY };
                if Shell_NotifyIconW(op, &info).as_bool() {
                    last = label
                } else {
                    last.clear()
                }
            }
            if GetMessageW(&mut msg, None, 0, 0).0 <= 0 {
                break;
            }
            if msg.message == REFRESH || msg.message == taskbar {
                last.clear();
                continue;
            }
            let action = match msg.message {
                SHOW => 1,
                EVENT if msg.lParam.0 as u32 == WM_LBUTTONUP => 1,
                EVENT if msg.lParam.0 as u32 == WM_RBUTTONUP => menu(hwnd).unwrap_or(0),
                WM_CLOSE => 5,
                EVENT | WM_TIMER => 0,
                _ => {
                    DispatchMessageW(&msg);
                    0
                }
            };
            let state = Shared::open(false).ok();
            let result = match action {
                1 => show_panel(&mut child),
                2 => {
                    if let Some(s) = state {
                        s.set(COMMAND, STOP);
                        Ok(())
                    } else if paths.selected().is_empty() {
                        show_panel(&mut child)
                    } else {
                        engine::start()
                    }
                }
                3 => {
                    if let Some(s) = state {
                        s.set(MUTE, 1 - s.get(MUTE).min(1))
                    }
                    Ok(())
                }
                4 => startup(!enabled()),
                5 => break,
                _ => Ok(()),
            };
            if let Err(e) = result {
                MessageBoxW(
                    None,
                    &HSTRING::from(e.to_string()),
                    w!("Wireless Mic"),
                    MB_ICONERROR,
                );
            }
        }
        if let Ok(s) = Shared::open(false) {
            s.set(COMMAND, STOP)
        }
        if let Some(mut p) = child
            && p.try_wait()?.is_none()
        {
            let h = panel_window(&p);
            if !h.is_invalid() {
                let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        let _ = Shell_NotifyIconW(NIM_DELETE, &info);
        for h in icons {
            let _ = DestroyIcon(h);
        }
        let _ = DestroyWindow(hwnd);
        let _ = CloseHandle(lock);
        Ok(())
    }
}

pub fn set_panel_icon() {
    static DONE: std::sync::Once = std::sync::Once::new();
    if DONE.is_completed() {
        return;
    }
    let h = find_window(std::process::id());
    if h.is_invalid() {
        return;
    }
    DONE.call_once(|| unsafe {
        if let Ok(module) = GetModuleHandleW(None) {
            for (kind, metric) in [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)] {
                let px = GetSystemMetrics(metric);
                if let Ok(image) = LoadImageW(
                    Some(HINSTANCE(module.0)),
                    PCWSTR(1usize as *const u16),
                    IMAGE_ICON,
                    px,
                    px,
                    LR_SHARED,
                ) {
                    SendMessageW(
                        h,
                        WM_SETICON,
                        Some(WPARAM(kind as usize)),
                        Some(LPARAM(image.0 as isize)),
                    );
                }
            }
        }
    });
}
