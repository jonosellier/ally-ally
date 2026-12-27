//! Embed ../assets/icon.ico into the Windows exes (UI + daemon).
//! The .ico is committed base64-encoded (icon.ico.b64) because the
//! GitHub integration used to push this repo can't write binaries.
fn main() {
    println!("cargo:rerun-if-changed=../assets/icon.ico.b64");
    #[cfg(windows)]
    {
        let b64 = std::fs::read_to_string("../assets/icon.ico.b64").unwrap_or_default();
        let ico = decode_base64(&b64);
        let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("icon.ico");
        if std::fs::write(&out, ico).is_ok() {
            let mut res = winresource::WindowsResource::new();
            res.set_icon(out.to_str().unwrap());
            if let Err(e) = res.compile() {
                eprintln!("warning: embedding icon failed: {e}");
            }
        }
    }
}

#[cfg(windows)]
fn decode_base64(input: &str) -> Vec<u8> {
    fn val(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let vals: Vec<u32> = input.bytes().filter_map(val).collect();
    let mut out = Vec::with_capacity(vals.len() * 3 / 4);
    for chunk in vals.chunks(4) {
        let mut acc = 0u32;
        for (i, v) in chunk.iter().enumerate() {
            acc |= v << (18 - 6 * i);
        }
        out.push((acc >> 16) as u8);
        if chunk.len() > 2 {
            out.push((acc >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(acc as u8);
        }
    }
    out
}
