fn main() {
    println!("cargo:rerun-if-changed=assets/app_icon.png");

    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let resource_path = generate_icon_resource();
        embed_resource::compile(resource_path, embed_resource::NONE)
            .manifest_optional()
            .unwrap();
    }
}

fn generate_icon_resource() -> std::path::PathBuf {
    let png = std::fs::read("assets/app_icon.png").expect("Could not read assets/app_icon.png");
    let (width, height) = png_dimensions(&png).expect("assets/app_icon.png is not a valid PNG");

    let out_dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let icon_path = out_dir.join("app_icon.ico");
    let resource_path = out_dir.join("app_icon.rc");

    std::fs::write(&icon_path, ico_from_png(&png, width, height)).expect("Could not write app icon");
    std::fs::write(
        &resource_path,
        format!("1 ICON \"{}\"\n", icon_path.display().to_string().replace('\\', "\\\\")),
    )
    .expect("Could not write app icon resource");

    resource_path
}

fn png_dimensions(png: &[u8]) -> Option<(u32, u32)> {
    let signature = b"\x89PNG\r\n\x1a\n";
    if png.len() < 24 || &png[..8] != signature || &png[12..16] != b"IHDR" {
        return None;
    }

    let width = u32::from_be_bytes(png[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(png[20..24].try_into().ok()?);
    Some((width, height))
}

fn ico_from_png(png: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut ico = Vec::with_capacity(22 + png.len());

    ico.extend_from_slice(&0u16.to_le_bytes());
    ico.extend_from_slice(&1u16.to_le_bytes());
    ico.extend_from_slice(&1u16.to_le_bytes());
    ico.push(icon_dimension(width));
    ico.push(icon_dimension(height));
    ico.push(0);
    ico.push(0);
    ico.extend_from_slice(&1u16.to_le_bytes());
    ico.extend_from_slice(&32u16.to_le_bytes());
    ico.extend_from_slice(&(png.len() as u32).to_le_bytes());
    ico.extend_from_slice(&22u32.to_le_bytes());
    ico.extend_from_slice(png);

    ico
}

fn icon_dimension(value: u32) -> u8 {
    if value >= 256 { 0 } else { value as u8 }
}
