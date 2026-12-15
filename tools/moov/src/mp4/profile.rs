//! Đọc profile QDP1 (tạo bằng mkprofile.py) thành `RefInfo`, dùng thay cho file tham chiếu.
//!
//! Bố cục (big-endian), khớp với hàm `pack` của mkprofile.py:
//!   "QDP1" | blob ftyp | blob moov (stbl rỗng) | u32 movie_ts | u8 cờ audio (bit0, bit1)
//!   | track video | [track audio 1] | [track audio 2] | u16 số Fx | Fx...
//! blob = u32 độ dài + dữ liệu.

use super::reference::{Fx, RefInfo, RefTrack, Vb};
use crate::util::{Res, Src};

const MAGIC: &[u8; 4] = b"QDP1";
const MAX_PROFILE: u64 = 64 << 20;
const BAD: &str = "profile is corrupt or truncated";

pub fn is_profile(src: &Src) -> bool {
    let mut h = [0u8; 4];
    src.read_at(0, &mut h) && &h == MAGIC
}

struct Rd<'a>(&'a [u8]);

impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> Res<&'a [u8]> {
        if n > self.0.len() {
            return Err(BAD.into());
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn arr<const N: usize>(&mut self) -> Res<[u8; N]> {
        let mut a = [0u8; N];
        a.copy_from_slice(self.take(N)?);
        Ok(a)
    }
    fn u8(&mut self) -> Res<u8> {
        Ok(self.arr::<1>()?[0])
    }
    fn u16(&mut self) -> Res<u16> {
        self.arr().map(u16::from_be_bytes)
    }
    fn u32(&mut self) -> Res<u32> {
        self.arr().map(u32::from_be_bytes)
    }
    fn u64(&mut self) -> Res<u64> {
        self.arr().map(u64::from_be_bytes)
    }
    fn blob(&mut self) -> Res<Vec<u8>> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
    }
    fn fx(&mut self) -> Res<Fx> {
        let size = self.u32()?;
        let [a, b, c, d] = self.arr::<4>()?;
        if size == 0 {
            return Err(BAD.into());
        }
        Ok(Fx { size, m: [a, b], v: [c, d] })
    }
}

fn vb(r: &mut Rd) -> Res<Vb> {
    let (lo, hi, mode) = (r.u64()?, r.u64()?, r.u64()?);
    let [m0, m1, v0, v1, aac, m3, v3, strong, ns, sf] = r.arr::<10>()?;
    let lead = if r.u8()? != 0 { Some(r.arr::<3>()?) } else { None };
    let mut set = [0u16; 8];
    for x in set.iter_mut() {
        *x = r.u16()?;
    }
    // chặn giá trị có thể làm bộ quét panic hoặc cấp phát quá lớn
    let ns_ok = ns <= 8 || (ns == 255 && sf < 13);
    if !ns_ok || (sf >= 13 && sf != 0xFF) || hi > 1 << 28 || lo > hi.max(8) || mode > 1 << 28 {
        return Err(BAD.into());
    }
    Ok(Vb {
        lo: lo as usize,
        hi: hi as usize,
        mode: mode as usize,
        m: [m0, m1],
        v: [v0, v1],
        aac: aac != 0,
        m3,
        v3,
        lead,
        strong: strong != 0,
        set,
        ns,
        sf,
    })
}

fn track(r: &mut Rd) -> Res<RefTrack> {
    let kind = r.arr::<4>()?;
    let (media_ts, count, dur) = (r.u32()?, r.u64()?, r.u64()?);
    let stsd = r.blob()?;
    let const_size = r.u32()?;
    let len_size = r.u8()? as usize;
    let bits = r.u8()?;
    let co64 = r.u8()? != 0;
    let codec = r.arr::<4>()?;
    let max_size = r.u32()?;
    let std = f64::from_bits(r.u64()?);
    let mut sig = Vec::new();
    for _ in 0..r.u16()? {
        sig.push((r.u16()?, r.u8()?));
    }
    let vb = if r.u8()? != 0 { Some(vb(r)?) } else { None };
    let fx = if r.u8()? != 0 { Some(r.fx()?) } else { None };
    let mut top3 = [false; 8];
    for (i, t) in top3.iter_mut().enumerate() {
        *t = bits >> i & 1 != 0;
    }
    if count == 0 || !(1..=4).contains(&len_size) || const_size > 1 << 24 {
        return Err(BAD.into());
    }
    Ok(RefTrack { kind, media_ts, count, dur, stsd, const_size, len_size, top3, co64, codec, vb, fx, sig, max_size, std })
}

fn audio(r: &mut Rd) -> Res<RefTrack> {
    let t = track(r)?;
    if &t.kind != b"soun" {
        return Err(BAD.into());
    }
    Ok(t)
}

pub fn load(src: &Src) -> Res<RefInfo> {
    if src.len > MAX_PROFILE {
        return Err(BAD.into());
    }
    let data = src.vec_at(0, src.len as usize).ok_or("cannot read profile")?;
    let mut r = Rd(&data);
    if &r.arr::<4>()? != MAGIC {
        return Err("not a QDP1 profile".into());
    }
    let ftyp = r.blob()?;
    let moov = r.blob()?;
    let movie_ts = r.u32()?;
    let flags = r.u8()?;
    if flags > 3 || ftyp.len() < 8 || &ftyp[4..8] != b"ftyp" {
        return Err(BAD.into());
    }
    let vide = track(&mut r)?;
    if &vide.kind != b"vide" || !matches!(&vide.codec, b"avc1" | b"avc3" | b"hvc1" | b"hev1" | b"mp4v") {
        return Err(BAD.into());
    }
    let soun = if flags & 1 != 0 { Some(audio(&mut r)?) } else { None };
    let soun2 = if flags & 2 != 0 { Some(audio(&mut r)?) } else { None };
    let mut fx = Vec::new();
    for _ in 0..r.u16()? {
        fx.push(r.fx()?);
    }
    if !r.0.is_empty() {
        return Err(BAD.into());
    }
    // cùng điều kiện như analyze_ref
    if let Some(a) = &soun {
        if a.const_size == 0 && a.vb.is_none() {
            return Err("profile VBR audio: missing frame header info".into());
        }
        if &vide.codec == b"mp4v" && (a.const_size == 0 || a.sig.len() < 3) {
            return Err("mp4v: only CBR audio with a recognizable header (e.g. AMR) or no audio is supported".into());
        }
    }
    Ok(RefInfo { ftyp, moov, movie_ts, vide, soun, soun2, fx })
}
