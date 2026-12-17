//! Nhận diện fps thật của video từ chính file hỏng (không phụ thuộc fps ghi trong profile / file tham chiếu).
//!
//! Dữ liệu mdat Canon xen kẽ: ... video, audio, video, audio ... Giữa chunk audio đầu và chunk audio cuối,
//! số khung video và số khung audio phủ cùng một khoảng thời gian. Audio có nhịp cố định (AAC 1024 mẫu/khung)
//! nên fps = số khung video / thời lượng audio.

use super::Scan;
use crate::mp4::reference::RefTrack;

// Chỉ dùng biến thể NTSC (23.976/29.97/59.94): audio không đủ chính xác để phân biệt với 24/30/60,
// và main.rs giữ nguyên fps của profile nếu lệch dưới 0,5% nên profile 24/30/60 không bị đổi.
const STD: [f64; 7] = [23.976, 25.0, 29.97, 50.0, 59.94, 100.0, 119.88];

/// Trả về fps (đã làm tròn về giá trị chuẩn) hoặc None nếu chưa đủ dữ liệu / không khớp giá trị chuẩn nào.
/// `tracks`: số track audio nằm trong mdat (2 audio xen kẽ thì số khung audio quét được gấp đôi thời lượng thật).
pub fn detect(sc: &Scan, audio: &RefTrack, tracks: u64) -> Option<f64> {
    if audio.count == 0 || audio.dur == 0 || audio.media_ts == 0 {
        return None;
    }
    let a_sec = audio.dur as f64 / audio.count as f64 / audio.media_ts as f64; // giây / khung audio
    let idx: Vec<usize> = sc.chunks.iter().enumerate().filter(|(_, c)| !c.video).map(|(i, _)| i).collect();
    if idx.len() < 3 {
        return None;
    }
    let (first, last) = (idx[0], *idx.last()?);
    let v: u64 = sc.chunks[first..last].iter().filter(|c| c.video).map(|c| c.count as u64).sum();
    let a: u64 = sc.chunks[first..last].iter().filter(|c| !c.video).map(|c| c.count as u64).sum();
    let secs = (a / tracks.max(1)) as f64 * a_sec;
    if secs < 2.0 || v < 20 {
        return None;
    }
    let raw = v as f64 / secs;
    let best = STD.iter().copied().min_by(|x, y| (x - raw).abs().partial_cmp(&(y - raw).abs()).unwrap())?;
    ((best - raw).abs() / best < 0.04).then_some(best)
}

/// Đặt lại nhịp thời gian của track video theo fps (count/dur dùng để chia đều thời lượng mẫu).
pub fn apply(vide: &mut RefTrack, fps: f64) {
    vide.count = 1000;
    vide.dur = (vide.media_ts as f64 * 1000.0 / fps).round() as u64;
}
