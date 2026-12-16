// Decode the embedded Vazirmatn font (Persian/Arabic glyphs for egui).
// Stored base64 so the repo stays text-only for snapshot pushes.
use std::path::PathBuf;

fn main() {
    let src = PathBuf::from("assets/Vazirmatn-Regular.ttf.b64");
    println!("cargo:rerun-if-changed={}", src.display());
    let b64 = std::fs::read_to_string(&src).expect("read font b64");
    let bytes = decode_base64(&b64);
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("Vazirmatn-Regular.ttf");
    std::fs::write(&out, bytes).expect("write font");
}

fn decode_base64(input: &str) -> Vec<u8> {
    let mut table = [255u8; 256];
    for (i, c) in b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
        .iter()
        .enumerate()
    {
        table[*c as usize] = i as u8;
    }
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0;
    for &c in input.as_bytes() {
        if c == b'=' || c.is_ascii_whitespace() {
            continue;
        }
        let v = table[c as usize];
        if v == 255 {
            continue;
        }
        buf = (buf << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    out
}
