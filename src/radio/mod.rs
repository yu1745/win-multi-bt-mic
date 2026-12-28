mod ble;
mod osmo;
mod plc;
mod sdp;
mod transport;
use crate::config::*;
use std::{
    io::Write,
    time::{Duration, Instant},
};
use transport::Transport;
fn addr(s: &str) -> Result<[u8; 6]> {
    if !valid_address(s) {
        return Err("无效蓝牙地址".into());
    }
    let mut bytes = [0; 6];
    for (i, v) in s.split(':').rev().enumerate() {
        bytes[i] = u8::from_str_radix(v, 16)?
    }
    Ok(bytes)
}
fn format_addr(b: &[u8]) -> String {
    b.iter()
        .rev()
        .map(|n| format!("{n:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}
fn word(p: &[u8]) -> u16 {
    u16::from_le_bytes([p[0], p[1]])
}
fn take_event(bytes: &mut Vec<u8>) -> Option<Vec<u8>> {
    let len = *bytes.get(1)? as usize + 2;
    (bytes.len() >= len).then(|| bytes.drain(..len).collect())
}
#[test]
fn fragmented_and_combined_events() {
    let mut bytes = vec![62, 2, 1];
    assert!(take_event(&mut bytes).is_none());
    bytes.extend([0, 14, 1, 7]);
    assert_eq!(take_event(&mut bytes).unwrap(), [62, 2, 1, 0]);
    assert_eq!(take_event(&mut bytes).unwrap(), [14, 1, 7]);
}
fn event(t: &mut Transport, ms: i32) -> Result<Vec<u8>> {
    if let Some(v) = take_event(&mut t.event_bytes) {
        return Ok(v);
    }
    let Some(data) = t.event.read(ms)? else {
        return Ok(vec![]);
    };
    // USB transfer has one extra byte for 32-byte LE reports on this adapter.
    let data = if t.event_bytes.is_empty() && data.len() == 33 && data.starts_with(&[62, 30, 2]) {
        &data[..32]
    } else {
        data
    };
    t.event_bytes.extend_from_slice(data);
    t.event.submit(&[])?;
    Ok(take_event(&mut t.event_bytes).unwrap_or_default())
}
fn command(t: &mut Transport, op: u16, args: &[u8]) -> Result<Vec<u8>> {
    t.cmd(op, args)?;
    let start = Instant::now();
    while start.elapsed().as_secs() < 4 {
        let p = event(t, 250)?;
        if p.len() >= 6 && p[0] == 14 && word(&p[3..]) == op {
            if p[5] != 0 {
                return Err(format!("HCI {op:04x} failed {:02x}", p[5]).into());
            }
            return Ok(p[6..].to_vec());
        }
    }
    Err(format!("HCI {op:04x} timeout").into())
}
fn connect(t: &mut Transport, p: &Paths, local: &str, peer: &str) -> Result<u16> {
    let a = addr(peer)?;
    // Allow two full page-scan cycles on a weak link.
    command(t, 0x0c18, &0x4000u16.to_le_bytes())?;
    let mut req = a.to_vec();
    req.extend([0x18, 0xcc, 1, 0, 0, 0, 1]);
    t.cmd(0x0405, &req)?;
    let local = format!("{local}/P");
    let remote = format!("{peer}/P");
    let mut own = json(p.at("bonds.json"));
    let mut handle = 0;
    let start = Instant::now();
    while start.elapsed().as_secs() < 35 {
        let e = event(t, 500)?;
        if e.is_empty() {
            continue;
        }
        eprintln!("link event {:02x}", e[0]);
        match e[0] {
            3 if e.len() >= 13 && e[5..11] == a => {
                if e[2] != 0 {
                    eprintln!("ACL failed status 0x{:02x}", e[2]);
                    return Err(format!("连接失败 {:02x}", e[2]).into());
                }
                handle = word(&e[3..]);
                t.cmd(0x0411, &handle.to_le_bytes())?;
            }
            0x17 if e.get(2..8) == Some(&a) => {
                let s = own[&local][&remote].as_str();
                if let Some(s) = s.filter(|s| s.len() == 32 && s.is_ascii()) {
                    let mut arg = a.to_vec();
                    for i in (0..32).step_by(2) {
                        arg.push(u8::from_str_radix(&s[i..i + 2], 16)?)
                    }
                    t.cmd(0x040b, &arg)?;
                } else {
                    t.cmd(0x040c, &a)?
                }
            }
            0x18 if e.len() >= 25 && e[2..8] == a => {
                own[&local][&remote] = serde_json::json!(
                    e[8..24]
                        .iter()
                        .map(|n| format!("{n:02x}"))
                        .collect::<String>()
                );
                save(&p.at("bonds.json"), own.clone())?;
            }
            0x31 if e.get(2..8) == Some(&a) => t.cmd(0x042b, &[&a[..], &[3, 0, 4]].concat())?,
            0x33 if e.get(2..8) == Some(&a) => t.cmd(0x042c, &a)?,
            6 if e.len() >= 5 && word(&e[3..]) == handle => {
                if e[2] != 0 {
                    return Err(format!("认证失败 {}", e[2]).into());
                }
                t.cmd(0x0413, &[&handle.to_le_bytes()[..], &[1]].concat())?;
            }
            8 if e.len() >= 6 && word(&e[3..]) == handle => {
                if e[2] != 0 || e[5] == 0 {
                    return Err("蓝牙加密失败".into());
                }
                return Ok(handle);
            }
            5 => return Err("蓝牙连接已断开".into()),
            15 if e[2] != 0 => return Err(format!("控制器错误 {}", e[2]).into()),
            _ => {}
        }
    }
    Err("连接超时".into())
}
pub fn run(p: &Paths) -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|v| v == "--v1-file") {
        let file = std::fs::File::open(args.next().ok_or("missing V1 stream file")?)?;
        println!("{}", osmo::inspect(file)?);
        return Ok(());
    }
    let rs = crate::usb::enumerate()?;
    let (v, d) = crate::usb::receiver(&rs)?.vid_pid().ok_or("VID/PID")?;
    let mut t = Transport::open(v, d)?;
    command(&mut t, 0x0c03, &[])?;
    let local = format_addr(&command(&mut t, 0x1009, &[])?);
    eprintln!("HCI reset OK {local}");
    command(
        &mut t,
        0x0c01,
        &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x3f],
    )?;
    command(&mut t, 0x0c56, &[1])?;
    command(&mut t, 0x0c24, &[4, 0x02, 0x60])?;
    let mut name = [0; 248];
    name[..12].copy_from_slice(b"Wireless Mic");
    command(&mut t, 0x0c13, &name)?;
    if std::env::args().any(|a| a == "scan") {
        return discover(&mut t);
    }
    if std::env::args().any(|a| a == "--ble" || a == "--ble-status") {
        let report = ble::probe(&mut t, &p.selected())?;
        println!("{report}");
        return Ok(());
    }
    let handle = connect(&mut t, p, &local, &p.selected())?;
    eprintln!("encrypted ACL ready {handle}");
    let r = if std::env::args().any(|a| a == "--sdp") {
        sdp::probe(&mut t, handle).map(|report| println!("{report}"))
    } else {
        profile(&mut t, handle, p)
    };
    let _ = t.cmd(0x0406, &[&handle.to_le_bytes()[..], &[0x13]].concat());
    std::thread::sleep(Duration::from_millis(250));
    let _ = command(&mut t, 0x0c03, &[]);
    r
}
// A 24-byte USB fragment can straddle two 60-byte air frames. For
// "no data" the controller zero-fills the missing part. Keep the
// adjacent frame only when that boundary is unambiguous.
fn missing_range(status: usize, data: &[u8], offset: usize) -> std::ops::Range<usize> {
    if status == 0 {
        return 0..0;
    }
    if status == 2 && offset == 48 && data.len() == 24 {
        let (a, b) = data.split_at(12);
        match (a == [0; 12], b == [0; 12]) {
            (true, false)
                if b[0] == 1
                    && bt_classic_sbc::msbc::h2_sequence(b[1]).is_some()
                    && b[2] == 0xad =>
            {
                return 0..12;
            }
            (false, true) if a[11] == 0 => return 12..24,
            _ => {}
        }
    }
    0..data.len()
}
#[test]
fn loss_at_air_frame_boundary() {
    let mut data = [0; 24];
    data[12..15].copy_from_slice(&[1, 8, 0xad]);
    assert_eq!(missing_range(2, &data, 48), 0..12);
    assert_eq!(missing_range(1, &data, 48), 0..24);
    assert_eq!(missing_range(2, &data, 0), 0..24);
    data.rotate_left(12);
    assert_eq!(missing_range(2, &data, 48), 12..24);
    assert_eq!(missing_range(2, &[0; 24], 48), 0..24);
}
fn fcs(data: &[u8]) -> u8 {
    let mut v = 255u8;
    for &b in data {
        v ^= b;
        for _ in 0..8 {
            v = if v & 1 != 0 { (v >> 1) ^ 0xe0 } else { v >> 1 }
        }
    }
    255 - v
}
fn frame(addr: u8, ctrl: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vec![addr, ctrl];
    if data.len() < 128 {
        out.push((data.len() * 2 + 1) as u8)
    } else {
        out.push((data.len() * 2) as u8);
        out.push((data.len() >> 7) as u8)
    }
    let crc = fcs(&out[..if ctrl & 0xef == 0xef { 2 } else { out.len() }]);
    out.extend(data);
    out.push(crc);
    out
}
struct Link<'a> {
    t: &'a mut Transport,
    handle: u16,
    cid: u16,
    dlci: u8,
    seq: u8,
    rx: Vec<u8>,
}
impl Link<'_> {
    fn send(&self, cid: u16, data: &[u8]) -> Result<()> {
        let mut out = vec![];
        for n in [
            self.handle | 0x2000,
            data.len() as u16 + 4,
            data.len() as u16,
            cid,
        ] {
            out.extend(n.to_le_bytes());
        }
        out.extend(data);
        self.t.write(&out)
    }
    fn signal(&self, op: u8, id: u8, data: &[u8]) -> Result<()> {
        self.send(1, &[&[op, id, data.len() as u8, 0][..], data].concat())
    }
    fn next(&mut self, deadline: Instant) -> Result<(u16, Vec<u8>)> {
        loop {
            if Instant::now() > deadline {
                return Err("L2CAP timeout".into());
            }
            let ev = event(self.t, 0)?;
            if ev.first() == Some(&5) {
                return Err(format!("ACL disconnected, reason {:?}", ev.get(5)).into());
            }
            if ev.first() == Some(&0x2c) {
                return Ok((0, ev));
            }
            if let Some(data) = self.t.acl.read(8)? {
                let v = data.to_vec();
                self.t.acl.submit(&[])?;
                if v.len() < 4 || word(&v) & 4095 != self.handle {
                    continue;
                }
                if word(&v) & 0x3000 != 0x1000 {
                    self.rx.clear()
                }
                self.rx.extend(&v[4..]);
                if self.rx.len() < 4 || self.rx.len() < word(&self.rx) as usize + 4 {
                    continue;
                }
                let cid = word(&self.rx[2..]);
                let payload = self.rx[4..].to_vec();
                self.rx.clear();
                if cid == 1 && payload.len() >= 4 {
                    let p = &payload[4..];
                    let id = payload[1];
                    match payload[0] {
                        0x0a if p.len() >= 2 => {
                            let mut b = vec![p[0], p[1], 0, 0];
                            match p[0] {
                                2 => b.extend([0; 4]),
                                3 => b.extend([2, 0, 0, 0, 0, 0, 0, 0]),
                                _ => b[2] = 1,
                            }
                            self.signal(11, id, &b)?;
                            continue;
                        }
                        8 => {
                            self.signal(9, id, p)?;
                            continue;
                        }
                        6 => {
                            self.signal(7, id, p)?;
                            if p.len() >= 4 && word(&p[2..]) == self.cid {
                                return Err("L2CAP closed".into());
                            }
                            continue;
                        }
                        2 if p.len() >= 4 => {
                            self.signal(3, id, &[0, 0, p[2], p[3], 2, 0, 0, 0])?;
                            continue;
                        }
                        _ => {}
                    }
                }
                return Ok((cid, payload));
            }
        }
    }
    fn channel(&mut self, psm: u8, local: u8) -> Result<()> {
        self.seq += 1;
        self.signal(2, self.seq, &[psm, 0, local, 0])?;
        let mut configured = false;
        let mut accepted = false;
        let deadline = Instant::now() + Duration::from_secs(8);
        while !(configured && accepted) {
            let (cid, b) = self.next(deadline)?;
            if cid != 1 || b.len() < 8 {
                continue;
            }
            match b[0] {
                3 if b.len() >= 12 && b[6] == local => {
                    if b[8] == 1 {
                        continue;
                    }
                    if b[8] != 0 {
                        return Err("L2CAP rejected".into());
                    }
                    self.cid = word(&b[4..]);
                    self.seq += 1;
                    self.signal(4, self.seq, &[b[4], b[5], 0, 0, 1, 2, 0, 4])?;
                }
                4 if b[4] == local => {
                    self.signal(
                        5,
                        b[1],
                        &[&self.cid.to_le_bytes()[..], &[0, 0, 0, 0]].concat(),
                    )?;
                    configured = true;
                }
                5 if b.len() >= 10 && word(&b[8..]) == 0 => accepted = true,
                _ => {}
            }
        }
        Ok(())
    }
    fn rf(&self, addr: u8, ctrl: u8, data: &[u8]) -> Result<()> {
        self.send(self.cid, &frame(addr, ctrl, data))
    }
    fn at(&self, s: &str) -> Result<()> {
        self.rf(self.dlci * 4 + 3, 0xef, format!("\r\n{s}\r\n").as_bytes())
    }
    fn negotiate(&mut self, paths: &Paths, control_only: bool) -> Result<bool> {
        self.channel(1, 64)?;
        self.send(
            self.cid,
            &[
                6, 0, 1, 0, 15, 0x35, 3, 0x19, 0x11, 0x1e, 0x04, 0, 0x35, 5, 0x0a, 0, 0, 0xff,
                0xff, 0,
            ],
        )?;
        let deadline = Instant::now() + Duration::from_secs(14);
        let channel = loop {
            let (cid, data) = self.next(deadline)?;
            if cid == 64 {
                break data
                    .windows(5)
                    .find(|d| d[..4] == [0x19, 0, 3, 8])
                    .map(|d| d[4])
                    .filter(|v| (1..=30).contains(v))
                    .ok_or("SDP 未发现 HFP 通道")?;
            }
        };
        eprintln!("SDP channel {channel}");
        self.seq += 1;
        self.signal(
            6,
            self.seq,
            &[&self.cid.to_le_bytes()[..], &[64, 0]].concat(),
        )?;
        self.dlci = channel * 2;
        self.channel(3, 65)?;
        eprintln!("RFCOMM L2CAP ready");
        self.rf(3, 0x3f, &[])?;
        let mut buf = String::new();
        let mut ids = vec![1u8];
        let mut wide = false;
        let mut codec = false;
        let mut requested = false;
        let [lo, hi] = if control_only { 990u16 } else { 127 }.to_le_bytes();
        let mut service_ready = false;
        loop {
            let (cid, data) = if service_ready {
                match self.next(deadline.min(Instant::now() + Duration::from_millis(450))) {
                    Ok(frame) => frame,
                    Err(e) if e.to_string() == "L2CAP timeout" => return Ok(false),
                    Err(e) => return Err(e),
                }
            } else {
                self.next(deadline)?
            };
            if cid != 65 || data.len() < 4 {
                continue;
            }
            let addr = data[0];
            let ctrl = data[1];
            match ctrl {
                0x73 if addr >> 2 == 0 => {
                    self.rf(3, 0xef, &[0x83, 0x11, self.dlci, 0xf0, 7, 0, lo, hi, 0, 32])?
                }
                0x73 => self.rf(3, 0xef, &[0xe3, 5, self.dlci * 4 + 3, 0x8d])?,
                0x3f => self.rf(addr | 2, 0x73, &[])?,
                0xef | 0xff => {
                    let start = if data[2] & 1 != 0 { 3 } else { 4 } + usize::from(ctrl == 0xff);
                    if start >= data.len() {
                        continue;
                    }
                    let p = &data[start..data.len() - 1];
                    if p.is_empty() {
                        continue;
                    }
                    if addr >> 2 == 0 {
                        if p[0] == 0x81 {
                            eprintln!("PN {p:02x?}");
                            self.rf(self.dlci * 4 + 3, 0x3f, &[])?
                        } else if p[0] & 2 != 0 {
                            let mut response = p.to_vec();
                            response[0] &= !2;
                            self.rf(3, 0xef, &response)?
                        }
                        continue;
                    }
                    let a = self.dlci * 4 + 3;
                    self.send(self.cid, &[a, 0xff, 1, 1, fcs(&[a, 0xff])])?;
                    buf.push_str(&String::from_utf8_lossy(p));
                    if buf.len() > 2048 {
                        return Err("HFP line too long".into());
                    }
                    while let Some(end) = buf.find(['\r', '\n']) {
                        let s = buf[..end].trim().to_uppercase();
                        buf.drain(..=end);
                        if s.is_empty() {
                            continue;
                        }
                        eprintln!("HFP {}", s.split('=').next().unwrap_or(""));
                        if let Some(features) = s.strip_prefix("AT+BRSF=") {
                            codec = features.trim().parse::<u32>().unwrap_or(0) & 128 != 0;
                            self.at("+BRSF: 2560")?;
                        } else if let Some(codecs) = s.strip_prefix("AT+BAC=") {
                            ids = mic_panel::quality::advertised(codecs);
                            eprintln!("HFP codecs {ids:?}");
                        } else if s == "AT+CIND=?" {
                            self.at("+CIND: (\"call\",(0,1)),(\"callsetup\",(0-3)),(\"callheld\",(0-2)),(\"service\",(0,1)),(\"signal\",(0-5)),(\"roam\",(0,1)),(\"battchg\",(0-5))")?
                        } else if s == "AT+CIND?" {
                            self.at("+CIND: 0,0,0,1,5,0,5")?
                        } else if s == "AT+COPS?" {
                            self.at("+COPS: 0,0,\"Local\"")?
                        } else if control_only
                            && matches!(s.as_str(), "AT+CGMI" | "AT+CGMM" | "AT+CCLK?")
                        {
                            self.at("ERROR")?;
                            continue;
                        } else if s.starts_with("AT+BCS=") && requested {
                            self.at("OK")?;
                            return match s.trim_start_matches("AT+BCS=").trim() {
                                "2" if wide => Ok(true),
                                "1" => Ok(false),
                                _ => Err("HFP 编码协商不匹配".into()),
                            };
                        }
                        self.at("OK")?;
                        if s.starts_with("AT+CMER=") && !requested {
                            if control_only {
                                service_ready = true;
                                continue;
                            }
                            if !codec || ids.is_empty() {
                                ids = vec![1];
                            }
                            wide = mic_panel::quality::wide(
                                &ids,
                                codec,
                                mic_panel::quality::preference(paths),
                                std::env::args().any(|a| a == "--narrow"),
                            );
                            save(
                                &paths.at("capabilities.json"),
                                serde_json::json!({"address":paths.selected(),"codecs":ids,"wide":wide}),
                            )?;
                            if !codec {
                                return Ok(false);
                            }
                            requested = true;
                            self.at(if wide { "+BCS: 2" } else { "+BCS: 1" })?;
                        }
                    }
                }
                _ => {}
            }
        }
    }
}
fn profile(t: &mut Transport, h: u16, p: &Paths) -> Result<()> {
    let mut l = Link {
        t,
        handle: h,
        cid: 0,
        dlci: 0,
        seq: 0,
        rx: vec![],
    };
    let live = std::env::args().any(|a| a == "--osmo");
    let clock = live || std::env::args().any(|a| a == "--mini-clock");
    if clock || std::env::args().any(|a| a == "--listen-spp") {
        if clock && !mic_panel::quality::mini(p) {
            return Err("Clock probe requires a selected DJI Mic Mini".into());
        }
        return l.listen_spp(clock.then_some(p), live);
    }
    let wide = l.negotiate(p, false)?;
    receive_audio(&mut l, p, wide, None)
}
fn receive_audio(
    l: &mut Link<'_>,
    p: &Paths,
    wide: bool,
    mut monitor: Option<&mut osmo::Probe>,
) -> Result<()> {
    let h = l.handle;
    eprintln!("codec wide={wide}");
    let voice: u16 = if wide { 3 } else { 0x60 };
    let (mut rx, mut tx) = l.t.voice(if wide { 9 } else { 17 })?;
    eprintln!("voice set");
    command(l.t, 0x0c26, &voice.to_le_bytes())?;
    let mut params = h.to_le_bytes().to_vec();
    params.extend(8000u32.to_le_bytes().repeat(2));
    let air = if wide { 5 } else { 2 };
    let host = if wide { 3 } else { 4 };
    let bits = if wide { 8 } else { 16 };
    params.extend([air, 0, 0, 0, 0, air, 0, 0, 0, 0, 60, 0, 60, 0]);
    params.extend((if wide { 8000u32 } else { 16000 }).to_le_bytes().repeat(2));
    params.extend([
        host,
        0,
        0,
        0,
        0,
        host,
        0,
        0,
        0,
        0,
        bits,
        0,
        bits,
        0,
        2,
        2,
        0,
        0,
        0,
        0,
        0,
        0,
        if wide { 13 } else { 12 },
        0,
        0x88,
        3,
        2,
    ]);
    eprintln!("command SCO");
    l.t.cmd(0x043d, &params)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let sco = loop {
        let (cid, data) = l.next(deadline)?;
        if cid == 0 {
            if data.len() < 19 || data[2] != 0 {
                return Err("SCO negotiation failed".into());
            }
            break word(&data[3..]);
        }
        if cid == 65
            && let Some(probe) = monitor.as_deref_mut()
            && l.observe_serial(&data, probe)?
        {
            continue;
        }
        if cid == 65 && data.first().is_some_and(|a| a >> 2 == l.dlci) {
            l.at("OK")?
        }
    };
    eprintln!("SCO ready");
    use bt_classic_sbc::msbc::*;
    let mut decoder = MsbcDecoder::new();
    let mut encoder = MsbcEncoder::new();
    let mut silence = [0u8; 240];
    for packet in silence.chunks_exact_mut(60) {
        encoder
            .encode_packet(&[0; 120], packet)
            .map_err(|_| "mSBC encoder")?;
    }
    let mut pos = 0;
    let mut plc = plc::Plc::new(if wide { 16000 } else { 8000 });
    let mut statuses = [0u32; 4];
    let mut filled = 0u32;
    let mut damaged = Vec::with_capacity(512);
    let mut gaps = 0u32;
    let mut expected = None;
    let mut resync = 0u32;
    let mut zeros = [0u32; 4];
    let mut packets = 0u32;
    let mut bad = 0u32;
    let mut decoded = 0u32;
    let mut raw = Vec::with_capacity(4096);
    let mut speech = Vec::with_capacity(512);
    let mut aligned = false;
    let mut valid_since = Instant::now();
    let mut peak = 0u16;
    let mut start = Instant::now();
    let mut output = std::io::stdout().lock();
    let smoke = monitor.is_some() || std::env::args().any(|a| a == "--test");
    let begin = Instant::now();
    let mut index = 0;
    let mut next_stop = Instant::now();
    loop {
        if (monitor.is_some() && begin.elapsed() >= Duration::from_millis(1500))
            || (smoke && begin.elapsed().as_secs() >= 6)
            || (!smoke && Instant::now() >= next_stop && {
                next_stop = Instant::now() + Duration::from_millis(200);
                p.at("stop-worker").exists()
            })
        {
            break;
        }
        let ev = event(l.t, 0)?;
        if ev.first() == Some(&5) {
            return Err("Bluetooth disconnected".into());
        }
        if let Some(b) = l.t.acl.read(0)? {
            let msg = b.to_vec();
            l.t.acl.submit(&[])?;
            if let Some(probe) = monitor.as_deref_mut() {
                if msg.len() >= 4 && word(&msg) & 4095 == h {
                    if word(&msg) & 0x3000 != 0x1000 {
                        l.rx.clear();
                    }
                    l.rx.extend_from_slice(&msg[4..]);
                    if l.rx.len() >= 4 && l.rx.len() >= 4 + word(&l.rx) as usize {
                        let packet = std::mem::take(&mut l.rx);
                        if word(&packet[2..]) == 65 {
                            l.observe_serial(&packet[4..], probe)?;
                        }
                    }
                }
            } else if msg.len() > 12
                && word(&msg[6..]) == 65
                && msg[8] >> 2 == l.dlci
                && msg[9] & 0xef == 0xef
                && msg[10] > 1
            {
                l.at("OK")?
            }
        }
        let tr = &mut rx[index];
        let Some(part) = tr.read(80)? else {
            if start.elapsed().as_secs() > 5 {
                return Err("SCO stalled".into());
            }
            continue;
        };
        raw.extend(part);
        tr.submit(&[])?;
        index = (index + 1) % rx.len();
        let mut cursor = 0;
        while raw.len() - cursor >= 3 {
            let id = word(&raw[cursor..]);
            let n = raw[cursor + 2] as usize;
            if id & 4095 != sco || n > 240 {
                cursor += 1;
                continue;
            }
            if raw.len() - cursor < 3 + n {
                break;
            }
            let data = &raw[cursor + 3..cursor + 3 + n];
            cursor += 3 + n;
            if n == 0 {
                continue;
            }
            packets += 1;
            if packets == 1 {
                eprintln!("SCO {sco}, packet len {n}")
            }
            let status = ((id >> 12) & 3) as usize;
            statuses[status] += 1;
            if data.iter().all(|&b| b == 0) {
                zeros[status] += 1
            }
            let good = status == 0;
            if !good {
                bad += 1
            }
            let mut response = [0u8; 243];
            response[..2].copy_from_slice(&sco.to_le_bytes());
            response[2] = n as u8;
            if wide {
                for b in &mut response[3..3 + n] {
                    *b = silence[pos];
                    pos = (pos + 1) % 240;
                }
            }
            tx.send(&response[..3 + n])?;
            if wide {
                let lost = missing_range(status, data, if aligned { speech.len() } else { 0 });
                for (i, &byte) in data.iter().enumerate() {
                    damaged.push(lost.contains(&i));
                    speech.push(if lost.contains(&i) { 0 } else { byte });
                }
                while speech.len() >= 60 {
                    // HCI chunks are 24 bytes on CSR. The first chunk can
                    // start midway through an H2 packet. Recover after gaps.
                    if let Some(i) = speech
                        .windows(3)
                        .position(|w| w[0] == 1 && h2_sequence(w[1]).is_some() && w[2] == 0xad)
                    {
                        if i > 0 && (!aligned || (i < 60 && !damaged[..i].contains(&true))) {
                            speech.drain(..i);
                            damaged.drain(..i);
                            resync += 1;
                        }
                        aligned = true;
                    } else if !aligned {
                        speech.drain(..speech.len() - 2);
                        damaged.drain(..damaged.len() - 2);
                        break;
                    }
                    if speech.len() < 60 {
                        break;
                    }
                    let mut pcm = [0i16; 120];
                    // mSBC CRC covers the header, not all compressed audio.
                    // Never pass zeroed-out packet fragments to the decoder.
                    let sequence = if speech[0] == 1 && speech[2] == 0xad {
                        h2_sequence(speech[1])
                    } else {
                        None
                    };
                    if let (Some(previous), Some(seq)) = (expected, sequence) {
                        let missing: u8 = (seq + 4 - previous) & 3;
                        for _ in 0..missing {
                            gaps += 1;
                            filled += 1;
                            let mut padding = [0i16; 120];
                            plc.render(&mut padding, false);
                            if !smoke && decoded != 0 {
                                write_pcm(&mut output, 16000, &padding)?;
                            }
                        }
                    }
                    expected = sequence.or(expected).map(|seq| (seq + 1) & 3);
                    let valid = !damaged[..59].contains(&true)
                        && decoder
                            .decode_packet(&speech[..60], &mut pcm)
                            .is_ok_and(|info| !info.concealed);
                    if valid {
                        decoded += 1;
                        valid_since = Instant::now();
                    } else {
                        filled += 1;
                    }
                    plc.render(&mut pcm, valid);
                    damaged.drain(..60);
                    speech.drain(..60);
                    if decoded == 0 {
                        continue;
                    }
                    peak = peak.max(pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0));
                    if !smoke {
                        write_pcm(&mut output, 16000, &pcm)?;
                    }
                }
            } else if n.is_multiple_of(2) {
                let mut pcm = [0i16; 120];
                let pcm = &mut pcm[..n / 2];
                if good {
                    decoded += 1;
                    for (s, b) in pcm.iter_mut().zip(data.as_chunks::<2>().0) {
                        *s = i16::from_le_bytes(*b);
                    }
                } else {
                    filled += 1;
                }
                plc.render(pcm, good);
                peak = peak.max(pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0));
                if !smoke {
                    write_pcm(&mut output, 8000, pcm)?;
                }
            }
        }
        raw.drain(..cursor);
        if wide && valid_since.elapsed().as_secs() > 5 {
            return Err("mSBC 帧同步超时".into());
        }
        if start.elapsed().as_secs() >= 1 {
            eprintln!(
                "packets={packets} bad={bad} frames={decoded} peak={peak} plc={filled} gaps={gaps} resync={resync} status={statuses:?} zero={zeros:?}"
            );
            if let Ok(shared) = mic_panel::ipc::Shared::open(false) {
                for (idx, val) in [
                    (9, packets),
                    (10, bad),
                    (11, decoded),
                    (12, filled),
                    (13, gaps),
                    (14, resync),
                ] {
                    shared.set(idx, val)
                }
            }
            peak = 0;
            start = Instant::now();
        }
    }
    let _ = l.t.cmd(0x0406, &[&sco.to_le_bytes()[..], &[0x13]].concat());
    if let Some(probe) = monitor {
        probe.sco_decoded = decoded;
        let end = Instant::now() + Duration::from_millis(700);
        while Instant::now() < end {
            let e = event(l.t, 40)?;
            if e.len() >= 6 && e[0] == 5 && word(&e[3..]) == sco {
                break;
            }
        }
    } else {
        std::thread::sleep(Duration::from_millis(80));
    }
    if decoded == 0 {
        return Err("no decoded audio".into());
    }
    Ok(())
}

fn discover(t: &mut Transport) -> Result<()> {
    let _ = command(t, 0x0c45, &[2]);
    t.cmd(0x0401, &[0x33, 0x8b, 0x9e, 8, 0])?;
    let start = Instant::now();
    let mut names = std::collections::BTreeMap::new();
    while start.elapsed().as_secs() < 15 {
        let e = event(t, 300)?;
        match e.first() {
            Some(1) => break,
            Some(2 | 0x22 | 0x2f) if e.len() >= 9 => {
                let a = format_addr(&e[3..9]);
                let mut n = String::new();
                if e[0] == 0x2f && e.len() > 17 {
                    let mut b = &e[17..];
                    while b.len() >= 2 && b[0] != 0 && b.len() > b[0] as usize {
                        let end = b[0] as usize + 1;
                        if b[1] == 9 || b[1] == 8 {
                            n = String::from_utf8_lossy(&b[2..end])
                                .trim_end_matches('\0')
                                .to_string();
                            break;
                        }
                        b = &b[end..];
                    }
                }
                if !n.is_empty() || !names.contains_key(&a) {
                    names.insert(a, n);
                }
            }
            _ => {}
        }
    }
    for (a, n) in names.iter_mut().filter(|(_, name)| name.is_empty()).take(6) {
        let bytes = addr(a)?;
        t.cmd(0x0419, &[&bytes[..], &[1, 0, 0, 0]].concat())?;
        let start = Instant::now();
        while start.elapsed().as_secs() < 3 {
            let e = event(t, 150)?;
            if e.first() == Some(&7) && e.len() >= 9 && e[3..9] == bytes {
                if e[2] == 0 {
                    *n = String::from_utf8_lossy(&e[9..])
                        .trim_end_matches('\0')
                        .to_string();
                }
                break;
            }
        }
        if n.is_empty() {
            let _ = t.cmd(0x041a, &bytes);
        }
    }
    println!(
        "{}",
        serde_json::Value::Array(
            names
                .into_iter()
                .map(|(address, name)| serde_json::json!({"address":address,"name":name}))
                .collect()
        )
    );
    Ok(())
}
#[test]
fn rfcomm_known_frames() {
    assert_eq!(frame(3, 0x3f, &[]), [3, 0x3f, 1, 0x1c]);
    assert_eq!(frame(3, 0xef, &[])[3], 0x70);
}
fn write_pcm(out: &mut impl Write, rate: u16, pcm: &[i16]) -> std::io::Result<()> {
    let mut frame = [0u8; 244];
    let len = pcm.len() * 2;
    frame[..2].copy_from_slice(&rate.to_le_bytes());
    frame[2..4].copy_from_slice(&(len as u16).to_le_bytes());
    for (s, p) in pcm.iter().zip(frame[4..].as_chunks_mut::<2>().0) {
        *p = s.to_le_bytes();
    }
    out.write_all(&frame[..len + 4])?;
    out.flush()
}
impl Link<'_> {
    fn observe_serial(&self, d: &[u8], probe: &mut osmo::Probe) -> Result<bool> {
        if d.len() < 4 || d[0] >> 2 != 24 {
            return Ok(false);
        }
        if d[1] == 0x53 {
            self.rf(d[0] | 2, 0x73, &[])?;
            return Err("serial channel closed".into());
        }
        if d[1] & 0xef == 0xef {
            let start = if d[2] & 1 != 0 { 3 } else { 4 } + usize::from(d[1] == 0xff);
            if start < d.len() - 1 {
                let data = &d[start..d.len() - 1];
                probe.serial_after_sync += data.len();
                probe.ingest(data);
                self.send(self.cid, &[99, 0xff, 1, 1, fcs(&[99, 0xff])])?;
            }
        }
        Ok(true)
    }
    fn check_parallel_audio(&mut self, paths: &Paths, probe: &mut osmo::Probe) -> Result<()> {
        self.at("+BCS: 2")?;
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            let (cid, d) = self.next(until)?;
            if cid != 65 || self.observe_serial(&d, probe)? || d.len() < 5 || d[0] >> 2 != self.dlci
            {
                continue;
            }
            if d.windows(8).any(|s| s == b"AT+BCS=2") {
                self.at("OK")?;
                return receive_audio(self, paths, true, Some(probe));
            }
        }
    }
    fn close_dlci(&mut self, dlci: u8) -> Result<()> {
        self.rf(dlci * 4 + 3, 0x53, &[])?;
        let deadline = Instant::now() + Duration::from_millis(800);
        loop {
            let (cid, d) = self.next(deadline)?;
            if cid != 65 || d.len() < 4 || d[0] >> 2 != dlci {
                continue;
            }
            match d[1] {
                0x73 | 0x1f | 0x0f => return Ok(()),
                0x53 => return self.rf(d[0] | 2, 0x73, &[]),
                _ => {}
            }
        }
    }
    fn close_spp(&mut self, headset: Option<u8>) -> Result<()> {
        self.close_dlci(self.dlci)?;
        if let Some(id) = headset {
            self.close_dlci(id)?;
        }
        self.close_dlci(0)?;
        self.seq += 1;
        self.signal(
            6,
            self.seq,
            &[&self.cid.to_le_bytes()[..], &[65, 0]].concat(),
        )
    }
    fn listen_spp(&mut self, paths: Option<&Paths>, live: bool) -> Result<()> {
        let clock = paths.is_some();
        let mut probe = osmo::Probe::default();
        probe.live = live;
        let mut output = std::io::stdout().lock();
        let mut last_report = Instant::now();
        let mut ready = false;
        let mut last_stop = Instant::now();
        let channel = sdp::serial_channel(self)?;
        let headset =
            if let Some(paths) = paths.filter(|_| !std::env::args().any(|a| a == "--spp-only")) {
                self.negotiate(paths, true)?;
                Some(self.dlci)
            } else {
                self.channel(3, 65)?;
                eprintln!("RFCOMM L2CAP ready");
                self.rf(3, 0x3f, &[])?;
                let deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    let (cid, d) = self.next(deadline)?;
                    if cid == 65 && d.get(1) == Some(&0x73) {
                        break;
                    }
                }
                None
            };
        {
            self.dlci = channel * 2;
            let a = self.dlci * 4 + 3;
            // Fit a full V1 envelope (at least 129 bytes with one audio
            // block) in one RFCOMM frame, below our 1024-byte L2CAP MTU.
            let [lo, hi] = if clock { 990u16 } else { 127 }.to_le_bytes();
            self.rf(3, 0xef, &[0x83, 0x11, self.dlci, 0xf0, 7, 0, lo, hi, 0, 32])?;
            eprintln!("opening channel {channel}");
            let mut opened = false;
            let mut clock_sent = false;
            let idle_test =
                clock && headset.is_some() && std::env::args().any(|a| a == "--check-idle");
            let mut heartbeat = None;
            let mut sent = false;
            let begin = Instant::now();
            let mut frames = 0;
            let mut bytes = 0;
            let mut prefix = String::new();
            let mut deadline = Instant::now() + Duration::from_secs(2);
            loop {
                if live && last_stop.elapsed() >= Duration::from_millis(150) {
                    if paths.is_some_and(|p| p.at("stop-worker").exists()) {
                        break;
                    }
                    last_stop = Instant::now();
                }
                let wake = deadline.min(heartbeat.unwrap_or(deadline));
                let (cid, d) = match self.next(wake) {
                    Ok(v) => v,
                    Err(e) if e.to_string() == "L2CAP timeout" && wake < deadline => {
                        // Mimo BluetoothConnector.checkDataLinkAlive uses a
                        // single zero byte after three idle seconds.
                        self.rf(a, 0xef, &[0])?;
                        sent = true;
                        heartbeat = None;
                        eprintln!("SPP idle check after {} ms", begin.elapsed().as_millis());
                        continue;
                    }
                    Err(e) if e.to_string() == "L2CAP timeout" => break,
                    Err(e) => {
                        eprintln!(
                            "elapsed_ms={} summary={}",
                            begin.elapsed().as_millis(),
                            probe.summary()
                        );
                        eprintln!(
                            "channel {channel}, opened={opened}, frames={frames}, bytes={bytes}"
                        );
                        return Err(e);
                    }
                };
                if cid != 65 || d.len() < 4 {
                    continue;
                }
                let dlci = d[0] >> 2;
                if frames < 3 {
                    eprintln!("dlci={dlci} ctrl={:02x} len={}", d[1], d.len());
                }
                match d[1] {
                    0x73 if dlci == self.dlci && !opened => {
                        deadline = Instant::now() + Duration::from_millis(200);
                        opened = true;
                        self.rf(3, 0xef, &[0xe3, 5, a, 0x8d])?;
                        if clock {
                            deadline = Instant::now() + Duration::from_secs(2);
                        }
                    }
                    0x1f | 0x0f if dlci == self.dlci => return Err("SPP refused".into()),
                    0x53 => {
                        self.rf(d[0] | 2, 0x73, &[])?;
                        if dlci == self.dlci {
                            return Err("SPP closed by peer".into());
                        }
                    }
                    0xef | 0xff => {
                        let start = if d[2] & 1 != 0 { 3 } else { 4 } + usize::from(d[1] == 0xff);
                        if start >= d.len() - 1 {
                            continue;
                        }
                        let p = &d[start..d.len() - 1];
                        if dlci == 0 {
                            eprintln!("RFCOMM control {p:02x?}");
                            if p[0] == 0x81 && p.get(2) == Some(&self.dlci) {
                                self.rf(a, 0x3f, &[])?;
                            } else if clock
                                && opened
                                && !clock_sent
                                && p[0] == 0xe1
                                && p.get(2).is_some_and(|b| b >> 2 == self.dlci)
                            {
                                std::thread::sleep(Duration::from_millis(10));
                                self.rf(a, 0xef, &osmo::request(false))?;
                                eprintln!("V1 clock sent after MSC");
                                clock_sent = true;
                            } else if p[0] & 2 != 0 {
                                let mut r = p.to_vec();
                                r[0] &= !2;
                                self.rf(3, 0xef, &r)?;
                            }
                        } else if Some(dlci) == headset && p.starts_with(b"AT") {
                            let address = dlci * 4 + 3;
                            self.send(self.cid, &[address, 0xff, 1, 1, fcs(&[address, 0xff])])?;
                            let cmd = String::from_utf8_lossy(p);
                            let cmd = cmd.trim().split('=').next().unwrap_or("");
                            eprintln!("headset {cmd}");
                            if cmd == "AT+COPS?" {
                                self.rf(address, 0xef, b"\r\n+COPS: 0,0,\"Local\"\r\n")?;
                            }
                            self.rf(address, 0xef, b"\r\nOK\r\n")?;
                        } else if dlci == self.dlci {
                            if frames == 0 {
                                prefix = format!("{:02X?}", &p[..p.len().min(4)]);
                            }
                            frames += 1;
                            bytes += p.len();
                            if clock && opened {
                                if probe.ingest(p) {
                                    self.rf(a, 0xef, &osmo::request(true))?;
                                }
                                if live && let Some(paths) = paths {
                                    if !ready && probe.decoded() >= 5 && probe.synced() {
                                        save(
                                            &paths.at("capabilities.json"),
                                            serde_json::json!({"address":paths.selected(),"osmo":true}),
                                        )?;
                                        ready = true;
                                    }
                                    if ready && !probe.samples.is_empty() {
                                        deadline = Instant::now() + Duration::from_secs(2);
                                        for pcm in probe.samples.drain(..) {
                                            let mut frame = [0u8; 964];
                                            frame[..2].copy_from_slice(&48000u16.to_le_bytes());
                                            frame[2..4].copy_from_slice(&960u16.to_le_bytes());
                                            for (b, s) in frame[4..]
                                                .as_chunks_mut::<4>()
                                                .0
                                                .iter_mut()
                                                .zip(pcm)
                                            {
                                                b.copy_from_slice(&s.to_le_bytes());
                                            }
                                            output.write_all(&frame)?;
                                        }
                                        output.flush()?;
                                        if last_report.elapsed() >= Duration::from_secs(1) {
                                            let stats = probe.counters();
                                            eprintln!(
                                                "OsmoAudio LC3 frames={} invalid={} plc={} gaps={}",
                                                stats[0], stats[1], stats[3], stats[4]
                                            );
                                            if let Ok(shared) = mic_panel::ipc::Shared::open(false)
                                            {
                                                for (i, val) in stats.into_iter().enumerate() {
                                                    shared.set(i + 9, val);
                                                }
                                            }
                                            last_report = Instant::now();
                                        }
                                    } else if probe.samples.len() > 40 {
                                        probe.samples.clear();
                                    }
                                }
                                if idle_test && probe.synced() && !sent {
                                    if heartbeat.is_none() {
                                        deadline = Instant::now() + Duration::from_secs(5);
                                    }
                                    heartbeat = Some(Instant::now() + Duration::from_secs(3));
                                }
                                if !live && (probe.audio >= 50 || frames >= 128) {
                                    break;
                                }
                                self.send(self.cid, &[a, 0xff, 1, 1, fcs(&[a, 0xff])])?;
                                if probe.synced()
                                    && std::env::args().any(|a| a == "--with-sco")
                                    && let (Some(id), Some(paths)) = (headset, paths)
                                {
                                    self.dlci = id;
                                    let check = self.check_parallel_audio(paths, &mut probe);
                                    self.dlci = channel * 2;
                                    eprintln!("parallel {:?}", probe.summary());
                                    check?;
                                    break;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            if !opened {
                return Err("SPP open timeout".into());
            }
            eprintln!("V1 summary {:?}", probe.summary());
            self.close_spp(headset)?;
            if live {
                return if ready {
                    Ok(())
                } else {
                    Err("OsmoAudio 未收到有效 LC3 音频".into())
                };
            }
            println!(
                "{}",
                serde_json::json!({"channel":channel,"opened":opened,"closed":true,"frames":frames,"bytes":bytes,"first_header":prefix,"idle_check":sent,"v1":probe.summary()})
            );
        }
        Ok(())
    }
}
