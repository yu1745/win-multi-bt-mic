use crate::{audio, config::*, ipc::*, usb};
use serde_json::json;
use std::{
    fs,
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    sync::{Arc, atomic::Ordering::Relaxed},
    thread,
    time::{Duration, Instant},
};
use windows_registry::LOCAL_MACHINE;
pub fn endpoint() -> Result<(String, String)> {
    let key =
        LOCAL_MACHINE.open(r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture")?;
    let mut found = vec![];
    for id in key.keys()? {
        let Ok(d) = key.open(&id) else { continue };
        if d.get_u32("DeviceState") != Ok(1) {
            continue;
        }
        let Ok(props) = d.open("Properties") else {
            continue;
        };
        if props
            .get_string("{a8b865dd-2e3d-4094-ad97-e593a70c75d6},8")
            .is_ok_and(|s| s.eq_ignore_ascii_case("VBAudioVACWDM"))
        {
            let name = props.get_string("{a45c254e-df1c-4efd-8020-67d146a850e0},2")?;
            found.push((format!("{{0.0.1.00000000}}.{id}"), name));
        }
    }
    if found.len() != 1 {
        return Err("未找到唯一的 VB-CABLE 录音端点".into());
    }
    Ok(found.remove(0))
}
fn worker(p: &Paths, scan: bool) -> Result<Command> {
    let radios = usb::enumerate()?;
    usb::receiver(&radios)?;
    if !scan {
        endpoint()?;
    }
    let mut cmd = Command::new(std::env::current_exe()?.with_file_name("mic-radio.exe"));
    let address = p.selected();
    if !scan && !valid_address(&address) {
        return Err("请先选择蓝牙麦克风".into());
    }
    let log = p.at("hfp.log");
    if fs::metadata(&log).is_ok_and(|m| m.len() > 2_000_000) {
        let _ = fs::rename(&log, p.at("hfp.old.log"));
    }
    cmd.creation_flags(0x08000000)
        .arg(if scan { "scan" } else { "listen" })
        .current_dir(&p.dir)
        .stdout(Stdio::piped())
        .stdin(Stdio::null())
        .stderr(fs::OpenOptions::new().create(true).append(true).open(log)?);
    Ok(cmd)
}
pub fn start_scan() -> Result<()> {
    Command::new(std::env::current_exe()?)
        .args(["--engine", "--scan"])
        .creation_flags(0x08000000)
        .spawn()?;
    Ok(())
}
pub fn start() -> Result<()> {
    Command::new(std::env::current_exe()?)
        .arg("--engine")
        .creation_flags(0x08000000)
        .spawn()?;
    Ok(())
}
fn session(p: &Paths, s: &Shared, scan: bool, narrow: bool, osmo: bool) -> Result<u32> {
    let _ = fs::remove_file(p.at("stop-worker"));
    let mut cmd = worker(p, scan)?;
    if osmo {
        cmd.arg("--osmo");
    }
    if narrow {
        cmd.arg("--narrow");
    }
    if !scan {
        let _ = fs::remove_file(p.at("capabilities.json"));
    }
    let meter = Arc::new(audio::Meter::default());
    let audio = if scan {
        None
    } else {
        Some(audio::stream(meter.clone())?)
    };
    let mut child = cmd.spawn()?;
    let _job = match Job::track(&child) {
        Ok(j) => j,
        Err(e) => {
            let _ = child.kill();
            return Err(e);
        }
    };
    let stdout = child.stdout.take().unwrap();
    let m = meter.clone();
    let reader = thread::spawn(move || {
        if let Some((stream, tx)) = audio {
            let _ = audio::decode(stdout, tx, &m);
            drop(stream);
            None
        } else {
            serde_json::from_reader::<_, serde_json::Value>(stdout).ok()
        }
    });
    let mut seen = 0;
    let mut last = Instant::now();
    let mut pending = 0;
    loop {
        let command = s.take(COMMAND);
        if command != 0 && pending != STOP {
            pending = command;
            fs::write(p.at("stop-worker"), "stop")?;
            last = Instant::now();
            s.set(STATE, 5);
        }
        if let Some(code) = child.try_wait()? {
            let out = reader.join().ok().flatten();
            if pending != 0 {
                return Ok(pending);
            }
            if scan && code.success() {
                let entries = out.ok_or("扫描未返回设备列表")?;
                let mut names = json(p.at("names.json"));
                for d in entries.as_array().ok_or("蓝牙扫描结果无效")? {
                    if let Some(a) = d["address"].as_str().filter(|s| valid_address(s)) {
                        names[a] = json!(d["name"].as_str().filter(|n| !n.is_empty()).unwrap_or(a));
                    }
                }
                save(&p.at("names.json"), names)?;
                save(&p.at("scan.json"), entries)?;
                return Ok(RECONNECT);
            }
            return Err(format!(
                "{}进程退出 ({code})，请查看 HFP 日志",
                if scan { "扫描" } else { "蓝牙" }
            )
            .into());
        }
        if pending != 0 {
            if last.elapsed().as_secs() > 4 {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(pending);
            }
        } else if scan {
            if last.elapsed().as_secs() > 60 {
                return Err("搜索超时".into());
            }
        } else {
            let frames = meter.frames.load(Relaxed);
            if seen != frames {
                if seen == 0 && crate::routing::follows(p) {
                    if let Err(e) = crate::routing::sync(p, true) {
                        let _ = fs::write(p.at("rename-error.txt"), e.to_string());
                    }
                }
                seen = frames;
                last = Instant::now();
                s.set(STATE, 2)
            }
            if last.elapsed().as_secs() > if seen == 0 { 45 } else { 7 } {
                return Err("蓝牙音频超时".into());
            }
            if meter.failed.load(Relaxed) {
                return Err("WASAPI 输出中断".into());
            }
            meter.gain.store(
                10f32
                    .powf((s.get(GAIN).min(24) as f32 - 12.) / 20.)
                    .to_bits(),
                Relaxed,
            );
            meter.mute.store(s.get(MUTE) != 0, Relaxed);
            s.set(PEAK, meter.peak.swap(0, Relaxed));
            s.set(RATE, meter.rate.load(Relaxed));
            s.set(LOST, meter.lost.load(Relaxed));
            s.set(FRAMES, frames);
            s.set(DROPPED, meter.dropped.load(Relaxed));
        }
        thread::sleep(Duration::from_millis(55));
    }
}
pub fn run(p: &Paths) -> Result<()> {
    let s = Shared::open(true)?;
    s.set(GAIN, 12);
    let mut action = if std::env::args().any(|a| a == "--scan") {
        SCAN
    } else {
        RECONNECT
    };
    let mut narrow = false;
    let mut osmo_failures = 0u8;
    while action != STOP {
        for i in [PEAK, RATE, LOST, FRAMES, DROPPED]
            .into_iter()
            .chain(9..=14)
        {
            s.set(i, 0)
        }
        let _ = fs::remove_file(p.at("error.txt"));
        s.set(STATE, if action == SCAN { 3 } else { 1 });
        let preference = crate::quality::preference(p);
        let osmo = action != SCAN
            && crate::quality::try_lc3(preference, osmo_failures)
            && crate::quality::mini(p);
        action = match session(p, &s, action == SCAN, narrow, osmo) {
            Ok(a) => {
                narrow = false;
                osmo_failures = 0;
                a
            }
            Err(e) => {
                if osmo && preference == 0 {
                    osmo_failures = if s.get(FRAMES) > 1000 {
                        1
                    } else {
                        osmo_failures.saturating_add(1)
                    };
                }
                narrow = action != SCAN
                    && s.get(FRAMES) == 0
                    && !narrow
                    && crate::quality::preference(p) == 0
                    && json(p.at("capabilities.json"))["wide"] == true;
                fs::write(p.at("error.txt"), e.to_string())?;
                s.set(STATE, 4);
                let mut a = RECONNECT;
                for _ in 0..if osmo && preference == 0 { 6 } else { 50 } {
                    let v = s.take(COMMAND);
                    if v != 0 {
                        osmo_failures = 0;
                        a = v;
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
                a
            }
        };
    }
    s.set(STATE, 0);
    Ok(())
}
