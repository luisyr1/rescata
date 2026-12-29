use super::*;
use crate::{
    engine::{self, Event, Item, Work},
    media::Source,
};
use sha2::{Digest, Sha256};
#[derive(serde::Serialize)]
pub struct Report {
    #[serde(skip)]
    pub inventory: Vec<(String, [u8; 32])>,
    pub expected: PathBuf,
    pub recovered: PathBuf,
    pub matches: Vec<(String, String)>,
    pub missing: Vec<String>,
    pub extras: Vec<String>,
}
impl Report {
    pub fn summary(&self) -> String {
        format!(
            "{} de {} íntegros   ·   {} sin coincidencia   ·   {} adicionales",
            self.matches.len(),
            self.matches.len() + self.missing.len(),
            self.missing.len(),
            self.extras.len()
        )
    }
    pub fn save_both(&self, path: &Path, second: Option<&Self>) -> io::Result<()> {
        let mut f = tempfile::NamedTempFile::new_in(
            path.parent().ok_or_else(|| error("Destino no válido."))?,
        )?;
        if let Some(other) = second {
            serde_json::to_writer_pretty(&mut f, &[self, other])?
        } else {
            serde_json::to_writer_pretty(&mut f, self)?
        }
        f.as_file().sync_all()?;
        f.persist_noclobber(path).map_err(error)?;
        Ok(())
    }
}
fn digest(e: &Entry, ctl: &Control) -> io::Result<[u8; 32]> {
    e.verify()?;
    let mut f = File::open(&e.file)?;
    let mut h = Sha256::new();
    let mut b = vec![0; 262144];
    loop {
        ctl.check()?;
        let n = f.read(&mut b)?;
        if n == 0 {
            break;
        }
        h.update(&b[..n]);
        ctl.tick(n as u64)
    }
    e.verify()?;
    Ok(h.finalize().into())
}
pub fn compare(a: &Path, b: &Path, ctl: &Control) -> io::Result<Report> {
    let a = a.canonicalize()?;
    let b = b.canonicalize()?;
    if a.starts_with(&b) || b.starts_with(&a) {
        return Err(error("Elige dos carpetas independientes."));
    }
    let read = |dir: &Path| -> io::Result<Vec<Entry>> {
        let mut v = walk(dir, ctl)?;
        v.retain(|e| {
            !matches!(
                e.file.file_name().and_then(|n| n.to_str()),
                Some(".DS_Store" | "Thumbs.db" | "desktop.ini")
            )
        });
        v.sort_by(|a, b| a.rel.cmp(&b.rel));
        Ok(v)
    };
    let expected = read(&a)?;
    let recovered = read(&b)?;
    if expected.is_empty() {
        return Err(error("Faltan archivos originales con los que comparar."));
    }
    let bytes = expected
        .iter()
        .chain(&recovered)
        .fold(0u64, |sum, e| sum.saturating_add(e.bytes));
    ctl.count.store(0, Ordering::Relaxed);
    ctl.total.store(bytes, Ordering::Relaxed);
    let mut report = Report {
        inventory: vec![],
        expected: a,
        recovered: b,
        matches: vec![],
        missing: vec![],
        extras: vec![],
    };
    let mut by_content = HashMap::<[u8; 32], Vec<Entry>>::new();
    for e in recovered {
        by_content.entry(digest(&e, ctl)?).or_default().push(e)
    }
    for e in expected {
        let key = digest(&e, ctl)?;
        report.inventory.push((e.rel.clone(), key));
        if let Some(other) = by_content.get_mut(&key).and_then(|v| v.pop()) {
            if !equal(&other.file, &e.file, ctl)? {
                return Err(error("Una carpeta cambió durante la comparación."));
            }
            report.matches.push((e.rel, other.rel))
        } else {
            report.missing.push(e.rel)
        }
    }
    report.extras = by_content.into_values().flatten().map(|e| e.rel).collect();
    report.extras.sort();
    Ok(report)
}
fn run(s: &Source, w: Work, c: &Control) -> io::Result<(Vec<Item>, String)> {
    let job = engine::start(s.clone(), w);
    let mut items = vec![];
    let mut stamp = String::new();
    loop {
        c.check()?;
        match job.rx.recv_timeout(std::time::Duration::from_millis(100)) {
            Ok(Event::Found(i)) if i.status == 0 => items.push(i),
            Ok(Event::Stamp(v)) => stamp = v,
            Ok(Event::Done(result)) => {
                result.map_err(error)?;
                return Ok((items, stamp));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(error("Se interrumpió la prueba."));
            }
            _ => {}
        }
    }
}
pub fn demo(folder: &Path, ctl: &Control) -> io::Result<Report> {
    let tmp = tempfile::Builder::new()
        .prefix("Prueba-Rescata-")
        .tempdir_in(folder)?;
    let root = tmp.path();
    let images = root.join("Imagenes");
    let original = root.join("Originales");
    let recovered = root.join("Recuperados");
    for p in [&images, &original, &recovered] {
        fs::create_dir(p)?
    }
    macro_rules! reference{($($file:literal),*)=>{$(fs::write(target(&original,$file)?,include_bytes!(concat!("../tests/images/",$file)))?;)*}}
    reference!(
        "report.txt",
        "photo.jpg",
        "Docs/notes.txt",
        "split.bin",
        "photo.raw",
        "logs/app.log",
        "vacation report.pdf"
    );
    for (name, data) in [
        (
            "ntfs",
            include_bytes!("../tests/images/ntfs.img").as_slice(),
        ),
        (
            "exfat",
            include_bytes!("../tests/images/exfat.img").as_slice(),
        ),
        (
            "ext4",
            include_bytes!("../tests/images/ext4.img").as_slice(),
        ),
        ("hfs", include_bytes!("../tests/images/hfs.img").as_slice()),
    ] {
        ctl.check()?;
        let path = images.join(format!("{name}.img"));
        fs::write(&path, data)?;
        let src = Source::image(path.clone())?;
        let (items, stamp) = run(&src, Work::Scan(1), ctl)?;
        let dst = recovered.join(name);
        fs::create_dir(&dst)?;
        if !items.is_empty() {
            run(&src, Work::Recover(dst, items, stamp), ctl)?;
        }
        if fs::read(&path)? != data {
            return Err(error("La imagen de prueba ha cambiado."));
        }
    }
    let report = compare(&original, &recovered, ctl)?;
    report.save_both(&root.join("Resultado.json"), None)?;
    let _ = tmp.keep();
    Ok(report)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn benchmark() {
        let d = tempfile::tempdir_in(crate::test_root()).unwrap();
        let r = demo(d.path(), &Control::default()).unwrap();
        assert_eq!(r.matches.len(), 7);
        assert!(r.missing.is_empty());
        let b = d.path().join("Other");
        fs::create_dir(&b).unwrap();
        fs::copy(r.expected.join("report.txt"), b.join("renamed")).unwrap();
        fs::copy(r.expected.join("report.txt"), b.join("repeat")).unwrap();
        fs::write(b.join("photo.jpg"), b"not a photo").unwrap();
        let other = compare(&r.expected, &b, &Control::default()).unwrap();
        let report = d.path().join("both.json");
        r.save_both(&report, Some(&other)).unwrap();
        assert_eq!(r.inventory, other.inventory);
        let all: Vec<Value> = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(
            (other.matches.len(), other.missing.len(), other.extras.len()),
            (1, 6, 2)
        )
    }
}
