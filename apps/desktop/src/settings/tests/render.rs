//! Exercise the same egui/Glow path as the desktop without an X server.
//! OSMesa is loaded at runtime so ordinary tests need no graphics libraries.
use eframe::{egui, egui_glow, glow};
use libloading::Library;
use std::{
    ffi::{CString, c_char, c_void},
    path::Path,
    sync::Arc,
};

pub(super) fn paint(
    ctx: &egui::Context,
    mut frame: egui::FullOutput,
    size: [u32; 2],
    name: &str,
) -> bool {
    let [width, height] = size;
    let mut pixels = vec![0_u8; (width * height * 4) as usize];
    type Context = *mut c_void;
    // SAFETY: These signatures match osmesa.h. The library, RGBA storage and
    // current context outlive every GL call. We finish before reading pixels.
    unsafe {
        let lib = Library::new("libOSMesa.so.8").expect("Install libosmesa6 to render Settings");
        let create = lib
            .get::<unsafe extern "C" fn(u32, Context) -> Context>(b"OSMesaCreateContext")
            .unwrap();
        let bind = lib
            .get::<unsafe extern "C" fn(Context, *mut u8, u32, i32, i32) -> u8>(
                b"OSMesaMakeCurrent",
            )
            .unwrap();
        let proc = lib
            .get::<unsafe extern "C" fn(*const c_char) -> *const c_void>(b"OSMesaGetProcAddress")
            .unwrap();
        let destroy = lib
            .get::<unsafe extern "C" fn(Context)>(b"OSMesaDestroyContext")
            .unwrap();
        let context = create(glow::RGBA, std::ptr::null_mut());
        assert!(!context.is_null());
        assert_ne!(
            bind(
                context,
                pixels.as_mut_ptr(),
                glow::UNSIGNED_BYTE,
                width as i32,
                height as i32
            ),
            0
        );
        {
            use glow::HasContext as _;
            let gl = Arc::new(glow::Context::from_loader_function(|s| {
                proc(CString::new(s).unwrap().as_ptr())
            }));
            let mut painter = egui_glow::Painter::new(gl.clone(), "", None, false).unwrap();
            let primitives = ctx.tessellate(frame.shapes, frame.pixels_per_point);
            painter.paint_and_update_textures(
                size,
                frame.pixels_per_point,
                &primitives,
                &mut frame.textures_delta,
            );
            gl.finish();
            painter.destroy();
        }
        destroy(context);
    }
    let top_down: Vec<_> = pixels
        .chunks_exact(width as usize * 4)
        .rev()
        .flatten()
        .copied()
        .collect();
    compare(name, size, &top_down)
}

fn write(path: &Path, [width, height]: [u32; 2], rgba: &[u8]) {
    let mut encoder = png::Encoder::new(std::fs::File::create(path).unwrap(), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(rgba)
        .unwrap();
}

/// Permit small renderer rounding differences but catch a moved text line or control.
/// Keep all mismatches, so a single run shows which pages a style change affected.
fn compare(name: &str, size: [u32; 2], actual: &[u8]) -> bool {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = root.join("../../target/settings/screens");
    let references = root.join("tests/settings");
    let filename = format!("{name}-{}.png", size[0]);
    std::fs::create_dir_all(&out).unwrap();
    write(&out.join(&filename), size, actual);
    let path = references.join(&filename);
    if std::env::var("MUMBL_UPDATE_SNAPSHOTS").as_deref() == Ok("1") {
        std::fs::create_dir_all(references).unwrap();
        write(&path, size, actual);
        return true;
    }
    let Ok(file) = std::fs::File::open(&path) else {
        eprintln!("Missing reference {filename}");
        return false;
    };
    let mut reader = png::Decoder::new(std::io::BufReader::new(file))
        .read_info()
        .unwrap();
    let info = reader.info();
    if [info.width, info.height] != size || info.color_type != png::ColorType::Rgba {
        eprintln!("Size or format changed for {filename}");
        return false;
    }
    let mut expected = vec![0; actual.len()];
    reader.next_frame(&mut expected).unwrap();
    let mut diff = Vec::with_capacity(actual.len());
    let mut mismatches = 0;
    for (a, b) in actual.chunks_exact(4).zip(expected.chunks_exact(4)) {
        if a.iter().zip(b).any(|(x, y)| x.abs_diff(*y) > 8) {
            mismatches += 1;
            diff.extend_from_slice(&[255, 84, 100, 255]);
        } else {
            diff.extend_from_slice(&[a[0] / 3, a[1] / 3, a[2] / 3, 255]);
        }
    }
    if mismatches * 4000 > actual.len() / 4 {
        eprintln!("{filename} changed at {mismatches} pixels");
        write(&out.join(format!("diff-{filename}")), size, &diff);
        return false;
    }
    true
}
