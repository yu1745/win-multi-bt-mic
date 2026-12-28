use windows::{Win32::Devices::DeviceAndDriverInstallation::*, core::*};
use windows_registry::LOCAL_MACHINE;
#[derive(Clone, Debug, Default)]
pub struct Radio {
    pub id: String,
    pub service: String,
    pub name: String,
    pub inf: String,
    pub problem: u32,
}
pub(crate) struct DeviceList(pub HDEVINFO);
impl Drop for DeviceList {
    fn drop(&mut self) {
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}
pub(crate) fn string(buf: &[u16]) -> String {
    String::from_utf16_lossy(buf.split(|c| *c == 0).next().unwrap_or_default())
}
fn prop(set: HDEVINFO, d: &SP_DEVINFO_DATA, p: SETUP_DI_REGISTRY_PROPERTY) -> String {
    let mut buf = [0u8; 4096];
    let mut len = 0;
    if unsafe { SetupDiGetDeviceRegistryPropertyW(set, d, p, None, Some(&mut buf), Some(&mut len)) }
        .is_err()
    {
        return String::new();
    }
    let words: Vec<_> = buf[..len as usize]
        .chunks_exact(2)
        .map(|p| u16::from_le_bytes([p[0], p[1]]))
        .collect();
    String::from_utf16_lossy(&words)
        .trim_end_matches('\0')
        .replace('\0', " ")
}
pub fn enumerate() -> Result<Vec<Radio>> {
    let mut radios = Vec::new();
    unsafe {
        let set = DeviceList(SetupDiGetClassDevsW(
            None,
            w!("USB"),
            None,
            DIGCF_ALLCLASSES | DIGCF_PRESENT,
        )?);
        for i in 0.. {
            let mut d = SP_DEVINFO_DATA {
                cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            if let Err(e) = SetupDiEnumDeviceInfo(set.0, i, &mut d) {
                if e.code() == HRESULT::from_win32(259) {
                    break;
                }
                return Err(e);
            }
            let mut buf = [0; 512];
            SetupDiGetDeviceInstanceIdW(set.0, &d, Some(&mut buf), None)?;
            let id = string(&buf);
            let get = |p| prop(set.0, &d, p);
            if !get(SPDRP_COMPATIBLEIDS)
                .to_ascii_lowercase()
                .contains("class_e0&subclass_01&prot_01")
                && !get(SPDRP_CLASS).eq_ignore_ascii_case("Bluetooth")
            {
                continue;
            }
            let mut name = get(SPDRP_FRIENDLYNAME);
            if name.is_empty() {
                name = get(SPDRP_DEVICEDESC)
            }
            let inf = LOCAL_MACHINE
                .open(format!(
                    r"SYSTEM\CurrentControlSet\Control\Class\{}",
                    get(SPDRP_DRIVER)
                ))
                .and_then(|k| k.get_string("InfPath"))
                .unwrap_or_default();
            let mut problem = CM_PROB::default();
            let mut status = CM_DEVNODE_STATUS_FLAGS::default();
            let cr = CM_Get_DevNode_Status(&mut status, &mut problem, d.DevInst, 0);
            radios.push(Radio {
                id,
                service: get(SPDRP_SERVICE),
                name,
                inf,
                problem: if cr == CR_SUCCESS {
                    problem.0
                } else {
                    u32::MAX
                },
            });
        }
    }
    Ok(radios)
}
pub fn receiver(radios: &[Radio]) -> std::result::Result<&Radio, &'static str> {
    let mut matching = radios
        .iter()
        .filter(|r| r.service.eq_ignore_ascii_case("libusb0") && r.problem == 0);
    let r = matching.next().ok_or("未找到可用的 libusb0 蓝牙接收器")?;
    if matching.next().is_some() {
        return Err("多个专用适配器，请只保留一个");
    }
    Ok(r)
}
impl Radio {
    pub fn vid_pid(&self) -> Option<(u16, u16)> {
        let hw = self.id.split('\\').nth(1)?.to_uppercase();
        let (v, p) = hw.strip_prefix("VID_")?.split_once("&PID_")?;
        Some((
            u16::from_str_radix(v, 16).ok()?,
            u16::from_str_radix(p.split('&').next()?, 16).ok()?,
        ))
    }
}
#[test]
fn isolation() {
    let mut radios = vec![Radio {
        service: "BTHUSB".into(),
        ..Default::default()
    }];
    assert!(receiver(&radios).is_err());
    radios.push(Radio {
        id: r"USB\VID_0a12&PID_0001\123".into(),
        service: "libusb0".into(),
        ..Default::default()
    });
    assert_eq!(receiver(&radios).unwrap().vid_pid(), Some((0xa12, 1)));
    radios.push(radios[1].clone());
    assert!(receiver(&radios).is_err());
}
