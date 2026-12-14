use std::{env, error::Error, fs, path::PathBuf};

// Win32 .res records have DWORD alignment. Both type and name are ordinals.
fn record(out: &mut Vec<u8>, kind: u16, id: u16, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&32u32.to_le_bytes());
    let flags = if kind == 0 { 0 } else { 0x1030 }; // moveable, pure, discardable
    for word in [0xffff, kind, 0xffff, id, 0, 0, flags, 0, 0, 0, 0, 0] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    out.extend_from_slice(bytes);
    out.resize(out.len().next_multiple_of(4), 0);
}

fn main() -> Result<(), Box<dyn Error>> {
    const ICON: &str = "assets/cattleya.ico";
    println!("cargo:rerun-if-changed={ICON}");
    if env::var("CARGO_CFG_TARGET_OS")? != "windows" {
        return Ok(());
    }
    let out = PathBuf::from(env::var("OUT_DIR")?);
    if env::var("CARGO_CFG_TARGET_ENV")? == "gnu" {
        let rc = out.join("icon.rc");
        let obj = out.join("icon.o");
        fs::write(&rc, format!("1 ICON \"{ICON}\"\n"))?;
        if !std::process::Command::new("windres").arg(&rc).arg(&obj).status()?.success() {
            return Err("windres failed".into());
        }
        println!("cargo:rustc-link-arg={}", obj.display());
        return Ok(());
    }

    let ico = fs::read(ICON)?;
    let header = ico.get(..6).ok_or("missing ICONDIR")?;
    let count = u16::from_le_bytes([header[4], header[5]]);
    if header[..4] != [0, 0, 1, 0] || count == 0 {
        return Err("invalid ICONDIR".into());
    }
    let entries = ico.get(6..6 + usize::from(count) * 16).ok_or("short icon directory")?;
    let mut group = header.to_vec();
    let mut res = Vec::new();
    record(&mut res, 0, 0, &[]); // required null resource
    for (id, entry) in (1..=count).zip(entries.as_chunks::<16>().0) {
        let len = u32::from_le_bytes(entry[8..12].try_into()?) as usize;
        let start = u32::from_le_bytes(entry[12..16].try_into()?) as usize;
        let image = ico.get(start..).and_then(|data| data.get(..len))
            .filter(|data| !data.is_empty()).ok_or("invalid icon frame")?;
        record(&mut res, 3, id, image); // RT_ICON
        group.extend_from_slice(&entry[..12]);
        group.extend_from_slice(&id.to_le_bytes()); // replaces the file offset
    }
    record(&mut res, 14, 1, &group); // RT_GROUP_ICON
    let path = out.join("icon.res");
    fs::write(&path, res)?;
    println!("cargo:rustc-link-arg={}", path.display());
    Ok(())
}
