use crate::config::{Paths, Result, json, save};
use serde_json::json;
pub const OPTIONS: [&str; 4] = [
    "自动选择",
    "mSBC  ·  16 kHz",
    "CVSD  ·  8 kHz",
    "LC3  ·  48 kHz",
];
pub fn mini(p: &Paths) -> bool {
    let id = p.selected();
    is_mini(&p.devices(), &id)
}
pub fn is_mini(devices: &[(String, String)], id: &str) -> bool {
    devices
        .iter()
        .any(|(a, n)| a == id && (n == "DJI Mic Mini" || n.starts_with("DJI Mic Mini-")))
}
pub fn try_lc3(preference: usize, failures: u8) -> bool {
    preference == 3 || (preference == 0 && failures < 2)
}
pub fn preference(p: &Paths) -> usize {
    let id = p.selected();
    json(p.at("quality.json"))[id]
        .as_u64()
        .filter(|n| *n < OPTIONS.len() as u64 && (*n != 3 || mini(p)))
        .unwrap_or_default() as usize
}
pub fn change(p: &Paths, index: usize) -> Result<()> {
    let id = p.selected();
    if id.is_empty() || index >= OPTIONS.len() {
        return Err("请先选择设备".into());
    }
    if index == 3 && !mini(p) {
        return Err("LC3 当前仅适用于 DJI Mic Mini".into());
    }
    let mut v = json(p.at("quality.json"));
    v[id] = json!(index);
    save(&p.at("quality.json"), v)
}
pub fn advertised(s: &str) -> Vec<u8> {
    let mut ids: Vec<_> = s
        .split(',')
        .filter_map(|s| s.trim().parse::<u8>().ok())
        .filter(|n| *n > 0)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}
pub fn wide(ids: &[u8], negotiable: bool, preference: usize, fallback: bool) -> bool {
    negotiable && ids.contains(&2) && preference != 2 && !(preference == 0 && fallback)
}
pub fn describe(p: &Paths) -> String {
    let v = json(p.at("capabilities.json"));
    if v["address"] == p.selected() && v["osmo"] == true {
        return "OsmoAudio  ·  LC3  ·  5 毫秒帧".into();
    }
    let Some(ids) = v["codecs"]
        .as_array()
        .filter(|_| v["address"] == p.selected())
    else {
        return "连接后检测设备支持的编码".into();
    };
    let names: Vec<_> = ids
        .iter()
        .map(|n| match n.as_u64() {
            Some(1) => "CVSD".to_owned(),
            Some(2) => "mSBC".to_owned(),
            Some(3) => "LC3-SWB（未启用）".to_owned(),
            _ => format!("ID {n}"),
        })
        .collect();
    format!("设备支持 {}  ·  切换时短暂重连", names.join("、"))
}
#[test]
fn choices() {
    assert!(try_lc3(0, 0) && try_lc3(0, 1));
    assert!(!try_lc3(0, 2));
    assert!(!try_lc3(1, 0) && !try_lc3(2, 0));
    assert!(try_lc3(3, 2));
    let devices = [
        ("A".into(), "DJI Mic Mini-ABCDEF".into()),
        ("B".into(), "DJI Mic Mini 2-ABCDEF".into()),
    ];
    assert!(is_mini(&devices, "A"));
    assert!(!is_mini(&devices, "B"));
    let ids = advertised("1,2, 2,3,x");
    assert_eq!(ids, [1, 2, 3]);
    assert!(wide(&ids, true, 0, false));
    assert!(!wide(&ids, true, 0, true));
    assert!(!wide(&ids, true, 2, false));
    assert!(!wide(&[1], true, 1, false));
    assert!(!wide(&ids, false, 0, false));
}
