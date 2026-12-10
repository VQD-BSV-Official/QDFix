//! Box MP4: đọc header, ghi box, header mdat, duration, bảng mẫu.

use crate::io::{be32, be64, put32, put64, read_full, set32, set64};
use std::fs::File;
use std::io;

// ── đọc box ──

#[derive(Clone, Copy)]
pub struct Header {
    pub typ: [u8; 4],
    pub hdr: u64,  // 8 hoặc 16
    pub size: u64, // cả header; CÓ THỂ lớn hơn phần còn lại, nơi gọi tự quyết định
}

/// `h`: các byte đầu box (tối đa 16 byte là đủ); `remaining`: số byte từ đầu box tới hết vùng.
/// None nếu thiếu byte hoặc size nhỏ hơn header.
/// So sánh `size > remaining`, không cộng `pos + size` vì size hỏng có thể làm tràn số.
pub fn header(h: &[u8], remaining: u64) -> Option<Header> {
    if h.len() < 8 {
        return None;
    }
    let typ = [h[4], h[5], h[6], h[7]];
    let (size, hdr) = match be32(h) {
        1 if h.len() >= 16 => (be64(&h[8..]), 16),
        0 => (remaining, 8),
        n => (n as u64, 8),
    };
    (size >= hdr).then_some(Header { typ, hdr, size })
}

/// Các box cấp cao nhất của file: (vị trí, header). Dừng ở box hỏng đầu tiên.
pub fn file_boxes(f: &mut File, len: u64) -> io::Result<Vec<(u64, Header)>> {
    let (mut v, mut pos) = (Vec::new(), 0u64);
    while len - pos >= 8 {
        let mut h = [0u8; 16];
        let n = read_full(f, pos, &mut h)?;
        match header(&h[..n], len - pos) {
            Some(b) if b.size <= len - pos => {
                v.push((pos, b));
                pos += b.size;
            }
            _ => break,
        }
    }
    Ok(v)
}

// ── ghi box ──

/// Ghi box vào cuối `o`; nội dung do `f` ghi, size được điền sau.
pub fn write_box(o: &mut Vec<u8>, typ: &[u8; 4], f: impl FnOnce(&mut Vec<u8>)) {
    let s = o.len();
    put32(o, 0);
    o.extend_from_slice(typ);
    f(o);
    let n = (o.len() - s) as u32;
    set32(o, s, n);
}

pub fn make_box(typ: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(payload.len() + 8);
    write_box(&mut v, typ, |o| o.extend_from_slice(payload));
    v
}

/// Header mdat cho `data_len` byte dữ liệu. `large` = dạng 16 byte (size 64-bit).
pub fn mdat_header(data_len: u64, large: bool) -> Vec<u8> {
    let mut v = Vec::with_capacity(16);
    put32(&mut v, if large { 1 } else { (8 + data_len) as u32 });
    v.extend_from_slice(b"mdat");
    if large {
        put64(&mut v, 16 + data_len);
    }
    v
}

// ── timescale / duration của mvhd, mdhd, tkhd (payload = sau header box) ──

/// timescale của mvhd / mdhd.
pub fn timescale(p: &[u8]) -> Option<u32> {
    let o = if *p.first()? == 1 { 20 } else { 12 };
    p.get(o..o + 4).map(be32)
}

/// (offset, độ rộng) của trường duration.
fn dur_field(typ: &[u8; 4], p: &[u8]) -> Option<(usize, usize)> {
    let v1 = *p.first()? == 1;
    let (o, w) = match (typ == b"tkhd", v1) {
        (true, false) => (20, 4),
        (true, true) => (28, 8),
        (false, false) => (16, 4),
        (false, true) => (24, 8),
    };
    (p.len() >= o + w).then_some((o, w))
}

pub fn duration(typ: &[u8; 4], p: &[u8]) -> Option<u64> {
    let (o, w) = dur_field(typ, p)?;
    Some(if w == 8 { be64(&p[o..]) } else { be32(&p[o..]) as u64 })
}

/// Ghi duration (bản 32-bit bị chặn ở u32::MAX). false nếu payload quá ngắn.
pub fn set_duration(typ: &[u8; 4], p: &mut [u8], v: u64) -> bool {
    match dur_field(typ, p) {
        Some((o, 8)) => set64(p, o, v),
        Some((o, _)) => set32(p, o, v.min(u32::MAX as u64) as u32),
        None => return false,
    }
    true
}

// ── bảng mẫu: mỗi hàm trả về payload của box (gồm 4 byte version/flags) ──

/// Gộp các giá trị liên tiếp giống nhau thành (số lần, giá trị).
pub fn rle(values: impl IntoIterator<Item = u32>) -> Vec<(u32, u32)> {
    let mut r: Vec<(u32, u32)> = Vec::new();
    for v in values {
        match r.last_mut() {
            Some(l) if l.1 == v => l.0 += 1,
            _ => r.push((1, v)),
        }
    }
    r
}

fn table(vf: &[u8], entries: usize) -> Vec<u8> {
    let mut p = vf[..4].to_vec();
    put32(&mut p, entries as u32);
    p
}

fn pairs(vf: &[u8], e: &[(u32, u32)]) -> Vec<u8> {
    let mut p = table(vf, e.len());
    for &(a, b) in e {
        put32(&mut p, a);
        put32(&mut p, b);
    }
    p
}

/// (số mẫu, delta)
pub fn stts(e: &[(u32, u32)]) -> Vec<u8> {
    pairs(&[0; 4], e)
}

/// (số mẫu, offset). `vf` = version/flags (giữ của file tham chiếu nếu có).
pub fn ctts(vf: &[u8], e: &[(u32, u32)]) -> Vec<u8> {
    pairs(vf, e)
}

/// Số thứ tự (từ 1) của các mẫu sync.
pub fn stss(samples: &[u32]) -> Vec<u8> {
    let mut p = table(&[0; 4], samples.len());
    samples.iter().for_each(|&s| put32(&mut p, s));
    p
}

/// `chunks`: (số mẫu trong chunk, chỉ số sample description) theo thứ tự chunk.
pub fn stsc(chunks: impl IntoIterator<Item = (u32, u32)>) -> Vec<u8> {
    let mut runs: Vec<(u32, u32, u32)> = Vec::new(); // (chunk đầu, số mẫu, desc)
    for (i, (n, desc)) in chunks.into_iter().enumerate() {
        if runs.last().map_or(true, |l| l.1 != n || l.2 != desc) {
            runs.push((i as u32 + 1, n, desc));
        }
    }
    let mut p = table(&[0; 4], runs.len());
    for (first, n, desc) in runs {
        put32(&mut p, first);
        put32(&mut p, n);
        put32(&mut p, desc);
    }
    p
}

/// `fixed` != 0: mọi mẫu cùng cỡ, `sizes` bị bỏ qua.
pub fn stsz(fixed: u32, count: u32, sizes: &[u32]) -> Vec<u8> {
    let mut p = vec![0; 4];
    put32(&mut p, fixed);
    put32(&mut p, count);
    if fixed == 0 {
        sizes.iter().for_each(|&s| put32(&mut p, s));
    }
    p
}

/// (loại box, payload): co64 nếu `large`, ngược lại stco.
pub fn chunk_offsets(offs: &[u64], large: bool) -> ([u8; 4], Vec<u8>) {
    let mut p = table(&[0; 4], offs.len());
    for &o in offs {
        if large {
            put64(&mut p, o);
        } else {
            put32(&mut p, o as u32);
        }
    }
    (if large { *b"co64" } else { *b"stco" }, p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broken_sizes_and_tables() {
        let mut h = [0u8; 16];
        set32(&mut h, 0, 1);
        set64(&mut h, 8, u64::MAX);
        assert!(header(&h, 100).unwrap().size > 100);
        assert!(header(&h[..8], 100).is_none());
        assert_eq!(rle([5, 5, 7]), vec![(2, 5), (1, 7)]);
        assert_eq!(mdat_header(2, false), [0, 0, 0, 10, b'm', b'd', b'a', b't']);
    }
}
