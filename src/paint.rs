use eframe::egui::*;
pub const fn c(x: u32) -> Color32 {
    Color32::from_rgb((x >> 16) as u8, (x >> 8) as u8, x as u8)
}
pub const INK: Color32 = c(0x18263c);
pub const SUB: Color32 = c(0x5d6e85);
pub const MUTED: Color32 = c(0x748299);
pub const RULE: Color32 = c(0xe1e6ef);
pub const BLUE: Color32 = c(0x2163e8);
pub const PALE: Color32 = c(0xe7f0ff);
pub const BG: Color32 = c(0xf5f7fb);
pub const WHITE: Color32 = Color32::WHITE;
pub fn setup(ctx: &Context) {
    let mut f = FontDefinitions::default();
    let bold = FontFamily::Name("bold".into());
    let mut names = f.families[&FontFamily::Proportional].clone();
    for file in [
        "/System/Library/Fonts/Supplemental/Arial Bold.ttf",
        "C:/Windows/Fonts/segoeuisb.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    ] {
        if let Ok(bytes) = std::fs::read(file) {
            f.font_data
                .insert("strong".into(), FontData::from_owned(bytes).into());
            names.insert(0, "strong".into());
            break;
        }
    }
    f.families.insert(bold, names);
    ctx.set_fonts(f);
    let mut v = Visuals::light();
    v.override_text_color = Some(INK);
    v.selection.bg_fill = BLUE;
    v.window_fill = WHITE;
    v.panel_fill = WHITE;
    v.extreme_bg_color = WHITE;
    v.widgets.inactive.bg_fill = BG;
    v.widgets.inactive.weak_bg_fill = BG;
    v.widgets.inactive.bg_stroke = Stroke::new(1_f32, RULE);
    ctx.set_visuals(v);
}
pub fn font(z: f32) -> FontId {
    if z < 0. {
        FontId::new(-z, FontFamily::Name("bold".into()))
    } else {
        FontId::proportional(z)
    }
}
pub fn txt(p: &Painter, x: f32, y: f32, s: &str, z: f32, col: Color32) {
    p.text(pos2(x, y), Align2::LEFT_CENTER, s, font(z), col);
}
pub fn mid(p: &Painter, x: f32, y: f32, s: &str, z: f32, col: Color32) {
    p.text(pos2(x, y), Align2::CENTER_CENTER, s, font(z), col);
}
pub fn right(p: &Painter, x: f32, y: f32, s: &str, z: f32, col: Color32) {
    p.text(pos2(x, y), Align2::RIGHT_CENTER, s, font(z), col);
}
pub fn shortened(p: &Painter, s: &str, z: f32, w: f32) -> String {
    let mut value = s.chars().take(100).collect::<String>();
    let mut short = value.len() < s.len();
    while !value.is_empty() && p.layout_no_wrap(value.clone(), font(z), INK).size().x > w - 10. {
        value.pop();
        short = true
    }
    if short {
        value.push('…')
    }
    value
}
pub fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::from_min_size(pos2(x, y), vec2(w, h))
}
pub fn border(p: &Painter, r: Rect, radius: u8, col: Color32) {
    p.rect_stroke(r, radius, Stroke::new(1_f32, col), StrokeKind::Inside);
}
pub fn line(p: &Painter, a: Pos2, b: Pos2) {
    p.line_segment([a, b], (1., RULE));
}
pub fn click(ui: &mut Ui, r: Rect) -> Response {
    ui.allocate_rect(r, Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand)
}
pub fn btn(ui: &mut Ui, r: Rect, s: &str, ico: &str, primary: bool) -> bool {
    let a = click(ui, r);
    let p = ui.painter();
    let color = if primary { WHITE } else { INK };
    let hover = a.hovered();
    p.rect_filled(
        r,
        8,
        match (primary, hover) {
            (true, true) => c(0x124bc8),
            (true, _) => BLUE,
            (_, true) => BG,
            _ => WHITE,
        },
    );
    if !primary {
        border(p, r, 8, c(0xd5dce7))
    }
    let fs = if r.height() > 41. { -14. } else { -12.5 };
    let x = r.center().x;
    let y = r.center().y;
    if !ico.is_empty() {
        let w = p.layout_no_wrap(s.to_string(), font(fs), color).size().x;
        icon(
            p,
            pos2(x - w / 2. - if s.is_empty() { 0. } else { 5. }, y),
            ico,
            17.,
            if primary { WHITE } else { SUB },
        );
    }
    mid(
        p,
        x + if ico.is_empty() { 0. } else { 12. },
        y,
        s,
        fs,
        color,
    );
    a.clicked()
}
pub fn icon(p: &Painter, center: Pos2, key: &str, size: f32, color: Color32) {
    let k = size / 24.;
    let v = |x: f32, y: f32| center + vec2(x - 12., y - 12.) * k;
    let pen = Stroke::new(1.85 * k, color);
    let path = |a: &[(f32, f32)]| {
        p.line(a.iter().map(|&(x, y)| v(x, y)).collect(), pen);
    };
    let cir = |x, y, r: f32| {
        p.circle_stroke(v(x, y), k * r, pen);
    };
    let boxx = |x, y, w: f32, h: f32| {
        p.rect_stroke(
            Rect::from_min_size(v(x, y), vec2(w, h) * k),
            2,
            pen,
            StrokeKind::Middle,
        );
    };
    let arc = |a: f32, b: f32| {
        p.line(
            (0..32)
                .map(|i| {
                    let t = a + (b - a) * i as f32 / 31.;
                    v(12. + 9. * t.cos(), 12. + 9. * t.sin())
                })
                .collect(),
            pen,
        );
    };
    match key {
        "device" => {
            boxx(2., 13., 20., 8.);
            path(&[(2., 15.), (5., 4.), (19., 4.), (22., 15.)]);
            path(&[(6., 17.), (8., 17.)]);
            path(&[(10., 17.), (12., 17.)])
        }
        "image" => {
            boxx(5., 2., 14., 20.);
            cir(12., 11., 4.);
            cir(12., 11., 0.6);
            path(&[(9., 18.), (15., 18.)])
        }
        "clock" => {
            arc(-2.95, 2.4);
            path(&[(2., 5.), (2., 11.), (8., 11.)]);
            path(&[(12., 6.), (12., 12.), (16., 15.)])
        }
        "copy" => {
            boxx(8., 8., 13., 13.);
            path(&[(5., 16.), (3., 16.), (3., 3.), (16., 3.), (16., 5.)])
        }
        "refresh" => {
            arc(-2.9, -0.45);
            arc(0.24, 2.72);
            path(&[(21., 3.), (21., 9.), (15., 9.)]);
            path(&[(3., 21.), (3., 15.), (9., 15.)])
        }
        "plus" => {
            path(&[(12., 3.), (12., 21.)]);
            path(&[(3., 12.), (21., 12.)])
        }
        "search" => {
            cir(10., 10., 7.);
            path(&[(15., 15.), (21., 21.)])
        }
        "back" => path(&[(15., 5.), (8., 12.), (15., 19.)]),
        "next" => path(&[(9., 5.), (16., 12.), (9., 19.)]),
        "down" => path(&[(6., 9.), (12., 15.), (18., 9.)]),
        "check" => path(&[(4., 12.), (10., 18.), (21., 6.)]),
        "shield" => {
            path(&[
                (12., 2.),
                (21., 6.),
                (20., 15.),
                (17., 19.),
                (12., 22.),
                (7., 19.),
                (4., 15.),
                (3., 6.),
                (12., 2.),
            ]);
            path(&[(8., 12.), (11., 15.), (16., 9.)])
        }
        "help" => {
            cir(12., 12., 9.5);
            path(&[
                (9., 9.),
                (10., 7.),
                (14., 7.),
                (15., 10.),
                (12., 13.),
                (12., 14.),
            ]);
            cir(12., 17., 0.5)
        }
        "drag" => {
            path(&[(3., 15.), (3., 20.), (21., 20.), (21., 15.)]);
            path(&[(6., 9.), (12., 3.), (18., 9.)]);
            path(&[(12., 3.), (12., 16.)])
        }
        "save" => {
            path(&[(3., 15.), (3., 20.), (21., 20.), (21., 15.)]);
            path(&[(6., 10.), (12., 16.), (18., 10.)]);
            path(&[(12., 2.), (12., 16.)])
        }
        "close" => {
            path(&[(5., 5.), (19., 19.)]);
            path(&[(19., 5.), (5., 19.)])
        }
        "photo" => {
            boxx(2., 3., 20., 18.);
            cir(8., 9., 2.);
            path(&[(3., 19.), (9., 13.), (12., 16.), (17., 10.), (22., 15.)])
        }
        "video" => {
            boxx(2., 5., 14., 14.);
            path(&[(16., 10.), (22., 6.), (22., 18.), (16., 14.)])
        }
        "sound" => {
            cir(6., 17., 3.);
            cir(17., 15., 3.);
            path(&[(9., 17.), (9., 6.), (20., 3.), (20., 15.)])
        }
        "all" => {
            for i in [3., 14.] {
                for j in [3., 14.] {
                    boxx(i, j, 7., 7.)
                }
            }
        }
        "folder" => path(&[
            (2., 6.),
            (2., 20.),
            (22., 20.),
            (22., 7.),
            (12., 7.),
            (10., 4.),
            (2., 4.),
            (2., 6.),
        ]),
        _ => {
            path(&[
                (5., 2.),
                (14., 2.),
                (19., 7.),
                (19., 22.),
                (5., 22.),
                (5., 2.),
            ]);
            path(&[(14., 2.), (14., 8.), (19., 8.)]);
            path(&[(8., 13.), (16., 13.)]);
            path(&[(8., 17.), (14., 17.)])
        }
    }
}
pub fn logo(p: &Painter, x: f32, y: f32) {
    let o = pos2(x, y);
    p.rect_filled(Rect::from_center_size(o, vec2(34., 34.)), 10, BLUE);
    p.line(
        (0..43)
            .map(|i| o + Vec2::angled(-2.95 + i as f32 * 0.127) * 10.)
            .collect(),
        (2.6, WHITE),
    );
    p.line(
        vec![o + vec2(-10., -8.), o + vec2(-10., -1.), o + vec2(-3., -1.)],
        (2.6, WHITE),
    );
    p.circle_filled(o, 3.8, WHITE);
}
pub fn illustration(p: &Painter, o: Pos2, sz: f32, card: bool) {
    let k = sz / 100.;
    let v = |x: f32, y: f32| o + vec2(x, y) * k;
    let shape = |pts: &[(f32, f32)], col| {
        p.add(Shape::convex_polygon(
            pts.iter().map(|&(x, y)| v(x, y)).collect(),
            col,
            Stroke::NONE,
        ));
    };
    let bx = |x, y, w: f32, h: f32, r: f32, color| {
        p.rect_filled(
            Rect::from_min_size(v(x, y), vec2(w, h) * k),
            (r * k).round() as u8,
            color,
        );
    };
    if sz > 60. {
        for i in [64., 78.] {
            p.circle_stroke(o, i * k, (1., c(0xdce9fe)));
        }
        for (x, y) in [(-73., -26.), (70., 35.), (47., -44.), (-57., 30.)] {
            p.circle_filled(v(x, y), 2.6 * k, c(0x88b6fa));
        }
        for i in (0..10).rev() {
            p.add(epaint::EllipseShape::filled(
                v(0., 49.),
                vec2(34. + i as f32, 2. + i as f32 * 0.65) * k,
                Color32::from_black_alpha(3),
            ));
        }
    }
    if card {
        shape(
            &[
                (-34., -31.),
                (-17., -49.),
                (30., -49.),
                (35., -44.),
                (35., 45.),
                (30., 50.),
                (-30., 50.),
                (-34., 46.),
            ],
            c(0x11233d),
        );
        shape(
            &[
                (-34., -31.),
                (-17., -49.),
                (29., -49.),
                (32., -45.),
                (32., 42.),
                (28., 46.),
                (-30., 46.),
                (-34., 42.),
            ],
            c(0x304562),
        );
        for i in 0..7 {
            let x = -16. + 6.2 * i as f32;
            bx(x, -49., 4.6, 13., 1., c(0x192b44));
            bx(x + 0.5, -47., 3.6, 9., 0.5, c(0xffcc69));
        }
        bx(-35., -18., 3., 14., 1., c(0xfcba53));
        bx(-28., -29., 55., 68., 4., c(0xeaf3ff));
        bx(-28., -29., 55., 53., 3., c(0x3180f3));
        p.circle_filled(v(11., -14.), 6. * k, c(0xffd084));
        shape(
            &[(-28., 3.), (-11., -12.), (21., 18.), (-28., 18.)],
            c(0xa6d7fc),
        );
        shape(
            &[(-28., 13.), (4., -6.), (27., 12.), (27., 21.), (-28., 21.)],
            c(0x61b4ff),
        );
        shape(
            &[(-28., 9.), (-3., 14.), (27., 20.), (27., 25.), (-28., 25.)],
            c(0x1548a6),
        );
        shape(&[(-21., 25.), (27., 4.), (27., 25.)], c(0x1d5bc8));
        bx(-21., 30., 17., 3., 1., c(0x2a4668));
        bx(10., 30., 10., 3., 1., c(0x8097b7));
    } else {
        bx(-41., -36., 82., 79., 10., c(0x596a83));
        bx(-41., -41., 82., 78., 10., c(0xb4c2d5));
        bx(-40., -42., 80., 76., 9., c(0xe3eaf3));
        bx(-38., -40., 76., 71., 8., c(0xcfdbe9));
        for (r, color) in [
            (31., 0x99aabe),
            (29., 0xf6faff),
            (26., 0xb2c6e1),
            (24., 0xc3d3ea),
            (21., 0xe9f1fb),
            (17., 0xd0dcef),
            (11., 0x8194af),
            (8., 0xeff4fb),
            (4., 0x556980),
        ] {
            p.circle_filled(v(-2., -5.), r * k, c(color));
        }
        shape(&[(28., 23.), (17., 25.), (0., 7.), (4., 5.)], c(0x4c6586));
        p.circle_filled(v(23., 20.), 9. * k, c(0x839bb7));
        p.circle_filled(v(23., 20.), 6. * k, c(0xf1f6fc));
        bx(-31., 37., 10., 3., 1., c(0x45e1b5));
        for x in [-33., 33.] {
            for y in [-35., 24.] {
                p.circle_filled(v(x, y), 1.8 * k, c(0x627690));
            }
        }
    }
}
pub fn size(n: u64) -> String {
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024. && i < 5 {
        v /= 1024.;
        i += 1
    }
    let t = if v.fract() < 0.05 || v >= 100. {
        format!("{v:.0}")
    } else {
        format!("{v:.1}").replace('.', ",")
    };
    format!("{} {}", t, ["B", "KiB", "MiB", "GiB", "TiB", "PiB"][i])
}
