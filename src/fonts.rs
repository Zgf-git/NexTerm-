use std::collections::BTreeSet;
use std::sync::Arc;

use eframe::egui::{self, FontData, FontDefinitions, FontFamily};

const MONO_CANDIDATES: &[&str] = &[
    "JetBrains Mono",
    "Cascadia Mono",
    "Cascadia Code",
    "Consolas",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Menlo",
    "SF Mono",
    "Ubuntu Mono",
    "Noto Sans Mono",
];

const CJK_CANDIDATES: &[&str] = &[
    "Sarasa Mono SC",
    "Sarasa Term SC",
    "Noto Sans Mono CJK SC",
    "Noto Sans CJK SC",
    "Source Han Sans SC",
    "Microsoft YaHei",
    "Microsoft YaHei UI",
    "SimSun",
    "NSimSun",
    "PingFang SC",
    "Hiragino Sans GB",
    "WenQuanYi Zen Hei",
    "WenQuanYi Micro Hei",
    "Droid Sans Fallback",
];

/// List installed system font family names (sorted, deduplicated).
pub fn available_families() -> Vec<String> {
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    let mut set = BTreeSet::new();
    for face in db.faces() {
        if face.style != fontdb::Style::Normal {
            continue;
        }
        for (name, _) in &face.families {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                set.insert(trimmed.to_owned());
            }
        }
    }
    set.into_iter().collect()
}

/// Install a system monospace font as the primary terminal font and a system
/// CJK font as the fallback for both monospace and proportional families.
pub fn install(ctx: &egui::Context, preferred_mono: Option<&str>, preferred_cjk: Option<&str>) {
    let mut db = fontdb::Database::new();
    db.load_system_fonts();

    let mut fonts = FontDefinitions::default();

    let mono_picked = preferred_mono
        .and_then(|name| pick(&db, &[name]))
        .or_else(|| pick(&db, MONO_CANDIDATES));

    if let Some((data, index)) = mono_picked {
        let mut font = FontData::from_owned(data);
        font.index = index;
        fonts
            .font_data
            .insert("system-mono".to_owned(), Arc::new(font));
        if let Some(family) = fonts.families.get_mut(&FontFamily::Monospace) {
            family.insert(0, "system-mono".to_owned());
        }
    }

    let cjk_picked = preferred_cjk
        .and_then(|name| pick(&db, &[name]))
        .or_else(|| pick(&db, CJK_CANDIDATES));

    if let Some((data, index)) = cjk_picked {
        let mut font = FontData::from_owned(data);
        font.index = index;
        fonts
            .font_data
            .insert("system-cjk".to_owned(), Arc::new(font));
        for family in [FontFamily::Monospace, FontFamily::Proportional] {
            fonts
                .families
                .entry(family)
                .or_default()
                .push("system-cjk".to_owned());
        }
    }

    ctx.set_fonts(fonts);
}

fn pick(db: &fontdb::Database, candidates: &[&str]) -> Option<(Vec<u8>, u32)> {
    for candidate in candidates {
        for face in db.faces() {
            if face.style != fontdb::Style::Normal {
                continue;
            }
            if face
                .families
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case(candidate))
                && let Some(found) = db.with_face_data(face.id, |data, index| (data.to_vec(), index))
                {
                    return Some(found);
                }
        }
    }
    None
}
