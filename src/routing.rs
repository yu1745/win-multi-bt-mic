use crate::{config::*, engine::endpoint};
use std::ffi::c_void;
use windows::{Win32::System::Com::*, core::*};
#[repr(C)]
struct Key {
    fmt: GUID,
    id: u32,
}
#[repr(C)]
struct StringProperty {
    kind: u64,
    value: PCWSTR,
    reserved: usize,
}
// IPolicyConfig is Windows-specific. Use the same IID and property-store
// selector as the local Windows 11 build, and verify every write by ID.
#[repr(C)]
pub struct PolicyVtbl {
    base: IUnknown_Vtbl,
    skip: [usize; 9],
    set: unsafe extern "system" fn(
        *mut c_void,
        PCWSTR,
        i32,
        *const Key,
        *const StringProperty,
    ) -> HRESULT,
}
windows::core::imp::define_interface!(Policy, PolicyVtbl, 0xf8679f50_850a_41cf_9c72_430f290290c8);
fn rename(endpoint_id: &str, name: &str) -> crate::config::Result<()> {
    let target = HSTRING::from(endpoint_id);
    let name = HSTRING::from(name);
    let key = Key {
        fmt: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
        id: 2,
    };
    let value = StringProperty {
        kind: 31,
        value: PCWSTR(name.as_ptr()),
        reserved: 0,
    };
    unsafe {
        let policy: Policy = CoCreateInstance(
            &GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9),
            None,
            CLSCTX_INPROC_SERVER,
        )?;
        (policy.vtable().set)(policy.as_raw(), PCWSTR(target.as_ptr()), 0, &key, &value).ok()?;
    }
    for _ in 0..10 {
        if endpoint().is_ok_and(|(id, n)| id == endpoint_id && n == name.to_string_lossy()) {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
    Err("Windows 未确认音频端点名称".into())
}
pub fn follows(p: &Paths) -> bool {
    json(p.at("routing.json"))["follow"]
        .as_bool()
        .unwrap_or(true)
}
pub fn sync(p: &Paths, enabled: bool) -> crate::config::Result<()> {
    let (id, old) = endpoint()?;
    let saved = json(p.at("routing.json"));
    let original = if saved["id"] == id {
        saved["original"].as_str().unwrap_or(&old)
    } else {
        &old
    };
    let address = p.selected();
    let new = if enabled {
        p.devices()
            .into_iter()
            .find(|d| d.0 == address)
            .map(|d| d.1)
            .filter(|n| {
                !valid_address(n)
                    && !n.chars().any(char::is_control)
                    && n.encode_utf16().count() <= 96
            })
            .unwrap_or_else(|| original.to_owned())
    } else {
        original.to_owned()
    };
    if old != new {
        let target = id.clone();
        let display = new.clone();
        std::thread::spawn(move || {
            unsafe {
                CoInitializeEx(None, COINIT_MULTITHREADED)
                    .ok()
                    .map_err(|e| e.to_string())?;
            }
            let result = rename(&target, &display).map_err(|e| e.to_string());
            unsafe { CoUninitialize() };
            result
        })
        .join()
        .map_err(|_| "音频设置线程退出")??;
    }
    save(
        &p.at("routing.json"),
        serde_json::json!({"id":id,"original":original,"follow":enabled}),
    )
}
