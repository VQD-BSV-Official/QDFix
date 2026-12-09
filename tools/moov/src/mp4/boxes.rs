//! Phân tích box MP4 (trong bộ nhớ và ở cấp cao nhất của file).

use crate::util::{be32, be64, Src};

pub struct BoxRef<'a> {
    pub typ: [u8; 4],
    pub payload: &'a [u8],
}

pub fn parse_boxes(d: &[u8]) -> Vec<BoxRef<'_>> {
    let mut out = Vec::new();
    let mut p = 0usize;
    while p + 8 <= d.len() {
        let mut size = be32(&d[p..]) as u64;
        let typ = [d[p + 4], d[p + 5], d[p + 6], d[p + 7]];
        let mut hdr = 8usize;
        if size == 1 {
            if p + 16 > d.len() {
                break;
            }
            size = be64(&d[p + 8..]);
            hdr = 16;
        } else if size == 0 {
            size = (d.len() - p) as u64;
        }
        if size < hdr as u64 || p as u64 + size > d.len() as u64 {
            break;
        }
        out.push(BoxRef { typ, payload: &d[p + hdr..p + size as usize] });
        p += size as usize;
    }
    out
}

pub fn find<'a>(bs: &[BoxRef<'a>], t: &[u8; 4]) -> Option<&'a [u8]> {
    bs.iter().find(|b| &b.typ == t).map(|b| b.payload)
}

pub struct TopBox {
    pub typ: [u8; 4],
    pub start: u64,
    pub size: u64,
    pub hdr: u64,
}

pub fn top_boxes(src: &Src) -> Vec<TopBox> {
    let mut v = Vec::new();
    let mut pos = 0u64;
    while pos + 8 <= src.len {
        let mut h = [0u8; 16];
        let n = if pos + 16 <= src.len { 16 } else { 8 };
        if !src.read_at(pos, &mut h[..n]) {
            break;
        }
        let mut size = be32(&h) as u64;
        let typ = [h[4], h[5], h[6], h[7]];
        let mut hdr = 8u64;
        if size == 1 {
            if n < 16 {
                break;
            }
            size = be64(&h[8..]);
            hdr = 16;
        } else if size == 0 {
            size = src.len - pos;
        }
        if size < hdr || pos + size > src.len {
            break;
        }
        v.push(TopBox { typ, start: pos, size, hdr });
        pos += size;
    }
    v
}
