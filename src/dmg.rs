use super::*;
use std::io::{Cursor, Read, Seek, SeekFrom};
fn bad() -> io::Error {
    err("Índice DMG incompleto, dañado o incompatible.")
}
fn big(b: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(b[at..at + 8].try_into().unwrap())
}
struct Run {
    start: u64,
    len: u64,
    file: u64,
    bytes: u64,
    kind: u64,
}
fn map(f: &mut File) -> io::Result<(Vec<Run>, u64)> {
    let size = f.metadata()?.len();
    if size < 512 {
        return Err(bad());
    }
    let mut t = [0; 512];
    f.seek(SeekFrom::End(-512))?;
    f.read_exact(&mut t)?;
    if &t[..4] != b"koly" || be32(&t, 8) != 512 || be32(&t, 60) > 1 {
        return Err(bad());
    }
    let total = big(&t, 492).checked_mul(512).ok_or_else(bad)?;
    let offset = big(&t, 216);
    let bytes = big(&t, 224);
    let fork = big(&t, 24);
    let end = fork.checked_add(big(&t, 32)).ok_or_else(bad)?;
    if total == 0
        || end > size - 512
        || bytes > 64 * 1048576
        || offset.saturating_add(bytes) > size - 512
    {
        return Err(bad());
    }
    f.seek(SeekFrom::Start(offset))?;
    let mut index = vec![0; bytes as usize];
    f.read_exact(&mut index)?;
    let root = plist::Value::from_reader(Cursor::new(index)).map_err(|_| bad())?;
    let tables = root
        .as_dictionary()
        .and_then(|d| d.get("resource-fork"))
        .and_then(|v| v.as_dictionary())
        .and_then(|d| d.get("blkx"))
        .and_then(|v| v.as_array())
        .ok_or_else(bad)?;
    let mut runs = Vec::new();
    for t in tables {
        let b = t
            .as_dictionary()
            .and_then(|d| d.get("Data"))
            .and_then(|v| v.as_data())
            .ok_or_else(bad)?;
        if b.len() < 204 || &b[..4] != b"mish" {
            return Err(bad());
        }
        let n = be32(b, 200) as usize;
        if n > (b.len() - 204) / 40 || runs.len() + n > 1000000 {
            return Err(bad());
        }
        for entry in b[204..204 + 40 * n].as_chunks::<40>().0 {
            let kind = be32(entry, 0);
            if kind == 0xffffffff {
                break;
            }
            if kind == 0x7ffffffe {
                continue;
            }
            if !matches!(kind, 0 | 1 | 2 | 0x80000005 | 0x80000007) {
                return Err(err("Compresión DMG no admitida. Usa un DMG zlib o LZFSE."));
            }
            let start = big(b, 8)
                .checked_add(big(entry, 8))
                .and_then(|x| x.checked_mul(512))
                .ok_or_else(bad)?;
            let len = big(entry, 16).checked_mul(512).ok_or_else(bad)?;
            let file = fork
                .checked_add(big(b, 24))
                .and_then(|x| x.checked_add(big(entry, 24)))
                .ok_or_else(bad)?;
            let bytes = big(entry, 32);
            if len == 0
                || start.saturating_add(len) > total
                || file.saturating_add(bytes) > end
                || kind == 1 && bytes != len
            {
                return Err(bad());
            }
            runs.push(Run {
                start,
                len,
                file,
                bytes,
                kind,
            })
        }
    }
    runs.sort_by_key(|r| r.start);
    let mut next = 0;
    for r in &runs {
        if r.start != next {
            return Err(bad());
        }
        next += r.len
    }
    if next != total {
        return Err(bad());
    }
    Ok((runs, total))
}
impl Task {
    pub(super) fn dmg(&self, src: &Path, out: &Path) -> io::Result<String> {
        let mut f = File::open(src)?;
        let (runs, total) = map(&mut f)?;
        let dir = out.parent().ok_or_else(bad)?;
        crate::media::check_space(dir, total)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        let mut buf = vec![0; CHUNK];
        let mut lzfse = lzfse_rust::LzfseRingDecoder::default();
        for r in runs {
            self.check()?;
            if r.kind == 0 || r.kind == 2 {
                tmp.seek(SeekFrom::Start(r.start + r.len))?;
                self.send(Event::Progress(r.start + r.len, total));
                continue;
            }
            f.seek(SeekFrom::Start(r.file))?;
            let src = Read::by_ref(&mut f).take(r.bytes);
            let mut reader: Box<dyn Read + '_> = match r.kind {
                1 => Box::new(src),
                0x80000005 => Box::new(flate2::read::ZlibDecoder::new(src)),
                _ => Box::new(lzfse.reader(src)),
            };
            let mut done = 0;
            while done < r.len {
                self.check()?;
                let n = (r.len - done).min(CHUNK as u64) as usize;
                reader.read_exact(&mut buf[..n])?;
                tmp.write_all(&buf[..n])?;
                done += n as u64;
                self.send(Event::Progress(r.start + done, total))
            }
            if reader.read(&mut buf[..1])? != 0 {
                return Err(bad());
            }
        }
        tmp.as_file().set_len(total)?;
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(out).map_err(|e| e.error)?;
        Ok("DMG convertido y listo para analizar.".into())
    }
}
#[cfg(test)]
#[test]
fn dmg_roundtrip() {
    let dir = tempfile::tempdir_in(crate::test_root()).unwrap();
    let root = dir.path();
    let raw = vec![73u8; 65536];
    let mut enc = flate2::write::ZlibEncoder::new(vec![], Default::default());
    enc.write_all(&raw).unwrap();
    let mut file = enc.finish().unwrap();
    let mut data = vec![0; 284];
    data[..4].copy_from_slice(b"mish");
    data[23] = 128;
    data[203] = 2;
    data[204..208].copy_from_slice(&0x80000005u32.to_be_bytes());
    data[227] = 128;
    data[236..244].copy_from_slice(&(file.len() as u64).to_be_bytes());
    data[244..248].fill(255);
    let mut record = plist::Dictionary::new();
    record.insert("Data".into(), plist::Value::Data(data));
    let mut resource = plist::Dictionary::new();
    resource.insert("blkx".into(), plist::Value::Array(vec![record.into()]));
    let mut tree = plist::Dictionary::new();
    tree.insert("resource-fork".into(), resource.into());
    let off = file.len() as u64;
    plist::to_writer_xml(&mut file, &tree).unwrap();
    let mut t = [0u8; 512];
    t[..4].copy_from_slice(b"koly");
    t[10] = 2;
    t[499] = 128;
    for (p, v) in [(32, off), (216, off), (224, file.len() as u64 - off)] {
        t[p..p + 8].copy_from_slice(&v.to_be_bytes())
    }
    file.extend(t);
    let path = root.join("in.dmg");
    std::fs::write(&path, &file).unwrap();
    let task = Task {
        state: Default::default(),
        tx: mpsc::sync_channel(10).0,
        seen: Default::default(),
        extra: 0,
    };
    task.dmg(&path, &root.join("out.img")).unwrap();
    assert_eq!(std::fs::read(root.join("out.img")).unwrap(), raw);
    file[0] ^= 255;
    std::fs::write(&path, file).unwrap();
    assert!(task.dmg(&path, &root.join("bad.img")).is_err());
    assert!(!root.join("bad.img").exists());
    if let Some(dir) = std::env::var_os("RESCATA_DMG_FIXTURES") {
        for name in ["image.dmg", "lzfse.dmg"] {
            let out = root.join(name);
            let src = PathBuf::from(&dir);
            task.dmg(&src.join(name), &out).unwrap();
            assert_eq!(
                std::fs::read(out).unwrap(),
                std::fs::read(src.join("image.img")).unwrap()
            )
        }
    }
}
