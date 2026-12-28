// Only bind compatible packages already staged by Windows. The elevated
// process resolves all arguments against the live PnP snapshot again.
use crate::{config::Result, usb::*};
use std::{mem::size_of, path::Path};
use windows::{
    Win32::{Devices::DeviceAndDriverInstallation::*, UI::WindowsAndMessaging::*},
    core::{BOOL, HRESULT, HSTRING, w},
};
#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteW(
        hwnd: usize,
        op: *const u16,
        file: *const u16,
        args: *const u16,
        cwd: *const u16,
        show: i32,
    ) -> isize;
}
pub fn eligible(r: &Radio) -> bool {
    r.vid_pid().is_some()
        && r.vid_pid() != Some((0x0bda, 0xa728))
        && !r.id.contains("&MI_")
        && !r.id.contains(['"', ' ', '\n', '\r'])
        && !r.id.ends_with('\\')
        && (r.service.eq_ignore_ascii_case("libusb0") || r.service.eq_ignore_ascii_case("BTHUSB"))
}
pub fn launch(id: &str) -> Result<()> {
    let r = target(id)?;
    let exe = HSTRING::from(std::env::current_exe()?.as_os_str());
    let args = HSTRING::from(format!("--driver \"{}\" {}", r.id, r.service));
    let result = unsafe {
        ShellExecuteW(
            0,
            w!("runas").as_ptr(),
            exe.as_ptr(),
            args.as_ptr(),
            std::ptr::null(),
            1,
        )
    };
    if result <= 32 {
        return Err("未获管理员授权，未修改驱动".into());
    }
    Ok(())
}
fn target(id: &str) -> Result<Radio> {
    enumerate()?
        .into_iter()
        .find(|r| r.id == id && eligible(r))
        .ok_or_else(|| "设备已拔出或受保护".into())
}
fn dialog(msg: &str, buttons: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(msg),
            w!("Wireless Mic · 设备驱动"),
            buttons,
        )
    }
}
pub fn elevated(id: &str, service: &str) {
    if let Err(e) = change(id, service) {
        dialog(&e.to_string(), MB_OK | MB_ICONERROR);
    }
}
fn change(id: &str, service: &str) -> Result<()> {
    let r = target(id)?;
    if service != r.service {
        return Err("设备状态已改变，请刷新".into());
    }
    let restore = r.service.eq_ignore_ascii_case("libusb0");
    if restore && crate::ipc::Shared::open(false).is_ok() {
        return Err("请先停止接收".into());
    }
    let mut d = SP_DEVINFO_DATA {
        cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
        ..Default::default()
    };
    let set = DeviceList(unsafe { SetupDiCreateDeviceInfoList(None, None)? });
    unsafe {
        SetupDiOpenDeviceInfoW(set.0, &HSTRING::from(id), None, 0, Some(&mut d))?;
        SetupDiBuildDriverInfoList(set.0, Some(&mut d), SPDIT_COMPATDRIVER)?;
    }
    let mut choices = vec![];
    for i in 0.. {
        let mut driver = SP_DRVINFO_DATA_V2_W {
            cbSize: size_of::<SP_DRVINFO_DATA_V2_W>() as u32,
            ..Default::default()
        };
        if let Err(e) =
            unsafe { SetupDiEnumDriverInfoW(set.0, Some(&d), SPDIT_COMPATDRIVER, i, &mut driver) }
        {
            if e.code() == HRESULT::from_win32(259) {
                break;
            }
            return Err(e.into());
        }
        let mut bytes = [0u64; 4096];
        let detail = bytes.as_mut_ptr().cast::<SP_DRVINFO_DETAIL_DATA_W>();
        unsafe {
            (*detail).cbSize = size_of::<SP_DRVINFO_DETAIL_DATA_W>() as u32;
            SetupDiGetDriverInfoDetailW(
                set.0,
                Some(&d),
                &driver,
                Some(detail),
                size_of_val(&bytes) as u32,
                None,
            )?;
        }
        let path = unsafe { string(&(*detail).InfFileName) };
        let inf = Path::new(&path)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        let provider = string(&driver.ProviderName);
        if (restore && inf == "bth.inf" && provider.eq_ignore_ascii_case("Microsoft"))
            || (!restore
                && provider.eq_ignore_ascii_case("libusb-win32")
                && inf.starts_with("oem")
                && inf.ends_with(".inf"))
        {
            choices.push((driver, inf));
        }
    }
    let (driver, inf) = choices
        .into_iter()
        .max_by_key(|(d, _)| d.DriverVersion)
        .ok_or("Windows 驱动库中没有匹配的目标驱动包。未更改设备。")?;
    let dest = if restore { "BTHUSB" } else { "libusb0" };
    if dialog(
        &format!(
            "仅切换下列设备的驱动？\n\n{}\n{}\n\n{} ({}) → {} ({})\n\n这会中断此适配器的全部蓝牙连接。",
            r.name, id, r.service, r.inf, dest, inf
        ),
        MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
    ) != IDYES
    {
        return Ok(());
    }
    if target(id)?.service != r.service {
        return Err("驱动已改变，请刷新".into());
    }
    let mut reboot = BOOL::default();
    unsafe {
        DiInstallDevice(
            None,
            set.0,
            &d,
            Some(&driver),
            DIINSTALLDEVICE_FLAGS(0),
            Some(&mut reboot),
        )?;
    }
    if reboot.as_bool() {
        dialog("驱动已安装，Windows 请求重新启动。", MB_OK);
        return Ok(());
    }
    for _ in 0..25 {
        std::thread::sleep(std::time::Duration::from_millis(300));
        if target(id).is_ok_and(|v| v.problem == 0 && v.service.eq_ignore_ascii_case(dest)) {
            dialog("已验证设备和驱动状态。", MB_OK);
            return Ok(());
        }
    }
    if enumerate()?
        .iter()
        .any(|q| q.id == id && q.inf.eq_ignore_ascii_case(&inf) && q.problem != 0)
    {
        unsafe {
            DiRollbackDriver(
                set.0,
                &d,
                None,
                DIROLLBACKDRIVER_FLAGS(0),
                Some(&mut reboot),
            )?;
        }
        return Err("设备启动异常，已请求 Windows 回滚。请重新检查设备状态。".into());
    }
    Err("没有确认设备已就绪，请先检查 USB 连接和设备状态。".into())
}
#[test]
fn protect_system_radio() {
    assert!(!eligible(&Radio {
        id: r"USB\VID_0BDA&PID_A728\X".into(),
        service: "BTHUSB".into(),
        ..Default::default()
    }));
}
