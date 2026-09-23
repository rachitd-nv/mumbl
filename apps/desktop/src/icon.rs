use eframe::egui;
use std::sync::{Arc, OnceLock};

pub(crate) fn app_icon() -> Arc<egui::IconData> {
    static ICON: OnceLock<Arc<egui::IconData>> = OnceLock::new();
    ICON.get_or_init(|| {
        Arc::new(
            eframe::icon_data::from_png_bytes(include_bytes!(
                "../../../packaging/io.mumbl.Mumbl.png"
            ))
            .expect("the bundled Mumbl icon must be a valid PNG"),
        )
    })
    .clone()
}
