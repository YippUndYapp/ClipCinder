//! Puts `assets/clipcinder.ico` into the program file, so Explorer and shortcuts show the logo.
//! A `.res` file is written by hand, which the MSVC linker takes as it is.

fn main() {
    // Seals the playtime file. Without the key a build keeps its own, separate playtime.
    println!("cargo:rerun-if-changed=seal.key");
    if let Ok(key) = std::fs::read_to_string("seal.key") {
        println!("cargo:rustc-env=CLIPCINDER_SEAL={}", key.trim());
    }
    println!("cargo:rerun-if-changed=assets/clipcinder.ico");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    let ico = std::fs::read("assets/clipcinder.ico").expect("icon file");
    let res = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("icon.res");
    std::fs::write(&res, resources(&ico)).expect("resource file");
    println!("cargo:rustc-link-arg-bins={}", res.display());
}

fn resources(ico: &[u8]) -> Vec<u8> {
    const ICON: u16 = 3;
    const ICON_GROUP: u16 = 14;
    // Every `.res` file starts with an empty entry.
    let mut out = Vec::new();
    entry(&mut out, 0, 0, &[]);
    let count = u16::from_le_bytes([ico[4], ico[5]]);
    let mut group = ico[..6].to_vec();
    for number in 1..=count {
        let record = &ico[6 + 16 * (number as usize - 1)..][..16];
        let size = u32::from_le_bytes(record[8..12].try_into().unwrap()) as usize;
        let offset = u32::from_le_bytes(record[12..16].try_into().unwrap()) as usize;
        entry(&mut out, ICON, number, &ico[offset..offset + size]);
        // Same record as in the file, with the picture's number in place of its position.
        group.extend_from_slice(&record[..12]);
        group.extend_from_slice(&number.to_le_bytes());
    }
    entry(&mut out, ICON_GROUP, 1, &group);
    out
}

fn entry(out: &mut Vec<u8>, kind: u16, name: u16, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&32u32.to_le_bytes());
    for id in [0xffff, kind, 0xffff, name] {
        out.extend_from_slice(&u16::to_le_bytes(id));
    }
    // Data version, flags, language, version, characteristics.
    out.extend_from_slice(&[0; 16]);
    out.extend_from_slice(data);
    out.resize(out.len().next_multiple_of(4), 0);
}
