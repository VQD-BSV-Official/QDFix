//! miss-moov: một exe cho mọi kiểu sửa file.
//! File này chỉ đọc tham số rồi gọi thư viện tương ứng trong tools/.

use std::{env, process};

const HELP: &str = r"miss-moov - repair broken video/audio files
Usage: miss-moov [TYPE] <files...> [options]

  TYPE        files                               repairs
  (none)      <good | .qdp | folder> <bad>        MP4/MOV/3GP, missing moov
  --dat       <good.mp4> <bad.dat> [out]          DAT, rebuild moov
  --rsv       <good.mp4> <bad.rsv> [out]          RSV, rebuild moov
  --mxf       <good.mxf> <bad.mxf> [out]          MXF structure
  --wav       [good.wav] <bad.wav> [out]          WAV structure
  --ransom    <bad.mp4> [out]                     MP4 ransomware damage

  -h, --help  show this help

Default output: <bad>_R.<ext> (same folder as the input)

Options (missing moov only):
  -vid        extract raw video  -> <bad>_vid.<ext>
  -aud        extract raw audio  -> <bad>_aud.<ext>
  --2track    split 2 audio tracks stored back to back
  --sync      sync audio with video

Examples:
  miss-moov good.mp4 bad.mp4
  miss-moov good.mp4 bad.mp4 -vid -aud
  miss-moov --dat good.mp4 bad.dat
  miss-moov --rsv good.mp4 bad.rsv
  miss-moov --mxf good.mxf bad.mxf
  miss-moov --wav bad.wav
  miss-moov --ransom bad.mp4.jjww";

/// (tham số, hàm chạy, số file tối thiểu, số file tối đa)
type Kind = (&'static str, fn(Vec<String>), usize, usize);

const KINDS: [Kind; 5] = [
    ("--dat", qd_dat::cli, 2, 3),
    ("--rsv", qd_rsv::cli, 2, 3),
    ("--mxf", qd_mxf::cli, 2, 3),
    ("--wav", qd_wav::cli, 1, 3),
    ("--ransom", qd_ransom::cli, 1, 2),
];

fn fail(msg: &str) -> ! {
    if !msg.is_empty() {
        eprintln!("Error: {msg}\n");
    }
    eprintln!("{HELP}");
    process::exit(2)
}

fn main() {
    let mut kind: Option<&Kind> = None;
    let mut files: Vec<String> = Vec::new();
    let mut opts: Vec<String> = Vec::new();
    for a in env::args().skip(1) {
        if a == "-h" || a == "--help" {
            println!("{HELP}");
            return;
        }
        if let Some(k) = KINDS.iter().find(|k| k.0 == a) {
            if kind.replace(k).is_some() {
                fail("use only one TYPE per run");
            }
        } else if matches!(a.as_str(), "-vid" | "-aud" | "--2track" | "--sync") {
            opts.push(a);
        } else if a.len() > 1 && a.starts_with('-') {
            fail(&format!("unknown option {a}"));
        } else {
            files.push(a);
        }
    }
    match kind {
        None => {
            if files.len() != 2 {
                fail("");
            }
            files.extend(opts);
            qd_moov::cli(files);
        }
        Some(&(name, run, min, max)) => {
            if !opts.is_empty() {
                fail(&format!("{} cannot be used with {name}", opts.join(" ")));
            }
            if files.len() < min || files.len() > max {
                fail(&format!("wrong number of files for {name}"));
            }
            run(files);
        }
    }
}
