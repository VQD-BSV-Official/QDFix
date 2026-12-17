//! Đo độ lệch audio/video dọc theo file, bù tại chỗ mất dữ liệu, cắt đuôi audio thừa.

use crate::build::moov::NewTrack;
use crate::scan::Chunk;

const JUMP: f64 = 0.5; // giây: bước nhảy nhỏ hơn coi là dao động xen kẽ
const TAIL: f64 = 0.1; // giây: đuôi audio thừa ít hơn thì bỏ qua
const RATE: f64 = 0.02; // lệch tăng đều quá 2%: sai fps / sample rate

/// (chỉ số chunk, audio - video tính bằng giây) sau mỗi chunk audio, kèm mốc thời gian video.
fn curve(ch: &[Chunk], v: f64, a: f64) -> Vec<(usize, f64, f64)> {
    let (mut tv, mut ta) = (0.0, 0.0);
    let mut out = Vec::new();
    for (i, c) in ch.iter().enumerate() {
        if c.video {
            tv += c.count as f64 * v;
        } else {
            ta += c.count as f64 * a;
            out.push((i, tv, ta - tv));
        }
    }
    out
}

fn median(p: &[(usize, f64, f64)]) -> f64 {
    let mut d: Vec<f64> = p.iter().map(|x| x.2).collect();
    d.sort_by(|a, b| a.total_cmp(b));
    d.get(d.len() / 2).copied().unwrap_or(0.0)
}

#[derive(Default)]
pub struct Report {
    /// (chunk tại chỗ hỏng, giây): dương = thiếu video, âm = thiếu audio
    pub jumps: Vec<(usize, f64)>,
    /// tốc độ trôi (giây lệch / giây video) sau khi đã loại các bước nhảy
    pub slope: f64,
}

/// `v`, `a`: giây mỗi khung video / audio. Với 2 track, `a` là giây mỗi khung chia 2.
pub fn measure(ch: &[Chunk], gaps: &[usize], v: f64, a: f64) -> Report {
    let mut c = curve(ch, v, a);
    let mut r = Report::default();
    for &g in gaps {
        let k = c.partition_point(|x| x.0 < g);
        if k == 0 || k == c.len() {
            continue;
        }
        let j = median(&c[k..(k + 5).min(c.len())]) - median(&c[k.saturating_sub(5)..k]);
        if j.abs() > JUMP {
            r.jumps.push((g, j));
            c[k..].iter_mut().for_each(|x| x.2 -= j);
        }
    }
    let n = c.len();
    if n >= 10 {
        let w = n / 10 + 2;
        let span = c[n - 1 - w / 2].1 - c[w / 2].1;
        if span > 5.0 {
            r.slope = (median(&c[n - w..]) - median(&c[..w])) / span;
        }
    }
    r
}

impl Report {
    pub fn bad_rate(&self) -> bool {
        self.slope.abs() > RATE
    }
}

/// Kéo dài khung `i` (0-based) thêm `extra` đơn vị thời gian.
fn hold(t: &mut NewTrack, i: u64, extra: u32) {
    let mut first = 0u64;
    for k in 0..t.durs.len() {
        let (n, d) = t.durs[k];
        if i < first + n as u64 {
            let before = (i - first) as u32;
            let mut new = Vec::new();
            if before > 0 {
                new.push((before, d));
            }
            new.push((1, d.saturating_add(extra)));
            if n > before + 1 {
                new.push((n - before - 1, d));
            }
            t.durs.splice(k..=k, new);
            t.media_dur += extra as u64;
            return;
        }
        first += n as u64;
    }
}

/// Bù các bước nhảy. `vts`/`ats`: timescale; `tracks`: số track audio.
pub fn compensate(r: &Report, ch: &[Chunk], vt: &mut NewTrack, vts: u32, at: &mut [NewTrack], ats: &[u32]) {
    let tracks = at.len().max(1) as u64;
    for &(g, j) in &r.jumps {
        let count = |video: bool| ch[..g].iter().filter(|c| c.video == video).map(|c| c.count as u64).sum::<u64>();
        if j > 0.0 {
            hold(vt, count(true).saturating_sub(1), (j * vts as f64).round() as u32);
        } else {
            let i = (count(false) / tracks).saturating_sub(1);
            for (t, &ts) in at.iter_mut().zip(ats) {
                hold(t, i, (-j * ts as f64).round() as u32);
            }
        }
    }
}

/// Bỏ các khung audio nằm sau khi video đã hết. Trả về số giây đã cắt.
pub fn trim_tail(t: &mut NewTrack, ts: u32, video_sec: f64) -> f64 {
    let limit = (video_sec * ts as f64) as u64;
    let excess = t.media_dur.saturating_sub(limit) as f64 / ts as f64;
    // thừa quá 20% thì không phải đuôi cụt: không cắt
    if excess <= TAIL || excess > video_sec * 0.2 {
        return 0.0;
    }
    let old = t.media_dur;
    while t.n > 1 {
        let Some(last) = t.durs.last_mut() else { break };
        let d = last.1 as u64;
        if t.media_dur < limit + d {
            break;
        }
        t.media_dur -= d;
        t.n -= 1;
        last.0 -= 1;
        if last.0 == 0 {
            t.durs.pop();
        }
        if let Some(c) = t.chunks.last_mut() {
            c.1 -= 1;
            if c.1 == 0 {
                t.chunks.pop();
            }
        }
    }
    t.sizes.truncate(t.n as usize);
    (old - t.media_dur) as f64 / ts as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(n: usize, lost_at: usize) -> Vec<Chunk> {
        (0..n)
            .flat_map(|i| {
                let v = if (lost_at..lost_at + 3).contains(&i) { 0 } else { 30 };
                [Chunk { video: true, off: 0, count: v }, Chunk { video: false, off: 0, count: 47 }]
            })
            .collect()
    }

    #[test]
    fn jump_found_without_slope() {
        let r = measure(&data(40, 20), &[40], 1.0 / 30.0, 1.0 / 47.0);
        assert_eq!(r.jumps.len(), 1);
        assert!((r.jumps[0].1 - 3.0).abs() < 0.01 && !r.bad_rate());
    }

    #[test]
    fn wrong_fps_is_rate() {
        let r = measure(&data(40, 99), &[], 1.0 / 25.0, 1.0 / 47.0);
        assert!(r.jumps.is_empty() && r.bad_rate());
    }

    #[test]
    fn tail_trim() {
        let mut t = NewTrack { n: 110, sizes: vec![1; 110], const_size: 0, chunks: (0..110).map(|i| (i, 1)).collect(), sync: vec![], durs: vec![(110, 100)], media_dur: 11000 };
        assert!((trim_tail(&mut t, 1000, 10.0) - 1.0).abs() < 1e-9);
        assert_eq!((t.n, t.sizes.len(), t.chunks.len()), (100, 100, 100));
    }
}
