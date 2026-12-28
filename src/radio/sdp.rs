//! One-shot, read-only BR/EDR ServiceSearchAttribute discovery.
//! A negative result means "not advertised on this connection", not unsupported.
use super::*;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const LOCAL: u8 = 0x40;
const SEARCHES: &[(u16, &str)] = &[
    (0x1002, "Public Browse Group"),
    (0x111e, "Hands-Free"),
    (0x110a, "Audio Source"),
    (0x110b, "Audio Sink"),
    (0x110d, "Advanced Audio Distribution"),
    (0x1108, "Headset"),
    (0x1131, "Headset HS"),
    (0x111f, "Hands-Free Audio Gateway"),
    (0x1101, "Serial Port"),
    (0x110e, "AV Remote Control"),
    (0x1200, "Device ID"),
    (0x0003, "RFCOMM"),
    (0x0100, "L2CAP"),
];

fn be16(d: &[u8]) -> u16 {
    u16::from_be_bytes([d[0], d[1]])
}

fn fragment(data: &[u8]) -> Result<(&[u8], &[u8])> {
    if data.len() < 5 || be16(&data[3..]) as usize != data.len() - 5 {
        return Err("SDP PDU length".into());
    }
    if data[0] == 1 && data.len() >= 7 {
        return Err(format!("SDP error 0x{:04x}", be16(&data[5..])).into());
    }
    if data[0] != 7 || data.len() < 8 {
        return Err("Unexpected SDP response".into());
    }
    let end = 7 + usize::from(be16(&data[5..]));
    let n = usize::from(*data.get(end).ok_or("SDP attribute length")?);
    if n > 16 || data.len() != end + n + 1 {
        return Err("SDP continuation length".into());
    }
    Ok((&data[7..end], &data[end + 1..]))
}

fn search(link: &mut Link<'_>, uuid: u16, tid: &mut u16, deadline: Instant) -> Result<Vec<u8>> {
    let mut result = Vec::new();
    let mut cookie = Vec::new();
    // Request every attribute, with a fragment size below the default L2CAP MTU.
    for _ in 0..128 {
        *tid += 1;
        let mut p = vec![6];
        p.extend(tid.to_be_bytes());
        p.extend([0, 15 + cookie.len() as u8, 0x35, 3, 0x19]);
        p.extend(uuid.to_be_bytes());
        p.extend([2, 0, 0x35, 5, 0x0a, 0, 0, 0xff, 0xff, cookie.len() as u8]);
        p.extend(&cookie);
        link.send(link.cid, &p)?;
        let data = loop {
            let (cid, d) = link.next(deadline)?;
            if cid == u16::from(LOCAL) && d.len() >= 3 && be16(&d[1..]) == *tid {
                break d;
            }
        };
        let (body, next) = fragment(&data)?;
        if result.len() + body.len() > 65536 {
            return Err("SDP response too large".into());
        }
        result.extend(body);
        if next.is_empty() {
            return Ok(result);
        }
        if body.is_empty() {
            return Err("Empty SDP continuation".into());
        }
        cookie = next.to_vec();
    }
    Err("SDP continuation limit".into())
}

#[derive(Clone, Copy)]
struct Element<'a> {
    kind: u8,
    body: &'a [u8],
}
fn take<'a>(input: &mut &'a [u8]) -> Result<Element<'a>> {
    let (&tag, mut rest) = input.split_first().ok_or("Missing SDP element")?;
    let kind = tag >> 3;
    let size = tag & 7;
    let len = match (kind, size) {
        (0, 0) => 0,
        (_, 0..=4) => 1usize << size,
        _ => {
            let (length, b) = rest
                .split_at_checked(1usize << (size - 5))
                .ok_or("SDP length truncated")?;
            rest = b;
            length
                .iter()
                .fold(0usize, |v, n| (v << 8) | usize::from(*n))
        }
    };
    let (body, tail) = rest.split_at_checked(len).ok_or("SDP element truncated")?;
    *input = tail;
    Ok(Element { kind, body })
}
fn to_hex(b: &[u8]) -> String {
    b.iter().map(|n| format!("{n:02X}")).collect()
}
fn uuid(b: &[u8]) -> Result<String> {
    match b.len() {
        2 => Ok(to_hex(b)),
        4 if b[..2] == [0, 0] => Ok(to_hex(&b[2..])),
        4 => Ok(to_hex(b)),
        16 if b[4..] == [0, 0, 0x10, 0, 0x80, 0, 0, 0x80, 0x5f, 0x9b, 0x34, 0xfb] => uuid(&b[..4]),
        16 => Ok(format!("{:032X}", u128::from_be_bytes(b.try_into()?))),
        _ => Err("Invalid SDP UUID length".into()),
    }
}
fn collect(e: Element<'_>, depth: u8, ids: &mut BTreeSet<String>) -> Result<()> {
    if depth > 16 {
        return Err("SDP nesting limit".into());
    }
    if e.kind == 3 {
        ids.insert(uuid(e.body)?);
    }
    if matches!(e.kind, 6 | 7) {
        let mut b = e.body;
        while !b.is_empty() {
            collect(take(&mut b)?, depth + 1, ids)?
        }
    }
    Ok(())
}
fn records(mut input: &[u8]) -> Result<Vec<Value>> {
    let top = take(&mut input)?;
    if top.kind != 6 || !input.is_empty() {
        return Err("Invalid SDP record list".into());
    }
    let mut list = top.body;
    let mut output = vec![];
    while !list.is_empty() {
        let record = take(&mut list)?;
        if record.kind != 6 {
            return Err("Invalid SDP record".into());
        }
        let mut attrs = record.body;
        let mut classes = BTreeSet::new();
        let mut all = BTreeSet::new();
        let mut name = String::new();
        let mut handle = None;
        let mut raw = BTreeMap::new();
        let mut channel = None;
        while !attrs.is_empty() {
            let key = take(&mut attrs)?;
            if key.kind != 1 || key.body.len() != 2 {
                return Err("Invalid SDP attribute ID".into());
            }
            let id = be16(key.body);
            let before = attrs;
            let value = take(&mut attrs)?;
            raw.insert(
                format!("{id:04X}"),
                to_hex(&before[..before.len() - attrs.len()]),
            );
            collect(value, 0, &mut all)?;
            match id {
                0 if value.kind == 1 && value.body.len() == 4 => handle = Some(to_hex(value.body)),
                1 => collect(value, 0, &mut classes)?,
                4 if value.kind == 6 => {
                    let mut protocols = value.body;
                    while !protocols.is_empty() {
                        let element = take(&mut protocols)?;
                        if element.kind != 6 || element.body.is_empty() {
                            continue;
                        }
                        let mut inner = element.body;
                        let proto = take(&mut inner)?;
                        if proto.kind == 3 && uuid(proto.body)? == "0003" && !inner.is_empty() {
                            let ch = take(&mut inner)?;
                            if ch.kind == 1 && ch.body.len() == 1 && (1..=30).contains(&ch.body[0])
                            {
                                channel = Some(ch.body[0]);
                            }
                        }
                    }
                }
                0x0100 if value.kind == 4 => {
                    name = String::from_utf8_lossy(value.body)
                        .trim_end_matches('\0')
                        .to_owned()
                }
                _ => {}
            }
        }
        let labels: Vec<_> = SEARCHES
            .iter()
            .filter(|(id, _)| classes.contains(&format!("{id:04X}")))
            .map(|t| t.1)
            .collect();
        output.push(json!({"handle":handle,"name":name,"service_classes":classes,"labels":labels,"rfcomm_channel":channel,"uuids":all,"attributes_hex":raw}));
    }
    Ok(output)
}

pub(super) fn serial_channel(link: &mut Link<'_>) -> Result<u8> {
    link.channel(1, LOCAL)?;
    let rows = records(&search(
        link,
        0x1101,
        &mut 0,
        Instant::now() + Duration::from_secs(3),
    )?)?;
    link.seq += 1;
    link.signal(
        6,
        link.seq,
        &[&link.cid.to_le_bytes()[..], &[LOCAL, 0]].concat(),
    )?;
    verified_serial_channel(&rows)
}

fn verified_serial_channel(rows: &[Value]) -> Result<u8> {
    let [row] = rows else {
        return Err("SPP service not unique".into());
    };
    if row["service_classes"] != json!(["1101"]) || row["rfcomm_channel"] != 12 {
        return Err("Unexpected SPP service, skipping probe".into());
    }
    Ok(12)
}
pub(super) fn probe(t: &mut Transport, h: u16) -> Result<Value> {
    let mut link = Link {
        t,
        handle: h,
        cid: 0,
        dlci: 0,
        seq: 0,
        rx: vec![],
    };
    link.channel(1, LOCAL)?;
    let limit = Instant::now() + Duration::from_secs(18);
    let mut tid = 0;
    let mut found = Vec::new();
    let mut queries = vec![];
    for &(id, label) in SEARCHES {
        if Instant::now() >= limit {
            break;
        }
        let deadline = limit.min(Instant::now() + Duration::from_secs(3));
        let result = search(&mut link, id, &mut tid, deadline).and_then(|b| records(&b));
        let key = format!("{id:04X}");
        match result {
            Ok(rows) => {
                queries.push(json!({"uuid":key,"label":label,"records":rows.len()}));
                for row in rows {
                    if !found.contains(&row) {
                        found.push(row)
                    }
                }
            }
            Err(e) => {
                let reason = e.to_string();
                queries.push(json!({"uuid":key,"label":label,"error":reason}));
                if reason.starts_with("ACL disconnected") || reason == "L2CAP closed" {
                    break;
                }
            }
        }
    }
    let _ = link.signal(
        6,
        link.seq + 1,
        &[&link.cid.to_le_bytes()[..], &[LOCAL, 0]].concat(),
    );
    if queries.iter().all(|q| q.get("error").is_some()) {
        return Err(format!("All SDP requests failed: {}", Value::Array(queries)).into());
    }
    let ids: BTreeSet<_> = found
        .iter()
        .flat_map(|r| {
            r["uuids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
        })
        .collect();
    let classes: BTreeSet<_> = found
        .iter()
        .flat_map(|r| {
            r["service_classes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
        })
        .collect();
    let custom: Vec<_> = ids.iter().copied().filter(|id| id.len() == 32).collect();
    let has = |id: &str| {
        if classes.contains(id) {
            Some(true)
        } else if queries.iter().any(|q| q["uuid"] == id && q["records"] == 0) {
            Some(false)
        } else {
            None
        }
    };
    Ok(
        json!({"a2dp_source":has("110A"),"a2dp_sink":has("110B"),"hfp_hands_free":has("111E"),"headset":has("1108"),"serial_port":has("1101"),"custom_uuids":custom,"uuids":ids,"records":found,"queries":queries,"all_queries_completed":queries.len()==SEARCHES.len()&&queries.iter().all(|q|q.get("error").is_none())}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_allow_verified_mini_serial_port() {
        let report: Value = json!({"records":[{"service_classes":["111E"],"rfcomm_channel":1},{"service_classes":["1101"],"rfcomm_channel":12},{"service_classes":["E003"],"rfcomm_channel":10}]});
        let rows = report["records"].as_array().unwrap();
        assert!(verified_serial_channel(rows).is_err());
        assert!(verified_serial_channel(&[]).is_err());
        let mut allowed = vec![];
        for row in rows {
            if let Ok(n) = verified_serial_channel(std::slice::from_ref(row)) {
                allowed.push(n);
            }
        }
        assert_eq!(allowed, [12]);
        for channel in [1, 10, 11] {
            let wrong = json!({"service_classes":["1101"],"rfcomm_channel":channel});
            assert!(verified_serial_channel(&[wrong]).is_err());
        }
    }
    #[test]
    fn reassembles_split_record() {
        let (a, c) = fragment(&[7, 0, 1, 0, 9, 0, 5, 0x35, 10, 0x35, 8, 9, 1, 3]).unwrap();
        assert_eq!(c, [3]);
        let (b, c) = fragment(&[7, 0, 2, 0, 10, 0, 7, 0, 1, 0x35, 3, 0x19, 0x11, 0x1e, 0]).unwrap();
        assert!(c.is_empty());
        assert_eq!(
            records(&[a, b].concat()).unwrap()[0]["service_classes"][0],
            "111E"
        );
    }
    #[test]
    fn rejects_bad_lengths() {
        assert!(fragment(&[7, 0, 1, 0, 3, 0, 0, 4]).is_err());
        assert!(records(&[0x35, 2, 0x35, 4]).is_err());
        assert!(records(&[0x37, 0xff, 0xff, 0xff, 0xff]).is_err());
    }
}
