use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use eframe::egui::{self, FontData, FontDefinitions, FontFamily};
use tracing::debug;

pub const BOLD_FAMILY: &str = "apple_bold";

/// Install crisp system Regular + Bold sans-serif fonts with CJK fallback so
/// both Western and Asian lyrics render cleanly without tofu boxes.
pub fn configure_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    let regular_latin = find_font(&[
        "SF Pro Display:weight=medium",
        "Inter:weight=medium",
        "Ubuntu:weight=regular",
        "Noto Sans:weight=regular",
        "sans-serif:weight=regular",
    ])
    .or_else(|| {
        first_existing(&[
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        ])
    });

    let bold_latin = find_font(&[
        "SF Pro Display:weight=bold",
        "Inter:weight=bold",
        "Ubuntu:weight=bold",
        "Noto Sans:weight=bold",
        "sans-serif:weight=bold",
    ])
    .or_else(|| {
        first_existing(&[
            "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf",
            "/usr/share/fonts/truetype/ubuntu/Ubuntu-B.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
        ])
    });

    let cjk_regular = first_existing(&[
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    ])
    .or_else(|| find_font(&["Noto Sans CJK SC:weight=regular", "sans-serif:lang=zh"]));

    let cjk_bold = first_existing(&[
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Bold.ttc",
    ])
    .or_else(|| cjk_regular.clone());

    let mut regular_chain: Vec<String> = Vec::new();
    let mut bold_chain: Vec<String> = Vec::new();

    if let Some(path) = regular_latin {
        if let Ok(bytes) = fs::read(&path) {
            debug!("Loaded regular font: {}", path.display());
            fonts.font_data.insert(
                "sys_regular".to_owned(),
                Arc::new(FontData::from_owned(bytes)),
            );
            regular_chain.push("sys_regular".to_owned());
        }
    }

    if let Some(path) = bold_latin {
        if let Ok(bytes) = fs::read(&path) {
            debug!("Loaded bold font: {}", path.display());
            fonts
                .font_data
                .insert("sys_bold".to_owned(), Arc::new(FontData::from_owned(bytes)));
            bold_chain.push("sys_bold".to_owned());
        }
    }

    if let Some(path) = cjk_regular {
        if let Ok(bytes) = fs::read(&path) {
            debug!("Loaded CJK regular font: {}", path.display());
            let mut data = FontData::from_owned(bytes);
            data.index = 0;
            fonts
                .font_data
                .insert("sys_cjk_regular".to_owned(), Arc::new(data));
            regular_chain.push("sys_cjk_regular".to_owned());
        }
    }

    if let Some(path) = cjk_bold {
        if let Ok(bytes) = fs::read(&path) {
            debug!("Loaded CJK bold font: {}", path.display());
            let mut data = FontData::from_owned(bytes);
            data.index = 0;
            fonts
                .font_data
                .insert("sys_cjk_bold".to_owned(), Arc::new(data));
            bold_chain.push("sys_cjk_bold".to_owned());
        }
    }

    // Prepend system fonts into Proportional so egui's built-in glyphs remain as final fallback.
    if let Some(prop) = fonts.families.get_mut(&FontFamily::Proportional) {
        let existing = prop.clone();
        let mut combined = regular_chain.clone();
        combined.extend(existing);
        *prop = combined;
    }

    // Create dedicated bold family for Apple Music active lyric lines.
    let mut bold_family = bold_chain;
    if bold_family.is_empty() {
        bold_family = regular_chain;
    }
    if let Some(prop) = fonts.families.get(&FontFamily::Proportional) {
        for f in prop {
            if !bold_family.contains(f) {
                bold_family.push(f.clone());
            }
        }
    }
    fonts
        .families
        .insert(FontFamily::Name(BOLD_FAMILY.into()), bold_family);

    ctx.set_fonts(fonts);
}

fn first_existing(paths: &[&str]) -> Option<PathBuf> {
    paths
        .iter()
        .map(PathBuf::from)
        .find(|p| p.exists() && p.is_file())
}

fn find_font(patterns: &[&str]) -> Option<PathBuf> {
    for pat in patterns {
        let output = Command::new("fc-match")
            .args(["-f", "%{file}\n", pat])
            .output()
            .ok()?;
        if !output.status.success() {
            continue;
        }
        let path_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if path_str.is_empty() {
            continue;
        }
        let path = PathBuf::from(&path_str);
        if path.exists() && path.is_file() {
            return Some(path);
        }
    }
    None
}
