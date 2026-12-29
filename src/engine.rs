#[path = "apfs_history.rs"]
mod apfs_history;
#[path = "catalog.rs"]
mod catalog;
#[path = "dmg.rs"]
mod dmg;
#[path = "formats.rs"]
mod formats;
#[path = "rescue.rs"]
mod rescue;
#[path = "video.rs"]
mod video;
use crate::media::{Media, Source, check_destination};
pub use catalog::{Record, target};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::Duration,
};
const MAX: usize = 100000;
const CHUNK: usize = 1048576;
const LIMIT: u64 = 268435456;
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    pub name: String,
    pub pos: u64,
    pub len: u64,
    pub status: usize,
    #[serde(default)]
    pub record: Record,
}
impl Item {
    pub fn ext(&self) -> String {
        self.name
            .rsplit_once('.')
            .map(|(_, e)| e.to_lowercase())
            .unwrap_or_default()
    }
    pub fn group(&self) -> usize {
        match self.ext().as_str() {
            "png" | "jpg" | "bmp" | "gif" | "webp" | "jpeg" | "tif" | "tiff" | "icns" | "psd" => 1,
            "pdf" | "txt" | "csv" | "doc" | "docx" | "pptx" | "xlsx" | "odt" | "djvu" | "rtf" => 2,
            "mp4" | "avi" | "mov" | "webm" | "mkv" | "ts" | "m2ts" | "mts" | "m4v" | "3gp"
            | "flv" | "ogv" => 3,
            "wav" | "mp3" | "m4a" | "aif" | "aiff" | "au" | "mid" | "ogg" | "opus" | "caf" => 4,
            "zip" | "7z" | "rar" | "tar" | "xz" | "cab" | "gz" => 5,
            _ => 6,
        }
    }
}
pub enum Work {
    Scan(usize),
    Convert(PathBuf),
    Copy(PathBuf, usize),
    Rescue(PathBuf, usize, bool, bool),
    Recover(PathBuf, Vec<Item>, String),
}
pub enum Event {
    Found(Item),
    Progress(u64, u64),
    Stamp(String),
    Done(Result<String, String>),
}
pub struct Job {
    pub converted: Option<PathBuf>,
    pub state: Arc<AtomicU8>,
    pub rx: Receiver<Event>,
    pub label: &'static str,
}
struct Task {
    state: Arc<AtomicU8>,
    tx: mpsc::SyncSender<Event>,
    seen: HashSet<u64>,
    extra: usize,
}
fn err(s: &str) -> io::Error {
    io::Error::other(s)
}
impl Task {
    fn check(&self) -> io::Result<()> {
        loop {
            match self.state.load(Ordering::Relaxed) {
                0 => return Ok(()),
                1 => thread::sleep(Duration::from_millis(60)),
                _ => return Err(err("Operación cancelada.")),
            }
        }
    }
    fn send(&self, event: Event) {
        let _ = self.tx.send(event);
    }
    fn found(&mut self, item: Item) -> io::Result<()> {
        if self.seen.len() + self.extra >= MAX {
            return Err(err(
                "Se alcanzó el límite de 100 000 resultados. Prueba con una partición.",
            ));
        }
        if self.seen.insert(item.pos) {
            self.send(Event::Found(item))
        }
        Ok(())
    }
    fn run(&mut self, s: &Source, w: Work) -> io::Result<String> {
        let mut m = s.open()?;
        match w {
            Work::Convert(out) => {
                use inodex::image::{DiskImage, Image};
                if out.try_exists()? {
                    return Err(err("Elige un archivo de destino nuevo."));
                }
                if s.path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("dmg"))
                {
                    return self.dmg(&s.path, &out);
                }
                let mut disk = Image::open(&s.path).map_err(|_| {
                    err("Imagen dañada, incompleta o de una variante no compatible.")
                })?;
                if matches!(disk, Image::Raw(_) | Image::Logical(_)) || disk.len() == 0 {
                    return Err(err("Contenedor no reconocido."));
                }
                crate::media::check_space(
                    out.parent().ok_or_else(|| err("Destino no válido."))?,
                    disk.len(),
                )?;
                let mut temp = tempfile::NamedTempFile::new_in(
                    out.parent().ok_or_else(|| err("Destino no válido."))?,
                )?;
                let mut at = 0;
                let mut buf = vec![0; CHUNK];
                while at < disk.len() {
                    self.check()?;
                    let n = (disk.len() - at).min(CHUNK as u64) as usize;
                    disk.read_exact_at(at, &mut buf[..n])
                        .map_err(|_| err("No se pudo leer la imagen virtual."))?;
                    temp.write_all(&buf[..n])?;
                    at += n as u64;
                    self.send(Event::Progress(at, disk.len()));
                }
                temp.as_file().sync_all()?;
                temp.persist_noclobber(&out).map_err(|e| e.error)?;
                Ok(format!(
                    "Imagen {} convertida y lista para analizar.",
                    disk.kind()
                ))
            }
            Work::Scan(mode) => {
                self.send(Event::Stamp(m.stamp()?));
                if mode == 5 {
                    return self.past(&mut m);
                }
                if mode == 4 {
                    self.video(&mut m)?;
                    return Ok(format!(
                        "{} vídeos candidatos · verifica la reproducción",
                        self.seen.len()
                    ));
                }
                if mode == 3 {
                    self.lost(s, &mut m)?;
                    return Ok(format!("{} volúmenes detectados", self.seen.len()));
                }
                let mut fat = false;
                if mode != 2 {
                    fat = self.fat(s, &mut m)?
                }
                if mode != 1 {
                    self.carve(&mut m)?
                }
                if mode == 1 && !fat {
                    return Err(err(
                        "No se encontró un sistema de archivos compatible. Prueba el análisis profundo.",
                    ));
                }
                Ok(format!(
                    "Análisis terminado · {} archivos",
                    self.seen.len() + self.extra
                ))
            }
            Work::Rescue(path, n, resume, retry) => {
                self.rescue(s, &mut m, &path, block(n), resume, retry)
            }
            Work::Copy(path, n) => {
                check_destination(s, path.parent().ok_or_else(|| err("Destino no válido"))?)?;
                let size = m.len;
                crate::media::check_space(path.parent().unwrap(), size)?;
                let mut done = 0;
                self.write(
                    &mut m,
                    &path,
                    0,
                    size,
                    &mut vec![0; block(n)],
                    &mut done,
                    size,
                )?;
                Ok(format!("Copia completa · {}", path.display()))
            }
            Work::Recover(dir, items, stamp) => {
                check_destination(s, &dir)?;
                if m.stamp()? != stamp {
                    return Err(err("El origen ha cambiado. Repite el análisis."));
                }
                let total = items
                    .iter()
                    .try_fold(0u64, |sum, i| sum.checked_add(i.len))
                    .ok_or_else(|| err("Tamaño no válido"))?;
                crate::media::check_space(&dir, total)?;
                self.restore(s, &mut m, &dir, &items, total)?;
                Ok(format!(
                    "{} archivos guardados en {}",
                    items.len(),
                    dir.display()
                ))
            }
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn write(
        &self,
        m: &mut Media,
        path: &Path,
        p: u64,
        len: u64,
        buf: &mut [u8],
        done: &mut u64,
        total: u64,
    ) -> io::Result<()> {
        let mut f = File::create_new(path)?;
        let result = (|| {
            let mut offset = 0;
            while offset < len {
                self.check()?;
                let n = (len - offset).min(buf.len() as u64) as usize;
                m.get(p + offset, &mut buf[..n])?;
                f.write_all(&buf[..n])?;
                offset += n as u64;
                *done += n as u64;
                if *done == total || (*done - n as u64) / (CHUNK as u64) != *done / (CHUNK as u64) {
                    self.send(Event::Progress(*done, total));
                }
            }
            f.sync_all()
        })();
        drop(f);
        if result.is_err() {
            let _ = std::fs::remove_file(path);
        }
        result
    }

    fn bases(m: &mut Media) -> io::Result<Vec<u64>> {
        if m.len < 512 {
            return Ok(vec![]);
        }
        let first = m.bytes::<512>(0)?;
        let mut bases = vec![0];
        if first[510..] == [85, 170] {
            for entry in first[446..510].as_chunks::<16>().0 {
                if entry[4] != 0 {
                    bases.push(le32(entry, 8) * 512)
                }
            }
            for sector in [512, 4096] {
                if m.len < sector + 512 {
                    continue;
                }
                let g = m.bytes::<512>(sector)?;
                if &g[..8] == b"EFI PART" {
                    let table = le64(&g, 72).saturating_mul(sector);
                    let stride = le32(&g, 84);
                    if (128..=4096).contains(&stride) {
                        for n in 0..le32(&g, 80).min(256) {
                            let pos = table.saturating_add(n * stride);
                            if pos.saturating_add(48) > m.len {
                                break;
                            }
                            let e = m.bytes::<48>(pos)?;
                            if e[..16].iter().any(|&b| b != 0) {
                                bases.push(le64(&e, 32).saturating_mul(sector))
                            }
                        }
                    }
                }
            }
        }
        bases.sort_unstable();
        bases.dedup();
        Ok(bases)
    }
    fn fat(&mut self, s: &Source, m: &mut Media) -> io::Result<bool> {
        let bases = Self::bases(m)?;
        let mut ok = self.catalogue(s, m, &bases)?;
        for base in bases {
            if base.saturating_add(512) > m.len {
                continue;
            }
            let boot = m.bytes::<512>(base)?;
            let sector = le16(&boot, 11);
            let spc = boot[13] as u64;
            let reserved = le16(&boot, 14);
            let nf = boot[16] as u64;
            let entries = le16(&boot, 17);
            let sectors = if le16(&boot, 19) > 0 {
                le16(&boot, 19)
            } else {
                le32(&boot, 32)
            };
            let table = if le16(&boot, 22) > 0 {
                le16(&boot, 22)
            } else {
                le32(&boot, 36)
            };
            if boot[510..] != [85, 170]
                || !matches!(boot[0], 0xeb | 0xe9)
                || !matches!(sector, 512 | 1024 | 2048 | 4096)
                || !spc.is_power_of_two()
                || reserved == 0
                || !(1..=2).contains(&nf)
                || table == 0
                || sectors * sector > m.len - base
            {
                continue;
            }
            let root = reserved + nf * table;
            let data = root + (entries * 32).div_ceil(sector);
            if data >= sectors {
                continue;
            }
            let count = (sectors - data) / spc;
            let bits = if entries == 0 {
                32
            } else if count < 4085 {
                12
            } else {
                16
            };
            if (count + 2) * bits > table * sector * 8 {
                continue;
            }
            let cluster = spc * sector;
            let start = base + data * sector;
            let limit = base + sectors * sector;
            let offset = |c: u64| start + (c - 2) * cluster;
            let valid = |c: u64| c >= 2 && c < count + 2;
            let mut dirs = vec![];
            let mut visited = HashSet::new();
            if entries > 0 {
                dirs.push((base + root * sector, entries * 32, 0, String::new()))
            } else {
                let c = le32(&boot, 44);
                if !valid(c) {
                    continue;
                }
                dirs.push((offset(c), cluster, c, String::new()))
            }
            ok = true;
            let next = |m: &mut Media, c: u64| -> io::Result<u64> {
                let p = base + reserved * sector + c * bits / 8;
                Ok(match bits {
                    12 => {
                        let v = le16(&m.bytes::<2>(p)?, 0);
                        if c.is_multiple_of(2) {
                            v & 4095
                        } else {
                            v >> 4
                        }
                    }
                    16 => le16(&m.bytes::<2>(p)?, 0),
                    _ => le32(&m.bytes::<4>(p)?, 0) & 0x0fffffff,
                })
            };
            while let Some((p, size, dir, folder)) = dirs.pop() {
                self.check()?;
                if !visited.insert(p) {
                    continue;
                }
                if visited.len() > 100000 || dirs.len() > 100000 {
                    return Err(err("Demasiados directorios FAT."));
                }
                let mut buf = vec![0; size as usize];
                m.get(p, &mut buf)?;
                let mut full = true;
                for e in buf.as_chunks::<32>().0 {
                    if e[0] == 0 {
                        full = false;
                        break;
                    }
                    if e[0] == 46 || e[11] & 0xc8 != 0 {
                        continue;
                    }
                    let c = le16(e, 26)
                        + if bits == 32 {
                            (le16(e, 20) & 4095) << 16
                        } else {
                            0
                        };
                    if !valid(c) {
                        continue;
                    }
                    let deleted = e[0] == 229;

                    let mut bytes = e[..8].to_vec();
                    if deleted {
                        bytes[0] = b'_'
                    }
                    let mut name = String::from_utf8_lossy(&bytes).trim().to_string();
                    let ext = String::from_utf8_lossy(&e[8..11]).trim().to_lowercase();
                    if !ext.is_empty() {
                        name.push('.');
                        name.push_str(&ext)
                    }

                    if e[11] & 16 != 0 {
                        if !deleted && folder.len() < 2048 {
                            let child = if folder.is_empty() {
                                safe_name(&name)
                            } else {
                                format!("{folder}/{}", safe_name(&name))
                            };
                            dirs.push((offset(c), cluster, c, child))
                        }
                        continue;
                    }
                    let len = le32(e, 28);
                    let pos = offset(c);
                    if len == 0 || len > limit - start {
                        continue;
                    }
                    let mut cur = c;
                    let mut left = len;
                    let mut parts: Vec<(u64, u64)> = vec![];
                    let mut fragmented = false;
                    let mut checked = HashSet::new();
                    while left > 0 {
                        if !valid(cur) || parts.len() > 65535 || (!deleted && !checked.insert(cur))
                        {
                            break;
                        }
                        if cur.is_multiple_of(1024) {
                            self.check()?
                        }
                        let link = next(m, cur)?;
                        if deleted && link != 0 {
                            break;
                        }
                        let n = left.min(cluster);
                        let offset = offset(cur);
                        if let Some((a, b)) = parts.last_mut()
                            && *a + *b == offset
                        {
                            *b += n
                        } else {
                            parts.push((offset, n));
                        }
                        left -= n;
                        if !deleted && link != cur + 1 && left > 0 {
                            fragmented = true
                        }
                        cur = if deleted { cur + 1 } else { link };
                    }
                    if left > 0 {
                        continue;
                    }
                    if !fragmented {
                        parts.clear()
                    }
                    self.found(Item {
                        record: Record::Fat {
                            folder: folder.clone(),
                            parts,
                        },
                        name: safe_name(&name),
                        pos,
                        len,
                        status: if deleted { 0 } else { 1 },
                    })?;
                }
                if full && dir > 0 {
                    let c = next(m, dir)?;
                    if valid(c) {
                        dirs.push((offset(c), cluster, c, folder))
                    }
                }
            }
        }
        Ok(ok)
    }

    fn carve(&mut self, m: &mut Media) -> io::Result<()> {
        let patterns: &[&[u8]] = &[
            b"\x89PNG\r\n\x1a\n",
            b"\xff\xd8\xff",
            b"%PDF-",
            b"GIF87a",
            b"GIF89a",
            b"PK\x03\x04",
            b"RIFF",
            b"BM",
            b"ftyp",
            b"\x1a\x45\xdf\xa3",
        ];
        let matcher =
            aho_corasick::AhoCorasick::new(patterns.iter().chain(formats::MAGIC)).unwrap();
        let mut ts_skip = 0;
        let mut buf = vec![0; CHUNK + 576];
        let mut base = 0;
        let mut skip = 0;
        while base < m.len {
            self.check()?;
            let n = (m.len - base).min(buf.len() as u64) as usize;
            m.get(base, &mut buf[..n])?;
            self.transport(m, &buf[..n], base, &mut ts_skip)?;
            for hit in matcher.find_overlapping_iter(&buf[..n]) {
                if hit.start() >= CHUNK {
                    break;
                }
                let id = hit.pattern().as_usize();
                let Some(pos) = (base + hit.start() as u64).checked_sub(match id {
                    8 => 4,
                    10 => 257,
                    _ => 0,
                }) else {
                    continue;
                };
                if pos < skip {
                    continue;
                }
                self.check()?;
                if let Some((ext, len)) = self.detect(m, id, pos)?
                    && len > 0
                    && len <= m.len - pos
                {
                    self.found(Item {
                        record: Record::Raw,
                        name: format!("Archivo_{pos:08X}.{ext}"),
                        pos,
                        len,
                        status: 2,
                    })?;
                    skip = pos + len;
                }
            }
            base += CHUNK as u64;
            self.send(Event::Progress(base.min(m.len), m.len));
        }
        Ok(())
    }
    fn marker(&self, m: &mut Media, mut at: u64, stop: u64, key: &[u8]) -> io::Result<Option<u64>> {
        let mut buf = [0; 65536];
        while at < stop {
            self.check()?;
            let n = (stop - at).min(buf.len() as u64) as usize;
            if n < key.len() {
                break;
            }
            m.get(at, &mut buf[..n])?;
            if let Some(i) = memchr::memmem::find(&buf[..n], key) {
                return Ok(Some(at + i as u64));
            }
            at += (n + 1 - key.len()) as u64;
        }
        Ok(None)
    }
    fn detect(&self, m: &mut Media, id: usize, p: u64) -> io::Result<Option<(&'static str, u64)>> {
        let left = m.len - p;
        if left < 12 {
            return Ok(None);
        }
        let h = m.bytes::<12>(p)?;
        let end = p + left.min(LIMIT);
        let result = match id {
            0 => {
                let mut at = p + 8;
                let mut data = false;
                loop {
                    self.check()?;
                    if m.len - at < 12 {
                        return Ok(None);
                    }
                    let head = m.bytes::<8>(at)?;
                    let n = be32(&head, 0);
                    let t = &head[4..];
                    if n + 12 > m.len - at
                        || n > 0x7fffffff
                        || !t.iter().all(u8::is_ascii_alphabetic)
                        || (at == p + 8 && (t != b"IHDR" || n != 13))
                    {
                        return Ok(None);
                    }
                    let mut hash = crc32fast::Hasher::new();
                    hash.update(t);
                    let mut b = [0; 32768];
                    let mut read = 0;
                    while read < n {
                        self.check()?;
                        let k = (n - read).min(32768) as usize;
                        m.get(at + 8 + read, &mut b[..k])?;
                        hash.update(&b[..k]);
                        read += k as u64
                    }
                    if hash.finalize() != u32::from_be_bytes(m.bytes(at + n + 8)?) {
                        return Ok(None);
                    }
                    at += n + 12;
                    if t == b"IDAT" {
                        data = true
                    }
                    if t == b"IEND" {
                        if !data || n != 0 {
                            return Ok(None);
                        }
                        break ("png", at - p);
                    }
                }
            }
            1 => {
                let mut at = p + 2;
                loop {
                    self.check()?;
                    if at + 4 > end {
                        return Ok(None);
                    }
                    let b = m.bytes::<4>(at)?;
                    if b[0] != 255 {
                        return Ok(None);
                    }
                    if b[1] == 255 {
                        at += 1;
                        continue;
                    }
                    if b[1] == 0xda || b[1] == 0xd9 {
                        break;
                    }
                    let n = u16::from_be_bytes([b[2], b[3]]) as u64;
                    if n < 2 {
                        return Ok(None);
                    }
                    at += 2 + n;
                }
                let Some(v) = self.marker(m, at, end, b"\xff\xd9")? else {
                    return Ok(None);
                };
                ("jpg", v + 2 - p)
            }
            2 => {
                let Some(v) = self.marker(m, p + 5, end, b"%%EOF")? else {
                    return Ok(None);
                };
                let mut z = v + 5;
                for c in [13, 10] {
                    if z < m.len && m.bytes::<1>(z)? == [c] {
                        z += 1
                    }
                }
                ("pdf", z - p)
            }
            3 | 4 => {
                if le16(&h, 6) == 0 || le16(&h, 8) == 0 {
                    return Ok(None);
                }
                let palette = |flags: u8| {
                    if flags & 128 == 0 {
                        0
                    } else {
                        6u64 << (flags & 7)
                    }
                };
                let mut q = p + 13 + palette(h[10]);
                let mut image = false;
                loop {
                    self.check()?;
                    if q >= end {
                        return Ok(None);
                    }
                    match m.bytes::<1>(q)?[0] {
                        0x3b if image => break ("gif", q + 1 - p),
                        0x21 => q += 2,
                        0x2c if q + 10 < end => {
                            image = true;
                            q += 11 + palette(m.bytes::<1>(q + 9)?[0])
                        }
                        _ => return Ok(None),
                    }
                    loop {
                        if q >= end {
                            return Ok(None);
                        }
                        let n = m.bytes::<1>(q)?[0] as u64;
                        q += n + 1;
                        if n == 0 {
                            break;
                        }
                        self.check()?;
                    }
                }
            }
            5 => {
                if left < 30 || h[4] > 63 || h[5] != 0 {
                    return Ok(None);
                }
                let Some(v) = self.marker(m, p + 30, end, b"PK\x05\x06")? else {
                    return Ok(None);
                };
                if v + 22 > m.len {
                    return Ok(None);
                }
                let e = m.bytes::<22>(v)?;
                if le32(&e, 16) + le32(&e, 12) != v - p {
                    return Ok(None);
                }
                let mut head = vec![0; (v - p).min(65536) as usize];
                m.get(p, &mut head)?;
                let ext = [
                    ("word/", "docx"),
                    ("xl/", "xlsx"),
                    ("ppt/", "pptx"),
                    ("mimetypeapplication/vnd.oasis.opendocument.text", "odt"),
                ]
                .into_iter()
                .find(|(t, _)| memchr::memmem::find(&head, t.as_bytes()).is_some())
                .map(|x| x.1)
                .unwrap_or("zip");
                (ext, v + 22 + le16(&e, 20) - p)
            }
            6 => {
                let ext = match &h[8..] {
                    b"WAVE" => "wav",
                    b"AVI " => "avi",
                    b"WEBP" => "webp",
                    _ => return Ok(None),
                };
                if le32(&h, 4) < 4 {
                    return Ok(None);
                }
                (ext, le32(&h, 4) + 8)
            }
            7 => {
                let n = le32(&h, 2);
                if n < 26
                    || n > left
                    || h[6..10] != [0; 4]
                    || !matches!(le32(&m.bytes::<18>(p)?, 14), 12 | 40 | 52 | 56 | 108 | 124)
                {
                    return Ok(None);
                }
                ("bmp", n)
            }
            10.. => return self.more(m, id - 10, p),
            9 => return video::ebml(m, p),
            8 => {
                let mut q = p;
                let mut data = false;
                let mut meta = false;
                while q + 8 <= m.len {
                    self.check()?;
                    let b = m.bytes::<8>(q)?;
                    match &b[4..] {
                        b"ftyp" if p == q => {}
                        b"mdat" => data = true,
                        b"moov" => meta = true,
                        b"wide" | b"free" | b"skip" | b"moof" | b"uuid" | b"sidx" | b"mfra" => {}
                        _ => break,
                    }
                    let mut n = be32(&b, 0);
                    if n == 1 && q + 16 <= m.len {
                        n = u64::from_be_bytes(m.bytes(q + 8)?)
                    }
                    if n < 8 || n > m.len - q {
                        return Ok(None);
                    }
                    q += n;
                }
                if !data || !meta {
                    return Ok(None);
                }
                (
                    match &h[8..] {
                        b"qt  " => "mov",
                        b"M4A " => "m4a",
                        b"M4V " => "m4v",
                        [51, 103, 112, _] => "3gp",
                        _ => "mp4",
                    },
                    q - p,
                )
            }
        };
        Ok(Some(result))
    }
}
pub fn start(source: Source, work: Work) -> Job {
    let (tx, rx) = mpsc::sync_channel(4096);
    let state = Arc::new(AtomicU8::new(0));
    let mut task = Task {
        state: state.clone(),
        tx,
        seen: HashSet::new(),
        extra: 0,
    };
    let converted = if let Work::Convert(p) = &work {
        Some(p.clone())
    } else {
        None
    };
    let label = match &work {
        Work::Convert(..) => "Convirtiendo imagen",
        Work::Scan(_) => "Analizando",
        Work::Rescue(..) => "Copiando en modo rescate",
        Work::Copy(..) => "Creando copia",
        Work::Recover(..) => "Recuperando",
    };
    thread::spawn(move || {
        let r = task.run(&source, work);
        task.send(Event::Done(r.map_err(|e| e.to_string())))
    });
    Job {
        state,
        rx,
        label,
        converted,
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        self.state.store(2, Ordering::Relaxed)
    }
}
fn le16(b: &[u8], i: usize) -> u64 {
    u16::from_le_bytes(b[i..i + 2].try_into().unwrap()) as u64
}
fn le32(b: &[u8], i: usize) -> u64 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as u64
}
fn le64(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}
fn be32(b: &[u8], i: usize) -> u64 {
    u32::from_be_bytes(b[i..i + 4].try_into().unwrap()) as u64
}
pub fn block(b: usize) -> usize {
    if (4096..=134217728).contains(&b) && b.is_multiple_of(512) {
        b
    } else {
        524288
    }
}
pub fn safe_name(s: &str) -> String {
    let mut v = String::new();
    for ch in s.chars() {
        let c = if ch.is_control()
            || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        {
            '_'
        } else {
            ch
        };
        if v.len() + c.len_utf8() > 240 {
            break;
        }
        v.push(c);
    }
    v = v.trim_end_matches([' ', '.']).to_owned();
    let prefix = v
        .split('.')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    let reserved = prefix
        .strip_prefix("COM")
        .or_else(|| prefix.strip_prefix("LPT"))
        .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit());
    if v.is_empty() || matches!(prefix.as_str(), "CON" | "PRN" | "AUX" | "NUL") || reserved {
        if v.len() == 240 {
            v.pop();
        }
        v.insert(0, '_')
    }
    v
}
pub fn save(path: &Path, source: &Source, stamp: &str, items: &[Item]) -> io::Result<()> {
    check_destination(
        source,
        path.parent().ok_or_else(|| err("Destino no válido"))?,
    )?;
    let f = File::create_new(path)?;
    serde_json::to_writer(&f, &(stamp, items))?;
    f.sync_all()
}
pub fn load(path: &Path, s: &Source) -> io::Result<(String, Vec<Item>)> {
    if path.metadata()?.len() > 33554432 {
        return Err(err("Sesión demasiado grande."));
    }
    let (stamp, items): (String, Vec<Item>) = serde_json::from_slice(&std::fs::read(path)?)?;
    if s.open()?.stamp()? != stamp {
        return Err(err(
            "Selecciona el disco o la imagen que utilizaste para esta sesión.",
        ));
    }
    if items.len() > MAX
        || items.iter().any(|i| {
            i.status > 5
                || !i.valid_record(s.size)
                || i.len == 0
                || i.pos >= s.size
                || safe_name(&i.name) != i.name
        })
    {
        return Err(err("Sesión no válida."));
    }
    Ok((stamp, items))
}
#[cfg(test)]
mod tests {
    use super::*;
    fn run(s: &Source, w: Work) -> (Vec<Item>, String, Result<String, String>) {
        let job = start(s.clone(), w);
        let mut found = vec![];
        let mut stamp = String::new();
        loop {
            match job.rx.recv_timeout(Duration::from_secs(10)).unwrap() {
                Event::Stamp(v) => stamp = v,
                Event::Found(i) => found.push(i),
                Event::Done(r) => return (found, stamp, r),
                _ => {}
            }
        }
    }
    #[test]
    fn virtual_disk() {
        let d = tempfile::tempdir_in(crate::test_root()).unwrap();
        let path = d.path().join("card.vmdk");
        std::fs::write(
            &path,
            r#"# Disk DescriptorFile
version=1
CID=12345678
parentCID=ffffffff
createType="monolithicFlat"
RW 16384 FLAT "card-flat.vmdk" 0
"#,
        )
        .unwrap();
        let data = d.path().join("card-flat.vmdk");
        run(&Source::sample(), Work::Copy(data.clone(), CHUNK))
            .2
            .unwrap();
        let out = d.path().join("out.img");
        let source = Source::image(path).unwrap();
        run(&source, Work::Convert(out.clone())).2.unwrap();
        assert_eq!(std::fs::read(data).unwrap(), std::fs::read(&out).unwrap());
        assert_eq!(
            run(&Source::image(out.clone()).unwrap(), Work::Scan(1))
                .0
                .len(),
            5
        );
        assert!(run(&source, Work::Convert(out)).2.is_err());
    }
    fn temp() -> PathBuf {
        let dir = crate::test_root().join(format!(
            "test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir(&dir).unwrap();
        dir
    }
    #[test]
    fn roundtrip() {
        let dir = temp();
        let s = Source::sample();
        let path = dir.join("disk.img");
        run(&s, Work::Copy(path.clone(), 4096)).2.unwrap();
        assert!(run(&s, Work::Copy(path.clone(), 0)).2.is_err());
        let raw = std::fs::read(&path).unwrap();
        let mut original = vec![0; s.size as usize];
        s.open().unwrap().get(0, &mut original).unwrap();
        assert_eq!(original, raw);
        let src = Source::image(path.clone()).unwrap();
        let (items, stamp, r) = run(&src, Work::Scan(0));
        r.unwrap();
        assert_eq!(items.len(), 6);
        assert_eq!(items.iter().filter(|x| x.status == 0).count(), 3);
        assert_eq!(run(&src, Work::Scan(1)).0.len(), 5);
        assert_eq!(run(&src, Work::Scan(2)).0.len(), 4);
        let session = dir.join("session");
        save(&session, &src, &stamp, &items).unwrap();
        let (v, restored) = load(&session, &src).unwrap();
        assert_eq!(restored.len(), 6);
        std::fs::write(dir.join(&items[0].name), b"keep").unwrap();
        run(&src, Work::Recover(dir.clone(), restored, v))
            .2
            .unwrap();
        assert_eq!(std::fs::read(dir.join(&items[0].name)).unwrap(), b"keep");
        for (n, item) in items.iter().enumerate() {
            let data = std::fs::read(dir.join(if n == 0 {
                format!("1_{}", item.name)
            } else {
                item.name.clone()
            }))
            .unwrap();
            assert_eq!(
                data,
                &raw[item.pos as usize..(item.pos + item.len) as usize]
            );
            if item.group() == 1 {
                image::load_from_memory(&data).unwrap();
            }
        }
        assert_eq!(std::fs::read(&path).unwrap(), raw);
        let mut changed = raw;
        changed[0] ^= 1;
        std::fs::write(path, changed).unwrap();
        assert!(load(&session, &src).is_err());
        std::fs::remove_dir_all(dir).unwrap()
    }
    #[test]
    fn split_boundaries() {
        let dir = temp();
        let path = dir.join("split.img");
        let mut raw = vec![0; CHUNK - 2];
        let pdf = b"%PDF-1.6\npage\n%%EOF\r\n";
        raw.extend_from_slice(pdf);
        raw.extend_from_slice(b"garbageRIFF\x08\x00\x00\x00WAVEdata\nGIF89a\x01\x00\x01\x00\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;");
        raw.extend_from_slice(b"\x89PNG\r\n\x1a\n\xff\xff\xff\xffIHDRbad-data\xff\xd8\xff");
        std::fs::write(&path, raw).unwrap();
        let (items, _, r) = run(&Source::image(path).unwrap(), Work::Scan(2));
        r.unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].len, pdf.len() as u64);
        assert_eq!(items[1].ext(), "wav");
        assert_eq!(items[2].ext(), "gif");
        std::fs::remove_dir_all(dir).unwrap()
    }
    #[test]
    fn paused_copy_can_be_cancelled_without_partial_file() {
        let dir = temp();
        let path = dir.join("cancelled.img");
        let (tx, rx) = mpsc::sync_channel(10);
        let state = Arc::new(AtomicU8::new(1));
        let mut task = Task {
            state: state.clone(),
            tx,
            seen: HashSet::new(),
            extra: 0,
        };
        let out = path.clone();
        let handle = thread::spawn(move || task.run(&Source::sample(), Work::Copy(out, 4096)));
        thread::sleep(Duration::from_millis(80));
        assert!(rx.try_recv().is_err());
        state.store(2, Ordering::Relaxed);
        assert!(handle.join().unwrap().is_err());
        assert!(!path.exists());
        std::fs::remove_dir_all(dir).unwrap()
    }
    #[test]
    fn reject_invalid_session_and_bad_crc() {
        let dir = temp();
        let path = dir.join("broken.img");
        let sample = Source::sample();
        let (items, stamp, _) = run(&sample, Work::Scan(0));
        let item = items.iter().find(|i| i.ext() == "png").unwrap();
        let mut raw = vec![0; item.len as usize];
        sample.open().unwrap().get(item.pos, &mut raw).unwrap();
        raw[33] ^= 1;
        std::fs::write(&path, &raw).unwrap();
        let broken = Source::image(path).unwrap();
        assert!(run(&broken, Work::Scan(2)).0.is_empty());
        let session = dir.join("broken.rescata");
        let unsafe_item = Item {
            record: Record::Raw,
            name: "../unsafe.txt".into(),
            len: 1,
            pos: 0,
            status: 2,
        };
        std::fs::write(
            &session,
            serde_json::to_vec(&(stamp, [unsafe_item])).unwrap(),
        )
        .unwrap();
        assert!(load(&session, &sample).is_err());
        std::fs::remove_dir_all(dir).unwrap()
    }
    #[test]
    fn partition_and_unaligned_copy() {
        let dir = temp();
        let path = dir.join("mbr.img");
        let mut data = vec![0; 2048 * 512];
        data[450] = 6;
        data[454..458].copy_from_slice(&2048u32.to_le_bytes());
        data[458..462].copy_from_slice(&16384u32.to_le_bytes());
        data[510..512].copy_from_slice(&[85, 170]);
        let s = Source::sample();
        let mut raw = vec![0; s.size as usize];
        s.open().unwrap().get(0, &mut raw).unwrap();
        data.extend(raw);
        data.extend(b"unaligned");
        std::fs::write(&path, &data).unwrap();
        let src = Source::image(path).unwrap();
        let copied = dir.join("bytes.img");
        run(&src, Work::Copy(copied.clone(), 524288)).2.unwrap();
        assert_eq!(std::fs::read(copied).unwrap(), data);
        let (items, _, r) = run(&src, Work::Scan(1));
        r.unwrap();
        assert_eq!(items.len(), 5);
        assert!(items.iter().all(|i| i.pos >= 1048576));
        std::fs::remove_dir_all(dir).unwrap()
    }
    #[test]
    fn bounds() {
        assert_eq!(block(4096), 4096);
        assert_eq!(block(134217728), 134217728);
        for b in [0, 512, 4097, 134218240] {
            assert_eq!(block(b), 524288)
        }
        assert!(!safe_name("../../file").contains('/'));
        assert_ne!(safe_name("NUL.txt"), "NUL.txt")
    }
}

#[cfg(test)]
mod format_tests {
    use super::*;
    fn execute(s: &Source, work: Work) -> (Vec<Item>, String) {
        let job = start(s.clone(), work);
        let mut items = vec![];
        let mut stamp = String::new();
        loop {
            match job.rx.recv_timeout(Duration::from_secs(8)).unwrap() {
                Event::Found(item) => items.push(item),
                Event::Stamp(v) => stamp = v,
                Event::Progress(..) => {}
                Event::Done(v) => {
                    v.unwrap();
                    break;
                }
            }
        }
        (items, stamp)
    }
    fn check(format: &str, names: &[&str]) {
        let input = Path::new("tests/images");
        let source = Source::image(input.join(format!("{format}.img"))).unwrap();
        let bytes = std::fs::read(&source.path).unwrap();
        let (found, stamp) = execute(&source, Work::Scan(1));
        let dir = tempfile::tempdir_in(crate::test_root()).unwrap();
        let deleted: Vec<Item> = found.into_iter().filter(|i| i.status == 0).collect();
        for name in names {
            assert!(
                deleted.iter().any(|e| e.relative() == *name),
                "{name} missing in {deleted:?}"
            )
        }
        let session = dir.path().join("files.rescata");
        save(&session, &source, &stamp, &deleted).unwrap();
        let (stamp, items) = load(&session, &source).unwrap();
        execute(&source, Work::Recover(dir.path().into(), items, stamp));
        for name in names {
            assert_eq!(
                std::fs::read(dir.path().join(name)).unwrap(),
                std::fs::read(input.join(name)).unwrap()
            )
        }
        assert_eq!(std::fs::read(&source.path).unwrap(), bytes)
    }
    #[test]
    fn exfat_name() {
        check("exfat", &["vacation report.pdf"])
    }
    #[test]
    fn ntfs_files() {
        check("ntfs", &["report.txt", "photo.jpg", "Docs/notes.txt"])
    }
    #[test]
    fn ext4_tree() {
        check("ext4", &["photo.raw", "logs/app.log"])
    }
    #[test]
    fn hfs_fragmented() {
        check("hfs", &["split.bin"])
    }
    #[test]
    fn missing_partition_table() {
        let dir = tempfile::tempdir_in(crate::test_root()).unwrap();
        for name in ["ntfs", "apfs", "exfat", "hfs", "ext4"] {
            let mut bytes = vec![0; 63 * 512];
            let vol = std::fs::read(format!("tests/images/{name}.img")).unwrap();
            bytes.extend_from_slice(&vol);
            let file = dir.path().join(format!("{name}.bin"));
            std::fs::write(&file, bytes).unwrap();
            let s = Source::image(file).unwrap();
            let (items, _) = execute(&s, Work::Scan(3));
            assert!(
                items
                    .iter()
                    .any(|i| i.pos == 63 * 512 && i.len == vol.len() as u64),
                "{name} {items:?}"
            );
        }
    }
    #[test]
    fn fat_fragments() {
        let s = Source::sample();
        let mut b = vec![0; s.size as usize];
        s.open().unwrap().get(0, &mut b).unwrap();
        let entry = 65 * 512 + 32;
        let start = le16(&b, entry + 26) as usize;
        let next = 600;
        let at = 512 + start * 2;
        b[at..at + 2].copy_from_slice(&(next as u16).to_le_bytes());
        b[512 + 2 * next..514 + 2 * next].fill(255);
        b[entry + 28..entry + 32].copy_from_slice(&768u32.to_le_bytes());
        let second = (97 + next - 2) * 512;
        b[second..second + 256].fill(42);
        let d = tempfile::tempdir_in(crate::test_root()).unwrap();
        let p = d.path().join("test.img");
        std::fs::write(&p, b).unwrap();
        let src = Source::image(p).unwrap();
        let (files, stamp) = execute(&src, Work::Scan(1));
        let item = files.into_iter().find(|f| f.name == "VIAJE.csv").unwrap();
        let mut preview = vec![0; 768];
        item.read_preview(&mut src.open().unwrap(), &mut preview)
            .unwrap();
        execute(&src, Work::Recover(d.path().into(), vec![item], stamp));
        assert_eq!(&preview[512..], &[42; 256]);
        assert_eq!(std::fs::read(d.path().join("VIAJE.csv")).unwrap(), preview)
    }
}
