// Mic Mini status layout: https://github.com/usokawa/dji-mic-mo/blob/main/dji-mic-mo-ble.py
use super::*;

pub(crate) fn checksum(data: &[u8], mut sum: u16, poly: u16) -> u16 {
    for &byte in data {
        sum ^= u16::from(byte);
        for _ in 0..8 {
            sum = (sum >> 1) ^ if sum & 1 != 0 { poly } else { 0 };
        }
    }
    sum
}

fn status(buf: &mut Vec<u8>) -> Option<Value> {
    while buf.len() >= 4 {
        let n = (word(&buf[1..]) & 1023) as usize;
        if buf[0] != 0x55 || n < 13 || checksum(&buf[..3], 0x77, 0x8c) != buf[3] as u16 {
            buf.remove(0);
            continue;
        }
        if n > buf.len() {
            break;
        }
        if checksum(&buf[..n - 2], 0x3692, 0x8408) != word(&buf[n - 2..]) {
            buf.remove(0);
            continue;
        }
        if n >= 24 && buf[9..12] == [0x5b, 3, 1] {
            let version = buf[18..22]
                .iter()
                .map(|b| format!("{b:02}"))
                .collect::<Vec<_>>()
                .join(".");
            return Some(
                json!({"firmware":version,"battery_level_raw":(buf[15]>>2)&7,"charging":buf[15]&2!=0}),
            );
        }
        buf.drain(..n);
    }
    None
}

fn receive(l: &mut Link<'_>, deadline: Instant, op: u8) -> Result<Vec<u8>> {
    loop {
        let (cid, d) = l.next(deadline)?;
        if cid != 4 || d.is_empty() {
            continue;
        }

        match d[0] {
            4 | 6 | 8 | 10 | 16 if d.len() >= 3 => {
                send_att(l.t, l.handle, &[1, d[0], d[1], d[2], 10])?
            }
            x if x == op => return Ok(d),
            1 if d.len() >= 5 => {
                return Err(format!("ATT error {:02x} for {:02x}", d[4], d[1]).into());
            }
            2 => send_att(l.t, l.handle, &[3, 247, 0])?,
            _ => {}
        }
    }
}

pub(super) fn read(
    t: &mut Transport,
    h: u16,
    services: &[Value],
    chars: &[Value],
) -> Result<Value> {
    // Check this Mini's discovered layout, including the actual CCCD UUID.
    if !services
        .iter()
        .any(|s| s["uuid"] == "FFF0" && s["start"] == 42 && s["end"] == 51)
        || !chars.iter().any(|c| {
            c["uuid"] == "FFF4"
                && c["value_handle"] == 47
                && c["properties"].as_u64().unwrap_or(0) & 16 != 0
        })
    {
        return Err("unrecognized FFF4 layout".into());
    }
    let mut l = Link {
        t,
        handle: h,
        cid: 4,
        dlci: 0,
        seq: 0,
        rx: vec![],
    };
    let timeout = || Instant::now() + Duration::from_secs(2);
    send_att(l.t, h, &[4, 48, 0, 48, 0])?;
    if receive(&mut l, timeout(), 5)? != [5, 1, 48, 0, 2, 0x29] {
        return Err("missing FFF4 CCCD".into());
    }
    send_att(l.t, h, &[10, 48, 0])?;
    if receive(&mut l, timeout(), 11)? != [11, 0, 0] {
        return Err("CCCD already configured".into());
    }
    send_att(l.t, h, &[18, 48, 0, 1, 0])?;
    let result = (|| -> Result<Value> {
        receive(&mut l, timeout(), 19)?;
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut buf = vec![];
        loop {
            let d = receive(&mut l, deadline, 27)?;
            if d.get(1..3) != Some(&[47, 0]) {
                continue;
            }
            buf.extend_from_slice(&d[3..]);
            if let Some(v) = status(&mut buf) {
                return Ok(v);
            }
        }
    })();
    send_att(l.t, h, &[18, 48, 0, 0, 0])?;
    receive(&mut l, timeout(), 19)?;
    result
}

#[test]
fn status_reassembly() {
    let mut data = [0u8; 24];
    data[..3].copy_from_slice(&[0x55, 24, 4]);
    data[3] = checksum(&data[..3], 0x77, 0x8c) as u8;
    data[9..12].copy_from_slice(&[0x5b, 3, 1]);
    data[18..22].copy_from_slice(&[1, 2, 3, 4]);
    let sum = checksum(&data[..22], 0x3692, 0x8408);
    data[22..].copy_from_slice(&sum.to_le_bytes());
    let mut buf = data[..20].to_vec();
    assert!(status(&mut buf).is_none());
    buf.extend_from_slice(&data[20..]);
    assert_eq!(status(&mut buf).unwrap()["firmware"], "01.02.03.04");
    buf[21] ^= 1;
    assert!(status(&mut buf).is_none());
}
