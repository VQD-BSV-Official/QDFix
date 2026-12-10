//! Phân tích box MP4 trong bộ nhớ.

use qdcore::mp4::header;

pub struct BoxRef<'a> {
    pub typ: [u8; 4],
    pub payload: &'a [u8],
}

pub fn parse_boxes(d: &[u8]) -> Vec<BoxRef<'_>> {
    let mut out = Vec::new();
    let mut p = 0usize;
    while let Some(h) = header(&d[p..], (d.len() - p) as u64) {
        if h.size > (d.len() - p) as u64 {
            break;
        }
        out.push(BoxRef { typ: h.typ, payload: &d[p + h.hdr as usize..p + h.size as usize] });
        p += h.size as usize;
    }
    out
}

pub fn find<'a>(bs: &[BoxRef<'a>], t: &[u8; 4]) -> Option<&'a [u8]> {
    bs.iter().find(|b| &b.typ == t).map(|b| b.payload)
}
