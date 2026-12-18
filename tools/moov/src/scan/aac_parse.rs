//! Parser cú pháp AAC (raw_data_block): độ dài khung = số bit tới phần tử END, đệm 0 tới biên byte.
//! Chỉ đi qua cú pháp, không giải mã âm thanh. LC/Main; HE-AAC qua FIL; không hỗ trợ SSR/LTP/CCE.

use super::aac_tab::{swb, CB, PRED_MAX, SF};

struct Br<'a> {
    d: &'a [u8],
    p: usize,
}

impl Br<'_> {
    fn bit(&mut self) -> Option<u32> {
        let b = *self.d.get(self.p >> 3)?;
        let r = (b >> (7 - (self.p & 7)) & 1) as u32;
        self.p += 1;
        Some(r)
    }
    fn get(&mut self, n: u32) -> Option<u32> {
        (0..n).try_fold(0, |a, _| Some(a << 1 | self.bit()?))
    }
    fn skip(&mut self, n: usize) -> Option<()> {
        self.p += n;
        (self.p <= self.d.len() * 8).then_some(())
    }
    fn align(&mut self) {
        self.p = (self.p + 7) & !7;
    }
    fn huff(&mut self, t: &[(u32, u16)]) -> Option<u32> {
        let mut c = 0;
        for l in 1..=19u32 {
            c = c << 1 | self.bit()?;
            if let Ok(i) = t.binary_search_by_key(&(l << 20 | c), |e| e.0) {
                return Some(t[i].1 as u32);
            }
        }
        None
    }
}

struct Info {
    short: bool,
    max_sfb: usize,
    glen: [u8; 8],
    ng: usize,
}

fn info(r: &mut Br, sf: usize) -> Option<Info> {
    if r.bit()? != 0 {
        return None;
    }
    let short = r.get(2)? == 2;
    r.bit()?;
    let (mut glen, mut ng) = ([1u8; 8], 1);
    let max_sfb;
    if short {
        max_sfb = r.get(4)? as usize;
        let g = r.get(7)?;
        for i in (0..7).rev() {
            if g >> i & 1 != 0 {
                glen[ng - 1] += 1;
            } else {
                ng += 1;
            }
        }
        glen[ng..].fill(0);
    } else {
        max_sfb = r.get(6)? as usize;
        if r.bit()? != 0 {
            // dự đoán (Main): predictor_reset [+ nhóm], cờ theo sfb
            if r.bit()? != 0 {
                r.skip(5)?;
            }
            r.skip(max_sfb.min(PRED_MAX[sf] as usize))?;
        }
    }
    (max_sfb < swb(sf, short).len()).then_some(Info { short, max_sfb, glen, ng })
}

fn ics(r: &mut Br, sf: usize, common: Option<&Info>) -> Option<()> {
    r.skip(8)?; // global_gain
    let own;
    let i = match common {
        Some(i) => i,
        None => {
            own = info(r, sf)?;
            &own
        }
    };
    let (sb, esc) = if i.short { (3, 7) } else { (5, 31) };
    let mut cb = [[0u8; 64]; 8];
    for g in 0..i.ng {
        let mut k = 0;
        while k < i.max_sfb {
            let c = r.get(4)? as u8;
            if c == 12 {
                return None;
            }
            let mut len = 0;
            loop {
                let inc = r.get(sb)?;
                len += inc as usize;
                if inc != esc {
                    break;
                }
            }
            if k + len > i.max_sfb {
                return None;
            }
            cb[g][k..k + len].fill(c);
            k += len;
        }
    }
    let mut first_noise = true;
    for g in 0..i.ng {
        for &c in &cb[g][..i.max_sfb] {
            match c {
                0 => {}
                13 if first_noise => {
                    first_noise = false;
                    r.skip(9)?;
                }
                _ => {
                    r.huff(&SF)?;
                }
            }
        }
    }
    if r.bit()? != 0 {
        // pulse
        let n = r.get(2)? as usize + 1;
        r.skip(6 + 9 * n)?;
    }
    if r.bit()? != 0 {
        // TNS
        let (nw, nb, lb, ob) = if i.short { (8, 1, 4, 3) } else { (1, 2, 6, 5) };
        for _ in 0..nw {
            let nf = r.get(nb)?;
            if nf == 0 {
                continue;
            }
            let res = r.bit()?;
            for _ in 0..nf {
                r.skip(lb)?;
                let ord = r.get(ob)? as usize;
                if ord != 0 {
                    r.bit()?;
                    let comp = r.bit()?;
                    r.skip(ord * (3 + res - comp) as usize)?;
                }
            }
        }
    }
    if r.bit()? != 0 {
        return None; // gain control (SSR)
    }
    let off = swb(sf, i.short);
    for g in 0..i.ng {
        for s in 0..i.max_sfb {
            let c = cb[g][s] as usize;
            if !(1..=11).contains(&c) {
                continue;
            }
            // thứ tự hệ số trong băng không ảnh hưởng độ dài: cùng một codebook
            let w = (off[s + 1] - off[s]) as usize * i.glen[g] as usize;
            let dim = if c <= 4 { 4 } else { 2 };
            let radix = [3, 3, 3, 3, 9, 9, 8, 8, 13, 13, 17][c - 1];
            for _ in 0..w.div_ceil(dim) {
                let mut x = r.huff(CB[c - 1])?;
                if matches!(c, 1 | 2 | 5 | 6) {
                    continue; // có dấu trong mã, không có bit dấu
                }
                let (mut nz, mut esc) = (0, 0);
                for _ in 0..dim {
                    let v = x % radix;
                    x /= radix;
                    nz += (v != 0) as usize;
                    esc += (c == 11 && v == 16) as usize;
                }
                r.skip(nz)?;
                for _ in 0..esc {
                    let mut n = 4;
                    while r.bit()? != 0 {
                        n += 1;
                        if n > 12 {
                            return None;
                        }
                    }
                    r.skip(n)?;
                }
            }
        }
    }
    Some(())
}

/// global_gain của phần tử âm thanh đầu tiên (SCE/CPE) trong khung.
pub fn global_gain(d: &[u8], sf: usize) -> Option<u32> {
    if sf > 12 {
        return None;
    }
    let mut r = Br { d, p: 0 };
    let id = r.get(3)?;
    r.skip(4)?;
    match id {
        0 => {}
        1 => {
            if r.bit()? != 0 {
                let i = info(&mut r, sf)?;
                if r.get(2)? == 1 {
                    r.skip(i.ng * i.max_sfb)?;
                }
            }
        }
        _ => return None,
    }
    r.get(8)
}

/// ms_mask_present của CPE dùng common_window (0 = L/R, 1 = theo băng, 2 = M/S toàn dải); None: SCE / không common_window.
pub fn ms_mask(d: &[u8], sf: usize) -> Option<u32> {
    if sf > 12 {
        return None;
    }
    let mut r = Br { d, p: 0 };
    if r.get(3)? != 1 {
        return None;
    }
    r.skip(4)?;
    if r.bit()? == 0 {
        return None;
    }
    info(&mut r, sf)?;
    r.get(2)
}

/// Độ dài (byte) của khung AAC bắt đầu tại d[0]; None nếu cú pháp sai hoặc d bị cụt.
pub fn frame_len(d: &[u8], sf: usize) -> Option<usize> {
    if sf > 12 {
        return None;
    }
    let mut r = Br { d, p: 0 };
    let mut au = false; // đã có phần tử âm thanh (khung chỉ có END/FIL/DSE bị loại)
    for _ in 0..16 {
        match r.get(3)? {
            0 | 3 => {
                au = true;
                r.skip(4)?;
                ics(&mut r, sf, None)?;
            }
            1 => {
                au = true;
                r.skip(4)?;
                if r.bit()? != 0 {
                    let i = info(&mut r, sf)?;
                    match r.get(2)? {
                        0 | 2 => {}
                        1 => r.skip(i.ng * i.max_sfb)?,
                        _ => return None,
                    }
                    ics(&mut r, sf, Some(&i))?;
                    ics(&mut r, sf, Some(&i))?;
                } else {
                    ics(&mut r, sf, None)?;
                    ics(&mut r, sf, None)?;
                }
            }
            4 => {
                r.skip(4)?;
                let al = r.bit()?;
                let mut n = r.get(8)? as usize;
                if n == 255 {
                    n += r.get(8)? as usize;
                }
                if al != 0 {
                    r.align();
                }
                r.skip(n * 8)?;
            }
            5 => {
                r.skip(4 + 2 + 4)?;
                let (f, s, b) = (r.get(4)? as usize, r.get(4)? as usize, r.get(4)? as usize);
                let (l, a, c) = (r.get(2)? as usize, r.get(3)? as usize, r.get(4)? as usize);
                for w in [4, 4, 3] {
                    if r.bit()? != 0 {
                        r.skip(w)?; // mono/stereo mixdown 4 bit, matrix 3 bit
                    }
                }
                r.skip(5 * (f + s + b + c) + 4 * (l + a))?;
                r.align();
                let n = r.get(8)? as usize;
                r.skip(n * 8)?;
            }
            6 => {
                let mut n = r.get(4)? as usize;
                if n == 15 {
                    n += r.get(8)? as usize - 1;
                }
                r.skip(n * 8)?;
            }
            7 if au => {
                let end = (r.p + 7) & !7;
                if r.get((end - r.p) as u32)? != 0 {
                    return None;
                }
                return Some(end / 8);
            }
            _ => return None, // CCE
        }
    }
    None
}
