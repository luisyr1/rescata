// Original mark for Rescata. Draw at 2x and downsample each icon size.
fn main() -> image::ImageResult<()> {
    use image::{
        Rgba, RgbaImage,
        imageops::{FilterType, resize},
    };
    let glyph = RgbaImage::from_fn(2048, 2048, |i, j| {
        let x = (i as f32 - 1024.) / 50.;
        let y = (j as f32 - 1024.) / 50.;
        let round = (x.abs() - 9.).max(0.).hypot((y.abs() - 9.).max(0.));
        if round > 7.5 {
            return Rgba([0, 0, 0, 0]);
        }
        let r = x.hypot(y);
        if r < 3.6
            || ((r - 9.6).abs() < 1.45 && (-3.05..2.39).contains(&y.atan2(x)))
            || ((-11.0..-8.3).contains(&x) && (-8.8..0.2).contains(&y))
            || ((-11.0..-3.1).contains(&x) && (-2.5..0.2).contains(&y))
        {
            return Rgba([255, 255, 255, 255]);
        }
        Rgba([32, (107. - y * 2.) as u8, (235. - y) as u8, 255])
    });
    let mut icon = b"icns....".to_vec();
    for (n, id) in [
        (16, b"icp4"),
        (32, b"icp5"),
        (64, b"icp6"),
        (128, b"ic07"),
        (256, b"ic08"),
        (512, b"ic09"),
        (1024, b"ic10"),
    ] {
        let img = resize(&glyph, n, n, FilterType::Triangle);
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png)?;
        let bytes = png.into_inner();
        icon.extend_from_slice(id);
        icon.extend_from_slice(&(bytes.len() as u32 + 8).to_be_bytes());
        icon.extend_from_slice(&bytes);
    }
    let size = icon.len() as u32;
    icon[4..8].copy_from_slice(&size.to_be_bytes());
    std::fs::write("target/Rescata.icns", icon)?;
    Ok(())
}
