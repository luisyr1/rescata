// Some macOS hosts cannot connect to WindowServer. In that case render the
// very same egui frame to an RGB buffer, including the actual font atlas.
use super::*;
use eframe::egui::epaint::Primitive;
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;

// Creating NSApplication can abort before the event loop on a login session
// with no displays. Only the screenshot path may run without a display.
pub fn no_display() -> bool {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    }
    let mut count = 0;
    // SAFETY: with zero capacity CoreGraphics writes only the count.
    let status = unsafe { CGGetActiveDisplayList(0, std::ptr::null_mut(), &mut count) };
    status != 0 || count == 0
}
pub static CAPTURED: AtomicBool = AtomicBool::new(false);
pub fn watchdog(path: PathBuf, src: Option<PathBuf>) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(12));
        if CAPTURED.load(Ordering::Acquire) {
            return;
        }
        eprintln!("No hay respuesta de la ventana. Dibujando con egui en memoria.");
        let mut app = App::new(None);
        if let Some(s) = src {
            app.add(s)
        }
        let img = render(&mut app);
        if !CAPTURED.swap(true, Ordering::AcqRel) {
            let ok = img.save(&path).is_ok();
            std::process::exit(if ok { 0 } else { 1 });
        }
    });
}
pub fn render(app: &mut App) -> image::RgbImage {
    let ctx = Context::default();
    setup(&ctx);
    if let Some(i) = app.r.focus {
        app.r.preview(&ctx, i);
    }
    let mut textures = HashMap::<TextureId, ColorImage>::new();
    let mut shapes = Vec::new();
    for _ in 0..120 {
        if app.detect.is_some() {
            std::thread::sleep(Duration::from_millis(12));
        }
        let raw = RawInput {
            screen_rect: Some(rect(0., 0., 1160., 740.)),
            ..Default::default()
        };
        let frame = ctx.run(raw, |ctx| app.draw(ctx));
        for (id, delta) in frame.textures_delta.set {
            let data = match delta.image {
                ImageData::Color(img) => (*img).clone(),
                ImageData::Font(img) => ColorImage {
                    size: img.size,
                    pixels: img.srgba_pixels(None).collect(),
                },
            };
            if let Some([x, y]) = delta.pos {
                let tex = textures.get_mut(&id).unwrap();
                let stride = tex.width();
                for (i, row) in data.pixels.chunks(data.width()).enumerate() {
                    let at = (y + i) * stride + x;
                    tex.pixels[at..at + row.len()].copy_from_slice(row);
                }
            } else {
                textures.insert(id, data);
            }
        }
        shapes = frame.shapes;
    }
    let mut img = image::RgbImage::new(1160, 740);
    for part in ctx.tessellate(shapes, 1.) {
        let Primitive::Mesh(mesh) = part.primitive else {
            continue;
        };
        let Some(tex) = textures.get(&mesh.texture_id) else {
            continue;
        };
        let clip = part.clip_rect.intersect(rect(0., 0., 1160., 740.));
        for abc in mesh.indices.as_chunks::<3>().0 {
            let [a, b, c] = abc.map(|i| mesh.vertices[i as usize]);
            let bounds = Rect::from_points(&[a.pos, b.pos, c.pos]).intersect(clip);
            if !bounds.is_positive() {
                continue;
            }
            let cross = |a: Vec2, b: Vec2| a.x * b.y - a.y * b.x;
            let ab = b.pos - a.pos;
            let ac = c.pos - a.pos;
            let area = cross(ab, ac);
            if area.abs() < 0.00001 {
                continue;
            }
            for y in bounds.top().floor() as u32..bounds.bottom().ceil() as u32 {
                for x in bounds.left().floor() as u32..bounds.right().ceil() as u32 {
                    let point = pos2(x as f32 + 0.5, y as f32 + 0.5) - a.pos;
                    let vb = cross(point, ac) / area;
                    let vc = cross(ab, point) / area;
                    let va = 1. - vb - vc;
                    if vb < -0.00001 || vc < -0.00001 || va < -0.00001 {
                        continue;
                    }
                    let uv = a.uv + (b.uv - a.uv) * vb + (c.uv - a.uv) * vc;
                    let u = ((uv.x * tex.width() as f32) as usize).min(tex.width() - 1);
                    let v = ((uv.y * tex.height() as f32) as usize).min(tex.height() - 1);
                    let pixel = tex.pixels[v * tex.width() + u];
                    let source = |k: usize| {
                        (a.color[k] as f32 * va + b.color[k] as f32 * vb + c.color[k] as f32 * vc)
                            * pixel[k] as f32
                            / 255.
                    };
                    let bg = 1. - source(3) / 255.;
                    let out = img.get_pixel_mut(x, y);
                    for k in 0..3 {
                        out[k] = (source(k) + out[k] as f32 * bg).round() as u8
                    }
                }
            }
        }
    }
    img
}
