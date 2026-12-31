use std::{env, path::PathBuf};

fn main() {
    let mut res = winres::WindowsResource::new();

    // Chỉ QDFix.exe (apps/UI) có icon; các tool khác giữ nguyên.
    // Build script chạy với thư mục hiện tại = thư mục package (apps/UI), không phải gốc workspace,
    // nên "./assets/logo/qdfix.ico" không tìm thấy file. Tính đường dẫn từ CARGO_MANIFEST_DIR.
    if env::var("CARGO_PKG_NAME").as_deref() == Ok("QDFix") {
        let ico = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR")).join("../../assets/logo/qdfix.ico");
        println!("cargo:rerun-if-changed={}", ico.display());
        res.set_icon(ico.to_str().expect("icon path"));
    }

    res.set("FileDescription", "Video Repair Tool");
    res.set("ProductName", "QDFix");

    res.set("LegalCopyright", "Copyright (c) 2026 Vũ Quang Đại");
    res.set("Comments", "Author: Vũ Quang Đại | Email: QDai.Dev08@gmail.com");

    res.compile().expect("Resource compilation failed");
}
