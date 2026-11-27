//! Công cụ nền: kiểu lỗi, đọc/ghi byte big-endian, đọc file theo vị trí.

use std::cell::RefCell;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

pub type Res<T> = Result<T, String>;

// ───────────────────────── tiện ích byte ─────────────────────────

pub fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}
pub fn be64(b: &[u8]) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[..8]);
    u64::from_be_bytes(a)
}
pub fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4).map(be32)
}
pub fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    b.get(o..o + 8).map(be64)
}
pub fn p32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_be_bytes());
}
pub fn p64(v: &mut Vec<u8>, x: u64) {
    v.extend_from_slice(&x.to_be_bytes());
}
pub fn mk(typ: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(payload.len() + 8);
    p32(&mut v, (payload.len() + 8) as u32);
    v.extend_from_slice(typ);
    v.extend_from_slice(payload);
    v
}

// ───────────────────────── đọc file theo vị trí ─────────────────────────

pub struct Src {
    pub f: RefCell<File>,
    pub len: u64,
}

impl Src {
    pub fn open(path: &str) -> Res<Src> {
        let f = File::open(path).map_err(|e| format!("cannot open '{}': {}", path, e))?;
        let len = f.metadata().map_err(|e| e.to_string())?.len();
        Ok(Src { f: RefCell::new(f), len })
    }
    pub fn read_at(&self, pos: u64, buf: &mut [u8]) -> bool {
        match pos.checked_add(buf.len() as u64) {
            Some(e) if e <= self.len => {}
            _ => return false,
        }
        let mut f = self.f.borrow_mut();
        f.seek(SeekFrom::Start(pos)).is_ok() && f.read_exact(buf).is_ok()
    }
    pub fn vec_at(&self, pos: u64, n: usize) -> Option<Vec<u8>> {
        let mut v = vec![0u8; n];
        if self.read_at(pos, &mut v) {
            Some(v)
        } else {
            None
        }
    }
    pub fn byte(&self, pos: u64) -> Option<u8> {
        let mut b = [0u8; 1];
        if self.read_at(pos, &mut b) {
            Some(b[0])
        } else {
            None
        }
    }
}
