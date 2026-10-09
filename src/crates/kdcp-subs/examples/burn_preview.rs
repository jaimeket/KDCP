//! Writes a burn-in preview as PPM: `cargo run -p kdcp-subs --example burn_preview -- out.ppm`.
use kdcp_image::RgbF32Image;
use kdcp_subs::{Burner, HAlign, Line, VAlign};

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| "burn.ppm".into());
    let (w, h) = (1998u32, 1080u32);
    let mut img = RgbF32Image::new(w, h);
    for (i, v) in img.data_mut().iter_mut().enumerate() {
        let x = (i / 3) as u32 % w;
        *v = 0.2 + 0.5 * x as f32 / w as f32;
    }
    let srt = "1\n00:00:01,000 --> 00:00:02,000\nThe quick <i>brown fox</i> jumps\nover the <b>lazy</b> <font color=\"#ffd040\">dog</font>.\n";
    let dir = std::env::temp_dir().join("burn_preview.srt");
    std::fs::write(&dir, srt).unwrap();
    let subs = kdcp_subs::Subtitles::load(&dir).unwrap();
    let mut all: Vec<Line> = subs.entries[0].lines.clone();
    all.push(Line {
        spans: vec![kdcp_subs::Span {
            text: "TOP LEFT SIGN".into(),
            ..Default::default()
        }],
        v_align: VAlign::Top,
        v_position: 0.08,
        h_align: HAlign::Left,
        h_position: 0.05,
    });
    Burner::default().burn(&mut img, &all);
    let mut ppm = format!("P6 {w} {h} 255\n").into_bytes();
    ppm.extend(
        img.data()
            .iter()
            .map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8),
    );
    std::fs::write(&out, ppm).unwrap();
}
