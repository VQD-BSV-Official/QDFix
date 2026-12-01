fn main() {
    let mut res = winres::WindowsResource::new();


    res.set("FileDescription", "RANSOMWARE Video Repair Tool");
    res.set("ProductName", "QDFix Media");
    res.set("FileVersion", "1.0.0");

    res.set("LegalCopyright", "Copyright (c) 2026 Vũ Quang Đại");
    res.set("Comments", "Author: Vũ Quang Đại | Email: QDai.Dev08@gmail.com");

    res.compile().expect("Resource compilation failed");
}

