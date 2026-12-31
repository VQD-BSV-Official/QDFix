#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod icons;

use eframe::egui::{self, Color32, RichText};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const BLUE: Color32 = Color32::from_rgb(0x25, 0x63, 0xc9);
const BG: Color32 = Color32::from_rgb(0xf6, 0xf8, 0xfb);
const RED: Color32 = Color32::from_rgb(0xc0, 0x39, 0x2b);
const GREEN: Color32 = Color32::from_rgb(0x2e, 0x9e, 0x5e);
const MUTED: Color32 = Color32::from_rgb(0x5b, 0x67, 0x78);
const TRACK: Color32 = Color32::from_rgb(0xdd, 0xe2, 0xea);
const ANALYZE: &str = "analyze.exe";
const REPAIR: &str = "miss-moov.exe";
const INK: Color32 = Color32::from_rgb(0x1f, 0x27, 0x33);
const SELECT: Color32 = Color32::from_rgb(0xe3, 0xed, 0xff);
const AUTHOR: &str = "Vũ Quang Đại";
const EMAIL: &str = "QDai.Dev08@gmail.com";
const LICENSE: &str = "MIT / Apache-2.0";
const LIST_H: f32 = 240.0; // chiều cao danh sách file (gồm hàng tiêu đề)
const ROW_H: f32 = 23.0;

#[derive(PartialEq)]
enum Ref { None, Required, Optional }

struct Tool {
    label: &'static str,
    short: &'static str, // chữ trên nút chọn
    flag: Option<&'static str>, // tham số chọn kiểu sửa của miss-moov.exe
    reference: Ref,
    ref_ext: &'static [&'static str],
    bad_ext: &'static [&'static str],
    raw_opts: bool, // có các tuỳ chọn -vid / -aud / --2track (chỉ kiểu missing moov)
}

const TOOLS: [Tool; 6] = [
    Tool { label: "MP4, MOV, 3GP – missing moov", short: "Missing moov", flag: None, reference: Ref::Required, ref_ext: &["qdp", "mp4", "mov","3gp"], bad_ext: &["mp4", "mov","3gp"], raw_opts: true },
    Tool { label: "DAT – Rebuild moov", short: "DAT", flag: Some("--dat"), reference: Ref::Required, ref_ext: &["mp4", "mov"], bad_ext: &["dat", "mp4", "mov"], raw_opts: false },
    Tool { label: "RSV – Rebuild moov", short: "RSV", flag: Some("--rsv"), reference: Ref::Required, ref_ext: &["mp4", "mov"], bad_ext: &["rsv", "mp4", "mov"], raw_opts: false },
    Tool { label: "MXF – Repair structure", short: "MXF", flag: Some("--mxf"), reference: Ref::Required, ref_ext: &["mxf"], bad_ext: &["mxf"], raw_opts: false },
    Tool { label: "WAV – Repair structure", short: "WAV", flag: Some("--wav"), reference: Ref::Optional, ref_ext: &["wav"], bad_ext: &["wav"], raw_opts: false },
    Tool { label: "MP4 – Ransomware damage", short: "Ransom", flag: Some("--ransom"), reference: Ref::None, ref_ext: &[], bad_ext: &["mp4"], raw_opts: false },
];

/// `Progress`/`Summary` đến từ các dòng `@P done total` / `@S ok|bad text` của tool; không vào log.
enum Msg { Line(String), Progress(u64, u64), Summary(bool, String), Done(bool) }

#[derive(Default, PartialEq, Clone, Copy)]
enum Tab { #[default] Repair, Analyze }

#[derive(Default, PartialEq, Clone, Copy)]
enum Status { #[default] Ready, Running, Done, Analyzed, Failed, Stopped }

/// Một file trong danh sách.
#[derive(Default)]
struct Item {
    path: PathBuf,
    size: u64,
    status: Status,
    prog: Option<(u64, u64)>,
    summary: Option<(bool, String)>,
}

#[derive(Default)]
struct App {
    tab: Tab,
    files: Vec<Item>,
    selected: usize,
    // Repair
    tool: usize,
    good: Option<PathBuf>,
    stream: u8, // 0 = video + audio, 1 = chỉ video, 2 = chỉ audio
    two_track: bool,
    // Analyze
    list: bool,
    hexdump: bool,
    hex: String,
    // lần chạy hiện tại
    log: Vec<String>,
    job: Option<Job>,
    queue: VecDeque<usize>,
    about: bool,
    ref_open: bool, // hộp thoại chọn video tham chiếu
    logo: Option<egui::TextureHandle>,
    row_w: f32, // bề rộng hàng tuỳ chọn ở khung hình trước, để canh giữa
}

/// Tiến trình tool đang chạy. Bị huỷ (kill) khi bấm Stop hoặc khi đóng cửa sổ.
struct Job {
    child: Arc<Mutex<Child>>,
    rx: Receiver<Msg>,
    stopped: bool,
    index: usize, // file đang xử lý
}

impl Job {
    fn kill(&self) {
        if let Ok(mut c) = self.child.lock() {
            let _ = c.kill();
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Thư mục "tool" nằm cạnh app; khi `cargo run` thì lấy ở thư mục hiện tại.
fn tool_dir() -> PathBuf {
    let beside = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("tool")));
    match beside {
        Some(d) if d.is_dir() => d,
        _ => std::env::current_dir().unwrap_or_default().join("tool"),
    }
}

fn pump(r: impl Read, tx: &Sender<Msg>, ctx: &egui::Context) {
    for chunk in BufReader::new(r).split(b'\n').map_while(Result::ok) {
        let _ = tx.send(parse(String::from_utf8_lossy(&chunk).trim_end()));
        ctx.request_repaint();
    }
}

fn parse(line: &str) -> Msg {
    if let Some(r) = line.strip_prefix("@P ") {
        let mut n = r.split(' ').filter_map(|x| x.parse::<u64>().ok());
        if let (Some(d), Some(t)) = (n.next(), n.next()) {
            return Msg::Progress(d, t);
        }
    } else if let Some(r) = line.strip_prefix("@S ") {
        let (flag, text) = r.split_once(' ').unwrap_or((r, ""));
        return Msg::Summary(flag == "ok", text.to_string());
    }
    Msg::Line(line.to_string())
}

fn cmd_line(exe: &str, args: &[OsString]) -> String {
    format!("> {} {}", exe, args.iter().map(|a| a.to_string_lossy()).collect::<Vec<_>>().join(" "))
}

/// Công tắc gạt có nhãn bên phải.
fn toggle(ui: &mut egui::Ui, on: &mut bool, text: &str) {
    let enabled = ui.is_enabled();
    let vis = ui.visuals().clone();
    let tint = |c: Color32| if enabled { c } else { vis.gray_out(c) };
    let galley = ui.painter().layout_no_wrap(text.into(), egui::TextStyle::Body.resolve(ui.style()), tint(Color32::from_rgb(0x3b, 0x46, 0x56)));
    let (w, h) = (28.0, 16.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w + 8.0 + galley.size().x, 24.0), egui::Sense::click());
    if resp.clicked() { *on = !*on; }
    let track = egui::Rect::from_min_size(rect.left_center() - egui::vec2(0.0, h / 2.0), egui::vec2(w, h));
    let p = ui.painter();
    p.rect_filled(track, h / 2.0, tint(if *on { BLUE } else { Color32::from_rgb(0xcf, 0xd6, 0xe0) }));
    let x = if *on { track.right() - h / 2.0 } else { track.left() + h / 2.0 };
    p.circle_filled(egui::pos2(x, track.center().y), 6.0, Color32::WHITE);
    p.galley(egui::pos2(track.right() + 8.0, rect.center().y - galley.size().y / 2.0), galley, Color32::BLACK);
}

fn size_text(b: u64) -> String {
    if b >= 1_000_000_000 { format!("{:.2} GB", b as f64 / 1e9) } else { format!("{:.0} MB", b as f64 / 1e6) }
}

/// Icon nét tay trên nền tròn méo; `k` = 1.0 là cỡ trên thanh công cụ.
fn hand_icon(p: &egui::Painter, center: egui::Pos2, icon: &[&[[f32; 2]]], color: Color32, bg: Color32, k: f32) {
    let blob = (0..20).map(|i| {
        let a = i as f32 / 20.0 * std::f32::consts::TAU;
        let r = (23.0 + 1.1 * (2.0 * a + 0.6).sin()) * k;
        center + egui::vec2(a.cos() * r, a.sin() * r)
    }).collect();
    p.add(egui::Shape::convex_polygon(blob, bg, egui::Stroke::NONE));
    let origin = center - egui::vec2(18.0, 18.0) * k;
    for stroke in icon {
        let points = stroke.iter().map(|q| origin + egui::vec2(q[0], q[1]) * 1.5 * k).collect();
        p.add(egui::Shape::line(points, egui::Stroke::new(2.3 * k, color)));
    }
}

/// Lớp mờ phía sau hộp thoại, chặn bấm xuống cửa sổ chính.
fn dim(ctx: &egui::Context) {
    let screen = ctx.screen_rect();
    egui::Area::new(egui::Id::new("dim")).fixed_pos(screen.min).show(ctx, |ui| {
        let (rect, _) = ui.allocate_exact_size(screen.size(), egui::Sense::click_and_drag());
        ui.painter().rect_filled(rect, 0.0, Color32::from_black_alpha(100));
    });
}

/// Hộp thoại giữa màn hình, tự vẽ thanh tiêu đề. Trả về `true` khi bấm ×.
fn dialog(ctx: &egui::Context, title: &str, width: f32, body: impl FnOnce(&mut egui::Ui)) -> bool {
    dim(ctx);
    let mut close = false;
    let frame = egui::Frame::window(&ctx.style()).fill(Color32::WHITE).inner_margin(egui::Margin::ZERO);
    egui::Window::new(title).title_bar(false).resizable(false).frame(frame)
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            ui.set_width(width);
            egui::Frame::none().fill(BG).inner_margin(egui::Margin::symmetric(12.0, 6.0)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(title).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let x = egui::Button::new(RichText::new("×").size(20.0).color(MUTED)).frame(false);
                        close = ui.add_sized([28.0, 28.0], x).clicked();
                    });
                });
            });
            egui::Frame::none().inner_margin(egui::Margin::same(14.0)).show(ui, body);
        });
    close || ctx.input(|i| i.key_pressed(egui::Key::Escape))
}

/// Nút trên thanh công cụ: icon vẽ tay trên nền tròn méo, chữ bên dưới.
fn tool_button(ui: &mut egui::Ui, text: &str, icon: &[&[[f32; 2]]], color: Color32, bg: Color32, enabled: bool) -> bool {
    let sense = if enabled { egui::Sense::click() } else { egui::Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(78.0, 70.0), sense);
    let vis = ui.visuals().clone();
    let tint = |c: Color32| if enabled { c } else { vis.gray_out(c) };
    let p = ui.painter();
    if enabled && resp.hovered() {
        p.rect_filled(rect, 6.0, BG);
    }
    let center = egui::pos2(rect.center().x, rect.top() + 25.0);
    hand_icon(p, center, icon, tint(color), tint(bg), 1.0);
    p.text(egui::pos2(center.x, rect.bottom() - 2.0), egui::Align2::CENTER_BOTTOM, text, egui::FontId::proportional(13.0), tint(INK));
    enabled && resp.clicked()
}

/// Nút bo tròn chọn kiểu sửa.
fn chip(ui: &mut egui::Ui, text: &str, on: bool) -> egui::Response {
    let button = egui::Button::new(RichText::new(text).size(12.0).color(INK))
        .fill(if on { SELECT } else { Color32::WHITE })
        .stroke(egui::Stroke::new(1.0_f32, if on { BLUE } else { TRACK }))
        .rounding(12.0);
    ui.add(button)
}

/// Thanh chọn liền khối: mỗi lúc chỉ chọn một.
fn segmented(ui: &mut egui::Ui, value: &mut u8, items: &[&str]) {
    let enabled = ui.is_enabled();
    egui::Frame::none().fill(TRACK).rounding(7.0).inner_margin(egui::Margin::same(2.0)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 1.0;
            ui.spacing_mut().interact_size.y = 20.0;
            ui.spacing_mut().button_padding = egui::vec2(8.0, 1.0);
            for (i, text) in items.iter().enumerate() {
                let on = *value == i as u8;
                let color = if on && enabled { BLUE } else { MUTED };
                let button = egui::Button::new(RichText::new(*text).size(12.0).color(color))
                    .fill(if on { Color32::WHITE } else { Color32::TRANSPARENT })
                    .stroke(egui::Stroke::NONE)
                    .rounding(5.0);
                if ui.add(button).clicked() { *value = i as u8; }
            }
        });
    });
}

fn divider(ui: &mut egui::Ui) {
    let (r, _) = ui.allocate_exact_size(egui::vec2(1.0, 22.0), egui::Sense::hover());
    ui.painter().rect_filled(r, 0.0, Color32::from_rgb(0xb9, 0xc0, 0xcc));
}

fn summary_row(ui: &mut egui::Ui, ok: bool, text: &str) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
        ui.painter().circle_filled(r.center(), 4.0, if ok { GREEN } else { RED });
        ui.add(egui::Label::new(text).truncate());
    });
}

/// Một hàng của danh sách file: tên, dung lượng, trạng thái, thanh % tiến trình.
fn file_line(ui: &mut egui::Ui, item: Option<&Item>, selected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_H), egui::Sense::click());
    let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    if selected {
        p.rect_filled(rect, 0.0, SELECT);
    }
    let x = |f: f32| rect.left() + 12.0 + (rect.width() - 24.0) * f;
    let text = |at: f32, s: &str, c: Color32| {
        p.text(egui::pos2(x(at), rect.center().y), egui::Align2::LEFT_CENTER, s, egui::FontId::proportional(12.0), c);
    };
    let Some(it) = item else {
        for (at, s) in [(0.0, "File name"), (0.52, "Size"), (0.66, "Status"), (0.80, "Progress")] {
            text(at, s, MUTED);
        }
        return resp;
    };
    let name = it.path.file_name().unwrap_or_default().to_string_lossy();
    p.with_clip_rect(egui::Rect::from_min_max(rect.min, egui::pos2(x(0.50), rect.bottom())).intersect(ui.clip_rect()))
        .text(egui::pos2(x(0.0), rect.center().y), egui::Align2::LEFT_CENTER, &name, egui::FontId::proportional(12.0), INK);
    text(0.52, &size_text(it.size), INK);
    let status = match it.status {
        Status::Ready => "Ready",
        Status::Running => "Working…",
        Status::Done => "Done",
        Status::Analyzed => "Analyzed",
        Status::Failed => "Failed",
        Status::Stopped => "Stopped",
    };
    text(0.66, status, if it.status == Status::Failed { RED } else { INK });

    let track = egui::Rect::from_min_max(egui::pos2(x(0.80), rect.center().y - 4.0), egui::pos2(rect.right() - 52.0, rect.center().y + 4.0));
    p.rect_filled(track, 4.0, TRACK);
    let ratio = match it.status {
        Status::Done | Status::Analyzed => Some(1.0),
        _ => it.prog.filter(|q| q.1 > 0).map(|(d, t)| (d as f32 / t as f32).clamp(0.0, 1.0)),
    };
    let fill = if matches!(it.status, Status::Failed | Status::Stopped) { RED } else { GREEN };
    match ratio {
        Some(r) => {
            p.rect_filled(egui::Rect::from_min_size(track.min, egui::vec2(track.width() * r, 8.0)), 4.0, fill);
        }
        // tool chưa báo tiến trình: đoạn màu chạy qua lại
        None if it.status == Status::Running => {
            let w = track.width() * 0.3;
            let phase = (ui.input(|i| i.time) * 2.0).sin() as f32 * 0.5 + 0.5;
            let min = track.min + egui::vec2((track.width() - w) * phase, 0.0);
            p.rect_filled(egui::Rect::from_min_size(min, egui::vec2(w, 8.0)), 4.0, GREEN);
            ui.ctx().request_repaint_after(Duration::from_millis(33));
        }
        None => {}
    }
    let percent = match (ratio, it.status) {
        (Some(r), _) => format!("{}%", (r * 100.0) as u32),
        (None, Status::Running) => "…".to_string(),
        _ => "0%".to_string(),
    };
    p.text(egui::pos2(rect.right() - 12.0, rect.center().y), egui::Align2::RIGHT_CENTER, percent, egui::FontId::proportional(12.0), INK);
    resp
}

impl App {
    fn add_files(&mut self) {
        let ext: &[&str] = match self.tab {
            Tab::Repair => TOOLS[self.tool].bad_ext,
            Tab::Analyze => &["mp4", "mov", "3gp", "m4v"],
        };
        let picked = rfd::FileDialog::new().add_filter("Supported", ext).add_filter("All files", &["*"]).pick_files();
        for path in picked.unwrap_or_default() {
            if self.files.iter().any(|f| f.path == path) { continue; }
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            self.files.push(Item { path, size, ..Default::default() });
        }
    }

    fn reset_run(&mut self) {
        self.log.clear();
        for f in &mut self.files {
            (f.status, f.prog, f.summary) = (Status::Ready, None, None);
        }
    }

    fn stop(&mut self) {
        self.queue.clear();
        if let Some(j) = &mut self.job {
            j.stopped = true;
            j.kill();
        }
    }

    fn save_log(&self) {
        let name = if self.tab == Tab::Repair { "Log_Repair.txt" } else { "Log_Analyze.txt" };
        if let Some(p) = rfd::FileDialog::new().set_file_name(name).add_filter("Text", &["txt"]).save_file() {
            let _ = std::fs::write(p, self.log.join("\r\n"));
        }
    }

    /// Repair: kiểu sửa cần video tham chiếu thì hiện hộp thoại trước.
    fn repair(&mut self, ctx: &egui::Context) {
        self.good = None;
        if TOOLS[self.tool].reference == Ref::None {
            self.start(ctx);
        } else {
            self.ref_open = true;
        }
    }

    fn reference_dialog(&mut self, ctx: &egui::Context) {
        let t = &TOOLS[self.tool];
        let optional = t.reference == Ref::Optional;
        let mut good = self.good.take();
        let (mut cancel, mut run) = (false, false);
        let close = dialog(ctx, "Pick reference video", 440.0, |ui| {
            ui.spacing_mut().item_spacing.y = 10.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                let (r, _) = ui.allocate_exact_size(egui::vec2(52.0, 52.0), egui::Sense::hover());
                let (orange, cream) = (Color32::from_rgb(0xc2, 0x62, 0x0a), Color32::from_rgb(0xfd, 0xee, 0xdc));
                hand_icon(ui.painter(), r.center(), icons::REPAIR, orange, cream, 1.1);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(RichText::new("Video reference").size(22.0).strong());
                    let hint = if optional { "Optional for this repair type" } else { "Provide a good video as a reference" };
                    ui.label(RichText::new(hint).color(MUTED));
                });
            });
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(0.0, 2.0);
                let strong = Color32::from_rgb(0xb4, 0x23, 0x18);
                ui.label("To repair this file, choose a ");
                ui.label(RichText::new("playable video recorded on the same camera").color(strong));
                ui.label(" with the ");
                ui.label(RichText::new("same settings (resolution, bitrate, fps, audio format).").color(strong));
            });
            let kinds = t.ref_ext.iter().map(|e| format!(".{e}")).collect::<Vec<_>>().join(", ");
            ui.label(RichText::new(format!("Supported: {kinds}. The last good clip on the same SD card usually works best.")).color(MUTED));
            ui.label("Reference video path");
            ui.horizontal(|ui| {
                ui.visuals_mut().widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, MUTED);
                let text = good.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
                let mut shown = text.as_str();
                let edit = egui::TextEdit::singleline(&mut shown).hint_text("No file selected").vertical_align(egui::Align::Center);
                ui.add_sized([ui.available_width() - 72.0, 28.0], edit);
                if ui.add_sized([64.0, 28.0], egui::Button::new("...")).clicked() {
                    let picked = rfd::FileDialog::new().add_filter("Supported", t.ref_ext).add_filter("All files", &["*"]).pick_file();
                    if picked.is_some() { good = picked; }
                }
            });
            ui.add_space(4.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                let can = optional || good.is_some();
                let button = egui::Button::new(RichText::new("Repair now").color(Color32::WHITE)).fill(BLUE);
                run = ui.add_enabled_ui(can, |ui| ui.add_sized([110.0, 32.0], button).clicked()).inner;
                cancel = ui.add_sized([96.0, 32.0], egui::Button::new("Cancel")).clicked();
            });
        });
        self.good = good;
        if close || cancel {
            self.ref_open = false;
        } else if run {
            self.ref_open = false;
            self.start(ctx);
        }
    }

    fn about_dialog(&mut self, ctx: &egui::Context) {
        let logo = self.logo.get_or_insert_with(|| {
            let image = match window_icon() {
                Some(i) => egui::ColorImage::from_rgba_unmultiplied([i.width as usize, i.height as usize], &i.rgba),
                None => egui::ColorImage::new([1, 1], Color32::TRANSPARENT),
            };
            ctx.load_texture("logo", image, egui::TextureOptions::LINEAR)
        }).id();
        let version = env!("CARGO_PKG_VERSION");
        let mut done = false;
        let close = dialog(ctx, "About QDFix", 380.0, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.vertical_centered(|ui| {
                ui.add(egui::Image::new((logo, egui::vec2(72.0, 72.0))));
                ui.label(RichText::new("QDFix").size(22.0));
                ui.label(RichText::new(format!("Version {version}")).color(MUTED));
                ui.label("Video repair tool");
            });
            ui.separator();
            for line in ["Repair MP4, MOV, 3GP with missing moov", "Rebuild DAT and RSV recordings", "Repair MXF, WAV and ransomware damage", "Analyze video file structure"] {
                ui.label(format!("•  {line}"));
            }
            ui.separator();
            ui.label(format!("Author: {AUTHOR}"));
            ui.label(format!("Email: {EMAIL}"));
            ui.label(format!("License: {LICENSE}"));
            ui.add_space(6.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("If QDFix helps you, you can support its development.").size(12.0).color(MUTED));
                let button = egui::Button::new(RichText::new("Donate with PayPal").color(Color32::WHITE)).fill(Color32::from_rgb(0x00, 0x70, 0xba));
                if ui.add_sized([218.0, 30.0], button).clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab("https://www.paypal.com/paypalme/QDaiDev08"));
                }
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Copy info").clicked() {
                    let info = format!("QDFix {version}\nAuthor: {AUTHOR}\nEmail: {EMAIL}\nLicense: {LICENSE}");
                    ui.output_mut(|o| o.copied_text = info);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    done = ui.button("Close").clicked();
                });
            });
        });
        if close || done {
            self.about = false;
        }
    }

    fn start(&mut self, ctx: &egui::Context) {
        self.reset_run();
        self.queue = (0..self.files.len()).collect();
        self.run_next(ctx);
    }

    /// Lệnh sẽ chạy cho một file.
    fn command(&self, file: &Path) -> (&'static str, Vec<OsString>, Option<PathBuf>) {
        match self.tab {
            Tab::Repair => {
                let t = &TOOLS[self.tool];
                let mut a: Vec<OsString> = t.flag.into_iter().map(OsString::from).collect();
                if let Some(g) = &self.good { a.push(g.as_os_str().to_owned()); }
                a.push(file.as_os_str().to_owned());
                if t.raw_opts {
                    if self.stream == 1 { a.push("-vid".into()); }
                    if self.stream == 2 { a.push("-aud".into()); }
                    if self.two_track { a.push("--2track".into()); }
                }
                (REPAIR, a, file.parent().map(PathBuf::from))
            }
            Tab::Analyze => {
                let mut a: Vec<OsString> = vec![file.as_os_str().to_owned()];
                if self.list { a.push("-s".into()); }
                if self.hexdump {
                    let spec = self.hex.trim();
                    a.push("-x".into());
                    a.push(if spec.is_empty() { "0x0:64" } else { spec }.into());
                }
                (ANALYZE, a, None)
            }
        }
    }

    /// Chạy file kế tiếp trong hàng đợi.
    fn run_next(&mut self, ctx: &egui::Context) {
        while let Some(index) = self.queue.pop_front() {
            let (exe, args, cwd) = self.command(&self.files[index].path);
            let mut cmd = Command::new(tool_dir().join(exe));
            cmd.args(&args);
            if let Some(dir) = cwd { cmd.current_dir(dir); }
            cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000); // không bật cửa sổ console
            }

            self.selected = index;
            self.log.push(cmd_line(exe, &args));
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    self.log.push(format!("Cannot start tool: {e}"));
                    self.files[index].status = Status::Failed;
                    continue;
                }
            };
            self.files[index].status = Status::Running;
            let (out, err) = (child.stdout.take(), child.stderr.take());
            let child = Arc::new(Mutex::new(child));
            let (tx, rx) = channel();
            self.job = Some(Job { child: child.clone(), rx, stopped: false, index });
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let err = err.map(|e| {
                    let (tx, ctx) = (tx.clone(), ctx.clone());
                    std::thread::spawn(move || pump(e, &tx, &ctx))
                });
                if let Some(o) = out { pump(o, &tx, &ctx); }
                if let Some(h) = err { let _ = h.join(); }
                // pipe chỉ đóng khi tiến trình thoát (hoặc bị kill) nên lúc này mới giữ khoá để wait
                let ok = child.lock().ok().and_then(|mut c| c.wait().ok()).is_some_and(|s| s.success());
                let _ = tx.send(Msg::Done(ok));
                ctx.request_repaint();
            });
            return;
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.job else { return };
        let item = &mut self.files[job.index];
        let mut done = None;
        for m in job.rx.try_iter() {
            match m {
                Msg::Line(l) => self.log.push(l),
                // chỉ tiến, không lùi (tool quét nhiều lượt)
                Msg::Progress(d, t) => if item.prog.map_or(true, |p| d >= p.0) { item.prog = Some((d, t)) },
                Msg::Summary(ok, s) => item.summary = Some((ok, s)),
                Msg::Done(ok) => done = Some(ok),
            }
        }
        let Some(ok) = done else { return };
        item.status = if job.stopped {
            self.log.push("  Stopped by user".to_string());
            Status::Stopped
        } else if !ok {
            Status::Failed
        } else if self.tab == Tab::Repair {
            Status::Done
        } else {
            Status::Analyzed
        };
        self.job = None;
        self.run_next(ctx);
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let idle = self.job.is_none();
        let stopping = self.job.as_ref().is_some_and(|j| j.stopped);
        let has = !self.files.is_empty();
        let rgb = Color32::from_rgb;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            if tool_button(ui, "Add file", icons::ADD, rgb(0x1d, 0x5f, 0xd1), rgb(0xe3, 0xed, 0xff), idle) {
                self.add_files();
            }
            // đang ở màn Analyze: bấm Repair lần đầu chỉ quay về để chọn kiểu sửa
            if tool_button(ui, "Repair", icons::REPAIR, rgb(0xc2, 0x62, 0x0a), rgb(0xfd, 0xee, 0xdc), idle && (has || self.tab != Tab::Repair)) {
                if self.tab == Tab::Repair {
                    self.repair(ctx);
                } else {
                    self.tab = Tab::Repair;
                    self.reset_run();
                }
            }
            if tool_button(ui, "Analyze", icons::ANALYZE, rgb(0x0c, 0x7c, 0x8c), rgb(0xdf, 0xf3, 0xf6), idle) {
                self.tab = Tab::Analyze;
                self.start(ctx);
            }
            if tool_button(ui, "Stop", icons::STOP, RED, rgb(0xfb, 0xee, 0xee), !idle && !stopping) {
                self.stop();
            }
            if tool_button(ui, "Clear", icons::CLEAR, rgb(0x6b, 0x3f, 0xc0), rgb(0xef, 0xe7, 0xfc), idle && has) {
                self.files.clear();
                self.log.clear();
                self.selected = 0;
            }
            if tool_button(ui, "Save log", icons::SAVE, rgb(0x17, 0x80, 0x3d), rgb(0xe0, 0xf4, 0xe7), idle && !self.log.is_empty()) {
                self.save_log();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if tool_button(ui, "About", icons::ABOUT, rgb(0xb8, 0x24, 0x6a), rgb(0xfc, 0xe4, 0xef), true) {
                    self.about = true;
                }
            });
        });
    }

    fn file_list(&mut self, ui: &mut egui::Ui) {
        egui::Frame::none().fill(Color32::WHITE).stroke(egui::Stroke::new(1.0_f32, TRACK)).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            file_line(ui, None, false);
            let h = LIST_H - ROW_H;
            egui::ScrollArea::vertical().id_salt("files").max_height(h).min_scrolled_height(h).auto_shrink([false, false])
                .show_rows(ui, ROW_H, self.files.len(), |ui, range| {
                    for i in range {
                        if file_line(ui, Some(&self.files[i]), i == self.selected).clicked() {
                            self.selected = i;
                        }
                    }
                });
        });
        let info = self.files.get(self.selected).map(|f| f.path.display().to_string()).unwrap_or_default();
        egui::Frame::none().fill(Color32::from_rgb(0xe4, 0xe7, 0xed)).inner_margin(egui::Margin::symmetric(12.0, 3.0)).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(format!("Information: {info}")).size(12.0)).truncate());
        });
    }

    /// Hàng tuỳ chọn, canh giữa.
    fn options(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.add_space(((ui.available_width() - self.row_w) / 2.0).max(0.0));
            let row = ui.horizontal(|ui| match self.tab {
                Tab::Repair => {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.spacing_mut().button_padding.x = 9.0;
                    let before = self.tool;
                    for (i, t) in TOOLS.iter().enumerate() {
                        if chip(ui, t.short, self.tool == i).on_hover_text(t.label).clicked() {
                            self.tool = i;
                        }
                    }
                    if before != self.tool {
                        (self.stream, self.two_track) = (0, false);
                        self.reset_run();
                    }
                    if TOOLS[self.tool].raw_opts {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        divider(ui);
                        segmented(ui, &mut self.stream, &["Video + Audio", "Video only", "Audio only"]);
                        toggle(ui, &mut self.two_track, "2 audio tracks");
                    }
                }
                Tab::Analyze => {
                    toggle(ui, &mut self.list, "List samples");
                    toggle(ui, &mut self.hexdump, "Hexdump");
                    if self.hexdump {
                        ui.add_sized([130.0, 24.0], egui::TextEdit::singleline(&mut self.hex).hint_text("0x0:64"));
                    }
                }
            });
            let w = row.response.rect.width();
            if (w - self.row_w).abs() > 0.5 {
                self.row_w = w;
                ui.ctx().request_repaint();
            }
        });
    }

    fn log_view(&self, ui: &mut egui::Ui) {
        egui::Frame::none().fill(Color32::from_rgb(0x1e, 0x25, 0x30)).rounding(4.0).inner_margin(egui::Margin::same(10.0)).show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            ui.spacing_mut().item_spacing.y = 2.0;
            let row_h = ui.fonts(|f| f.row_height(&egui::FontId::monospace(13.0)));
            // chỉ dựng các dòng đang thấy: log -s có thể dài hàng chục nghìn dòng
            egui::ScrollArea::vertical().id_salt("log").stick_to_bottom(true).auto_shrink([false, false]).show_rows(ui, row_h, self.log.len(), |ui, range| {
                for line in &self.log[range] {
                    ui.add(egui::Label::new(log_job(line)).wrap_mode(egui::TextWrapMode::Truncate));
                }
            });
        });
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.poll(ctx);
        let frame = egui::Frame::none().fill(BG);
        let header = egui::Frame::none().fill(Color32::WHITE).inner_margin(egui::Margin::symmetric(10.0, 4.0));

        egui::TopBottomPanel::top("toolbar").frame(header).show(ctx, |ui| self.toolbar(ui, ctx));

        egui::TopBottomPanel::bottom("footer").frame(frame.inner_margin(egui::Margin::symmetric(12.0, 4.0))).show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("QDFix - Video Repair Tool").size(12.0).color(MUTED));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let n = self.files.len();
                    let s = if n == 1 { "" } else { "s" };
                    ui.label(RichText::new(format!("{n} file{s} in list")).size(12.0).color(MUTED));
                });
            });
        });

        egui::CentralPanel::default().frame(frame.inner_margin(egui::Margin::same(8.0))).show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            self.file_list(ui);
            ui.add_space(8.0);
            ui.add_enabled_ui(self.job.is_none(), |ui| self.options(ui));
            ui.add_space(8.0);
            if let (Tab::Analyze, Some((ok, text))) = (self.tab, self.files.get(self.selected).and_then(|f| f.summary.as_ref())) {
                summary_row(ui, *ok, text);
                ui.add_space(4.0);
            }
            self.log_view(ui);
        });

        if self.ref_open {
            self.reference_dialog(ctx);
        }
        if self.about {
            self.about_dialog(ctx);
        }
    }
}

/// Tô màu một dòng log theo nhãn đầu dòng; nội dung dòng giữ nguyên.
fn log_job(line: &str) -> egui::text::LayoutJob {
    const TEXT: Color32 = Color32::from_rgb(0xd5, 0xdd, 0xe8);
    const DIM: Color32 = Color32::from_rgb(0x7f, 0x8e, 0xa3);
    const STEP: Color32 = Color32::from_rgb(0x6c, 0xb2, 0xff);
    const GOOD: Color32 = Color32::from_rgb(0x5e, 0xcf, 0x8b);
    const WARN: Color32 = Color32::from_rgb(0xf0, 0xb4, 0x5a);
    const BAD: Color32 = Color32::from_rgb(0xf0, 0x71, 0x78);

    fn push(job: &mut egui::text::LayoutJob, s: &str, c: Color32) {
        job.append(s, 0.0, egui::text::TextFormat::simple(egui::FontId::monospace(13.0), c));
    }

    let mut job = egui::text::LayoutJob::default();
    let t = line.trim_start();
    if t.starts_with('>') {
        push(&mut job, line, DIM);
    } else if t.starts_with('[') {
        push(&mut job, line, STEP);
    } else if line.starts_with("  ") && line.len() > 13 && line.is_char_boundary(13) {
        let (key, val) = line.split_at(13); // "  " + nhãn rộng 11
        let c = match key.trim() {
            "Saved" | "Recovered" | "Result" => GOOD,
            "Skipped" | "Warning" | "Note" => WARN,
            "Failed" => BAD,
            _ => TEXT,
        };
        push(&mut job, key, DIM);
        push(&mut job, val, c);
    } else {
        push(&mut job, line, TEXT);
    }
    job
}

fn setup_style(ctx: &egui::Context) {
    let mut v = egui::Visuals::light();
    for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.rounding = egui::Rounding::same(6.0);
    }
    v.selection.bg_fill = Color32::from_rgb(0xcf, 0xe0, 0xfb);
    ctx.set_visuals(v);

    ctx.style_mut(|s| {
        use egui::{FontFamily::{Monospace, Proportional}, FontId, TextStyle};
        s.text_styles.insert(TextStyle::Body, FontId::new(13.0, Proportional));
        s.text_styles.insert(TextStyle::Button, FontId::new(13.0, Proportional));
        s.text_styles.insert(TextStyle::Monospace, FontId::new(14.0, Monospace));
        s.spacing.interact_size.y = 24.0;
        s.spacing.item_spacing = egui::vec2(8.0, 8.0);
        s.spacing.icon_width = 18.0;
    });

    // Segoe UI để hiển thị đúng tên file tiếng Việt
    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert("segoe".into(), egui::FontData::from_owned(bytes));
        fonts.families.entry(egui::FontFamily::Proportional).or_default().insert(0, "segoe".into());
        fonts.families.entry(egui::FontFamily::Monospace).or_default().push("segoe".into());
        ctx.set_fonts(fonts);
    }
}

/// Icon cửa sổ/taskbar (PNG 256x256 nhúng sẵn trong exe); lỗi giải mã thì chạy không icon.
fn window_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory_with_format(include_bytes!("../../../assets/logo/qdfix.png"), image::ImageFormat::Png).ok()?;
    let img = img.into_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData { rgba: img.into_raw(), width, height })
}

fn main() -> eframe::Result {
    let mut viewport = egui::ViewportBuilder::default().with_inner_size([760.0, 690.0]).with_min_inner_size([760.0, 690.0]);
    if let Some(icon) = window_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native("QDFix", options, Box::new(|cc| {
        setup_style(&cc.egui_ctx);
        Ok(Box::new(App::default()))
    }))
}
