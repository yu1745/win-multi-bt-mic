use crate::config::Result;
use std::{ffi::c_void, ptr::null_mut, rc::Rc};
type H = *mut c_void;
#[repr(C, packed)]
struct Node {
    next: *mut Node,
    prev: H,
    path: [u8; 512],
    bus: H,
    descriptor: [u8; 18],
}
#[repr(C, packed)]
struct Bus {
    next: *mut Bus,
    prev: H,
    path: [u8; 512],
    nodes: *mut Node,
}
type Setup = unsafe extern "C" fn(H, *mut H, u8) -> i32;
struct Api {
    _dll: libloading::Library,
    close: unsafe extern "C" fn(H) -> i32,
    release: unsafe extern "C" fn(H, i32) -> i32,
    claim: unsafe extern "C" fn(H, i32) -> i32,
    alt: unsafe extern "C" fn(H, i32) -> i32,
    cmd: unsafe extern "C" fn(H, i32, i32, i32, i32, *const u8, i32, i32) -> i32,
    write: unsafe extern "C" fn(H, i32, *const u8, i32, i32) -> i32,
    interrupt: Setup,
    bulk: Setup,
    iso: unsafe extern "C" fn(H, *mut H, u8, i32) -> i32,
    submit: unsafe extern "C" fn(H, *mut u8, i32) -> i32,
    reap: unsafe extern "C" fn(H, i32) -> i32,
    cancel: unsafe extern "C" fn(H) -> i32,
    free: unsafe extern "C" fn(*mut H) -> i32,
}
struct Device {
    api: Api,
    h: H,
    voice: bool,
}
impl Drop for Device {
    fn drop(&mut self) {
        unsafe {
            if self.voice {
                (self.api.alt)(self.h, 0);
                (self.api.release)(self.h, 1);
            }
            (self.api.release)(self.h, 0);
            (self.api.close)(self.h);
        }
    }
}
fn check(n: i32, op: &str) -> Result<usize> {
    if n < 0 {
        Err(format!("libusb0 {op}: {n}").into())
    } else {
        Ok(n as usize)
    }
}
pub struct Transfer {
    dev: Rc<Device>,
    ctx: H,
    buf: Box<[u8]>,
    pending: bool,
}
impl Drop for Transfer {
    fn drop(&mut self) {
        unsafe {
            if self.pending {
                (self.dev.api.cancel)(self.ctx);
                if (self.dev.api.reap)(self.ctx, 500) == -116 {
                    // The Windows driver can keep returning timeout after cancellation.
                    // Keep the transfer allocation and device alive until this isolated
                    // radio process exits rather than freeing memory still owned by USB.
                    std::mem::forget(std::mem::take(&mut self.buf));
                    std::mem::forget(self.dev.clone());
                    return;
                }
            }
            (self.dev.api.free)(&mut self.ctx);
        }
    }
}
impl Transfer {
    fn new(dev: &Rc<Device>, ep: u8, packet: i32, len: usize) -> Result<Self> {
        unsafe {
            let mut ctx = null_mut();
            let a = &dev.api;
            check(
                match packet {
                    0 => (a.interrupt)(dev.h, &mut ctx, ep),
                    -1 => (a.bulk)(dev.h, &mut ctx, ep),
                    _ => (a.iso)(dev.h, &mut ctx, ep, packet),
                },
                "setup",
            )?;
            Ok(Self {
                dev: dev.clone(),
                ctx,
                buf: vec![0; len].into_boxed_slice(),
                pending: false,
            })
        }
    }
    pub fn submit(&mut self, data: &[u8]) -> Result<()> {
        if self.pending || data.len() > self.buf.len() {
            return Err("invalid transfer".into());
        }
        self.buf[..data.len()].copy_from_slice(data);
        let n = if data.is_empty() {
            self.buf.len()
        } else {
            data.len()
        };
        unsafe {
            check(
                (self.dev.api.submit)(self.ctx, self.buf.as_mut_ptr(), n as i32),
                "submit",
            )?;
        }
        self.pending = true;
        Ok(())
    }
    pub fn read(&mut self, ms: i32) -> Result<Option<&[u8]>> {
        if !self.pending {
            self.submit(&[])?
        }
        let n = unsafe { (self.dev.api.reap)(self.ctx, ms) };
        if n == -116 {
            return Ok(None);
        }
        self.pending = false;
        let size = check(n, "reap")?;
        Ok(Some(&self.buf[..size]))
    }
    pub fn send(&mut self, data: &[u8]) -> Result<()> {
        if self.pending && self.read(500)?.is_none() {
            return Err("SCO output timeout".into());
        }
        self.submit(data)
    }
}
pub struct Transport {
    device: Rc<Device>,
    pub event: Transfer,
    pub event_bytes: Vec<u8>,
    pub acl: Transfer,
    out: u8,
    alts: Vec<(u16, u8, u8, u8)>,
}
impl Transport {
    pub fn open(vid: u16, pid: u16) -> Result<Self> {
        unsafe {
            let dll = libloading::Library::new(
                std::path::PathBuf::from(std::env::var_os("SystemRoot").ok_or("SystemRoot")?)
                    .join("System32/libusb0.dll"),
            )?;
            macro_rules! sym {
                ($s:literal) => {
                    *dll.get(concat!("usb_", $s).as_bytes())?
                };
            }
            let init: unsafe extern "C" fn() = sym!("init");
            let buses: unsafe extern "C" fn() -> i32 = sym!("find_busses");
            let devices: unsafe extern "C" fn() -> i32 = sym!("find_devices");
            let list: unsafe extern "C" fn() -> *mut Bus = sym!("get_busses");
            let open: unsafe extern "C" fn(*mut Node) -> H = sym!("open");
            let desc: unsafe extern "C" fn(H, u8, u8, *mut u8, i32) -> i32 = sym!("get_descriptor");
            let api = Api {
                close: sym!("close"),
                release: sym!("release_interface"),
                claim: sym!("claim_interface"),
                alt: sym!("set_altinterface"),
                cmd: sym!("control_msg"),
                write: sym!("bulk_write"),
                interrupt: sym!("interrupt_setup_async"),
                bulk: sym!("bulk_setup_async"),
                iso: sym!("isochronous_setup_async"),
                submit: sym!("submit_async"),
                reap: sym!("reap_async_nocancel"),
                cancel: sym!("cancel_async"),
                free: sym!("free_async"),
                _dll: dll,
            };
            init();
            check(buses(), "buses")?;
            check(devices(), "devices")?;
            let mut b = list();
            let mut found = vec![];
            while !b.is_null() {
                let mut d = (*b).nodes;
                while !d.is_null() {
                    let p = (*d).descriptor;
                    if p[8..10] == vid.to_le_bytes() && p[10..12] == pid.to_le_bytes() {
                        found.push(d)
                    }
                    d = (*d).next;
                }
                b = (*b).next;
            }
            if found.len() != 1 {
                return Err("未找到唯一的专用接收器".into());
            }
            let h = open(found[0]);
            if h.is_null() {
                return Err("USB 打开失败".into());
            }
            let mut d = Device {
                api,
                h,
                voice: false,
            };
            check((d.api.claim)(h, 0), "claim HCI")?;
            let mut data = [0; 4096];
            let len = check(desc(h, 2, 0, data.as_mut_ptr(), 4096), "descriptor")?;
            let (mut ev, mut rx, mut tx) = (0, 0, 0);
            let mut alts = vec![];
            let mut iface = 255;
            let mut alt = 0;
            let mut pair = [0; 2];
            let mut bytes = 0;
            let mut p = &data[..len];
            while !p.is_empty() && p[0] >= 2 && p.len() >= p[0] as usize {
                let (t, rest) = p.split_at(p[0] as usize);
                p = rest;
                if t[1] == 4 && t.len() >= 9 {
                    iface = t[2];
                    alt = t[3];
                    pair = [0; 2];
                    bytes = 0;
                }
                if t[1] != 5 || t.len() < 7 {
                    continue;
                }
                let ep = t[2];
                let n = u16::from_le_bytes([t[4], t[5]]);
                match (iface, t[3] & 3, ep & 128 != 0) {
                    (0, 3, true) => ev = ep,
                    (0, 2, true) => rx = ep,
                    (0, 2, false) => tx = ep,
                    (1, 1, input) => {
                        pair[input as usize] = ep;
                        if !pair.contains(&0) && n == bytes {
                            alts.push((n, alt, pair[1], pair[0]))
                        }
                        bytes = n;
                    }
                    _ => {}
                }
            }
            if ev == 0 || rx == 0 || tx == 0 || alts.is_empty() {
                return Err(format!("HCI endpoints {ev} {rx} {tx} {alts:?}").into());
            }
            eprintln!("USB HCI {ev:02x}/{rx:02x}/{tx:02x}, SCO {alts:?}");
            check((d.api.claim)(h, 1), "claim SCO")?;
            d.voice = true;
            check((d.api.alt)(h, 0), "reset alt")?;
            let device = Rc::new(d);
            let mut event = Transfer::new(&device, ev, 0, 260)?;
            event.submit(&[])?;
            let mut acl = Transfer::new(&device, rx, -1, 4096)?;
            acl.submit(&[])?;
            Ok(Self {
                device,
                event,
                event_bytes: Vec::new(),
                acl,
                out: tx,
                alts,
            })
        }
    }
    pub fn cmd(&self, op: u16, args: &[u8]) -> Result<()> {
        let mut p = op.to_le_bytes().to_vec();
        p.push(args.len() as u8);
        p.extend(args);
        unsafe {
            check(
                (self.device.api.cmd)(
                    self.device.h,
                    0x20,
                    0,
                    0,
                    0,
                    p.as_ptr(),
                    p.len() as i32,
                    1000,
                ),
                "command",
            )?;
        }
        Ok(())
    }
    pub fn write(&self, data: &[u8]) -> Result<()> {
        unsafe {
            check(
                (self.device.api.write)(
                    self.device.h,
                    self.out as i32,
                    data.as_ptr(),
                    data.len() as i32,
                    1000,
                ),
                "ACL",
            )?;
        }
        Ok(())
    }
    pub fn voice(&self, n: u16) -> Result<(Vec<Transfer>, Transfer)> {
        let &(_, alt, rx, tx) = self
            .alts
            .iter()
            .find(|t| t.0 == n)
            .ok_or("不支持此 SCO 带宽")?;
        unsafe {
            check(
                (self.device.api.alt)(self.device.h, alt as i32),
                "select SCO",
            )?;
        }
        let mut incoming = vec![];
        for _ in 0..4 {
            let mut t = Transfer::new(&self.device, rx, n as i32, n as usize * 16)?;
            t.submit(&[])?;
            incoming.push(t);
        }
        Ok((incoming, Transfer::new(&self.device, tx, n as i32, 512)?))
    }
}
