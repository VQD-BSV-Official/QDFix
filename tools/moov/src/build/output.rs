//! Chọn bố cục file đầu ra và ghi file.

use std::fs::File;
use std::io::{BufWriter, Write};

use super::moov::{build_moov, NewTrack};
use crate::mp4::reference::RefInfo;
use crate::scan::locate::Loc;
use crate::util::{Res, Src};
use qdcore::io::copy_range;
use qdcore::mp4::{make_box, mdat_header};

fn free_box(total: u64) -> Vec<u8> {
    make_box(b"free", &vec![0; total as usize - 8])
}

fn copy<W: Write>(src: &Src, pos: u64, len: u64, w: &mut W) -> Res<()> {
    copy_range(&mut src.f.borrow_mut(), w, pos, len).map_err(|e| format!("copy error: {}", e))
}

pub enum Layout {
    First { pad: u64 },    // ftyp + moov + free + mdat (offset giữ nguyên)
    LastKeep,              // giữ nguyên phần đầu gốc + mdat + moov
    LastFtyp { pad: u64 }, // ftyp + free + mdat + moov (offset giữ nguyên)
    Shifted,               // ftyp + mdat + moov (offset dịch chuyển)
}

impl Layout {
    pub fn label(&self, shift: i64) -> String {
        match self {
            Layout::First { .. } => "ftyp + moov + free + mdat".to_string(),
            Layout::LastKeep => "original head + mdat + moov".to_string(),
            Layout::LastFtyp { .. } => "ftyp + free + mdat + moov".to_string(),
            Layout::Shifted => format!("ftyp + mdat + moov (shift {} B)", shift),
        }
    }
}

/// Kết quả lập kế hoạch: bố cục, ftyp, moov cuối cùng và độ dịch offset.
pub struct Plan {
    pub layout: Layout,
    pub ftyp: Vec<u8>,
    pub moov: Vec<u8>,
    pub shift: i64,
}

pub fn plan(ri: &RefInfo, vt: &NewTrack, ats: &[&NewTrack], loc: &Loc, data_len: u64) -> Res<Plan> {
    let use64 = ri.vide.co64 || loc.data_start + data_len + (4 << 20) > 0xFFFF_FFF0;
    let moov0 = build_moov(ri, vt, ats, 0, use64);
    let ftyp: Vec<u8> = loc.ftyp.clone().unwrap_or_else(|| ri.ftyp.clone());
    let fl = ftyp.len() as u64;
    let ml = moov0.len() as u64;
    let d_old = loc.data_start;
    let hdr = loc.hdr;
    let s: i64 = d_old as i64 - hdr as i64;

    let layout = if s >= 0 {
        let s = s as u64;
        if s == fl + ml || s >= fl + ml + 8 {
            Layout::First { pad: s - fl - ml }
        } else if loc.clean && s >= 8 {
            Layout::LastKeep
        } else if s == fl || s >= fl + 8 {
            Layout::LastFtyp { pad: s - fl }
        } else {
            Layout::Shifted
        }
    } else {
        Layout::Shifted
    };
    let shift: i64 = match layout {
        Layout::Shifted => (fl + hdr) as i64 - d_old as i64,
        _ => 0,
    };
    let moov = build_moov(ri, vt, ats, shift, use64);
    if moov.len() as u64 != ml {
        return Err("internal error: moov size changed".into());
    }
    Ok(Plan { layout, ftyp, moov, shift })
}

pub fn write(bsrc: &Src, out: &str, loc: &Loc, p: &Plan, data_len: u64) -> Res<()> {
    let f = File::create(out).map_err(|e| format!("cannot create '{}': {}", out, e))?;
    let mut w = BufWriter::with_capacity(1 << 20, f);
    let werr = |e: std::io::Error| format!("write error: {}", e);
    let mh = mdat_header(data_len, loc.hdr == 16);
    let d_old = loc.data_start;
    match &p.layout {
        Layout::First { pad } => {
            w.write_all(&p.ftyp).map_err(werr)?;
            w.write_all(&p.moov).map_err(werr)?;
            if *pad > 0 {
                w.write_all(&free_box(*pad)).map_err(werr)?;
            }
            w.write_all(&mh).map_err(werr)?;
            copy(bsrc, d_old, data_len, &mut w)?;
        }
        Layout::LastKeep => {
            copy(bsrc, 0, d_old - loc.hdr, &mut w)?;
            w.write_all(&mh).map_err(werr)?;
            copy(bsrc, d_old, data_len, &mut w)?;
            w.write_all(&p.moov).map_err(werr)?;
        }
        Layout::LastFtyp { pad } => {
            w.write_all(&p.ftyp).map_err(werr)?;
            if *pad > 0 {
                w.write_all(&free_box(*pad)).map_err(werr)?;
            }
            w.write_all(&mh).map_err(werr)?;
            copy(bsrc, d_old, data_len, &mut w)?;
            w.write_all(&p.moov).map_err(werr)?;
        }
        Layout::Shifted => {
            w.write_all(&p.ftyp).map_err(werr)?;
            w.write_all(&mh).map_err(werr)?;
            copy(bsrc, d_old, data_len, &mut w)?;
            w.write_all(&p.moov).map_err(werr)?;
        }
    }
    w.flush().map_err(werr)?;
    Ok(())
}
