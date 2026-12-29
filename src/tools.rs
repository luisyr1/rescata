use crate::engine::target;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::SystemTime,
};

#[derive(Clone, Default)]
pub struct Control {
    pub cancel: Arc<AtomicBool>,
    pub count: Arc<AtomicU64>,
    pub total: Arc<AtomicU64>,
}
impl Control {
    pub fn check(&self) -> io::Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            Err(error("Operación cancelada."))
        } else {
            Ok(())
        }
    }
    fn tick(&self, n: u64) {
        self.count.fetch_add(n, Ordering::Relaxed);
    }
}
fn error(s: impl ToString) -> io::Error {
    io::Error::other(s.to_string())
}
#[derive(Clone, Debug)]
pub struct Entry {
    pub rel: String,
    pub bytes: u64,
    pub file: PathBuf,
    pub group: usize,
    pub modified: Option<SystemTime>,
}
fn entry(path: PathBuf, rel: String) -> io::Result<Entry> {
    let m = path.symlink_metadata()?;
    if !m.is_file() || path.canonicalize()? != path {
        return Err(error("Se ha omitido un enlace o un archivo especial."));
    }
    Ok(Entry {
        file: path,
        rel,
        bytes: m.len(),
        group: 0,
        modified: m.modified().ok(),
    })
}
impl Entry {
    fn verify(&self) -> io::Result<()> {
        let e = entry(self.file.clone(), String::new())?;
        if e.bytes != self.bytes || e.modified != self.modified {
            return Err(error("El contenido ha cambiado. Repite el análisis."));
        }
        Ok(())
    }
}
pub fn walk(root: &Path, ctl: &Control) -> io::Result<Vec<Entry>> {
    let root = root.canonicalize()?;
    let mut dirs = vec![root.clone()];
    let mut files = vec![];
    while let Some(dir) = dirs.pop() {
        ctl.check()?;
        for child in fs::read_dir(dir)? {
            ctl.check()?;
            let child = child?;
            let ty = child.file_type()?;
            let p = child.path();
            if ty.is_symlink() || p.canonicalize()? != p {
                continue;
            }
            if ty.is_dir() {
                dirs.push(p)
            } else if ty.is_file() {
                let rel = p
                    .strip_prefix(&root)
                    .map_err(error)?
                    .to_string_lossy()
                    .replace('\\', "/");
                files.push(entry(p, rel)?);
                ctl.tick(1);
            }
            if dirs.len() + files.len() > 200000 {
                return Err(error("Más de 200 000 elementos. Elige una subcarpeta."));
            }
        }
    }
    files.sort_by_key(|e| std::cmp::Reverse(e.bytes));
    Ok(files)
}
fn sample(e: &Entry) -> io::Result<u32> {
    const N: usize = 512000;
    let mut f = File::open(&e.file)?;
    let mut b = vec![0; N];
    let mut crc = crc32fast::Hasher::new();
    if e.bytes >= 3 * N as u64 {
        for off in [0, e.bytes / 2 - 256000, e.bytes - 512000] {
            f.seek(SeekFrom::Start(off))?;
            f.read_exact(&mut b)?;
            crc.update(&b)
        }
    } else {
        loop {
            let n = f.read(&mut b)?;
            if n == 0 {
                break;
            }
            crc.update(&b[..n])
        }
    }
    Ok(crc.finalize())
}
fn equal(a: &Path, b: &Path, ctl: &Control) -> io::Result<bool> {
    let mut a = File::open(a)?;
    let mut b = File::open(b)?;
    let mut x = vec![0; 262144];
    let mut y = vec![0; 262144];
    loop {
        ctl.check()?;
        let n = a.read(&mut x)?;
        if n == 0 {
            return Ok(b.read(&mut y)? == 0);
        }
        b.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
    }
}
pub fn duplicates(files: Vec<Entry>, ctl: &Control) -> io::Result<Vec<Entry>> {
    let mut sizes = BTreeMap::<u64, Vec<Entry>>::new();
    for f in files {
        if f.bytes > 0 {
            sizes.entry(f.bytes).or_default().push(f)
        }
    }
    let mut output = vec![];
    let mut id = 0;
    for group in sizes.into_values().rev().filter(|v| v.len() > 1) {
        let mut buckets = HashMap::<u32, Vec<Vec<Entry>>>::new();
        for file in group {
            ctl.check()?;
            let bucket = buckets.entry(sample(&file)?).or_default();
            let mut which = None;
            for (i, v) in bucket.iter().enumerate() {
                if equal(&v[0].file, &file.file, ctl)? {
                    which = Some(i);
                    break;
                }
            }
            if let Some(i) = which {
                bucket[i].push(file)
            } else {
                bucket.push(vec![file])
            }
        }
        for mut set in buckets.into_values().flatten().filter(|v| v.len() > 1) {
            id += 1;
            set.sort_by(|x, y| x.rel.cmp(&y.rel));
            for mut e in set {
                e.group = id;
                output.push(e)
            }
        }
    }
    Ok(output)
}
pub fn recycle(
    selected: &[Entry],
    keep: &HashMap<usize, Entry>,
    ctl: &Control,
) -> io::Result<String> {
    for e in selected {
        ctl.check()?;
        e.verify()?;
        if e.group != 0 {
            let original = keep
                .get(&e.group)
                .ok_or_else(|| error("Conserva una copia de cada grupo."))?;
            original.verify()?;
            if !equal(&original.file, &e.file, ctl)? {
                return Err(error("Los archivos ya no coinciden."));
            }
        }
    }
    for e in selected {
        ctl.check()?;
        e.verify()?;
        trash::delete(&e.file).map_err(error)?;
        ctl.tick(1)
    }
    Ok(format!(
        "{} archivos movidos a la papelera.",
        selected.len()
    ))
}
pub fn export(files: &[Entry], dest: &Path, ctl: &Control) -> io::Result<String> {
    let mut b = vec![0; 524288];
    for e in files {
        ctl.check()?;
        e.verify()?;
        let out = target(dest, &e.rel)?;
        let mut from = File::open(&e.file)?;
        let mut tmp = tempfile::NamedTempFile::new_in(out.parent().unwrap())?;
        let mut written = 0;
        loop {
            ctl.check()?;
            let got = from.read(&mut b)?;
            if got == 0 {
                break;
            }
            tmp.write_all(&b[..got])?;
            written += got as u64
        }
        e.verify()?;
        if written != e.bytes {
            return Err(error("El archivo cambió durante la copia."));
        }
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(out).map_err(error)?;
        ctl.tick(1);
    }
    Ok(format!(
        "{} archivos guardados en {}",
        files.len(),
        dest.display()
    ))
}
pub type History = HashMap<PathBuf, (u64, Option<SystemTime>, PathBuf)>;
pub fn protect(
    src: &Path,
    dest: &Path,
    mut history: History,
    ctl: &Control,
) -> io::Result<(History, String)> {
    let src = src.canonicalize()?;
    let dest = dest.canonicalize()?;
    if src.starts_with(&dest) || dest.starts_with(&src) {
        return Err(error("Selecciona dos carpetas independientes."));
    }
    let files = walk(&src, ctl)?;
    let mut changed = vec![];
    for e in files {
        let key = history.get(&e.file);
        if key.is_some_and(|(len, date, copy)| {
            *date == e.modified && *len == e.bytes && copy.is_file()
        }) && equal(&e.file, &key.unwrap().2, ctl)?
        {
            continue;
        }
        changed.push(e);
    }
    if changed.is_empty() {
        return Ok((history, "Protección al día. Sin cambios.".into()));
    }
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let version = tempfile::Builder::new()
        .prefix(&format!("Rescata-{now}-"))
        .tempdir_in(&dest)?;
    // A fresh version must never alias two distinct names after sanitization.
    let mut names = std::collections::HashSet::new();
    for e in &changed {
        let p = target(version.path(), &e.rel)?;
        if !names.insert(p.to_string_lossy().to_lowercase()) {
            return Err(error(
                "Hay nombres que coinciden en el destino. Usa otra carpeta.",
            ));
        }
        history.insert(e.file.clone(), (e.bytes, e.modified, p));
    }
    let msg = export(&changed, version.path(), ctl)?;
    let _ = version.keep();
    Ok((history, msg))
}
pub fn iphone(folder: &Path, ctl: &Control) -> io::Result<Vec<Entry>> {
    let root = folder.canonicalize()?;
    let db = root.join("Manifest.db");
    if !db.is_file() || db.canonicalize()? != db {
        return Err(error(
            "Elige la carpeta de la copia local que contiene Manifest.db.",
        ));
    }
    let conn = readonly_db(&db)?;
    let mut stmt = conn
        .prepare("SELECT fileID, domain, relativePath FROM Files WHERE flags=1 LIMIT 200001")
        .map_err(|_| error("Copia cifrada o no compatible. Elige una copia local sin cifrar."))?;
    let mut rows = stmt.query([]).map_err(error)?;
    let mut list = vec![];
    while let Some(row) = rows.next().map_err(error)? {
        ctl.check()?;
        let id: String = row.get(0).map_err(error)?;
        if id.len() != 40 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }
        let path = root.join(&id[..2]).join(&id);
        let path = if path.is_file() { path } else { root.join(&id) };
        let dom: String = row.get(1).map_err(error)?;
        let name: String = row.get(2).map_err(error)?;
        let rel = format!("{dom}/{name}");
        if rel.split('/').any(|p| matches!(p, "" | "." | "..")) || rel.contains(['\\', ':']) {
            continue;
        }
        if let Ok(e) = entry(path, rel) {
            list.push(e);
            ctl.tick(1)
        }
        if list.len() > 200000 {
            return Err(error("La copia es demasiado grande para esta versión."));
        }
    }
    Ok(list)
}
fn executable(name: &str) -> PathBuf {
    let mut dirs: Vec<_> = [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/usr/sbin",
        "/usr/bin",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    if let Some(root) = std::env::var_os("ANDROID_HOME") {
        dirs.push(PathBuf::from(root).join("platform-tools"))
    }
    if let Some(root) = std::env::var_os("ProgramFiles") {
        dirs.push(PathBuf::from(root).join("smartmontools/bin"))
    }
    if let Some(paths) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&paths))
    }
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    dirs.into_iter()
        .filter(|d| d.is_absolute())
        .map(|d| d.join(&file))
        .find(|p| p.is_file())
        .unwrap_or_default()
}
pub fn pull_android(dest: &Path, folder: &str) -> io::Result<PathBuf> {
    if !matches!(
        folder,
        "DCIM" | "Pictures" | "Download" | "Documents" | "Movies"
    ) {
        return Err(error("Carpeta no válida."));
    }
    let adb = executable("adb");
    if !adb.is_file() {
        return Err(error(
            "Falta ADB. Puedes elegir una copia local o instalar Android Platform Tools.",
        ));
    }
    let temp = tempfile::Builder::new()
        .prefix("Android-")
        .tempdir_in(dest)?;
    let result = Command::new(adb)
        .arg("pull")
        .arg(format!("/sdcard/{folder}"))
        .arg(temp.path())
        .output()?;
    if !result.status.success() {
        return Err(error(format!(
            "Comprueba la conexión y autoriza el móvil. {}",
            String::from_utf8_lossy(&result.stderr)
                .chars()
                .take(140)
                .collect::<String>()
        )));
    }
    Ok(temp.keep())
}
pub fn smart(device: &Path) -> io::Result<String> {
    let bin = executable("smartctl");
    if !bin.is_file() {
        return Err(error(
            "Instala smartmontools para consultar el estado SMART.",
        ));
    }
    let disk = device.to_string_lossy();
    let node = disk
        .strip_prefix(r"\\.\PhysicalDrive")
        .map(|n| format!("/dev/pd{n}"))
        .unwrap_or_else(|| disk.to_string());
    let output = Command::new(bin).args(["-a", "-j", &node]).output()?;
    let v: Value = serde_json::from_slice(&output.stdout).map_err(error)?;
    health(&v)
}
fn health(v: &Value) -> io::Result<String> {
    let status = v.pointer("/smart_status/passed").and_then(Value::as_bool);
    let temp = v.pointer("/temperature/current").and_then(Value::as_i64);
    let hours = v.pointer("/power_on_time/hours").and_then(Value::as_i64);
    if status.is_none() && temp.is_none() && hours.is_none() {
        return Err(error(
            "Sin lectura SMART. Comprueba los permisos y la compatibilidad del dispositivo.",
        ));
    }
    let mut parts = vec![match status {
        Some(true) => "SMART sin alertas".to_string(),
        Some(false) => "Alerta SMART · guarda una copia".into(),
        _ => "Estado no disponible".into(),
    }];
    if let Some(t) = temp {
        parts.push(format!("{t} °C"))
    }
    if let Some(t) = hours {
        parts.push(format!("{t} h encendido"))
    }
    if let Some(t) = v
        .pointer("/nvme_smart_health_information_log/media_errors")
        .and_then(Value::as_u64)
    {
        parts.push(format!("{t} errores de medio"))
    }
    Ok(parts.join("   ·   "))
}

#[path = "arrays.rs"]
mod arrays;
pub use arrays::{Array, detect};
pub fn raid(
    paths: &[Option<PathBuf>],
    mode: usize,
    chunk: usize,
    out: &Path,
    ctl: &Control,
) -> io::Result<()> {
    assemble(paths, mode, chunk, out, ctl, None)
}
pub fn assemble(
    paths: &[Option<PathBuf>],
    mode: usize,
    chunk: usize,
    out: &Path,
    ctl: &Control,
    plan: Option<&Array>,
) -> io::Result<()> {
    if let Some(plan) = plan
        && (&detect(paths)? != plan
            || plan.paths != paths
            || plan.mode != mode
            || plan.chunk != chunk)
    {
        return Err(error(
            "La configuración ha cambiado. Vuelve a detectar los miembros.",
        ));
    }
    let n = paths.len();
    let missing = paths.iter().filter(|p| p.is_none()).count();
    if !(2..=32).contains(&n)
        || mode > 3
        || !(4096..=1048576).contains(&chunk)
        || !chunk.is_power_of_two()
        || match mode {
            1 => missing >= n,
            2 => n < 3 || missing > 1,
            _ => missing > 0,
        }
    {
        return Err(error(
            "Revisa el número de miembros y la posición del disco ausente.",
        ));
    }
    let mut files = vec![];
    let mut lengths = vec![];
    for p in paths {
        if let Some(p) = p {
            let mut f = File::open(p)?;
            let m = f.metadata()?;
            if !m.is_file() || m.len() == 0 {
                return Err(error("Elige imágenes planas no vacías."));
            }
            let (offset, len) = plan
                .and_then(|a| a.spans[files.len()])
                .unwrap_or((0, m.len()));
            f.seek(SeekFrom::Start(offset))?;
            lengths.push(len);
            files.push(Some(f.take(len)))
        } else {
            files.push(None)
        }
    }
    let len = lengths[0];
    if mode != 3 && lengths.iter().any(|&v| v != len) {
        return Err(error("Los miembros deben tener el mismo tamaño."));
    }
    if matches!(mode, 0 | 2) && !len.is_multiple_of(chunk as u64) {
        return Err(error(
            "La banda no divide el tamaño del miembro. Revisa la geometría.",
        ));
    }
    let total = match mode {
        1 => len,
        2 => len.saturating_mul(n as u64 - 1),
        _ => lengths.iter().sum(),
    };
    crate::media::check_space(
        out.parent().ok_or_else(|| error("Destino no válido."))?,
        total,
    )?;
    ctl.total.store(total, Ordering::Relaxed);
    let mut tmp =
        tempfile::NamedTempFile::new_in(out.parent().ok_or_else(|| error("Destino no válido."))?)?;
    if matches!(mode, 1 | 3) {
        let mut b = vec![0; 1048576];
        for f in files.iter_mut().flatten() {
            loop {
                ctl.check()?;
                let got = f.read(&mut b)?;
                if got == 0 {
                    break;
                }
                tmp.write_all(&b[..got])?;
                ctl.tick(got as u64)
            }
            if mode == 1 {
                break;
            }
        }
    } else {
        let mut buffers = vec![vec![0; chunk]; n];
        for row in 0..len / chunk as u64 {
            ctl.check()?;
            for (file, b) in files.iter_mut().zip(&mut buffers) {
                if let Some(f) = file {
                    f.read_exact(b)?
                } else {
                    b.fill(0)
                }
            }
            let parity = n - 1 - row as usize % n;
            if let Some(lost) = files.iter().position(Option::is_none) {
                let mut value = std::mem::take(&mut buffers[lost]);
                for buf in &buffers {
                    for (dest, b) in value.iter_mut().zip(buf) {
                        *dest ^= *b
                    }
                }
                buffers[lost] = value;
            }
            for i in 0..if mode == 0 { n } else { n - 1 } {
                let disk = if mode == 0 { i } else { (parity + 1 + i) % n };
                tmp.write_all(&buffers[disk])?;
                ctl.tick(chunk as u64)
            }
        }
    }
    if tmp.as_file().metadata()?.len() != total {
        return Err(error("Tamaño final inesperado."));
    }
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(out).map_err(error)?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir_in(crate::test_root()).unwrap()
    }
    #[test]
    fn raid_layouts() {
        let d = tmp();
        let ctl = Control::default();
        let mut members = vec![];
        for (i, (a, b)) in [(5u8, 14u8), (7, 6), (2, 8)].into_iter().enumerate() {
            let p = d.path().join(i.to_string());
            fs::write(&p, [[a; 4096], [b; 4096]].concat()).unwrap();
            members.push(Some(p))
        }
        for (mode, order) in [
            (0, vec![5, 7, 2, 14, 6, 8]),
            (1, vec![5, 14]),
            (2, vec![5, 7, 8, 14]),
            (3, vec![5, 14, 7, 6, 2, 8]),
        ] {
            let out = d.path().join(format!("r{mode}"));
            raid(&members, mode, 4096, &out, &ctl).unwrap();
            let expected: Vec<u8> = order.iter().flat_map(|&v| [v; 4096]).collect();
            assert_eq!(fs::read(&out).unwrap(), expected);
            if mode == 2 {
                for i in 0..3 {
                    let mut broken = members.clone();
                    broken[i] = None;
                    let p = d.path().join(format!("lost{i}"));
                    raid(&broken, 2, 4096, &p, &ctl).unwrap();
                    assert_eq!(fs::read(p).unwrap(), expected)
                }
            }
        }
    }
    #[test]
    fn duplicate_sampling_is_not_enough() {
        let d = tmp();
        let ctl = Control::default();
        let mut b = vec![1u8; 2_400_000];
        for name in ["a", "b"] {
            fs::write(d.path().join(name), &b).unwrap()
        }
        b[612000] = 2;
        fs::write(d.path().join("c"), b).unwrap();
        let v = duplicates(walk(d.path(), &ctl).unwrap(), &ctl).unwrap();
        assert_eq!(v.len(), 2);
        assert!(recycle(&v, &HashMap::new(), &ctl).is_err());
        assert!(d.path().join("a").exists());
    }
    #[test]
    fn versions_and_safe_paths() {
        let src = tmp();
        let dst = tmp();
        let ctl = Control::default();
        let file = src.path().join("a.txt");
        fs::write(&file, b"old").unwrap();
        let (h, _) = protect(src.path(), dst.path(), History::new(), &ctl).unwrap();
        let old = h.values().next().unwrap().2.clone();
        let (h, _) = protect(src.path(), dst.path(), h, &ctl).unwrap();
        assert_eq!(fs::read_dir(dst.path()).unwrap().count(), 1);
        fs::write(&file, b"new").unwrap();
        let (h, _) = protect(src.path(), dst.path(), h, &ctl).unwrap();
        assert_eq!(fs::read(old).unwrap(), b"old");
        assert_eq!(fs::read(&h.values().next().unwrap().2).unwrap(), b"new");
        assert!(target(dst.path(), "../attack").is_err());
        assert!(protect(src.path(), src.path(), h, &ctl).is_err());
    }
    #[test]
    fn ios_backup() {
        let src = tmp();
        let dst = tmp();
        let ctl = Control::default();
        let db = rusqlite::Connection::open(src.path().join("Manifest.db")).unwrap();
        let id = "a".repeat(40);
        db.execute_batch(
            "CREATE TABLE Files(fileID TEXT,domain TEXT,relativePath TEXT,flags INTEGER);",
        )
        .unwrap();
        db.execute(
            "INSERT INTO Files VALUES(?1,'Fotos','Viaje/foto.jpg',1)",
            [&id],
        )
        .unwrap();
        drop(db);
        fs::create_dir(src.path().join("aa")).unwrap();
        fs::write(src.path().join("aa").join(id), b"imagen").unwrap();
        let entries = iphone(src.path(), &ctl).unwrap();
        assert_eq!(entries.len(), 1);
        export(&entries, dst.path(), &ctl).unwrap();
        assert_eq!(
            fs::read(dst.path().join("Fotos/Viaje/foto.jpg")).unwrap(),
            b"imagen"
        );
    }
    #[test]
    fn smart_status() {
        assert!(
            health(
                &serde_json::json!({"smart_status":{"passed":false},"temperature":{"current":58}})
            )
            .unwrap()
            .contains("Alerta")
        );
        assert!(health(&Value::Null).is_err())
    }
}

fn single_phone(ids: &str) -> io::Result<&str> {
    let mut list = ids.lines().map(str::trim).filter(|s| !s.is_empty());
    let id = list
        .next()
        .ok_or_else(|| error("Conecta y autoriza el iPhone por USB."))?;
    if list.next().is_some()
        || !(16..=64).contains(&id.len())
        || !id.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-')
    {
        return Err(error("Conecta un único iPhone autorizado."));
    }
    Ok(id)
}
pub fn backup_phone(dest: &Path, ctl: &Control) -> io::Result<Vec<Entry>> {
    use std::process::Stdio;
    let exe = executable("idevicebackup2");
    let list = executable("idevice_id");
    if !exe.is_file() || !list.is_file() {
        return Err(error(
            "Instala las herramientas de libimobiledevice para crear copias USB.",
        ));
    }
    let output = Command::new(list).arg("-l").output()?;
    if !output.status.success() {
        return Err(error("No se pudo consultar la conexión USB."));
    }
    let ids = String::from_utf8_lossy(&output.stdout);
    let id = single_phone(&ids)?;
    let dir = tempfile::Builder::new()
        .prefix("Rescata-iPhone-")
        .tempdir_in(dest)?;
    ctl.check()?;
    let mut child = Command::new(exe)
        .args(["-u", id, "backup", "--full"])
        .arg(dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                return Err(error(
                    "No se completó la copia. Revisa la confianza, el desbloqueo y el espacio disponible.",
                ));
            }
            break;
        }
        if let Err(e) = ctl.check() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let root = dir.keep().canonicalize()?;
    let folder = root.join(id);
    if !folder.is_dir() || folder.canonicalize()? != folder {
        return Err(error("No se encontró el índice en la nueva copia."));
    }
    iphone(&folder, ctl)
        .map_err(|e| error(format!("Copia conservada en {}. {e}", folder.display())))
}

pub fn unlock(
    src: &Path,
    out: &Path,
    secret: zeroize::Zeroizing<String>,
    recovery: bool,
    ctl: &Control,
) -> io::Result<()> {
    use inodex::{
        bitlocker::{BitLocker, Credential},
        image::DiskImage,
    };
    let source = crate::media::Source::image(src.to_path_buf())?;
    if secret.is_empty() || out.try_exists()? {
        return Err(error("Indica tu clave y un archivo de destino nuevo."));
    }
    let mut image = source.open()?;
    let boot = image.bytes::<512>(0)?;
    if !(boot[0] == 0xeb && &boot[3..11] == b"-FVE-FS-" || &boot[3..11] == b"MSWIN4.1") {
        return Err(error("Selecciona la imagen de una partición BitLocker."));
    }
    ctl.check()?;
    let key = if recovery {
        Credential::RecoveryPassword(secret.trim())
    } else {
        Credential::Password(&secret)
    };
    let mut vol = BitLocker::open(&mut image, key).map_err(|_| {
        error("No se pudo abrir la imagen. Revisa la clave y la compatibilidad del volumen.")
    })?;
    drop(secret);
    let total = vol.len();
    if total == 0 || total > source.size {
        return Err(error("Tamaño del volumen no válido."));
    }
    crate::media::check_space(
        out.parent().ok_or_else(|| error("Destino no válido."))?,
        total,
    )?;
    ctl.total.store(total, Ordering::Relaxed);
    let mut tmp =
        tempfile::NamedTempFile::new_in(out.parent().ok_or_else(|| error("Destino no válido."))?)?;
    let mut buf = zeroize::Zeroizing::new(vec![0; 1048576]);
    let mut at = 0;
    while at < total {
        ctl.check()?;
        let n = (total - at).min(buf.len() as u64) as usize;
        vol.read_exact_at(at, &mut buf[..n])
            .map_err(|_| error("Error de lectura del volumen."))?;
        tmp.write_all(&buf[..n])?;
        ctl.tick(n as u64);
        at += n as u64;
    }
    ctl.check()?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(out).map_err(error)?;
    Ok(())
}
#[cfg(test)]
mod access_tests {
    use super::*;
    #[test]
    fn phone_selection() {
        let id = "00000000-0000000011111111";
        assert_eq!(single_phone(id).unwrap(), id);
        assert!(single_phone(&format!("{id}\n{id}")).is_err());
        assert!(single_phone("../exampleexample").is_err());
        assert!(single_phone("").is_err());
    }
    #[test]
    fn reject_invalid_volume() {
        let d = tempfile::tempdir_in(crate::test_root()).unwrap();
        let src = d.path().join("input");
        let out = d.path().join("output");
        for signature in [false, true] {
            let mut data = [0; 4096];
            if signature {
                data[0] = 0xeb;
                data[3..11].copy_from_slice(b"-FVE-FS-")
            }
            fs::write(&src, data).unwrap();
            assert!(
                unlock(
                    &src,
                    &out,
                    zeroize::Zeroizing::new("test".into()),
                    false,
                    &Control::default()
                )
                .is_err()
            );
            assert!(!out.exists());
            assert_eq!(fs::read(&src).unwrap(), data);
        }
    }
}
#[path = "compare.rs"]
pub mod compare;
#[path = "volumes.rs"]
pub mod volumes;

#[path = "mobile.rs"]
pub mod mobile;
fn readonly_db(db: &Path) -> io::Result<rusqlite::Connection> {
    use rusqlite::{Connection, OpenFlags};
    let uri = format!(
        "file:{}?immutable=1",
        db.to_string_lossy()
            .trim_start_matches(r"\\?\")
            .replace('\\', "/")
            .replace('%', "%25")
            .replace('?', "%3f")
            .replace('#', "%23")
    );
    let conn = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(error)?;
    conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")
        .map_err(error)?;
    Ok(conn)
}
