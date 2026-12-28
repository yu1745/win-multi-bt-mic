//! One-shot legacy LE scan and public ATT discovery on the dedicated adapter.
//! --ble-status additionally subscribes to FFF4 for a bounded status read.
pub(super) mod status;
use super::*;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
struct Advert {
    name: String,
    uuids: BTreeSet<String>,
    manufacturer: BTreeSet<u16>,
    connectable: bool,
    rssi: i8,
}

fn uuid(bytes: &[u8]) -> String {
    let hex = bytes
        .iter()
        .rev()
        .map(|b| format!("{b:02X}"))
        .collect::<String>();
    if bytes.len() == 16 {
        format!(
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..]
        )
    } else {
        hex
    }
}

fn ad_fields(mut data: &[u8], ad: &mut Advert) {
    while let Some((&len, rest)) = data.split_first() {
        if len == 0 || rest.len() < len as usize {
            break;
        }
        let (field, next) = rest.split_at(len as usize);
        data = next;
        let v = &field[1..];
        match field[0] {
            8 | 9 if field[0] == 9 || ad.name.is_empty() => {
                ad.name = String::from_utf8_lossy(v)
                    .trim_end_matches('\0')
                    .to_string()
            }
            2..=7 => {
                let width = match field[0] {
                    2 | 3 => 2,
                    4 | 5 => 4,
                    _ => 16,
                };
                for u in v.chunks_exact(width) {
                    ad.uuids.insert(uuid(u));
                }
            }
            0x16 | 0x20 | 0x21 => {
                let width = match field[0] {
                    0x16 => 2,
                    0x20 => 4,
                    _ => 16,
                };
                if let Some(u) = v.get(..width) {
                    ad.uuids.insert(uuid(u));
                }
            }
            0xff if v.len() >= 2 => {
                ad.manufacturer.insert(word(v));
            }
            _ => {}
        }
    }
}

type Reports = BTreeMap<(u8, [u8; 6]), Advert>;
fn parse_reports(e: &[u8], reports: &mut Reports) {
    if e.len() < 4 || e[0] != 0x3e || e[2] != 2 {
        return;
    }
    let mut p = &e[4..];
    for _ in 0..e[3] {
        if p.len() < 10 {
            break;
        }
        let end = 9 + p[8] as usize;
        if p.len() <= end {
            break;
        }
        let key = (p[1], p[2..8].try_into().unwrap());
        let a = reports.entry(key).or_default();
        a.connectable |= matches!(p[0], 0 | 1);
        a.rssi = p[end] as i8;
        ad_fields(&p[9..end], a);
        p = &p[end + 1..];
    }
}

fn connect_peer(t: &mut Transport, kind: u8, address: &[u8; 6], deadline: Instant) -> Result<u16> {
    let mut args = vec![0x30, 0, 0x30, 0, 0, kind];
    args.extend(address);
    args.extend([0, 24, 0, 40, 0, 0, 0, 0xf4, 1, 0, 0, 0, 0]);
    t.cmd(0x200d, &args)?;
    while Instant::now() < deadline {
        let e = event(t, 120)?;
        if e.len() >= 6 && e[0] == 15 && word(&e[4..]) == 0x200d && e[2] != 0 {
            return Err(format!("LE Create Connection status 0x{:02X}", e[2]).into());
        }
        if e.len() >= 4 && e[0] == 0x3e && e[2] == 1 {
            if e[3] != 0 {
                return Err(format!("LE connection status 0x{:02X}", e[3]).into());
            }
            if e.len() < 14 || e[6] != 0 || e[7] != kind || e[8..14] != *address {
                return Err("LE peer mismatch".into());
            }
            return Ok(word(&e[4..]) & 0xfff);
        }
    }
    let _ = t.cmd(0x200e, &[]);
    Err("LE connection timeout".into())
}

fn send_att(t: &Transport, handle: u16, body: &[u8]) -> Result<()> {
    // LE ACL host-to-controller PDU uses non-flushable start (PB=0).
    let mut packet = Vec::new();
    for field in [handle, body.len() as u16 + 4, body.len() as u16, 4] {
        packet.extend(field.to_le_bytes());
    }
    packet.extend(body);
    t.write(&packet)
}
fn discover_att(
    t: &mut Transport,
    h: u16,
    deadline: Instant,
    out: &mut Vec<Value>,
    characteristics: bool,
) -> Result<()> {
    let mut l = Link {
        t,
        handle: h,
        cid: 4,
        dlci: 0,
        seq: 0,
        rx: vec![],
    };
    let mut start = 1u16;
    let (request, group) = if characteristics { (8, 3) } else { (16, 0) };
    loop {
        let [lo, hi] = start.to_le_bytes();
        send_att(l.t, h, &[request, lo, hi, 0xff, 0xff, group, 0x28])?;
        let reply_deadline = deadline.min(Instant::now() + Duration::from_secs(5));
        let reply = loop {
            let (cid, att) = l.next(reply_deadline)?;
            if cid != 4 || att.is_empty() {
                continue;
            }
            match att[0] {
                0x01 if att.len() >= 5 && att[1] == request => {
                    if att[4] == 0x0a {
                        return Ok(());
                    }
                    return Err(format!("ATT error 0x{:02X}", att[4]).into());
                }
                0x02 => send_att(
                    l.t,
                    h,
                    &[
                        3,
                        if std::env::args().any(|a| a == "--ble-status") {
                            247
                        } else {
                            23
                        },
                        0,
                    ],
                )?,
                op if op == request + 1 => break att,
                0x04 | 0x06 | 0x08 | 0x0a | 0x10 if att.len() >= 3 => {
                    send_att(l.t, h, &[1, att[0], att[1], att[2], 0x0a])?
                }
                _ => {}
            }
        };
        if characteristics {
            if reply.len() < 9
                || !matches!(reply[1], 7 | 21)
                || !(reply.len() - 2).is_multiple_of(reply[1] as usize)
            {
                return Err("invalid characteristic response".into());
            }
            for entry in reply[2..].chunks_exact(reply[1] as usize) {
                let handle = word(entry);
                if handle < start {
                    return Err("invalid declaration handle".into());
                }
                out.push(json!({"handle":handle,"properties":entry[2],"value_handle":word(&entry[3..]),"uuid":uuid(&entry[5..])}));
                if handle == u16::MAX {
                    return Ok(());
                }
                start = handle + 1;
            }
            continue;
        }
        if reply.len() < 8
            || !matches!(reply[1], 6 | 20)
            || !(reply.len() - 2).is_multiple_of(reply[1] as usize)
        {
            return Err("invalid ATT group response".into());
        }
        for entry in reply[2..].chunks_exact(reply[1] as usize) {
            let first = word(entry);
            let last = word(&entry[2..]);
            if first < start || last < first {
                return Err("invalid ATT service range".into());
            }
            let id = uuid(&entry[4..]);
            let label = match id.as_str() {
                "184E" => "Audio Stream Control",
                "1850" => "Published Audio Capabilities",
                "1853" => "Common Audio",
                "184F" => "Broadcast Audio Scan",
                "1843" => "Audio Input Control",
                "1855" => "Telephony and Media Audio",
                "1800" => "Generic Access",
                "1801" => "Generic Attribute",
                "180A" => "Device Information",
                "180F" => "Battery",
                _ if id.len() == 36 => "128-bit service",
                _ => "other",
            };
            out.push(json!({"uuid":id,"start":first,"end":last,"label":label}));
            if last == u16::MAX {
                return Ok(());
            }
            start = last + 1;
        }
    }
}

pub(super) fn probe(t: &mut Transport, peer: &str) -> Result<Value> {
    let address = addr(peer)?;
    let deadline = Instant::now() + Duration::from_secs(23);
    let version = command(t, 0x1001, &[])?;
    let features = command(t, 0x1003, &[])?;
    let le = features.get(4).is_some_and(|b| b & 0x40 != 0);
    let mut report = json!({"hci_version":version.first(),"controller_le":le,"peer":peer,
        "gatt_status":"not_attempted","scan_mode":"legacy_active"});
    if !le {
        return Ok(report);
    }
    // Keep diagnostics even on controllers missing optional HCI operations.
    let result = (|| -> Result<()> {
        if let Err(e) = command(t, 0x0c6d, &[1, 0]) {
            report["le_host_warning"] = json!(e.to_string());
        }
        let f = command(t, 0x2003, &[])?;
        if f.len() == 8 {
            let bits = u64::from_le_bytes(f.try_into().unwrap());
            report["controller_le_features"] = json!(format!("0x{bits:016X}"));
            report["controller_cis_central"] = json!(bits & (1 << 28) != 0);
            report["controller_iso_sync_receiver"] = json!(bits & (1 << 31) != 0);
        }
        command(t, 0x2001, &[0x1f, 0, 0, 0, 0, 0, 0, 0])?;
        command(t, 0x200b, &[1, 0x40, 0, 0x40, 0, 0, 0])?;
        command(t, 0x200c, &[1, 1])?;
        let mut seen = Reports::new();
        let until = deadline.min(Instant::now() + Duration::from_secs(8));
        let scan = (|| -> Result<()> {
            while Instant::now() < until {
                parse_reports(&event(t, 150)?, &mut seen)
            }
            Ok(())
        })();
        let stop = command(t, 0x200c, &[0, 0]);
        scan?;
        if let Err(e) = stop {
            report["stop_error"] = json!(e.to_string());
        }
        report["advertiser_count"] = json!(seen.len());
        let mut candidates = vec![];
        for (&(kind, a), ad) in &seen {
            let exact = kind == 0 && a == address;
            if !exact && !ad.name.to_ascii_lowercase().contains("dji mic") {
                continue;
            }
            candidates.push(
                json!({"name":ad.name,"address_type":kind,"exact_public_match":exact,
                "rssi_dbm":ad.rssi,"connectable":ad.connectable,"advertised_uuids":ad.uuids,
                "company_ids":ad.manufacturer}),
            );
        }
        report["matches"] = json!(candidates);
        let name = format!(
            "DJI Mic Mini-{:02X}{:02X}{:02X}",
            address[2], address[1], address[0]
        );
        let mut matches = seen.iter().filter(|((k, _), ad)| {
            *k == 1
                && ad.connectable
                && ad.name.eq_ignore_ascii_case(&name)
                && ad.uuids.contains("FFF0")
                && ad.manufacturer.contains(&2218)
        });
        let (kind, target) = if seen.get(&(0, address)).is_some_and(|ad| ad.connectable) {
            (0, address)
        } else if let Some((&key, _)) = matches.next().filter(|_| matches.next().is_none()) {
            report["identity_basis"] = json!("unique_name_suffix_company_fff0");
            key
        } else {
            report["gatt_status"] = json!("no_unique_connectable_match");
            return Ok(());
        };
        report["gatt_status"] = json!("connection_failed");
        let h = connect_peer(
            t,
            kind,
            &target,
            deadline.min(Instant::now() + Duration::from_secs(6)),
        )?;
        let mut found = vec![];
        let discovery = discover_att(t, h, deadline, &mut found, false);
        if discovery.is_ok() {
            let mut chars = vec![];
            if let Err(e) = discover_att(t, h, deadline, &mut chars, true) {
                report["characteristic_error"] = json!(e.to_string());
            } else if std::env::args().any(|a| a == "--ble-status")
                && report["stop_error"].is_null()
            {
                report["telemetry"] = status::read(t, h, &found, &chars)
                    .unwrap_or_else(|e| json!({"error":e.to_string()}));
            }
            report["characteristics"] = json!(chars);
        }
        let _ = t.cmd(0x0406, &[&h.to_le_bytes()[..], &[0x13]].concat());
        report["gatt_status"] = json!(if discovery.is_ok() {
            "complete"
        } else {
            "incomplete"
        });
        report["primary_services"] = json!(found);
        discovery
    })();
    if let Err(e) = result {
        report["error"] = json!(e.to_string());
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scan_response_keeps_connectability() {
        let mut seen = Reports::new();
        parse_reports(
            &[
                62, 16, 2, 1, 0, 0, 1, 2, 3, 4, 5, 6, 4, 3, 3, 0x50, 0x18, 196,
            ],
            &mut seen,
        );
        parse_reports(
            &[
                62, 17, 2, 1, 4, 0, 1, 2, 3, 4, 5, 6, 5, 4, 9, 68, 74, 73, 197,
            ],
            &mut seen,
        );
        let a = &seen[&(0, [1, 2, 3, 4, 5, 6])];
        assert_eq!(a.name, "DJI");
        assert!(a.uuids.contains("1850"));
        assert!(a.connectable);
        assert_eq!(a.rssi, -59);
        assert!(!seen.contains_key(&(1, [1, 2, 3, 4, 5, 6])));
    }
    #[test]
    fn malformed_ad_lengths_are_ignored() {
        let mut a = Advert::default();
        ad_fields(&[0xff, 0x03, 0], &mut a);
        assert!(a.uuids.is_empty());
        assert_eq!(uuid(&[0x4e, 0x18]), "184E");
    }
}
