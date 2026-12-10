//! Đọc/ghi số, đọc file theo vị trí, tên file output.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

// ── đọc số: bản trả về giá trị sẽ panic nếu thiếu byte, bản `*_at` trả None ──

pub fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}
pub fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}
pub fn be64(b: &[u8]) -> u64 {
    u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}
pub fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn at(b: &[u8], o: usize, n: usize) -> Option<&[u8]> {
    b.get(o..o.checked_add(n)?)
}
pub fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    at(b, o, 2).map(be16)
}
pub fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    at(b, o, 4).map(be32)
}
pub fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    at(b, o, 8).map(be64)
}
pub fn le16_at(b: &[u8], o: usize) -> Option<u16> {
    at(b, o, 2).map(|x| u16::from_le_bytes([x[0], x[1]]))
}
pub fn le32_at(b: &[u8], o: usize) -> Option<u32> {
    at(b, o, 4).map(le32)
}

// ── ghi số big-endian: `put*` nối vào cuối, `set*` ghi đè tại vị trí `o` ──

pub fn put32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_be_bytes());
}
pub fn put64(v: &mut Vec<u8>, x: u64) {
    v.extend_from_slice(&x.to_be_bytes());
}
pub fn set32(b: &mut [u8], o: usize, x: u32) {
    b[o..o + 4].copy_from_slice(&x.to_be_bytes());
}
pub fn set64(b: &mut [u8], o: usize, x: u64) {
    b[o..o + 8].copy_from_slice(&x.to_be_bytes());
}

// ── đọc file theo vị trí ──

/// Đọc tại `pos` tới khi đầy `buf` hoặc hết file; trả về số byte đọc được.
pub fn read_full(f: &mut File, pos: u64, buf: &mut [u8]) -> io::Result<usize> {
    f.seek(SeekFrom::Start(pos))?;
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// Đọc đúng `buf.len()` byte tại `pos`.
pub fn read_exact_at(f: &mut File, pos: u64, buf: &mut [u8]) -> io::Result<()> {
    f.seek(SeekFrom::Start(pos))?;
    f.read_exact(buf)
}

pub fn read_vec(f: &mut File, pos: u64, n: usize) -> io::Result<Vec<u8>> {
    let mut v = vec![0u8; n];
    read_exact_at(f, pos, &mut v)?;
    Ok(v)
}

/// Chép đúng `len` byte từ vị trí `pos` của `src` sang `dst`.
pub fn copy_range<W: Write + ?Sized>(src: &mut File, dst: &mut W, pos: u64, len: u64) -> io::Result<()> {
    src.seek(SeekFrom::Start(pos))?;
    let mut buf = vec![0u8; len.min(4 << 20) as usize];
    let mut left = len;
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        src.read_exact(&mut buf[..n])?;
        dst.write_all(&buf[..n])?;
        left -= n as u64;
    }
    Ok(())
}

// ── output ──

/// `<thư mục của input>/<tên input bỏ đuôi>_<tag>.<ext>`
pub fn tagged_out(input: impl AsRef<Path>, tag: &str, ext: &str) -> PathBuf {
    let p = input.as_ref();
    let stem = p.file_stem().map_or_else(|| "out".into(), |s| s.to_string_lossy());
    p.with_file_name(format!("{stem}_{tag}.{ext}"))
}

/// Tên mặc định của file đã sửa: `<tên>_R.<ext>`.
pub fn default_out(input: impl AsRef<Path>, ext: &str) -> PathBuf {
    tagged_out(input, "R", ext)
}

/// Gọi TRƯỚC khi tạo file output: từ chối nếu output chính là một trong các file đầu vào.
pub fn check_output(out: impl AsRef<Path>, inputs: &[&Path]) -> Result<(), String> {
    let out = out.as_ref();
    // output chưa tồn tại thì không thể trùng file nào
    let Ok(o) = fs::canonicalize(out) else { return Ok(()) };
    if inputs.iter().any(|i| fs::canonicalize(i).is_ok_and(|i| i == o)) {
        return Err(format!("output must not be one of the input files: {}", out.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_guard() {
        assert_eq!(default_out("a/b.c.dat", "mp4"), PathBuf::from("a/b.c_R.mp4"));
        let me = Path::new("Cargo.toml");
        assert!(check_output("./Cargo.toml", &[me]).is_err());
        assert!(check_output("no_such_file", &[me]).is_ok());
    }
}
