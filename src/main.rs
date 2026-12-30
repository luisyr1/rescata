#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
mod engine;
mod media;
#[cfg(target_os = "macos")]
mod offscreen;
mod paint;
mod preview;
mod tools;
mod workbench;
use eframe::egui::{self, *};
use engine::{Event as Notice, Item, Job, Work};
use media::Source;
use paint::*;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{atomic::Ordering, mpsc},
    time::Duration,
};
const MODES: [&str; 6] = [
    "Análisis completo",
    "Rápido · Estructura",
    "Profundo · Firmas",
    "Particiones perdidas",
    "Vídeo fragmentado",
    "Historial APFS",
];
const TYPES: [&str; 7] = [
    "Todos los archivos",
    "Imágenes",
    "Documentos",
    "Vídeos",
    "Audio",
    "Comprimidos",
    "Otros",
];
const STATUS: [&str; 6] = [
    "Eliminado",
    "Existente",
    "Reconstruido",
    "Volumen",
    "Instantánea",
    "Histórico",
];
const PAGES: [&str; 13] = [
    "Dispositivos",
    "Imágenes de disco",
    "Sesiones",
    "Copia byte a byte",
    "Ayuda y seguridad",
    "",
    "Reconstruir RAID",
    "Móviles",
    "Salud del disco",
    "Protección",
    "Limpieza y duplicados",
    "Discos cifrados",
    "Verificar archivos",
];
fn main() -> eframe::Result {
    let mut args = std::env::args_os().skip(1);
    let mut shot = None;
    let mut src = None;
    while let Some(a) = args.next() {
        if a == "--screenshot" {
            shot = args.next().map(PathBuf::from)
        } else {
            src = Some(PathBuf::from(a))
        }
    }
    let mut opts = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_inner_size([1160., 740.])
            .with_min_inner_size([940., 650.]),
        ..Default::default()
    };
    if let Some(ref _path) = shot {
        opts.viewport = opts.viewport.with_active(false);
        #[cfg(windows)]
        {
            opts.viewport = opts.viewport.with_window_level(WindowLevel::AlwaysOnBottom);
        }
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::EventLoopBuilderExtMacOS;
            if offscreen::no_display() {
                let mut a = App::new(None);
                if let Some(path) = src {
                    a.add(path)
                }
                offscreen::render(&mut a)
                    .save(_path)
                    .expect("No se pudo guardar la captura sin pantalla");
                return Ok(());
            }
            offscreen::watchdog(_path.clone(), src.clone());
            opts.event_loop_builder = Some(Box::new(|b| {
                b.with_activate_ignoring_other_apps(false);
            }));
        }
    }
    eframe::run_native(
        "Rescata",
        opts,
        Box::new(move |cc| {
            setup(&cc.egui_ctx);
            let mut a = App::new(shot);
            if let Some(path) = src {
                a.add(path)
            }
            Ok(Box::new(a))
        }),
    )
}
enum Preview {
    Photo(TextureHandle),
    Text(String),
}
#[derive(Default)]
struct Results {
    source: Option<Source>,
    items: Vec<Item>,
    stamp: String,
    selected: HashSet<usize>,
    focus: Option<usize>,
    preview: Option<Preview>,
    loader: Option<preview::Loader>,
    preview_pending: HashSet<usize>,
    thumb_pending: HashSet<usize>,
    thumbs: HashMap<usize, Option<TextureHandle>>,
    thumb_order: VecDeque<usize>,
    grid: bool,
    scroll_y: f32,
    chance: String,
    filter: usize,
    query: String,
    extension: String,
    extensions: BTreeMap<String, usize>,
    state: usize,
    bytes: usize,
    by_size: bool,
    visible: Vec<usize>,
    counts: [usize; 7],
    dirty: bool,
}
impl Results {
    fn update(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        self.visible.clear();
        self.extensions.clear();
        self.counts = [0; 7];
        let needle = self.query.trim().to_lowercase();
        for (i, item) in self.items.iter().enumerate() {
            if self.state > 0 && item.status + 1 != self.state {
                continue;
            }
            if !match self.bytes {
                1 => item.len < 1048576,
                2 => (1048576..104857600).contains(&item.len),
                3 => item.len >= 104857600,
                _ => true,
            } {
                continue;
            }
            if !needle.is_empty() && !item.relative().to_lowercase().contains(&needle) {
                continue;
            }
            let ext = item.ext();
            let matches = self.extension.is_empty() || self.extension == ext;
            let g = item.group();
            if !ext.is_empty() && (self.filter == 0 || self.filter == g) {
                *self.extensions.entry(ext).or_default() += 1;
            }
            if !matches {
                continue;
            }
            self.counts[0] += 1;
            self.counts[g] += 1;
            if self.filter == 0 || self.filter == g {
                self.visible.push(i)
            }
        }
        if self.by_size {
            self.visible
                .sort_unstable_by_key(|&i| (std::cmp::Reverse(self.items[i].len), i))
        }
        if self.focus.is_some_and(|i| !self.visible.contains(&i)) {
            self.focus = None;
            self.preview = None;
            self.chance.clear();
        }
    }
    fn preview(&mut self, id: usize) {
        if self.focus != Some(id) {
            self.focus = Some(id);
            self.preview = None;
            self.chance = "Calculando…".into();
        }
    }
    fn poll_previews(&mut self, ctx: &Context) {
        if self.loader.is_none()
            && let Some(src) = &self.source
        {
            self.loader = Some(preview::Loader::new(src.clone(), ctx.clone()));
        }
        let Some(loader) = &self.loader else {
            return;
        };
        loop {
            let reply = match loader.rx.try_recv() {
                Ok(reply) => reply,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.preview_pending.clear();
                    self.thumb_pending.clear();
                    self.loader = None;
                    if self.focus.is_some() && self.preview.is_none() {
                        self.preview = Some(Preview::Text(
                            "No se pudo completar la vista previa.".into(),
                        ));
                        self.chance = "Sin determinar".into();
                    }
                    return;
                }
            };
            if reply.thumbnail {
                self.thumb_pending.remove(&reply.id);
                let texture = match reply.data {
                    Some(preview::Data::Photo(pic)) => Some(ctx.load_texture(
                        format!("miniatura-{}", reply.id),
                        pic,
                        Default::default(),
                    )),
                    _ => None,
                };
                self.thumbs.insert(reply.id, texture);
                self.thumb_order.push_back(reply.id);
                while self.thumb_order.len() > 128 {
                    if let Some(old) = self.thumb_order.pop_front() {
                        self.thumbs.remove(&old);
                    }
                }
            } else {
                self.preview_pending.remove(&reply.id);
                if self.focus == Some(reply.id) {
                    self.chance = reply.chance;
                    self.preview = reply.data.map(|d| match d {
                        preview::Data::Photo(pic) => {
                            Preview::Photo(ctx.load_texture("vista", pic, Default::default()))
                        }
                        preview::Data::Text(text) => Preview::Text(text),
                    });
                }
            }
        }
        if let Some(id) = self.focus
            && self.preview.is_none()
            && !self.preview_pending.contains(&id)
            && loader.request(id, &self.items[id], false)
        {
            self.preview_pending.insert(id);
        }
        if (self.focus.is_some() && self.preview.is_none()) || !self.thumb_pending.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }
    fn request_thumbnail(&mut self, ctx: &Context, id: usize) {
        if !preview::can_thumbnail(&self.items[id])
            || self.thumbs.contains_key(&id)
            || self.thumb_pending.contains(&id)
        {
            return;
        }
        if self
            .focus
            .is_some_and(|i| self.preview.is_none() && !self.preview_pending.contains(&i))
        {
            return;
        }
        if let Some(loader) = &self.loader
            && loader.request(id, &self.items[id], true)
        {
            self.thumb_pending.insert(id);
        }
        ctx.request_repaint_after(Duration::from_millis(50));
    }
    fn move_focus(&self, step: isize) -> Option<usize> {
        if self.visible.is_empty() {
            return None;
        }
        let idx = self
            .focus
            .and_then(|id| self.visible.iter().position(|i| *i == id));
        let target = match idx {
            Some(i) => i.saturating_add_signed(step).min(self.visible.len() - 1),
            None if step < 0 => self.visible.len() - 1,
            None => 0,
        };
        Some(self.visible[target])
    }
}
struct App {
    shot: Option<PathBuf>,
    frames: u32,
    page: usize,
    sources: Vec<Source>,
    chosen: usize,
    detect: Option<mpsc::Receiver<Vec<Source>>>,
    hide: bool,
    mode: usize,
    block: usize,
    rescue: bool,
    retry: bool,
    job: Option<Job>,
    progress: (u64, u64),
    message: Option<(String, bool)>,
    r: Results,
    recap: String,
    closed: bool,
    bench: workbench::Bench,
}
impl App {
    fn new(shot: Option<PathBuf>) -> Self {
        let mut s = Self {
            shot,
            frames: 0,
            page: 0,
            sources: vec![Source::sample()],
            chosen: 0,
            detect: None,
            hide: false,
            mode: 0,
            block: 524288,
            rescue: true,
            retry: true,
            job: None,
            progress: (0, 0),
            message: None,
            r: Results::default(),
            recap: String::new(),
            closed: false,
            bench: Default::default(),
        };
        s.reload();
        s
    }
    fn reload(&mut self) {
        let (tx, rx) = mpsc::channel();
        self.detect = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(media::devices());
        });
    }
    fn report(&mut self, s: impl ToString, bad: bool) {
        self.message = Some((s.to_string(), bad))
    }
    fn add(&mut self, path: PathBuf) {
        match Source::image(path) {
            Ok(s) => {
                if let Some(i) = self.sources.iter().position(|v| v.path == s.path) {
                    self.sources[i] = s;
                    self.chosen = i
                } else {
                    self.chosen = self.sources.len();
                    self.sources.push(s)
                }
                if self.page != 3 {
                    self.page = 1
                }
                self.message = None
            }
            Err(e) => self.report(e, true),
        }
    }
    fn import(&mut self, path: PathBuf) {
        let ext = path
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        if matches!(
            ext.as_str(),
            "dmg" | "vhd" | "vhdx" | "vmdk" | "e01" | "aff" | "afm" | "001" | "000"
        ) {
            let origin = match Source::image(path) {
                Ok(s) => s,
                Err(e) => {
                    self.report(e, true);
                    return;
                }
            };
            if let Some(out) = rfd::FileDialog::new()
                .set_title("Guardar imagen plana para el análisis en otra unidad")
                .set_file_name("Disco.img")
                .save_file()
            {
                self.page = 1;
                self.launch(origin, Work::Convert(out))
            }
        } else {
            self.add(path)
        }
    }
    fn open(&mut self) {
        if let Some(p) = rfd::FileDialog::new()
            .set_title("Abrir imagen de disco o disco virtual")
            .pick_file()
        {
            self.import(p)
        }
    }
    fn launch(&mut self, s: Source, w: Work) {
        self.job = Some(engine::start(s, w));
        self.progress = (0, 0);
        self.message = None;
    }
    fn scan(&mut self) {
        let s = self.sources[self.chosen].clone();
        self.r = Results {
            source: Some(s.clone()),
            ..Default::default()
        };
        self.page = 5;
        self.recap.clear();
        self.launch(s, Work::Scan(self.mode))
    }
    fn poll(&mut self, ctx: &Context) {
        if let Some(rx) = &self.detect {
            ctx.request_repaint_after(Duration::from_millis(60));
            match rx.try_recv() {
                Ok(mut list) => {
                    let keep = self.sources[self.chosen].path.clone();
                    self.sources.retain(|v| !v.disk);
                    list.append(&mut self.sources);
                    self.sources = list;
                    self.chosen = self
                        .sources
                        .iter()
                        .position(|v| v.path == keep)
                        .unwrap_or_else(|| self.sources.iter().position(|x| !x.disk).unwrap());
                    self.detect = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.detect = None,
                _ => {}
            }
        }
        if let Some(job) = &self.job {
            ctx.request_repaint_after(Duration::from_millis(50));
            let mut done = None;
            for _ in 0..4096 {
                match job.rx.try_recv() {
                    Ok(Notice::Found(i)) => {
                        self.r.items.push(i);
                        self.r.dirty = true
                    }
                    Ok(Notice::Stamp(s)) => self.r.stamp = s,
                    Ok(Notice::Progress(n, d)) => self.progress = (n, d),
                    Ok(Notice::Done(r)) => {
                        done = Some(r);
                        break;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        done = Some(Err("La operación se interrumpió.".into()));
                        break;
                    }
                    _ => break,
                }
            }
            if let Some(r) = done {
                let scan = job.label == "Analizando";
                let converted = job.converted.clone();
                self.job = None;
                match r {
                    Ok(s) if scan => self.recap = s,
                    Ok(s) => {
                        if let Some(path) = converted {
                            self.add(path)
                        }
                        self.report(&s, s.starts_with("Copia incompleta"))
                    }
                    Err(e) => {
                        if scan {
                            self.recap = "Análisis incompleto".into()
                        }
                        self.report(e, true)
                    }
                }
                if self.closed {
                    ctx.send_viewport_cmd(ViewportCommand::Close)
                }
            }
        }
    }
    fn nav(&mut self, ui: &mut Ui, area: Rect) {
        let p = ui.painter().clone();
        let h = area.height();
        let w = area.width();
        p.rect_filled(area, 0, BG);
        line(&p, pos2(w, 0.), pos2(w, h));
        logo(&p, 37., 39.);
        txt(&p, 64., 40., "Rescata", -22., INK);
        let result = self.page == 5;
        if result {
            if self.job.is_none()
                && btn(
                    ui,
                    rect(17., 85., w - 34., 36.),
                    "Volver a discos",
                    "back",
                    false,
                )
            {
                self.page = 0;
                self.message = None
            }
            txt(&p, 22., 156., "TIPO DE ARCHIVO", -10.5, MUTED);
            for i in 0..7 {
                let r = rect(12., 176. + i as f32 * 43., w - 24., 38.);
                let a = click(ui, r);
                let active = self.r.filter == i;
                if a.clicked() {
                    self.r.filter = i;
                    self.r.extension.clear();
                    self.r.dirty = true
                }
                if active || a.hovered() {
                    p.rect_filled(r, 8, if active { c(0xdfeaff) } else { c(0xecf0f7) });
                }
                let col = if active { BLUE } else { SUB };
                let y = r.center().y;
                icon(
                    &p,
                    pos2(31., y),
                    ["all", "photo", "file", "video", "sound", "folder", "file"][i],
                    17.,
                    col,
                );
                txt(&p, 49., y, TYPES[i], 13.5, col);
                right(&p, w - 21., y, &self.r.counts[i].to_string(), 12., col);
            }
        } else {
            for (y, title) in [(103., "RECUPERACIÓN"), (293., "HERRAMIENTAS")] {
                txt(&p, 22., y, title, -10.5, MUTED)
            }
            for (i, y) in [
                (0, 122.),
                (1, 166.),
                (2, 207.),
                (12, 246.),
                (3, 312.),
                (6, 347.),
                (7, 382.),
                (8, 417.),
                (9, 452.),
                (10, 487.),
                (11, 522.),
                (4, h - 76.),
            ] {
                let r = rect(12., y, w - 24., if i == 3 || i >= 6 { 34. } else { 40. });
                let a = click(ui, r);
                let active = self.page == i;
                if a.clicked() {
                    self.page = i;
                    if i != 11 {
                        self.bench.clear_key()
                    }
                    self.message = None;
                    if i == 1 && self.sources[self.chosen].disk {
                        self.chosen = self.sources.iter().position(|s| !s.disk).unwrap()
                    }
                }
                if active || a.hovered() {
                    p.rect_filled(r, 8, if active { c(0xdfeaff) } else { c(0xecf0f7) });
                }
                let col = if active { BLUE } else { SUB };
                let y = r.center().y;
                icon(
                    &p,
                    pos2(33., y),
                    [
                        "device", "image", "clock", "copy", "help", "", "all", "image", "shield",
                        "clock", "folder", "shield", "search",
                    ][i],
                    20.,
                    col,
                );
                txt(
                    &p,
                    53.,
                    y,
                    &shortened(&p, PAGES[i], 14., w - 65.),
                    if active { -13.5 } else { 14.5 },
                    if active { BLUE } else { INK },
                );
                if i == 2 && self.r.source.is_some() {
                    p.circle_filled(pos2(w - 28., y), 3., BLUE);
                }
            }
        }
        line(&p, pos2(21., h - 89.), pos2(w - 21., h - 89.));
        txt(&p, 24., h - 22., "Software libre   ·   v0.5.0", 12., MUTED);
    }
    fn home(&mut self, ui: &mut Ui, a: Rect) {
        let p = ui.painter().clone();
        let x = a.left() + 25.;
        let end = a.right() - 24.;
        let h = a.height();
        let copy = self.page == 3;
        let sessions = self.page == 2;
        txt(&p, x, 39., PAGES[self.page], -23., INK);
        if self.page == 4 {
            self.help(ui, a);
            return;
        }
        if btn(
            ui,
            rect(end - 146., 22., 146., 35.),
            "Abrir imagen",
            "plus",
            false,
        ) {
            self.open()
        }
        if btn(ui, rect(end - 191., 22., 35., 35.), "", "refresh", false) {
            self.reload()
        }
        line(&p, pos2(a.left(), 77.), pos2(a.right(), 77.));
        let panel = (a.width() * 0.32).clamp(265., 310.);
        let split = a.right() - panel;
        let rw = split - x - 23.;
        let title = if copy {
            "Selecciona el origen de la copia"
        } else if sessions {
            "Selecciona el origen de la sesión"
        } else {
            "Selecciona una unidad para analizar"
        };
        txt(&p, x, 111., title, 15., SUB);
        if self.page != 1 && rw > 440. && self.sources.iter().any(|d| d.kind == "Partición") {
            let r = rect(split - 157., 98., 134., 26.);
            if click(ui, r).clicked() {
                self.hide = !self.hide
            }
            txt(&p, r.left(), 111., "Particiones", 13., SUB);
            let col = if self.hide { c(0xb4bfd0) } else { BLUE };
            p.rect_filled(rect(r.right() - 34., 102., 34., 18.), 9, col);
            p.circle_filled(
                pos2(r.right() - if self.hide { 25. } else { 9. }, 111.),
                6.8,
                WHITE,
            );
        }
        let top = 141.;
        let ybottom = h - 115.;
        let header = rect(x, top, rw, 34.);
        p.rect_filled(header, 6, BG);
        txt(&p, x + 13., top + 17., "Nombre", -12., SUB);
        right(&p, x + rw - 15., top + 17., "Capacidad", -12., SUB);
        let list = rect(x, top + 38., rw, ybottom - top - 38.);
        ui.scope_builder(UiBuilder::new().max_rect(list), |ui| {
            ScrollArea::vertical()
                .id_salt("disks")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 4.;
                    let mut group = "";
                    for (i, s) in self.sources.iter().enumerate() {
                        if (self.page == 1 && s.disk) || (self.hide && s.kind == "Partición") {
                            continue;
                        }
                        let section = if s.disk {
                            "DISPOSITIVOS"
                        } else {
                            "IMÁGENES DE DISCO"
                        };
                        if section != group {
                            group = section;
                            let (r, _) = ui.allocate_exact_size(vec2(rw - 2., 35.), Sense::hover());
                            txt(
                                ui.painter(),
                                r.left() + 10.,
                                r.center().y + 2.,
                                group,
                                -10.5,
                                MUTED,
                            )
                        }
                        let (row, resp) =
                            ui.allocate_exact_size(vec2(rw - 3., 65.), Sense::click());
                        let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                        let pp = ui.painter();
                        if resp.clicked() {
                            self.chosen = i;
                            self.message = None
                        }
                        let active = i == self.chosen;
                        if active || resp.hovered() {
                            pp.rect_filled(row, 9, if active { c(0xeaf2ff) } else { BG });
                            if active {
                                border(pp, row, 9, c(0x9abffb))
                            }
                        }
                        let indent = if s.kind == "Partición" { 20. } else { 0. };
                        let cy = row.center().y;
                        let l = row.left() + indent;
                        if indent > 0. {
                            pp.line(
                                vec![pos2(l - 7., cy - 10.), pos2(l - 7., cy), pos2(l + 3., cy)],
                                (1.3, c(0xafbbcb)),
                            );
                        }
                        illustration(
                            pp,
                            pos2(l + 32., cy),
                            if s.disk { 41. } else { 36. },
                            !s.disk,
                        );
                        let label = shortened(pp, &s.name, -14., rw - indent - 164.);
                        txt(
                            pp,
                            l + 63.,
                            cy - 10.,
                            &label,
                            -14.,
                            if active { c(0x174cb4) } else { INK },
                        );
                        let sub = if s.disk {
                            format!(
                                "{}  ·  {}",
                                s.kind,
                                s.path.file_name().unwrap_or_default().to_string_lossy()
                            )
                        } else {
                            s.kind.clone()
                        };
                        txt(
                            pp,
                            l + 63.,
                            cy + 11.,
                            &shortened(pp, &sub, 12.5, rw - indent - 150.),
                            12.5,
                            SUB,
                        );
                        right(pp, row.right() - 13., cy, &size(s.size), 14., INK);
                        resp.on_hover_text(if s.path.as_os_str().is_empty() {
                            "Imagen de ejemplo incluida".into()
                        } else {
                            s.path.display().to_string()
                        });
                    }
                    if self.detect.is_some() {
                        ui.label("Actualizando unidades…");
                    }
                });
        });
        let drop = rect(x, h - 94., rw, 67.);
        let resp = click(ui, drop);
        p.rect_filled(drop, 9, if resp.hovered() { PALE } else { c(0xf8faff) });
        border(&p, drop, 9, c(0xd8e2f0));
        icon(&p, pos2(x + 29., drop.center().y), "drag", 23., BLUE);
        txt(
            &p,
            x + 53.,
            drop.center().y - 10.,
            "Arrastra aquí una imagen de disco",
            -13.,
            INK,
        );
        txt(
            &p,
            x + 53.,
            drop.center().y + 11.,
            "RAW, IMG, DMG, E01, VHD, VHDX o VMDK",
            12.5,
            SUB,
        );
        if resp.clicked() {
            self.open()
        }
        if self.hide && self.sources[self.chosen].kind == "Partición" {
            self.chosen = self.chosen.saturating_sub(1);
            while self.chosen > 0 && self.sources[self.chosen].kind == "Partición" {
                self.chosen -= 1
            }
        }
        let src = self.sources[self.chosen].clone();
        let sample = src.path.as_os_str().is_empty();
        let cx = split + panel / 2.;
        let l = split + 21.;
        let ww = panel - 42.;
        p.rect_filled(rect(split, 78., panel, h - 78.), 0, c(0xf9fbfe));
        line(&p, pos2(split, 78.), pos2(split, h));
        let cy = if h < 700. { 164. } else { 185. };
        illustration(
            &p,
            pos2(cx, cy),
            if h < 700. { 88. } else { 106. },
            !src.disk,
        );
        let base = cy + if h < 700. { 90. } else { 104. };
        mid(&p, cx, base, &shortened(&p, &src.name, -18., ww), -18., INK);
        mid(
            &p,
            cx,
            base + 25.,
            &format!("{}  ·  {}", src.kind, size(src.size)),
            13.5,
            SUB,
        );
        let tag = Rect::from_center_size(pos2(cx, base + 59.), vec2(128., 27.));
        p.rect_filled(tag, 14, c(0xe0f6ee));
        icon(
            &p,
            pos2(cx - 46., tag.center().y),
            "shield",
            16.,
            c(0x087d64),
        );
        mid(
            &p,
            cx + 10.,
            tag.center().y,
            "Solo lectura",
            -12.,
            c(0x087d64),
        );
        line(&p, pos2(l, base + 88.), pos2(end, base + 88.));
        if sessions {
            if self.r.source.is_some()
                && btn(
                    ui,
                    rect(l, base + 109., ww, 39.),
                    "Último análisis",
                    "clock",
                    false,
                )
            {
                self.page = 5
            }
            mid(&p, cx, h - 126., "Abre una sesión guardada", 14., SUB);
            mid(&p, cx, h - 104., "del origen seleccionado.", 14., SUB);
            if btn(
                ui,
                rect(l, h - 75., ww, 47.),
                "Abrir sesión",
                "folder",
                true,
            ) && let Some(path) = rfd::FileDialog::new()
                .add_filter("Sesión", &["rescata"])
                .pick_file()
            {
                match engine::load(&path, &src) {
                    Ok((stamp, items)) => {
                        self.r = Results {
                            source: Some(src),
                            stamp,
                            items,
                            dirty: true,
                            ..Default::default()
                        };
                        self.page = 5;
                        self.recap = "Sesión abierta".into();
                        self.message = None
                    }
                    Err(e) => self.report(e, true),
                }
            }
        } else {
            let y = base + 116.;
            txt(
                &p,
                l,
                y,
                if copy {
                    "Tamaño de bloque"
                } else {
                    "Método de búsqueda"
                },
                -13.,
                INK,
            );
            let selected = if copy {
                size(self.block as u64)
            } else {
                MODES[self.mode].into()
            };
            ui.scope_builder(UiBuilder::new().max_rect(rect(l, y + 16., ww, 38.)), |ui| {
                ui.spacing_mut().interact_size.y = 36.;
                ui.spacing_mut().button_padding = vec2(12., 7.);
                ComboBox::from_id_salt("method")
                    .width(ww)
                    .selected_text(RichText::new(selected).size(14.))
                    .show_ui(ui, |ui| {
                        if copy {
                            for n in [4096, 65536, 524288, 1048576, 4194304, 16777216] {
                                ui.selectable_value(&mut self.block, n, size(n as u64));
                            }
                        } else {
                            for (i, m) in MODES.iter().enumerate() {
                                ui.selectable_value(&mut self.mode, i, *m);
                            }
                        }
                    });
            });
            let details = if copy {
                [
                    "Crea una imagen sin comprimir.",
                    "Elige otro disco como destino.",
                ]
            } else {
                match self.mode {
                    1 => [
                        "Lee nombres y carpetas que aún",
                        "conserva el sistema de archivos.",
                    ],
                    5 => ["Busca versiones antiguas de", "archivos en discos APFS."],
                    4 => [
                        "Reordena fragmentos de MP4.",
                        "Verifica el vídeo recuperado.",
                    ],
                    3 => [
                        "Localiza volúmenes y guárdalos",
                        "como imágenes para analizarlas.",
                    ],
                    2 => [
                        "Reconoce formatos por su contenido",
                        "aunque falte el nombre original.",
                    ],
                    _ => [
                        "Combina el análisis rápido con la",
                        "búsqueda profunda por firmas.",
                    ],
                }
            };
            if copy {
                ui.scope_builder(UiBuilder::new().max_rect(rect(l, y + 60., ww, 62.)), |ui| {
                    ui.checkbox(&mut self.rescue, "Rescate reanudable");
                    if self.rescue {
                        ui.checkbox(&mut self.retry, "Reintentar sectores dañados");
                    } else {
                        ui.label("Detener al primer error.");
                    }
                });
                if self.rescue
                    && btn(
                        ui,
                        rect(l, h - 122., ww, 38.),
                        "Reanudar copia",
                        "clock",
                        false,
                    )
                    && let Some(path) = rfd::FileDialog::new()
                        .set_title("Elige la imagen parcial con su archivo .rescate al lado")
                        .pick_file()
                {
                    self.launch(
                        src.clone(),
                        Work::Rescue(path, self.block, true, self.retry),
                    )
                }
            } else {
                for (j, t) in details.iter().enumerate() {
                    txt(&p, l, y + 75. + j as f32 * 19., t, 13., SUB)
                }
                if h - y > 272. {
                    let note = if sample {
                        "Prueba sin usar tus discos"
                    } else if src.disk {
                        "Requiere permiso de lectura"
                    } else {
                        "Imagen plana"
                    };
                    mid(&p, cx, h - 103., note, 13., SUB)
                }
            }
            if btn(
                ui,
                rect(l, h - 75., ww, 47.),
                if copy {
                    "Crear copia"
                } else {
                    "Buscar archivos"
                },
                if copy { "copy" } else { "search" },
                true,
            ) {
                if copy {
                    if let Some(path) = rfd::FileDialog::new()
                        .set_file_name("Copia.img")
                        .save_file()
                    {
                        self.launch(
                            src,
                            if self.rescue {
                                Work::Rescue(path, self.block, false, self.retry)
                            } else {
                                Work::Copy(path, self.block)
                            },
                        )
                    }
                } else {
                    self.scan()
                }
            }
        }
    }
    fn help(&self, ui: &mut Ui, a: Rect) {
        let p = ui.painter();
        let x = a.left() + 27.;
        for (i,(title,lines)) in [
 ("Antes de empezar",["Deja de usar la unidad si has perdido datos. Guarda lo recuperado en otro disco físico.","Rescate sustituye sectores ilegibles por ceros. Guarda el mapa .rescate junto a la imagen."]),
 ("1. Selecciona un origen",["Abre una imagen plana o un dispositivo con permisos de lectura. Puedes practicar con la tarjeta incluida.","Para conservar el original, crea una copia byte a byte y analiza esa imagen."]),
 ("2. Busca y revisa",["El rápido lee estructuras FAT, exFAT, NTFS, ext, HFS+ y APFS. APFS incluye instantáneas legibles.","El profundo reconoce fotos, documentos, audio, vídeo, archivos comprimidos y bases SQLite."]),
 ("3. Guarda los archivos",["Explora en lista o cuadrícula durante el análisis. Usa las flechas y marca los archivos que quieras guardar.","Los datos fragmentados o sobrescritos pueden faltar o estar incompletos. Comprueba los resultados."]),
 ("Sesiones y privacidad",["Una sesión conserva la lista y las posiciones. Necesitarás el mismo origen para volver a abrirla.","Abre solo sesiones de confianza. El tratamiento de datos se realiza en tu equipo."]),
 ("Rescata 0.5.0",["Software libre bajo la licencia GNU GPL, versión 3 o posterior.","En Discos cifrados puedes consultar las opciones de apertura con tu clave."])
 ].iter().enumerate(){
 let y=110.+i as f32*90.;
 txt(p,x,y,title,-16.,INK);
 for (j,t) in lines.iter().enumerate(){txt(p,x,y+26.+j as f32*20.,t,14.,SUB)}
 }
    }
    fn results(&mut self, ui: &mut Ui, a: Rect) {
        let p = ui.painter().clone();
        let h = a.height();
        let x = a.left() + 22.;
        let end = a.right() - 22.;
        let split = a.right() - (a.width() * 0.32).clamp(260., 325.);
        let w = split - x - 18.;
        let l = split + 18.;
        let ww = end - l;
        let Some(src) = self.r.source.clone() else {
            return;
        };
        txt(&p, x, 31., "Resultados", -23., INK);
        let head = format!(
            "{}   ·   {}",
            src.name,
            if self.recap.is_empty() {
                "Buscando archivos…"
            } else {
                &self.recap
            }
        );
        txt(
            &p,
            x,
            58.,
            &shortened(&p, &head, 14., a.width() - 355.),
            14.,
            SUB,
        );
        if self.job.is_none()
            && !self.r.items.is_empty()
            && btn(
                ui,
                rect(end - 153., 22., 153., 35.),
                "Guardar sesión",
                "save",
                false,
            )
            && let Some(path) = rfd::FileDialog::new()
                .set_file_name("Analisis.rescata")
                .save_file()
        {
            match engine::save(&path, &src, &self.r.stamp, &self.r.items) {
                Ok(()) => self.report("Sesión guardada.", false),
                Err(e) => self.report(e, true),
            }
        }
        let mut view_changed = false;
        for (grid, label, left, width) in [
            (false, "Lista", end - 333., 71.),
            (true, "Cuadrícula", end - 258., 101.),
        ] {
            if btn(
                ui,
                rect(left, 22., width, 35.),
                label,
                "",
                self.r.grid == grid,
            ) && self.r.grid != grid
            {
                self.r.grid = grid;
                view_changed = true;
            }
        }
        line(&p, pos2(a.left(), 81.), pos2(a.right(), 81.));
        let mut reset = false;
        let mut editing = false;
        ui.scope_builder(
            UiBuilder::new().max_rect(rect(x, 97., end - x, 38.)),
            |ui| {
                ui.spacing_mut().interact_size.y = 34.;
                ui.horizontal(|ui| {
                    let width = (a.width() - 607.).max(108.);
                    let response = ui.add_sized(
                        [width, 34.],
                        TextEdit::singleline(&mut self.r.query)
                            .font(FontId::proportional(14.))
                            .margin(vec2(10., 7.))
                            .hint_text("Buscar nombre o extensión"),
                    );
                    self.r.dirty |= response.changed();
                    editing = response.has_focus();
                    ComboBox::from_id_salt("extension")
                        .width(106.)
                        .truncate()
                        .selected_text(if self.r.extension.is_empty() {
                            "Formato".into()
                        } else {
                            format!(".{}", self.r.extension)
                        })
                        .show_ui(ui, |ui| {
                            self.r.dirty |= ui
                                .selectable_value(
                                    &mut self.r.extension,
                                    String::new(),
                                    "Todos los formatos",
                                )
                                .changed();
                            for (ext, count) in &self.r.extensions {
                                if ui
                                    .selectable_label(
                                        self.r.extension == *ext,
                                        format!(".{ext}  ·  {count}"),
                                    )
                                    .clicked()
                                {
                                    self.r.extension.clone_from(ext);
                                    self.r.dirty = true;
                                }
                            }
                        });
                    for (key, field, options) in [
                        (
                            "est",
                            &mut self.r.state,
                            &[
                                "Todos los estados",
                                "Eliminados",
                                "Existentes",
                                "Reconstruidos",
                                "Volúmenes",
                                "Instantáneas",
                                "Históricos",
                            ][..],
                        ),
                        (
                            "tam",
                            &mut self.r.bytes,
                            &[
                                "Cualquier tamaño",
                                "Menos de 1 MiB",
                                "1 a 100 MiB",
                                "100 MiB o más",
                            ][..],
                        ),
                    ] {
                        ComboBox::from_id_salt(key)
                            .width(146.)
                            .selected_text(options[*field])
                            .show_ui(ui, |ui| {
                                for (j, v) in options.iter().enumerate() {
                                    self.r.dirty |= ui.selectable_value(field, j, *v).changed();
                                }
                            });
                    }
                    reset = ui.link("Restablecer").clicked();
                });
            },
        );
        if reset {
            self.r.query.clear();
            self.r.extension.clear();
            self.r.state = 0;
            self.r.bytes = 0;
            self.r.filter = 0;
            self.r.dirty = true;
        }
        self.r.update();
        let mut next_scroll = None;
        let cols = if self.r.grid {
            ((w - 5.) / 126.).floor().max(1.) as usize
        } else {
            1
        };
        let row_height = if self.r.grid { 134. } else { 46. };
        let bottom = h - 82.;
        if view_changed {
            // Preserve the focused item's place in the newly selected layout.
            let height = bottom - 192.;
            let offset = self
                .r
                .focus
                .and_then(|id| self.r.visible.iter().position(|i| *i == id))
                .map_or(0., |idx| {
                    ((idx / cols) as f32 * row_height - (height - row_height) / 2.).max(0.)
                });
            self.r.scroll_y = offset;
            next_scroll = Some(offset);
        }
        if ui.is_enabled() && !editing && !ui.ctx().memory(|m| m.any_popup_open()) {
            let step = ui.input_mut(|input| {
                [
                    (Key::ArrowLeft, -1),
                    (Key::ArrowRight, 1),
                    (Key::ArrowUp, -(cols as isize)),
                    (Key::ArrowDown, cols as isize),
                ]
                .into_iter()
                .find_map(|(key, step)| input.consume_key(Modifiers::NONE, key).then_some(step))
            });
            if let Some(step) = step
                && let Some(id) = self.r.move_focus(step)
            {
                self.r.preview(id);
                if let Some(idx) = self.r.visible.iter().position(|i| *i == id) {
                    let y = (idx / cols) as f32 * row_height;
                    let height = bottom - 192.;
                    if y < self.r.scroll_y {
                        next_scroll = Some(y);
                    } else if y + row_height > self.r.scroll_y + height {
                        next_scroll = Some((y + row_height - height).max(0.));
                    }
                }
            }
        }
        self.r.poll_previews(ui.ctx());
        let hdr = rect(x, 149., w, 35.);
        p.rect_filled(hdr, 6, BG);
        let all = !self.r.visible.is_empty()
            && self.r.visible.iter().all(|i| self.r.selected.contains(i));
        if checkbox(ui, pos2(x + 17., 166.), all) {
            for &i in &self.r.visible {
                if all {
                    self.r.selected.remove(&i);
                } else {
                    self.r.selected.insert(i);
                }
            }
        }
        txt(
            &p,
            x + 39.,
            166.,
            if self.r.grid { "Archivos" } else { "Nombre" },
            -12.,
            SUB,
        );
        if !self.r.grid {
            txt(&p, x + w - 192., 166., "Estado", -12., SUB);
        }
        if click(ui, rect(x + w - 89., 149., 89., 35.)).clicked() {
            self.r.by_size = !self.r.by_size;
            self.r.dirty = true
        }
        right(
            &p,
            x + w - 10.,
            166.,
            if self.r.by_size {
                "Tamaño ↓"
            } else {
                "Tamaño"
            },
            -12.,
            SUB,
        );
        if self.r.visible.is_empty() {
            let y = (bottom + 175.) / 2.;
            icon(&p, pos2(x + w / 2., y - 43.), "search", 34., MUTED);
            mid(
                &p,
                x + w / 2.,
                y,
                if self.job.is_some() {
                    "Buscando archivos…"
                } else {
                    "Sin resultados"
                },
                -16.,
                INK,
            );
            mid(
                &p,
                x + w / 2.,
                y + 26.,
                if self.r.items.is_empty() {
                    "Prueba otro método de búsqueda."
                } else {
                    "Revisa los filtros activos."
                },
                14.,
                SUB,
            )
        }
        let mut focus = None;
        ui.scope_builder(
            UiBuilder::new().max_rect(rect(x, 187., w, bottom - 192.)),
            |ui| {
                ui.spacing_mut().item_spacing.y = 0.;
                let mut scroll = ScrollArea::vertical()
                    .id_salt(("archivos", self.r.grid))
                    .auto_shrink([false, false]);
                if let Some(offset) = next_scroll {
                    scroll = scroll.vertical_scroll_offset(offset);
                }
                let output = scroll.show_rows(
                    ui,
                    row_height,
                    self.r.visible.len().div_ceil(cols),
                    |ui, range| {
                        if self.r.grid {
                            let tile_w = (w - 5.) / cols as f32;
                            for j in range {
                                let (row, _) = ui
                                    .allocate_exact_size(vec2(w - 5., row_height), Sense::hover());
                                for column in 0..cols {
                                    let Some(&i) = self.r.visible.get(j * cols + column) else {
                                        break;
                                    };
                                    if ui.is_enabled() {
                                        self.r.request_thumbnail(ui.ctx(), i);
                                    }
                                    let item = &self.r.items[i];
                                    let card = rect(
                                        row.left() + column as f32 * tile_w + 3.,
                                        row.top() + 3.,
                                        tile_w - 6.,
                                        row_height - 6.,
                                    );
                                    let response = ui
                                        .interact(card, ui.id().with(("tile", i)), Sense::click())
                                        .on_hover_cursor(CursorIcon::PointingHand);
                                    let pp = ui.painter().clone();
                                    pp.rect_filled(
                                        card,
                                        7,
                                        if self.r.focus == Some(i) {
                                            PALE
                                        } else if response.hovered() {
                                            BG
                                        } else {
                                            WHITE
                                        },
                                    );
                                    border(
                                        &pp,
                                        card,
                                        7,
                                        if self.r.focus == Some(i) { BLUE } else { RULE },
                                    );
                                    let thumb = rect(
                                        card.left() + 7.,
                                        card.top() + 6.,
                                        card.width() - 14.,
                                        76.,
                                    );
                                    if let Some(Some(t)) = self.r.thumbs.get(&i) {
                                        let sz = t.size_vec2();
                                        let scale =
                                            (thumb.width() / sz.x).min(thumb.height() / sz.y);
                                        pp.image(
                                            t.id(),
                                            Rect::from_center_size(thumb.center(), sz * scale),
                                            rect(0., 0., 1., 1.),
                                            WHITE,
                                        );
                                    } else {
                                        icon(
                                            &pp,
                                            thumb.center(),
                                            [
                                                "file", "photo", "file", "video", "sound",
                                                "folder", "file",
                                            ][item.group()],
                                            32.,
                                            MUTED,
                                        );
                                    }
                                    if response.clicked() {
                                        focus = Some(i);
                                    }
                                    response.on_hover_text(item.relative());
                                    if checkbox(
                                        ui,
                                        card.left_top() + vec2(15., 15.),
                                        self.r.selected.contains(&i),
                                    ) && !self.r.selected.remove(&i)
                                    {
                                        self.r.selected.insert(i);
                                        focus = Some(i);
                                    }
                                    txt(
                                        &pp,
                                        card.left() + 8.,
                                        card.bottom() - 31.,
                                        &shortened(&pp, &item.name, 12., card.width() - 12.),
                                        12.,
                                        INK,
                                    );
                                    txt(
                                        &pp,
                                        card.left() + 8.,
                                        card.bottom() - 13.,
                                        &shortened(
                                            &pp,
                                            &format!(
                                                "{} · {}",
                                                size(item.len),
                                                STATUS[item.status]
                                            ),
                                            10.5,
                                            card.width() - 12.,
                                        ),
                                        10.5,
                                        SUB,
                                    );
                                }
                            }
                        } else {
                            for j in range {
                                let i = self.r.visible[j];
                                let item = &self.r.items[i];
                                let (row, _) =
                                    ui.allocate_exact_size(vec2(w - 5., 46.), Sense::hover());
                                let click_area =
                                    Rect::from_min_max(row.min + vec2(34., 0.), row.max);
                                let response = ui
                                    .interact(click_area, ui.id().with(("row", i)), Sense::click())
                                    .on_hover_cursor(CursorIcon::PointingHand);
                                let pp = ui.painter().clone();
                                let y = row.center().y;
                                if self.r.focus == Some(i) || response.hovered() {
                                    pp.rect_filled(
                                        row,
                                        6,
                                        if self.r.focus == Some(i) { PALE } else { BG },
                                    );
                                }
                                if response.clicked() {
                                    focus = Some(i)
                                }
                                response.on_hover_text(item.relative());
                                if checkbox(ui, pos2(x + 17., y), self.r.selected.contains(&i))
                                    && !self.r.selected.remove(&i)
                                {
                                    self.r.selected.insert(i);
                                    focus = Some(i)
                                }
                                icon(
                                    &pp,
                                    pos2(x + 49., y),
                                    ["file", "photo", "file", "video", "sound", "folder", "file"]
                                        [item.group()],
                                    19.,
                                    BLUE,
                                );
                                txt(
                                    &pp,
                                    x + 66.,
                                    y,
                                    &shortened(&pp, &item.name, 14., w - 264.),
                                    14.,
                                    INK,
                                );
                                txt(
                                    &pp,
                                    x + w - 192.,
                                    y,
                                    STATUS[item.status],
                                    12.5,
                                    [c(0xb36210), c(0x128068), BLUE, SUB, BLUE, SUB][item.status],
                                );
                                right(&pp, x + w - 13., y, &size(item.len), 13., SUB);
                                line(&pp, row.left_bottom(), row.right_bottom());
                            }
                        }
                    },
                );
                self.r.scroll_y = output.state.offset.y;
            },
        );
        if let Some(i) = focus {
            self.r.preview(i);
            self.r.poll_previews(ui.ctx());
        }
        p.rect_filled(
            rect(split, 148., a.right() - split, bottom - 148.),
            0,
            c(0xf9fbfe),
        );
        line(&p, pos2(split, 148.), pos2(split, bottom));
        let cx = l + ww / 2.;
        txt(&p, l, 167., "Vista previa", -14., INK);
        right(&p, end, 167., "← ↑ ↓ →", 13., SUB);
        let preview = rect(l, 196., ww, (h - 475.).clamp(150., 260.));
        match self.r.preview.as_ref() {
            Some(Preview::Photo(t)) => {
                let sz = t.size_vec2();
                let factor = (ww / sz.x).min(preview.height() / sz.y);
                p.image(
                    t.id(),
                    Rect::from_center_size(preview.center(), sz * factor),
                    rect(0., 0., 1., 1.),
                    WHITE,
                );
            }
            Some(Preview::Text(t)) => {
                let galley = p.layout(t.to_owned(), FontId::monospace(12.), SUB, ww - 8.);
                p.with_clip_rect(preview)
                    .galley(preview.min + vec2(4., 4.), galley, SUB);
            }
            None => {
                icon(&p, pos2(cx, preview.center().y - 10.), "file", 41., MUTED);
                mid(
                    &p,
                    cx,
                    preview.center().y + 38.,
                    if self.r.focus.is_some() {
                        "Cargando vista previa…"
                    } else {
                        "Selecciona un archivo"
                    },
                    14.,
                    SUB,
                )
            }
        }
        if let Some(i) = self.r.focus {
            let item = &self.r.items[i];
            let y = preview.bottom() + 27.;
            txt(&p, l, y, &shortened(&p, &item.name, -15., ww), -15., INK);
            for (j, (t, v)) in [
                ("Estado", STATUS[item.status].into()),
                ("Tamaño", size(item.len)),
                ("Recuperación", self.r.chance.clone()),
            ]
            .iter()
            .enumerate()
            {
                let py = y + 38. + j as f32 * 28.;
                txt(&p, l, py, t, 13., SUB);
                right(&p, end, py, v, 13., INK)
            }
            if item.status != 1 || item.relative() != item.name {
                txt(
                    &p,
                    l,
                    y + 127.,
                    &shortened(
                        &p,
                        &if item.relative() != item.name {
                            item.relative()
                        } else if item.status == 3 {
                            "Guarda la imagen y vuelve a abrirla.".into()
                        } else {
                            "Estimación, no garantía.".into()
                        },
                        12.5,
                        ww,
                    ),
                    12.5,
                    SUB,
                )
            }
        }
        line(&p, pos2(a.left(), bottom), pos2(a.right(), bottom));
        let n = self.r.selected.len();
        let bytes = self
            .r
            .selected
            .iter()
            .map(|&i| self.r.items[i].len)
            .fold(0u64, u64::saturating_add);
        txt(
            &p,
            x,
            h - 50.,
            &format!("{n} seleccionados   ·   {}", size(bytes)),
            -14.,
            INK,
        );
        txt(
            &p,
            x,
            h - 27.,
            "Guarda los archivos en otra unidad física.",
            13.,
            SUB,
        );
        let recover = rect(end - 203., h - 63., 203., 44.);
        if n > 0 && self.job.is_none() {
            if btn(ui, recover, "Recuperar archivos", "save", true)
                && let Some(dir) = rfd::FileDialog::new()
                    .set_title("Elige una carpeta en otra unidad")
                    .pick_folder()
            {
                let items = self
                    .r
                    .items
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| self.r.selected.contains(i))
                    .map(|(_, x)| x.clone())
                    .collect();
                self.launch(src, Work::Recover(dir, items, self.r.stamp.clone()))
            }
        } else {
            p.rect_filled(recover, 8, c(0xdce5f2));
            mid(
                &p,
                recover.center().x,
                recover.center().y,
                "Recuperar archivos",
                -14.,
                SUB,
            )
        }
    }
    fn overlay(&mut self, ui: &mut Ui, a: Rect) {
        let p = ui.painter().clone();
        if let Some(j) = &self.job {
            let r = rect(a.left(), a.bottom() - 84., a.width(), 84.);
            p.rect_filled(r, 0, WHITE);
            line(&p, r.left_top(), r.right_top());
            let x = r.left() + 23.;
            let y = r.top() + 28.;
            let paused = j.state.load(Ordering::Relaxed) == 1;
            let (n, d) = self.progress;
            let ratio = n as f32 / d.max(1) as f32;
            txt(
                &p,
                x,
                y,
                &format!(
                    "{}   ·   {:.0} %   ·   {}",
                    if paused { "En pausa" } else { j.label },
                    ratio * 100.,
                    size(n)
                ),
                -14.,
                INK,
            );
            let w = r.width() - 287.;
            p.rect_filled(rect(x, y + 21., w, 7.), 4, RULE);
            p.rect_filled(rect(x, y + 21., w * ratio, 7.), 4, BLUE);
            if btn(
                ui,
                rect(r.right() - 238., y - 5., 112., 36.),
                if paused { "Continuar" } else { "Pausar" },
                "",
                false,
            ) {
                j.state.store(if paused { 0 } else { 1 }, Ordering::Relaxed)
            }
            if btn(
                ui,
                rect(r.right() - 116., y - 5., 96., 36.),
                "Cancelar",
                "",
                false,
            ) {
                j.state.store(2, Ordering::Relaxed)
            }
        }
        if let Some((msg, bad)) = &self.message {
            let galley = p.layout(
                msg.clone(),
                FontId::proportional(14.),
                WHITE,
                a.width() - 112.,
            );
            let high = galley.size().y + 27.;
            let r = rect(
                a.left() + 22.,
                a.bottom() - 99. - high,
                a.width() - 44.,
                high,
            );
            p.rect_filled(r, 10, if *bad { c(0x903e31) } else { c(0x183951) });
            p.galley(r.min + vec2(15., 13.), galley, WHITE);
            icon(&p, r.right_center() - vec2(22., 0.), "close", 18., WHITE);
            if click(ui, r).clicked() {
                self.message = None
            }
        }
    }
}
fn checkbox(ui: &mut Ui, o: Pos2, on: bool) -> bool {
    let r = Rect::from_center_size(o, vec2(17., 17.));
    let a = ui
        .interact(
            r.expand(4.),
            ui.id().with(("check", o.x.to_bits(), o.y.to_bits())),
            Sense::click(),
        )
        .on_hover_cursor(CursorIcon::PointingHand);
    let p = ui.painter();
    p.rect_filled(r, 4, if on { BLUE } else { WHITE });
    if on {
        icon(p, o, "check", 15., WHITE)
    } else {
        border(p, r, 4, if a.hovered() { BLUE } else { c(0xbdc9d9) })
    }
    a.clicked()
}
impl App {
    fn draw(&mut self, ctx: &Context) {
        self.poll(ctx);
        if let Some(path) = self.bench.poll(ctx, self.job.is_none()) {
            self.add(path);
            self.page = 1
        }
        if self.closed && self.job.is_none() && !self.bench.running() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if self.bench.running() && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.closed = true;
            self.bench.stop()
        }
        if self.job.is_none() && !self.bench.running() {
            let files = ctx.input(|i| i.raw.dropped_files.clone());
            for file in files {
                if let Some(path) = file.path {
                    self.import(path);
                    if self.job.is_some() {
                        break;
                    }
                }
            }
            if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::O)) {
                self.open()
            }
        } else if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.closed = true;
            if let Some(job) = &self.job {
                job.state.store(2, Ordering::Relaxed)
            }
        }
        self.r.update();
        CentralPanel::default()
            .frame(Frame::NONE.fill(WHITE))
            .show(ctx, |ui| {
                let full = ui.max_rect();
                let side = (full.width() * 0.202).clamp(205., 245.);
                let mut a = full;
                a.min.x += side;
                ui.scope_builder(UiBuilder::new().max_rect(full), |ui| {
                    if self
                        .job
                        .as_ref()
                        .is_some_and(|job| self.page != 5 || job.label != "Analizando")
                    {
                        ui.disable()
                    }
                    self.nav(ui, rect(0., 0., side, full.height()));
                    if self.bench.running() && self.page < 6 {
                        ui.disable()
                    }
                    if self.page >= 6 {
                        self.bench
                            .draw(ui, a, self.page, &self.sources, &mut self.chosen)
                    } else if self.page == 5 {
                        self.results(ui, a)
                    } else {
                        self.home(ui, a)
                    }
                });
                if self.bench.running() && self.page < 6 {
                    self.bench.banner(ui, a, &mut self.page)
                } else {
                    self.overlay(ui, a)
                }
            });
    }
}
impl eframe::App for App {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.draw(ctx);
        if let Some(path) = self.shot.as_ref() {
            self.frames += 1;
            ctx.request_repaint();
            if self.frames >= 120 && self.frames.is_multiple_of(30) {
                ctx.send_viewport_cmd(ViewportCommand::Screenshot(Default::default()));
            }
            if let Some(img) = ctx.input(|i| {
                i.events.iter().find_map(|e| {
                    if let egui::Event::Screenshot { image, .. } = e {
                        Some(image.clone())
                    } else {
                        None
                    }
                })
            }) {
                #[cfg(target_os = "macos")]
                if offscreen::CAPTURED.swap(true, Ordering::AcqRel) {
                    return;
                }
                let bytes: Vec<u8> = img.pixels.iter().flat_map(|p| p.to_array()).collect();
                image::save_buffer(
                    path,
                    &bytes,
                    img.width() as u32,
                    img.height() as u32,
                    image::ColorType::Rgba8,
                )
                .expect("No se pudo guardar la captura");
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }
    }
}
#[cfg(test)]
fn test_root() -> &'static std::path::Path {
    // Cargo may store the build output elsewhere on a clean checkout.
    let path = std::path::Path::new("target");
    std::fs::create_dir_all(path).unwrap();
    path
}

#[cfg(test)]
mod ui_tests {
    use super::*;
    fn frame(ctx: &Context, app: &mut App, events: Vec<egui::Event>) {
        let raw = egui::RawInput {
            screen_rect: Some(rect(0., 0., 1160., 740.)),
            events,
            ..Default::default()
        };
        let out = ctx.run(raw, |ctx| app.draw(ctx));
        assert!(!out.shapes.is_empty());
    }
    fn press(ctx: &Context, app: &mut App, x: f32, y: f32) {
        let pos = pos2(x, y);
        frame(ctx, app, vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            frame(
                ctx,
                app,
                vec![egui::Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                }],
            );
        }
        frame(ctx, app, vec![]);
    }
    #[test]
    fn exact_extension_and_counts() {
        let mut r = Results {
            dirty: true,
            extension: "gz".into(),
            items: ["index.gz.txt", "ARCHIVO.GZ", "datos.7z", "otro.gz"]
                .into_iter()
                .enumerate()
                .map(|(i, name)| Item {
                    name: name.into(),
                    pos: 0,
                    len: 10,
                    status: i % 2,
                    record: Default::default(),
                })
                .collect(),
            ..Default::default()
        };
        r.update();
        assert_eq!(r.visible, [1, 3]);
        assert_eq!(r.extensions["gz"], 2);
        assert_eq!(r.extensions["txt"], 1);
        assert_eq!(r.counts[5], 2);
        r.query = "arch".into();
        r.state = 2;
        r.dirty = true;
        r.update();
        assert_eq!(r.visible, [1]);
        assert_eq!(r.extensions.len(), 1);
    }
    #[test]
    fn tools_navigation() {
        let ctx = Context::default();
        setup(&ctx);
        let mut a = App::new(None);
        a.detect = None;
        frame(&ctx, &mut a, vec![]);
        press(&ctx, &mut a, 90., 262.);
        assert_eq!(a.page, 12);
        let tmp = tempfile::tempdir_in(crate::test_root()).unwrap();
        let result = tools::compare::demo(tmp.path(), &tools::Control::default()).unwrap();
        a.bench.test_report(result);
        #[cfg(target_os = "macos")]
        if std::env::var_os("RESCATA_TEST_SHOTS").is_some() {
            offscreen::render(&mut a)
                .save("shots/comparison.png")
                .unwrap();
        }
        for i in 0..6 {
            press(&ctx, &mut a, 90., 364. + 35. * i as f32);
            assert_eq!(a.page, 6 + i);
            #[cfg(target_os = "macos")]
            if std::env::var_os("RESCATA_TEST_SHOTS").is_some() {
                offscreen::render(&mut a)
                    .save(format!("shots/tool{i}.png"))
                    .unwrap();
            }
        }
        press(&ctx, &mut a, 90., 144.);
        assert_eq!(a.page, 0);
    }
    fn key(ctx: &Context, app: &mut App, key: Key) {
        frame(
            ctx,
            app,
            vec![egui::Event::Key {
                key,
                physical_key: Some(key),
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
        );
        frame(
            ctx,
            app,
            vec![egui::Event::Key {
                key,
                physical_key: Some(key),
                pressed: false,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
        );
    }
    #[test]
    fn switching_views_keeps_deep_focus_visible() {
        let ctx = Context::default();
        setup(&ctx);
        let mut a = App::new(None);
        a.detect = None;
        a.page = 5;
        a.r.source = Some(Source::sample());
        a.r.items = (0..150)
            .map(|i| Item {
                name: format!("item-{i}.txt"),
                pos: 0,
                len: 16,
                status: 1,
                record: Default::default(),
            })
            .collect();
        a.r.dirty = true;
        a.r.preview(79);
        a.r.selected.insert(80);
        frame(&ctx, &mut a, vec![]);
        key(&ctx, &mut a, Key::ArrowDown);
        assert_eq!(a.r.focus, Some(80));
        assert!(a.r.scroll_y > 2500.);
        press(&ctx, &mut a, 930., 39.);
        assert!(a.r.grid);
        assert_eq!(a.r.focus, Some(80));
        assert!(a.r.selected.contains(&80));
        let viewport_height = 740. - 82. - 192.;
        let side = (1160_f32 * 0.202).clamp(205., 245.);
        let width = 1160. - side;
        let gallery_width = width - (width * 0.32).clamp(260., 325.) - 40.;
        let cols = ((gallery_width - 5.) / 126.).floor().max(1.) as usize;
        let grid_y = (80 / cols) as f32 * 134.;
        assert!(
            grid_y >= a.r.scroll_y && grid_y + 134. <= a.r.scroll_y + viewport_height,
            "grid offset: {}",
            a.r.scroll_y
        );
        press(&ctx, &mut a, 835., 39.);
        assert!(!a.r.grid);
        assert_eq!(a.r.focus, Some(80));
        assert!(a.r.selected.contains(&80));
        let list_y = 80. * 46.;
        assert!(
            list_y >= a.r.scroll_y && list_y + 46. <= a.r.scroll_y + viewport_height,
            "list offset: {}",
            a.r.scroll_y
        );
    }
    #[test]
    fn browse_during_scan_and_keep_selection() {
        let ctx = Context::default();
        setup(&ctx);
        let mut a = App::new(None);
        a.detect = None;
        let sample = Source::sample();
        let actual = engine::start(sample.clone(), Work::Scan(0));
        let mut items = Vec::new();
        loop {
            match actual.rx.recv_timeout(Duration::from_secs(3)).unwrap() {
                Notice::Found(item) => items.push(item),
                Notice::Done(result) => {
                    result.unwrap();
                    break;
                }
                _ => {}
            }
        }
        // Retain a live scan job while delivering real, already-found sample items.
        let (tx, rx) = mpsc::channel();
        let state = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0));
        a.job = Some(Job {
            converted: None,
            state: state.clone(),
            rx,
            label: "Analizando",
        });
        a.r.source = Some(sample);
        a.page = 5;
        let photos: Vec<_> = items
            .iter()
            .filter(|i| preview::can_thumbnail(i))
            .cloned()
            .collect();
        assert!(photos.len() >= 2);
        for item in &photos {
            tx.send(Notice::Found(item.clone())).unwrap();
        }
        frame(&ctx, &mut a, vec![]);
        assert!(a.job.is_some());
        press(&ctx, &mut a, 365., 210.);
        assert_eq!(a.r.focus, Some(0));
        key(&ctx, &mut a, Key::ArrowRight);
        assert_eq!(a.r.focus, Some(1));
        a.r.selected.insert(1);
        // Change view without discarding focus or recovery selection.
        press(&ctx, &mut a, 930., 39.);
        assert!(a.r.grid);
        assert_eq!(a.r.focus, Some(1));
        assert!(a.r.selected.contains(&1));
        // Grid checkbox and arrow navigation remain independent of recovery selection.
        press(&ctx, &mut a, 276., 205.);
        assert!(a.r.selected.contains(&0));
        press(&ctx, &mut a, 276., 205.);
        assert!(!a.r.selected.contains(&0));
        assert!(a.r.selected.contains(&1));
        // Search field must retain arrow keys for editing rather than changing preview.
        press(&ctx, &mut a, 300., 115.);
        let focused = a.r.focus;
        key(&ctx, &mut a, Key::ArrowRight);
        assert_eq!(a.r.focus, focused);
        press(&ctx, &mut a, 440., 240.);
        // Another result arrives during the scan, including a non-image type.
        tx.send(Notice::Found(
            items.iter().find(|i| i.group() != 1).unwrap().clone(),
        ))
        .unwrap();
        frame(&ctx, &mut a, vec![]);
        assert_eq!(a.r.visible.len(), photos.len() + 1);
        key(&ctx, &mut a, Key::ArrowLeft);
        assert_eq!(a.r.focus, Some(0));
        for _ in 0..100 {
            if a.r.thumbs.get(&0).is_some_and(|x| x.is_some())
                && matches!(a.r.preview, Some(Preview::Photo(_)))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
            frame(&ctx, &mut a, vec![]);
        }
        assert!(a.r.thumbs.get(&0).is_some_and(|x| x.is_some()));
        assert!(matches!(a.r.preview, Some(Preview::Photo(_))));
        assert!(a.job.is_some());
        // Back is blocked, but pause and resume still work.
        press(&ctx, &mut a, 88., 100.);
        assert_eq!(a.page, 5);
        press(&ctx, &mut a, 980., 680.);
        assert_eq!(state.load(Ordering::Relaxed), 1);
        press(&ctx, &mut a, 980., 680.);
        assert_eq!(state.load(Ordering::Relaxed), 0);
        press(&ctx, &mut a, 835., 39.);
        assert!(!a.r.grid);
        assert!(a.r.selected.contains(&1));
        tx.send(Notice::Done(Ok("Análisis terminado".into())))
            .unwrap();
        frame(&ctx, &mut a, vec![]);
        assert!(a.job.is_none());
    }
    #[test]
    fn sample_workflow() {
        let ctx = Context::default();
        setup(&ctx);
        let mut a = App::new(None);
        a.detect = None;
        frame(&ctx, &mut a, vec![]);
        press(&ctx, &mut a, 110., 330.);
        assert_eq!(a.page, 3);
        #[cfg(target_os = "macos")]
        if std::env::var_os("RESCATA_TEST_SHOTS").is_some() {
            offscreen::render(&mut a).save("shots/copy.png").unwrap();
        }
        press(&ctx, &mut a, 110., 143.);
        assert_eq!(a.page, 0);
        press(&ctx, &mut a, 1010., 686.);
        assert_eq!(a.page, 5);
        for _ in 0..250 {
            if a.job.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
            frame(&ctx, &mut a, vec![])
        }
        assert_eq!(a.r.visible.len(), 6);
        press(&ctx, &mut a, 90., 239.);
        assert_eq!(a.r.visible.len(), 4);
        press(&ctx, &mut a, 365., 210.);
        for _ in 0..100 {
            if a.r.preview.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
            frame(&ctx, &mut a, vec![]);
        }
        assert!(matches!(a.r.preview, Some(Preview::Photo(_))));
        #[cfg(target_os = "macos")]
        if std::env::var_os("RESCATA_TEST_SHOTS").is_some() {
            offscreen::render(&mut a)
                .save("shots/resultados.png")
                .unwrap();
        }
        press(&ctx, &mut a, 273., 166.);
        assert_eq!(a.r.selected.len(), 4);
        press(&ctx, &mut a, 273., 210.);
        assert_eq!(a.r.selected.len(), 3);
        press(&ctx, &mut a, 85., 100.);
        assert_eq!(a.page, 0);
        press(&ctx, &mut a, 96., 230.);
        assert_eq!(a.page, 2);
        press(&ctx, &mut a, 1010., 415.);
        assert_eq!(a.page, 5);
        assert_eq!(a.r.selected.len(), 3);
    }
}
