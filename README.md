## ***Developed by Vũ Quang Đại / <QDai.Dev08@gmail.com>***
> [!IMPORTANT]
> This software was built by me, at no cost and without outside support. Please respect the effort behind it.
> **Do not copy the code and pass it off as your own**, e.g. by replacing **Author & Developed by: Vu Quang Dai** with your name. It is open source and you may modify it, but credit is required.
> - ✍️ ~99% hand-written; the remaining ~1% used AI only to simplify the code
> -  ⏱️ Many mistakes and countless hours went into getting it right
> - 🎯 Planned to continue up to **v2.0.0**, then stop (limited funding, research is time-consuming)

---
> [!NOTE]
**```Your device isn't listed, or your file can't be recovered? Help improve the tool:```**
> - Open an **Issue** / **Pull Request** with the device model, codec, and the command you ran.
> - Or **send the files by email** to **QDai.Dev08@gmail.com** with:
> - `good.mp4`: an intact file from the same device and settings
> - `bad.mp4`: the broken file (if it is large, the first part including the `mdat` start is enough)
> - Device model, firmware, and the error output of `miss-moov`



---
***If this project helps you, consider donating:***

<p align="center">
  <img src="https://vietqr.app/img?acc=0855169179&bank=MBBank&des=UngHoCode&holder=VU+QUANG+DAI&showinfo=true" alt="Viet QR" width="200">
  <img src="https://github.com/user-attachments/assets/4dbc8764-1209-4233-87db-5cf78c9e8cf7" alt="PayPal Image" width="270"/> <br><br>

  <a href="https://www.paypal.com/paypalme/QDaiDev08">
    <img src="https://img.shields.io/badge/Donate-PayPal-00457C?style=for-the-badge&logo=paypal&logoColor=white" alt="PayPal">
  </a>
</p>


[![Python](https://img.shields.io/badge/Python-3.x-blue?style=for-the-badge&logo=python&logoColor=white)](https://www.python.org/)
[![Rust](https://img.shields.io/badge/Rust-1.100-orange?style=for-the-badge&logo=rust&logoColor=white)](https://www.rust-lang.org/)


---

<p align="center">
  <img src="./assets/QDFix2-No.png" width="79">
</p>

<p align="center">
  <img src="./assets/mockup.png" width="500">
</p>

## Usage
[![Fix your Corrupt MP4 Video file For Free 100% Working | with QDFix](https://ytcards.demolab.com/?id=42VjsjMsdWI&title=Fix+your+Corrupt+MP4+Video+file+For+Free+100%25+Working+%7C+with+QDFix&lang=en&background_color=%230d1117&title_color=%23ffffff&stats_color=%23dedede&max_title_lines=1&width=250&border_radius=5 "Fix your Corrupt MP4 Video file For Free 100% Working | with QDFix")](https://youtu.be/42VjsjMsdWI)


```text
miss-moov - repair broken video/audio files
Usage: miss-moov [TYPE] <files...> [options]

  TYPE        files                               repairs
  (none)      <good | .qdp> <bad>                 MP4/MOV/3GP, missing moov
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

Examples:
  miss-moov good.mp4 bad.mp4
  miss-moov good.mp4 bad.mp4 -vid -aud
  miss-moov --dat good.mp4 bad.dat
  miss-moov --rsv good.mp4 bad.rsv
  miss-moov --mxf good.mxf bad.mxf
  miss-moov --wav bad.wav
  miss-moov --ransom bad.mp4.jjww
```


## Supported Devices

> [!NOTE]
> The tool is **still incomplete**. Support depends on the sample/chunk layout of each device, so contributions are welcome.


| Device / Brand | Video | Audio | Status |
|---|---|---|---|
| _Sony, Canon, Nikon, DJI...etc_ | H.264, H.265 | PCM, AAC | ✅ Tested |
| _Nvidia Shadowplay_ | H.264 | 2 audio tracks (`--2track`) | ✅ Tested |



## Project Structure
```
QDFix/
│
├── Cargo.toml, Cargo.lock, build.rs   # Workspace (shared version, release profile); one build script: icon + exe metadata
├── README.md, SHA256.md               # Docs; SHA-256 of every release exe
├── LICENSE-MIT.txt, LICENSE-APACHE.txt
├── NOTICE.txt
├── .gitignore
│
├── assets/                 # QDFix.ico (exe icon), QDFix.png (window icon), README images
│
├── apps/                   # Every executable
│   ├── UI/                 # GUI >> QDFix.exe (runs tool/miss-moov.exe and tool/analyze.exe, shows their log)
│   │   └── src/main.rs
│   ├── cli/                # One repair executable >> miss-moov.exe
│   │   └── src/main.rs     # Reads --dat/--rsv/--mxf/--wav/--ransom, calls the matching module
│   └── analyze/            # MP4/MOV analyzer >> analyze.exe (box tree, tracks, checks; -s samples, -x hex)
│       └── src/main.rs
│
├── crates/                 # Libraries shared by every tool
│   ├── qdcore/
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── io.rs       # Read/write numbers, read file at offset, default output name
│   │       └── mp4.rs      # MP4 box header, box writer, mdat header, duration, sample tables
│   └── qdlog/
│       └── src/lib.rs      # Console log format: stdout only, plain English text (the UI reads one stream)
│
├── tools/                  # Libraries per file format (called by apps/cli)
│   ├── moov/               # MP4 missing moov (default, no flag)
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs         # Entry point, options (-vid, -aud, --2track), runs the steps
│   │       ├── log.rs         # miss-moov specific log lines (generic part: crates/qdlog)
│   │       ├── util.rs        # Byte helpers, Src (file reading)
│   │       ├── extract.rs     # Raw stream output: .h264/.h265/.m4v, .aac/.mp3/.amr/.awb/.pcm
│   │       ├── mp4/
│   │       │   ├── mod.rs
│   │       │   ├── boxes.rs       # MP4 box parser
│   │       │   ├── profile.rs     # .qdp profile loader
│   │       │   └── reference.rs   # Reference file analysis
│   │       ├── scan/
│   │       │   ├── mod.rs         # Sample/chunk scanning
│   │       │   ├── locate.rs      # Locate mdat
│   │       │   ├── video.rs       # H.264 (AVC), H.265 (HEVC), MP4V (3GP)
│   │       │   ├── audio.rs       # CBR/VBR, auxiliary tracks
│   │       │   ├── aac_parse.rs   # AAC frame parser
│   │       │   ├── aac_tab.rs     # AAC tables
│   │       │   └── fps.rs         # Frame rate detection
│   │       └── build/
│   │           ├── mod.rs
│   │           ├── moov.rs        # Build stbl/moov
│   │           └── output.rs      # Layout selection and file writing
│   │
│   └── repair/             # Every other format, one module each
│       ├── Cargo.toml
│       └── src/
│           ├── lib.rs      # `pub mod` list only
│           ├── dat.rs      # --dat     DAT: rebuild moov from a good MP4
│           ├── rsv.rs      # --rsv     RSV: rebuild moov from a good MP4
│           ├── mxf.rs      # --mxf     MXF: rebuild KLV structure, partitions, index (not picture/sound data)
│           ├── wav.rs      # --wav     WAV: rebuild structure (good file optional)
│           └── ransom.rs   # --ransom  MP4 with damaged head but intact moov (no good file needed)
│
└── analyze-py/             # Python version of the analyzer (also lists unindexed mdat regions)
    ├── analyze.py
    └── codec/              # aac.py, h264.py, h265.py (NAL / syntax-element names)
```
