use super::*;
use inodex::{
    filesystem::{FileKind, FileSystem, FsType, apfs},
    image::{DiskImage, Volume},
};
use std::{fs, io::Read, path::Component};
use unearth::{
    recover::{self, RecoverOptions},
    source::Source as Input,
};

impl DiskImage for Media {
    fn len(&self) -> u64 {
        self.len
    }
    fn sector_size(&self) -> u32 {
        512
    }
    fn read_at(&mut self, offset: u64, b: &mut [u8]) -> inodex::Result<usize> {
        let n = self.len.saturating_sub(offset).min(b.len() as u64) as usize;
        if n > 0 {
            self.get(offset, &mut b[..n])?
        }
        Ok(n)
    }
}
#[derive(Default, Serialize, Deserialize, Clone, Debug)]
pub enum Record {
    #[default]
    Raw,
    Fat {
        folder: String,
        parts: Vec<(u64, u64)>,
    },
    Live(String, Option<(u64, Option<u64>)>),
    Deleted(String),
    Partition,
    Historical {
        transaction: u64,
        parts: Vec<(u64, u64)>,
    },
    Video {
        parts: Vec<(u64, u64)>,
    },
}
fn valid(path: &str) -> bool {
    !path.is_empty()
        && path.len() < 8192
        && path.split('/').count() <= 64
        && path
            .split('/')
            .all(|c| !matches!(c, "" | "." | "..") && !c.contains(['\\', '\0', ':']))
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}
pub fn target(root: &Path, rel: &str) -> io::Result<PathBuf> {
    if !valid(rel) {
        return Err(err("Nombre o ruta no válida."));
    }
    let mut dir = root.canonicalize()?;
    let mut parts = rel.split('/').peekable();
    while let Some(c) = parts.next() {
        let safe = safe_name(c);
        if parts.peek().is_none() {
            for i in 0..10000 {
                let out = dir.join(if i == 0 {
                    safe.clone()
                } else {
                    format!("{i}_{safe}")
                });
                if out.symlink_metadata().is_err() {
                    return Ok(out);
                }
            }
            break;
        }
        let next = dir.join(safe);
        if let Err(e) = fs::create_dir(&next)
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(e);
        }
        if !next.symlink_metadata()?.is_dir() || !next.canonicalize()?.starts_with(&dir) {
            return Err(err("Se omitió una carpeta redirigida."));
        }
        dir = next;
    }
    Err(err("Elige otro destino."))
}
impl Item {
    pub fn relative(&self) -> String {
        match &self.record {
            Record::Historical { transaction, .. } => format!("APFS-{transaction}/{}", self.name),
            Record::Live(s, Some((oid, xid))) => match xid {
                Some(x) => format!("APFS-{oid}/Instantánea-{x}/{s}"),
                None => format!("APFS-{oid}/Actual/{s}"),
            },
            Record::Live(s, None) | Record::Deleted(s) => s.clone(),
            Record::Fat { folder, .. } if !folder.is_empty() => format!("{folder}/{}", self.name),
            _ => self.name.clone(),
        }
    }
    pub fn valid_record(&self, size: u64) -> bool {
        if !valid(&self.relative()) || self.pos >= size || self.len == 0 || self.len > size {
            return false;
        }
        match &self.record {
            Record::Historical { parts, .. }
            | Record::Video { parts }
            | Record::Fat { parts, .. }
                if !parts.is_empty() =>
            {
                parts.len() <= 65536
                    && parts
                        .iter()
                        .all(|&(p, n)| p < size && n > 0 && n <= size - p)
                    && parts
                        .iter()
                        .try_fold(0u64, |sum, (_, n)| sum.checked_add(*n))
                        == Some(self.len)
            }
            Record::Live(_, _) => matches!(self.status, 1 | 4),
            Record::Deleted(_) => self.status == 0,
            _ => self.len <= size - self.pos,
        }
    }
    pub fn read_preview(&self, m: &mut Media, data: &mut [u8]) -> io::Result<()> {
        match &self.record {
            Record::Live(path, view) => {
                read_live(m, self.pos, *view, path, data.len() as u64, |offset, b| {
                    let from = usize::try_from(offset).unwrap();
                    data[from..from + b.len()].copy_from_slice(b);
                    Ok(())
                })
            }
            Record::Deleted(_) => Err(err(
                "Los datos borrados se reconstruyen al recuperar. Comprueba después el archivo en la copia.",
            )),
            Record::Historical { parts, .. }
            | Record::Video { parts }
            | Record::Fat { parts, .. }
                if !parts.is_empty() =>
            {
                let mut at = 0;
                for &(p, n) in parts {
                    let count = (n as usize).min(data.len() - at);
                    m.get(p, &mut data[at..at + count])?;
                    at += count;
                    if at == data.len() {
                        break;
                    }
                }
                Ok(())
            }
            _ => m.get(self.pos, data),
        }
    }
}
fn open_view<'a>(
    vol: &'a mut dyn DiskImage,
    view: Option<(u64, Option<u64>)>,
) -> inodex::Result<FileSystem<'a>> {
    match view {
        None => FileSystem::open(vol),
        Some((oid, None)) => {
            apfs::open_volume(vol, Default::default(), Some(oid)).map(FileSystem::Indexed)
        }
        Some((oid, Some(x))) => {
            apfs::open_snapshot(vol, Default::default(), Some(oid), x).map(FileSystem::Indexed)
        }
    }
}
fn read_live(
    m: &mut Media,
    base: u64,
    view: Option<(u64, Option<u64>)>,
    path: &str,
    len: u64,
    mut write: impl FnMut(u64, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let available = m.len - base;
    let mut vol = Volume::new(m, base, available)?;
    let mut fs = open_view(&mut vol, view)?;
    let id = fs.resolve(path)?;
    let mut buf = vec![0; CHUNK];
    let mut at = 0;
    while at < len {
        let n = (len - at).min(CHUNK as u64) as usize;
        let got = fs.read_file(id, None, at, &mut buf[..n])?;
        if got == 0 {
            return Err(err("Datos incompletos."));
        }
        write(at, &buf[..got])?;
        at += got as u64;
    }
    Ok(())
}

impl Task {
    pub(super) fn catalogue(
        &mut self,
        s: &Source,
        m: &mut Media,
        bases: &[u64],
    ) -> io::Result<bool> {
        let mut recognized = false;
        let input = Input::open(&s.path).ok();
        for &base in bases {
            self.check()?;
            if base.saturating_add(512) > m.len {
                continue;
            }
            let available = m.len - base;
            let mut vol = Volume::new(m, base, available)?;
            let mut views = vec![];
            let mut head = [0; 36];
            if vol.read_at(0, &mut head)? == 36
                && &head[32..] == b"NXSB"
                && let Ok(volumes) = apfs::volumes(&mut vol, Default::default())
            {
                for volume in volumes.into_iter().filter(|v| !v.encrypted) {
                    let id = Some(volume.oid);
                    views.push(Some((volume.oid, None)));
                    if let Ok(snapshots) = apfs::snapshots(&mut vol, Default::default(), id) {
                        for snap in snapshots.into_iter().rev() {
                            views.push(Some((volume.oid, Some(snap.xid))))
                        }
                    }
                }
            }
            if views.is_empty() {
                views.push(None)
            }
            for view in views {
                self.check()?;
                if let Ok(mut fs) = open_view(&mut vol, view) {
                    let ty = fs.info().filesystem;
                    if matches!(ty, FsType::Fat12 | FsType::Fat16 | FsType::Fat32) {
                        continue;
                    }
                    recognized = true;
                    let mut todo = vec![(fs.info().root_id, String::new())];
                    let mut seen = HashSet::new();
                    while let Some((id, parent)) = todo.pop() {
                        self.check()?;
                        if !seen.insert(id) {
                            continue;
                        }
                        if seen.len() + todo.len() > MAX {
                            return Err(err("Demasiadas carpetas."));
                        }
                        let Ok(entries) = fs.read_dir_forensic(id) else {
                            continue;
                        };
                        for e in entries.entries {
                            let path = if parent.is_empty() {
                                e.name.clone()
                            } else {
                                format!("{parent}/{}", e.name)
                            };
                            if !valid(&path) || e.name.contains('/') {
                                continue;
                            }
                            if e.kind == FileKind::Directory {
                                todo.push((e.id, path));
                                continue;
                            }
                            if e.kind != FileKind::File
                                || e.size == 0
                                || e.size > available
                                || !e.allocated
                            {
                                continue;
                            }
                            if self.extra + self.seen.len() >= MAX {
                                return Err(err("Límite de resultados alcanzado."));
                            }
                            self.extra += 1;
                            self.send(Event::Found(Item {
                                name: safe_name(&e.name),
                                len: e.size,
                                pos: base,
                                status: if matches!(view, Some((_, Some(_)))) {
                                    4
                                } else {
                                    1
                                },
                                record: Record::Live(path, view),
                            }));
                        }
                    }
                }
            }
            if let Some(input) = input.as_ref()
                && let Ok(v) = recover::parse_at(input, base)
                && matches!(
                    v,
                    recover::Volume::Exfat(_)
                        | recover::Volume::Ext(_)
                        | recover::Volume::Hfs(_)
                        | recover::Volume::Ntfs(_)
                )
            {
                recognized = true;
                let opts = RecoverOptions {
                    dry_run: true,
                    min_size: 1,
                    max_size: Some(available),
                    ..Default::default()
                };
                if let Ok(stats) = v.recover_deleted(input, Path::new(""), &opts) {
                    for f in stats.files.into_iter().filter(|v| v.recovered) {
                        self.check()?;
                        let path = f.path.to_string_lossy().replace('\\', "/");
                        if !valid(&path) {
                            continue;
                        }
                        if self.extra + self.seen.len() >= MAX {
                            return Err(err("Límite de resultados alcanzado."));
                        }
                        self.extra += 1;
                        self.send(Event::Found(Item {
                            name: safe_name(path.rsplit('/').next().unwrap()),
                            len: f.size,
                            pos: base,
                            status: 0,
                            record: Record::Deleted(path),
                        }))
                    }
                }
            }
        }
        Ok(recognized)
    }
    pub(super) fn lost(&mut self, s: &Source, m: &mut Media) -> io::Result<()> {
        let input = Input::open(&s.path).ok();
        let sigs: &[&[u8]] = &[
            b"NTFS    ",
            b"EXFAT   ",
            b"FAT12",
            b"FAT16",
            b"FAT32",
            b"NXSB",
            b"H+",
            b"HX",
            b"\x53\xef",
        ];
        let delta = [3, 3, 54, 54, 82, 32, 1024, 1024, 1080];
        let ac = aho_corasick::AhoCorasick::new(sigs).unwrap();
        let mut b = vec![0u8; CHUNK + 8];
        let mut start = 0;
        while start < m.len {
            self.check()?;
            let n = (m.len - start).min(b.len() as u64) as usize;
            m.get(start, &mut b[..n])?;
            for hit in ac.find_iter(&b[..n]) {
                let id = hit.pattern().as_usize();
                let Some(base) = (start + hit.start() as u64).checked_sub(delta[id]) else {
                    continue;
                };
                if base % 512 != 0 || self.seen.contains(&base) {
                    continue;
                }
                self.check()?;
                let avail = m.len - base;
                let parsed = input
                    .as_ref()
                    .and_then(|i| recover::parse_at(i, base).ok())
                    .map(|v| (v.fs_label(), v.size()))
                    .or_else(|| {
                        let mut v = Volume::new(m, base, avail).ok()?;
                        let f = FileSystem::open(&mut v).ok()?;
                        Some((format!("{:?}", f.info().filesystem), f.info().total_bytes))
                    });
                if let Some((kind, len)) = parsed
                    && len >= 512
                    && len <= avail
                {
                    self.found(Item {
                        name: format!("{}_{base:X}.img", safe_name(&kind)),
                        pos: base,
                        len,
                        status: 3,
                        record: Record::Partition,
                    })?
                }
            }
            start += CHUNK as u64;
            self.send(Event::Progress(start.min(m.len), m.len))
        }
        Ok(())
    }
    pub(super) fn restore(
        &self,
        s: &Source,
        m: &mut Media,
        dir: &Path,
        items: &[Item],
        total: u64,
    ) -> io::Result<()> {
        let mut done = 0u64;
        let mut buf = vec![0; block(0)];
        let mut groups = std::collections::BTreeMap::<u64, Vec<&Item>>::new();
        for i in items {
            self.check()?;
            if !i.valid_record(m.len) {
                return Err(err("Registro de recuperación no válido."));
            }
            if matches!(i.record, Record::Deleted(_)) {
                groups.entry(i.pos).or_default().push(i);
                continue;
            }
            let path = target(dir, &i.relative())?;
            match &i.record {
                Record::Live(name, view) => {
                    let mut file = File::create_new(&path)?;
                    let r = read_live(m, i.pos, *view, name, i.len, |_, bytes| {
                        self.check()?;
                        file.write_all(bytes)?;
                        done += bytes.len() as u64;
                        self.send(Event::Progress(done, total));
                        Ok(())
                    })
                    .and_then(|_| file.sync_all());
                    drop(file);
                    if r.is_err() {
                        let _ = fs::remove_file(path);
                    }
                    r?;
                }
                Record::Historical { parts, .. }
                | Record::Video { parts }
                | Record::Fat { parts, .. }
                    if !parts.is_empty() =>
                {
                    let mut file = File::create_new(&path)?;
                    let result = (|| {
                        for &(p, n) in parts {
                            let mut at = 0;
                            while at < n {
                                self.check()?;
                                let k = (n - at).min(buf.len() as u64) as usize;
                                m.get(p + at, &mut buf[..k])?;
                                file.write_all(&buf[..k])?;
                                at += k as u64;
                                done += k as u64;
                            }
                            self.send(Event::Progress(done, total));
                        }
                        file.sync_all()
                    })();
                    drop(file);
                    if result.is_err() {
                        let _ = fs::remove_file(path);
                    }
                    result?;
                }
                _ => self.write(m, &path, i.pos, i.len, &mut buf, &mut done, total)?,
            }
        }
        for (base, files) in groups {
            self.check()?;
            let src = Input::open(&s.path).map_err(|e| err(&e.to_string()))?;
            let vol = recover::parse_at(&src, base).map_err(|e| err(&e.to_string()))?;
            let scratch = tempfile::Builder::new()
                .prefix(".rescata-")
                .tempdir_in(dir)?;
            let opts = RecoverOptions {
                names: files
                    .iter()
                    .map(|i| i.relative().rsplit('/').next().unwrap().to_owned())
                    .collect(),
                min_size: 1,
                max_size: files.iter().map(|i| i.len).max(),
                ..Default::default()
            };
            let stats = vol
                .recover_deleted(&src, scratch.path(), &opts)
                .map_err(|e| err(&e.to_string()))?;
            let mut outputs = std::collections::HashMap::new();
            for f in stats.files.into_iter().filter(|f| f.recovered) {
                outputs.insert(f.path, f.size);
            }
            for item in files {
                self.check()?;
                let rel = item.relative();
                let source = scratch.path().join(&rel);
                if outputs.remove(Path::new(&rel)) != Some(item.len)
                    || !source.is_file()
                    || source.metadata()?.len() != item.len
                {
                    return Err(err(
                        "Faltan datos de un archivo borrado. Se conservaron los ya recuperados.",
                    ));
                }
                let out = target(dir, &rel)?;
                let mut input = File::open(source)?;
                let mut file = File::create_new(&out)?;
                let result = (|| {
                    let mut remaining = item.len;
                    while remaining > 0 {
                        self.check()?;
                        let n = remaining.min(buf.len() as u64) as usize;
                        input.read_exact(&mut buf[..n])?;
                        file.write_all(&buf[..n])?;
                        done += n as u64;
                        remaining -= n as u64;
                        self.send(Event::Progress(done, total));
                    }
                    file.sync_all()
                })();
                drop(file);
                if result.is_err() {
                    let _ = fs::remove_file(out);
                }
                result?;
            }
        }
        Ok(())
    }
}
