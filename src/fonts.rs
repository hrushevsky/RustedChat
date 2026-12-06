//! Choosing fonts: finds the fonts installed on the system that can show both
//! Latin and Ukrainian text, and builds egui's font set around the chosen ones.
//!
//! Only plain upright regular-weight `.ttf`/`.otf` files are offered (egui draws
//! bold itself); collections (`.ttc`) are not supported by egui and are skipped.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use skrifa::instance::{LocationRef, Size};
use skrifa::raw::TableProvider;
use skrifa::string::StringId;
use skrifa::{FontRef, MetadataProvider};

/// One installed font that is fit for the interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontEntry {
    pub family: String,
    pub path: PathBuf,
    /// Every letter is equally wide (good for code).
    pub monospace: bool,
}

/// Biggest font file that is read (some CJK fonts are huge).
const MAX_FONT_BYTES: u64 = 30 * 1024 * 1024;
/// File names with these words are other weights/styles; they are not read at all.
const SKIPPED_WORDS: [&str; 10] = [
    "bold",
    "italic",
    "oblique",
    "light",
    "thin",
    "black",
    "heavy",
    "condensed",
    "narrow",
    "semi",
];
/// Letters a font must have: Latin and the Ukrainian alphabet's special ones.
const REQUIRED: &str = "aZЯяІіЇїЄєҐґ";

pub fn system_font_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![
        PathBuf::from("/usr/share/fonts"),
        PathBuf::from("/usr/local/share/fonts"),
    ];
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        dirs.push(home.join(".fonts"));
        dirs.push(home.join(".local/share/fonts"));
    }
    dirs
}

/// All usable fonts under `dirs`, one per family, sorted by family name.
pub fn scan(dirs: &[PathBuf]) -> Vec<FontEntry> {
    let mut files = Vec::new();
    for dir in dirs {
        collect_files(dir, 0, &mut files);
    }
    files.sort();
    let mut found: Vec<FontEntry> = files.iter().filter_map(|p| inspect(p)).collect();
    found.sort_by(|a, b| {
        a.family
            .to_lowercase()
            .cmp(&b.family.to_lowercase())
            .then_with(|| a.path.cmp(&b.path))
    });
    found.dedup_by(|a, b| a.family.eq_ignore_ascii_case(&b.family));
    found
}

fn collect_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            collect_files(&path, depth + 1, out);
        } else if (name.ends_with(".ttf") || name.ends_with(".otf"))
            && !SKIPPED_WORDS.iter().any(|w| name.contains(w))
        {
            out.push(path);
        }
    }
}

/// Reads a font file and says whether (and as what) it can be offered.
pub fn inspect(path: &Path) -> Option<FontEntry> {
    if std::fs::metadata(path).ok()?.len() > MAX_FONT_BYTES {
        return None;
    }
    let data = std::fs::read(path).ok()?;
    let font = FontRef::new(&data).ok()?;
    let attributes = font.attributes();
    if attributes.style != skrifa::attribute::Style::Normal
        || (attributes.weight.value() - 400.0).abs() > 50.0
    {
        return None;
    }
    let charmap = font.charmap();
    if !REQUIRED.chars().all(|c| charmap.map(c).is_some()) {
        return None;
    }
    let family = font
        .localized_strings(StringId::FAMILY_NAME)
        .english_or_first()?
        .to_string();
    let family = family.trim().to_string();
    if family.is_empty() {
        return None;
    }
    let metrics = font.glyph_metrics(Size::unscaled(), LocationRef::default());
    let width = |c: char| charmap.map(c).and_then(|g| metrics.advance_width(g));
    let monospace = font
        .post()
        .map(|p| p.is_fixed_pitch() != 0)
        .unwrap_or(false)
        || (width('i').is_some() && width('i') == width('M'));
    Some(FontEntry {
        family,
        path: path.to_path_buf(),
        monospace,
    })
}

/// egui's fonts with the chosen files put first. A file that cannot be read
/// leaves the built-in font in place; the reasons come back as messages.
pub fn definitions(
    text: Option<&Path>,
    code: Option<&Path>,
) -> (egui::FontDefinitions, Vec<String>) {
    let mut defs = egui::FontDefinitions::default();
    let mut problems = Vec::new();
    for (path, name, family) in [
        (text, "user-text", egui::FontFamily::Proportional),
        (code, "user-code", egui::FontFamily::Monospace),
    ] {
        let Some(path) = path else { continue };
        match std::fs::read(path) {
            Ok(bytes) if FontRef::new(&bytes).is_ok() => {
                defs.font_data
                    .insert(name.into(), Arc::new(egui::FontData::from_owned(bytes)));
                if let Some(list) = defs.families.get_mut(&family) {
                    list.insert(0, name.into());
                }
            }
            Ok(_) => problems.push(format!("{} is not a usable font file", path.display())),
            Err(e) => problems.push(format!("Cannot read {}: {e}", path.display())),
        }
    }
    (defs, problems)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEJAVU: &str = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
    const DEJAVU_MONO: &str = "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf";

    fn have(path: &str) -> bool {
        let ok = Path::new(path).is_file();
        if !ok {
            eprintln!("{path} is not installed: skipping");
        }
        ok
    }

    #[test]
    fn a_font_with_cyrillic_is_described() {
        if !have(DEJAVU) || !have(DEJAVU_MONO) {
            return;
        }
        let sans = inspect(Path::new(DEJAVU)).expect("usable");
        assert_eq!(sans.family, "DejaVu Sans");
        assert!(!sans.monospace);
        let mono = inspect(Path::new(DEJAVU_MONO)).expect("usable");
        assert_eq!(mono.family, "DejaVu Sans Mono");
        assert!(mono.monospace);
    }

    #[test]
    fn things_that_are_not_fonts_or_lack_the_letters_are_left_out() {
        let dir = tempfile::tempdir().expect("dir");
        let junk = dir.path().join("junk.ttf");
        std::fs::write(&junk, b"this is not a font").expect("write");
        assert_eq!(inspect(&junk), None);
        assert_eq!(inspect(&dir.path().join("missing.ttf")), None);
        // Bold and italic cuts are not read at all, and the scan survives all of it.
        std::fs::write(dir.path().join("Thing-Bold.ttf"), b"x").expect("write");
        std::fs::write(dir.path().join("notes.txt"), b"x").expect("write");
        assert!(scan(&[dir.path().to_path_buf()]).is_empty());
        assert!(scan(&[PathBuf::from("/definitely/not/here")]).is_empty());
        // A font that only has Latin letters is not offered.
        let latin_only = "/usr/share/fonts/opentype/urw-base35/Z003-MediumItalic.otf";
        if have(latin_only) {
            assert_eq!(inspect(Path::new(latin_only)), None);
        }
    }

    #[test]
    fn scanning_finds_each_family_once_sorted_by_name() {
        if !have(DEJAVU) {
            return;
        }
        let found = scan(&[PathBuf::from("/usr/share/fonts/truetype/dejavu")]);
        let names: Vec<&str> = found.iter().map(|f| f.family.as_str()).collect();
        assert!(names.contains(&"DejaVu Sans"), "{names:?}");
        assert!(names.contains(&"DejaVu Sans Mono"), "{names:?}");
        let mut sorted = names.clone();
        sorted.sort_by_key(|n| n.to_lowercase());
        assert_eq!(names, sorted);
        let mut unique = names.clone();
        unique.dedup();
        assert_eq!(names, unique, "one entry per family");
    }

    #[test]
    fn chosen_fonts_go_first_and_a_broken_one_keeps_the_default() {
        if !have(DEJAVU) {
            return;
        }
        let (defs, problems) = definitions(Some(Path::new(DEJAVU)), Some(Path::new(DEJAVU_MONO)));
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(
            defs.families[&egui::FontFamily::Proportional][0],
            "user-text"
        );
        assert_eq!(defs.families[&egui::FontFamily::Monospace][0], "user-code");
        assert!(defs.font_data.contains_key("user-text"));

        let dir = tempfile::tempdir().expect("dir");
        let junk = dir.path().join("junk.ttf");
        std::fs::write(&junk, b"not a font").expect("write");
        let (defs, problems) = definitions(Some(&junk), Some(&dir.path().join("gone.ttf")));
        assert_eq!(problems.len(), 2, "{problems:?}");
        let plain = egui::FontDefinitions::default();
        assert_eq!(
            defs.families[&egui::FontFamily::Proportional],
            plain.families[&egui::FontFamily::Proportional],
            "the built-in font stays"
        );
        let (none, problems) = definitions(None, None);
        assert!(problems.is_empty());
        assert_eq!(
            none.families[&egui::FontFamily::Monospace],
            plain.families[&egui::FontFamily::Monospace]
        );
    }

    #[test]
    fn egui_can_draw_ukrainian_text_in_a_chosen_font() {
        if !have(DEJAVU) {
            return;
        }
        let ctx = egui::Context::default();
        let (defs, _) = definitions(Some(Path::new(DEJAVU)), None);
        ctx.set_fonts(defs);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let galley = ui.painter().layout_no_wrap(
                "Щука в озері їсть ґудзик".into(),
                egui::FontId::proportional(16.0),
                egui::Color32::WHITE,
            );
            assert!(galley.size().x > 50.0);
        });
        output.textures_delta.clear();
    }

    #[test]
    #[ignore = "scans the real system fonts"]
    fn the_whole_system_can_be_scanned() {
        let started = std::time::Instant::now();
        let found = scan(&system_font_dirs());
        println!("{} families in {:?}", found.len(), started.elapsed());
        for f in found.iter().take(40) {
            println!("  {} {}", f.family, if f.monospace { "(mono)" } else { "" });
        }
        assert!(!found.is_empty());
    }
}
