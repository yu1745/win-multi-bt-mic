use crate::config::Result;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use windows::{
    Win32::{
        Foundation::*,
        System::{JobObjects::*, Memory::*},
    },
    core::{PCWSTR, w},
};
pub const STATE: usize = 0;
pub const PEAK: usize = 1;
pub const RATE: usize = 2;
pub const GAIN: usize = 3;
pub const MUTE: usize = 4;
pub const LOST: usize = 5;
pub const FRAMES: usize = 6;
pub const DROPPED: usize = 7;
pub const COMMAND: usize = 8;
pub const STOP: u32 = 1;
pub const RECONNECT: u32 = 2;
pub const SCAN: u32 = 3;
const KEY: PCWSTR = w!("Local\\WirelessMic.Rust.Audio.v1");
pub struct Shared(MEMORY_MAPPED_VIEW_ADDRESS, HANDLE);
impl Shared {
    pub fn open(create: bool) -> Result<Self> {
        unsafe {
            let h = if create {
                let h = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, 64, KEY)?;
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    CloseHandle(h)?;
                    return Err("音频引擎已运行".into());
                }
                h
            } else {
                OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, KEY)?
            };
            let ptr = MapViewOfFile(h, FILE_MAP_ALL_ACCESS, 0, 0, 64);
            if ptr.Value.is_null() {
                CloseHandle(h)?;
                return Err("无法映射音频状态".into());
            }
            Ok(Self(ptr, h))
        }
    }
    fn field(&self, i: usize) -> &AtomicU32 {
        assert!(i < 16);
        // The mapping is 64 bytes, page aligned, and always accessed atomically.
        unsafe { &*self.0.Value.cast::<AtomicU32>().add(i) }
    }
    pub fn get(&self, i: usize) -> u32 {
        self.field(i).load(Relaxed)
    }
    pub fn set(&self, i: usize, n: u32) {
        self.field(i).store(n, Relaxed)
    }
    pub fn take(&self, i: usize) -> u32 {
        self.field(i).swap(0, Relaxed)
    }
}
impl Drop for Shared {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.0);
            let _ = CloseHandle(self.1);
        }
    }
}
pub struct Job(HANDLE);
impl Job {
    pub fn track(child: &std::process::Child) -> Result<Self> {
        use std::os::windows::io::AsRawHandle;
        unsafe {
            let j = Self(CreateJobObjectW(None, PCWSTR::null())?);
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                j.0,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                size_of_val(&info) as u32,
            )?;
            AssignProcessToJobObject(j.0, HANDLE(child.as_raw_handle()))?;
            Ok(j)
        }
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
