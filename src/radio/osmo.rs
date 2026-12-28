use super::ble::status::checksum;
use serde_json::{Value, json};

// The Android audio processor initializes a 48 kHz mono decoder with 5 ms
// frames. Concealed samples are counted separately from valid frames.
#[derive(Default)]
struct Candidate {
    decoder: Option<Box<lc3::Decoder>>,
    decoded: usize,
    concealed: usize,
    rejected: usize,
    peak: f32,
}
impl Candidate {
    fn decode(&mut self, payload: &[u8]) -> Option<[f32; 240]> {
        let decoder = self.decoder.get_or_insert_with(|| {
            Box::new(lc3::Decoder::new(5000, 48000, 48000).expect("fixed LC3 parameters"))
        });
        let mut pcm = [0.; 240];
        match decoder.decode_f32(Some(payload), &mut pcm) {
            Ok(lc3::Status::Decoded) if pcm.iter().all(|v| v.is_finite()) => {
                self.decoded += 1;
                self.peak = pcm.iter().fold(self.peak, |m, v| m.max(v.abs()));
                Some(pcm)
            }
            Ok(lc3::Status::Concealed) => {
                self.concealed += 1;
                Some(pcm)
            }
            _ => {
                self.rejected += 1;
                None
            }
        }
    }
}

pub fn inspect(mut reader: impl std::io::Read) -> std::io::Result<Value> {
    let mut p = Probe::default();
    let mut chunk = [0; 4096];
    loop {
        let n = reader.read(&mut chunk)?;
        if n == 0 {
            return Ok(p.summary());
        }
        p.ingest(&chunk[..n]);
    }
}

// Only V1 clock synchronization. No gain, power or configuration commands.
pub fn request(second: bool) -> [u8; 18] {
    let phase = 1 + u8::from(second);
    let mut p = [
        0xaa,
        0,
        14,
        0x55,
        14,
        4,
        0,
        2,
        0x3a,
        0x50 + phase,
        0xe9,
        0x40,
        0x12,
        0x58,
        phase,
        0,
        0,
        0xa5,
    ];
    p[6] = checksum(&p[3..6], 0x77, 0x8c) as u8;
    let crc = checksum(&p[3..15], 0x3692, 0x8408);
    p[15..17].copy_from_slice(&crc.to_le_bytes());
    p
}

pub(super) fn audio_payload(block: &[u8]) -> Option<&[u8]> {
    let size = (*block.get(7)? & 127) as usize;
    if *block.get(10)? != 16 || !(9..=120).contains(&size) {
        return None;
    }
    block.get(13..13 + size - 8)
}

pub(super) fn clock_stage(c: &[u8]) -> Option<u8> {
    if !matches!(c.len(), 15 | 21)
        || c[0] != 0x55
        || c[1] as usize != c.len()
        || checksum(&c[..3], 0x77, 0x8c) != c[3] as u16
        || checksum(&c[..c.len() - 2], 0x3692, 0x8408) != super::word(&c[c.len() - 2..])
        || c[9..12] != [0x12, 0x58, 0]
    {
        return None;
    }
    match (c.len(), c[12]) {
        (15, 1) | (21, 2) => Some(c[12]),
        _ => None,
    }
}

#[derive(Default)]
pub struct Probe {
    buffer: Vec<u8>,
    first: bool,
    second: bool,
    pub audio: usize,
    sizes: std::collections::BTreeMap<usize, usize>,
    control: usize,
    pub sco_decoded: u32,
    pub serial_after_sync: usize,
    candidate: Candidate,
    pub live: bool,
    pub samples: Vec<[f32; 240]>,
    last_seq: Option<u8>,
    gaps: u32,
}
impl Probe {
    pub fn decoded(&self) -> usize {
        self.candidate.decoded
    }
    pub fn counters(&self) -> [u32; 6] {
        let c = &self.candidate;
        [
            (self.audio) as u32,
            (c.concealed + c.rejected) as u32,
            c.decoded as u32,
            c.concealed as u32 + self.gaps,
            self.gaps,
            0,
        ]
    }
    pub fn synced(&self) -> bool {
        self.first && self.second
    }
    pub fn summary(&self) -> Value {
        json!({"first":self.first,"second":self.second,"audio":self.audio,"sizes":self.sizes,
        "control":self.control,"sco_decoded":self.sco_decoded,"serial_after_sync":self.serial_after_sync,
        "pending_bytes":self.buffer.len(),"lc3_candidate":{"decoded":self.candidate.decoded,
        "concealed":self.candidate.concealed,"rejected":self.candidate.rejected,"peak":self.candidate.peak}})
    }
    pub fn ingest(&mut self, data: &[u8]) -> bool {
        self.buffer.extend_from_slice(data);
        let mut reply = false;
        while self.buffer.len() >= 4 {
            let p = &self.buffer;
            if p[0] != 0xaa || p[1] & 0xc0 != 0 {
                self.buffer.remove(0);
                continue;
            }
            let n = u16::from_be_bytes([p[1], p[2]]) as usize;
            let count = n >> 10;
            let start = 3 + 125 * count;
            let end = start + (n & 1023);
            if p.len() <= end {
                break;
            }
            if p[end] != 0xa5 {
                self.buffer.remove(0);
                continue;
            }
            for block in p[3..start].as_chunks::<125>().0 {
                if let Some(data) = audio_payload(block) {
                    *self.sizes.entry(data.len()).or_default() += 1;
                    self.audio += 1;
                    let seq = block[12];
                    if self.live {
                        if self.audio <= 8 {
                            eprintln!("LC3 seq={seq} size={}", data.len());
                        }
                        if let Some(prev) = self.last_seq {
                            let missing = seq.wrapping_sub(prev).wrapping_sub(1);
                            if (1..=10).contains(&missing)
                                && let Some(dec) = &mut self.candidate.decoder
                            {
                                for _ in 0..missing {
                                    let mut lost = [0.; 240];
                                    if dec.decode_f32(None, &mut lost).is_ok() {
                                        self.samples.push(lost);
                                        self.gaps += 1;
                                    }
                                }
                            }
                        }
                        self.last_seq = Some(seq);
                    }
                    if let Some(pcm) = self.candidate.decode(data)
                        && self.live
                    {
                        self.samples.push(pcm);
                    }
                }
            }
            let c = &p[start..end];
            if !c.is_empty() {
                self.control += 1;
                if self.control <= 4 {
                    eprintln!("control length={} command={:02X?}", c.len(), c.get(9..12));
                }
                match clock_stage(c) {
                    Some(1) if !self.first => {
                        self.first = true;
                        reply = true;
                    }
                    Some(2) if self.first && !reply => {
                        self.second = true;
                    }
                    _ => {}
                }
            }
            self.buffer.drain(..=end);
        }
        reply
    }
}
#[test]
fn clock_wire_format() {
    for (second, crc) in [(false, [0x1a, 0x71]), (true, [0xfc, 0x4f])] {
        let packet = request(second);
        assert_eq!(packet[6], 0x66);
        assert_eq!(packet[15..17], crc);
    }
}
#[test]
fn v1_5ms_round_trip() {
    let mut enc = lc3::Encoder::new(5000, 48000, 48000).unwrap();
    let mut input = vec![];
    // Synthetic 12 kHz tone above the 16 kHz HFP Nyquist limit.
    let tone: [i16; 240] = std::array::from_fn(|i| [0, 8000, 0, -8000][i % 4]);
    for seq in 0..40 {
        let mut packet = [0u8; 129];
        packet[..3].copy_from_slice(&[0xaa, 4, 0]);
        packet[9] = 0x55;
        packet[10] = 120;
        packet[13] = 16;
        packet[15] = seq;
        enc.encode(&tone, &mut packet[16..128]).unwrap();
        packet[128] = 0xa5;
        input.extend_from_slice(&packet);
    }
    let mut p = Probe::default();
    for fragment in input.chunks(127) {
        p.ingest(fragment);
    }
    assert_eq!(p.candidate.decoded, 40);
    assert!(p.candidate.peak > 0.05);
    assert_eq!(p.summary(), inspect(&input[..]).unwrap());
    let mut out = Candidate::default();
    for packet in input.chunks_exact(129).skip(5) {
        let samples = out.decode(&packet[16..128]).unwrap();
        let (x, y) = samples
            .chunks_exact(4)
            .fold((0., 0.), |(x, y), s| (x + s[0] - s[2], y + s[1] - s[3]));
        assert!(x.hypot(y) > 8.);
    }
}
#[test]
fn clock_requires_valid_order_and_integrity() {
    let response = |stage: u8| {
        let mut c = vec![0u8; if stage == 1 { 15 } else { 21 }];
        c[0] = 0x55;
        c[1] = c.len() as u8;
        c[2] = 4;
        c[3] = checksum(&c[..3], 0x77, 0x8c) as u8;
        c[9..13].copy_from_slice(&[0x12, 0x58, 0, stage]);
        let n = c.len() - 2;
        let sum = checksum(&c[..n], 0x3692, 0x8408);
        c[n..].copy_from_slice(&sum.to_le_bytes());
        [vec![0xaa, 0, c.len() as u8], c, vec![0xa5]].concat()
    };
    let mut p = Probe::default();
    let a = response(1);
    let b = response(2);
    assert!(!p.ingest(&b));
    assert!(!p.second);
    let mut invalid = a.clone();
    invalid[7] ^= 1;
    assert!(!p.ingest(&invalid));
    assert!(!p.ingest(&a[..9]));
    assert!(p.ingest(&a[9..]));
    assert!(!p.ingest(&a));
    assert!(!p.ingest(&b));
    assert!(p.first && p.second);
}
#[test]
fn fragmented_audio() {
    let mut p = Probe::default();
    let mut b = [0; 129];
    b[0] = 0xaa;
    b[1] = 4;
    b[13] = 16;
    b[10] = 88;
    b[128] = 0xa5;
    for s in b.chunks(7) {
        assert!(!p.ingest(s));
    }
    assert_eq!(p.audio, 1);
    assert_eq!(p.sizes[&80], 1);
}
