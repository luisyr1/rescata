use super::*;
use crate::tools::{self, Control, Entry, History};
use std::{collections::HashMap, io, time::Instant};

#[cfg(target_os = "macos")]
use crate::tools::volumes::apple;
enum Output {
    Report(tools::compare::Report),
    Other(tools::compare::Report),
    #[cfg(target_os = "macos")]
    Devices(Vec<apple::Locked>),
    #[cfg(target_os = "macos")]
    Mounted(apple::ReadOnly),
    List(Vec<Entry>, bool),
    Message(String),
    Saved(History, String),
    Array(tools::Array),
    Open(PathBuf),
    Recycled(String),
}
type ResultJob = io::Result<Output>;
#[derive(Default)]
struct Listing {
    entries: Vec<Entry>,
    selected: HashSet<usize>,
    query: String,
    dup: bool,
    confirm: bool,
}
#[derive(Default)]
pub struct Bench {
    report: Option<tools::compare::Report>,
    other: Option<tools::compare::Report>,
    members: Vec<Option<PathBuf>>,
    array: Option<tools::Array>,
    level: usize,
    stripe: usize,
    mobile: Listing,
    method: usize,
    #[cfg(target_os = "macos")]
    devices: Vec<apple::Locked>,
    #[cfg(target_os = "macos")]
    selected: usize,
    #[cfg(target_os = "macos")]
    mounted: Option<apple::ReadOnly>,
    encrypted: Option<PathBuf>,
    secret: zeroize::Zeroizing<String>,
    recovery: bool,
    clean: Listing,
    folder: usize,
    monitor: Option<Source>,
    health: Vec<String>,
    checked: Option<Instant>,
    root: Option<PathBuf>,
    dest: Option<PathBuf>,
    history: History,
    watch: bool,
    last: Option<Instant>,
    rx: Option<mpsc::Receiver<ResultJob>>,
    ctl: Control,
    owner: usize,
    label: String,
    messages: HashMap<usize, (String, bool)>,
}
const RAID: [&str; 4] = [
    "RAID 0 · Bandas",
    "RAID 1 · Espejo",
    "RAID 5 · Paridad",
    "JBOD · Concatenar",
];
const FOLDERS: [&str; 5] = ["DCIM", "Pictures", "Download", "Documents", "Movies"];
fn button(ui: &mut Ui, label: &str, primary: bool) -> bool {
    let b = Button::new(
        RichText::new(label)
            .size(14.)
            .color(if primary { WHITE } else { INK }),
    )
    .corner_radius(7)
    .min_size(vec2(0., 35.))
    .fill(if primary { BLUE } else { WHITE })
    .stroke(Stroke::new(1f32, if primary { BLUE } else { RULE }));
    ui.add(b)
        .on_hover_cursor(CursorIcon::PointingHand)
        .clicked()
}
fn note(ui: &mut Ui, s: impl Into<String>) {
    ui.label(RichText::new(s.into()).size(14.).color(SUB));
}
fn choose_folder(title: &str) -> Option<PathBuf> {
    rfd::FileDialog::new().set_title(title).pick_folder()
}
impl Bench {
    fn run(
        &mut self,
        owner: usize,
        label: &str,
        f: impl FnOnce(Control) -> ResultJob + Send + 'static,
    ) {
        if self.rx.is_some() {
            return;
        }
        self.owner = owner;
        self.label = label.into();
        self.messages.remove(&owner);
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.ctl = Control::default();
        let control = self.ctl.clone();
        std::thread::spawn(move || {
            let _ = tx.send(f(control));
        });
    }
    fn backup(&mut self) {
        if let (Some(a), Some(b)) = (self.root.clone(), self.dest.clone()) {
            let history = self.history.clone();
            self.last = Some(Instant::now());
            self.run(9, "Guardando cambios", move |ctl| {
                tools::protect(&a, &b, history, &ctl).map(|(h, s)| Output::Saved(h, s))
            })
        }
    }
    fn refresh(&mut self) {
        if let Some(s) = self.monitor.clone() {
            self.checked = Some(Instant::now());
            self.run(8, "Consultando SMART", move |_| {
                tools::smart(&s.path).map(Output::Message)
            })
        }
    }
    pub fn poll(&mut self, ctx: &Context, allow: bool) -> Option<PathBuf> {
        if let Some(rx) = &self.rx {
            ctx.request_repaint_after(Duration::from_millis(100));
            let result = match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(_) => Err(io::Error::other("Se interrumpió la tarea.")),
                Ok(r) => r,
            };
            self.rx = None;
            let (msg, bad) = match result {
                Err(e) => {
                    if self.owner == 9 {
                        self.watch = false
                    }
                    (e.to_string(), true)
                }
                Ok(Output::List(entries, dup)) => {
                    let count = entries.len();
                    let bytes = entries.iter().map(|e| e.bytes).sum::<u64>();
                    let list = Listing {
                        entries,
                        dup,
                        ..Default::default()
                    };
                    if self.owner == 7 {
                        self.mobile = list
                    } else {
                        self.clean = list
                    }
                    (format!("{count} archivos   ·   {}", size(bytes)), false)
                }
                #[cfg(target_os = "macos")]
                Ok(Output::Devices(list)) => {
                    self.selected = 0;
                    self.devices = list;
                    ("Selecciona el volumen que quieres abrir.".into(), false)
                }
                #[cfg(target_os = "macos")]
                Ok(Output::Mounted(session)) => {
                    self.mounted = Some(session);
                    ("Volumen abierto en solo lectura.".into(), false)
                }
                Ok(Output::Other(r)) => {
                    let text = format!("Segunda carpeta · {}", r.summary());
                    self.other = Some(r);
                    (text, false)
                }
                Ok(Output::Report(r)) => {
                    let text = r.summary();
                    self.report = Some(r);
                    (text, false)
                }
                Ok(Output::Message(s)) => (s, false),
                Ok(Output::Recycled(s)) => {
                    self.clean = Listing::default();
                    (s, false)
                }
                Ok(Output::Saved(h, s)) => {
                    self.history = h;
                    (s, false)
                }
                Ok(Output::Array(plan)) => {
                    self.members = plan.paths.clone();
                    self.level = plan.mode;
                    self.stripe = plan.chunk / 1024;
                    self.array = Some(plan);
                    (
                        "Orden y zonas de datos verificados en las cabeceras MD 1.2.".into(),
                        false,
                    )
                }
                Ok(Output::Open(path)) => return Some(path),
            };
            if self.owner == 8 {
                self.health.insert(0, msg.clone());
                self.health.truncate(20)
            }
            self.messages.insert(self.owner, (msg, bad));
        }
        if self.watch || self.monitor.is_some() {
            ctx.request_repaint_after(Duration::from_secs(2))
        }
        if allow && self.rx.is_none() {
            if self.watch && self.last.is_none_or(|t| t.elapsed().as_secs() >= 300) {
                self.backup()
            } else if self.monitor.is_some()
                && self.checked.is_none_or(|t| t.elapsed().as_secs() >= 60)
            {
                self.refresh()
            }
        }
        None
    }
    pub fn banner(&self, ui: &mut Ui, a: Rect, page: &mut usize) {
        let r = rect(a.left() + 18., a.bottom() - 78., a.width() - 36., 58.);
        let p = ui.painter().clone();
        p.rect_filled(r, 9, INK);
        txt(&p, r.left() + 20., r.center().y, &self.label, 14., WHITE);
        if btn(
            ui,
            rect(r.right() - 137., r.top() + 10., 122., 38.),
            "Ver progreso",
            "",
            false,
        ) {
            *page = self.owner
        }
    }
    pub fn running(&self) -> bool {
        self.rx.is_some()
    }
    pub fn stop(&mut self) {
        self.watch = false;
        self.monitor = None;
        self.ctl.cancel.store(true, Ordering::Relaxed)
    }
    pub fn draw(
        &mut self,
        ui: &mut Ui,
        a: Rect,
        page: usize,
        sources: &[Source],
        chosen: &mut usize,
    ) {
        let titles = [
            "Reconstruir RAID",
            "Recuperación móvil",
            "Salud del disco",
            "Protección de carpetas",
            "Limpieza y duplicados",
            "Discos cifrados",
            "Verificar archivos",
        ];
        let descriptions = [
            "Combina imágenes planas en el orden del conjunto original. Se creará una imagen nueva para analizar.",
            "Abre una copia local o conecta un único teléfono por USB y autoriza el acceso desde el dispositivo.",
            "Consulta el diagnóstico del dispositivo mediante smartctl. La lectura se actualiza cada minuto mientras Rescata esté abierta.",
            "Conserva las versiones de los archivos nuevos o modificados en otra carpeta. La protección funciona mientras Rescata esté abierta.",
            "Revisa los archivos por tamaño o encuentra copias idénticas. Solo los archivos que confirmes irán a la papelera.",
            "Usa tu propia clave. BitLocker funciona con imágenes de partición, FileVault con volúmenes de macOS y LUKS con imágenes en Linux.",
            "Comprueba si los archivos recuperados tienen el mismo contenido que los originales, aunque sus nombres hayan cambiado.",
        ];
        let x = a.left() + 27.;
        let w = a.width() - 54.;
        let p = ui.painter().clone();
        txt(&p, x, 39., titles[page - 6], -23., INK);
        line(&p, pos2(a.left(), 77.), pos2(a.right(), 77.));
        ui.scope_builder(
            UiBuilder::new().max_rect(rect(x, 99., w, a.height() - 120.)),
            |ui| {
                ui.spacing_mut().item_spacing = vec2(9., 10.);
                ui.spacing_mut().button_padding = vec2(14., 8.);
                ui.spacing_mut().interact_size.y = 30.;
                note(ui, descriptions[page - 6]);
                ui.add_space(6.);
                if self.rx.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        let n = self.ctl.count.load(Ordering::Relaxed);
                        let t = self.ctl.total.load(Ordering::Relaxed);
                        let extra = if t > 0 {
                            format!(" · {} de {}", size(n), size(t))
                        } else if n > 0 {
                            format!(" · {n} elementos")
                        } else {
                            String::new()
                        };
                        ui.label(format!("{}{extra}", self.label));
                        if !matches!(self.owner, 8)
                            && !self.label.starts_with("Importando")
                            && button(ui, "Cancelar", false)
                        {
                            self.ctl.cancel.store(true, Ordering::Relaxed)
                        }
                    });
                }
                if let Some((msg, bad)) = self.messages.get(&page) {
                    let r = ui.label(
                        RichText::new(shortened(&p, msg, 14., w))
                            .size(14.)
                            .color(if *bad { c(0xb44536) } else { c(0x107460) }),
                    );
                    r.on_hover_text(msg);
                }
                ui.add_enabled_ui(self.rx.is_none(), |ui| match page {
                    6 => self.raid_view(ui),
                    7 => self.mobile_view(ui),
                    8 => self.smart_view(ui, sources, chosen),
                    9 => self.backup_view(ui),
                    11 => self.unlock_view(ui),
                    12 => self.verify_view(ui),
                    _ => self.cleanup_view(ui),
                });
            },
        );
    }
    fn raid_view(&mut self, ui: &mut Ui) {
        if let Some(plan) = &self.array {
            ui.horizontal(|ui| {
                ui.strong(format!(
                    "Linux MD 1.2   ·   {}   ·   {} posiciones",
                    RAID[plan.mode],
                    plan.paths.len()
                ));
                if plan.mode != 1 {
                    ui.label(format!("{} KiB", plan.chunk / 1024));
                }
            });
            ui.horizontal(|ui| {
                if button(ui, "Crear y abrir imagen", true)
                    && let Some(dest) = rfd::FileDialog::new()
                        .set_file_name("Conjunto.img")
                        .save_file()
                {
                    let a = self.array.clone().unwrap();
                    self.run(6, "Reconstruyendo", move |ctl| {
                        tools::assemble(&a.paths, a.mode, a.chunk, &dest, &ctl, Some(&a))?;
                        Ok(Output::Open(dest))
                    })
                }
                if button(ui, "Nuevo conjunto", false) {
                    self.members.clear();
                    self.array = None;
                    self.messages.remove(&6);
                }
            });
        } else {
            ui.horizontal(|ui| {
                ComboBox::from_id_salt("array")
                    .width(187.)
                    .selected_text(RAID[self.level])
                    .show_ui(ui, |ui| {
                        for (i, s) in RAID.iter().enumerate() {
                            ui.selectable_value(&mut self.level, i, *s);
                        }
                    });
                if matches!(self.level, 0 | 2) {
                    if self.stripe == 0 {
                        self.stripe = 64
                    }
                    ComboBox::from_id_salt("stripe")
                        .width(142.)
                        .selected_text(format!("Banda · {} KiB", self.stripe))
                        .show_ui(ui, |ui| {
                            for v in [4, 8, 16, 32, 64, 128, 256, 512, 1024] {
                                ui.selectable_value(&mut self.stripe, v, format!("{v} KiB"));
                            }
                        });
                }
            });
            note(
                ui,
                [
                    "Alterna bloques entre miembros del mismo tamaño. Se necesitan todos.",
                    "Extrae la primera réplica disponible, sin mezclar versiones.",
                    "Paridad izquierda simétrica, sin cabeceras. Admite un miembro ausente. Usa al menos tres posiciones.",
                    "Une cada miembro completo con el siguiente. Admite tamaños diferentes.",
                ][self.level],
            );
            ui.horizontal(|ui| {
                if button(ui, "Añadir imágenes", false)
                    && let Some(paths) = rfd::FileDialog::new().pick_files()
                {
                    for p in paths {
                        if !self.members.contains(&Some(p.clone())) {
                            self.members.push(Some(p))
                        }
                    }
                }
                if button(ui, "Detectar MD 1.2", false) {
                    let paths = self.members.clone();
                    self.run(6, "Comprobando cabeceras", move |_| {
                        Ok(Output::Array(tools::detect(&paths)?))
                    })
                }
                if matches!(self.level, 1 | 2)
                    && !self.members.contains(&None)
                    && button(ui, "Añadir ausente", false)
                {
                    self.members.push(None)
                }
                if self.members.len() >= 2
                    && button(ui, "Crear y abrir imagen", true)
                    && let Some(dest) = rfd::FileDialog::new()
                        .set_file_name("Conjunto.img")
                        .save_file()
                {
                    let paths = self.members.clone();
                    let mode = self.level;
                    let chunk = self.stripe.max(4) * 1024;
                    self.run(6, "Reconstruyendo", move |ctl| {
                        tools::raid(&paths, mode, chunk, &dest, &ctl)?;
                        Ok(Output::Open(dest))
                    })
                }
            });
        }
        ui.separator();
        if self.members.is_empty() {
            note(
                ui,
                "Añade los miembros y usa las flechas para ordenarlos. Guarda la imagen en un disco independiente.",
            )
        }
        let mut action = None;
        ScrollArea::vertical().id_salt("members").show(ui, |ui| {
            for (i, m) in self.members.iter().enumerate() {
                ui.horizontal(|ui| {
                    let title = m
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or("Miembro ausente".into());
                    ui.label(format!("{:02}", i + 1));
                    ui.add_sized(
                        [ui.available_width() - 140., 34.],
                        Label::new(title).truncate(),
                    );
                    if self.array.is_some() {
                        return;
                    }
                    if ui.button("↑").clicked() && i > 0 {
                        action = Some((i, i - 1))
                    }
                    if ui.button("↓").clicked() && i + 1 < self.members.len() {
                        action = Some((i, i + 1))
                    }
                    if ui.button("Quitar").clicked() {
                        action = Some((i, i))
                    }
                });
            }
        });
        if let Some((i, j)) = action {
            if i == j {
                self.members.remove(i);
            } else {
                self.members.swap(i, j)
            }
        }
    }
    fn smart_view(&mut self, ui: &mut Ui, sources: &[Source], chosen: &mut usize) {
        let devices: Vec<_> = sources
            .iter()
            .enumerate()
            .filter(|(_, s)| s.disk && s.kind != "Partición")
            .collect();
        if devices.is_empty() {
            note(
                ui,
                "No se detectan dispositivos. Conecta un disco y actualiza la lista en Dispositivos.",
            );
            return;
        }
        if !devices.iter().any(|(i, _)| i == chosen) {
            *chosen = devices[0].0
        }
        ui.horizontal(|ui| {
            ComboBox::from_id_salt("health")
                .width(245.)
                .selected_text(shortened(ui.painter(), &sources[*chosen].name, 14., 210.))
                .show_ui(ui, |ui| {
                    for (i, s) in devices {
                        ui.selectable_value(
                            chosen,
                            i,
                            format!("{} · {}", s.name, s.path.display()),
                        );
                    }
                });
            if button(ui, "Monitorizar", true) {
                self.monitor = Some(sources[*chosen].clone());
                self.health.clear();
                self.refresh()
            }
            if self.monitor.is_some() && button(ui, "Detener", false) {
                self.monitor = None
            }
        });
        if let Some(d) = &self.monitor {
            note(
                ui,
                format!("Monitorizando {} · {}", d.name, d.path.display()),
            )
        }
        ui.separator();
        note(ui, "Lecturas recientes · primero la más nueva");
        ScrollArea::vertical()
            .id_salt("health_list")
            .show(ui, |ui| {
                for row in &self.health {
                    ui.label(row);
                }
            });
    }
    fn backup_view(&mut self, ui: &mut Ui) {
        for (i, title) in ["Carpeta que proteger", "Destino de las versiones"]
            .iter()
            .enumerate()
        {
            ui.horizontal(|ui| {
                if button(ui, title, false)
                    && let Some(p) = choose_folder(title)
                {
                    if i == 0 {
                        self.root = Some(p)
                    } else {
                        self.dest = Some(p)
                    }
                    self.watch = false;
                    self.history.clear();
                    self.messages.remove(&9);
                }
                let folder = if i == 0 { &self.root } else { &self.dest };
                ui.add(
                    Label::new(
                        folder
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or("Sin seleccionar".into()),
                    )
                    .truncate(),
                );
            });
        }
        ui.separator();
        note(
            ui,
            "Elige otro disco como destino. La primera copia es completa y las siguientes contienen solo los cambios. Cada versión se puede abrir como una carpeta normal.",
        );
        if self.root.is_some() && self.dest.is_some() {
            ui.horizontal(|ui| {
                if button(ui, "Guardar ahora", false) {
                    self.backup()
                }
                if self.watch {
                    if button(ui, "Detener protección", false) {
                        self.watch = false
                    }
                } else if button(ui, "Proteger cada 5 minutos", true) {
                    self.watch = true;
                    self.backup()
                }
            });
            if self.watch {
                note(ui, "Protección activa. Al salir se detiene el seguimiento.")
            }
        }
    }
    pub fn clear_key(&mut self) {
        self.secret = Default::default()
    }
    #[cfg(target_os = "macos")]
    fn mac_volume(&mut self, ui: &mut Ui) {
        if let Some(session) = &mut self.mounted {
            ui.label(format!("Abierto en {}", session.root.display()));
            note(
                ui,
                "Los archivos exportados se guardarán sin cifrar en la carpeta que elijas. Bloquea el volumen al terminar.",
            );
            if button(ui, "Bloquear volumen", false) {
                match session.close() {
                    Ok(()) => {
                        self.mounted = None;
                        self.devices.clear();
                        self.messages
                            .insert(11, ("Volumen bloqueado.".into(), false));
                    }
                    Err(e) => {
                        self.messages.insert(11, (e.to_string(), true));
                    }
                }
                return;
            }
            if button(ui, "Exportar una carpeta", true)
                && let Some(src) = rfd::FileDialog::new()
                    .set_directory(&session.root)
                    .pick_folder()
                && let Some(dest) = choose_folder("Guardar en otro disco")
            {
                let root = session.folder(&src, &dest);
                self.run(11, "Copiando archivos", move |ctl| {
                    let root = root?;
                    if dest.canonicalize()?.starts_with(&root) {
                        return Err(io::Error::other("Elige otro destino."));
                    }
                    let files = tools::walk(&root, &ctl)?;
                    let bytes = files
                        .iter()
                        .try_fold(0u64, |sum, e| sum.checked_add(e.bytes))
                        .ok_or_else(|| io::Error::other("Tamaño no válido."))?;
                    crate::media::check_space(&dest, bytes)?;
                    Ok(Output::Message(tools::export(&files, &dest, &ctl)?))
                })
            }
            return;
        }
        note(
            ui,
            "Conecta una unidad APFS bloqueada. macOS la abrirá en solo lectura para copiar archivos accesibles.",
        );
        if button(ui, "Buscar volúmenes bloqueados", false) {
            self.clear_key();
            self.devices.clear();
            self.run(11, "Consultando APFS", |_| {
                Ok(Output::Devices(apple::locked()?))
            })
        }
        if self.devices.is_empty() {
            return;
        }
        ComboBox::from_id_salt("volumes")
            .selected_text(&self.devices[self.selected].title)
            .show_ui(ui, |ui| {
                for (i, v) in self.devices.iter().enumerate() {
                    if ui
                        .selectable_value(&mut self.selected, i, &v.title)
                        .changed()
                    {
                        self.secret = Default::default()
                    }
                }
            });
        ui.add_sized(
            [ui.available_width().min(500.), 38.],
            TextEdit::singleline(&mut *self.secret)
                .password(true)
                .hint_text("Contraseña del volumen"),
        );
        if !self.secret.is_empty() && button(ui, "Abrir en solo lectura", true) {
            let v = self.devices[self.selected].clone();
            let pass = std::mem::take(&mut self.secret);
            self.run(11, "Abriendo APFS", move |ctl| {
                let s = apple::open(v, pass)?;
                ctl.check()?;
                Ok(Output::Mounted(s))
            })
        }
    }
    fn unlock_view(&mut self, ui: &mut Ui) {
        #[cfg(target_os = "macos")]
        if self.mounted.is_some() {
            self.mac_volume(ui);
            return;
        }
        let old = self.method;
        ui.horizontal(|ui| {
            for (i, label) in ["BitLocker", "FileVault", "LUKS"].iter().enumerate() {
                let color = if self.method == i { WHITE } else { INK };
                ui.selectable_value(
                    &mut self.method,
                    i,
                    RichText::new(*label).color(color).size(14.),
                );
            }
        });
        if old != self.method {
            self.clear_key();
            self.recovery = false;
            self.encrypted = None;
            self.messages.remove(&11);
        }
        if self.method == 1 {
            #[cfg(target_os = "macos")]
            self.mac_volume(ui);
            #[cfg(not(target_os = "macos"))]
            note(ui, "FileVault requiere macOS para abrir la unidad.");
            return;
        }
        if self.method == 2 {
            #[cfg(not(target_os = "linux"))]
            {
                note(ui, "La apertura LUKS requiere Linux con cryptsetup.");
                return;
            }
            #[cfg(target_os = "linux")]
            note(
                ui,
                "Selecciona una imagen LUKS 1 o 2. Se necesita cryptsetup y permiso para crear un volumen de solo lectura.",
            );
        }
        if self.method == 0 {
            note(
                ui,
                "Elige una imagen de partición BitLocker y tu contraseña o clave de recuperación.",
            );
        }

        ui.horizontal(|ui| {
            if button(ui, "Elegir imagen", false)
                && let Some(path) = rfd::FileDialog::new().pick_file()
            {
                self.clear_key();
                self.encrypted = Some(path);
                self.messages.remove(&11);
            }
            ui.add(
                Label::new(
                    self.encrypted
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or("Sin imagen seleccionada".into()),
                )
                .truncate(),
            );
        });
        ui.separator();
        if self.method == 0 {
            ui.horizontal(|ui| {
                if ui
                    .radio_value(&mut self.recovery, false, "Contraseña")
                    .changed()
                    || ui
                        .radio_value(&mut self.recovery, true, "Clave de recuperación")
                        .changed()
                {
                    self.clear_key()
                }
            });
        }
        ui.add_sized(
            [ui.available_width().min(530.), 38.],
            TextEdit::singleline(&mut *self.secret)
                .password(true)
                .hint_text(if self.recovery {
                    "48 cifras en 8 grupos"
                } else {
                    "Contraseña"
                }),
        );
        ui.add_space(6.);
        ui.colored_label(c(0x964325),"La imagen de destino quedará sin cifrar. Guárdala en una unidad protegida con suficiente espacio.");
        ui.add_enabled_ui(self.encrypted.is_some() && !self.secret.is_empty(), |ui| {
            if button(ui, "Guardar copia sin cifrar y abrir", true)
                && let Some(out) = rfd::FileDialog::new()
                    .set_file_name("Volumen.img")
                    .save_file()
            {
                let src = self.encrypted.clone().unwrap();
                let key = std::mem::take(&mut self.secret);
                #[cfg(target_os = "linux")]
                let luks = self.method == 2;
                let recovery = self.recovery;
                self.run(11, "Abriendo volumen", move |ctl| {
                    #[cfg(target_os = "linux")]
                    if luks {
                        tools::volumes::luks(&src, &out, key, &ctl)?;
                        return Ok(Output::Open(out));
                    }
                    tools::unlock(&src, &out, key, recovery, &ctl)?;
                    Ok(Output::Open(out))
                })
            }
        });
    }
    fn mobile_view(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if button(ui, "Copia local de iPhone", true)
                && let Some(dir) = choose_folder("Copia sin cifrar con Manifest.db")
            {
                self.run(7, "Leyendo copia", move |ctl| {
                    Ok(Output::List(tools::iphone(&dir, &ctl)?, false))
                })
            }
            if button(ui, "Copia USB de iPhone", false)
                && let Some(dest) = choose_folder("Guardar una copia completa del iPhone en")
            {
                self.run(7, "Copiando el iPhone", move |ctl| {
                    Ok(Output::List(tools::backup_phone(&dest, &ctl)?, false))
                })
            }
            if button(ui, "Carpeta de Android", false)
                && let Some(dir) = choose_folder("Carpeta montada o copia local")
            {
                self.run(7, "Leyendo carpeta", move |ctl| {
                    Ok(Output::List(tools::walk(&dir, &ctl)?, false))
                })
            }
        });
        ui.horizontal(|ui| {
            ui.label("Android por USB");
            ComboBox::from_id_salt("usb")
                .selected_text(FOLDERS[self.folder])
                .show_ui(ui, |ui| {
                    for (i, s) in FOLDERS.iter().enumerate() {
                        ui.selectable_value(&mut self.folder, i, *s);
                    }
                });
            if button(ui, "Importar con ADB", false)
                && let Some(dest) = choose_folder("Guardar la carpeta compartida en")
            {
                let source = FOLDERS[self.folder];
                self.run(7, "Importando desde Android", move |ctl| {
                    let local = tools::pull_android(&dest, source)?;
                    Ok(Output::List(tools::walk(&local, &ctl)?, false))
                })
            }
        });
        note(
            ui,
            "La copia USB de iPhone requiere libimobiledevice y guarda una copia completa. Solo se leen copias sin cifrar. ADB importa la carpeta elegida. No se leen bloques borrados del teléfono.",
        );
        if !self.mobile.entries.is_empty() {
            ui.horizontal_wrapped(|ui| {
                for (i, label) in tools::mobile::TYPES.iter().enumerate() {
                    if tools::mobile::available(&self.mobile.entries, i)
                        && button(ui, &format!("Exportar {label}"), false)
                        && let Some(out) = rfd::FileDialog::new()
                            .set_title("Datos personales sin cifrar · elige un destino protegido")
                            .set_file_name(format!("{label}.json"))
                            .save_file()
                    {
                        let entries = self.mobile.entries.clone();
                        self.run(7, "Exportando registros", move |ctl| {
                            Ok(Output::Message(tools::mobile::records(
                                &entries, i, &out, &ctl,
                            )?))
                        })
                    }
                }
            });
        }
        self.list(ui, true)
    }
    #[cfg(test)]
    pub fn test_report(&mut self, report: tools::compare::Report) {
        self.messages.insert(12, (report.summary(), false));
        self.report = Some(report);
    }
    fn verify_view(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            if button(ui, "Probar recuperación", true)
                && let Some(dest) =
                    choose_folder("Guardar la prueba en una carpeta nueva dentro de")
            {
                self.report = None;
                self.other = None;
                self.run(12, "Probando la recuperación", move |ctl| {
                    Ok(Output::Report(tools::compare::demo(&dest, &ctl)?))
                })
            }
            if button(ui, "Comparar carpetas", false)
                && let Some(a) = choose_folder("Elige los archivos originales")
                && let Some(b) = choose_folder("Elige los archivos recuperados")
            {
                self.report = None;
                self.other = None;
                self.run(12, "Comparando archivos", move |ctl| {
                    Ok(Output::Report(tools::compare::compare(&a, &b, &ctl)?))
                })
            }
            if let Some(report) = &self.report
                && button(ui, "Añadir resultado", false)
                && let Some(b) =
                    choose_folder("Elige la segunda recuperación de los mismos originales")
            {
                let a = report.expected.clone();
                let reference = report.inventory.clone();
                self.other = None;
                self.run(12, "Comparando archivos", move |ctl| {
                    let second = tools::compare::compare(&a, &b, &ctl)?;
                    if reference != second.inventory {
                        return Err(io::Error::other(
                            "Los originales han cambiado. Repite la comparación.",
                        ));
                    }
                    Ok(Output::Other(second))
                })
            }
            if let Some(report) = &self.report
                && button(ui, "Guardar informe", false)
                && let Some(path) = rfd::FileDialog::new()
                    .set_file_name("Comparacion.json")
                    .save_file()
            {
                let result = match report.save_both(&path, self.other.as_ref()) {
                    Ok(()) => (format!("Informe guardado · {}", report.summary()), false),
                    Err(e) => (e.to_string(), true),
                };
                self.messages.insert(12, result);
            }
        });
        note(
            ui,
            "La prueba crea cuatro imágenes con siete archivos borrados y comprueba su recuperación. Puedes analizar las mismas imágenes en otra app y comparar su carpeta de resultados con Originales.",
        );
        if let Some(r) = &self.report {
            ui.separator();
            if let Some(other) = &self.other {
                ui.strong(format!(
                    "A   {} íntegros de {}     ·     B   {} íntegros de {}",
                    r.matches.len(),
                    r.matches.len() + r.missing.len(),
                    other.matches.len(),
                    other.matches.len() + other.missing.len()
                ));
                ui.add(
                    Label::new(format!("Carpeta B    {}", other.recovered.display())).truncate(),
                )
                .on_hover_text(other.recovered.display().to_string());
            }
            ui.add(Label::new(format!("Originales    {}", r.expected.display())).truncate())
                .on_hover_text(r.expected.display().to_string());
            ui.add(Label::new(format!("Recuperados    {}", r.recovered.display())).truncate())
                .on_hover_text(r.recovered.display().to_string());
            ui.separator();
            if let Some(other) = &self.other {
                ScrollArea::vertical().id_salt("second").show_rows(
                    ui,
                    30.,
                    r.matches.len() + r.missing.len(),
                    |ui, range| {
                        for i in range {
                            let (name, a) = if i < r.matches.len() {
                                (&r.matches[i].0, true)
                            } else {
                                (&r.missing[i - r.matches.len()], false)
                            };
                            let b = other.matches.binary_search_by(|(p, _)| p.cmp(name)).is_ok();
                            ui.horizontal(|ui| {
                                for (label, ok) in [("A", a), ("B", b)] {
                                    let (description, color) = if ok {
                                        ("Íntegro", c(0x107460))
                                    } else {
                                        ("Sin coincidencia", c(0xb44536))
                                    };
                                    ui.add_sized(
                                        [137., 24.],
                                        Label::new(
                                            RichText::new(format!("{label} · {description}"))
                                                .color(color),
                                        ),
                                    );
                                }
                                ui.add(Label::new(name).truncate()).on_hover_text(name);
                            });
                        }
                    },
                );
                return;
            }
            ScrollArea::vertical().id_salt("comparison").show_rows(
                ui,
                30.,
                r.matches.len() + r.missing.len() + r.extras.len(),
                |ui, range| {
                    for i in range {
                        let (status, color, name) = if i < r.missing.len() {
                            ("Sin coincidencia", c(0xb44536), r.missing[i].clone())
                        } else if i < r.missing.len() + r.matches.len() {
                            let (a, b) = &r.matches[i - r.missing.len()];
                            ("Íntegro", c(0x107460), format!("{a}   ·   {b}"))
                        } else {
                            (
                                "Adicional",
                                SUB,
                                r.extras[i - r.missing.len() - r.matches.len()].clone(),
                            )
                        };
                        ui.horizontal(|ui| {
                            ui.add_sized(
                                [120., 24.],
                                Label::new(RichText::new(status).color(color)),
                            );
                            ui.add(Label::new(&name).truncate()).on_hover_text(name);
                        });
                    }
                },
            );
        }
    }
    fn cleanup_view(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            for (i, s) in ["Ver por tamaño", "Buscar duplicados"].iter().enumerate() {
                if button(ui, s, i == 1)
                    && let Some(dir) = choose_folder("Carpeta que revisar")
                {
                    self.clean = Listing::default();
                    self.run(10, "Revisando archivos", move |ctl| {
                        let files = tools::walk(&dir, &ctl)?;
                        Ok(Output::List(
                            if i == 1 {
                                tools::duplicates(files, &ctl)?
                            } else {
                                files
                            },
                            i == 1,
                        ))
                    })
                }
            }
        });
        note(
            ui,
            "Los duplicados se comparan byte a byte. Conserva al menos un archivo de cada grupo.",
        );
        self.list(ui, false)
    }
    fn list(&mut self, ui: &mut Ui, mobile: bool) {
        let view = if mobile {
            &mut self.mobile
        } else {
            &mut self.clean
        };
        if view.entries.is_empty() {
            return;
        }
        ui.separator();
        let mut job = None;
        if view.confirm {
            ui.colored_label(
                c(0x964325),
                "Revisa la selección. Solo estos archivos se moverán a la papelera.",
            );
        } else {
            ui.horizontal(|ui| {
                ui.add_sized(
                    [190., 32.],
                    TextEdit::singleline(&mut view.query).hint_text("Buscar en la ruta"),
                );
                if view.dup && button(ui, "Marcar copias", false) {
                    view.selected.clear();
                    let mut groups = HashSet::new();
                    for (i, e) in view.entries.iter().enumerate() {
                        if !groups.insert(e.group)
                            && e.rel.to_lowercase().contains(&view.query.to_lowercase())
                        {
                            view.selected.insert(i);
                        }
                    }
                    view.confirm = false;
                }
                if mobile && button(ui, "Marcar visibles", false) {
                    for (i, e) in view.entries.iter().enumerate() {
                        if e.rel.to_lowercase().contains(&view.query.to_lowercase()) {
                            view.selected.insert(i);
                        }
                    }
                }
                if button(ui, "Desmarcar", false) {
                    view.selected.clear();
                    view.confirm = false
                }
            });
        }
        if !view.selected.is_empty() {
            ui.horizontal(|ui| {
                let bytes = view
                    .selected
                    .iter()
                    .map(|&i| view.entries[i].bytes)
                    .sum::<u64>();
                ui.label(format!(
                    "{} marcados · {}",
                    view.selected.len(),
                    size(bytes)
                ));
                if view.confirm {
                    ui.add_space(50.);
                    if button(ui, "Cancelar", false) {
                        view.confirm = false;
                        return;
                    }
                }
                if !mobile && !view.confirm {
                    if button(ui, "Mover a la papelera", false) {
                        view.confirm = true
                    }
                } else if button(
                    ui,
                    if mobile {
                        "Guardar selección"
                    } else {
                        "Confirmar papelera"
                    },
                    true,
                ) {
                    let dest = if mobile {
                        choose_folder("Guardar archivos en")
                    } else {
                        None
                    };
                    if !mobile || dest.is_some() {
                        let mut keep = HashMap::new();
                        let mut files = vec![];
                        for (i, e) in view.entries.iter().enumerate() {
                            if view.selected.contains(&i) {
                                files.push(e.clone())
                            } else if view.dup {
                                keep.entry(e.group).or_insert_with(|| e.clone());
                            }
                        }
                        job = Some((files, keep, dest));
                        view.confirm = false
                    }
                }
            });
        }
        let q = view.query.to_lowercase();
        let visible: Vec<_> = view
            .entries
            .iter()
            .enumerate()
            .filter(|(i, e)| {
                if view.confirm {
                    view.selected.contains(i)
                } else {
                    q.is_empty() || e.rel.to_lowercase().contains(&q)
                }
            })
            .collect();
        ScrollArea::vertical().id_salt(("list", mobile)).show_rows(
            ui,
            33.,
            visible.len(),
            |ui, range| {
                for j in range {
                    let (i, e) = visible[j];
                    ui.horizontal(|ui| {
                        let mut checked = view.selected.contains(&i);
                        if ui
                            .add_enabled(!view.confirm, Checkbox::new(&mut checked, ""))
                            .changed()
                        {
                            if checked {
                                view.selected.insert(i);
                            } else {
                                view.selected.remove(&i);
                            }
                            view.confirm = false
                        }
                        if view.dup {
                            ui.label(RichText::new(format!("#{}", e.group)).color(BLUE));
                        }
                        ui.add_sized(
                            [ui.available_width() - 100., 30.],
                            Label::new(&e.rel).truncate(),
                        )
                        .on_hover_text(e.file.display().to_string());
                        ui.label(size(e.bytes));
                    });
                }
            },
        );
        if let Some((files, keep, dest)) = job {
            if let Some(dest) = dest {
                self.run(7, "Guardando", move |ctl| {
                    tools::export(&files, &dest, &ctl).map(Output::Message)
                })
            } else {
                self.run(10, "Moviendo a la papelera", move |ctl| {
                    tools::recycle(&files, &keep, &ctl).map(Output::Recycled)
                })
            }
        }
    }
}
