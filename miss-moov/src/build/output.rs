//! Chọn bố cục file đầu ra và ghi file.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use super::moov::{build_moov, NewTrack};
use crate::log;
use crate::mp4::reference::RefInfo;
use crate::scan::locate::Loc;
use crate::util::{p32, p64, Res, Src};

pub fn free_box(total: u64) -> Vec<u8> {
    let mut v = Vec::new();
    p32(&mut v, total as u32);
    v.extend_from_slice(b"free");
    v.resize(total as usize, 0);
    v
}

pub fn mdat_hdr(hdr: u64, data_len: u64) -> Vec<u8> {
    let mut v = Vec::new();
    if hdr == 16 {
        p32(&mut v, 1);
        v.extend_from_slice(b"mdat");
        p64(&mut v, 16 + data_len);
    } else {
        p32(&mut v, (8 + data_len) as u32);
        v.extend_from_slice(b"mdat");
    }
    v
}

pub fn copy_range<W: Write>(src: &Src, pos: u64, len: u64, w: &mut W) -> Res<()> {
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0u64;
    while done < len {
        let n = (len - done).min(buf.len() as u64) as usize;
        if !src.read_at(pos + done, &mut buf[..n]) {
            return Err("read error while copying data".into());
        }
        w.write_all(&buf[..n]).map_err(|e| format!("write error: {}", e))?;
        done += n as u64;
    }
    Ok(())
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

pub fn plan(ri: &RefInfo, vt: &NewTrack, at: Option<&NewTrack>, loc: &Loc, data_len: u64) -> Res<Plan> {
    let use64 = ri.vide.co64 || loc.data_start + data_len + (4 << 20) > 0xFFFF_FFF0;
    let moov0 = build_moov(ri, vt, at, 0, use64);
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
    let moov = build_moov(ri, vt, at, shift, use64);
    if moov.len() as u64 != ml {
        return Err("internal error: moov size changed".into());
    }
    Ok(Plan { layout, ftyp, moov, shift })
}

pub fn write(bsrc: &Src, out: &str, loc: &Loc, p: &Plan, data_len: u64) -> Res<()> {
    let f = File::create(out).map_err(|e| format!("cannot create '{}': {}", out, e))?;
    let mut w = BufWriter::with_capacity(1 << 20, f);
    let werr = |e: std::io::Error| format!("write error: {}", e);
    let mh = mdat_hdr(loc.hdr, data_len);
    let d_old = loc.data_start;
    match &p.layout {
        Layout::First { pad } => {
            w.write_all(&p.ftyp).map_err(werr)?;
            w.write_all(&p.moov).map_err(werr)?;
            if *pad > 0 {
                w.write_all(&free_box(*pad)).map_err(werr)?;
            }
            w.write_all(&mh).map_err(werr)?;
            copy_range(bsrc, d_old, data_len, &mut w)?;
        }
        Layout::LastKeep => {
            copy_range(bsrc, 0, d_old - loc.hdr, &mut w)?;
            w.write_all(&mh).map_err(werr)?;
            copy_range(bsrc, d_old, data_len, &mut w)?;
            w.write_all(&p.moov).map_err(werr)?;
        }
        Layout::LastFtyp { pad } => {
            w.write_all(&p.ftyp).map_err(werr)?;
            if *pad > 0 {
                w.write_all(&free_box(*pad)).map_err(werr)?;
            }
            w.write_all(&mh).map_err(werr)?;
            copy_range(bsrc, d_old, data_len, &mut w)?;
            w.write_all(&p.moov).map_err(werr)?;
        }
        Layout::Shifted => {
            w.write_all(&p.ftyp).map_err(werr)?;
            w.write_all(&mh).map_err(werr)?;
            copy_range(bsrc, d_old, data_len, &mut w)?;
            w.write_all(&p.moov).map_err(werr)?;
        }
    }
    w.flush().map_err(werr)?;
    Ok(())
}

/// Tên mặc định: <tên file hỏng bỏ đuôi>_R.mp4 (cùng thư mục).
pub fn default_out(bad: &str) -> String {
    let p = Path::new(bad);
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "out".to_string());
    p.with_file_name(format!("{}_R.mp4", stem)).to_string_lossy().into_owned()
}
