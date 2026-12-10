//! Công cụ nền: kiểu lỗi, đọc file theo vị trí.

use std::cell::RefCell;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

pub type Res<T> = Result<T, String>;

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
