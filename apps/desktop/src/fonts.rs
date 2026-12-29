//! Bundled Inter. egui's default Ubuntu Light has no bold weight, so titles
//! could not stand out; egui's own fonts stay as fallbacks for other glyphs.
//! None of them covers Chinese, Japanese or Korean, so an installed system font
//! comes last.
use eframe::egui::{self, FontData, FontDefinitions, FontFamily};
use std::{process::Command, sync::Arc};

const SEMIBOLD: &str = "semibold";

pub(crate) fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "inter".into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../assets/fonts/Inter-Regular.ttf"
        ))),
    );
    fonts.font_data.insert(
        "inter-semibold".into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../assets/fonts/Inter-SemiBold.ttf"
        ))),
    );
    let proportional = fonts
        .families
        .get_mut(&FontFamily::Proportional)
        .expect("egui always defines a proportional family");
    let fallbacks = proportional.clone();
    proportional.insert(0, "inter".into());
    fonts.families.insert(
        semibold(),
        std::iter::once("inter-semibold".to_owned())
            .chain(fallbacks)
            .collect(),
    );
    for (index, font) in system_cjk_fonts().into_iter().enumerate() {
        let name = format!("system-cjk-{index}");
        fonts.font_data.insert(name.clone(), Arc::new(font));
        for family in fonts.families.values_mut() {
            family.push(name.clone());
        }
    }
    ctx.set_fonts(fonts);
}

/// Usually one font that covers all three languages; empty when none is installed.
fn system_cjk_fonts() -> Vec<FontData> {
    let mut fonts = Vec::new();
    let mut covered = String::new();
    for lang in ["ja", "zh-cn", "ko"] {
        if covers(&covered, lang) {
            continue;
        }
        let Ok(output) = Command::new("fc-match")
            .args([
                "-f",
                "%{index}\n%{lang}\n%{file}",
                &format!("sans:lang={lang}"),
            ])
            .output()
        else {
            break;
        };
        let output = String::from_utf8_lossy(&output.stdout);
        let Some((index, langs, file)) = parse_match(&output) else {
            continue;
        };
        // Without a font for the language, fc-match names an unrelated one.
        if !covers(langs, lang) {
            continue;
        }
        if let Some(font) = std::fs::read(file)
            .ok()
            .and_then(|bytes| font_data(bytes, index))
        {
            fonts.push(font);
            covered.push_str(langs);
            covered.push('|');
        }
    }
    fonts
}

fn covers(langs: &str, lang: &str) -> bool {
    langs.split('|').any(|covered| covered == lang)
}

/// The face index, languages and path that `fc-match` printed.
fn parse_match(output: &str) -> Option<(u32, &str, &str)> {
    let mut lines = output.splitn(3, '\n');
    let index: u32 = lines.next()?.parse().ok()?;
    // The high bits name an instance of a variable font; egui wants the face alone.
    Some((index & 0xffff, lines.next()?, lines.next()?))
}

fn font_data(bytes: Vec<u8>, index: u32) -> Option<FontData> {
    // egui panics on formats it can't read, such as bitmap fonts.
    if ![&b"\0\x01\0\0"[..], b"OTTO", b"ttcf", b"true"]
        .iter()
        .any(|magic| bytes.starts_with(magic))
    {
        return None;
    }
    // Leaked because egui copies owned fonts, and these can be 20 MB.
    let mut font = FontData::from_static(bytes.leak());
    font.index = index;
    // Variable Noto Sans CJK defaults to Thin.
    font.tweak.coords.push(b"wght", 400.);
    Some(font)
}

/// The weight for titles and emphasis; `RichText::strong` only changes colour.
pub(crate) fn semibold() -> FontFamily {
    FontFamily::Name(SEMIBOLD.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_cjk_with_an_installed_font() {
        if system_cjk_fonts().is_empty() {
            eprintln!("skipped: no Chinese, Japanese or Korean font is installed");
            return;
        }
        let ctx = egui::Context::default();
        install(&ctx);
        ctx.run_ui(egui::RawInput::default(), |ui| {
            for family in [FontFamily::Proportional, semibold(), FontFamily::Monospace] {
                let font = egui::FontId::new(14., family);
                assert!(ui.fonts_mut(|fonts| fonts.has_glyphs(&font, "日本語のテキスト")));
            }
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn reads_the_face_index_of_a_variable_font() {
        assert_eq!(
            parse_match("262146\nja|ko\n/fonts/Noto CJK.ttc"),
            Some((2, "ja|ko", "/fonts/Noto CJK.ttc"))
        );
        assert_eq!(parse_match(""), None);
        assert!(covers("en|zh-cn", "zh-cn"));
        assert!(!covers("en|kok", "ko"));
    }

    #[test]
    fn skips_formats_egui_cannot_read() {
        assert!(font_data(b"\x01fcp".to_vec(), 0).is_none());
    }
}
