//! Bundled Inter. egui's default Ubuntu Light has no bold weight, so titles
//! could not stand out; egui's own fonts stay as fallbacks for other glyphs.
use eframe::egui::{self, FontData, FontDefinitions, FontFamily};
use std::sync::Arc;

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
    ctx.set_fonts(fonts);
}

/// The weight for titles and emphasis; `RichText::strong` only changes colour.
pub(crate) fn semibold() -> FontFamily {
    FontFamily::Name(SEMIBOLD.into())
}
