use super::*;
#[cfg(test)]
use std::fs;
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom};

#[derive(Serialize, Deserialize)]
struct Map {
    version: u8,
    size: u64,
    origin: Vec<(u64, u32)>,
    copied: u64,
    crc32: u32,
    // Pairs are byte offset and count, never paths or write instructions.
    gaps: Vec<(u64, u64)>,
}
impl Map {
    fn save(&self, path: &Path) -> io::Result<()> {
        let mut f = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        serde_json::to_writer_pretty(&mut f, self)?;
        f.as_file().sync_all()?;
        f.persist(path).map_err(|e| e.error)?;
        Ok(())
    }
}
fn regular(p: &Path) -> io::Result<()> {
    let m = p.symlink_metadata()?;
    if !m.is_file() {
        return Err(err("Selecciona una copia normal, sin enlaces."));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if m.nlink() != 1 {
            return Err(err("La copia tiene enlaces adicionales."));
        }
    }
    Ok(())
}
fn damaged(e: &io::Error) -> bool {
    #[cfg(windows)]
    {
        matches!(e.raw_os_error(), Some(23 | 27 | 1117))
    }
    #[cfg(not(windows))]
    {
        e.raw_os_error() == Some(5)
    }
}
struct Reader<'a, F> {
    task: &'a Task,
    read: F,
    retry: bool,
    consecutive: u32,
}
impl<F: FnMut(u64, &mut [u8]) -> io::Result<()>> Reader<'_, F> {
    fn fill(&mut self, at: u64, b: &mut [u8], gaps: &mut Vec<(u64, u64)>) -> io::Result<()> {
        self.task.check()?;
        match (self.read)(at, b) {
            Ok(()) => {
                self.consecutive = 0;
                return Ok(());
            }
            Err(e) if damaged(&e) => {}
            Err(e) => return Err(e),
        }
        if b.len() > 512 {
            let part = if b.len() > 4096 { 4096 } else { 512 };
            for (i, piece) in b.chunks_mut(part).enumerate() {
                self.fill(at + (i * part) as u64, piece, gaps)?;
            }
            return Ok(());
        }
        if self.retry {
            match (self.read)(at, b) {
                Ok(()) => {
                    self.consecutive = 0;
                    return Ok(());
                }
                Err(e) if damaged(&e) => {}
                Err(e) => return Err(e),
            }
        }
        self.consecutive += 1;
        if self.consecutive >= 32 {
            return Err(err(
                "32 fallos seguidos. Copia detenida para proteger el disco.",
            ));
        }
        b.fill(0);
        if let Some((p, n)) = gaps.last_mut()
            && p.checked_add(*n) == Some(at)
        {
            *n += b.len() as u64;
        } else {
            gaps.push((at, b.len() as u64))
        }
        if gaps.len() > 200000 {
            return Err(err("Mapa de errores demasiado grande."));
        }
        Ok(())
    }
}
impl Task {
    pub(super) fn rescue(
        &self,
        s: &Source,
        m: &mut Media,
        path: &Path,
        block: usize,
        resume: bool,
        retry: bool,
    ) -> io::Result<String> {
        check_destination(s, path.parent().ok_or_else(|| err("Destino no válido"))?)?;
        let already = if resume {
            regular(path)?;
            path.metadata()?.len()
        } else {
            0
        };
        crate::media::check_space(path.parent().unwrap(), m.len.saturating_sub(already))?;
        self.stream(path, m.len, block, resume, retry, |at, b| m.exact(at, b))
    }
    fn stream(
        &self,
        path: &Path,
        size: u64,
        block: usize,
        resume: bool,
        retry: bool,
        mut read: impl FnMut(u64, &mut [u8]) -> io::Result<()>,
    ) -> io::Result<String> {
        let mut suffix = path.as_os_str().to_owned();
        suffix.push(".rescate");
        let side = PathBuf::from(suffix);
        let mut origin = vec![];
        let n = size.min(4096);
        for i in 0..5 {
            let pos = (size - n) / 4 * i / 4096 * 4096;
            if origin.iter().any(|&(p, _)| p == pos) {
                continue;
            }
            let mut probe = vec![0; n as usize];
            match read(pos, &mut probe) {
                Ok(()) => origin.push((pos, crc32fast::hash(&probe))),
                Err(e) if damaged(&e) => {}
                Err(e) => return Err(e),
            }
        }
        if origin.is_empty() {
            return Err(err("No se pudo identificar el disco."));
        }
        let mut out;
        let mut map = if resume {
            regular(path)?;
            regular(&side)?;
            let sidefile = File::open(&side)?;
            if sidefile.metadata()?.len() > 32 * 1024 * 1024 {
                return Err(err("Mapa no válido."));
            }
            let old: Map =
                serde_json::from_reader(sidefile).map_err(|_| err("Mapa de rescate no válido."))?;
            if old.version != 1
                || old.size != size
                || old.origin != origin
                || old.copied > size
                || old
                    .gaps
                    .iter()
                    .any(|&(p, k)| p >= old.copied || k > old.copied - p)
                || old.gaps.windows(2).any(|p| p[0].0 + p[0].1 > p[1].0)
            {
                return Err(err("El origen no coincide o el mapa está dañado."));
            }
            out = OpenOptions::new().read(true).append(true).open(path)?;
            old
        } else {
            if side.try_exists()? {
                return Err(err("Ya hay un mapa de rescate en ese destino."));
            }
            let mut opts = OpenOptions::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            out = opts.read(true).append(true).create_new(true).open(path)?;
            Map {
                version: 1,
                size,
                origin,
                copied: 0,
                crc32: 0,
                gaps: vec![],
            }
        };
        out.try_lock()
            .map_err(|_| err("No se pudo bloquear la imagen de destino."))?;
        let actual = out.metadata()?.len();
        if actual < map.copied || actual > size {
            return Err(err("La imagen parcial ha cambiado."));
        }
        if !resume {
            File::create_new(&side)?;
            map.save(&side)?
        }
        let mut hasher = crc32fast::Hasher::new();
        let mut buf = vec![0; block];
        let mut at = 0;
        out.seek(SeekFrom::Start(0))?;
        while at < map.copied {
            self.check()?;
            let k = (map.copied - at).min(block as u64) as usize;
            out.read_exact(&mut buf[..k])?;
            hasher.update(&buf[..k]);
            at += k as u64;
            if at == map.copied || at / 1048576 != (at - k as u64) / 1048576 {
                self.send(Event::Progress(at, size))
            }
        }
        if hasher.clone().finalize() != map.crc32 {
            return Err(err("La copia parcial ha cambiado. No se ampliará."));
        }
        // A crash can leave a tail after the last committed checkpoint. Compare
        // it to the source before appending anything. Never truncate the file.
        let mut reader = Reader {
            task: self,
            read,
            retry,
            consecutive: 0,
        };
        let mut saved = at;
        while at < size {
            let k = (size - at).min(block as u64) as usize;
            let data = &mut buf[..k];
            let count = map.gaps.len();
            let last = map.gaps.last().copied();
            if let Err(e) = reader.fill(at, data, &mut map.gaps) {
                if at >= actual && at > saved {
                    map.gaps.truncate(count);
                    if let Some(gap) = last {
                        map.gaps[count - 1] = gap
                    }
                    out.sync_all()?;
                    map.copied = at;
                    map.crc32 = hasher.clone().finalize();
                    map.save(&side)?;
                }
                return Err(io::Error::other(format!(
                    "{e} Se conserva la copia parcial. Usa Reanudar copia."
                )));
            }
            let overlap = actual.saturating_sub(at).min(k as u64) as usize;
            if overlap > 0 {
                let mut old = vec![0; overlap];
                out.read_exact(&mut old)?;
                if old != data[..overlap] {
                    return Err(err("El final de la imagen parcial no coincide."));
                }
            }
            out.write_all(&data[overlap..])?;
            hasher.update(data);
            at += k as u64;
            if at == size || at - saved >= 16 * 1024 * 1024 {
                out.sync_all()?;
                map.copied = at;
                map.crc32 = hasher.clone().finalize();
                map.save(&side)?;
                saved = at;
            }
            if at == size || at / 1048576 != (at - k as u64) / 1048576 {
                self.send(Event::Progress(at, size))
            }
        }
        let missing: u64 = map.gaps.iter().map(|&(_, n)| n).sum();
        Ok(if missing == 0 {
            format!("Copia completa · CRC32 {:08x}", map.crc32)
        } else {
            format!("Copia incompleta · {missing} bytes ilegibles a cero. Ver .rescate")
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn task() -> Task {
        Task {
            state: Default::default(),
            tx: mpsc::sync_channel(64).0,
            seen: Default::default(),
            extra: 0,
        }
    }
    #[test]
    fn interruption_and_resume() {
        let d = tempfile::tempdir_in(crate::test_root()).unwrap();
        let p = d.path().join("vol.img");
        let t = task();
        let total = 18 * 1024 * 1024;
        let start = |at, b: &mut [u8]| {
            if at == 17 * 1024 * 1024 && b.len() > 4096 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            b.fill(77);
            Ok(())
        };
        assert!(t.stream(&p, total, CHUNK, false, true, start).is_err());
        assert_eq!(p.metadata().unwrap().len(), 17 * 1024 * 1024);
        // Model termination between an append and the next saved checkpoint.
        OpenOptions::new()
            .append(true)
            .open(&p)
            .unwrap()
            .write_all(&[77; 173])
            .unwrap();
        assert!(
            t.stream(&p, total, CHUNK, true, true, |_, b| {
                b.fill(43);
                Ok(())
            })
            .is_err()
        );
        t.stream(&p, total, CHUNK, true, true, |_, b| {
            b.fill(77);
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read(&p).unwrap(), vec![77; total as usize]);
        assert!(t.stream(&p, total, CHUNK, false, true, start).is_err());
        fs::write(&p, vec![4; total as usize]).unwrap();
        assert!(t.stream(&p, total, CHUNK, true, true, start).is_err());
    }
    #[test]
    fn unreadable_run_stops() {
        let d = tempfile::tempdir_in(crate::test_root()).unwrap();
        let p = d.path().join("rescue.img");
        let failure = task()
            .stream(&p, 65536, 4096, false, false, |pos, b| {
                if pos < 16384 {
                    b.fill(4);
                    Ok(())
                } else {
                    Err(io::Error::from_raw_os_error(if cfg!(windows) {
                        23
                    } else {
                        5
                    }))
                }
            })
            .unwrap_err();
        assert!(failure.to_string().contains("32 fallos"));
        assert_eq!(p.metadata().unwrap().len(), 16384 + 3 * 4096);
        let map: Map =
            serde_json::from_slice(&fs::read(d.path().join("rescue.img.rescate")).unwrap())
                .unwrap();
        assert_eq!(map.gaps, vec![(16384, 3 * 4096)]);
        assert_eq!(map.copied, 16384 + 3 * 4096);
    }
    #[test]
    fn sector_isolation() {
        let d = tempfile::tempdir_in(crate::test_root()).unwrap();
        let p = d.path().join("vol.img");
        let mut once = true;
        let msg = task()
            .stream(&p, 32768, 8192, false, true, |at, b| {
                if at <= 512 && at + b.len() as u64 > 512 || at == 2048 && std::mem::take(&mut once)
                {
                    return Err(io::Error::from_raw_os_error(if cfg!(windows) {
                        23
                    } else {
                        5
                    }));
                }
                b.fill(7);
                Ok(())
            })
            .unwrap();
        assert!(msg.contains("512 bytes"));
        let mut expect = vec![7; 32768];
        expect[512..1024].fill(0);
        assert_eq!(fs::read(p).unwrap(), expect)
    }
}
