## ***Developed by Vũ Quang Đại / <QDai.Dev08@gmail.com>***
 > [!IMPORTANT]
> This software was built by me, at no cost and without outside support. Please respect the effort behind it.
> **Do not copy the code and pass it off as your own**, e.g. by replacing **Author & Developed by: Vu Quang Dai** with your name. It is open source and you may modify it, but credit is required.

- ✍️ ~99% hand-written; the remaining ~1% used AI only to simplify the code
- ⏱️ Many mistakes and countless hours went into getting it right
- 🎯 Planned to continue up to **v2.0.0**, then stop (limited funding, research is time-consuming)

***If this project helps you, consider donating:***

<p align="center">
  <img src="https://github.com/user-attachments/assets/e44b917f-01d5-4df4-af07-17703e9b553f" alt="BIDV QR" width="200">
  <img src="https://github.com/user-attachments/assets/4dbc8764-1209-4233-87db-5cf78c9e8cf7" alt="PayPal Image" width="230"/> <br><br>

  <a href="https://www.paypal.com/paypalme/QDaiDev08">
    <img src="https://img.shields.io/badge/Donate-PayPal-00457C?style=for-the-badge&logo=paypal&logoColor=white" alt="PayPal">
  </a>
</p>


[![Python](https://img.shields.io/badge/Python-3.x-blue?style=for-the-badge&logo=python&logoColor=white)](https://www.python.org/)
[![Rust](https://img.shields.io/badge/Rust-1.100-orange?style=for-the-badge&logo=rust&logoColor=white)](https://www.rust-lang.org/)



## Project Structure

```text
miss-moov/
├── Cargo.toml
└── src/
    ├── main.rs        # Entry point, arguments, runs 5 steps
    ├── log.rs         # Logging and error handling (English)
    ├── util.rs        # Byte helpers, Src (file reading)
    ├── mp4/
    │   ├── boxes.rs       # MP4 box parser
    │   └── reference.rs   # Reference file analysis
    ├── scan/
    │   ├── locate.rs      # Locate mdat
    │   ├── video.rs       # H.264 (MP4), H.265 (HEVC) MP4V (3GP)
    │   └── audio.rs       # CBR/VBR, auxiliary tracks
    └── build/
        ├── moov.rs        # Build stbl/moov
        └── output.rs      # Layout selection and file writing
```
