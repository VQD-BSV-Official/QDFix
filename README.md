## ***Developed by Vũ Quang Đại / <QDai.Dev08@gmail.com>***
 > [!IMPORTANT]
> This software was built by me, at no cost and without outside support. Please respect the effort behind it.
> **Do not copy the code and pass it off as your own**, e.g. by replacing **Author & Developed by: Vu Quang Dai** with your name. It is open source and you may modify it, but credit is required.

- ✍️ ~99% hand-written; the remaining ~1% used AI only to simplify the code
- ⏱️ Many mistakes and countless hours went into getting it right
- 🎯 Planned to continue up to **v2.0.0**, then stop (limited funding, research is time-consuming)

---
**```Your device isn't listed, or your file can't be recovered? Help improve the tool:```**

- Open an **Issue** / **Pull Request** with the device model, codec, and the command you ran.
- Or **send the files by email** to **QDai.Dev08@gmail.com** with:
  - `good.mp4`: an intact file from the same device and settings
  - `bad.mp4`: the broken file (if it is large, the first part including the `mdat` start is enough)
  - Device model, firmware, and the error output of `miss-moov`

Files sent are used only for debugging and adding device support.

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
<tool> - <short description of what it repairs>
Usage: <tool> <good_file> <bad_file> [output]

  bad_file  damaged file to repair
  output    repaired file (optional, default: <bad_file>_R.<ext>)

Examples:
  <tool> bad.<ext>
  <tool> good.<ext> bad.<ext> fixed.<ext>
```



```text
miss-moov - recover MP4 with missing moov using a reference file
Usage: miss-moov <good.mp4> <bad.mp4> [-vid] [-aud] [--2track]

  good.mp4  intact file, same device/settings
  bad.mp4   broken file (no moov / truncated)

Output (default: <bad>_R.mp4, a repaired MP4):
  -vid      extract raw video  -> <bad>_vid.<ext>
  -aud      extract raw audio  -> <bad>_aud.<ext>
            (-vid and -aud can be combined; one scan)
  --2track  reference has 2 audio tracks stored back to back: split them
            (with -aud: <bad>_aud1.<ext> + <bad>_aud2.<ext>)

Extensions follow the reference codec:
  video  H.264 .h264 | H.265 .h265 | MPEG-4 .m4v
  audio  AAC .aac | MP3 .mp3 | AMR .amr | PCM .pcm

Examples:
  miss-moov good.mp4 bad.mp4
  miss-moov good.mp4 bad.mp4 --2track
  miss-moov good.mp4 bad.mp4 -vid -aud
  miss-moov good.mp4 bad.mp4 -aud --2track
```


## Supported Devices

> [!NOTE]
> The tool is **still incomplete**. Support depends on the sample/chunk layout of each device, so contributions are welcome.
> I've actually thought about this, and I've tried recovery and succeeded, but it's incredibly labor-intensive. I do offer recovery services for cases like this, but there's a cost involved because it's extremely difficult.
<img width="970" height="75" alt="image" src="https://github.com/user-attachments/assets/6c1f13dc-1b9e-416b-8fb4-52daa540475f" />

| Device / Brand | Video | Audio | Status |
|---|---|---|---|
| _DJI_ | H.264, H.265 | AAC | ✅ Tested |
| _SonyXAVC_ | H.264 | PCM | ✅ Tested |
| _Nvidia Shadowplay_ | H.264 | 2 audio tracks (`--2track`) | ✅ Tested |



## Project Structure
```
QDFix/
│
├── Cargo.toml, Cargo.lock, build.rs
├── README.md, SHA256.md
├── LICENSE-MIT.txt, LICENSE-APACHE.txt
├── NOTICE.txt
├── .gitignore
│
├── crates/
│   └── qdlog/              # Shared console log format (all tools)
│   └── qdcore/
├── assets/                 # Logo
├── apps/
│   └── UI/                 # GUI >> QDFix.exe
│
├── tools/
│   ├── moov/               # MP4 missing moov >> miss-moov.exe
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── main.rs        # Entry point, arguments (-vid, -aud, --2track), runs the steps
│   │       ├── log.rs         # miss-moov specific log lines + usage (generic part: crates/qdlog)
│   │       ├── util.rs        # Byte helpers, Src (file reading)
│   │       ├── extract.rs     # Raw stream output: .h264/.h265/.m4v, .aac/.mp3/.amr/.awb/.pcm
│   │       ├── mp4/
│   │       │   ├── mod.rs
│   │       │   ├── boxes.rs       # MP4 box parser
│   │       │   └── reference.rs   # Reference file analysis
│   │       ├── scan/
│   │       │   ├── mod.rs         # Sample/chunk scanning
│   │       │   ├── locate.rs      # Locate mdat
│   │       │   ├── video.rs       # H.264 (AVC), H.265 (HEVC), MP4V (3GP)
│   │       │   └── audio.rs       # CBR/VBR, auxiliary tracks
│   │       └── build/
│   │           ├── mod.rs
│   │           ├── moov.rs        # Build stbl/moov
│   │           └── output.rs      # Layout selection and file writing
│   │
│   ├── analyze/            # Deep MP4/MOV analyzer (box tree, tracks, checks) >> analyze.exe
│   ├── ransom/             # Ransomware Repair (have atom `moov`) >> ransom-repair.exe
│   ├── dat/                # DAT Repair >> dat-repair.exe
│   ├── mxf/                # MXF Repair >> mxf-repair.exe
│   ├── rsv/                # RSV Repair >> rsv-repair.exe
│   └── wav/                # WAV Repair >> wav-repair.exe
│
└── analyze/
    ├── analyze.py          # Deep MP4/MOV analyzer
    └── codec/              # aac.py, h264.py, h265.py
```

