use super::*;
use std::collections::BTreeMap;

fn be(b: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(..4)?.try_into().ok()?))
}
fn children(mut b: &[u8]) -> Option<Vec<(&[u8], &[u8])>> {
    let mut list = vec![];
    while !b.is_empty() {
        let n = be(b)? as usize;
        if n < 8 || n > b.len() || list.len() >= 4096 {
            return None;
        }
        list.push((&b[4..8], &b[8..n]));
        b = &b[n..];
    }
    Some(list)
}
fn tracks(body: &[u8]) -> Option<Vec<u32>> {
    let (_, mvex) = children(body)?.into_iter().find(|(t, _)| *t == b"mvex")?;
    let mut ids = vec![];
    for (tag, data) in children(mvex)? {
        if tag == b"trex" {
            ids.push(be(data.get(4..)?)?)
        }
    }
    if ids.is_empty() || ids.len() > 64 {
        return None;
    }
    // Check an AVC parameter set when an avcC configuration is present.
    if let Some(i) = memchr::memmem::find(body, b"avcC") {
        let cfg = body.get(i + 4..)?;
        if *cfg.first()? == 1 && cfg.get(5)? & 31 != 0 {
            let first = *cfg.get(8)?;
            if first & 128 != 0 || first & 31 != 7 {
                return None;
            }
        }
    }
    Some(ids)
}
fn sequence(body: &[u8], tracks: &[u32]) -> Option<u32> {
    let mut seq = None;
    let mut found = false;
    for (kind, b) in children(body)? {
        if kind == b"mfhd" {
            seq = Some(be(b.get(4..)?)?)
        }
        if kind == b"traf" {
            let boxes = children(b)?;
            let (_, tfhd) = boxes.iter().find(|(t, _)| *t == b"tfhd")?;
            // Absolute base offsets would point to the wrong file after relocation.
            if be(tfhd)? & 1 != 0
                || !tracks.contains(&be(tfhd.get(4..)?)?)
                || !boxes.iter().any(|(t, x)| *t == b"trun" && x.len() >= 8)
            {
                return None;
            }
            found = true;
        }
    }
    seq.filter(|v| found && *v != 0)
}
fn header(m: &mut Media, p: u64) -> io::Result<([u8; 4], u64)> {
    if m.len.saturating_sub(p) < 8 {
        return Ok(([0; 4], 0));
    }
    let h = m.bytes::<8>(p)?;
    let len = be(&h).unwrap() as u64;
    if len < 8 || len > m.len - p {
        return Ok(([0; 4], 0));
    }
    Ok((h[4..].try_into().unwrap(), len))
}
#[derive(Default)]
struct Stream {
    start: u64,
    header: u64,
    ids: Vec<u32>,
    parts: BTreeMap<u32, (u64, u64)>,
    ambiguous: bool,
}
impl Stream {
    fn emit(&self, task: &mut Task) -> io::Result<()> {
        if self.ambiguous || self.parts.is_empty() || self.parts.len() > 65535 {
            return Ok(());
        }
        let mut parts = vec![(self.start, self.header)];
        for (i, (&seq, &span)) in self.parts.iter().enumerate() {
            if seq != i as u32 + 1 {
                return Ok(());
            }
            parts.push(span);
        }
        let item = Item {
            name: format!("Video_{:X}_{}-fragmentos.mp4", self.start, parts.len() - 1),
            pos: self.start,
            len: parts.iter().map(|p| p.1).sum(),
            status: 2,
            record: Record::Video { parts },
        };
        task.found(item)
    }
}
impl Task {
    pub(super) fn video(&mut self, m: &mut Media) -> io::Result<()> {
        let ac = aho_corasick::AhoCorasick::new([b"ftyp", b"moof"]).unwrap();
        let mut data = vec![0; CHUNK + 3];
        let mut base = 0;
        let mut skip = 0;
        let mut stream = Stream::default();
        while base < m.len {
            self.check()?;
            let n = (m.len - base).min(data.len() as u64) as usize;
            m.get(base, &mut data[..n])?;
            for hit in ac.find_iter(&data[..n]) {
                let Some(pos) = (base + hit.start() as u64).checked_sub(4) else {
                    continue;
                };
                if pos < skip {
                    continue;
                }
                self.check()?;
                let (tag, size) = header(m, pos)?;
                if tag == *b"ftyp" && (16..=4096).contains(&size) {
                    stream.emit(self)?;
                    stream = Stream::default();
                    let at = pos + size;
                    let (kind, len) = header(m, at)?;
                    if kind != *b"moov" || len > 16 * 1048576 {
                        continue;
                    }
                    let mut b = vec![0; len as usize - 8];
                    m.get(at + 8, &mut b)?;
                    if let Some(ids) = tracks(&b) {
                        stream = Stream {
                            start: pos,
                            header: size + len,
                            ids,
                            ..Default::default()
                        };
                        skip = at + len;
                    }
                } else if tag == *b"moof" && !stream.ids.is_empty() && size <= 4 * 1048576 {
                    let (kind, len) = header(m, pos + size)?;
                    if kind != *b"mdat" || len <= 8 {
                        continue;
                    }
                    let mut b = vec![0; size as usize - 8];
                    m.get(pos + 8, &mut b)?;
                    if let Some(seq) = sequence(&b, &stream.ids) {
                        if stream.parts.len() >= 65535
                            || stream.parts.insert(seq, (pos, size + len)).is_some()
                        {
                            stream.ambiguous = true
                        }
                        skip = pos + size + len;
                    }
                }
            }
            base = (base + CHUNK as u64).max(skip);
            self.send(Event::Progress(base.min(m.len), m.len))
        }
        stream.emit(self)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn atom(tag: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [&((body.len() + 8) as u32).to_be_bytes()[..], tag, body].concat()
    }
    fn fragment(seq: u32) -> Vec<u8> {
        let fields = [&[0; 4][..], &seq.to_be_bytes()].concat();
        let traf = [
            atom(b"tfhd", &[0, 2, 0, 0, 0, 0, 0, 1]),
            atom(b"trun", &[0; 8]),
        ]
        .concat();
        [
            atom(
                b"moof",
                &[atom(b"mfhd", &fields), atom(b"traf", &traf)].concat(),
            ),
            atom(b"mdat", &[seq as u8; 32]),
        ]
        .concat()
    }
    #[test]
    fn reassemble() {
        let init = [
            atom(b"ftyp", b"isom0000"),
            atom(
                b"moov",
                &atom(b"mvex", &atom(b"trex", &[0, 0, 0, 0, 0, 0, 0, 1])),
            ),
        ]
        .concat();
        let (first, second) = (fragment(1), fragment(2));
        let input = [
            vec![0; CHUNK - 6],
            init.clone(),
            second.clone(),
            vec![1; 101],
            first.clone(),
        ]
        .concat();
        let expected = [init, first, second].concat();
        restore(&input, &expected);
    }
    fn restore(input: &[u8], expected: &[u8]) {
        let d = tempfile::tempdir_in(crate::test_root()).unwrap();
        let path = d.path().join("card.img");
        std::fs::write(&path, input).unwrap();
        let src = Source::image(path).unwrap();
        let (tx, rx) = mpsc::sync_channel(64);
        let mut t = Task {
            state: Default::default(),
            tx,
            seen: Default::default(),
            extra: 0,
        };
        t.run(&src, Work::Scan(4)).unwrap();
        let item = rx
            .try_iter()
            .find_map(|e| {
                if let Event::Found(i) = e {
                    Some(i)
                } else {
                    None
                }
            })
            .unwrap();
        let file = d.path().join(&item.name);
        t.run(
            &src,
            Work::Recover(
                d.path().into(),
                vec![item],
                src.open().unwrap().stamp().unwrap(),
            ),
        )
        .unwrap();
        assert_eq!(std::fs::read(file).unwrap(), expected)
    }
    #[test]
    fn camera_fixture() {
        if let Some(path) = std::env::var_os("RESCATA_VIDEO_FIXTURE") {
            let raw = std::fs::read(path).unwrap();
            let mut off = 0;
            let mut init = vec![];
            let mut chunks = vec![];
            while off < raw.len() {
                let n = be(&raw[off..]).unwrap() as usize;
                assert!(n >= 8);
                match &raw[off + 4..off + 8] {
                    b"ftyp" | b"moov" => init.extend_from_slice(&raw[off..off + n]),
                    b"moof" => chunks.push(raw[off..off + n].to_vec()),
                    b"mdat" => chunks
                        .last_mut()
                        .unwrap()
                        .extend_from_slice(&raw[off..off + n]),
                    _ => {}
                }
                off += n;
            }
            assert!(chunks.len() > 1);
            let expected = [init.clone(), chunks.concat()].concat();
            for c in chunks.iter().rev() {
                init.extend_from_slice(&[0; 512]);
                init.extend_from_slice(c)
            }
            restore(&init, &expected)
        }
    }
}

fn vint(b: &[u8]) -> Option<(usize, u64)> {
    let width = b.first()?.leading_zeros() as usize + 1;
    if width > 8 {
        return None;
    }
    let bytes = b.get(..width)?;
    let mut value = (bytes[0] & (0xffu16 >> width) as u8) as u64;
    for &byte in &bytes[1..] {
        value = (value << 8) | byte as u64
    }
    (value != (1u64 << (width * 7)) - 1).then_some((width, value))
}
pub(super) fn ebml(m: &mut Media, p: u64) -> io::Result<Option<(&'static str, u64)>> {
    let mut b = vec![0; (m.len - p).min(8192) as usize];
    m.get(p, &mut b)?;
    let Some((w, n)) = vint(&b[4..]) else {
        return Ok(None);
    };
    if n > 4096 {
        return Ok(None);
    }
    let start = 4 + w;
    let end = start + n as usize;
    if end + 12 > b.len() || &b[end..end + 4] != b"\x18\x53\x80\x67" {
        return Ok(None);
    }
    let mut at = start;
    let mut kind = None;
    while at < end {
        let width = b[at].leading_zeros() as usize + 1;
        if width > 4 || at + width >= end {
            return Ok(None);
        }
        let id = &b[at..at + width];
        at += width;
        let Some((width, size)) = vint(&b[at..end]) else {
            return Ok(None);
        };
        at += width;
        if size > (end - at) as u64 {
            return Ok(None);
        }
        if id == b"\x42\x82" {
            kind = match &b[at..at + size as usize] {
                b"webm" => Some("webm"),
                b"matroska" => Some("mkv"),
                _ => None,
            }
        }
        at += size as usize
    }
    let Some((width, size)) = vint(&b[end + 4..]) else {
        return Ok(None);
    };
    let total = size + (end + 4 + width) as u64;
    if total > m.len - p || size < 8 {
        return Ok(None);
    }
    Ok(kind.map(|k| (k, total)))
}
impl Task {
    pub(super) fn transport(
        &mut self,
        m: &mut Media,
        buf: &[u8],
        base: u64,
        skip: &mut u64,
    ) -> io::Result<()> {
        for i in memchr::memchr_iter(0x47, &buf[..buf.len().min(CHUNK)]) {
            let sync = base + i as u64;
            if sync < *skip {
                continue;
            }
            for step in [188usize, 192] {
                if buf.get(i + step) != Some(&71)
                    || buf.get(i + step * 2) != Some(&71)
                    || buf.get(i + step * 3) != Some(&71)
                {
                    continue;
                }
                let prefix = step - 188;
                let Some(pos) = sync.checked_sub(prefix as u64) else {
                    continue;
                };
                let mut at = sync;
                let mut packets = 0u64;
                while m.len - at >= 188 {
                    if packets.is_multiple_of(1024) {
                        self.check()?
                    }
                    let h = m.bytes::<4>(at)?;
                    if h[0] != 71 || h[3] & 0x30 == 0 {
                        break;
                    }
                    packets += 1;
                    if m.len - at < step as u64 {
                        break;
                    }
                    at += step as u64;
                }
                if packets >= 8 {
                    let len = packets * step as u64;
                    let ext = if prefix > 0 { "m2ts" } else { "ts" };
                    self.found(Item {
                        record: Record::Raw,
                        name: format!("Archivo_{pos:08X}.{ext}"),
                        pos,
                        len,
                        status: 2,
                    })?;
                    *skip = pos + len;
                    break;
                }
            }
        }
        Ok(())
    }
}
#[cfg(test)]
#[test]
fn more_formats() {
    for kind in ["ts", "m2ts", "webm", "mkv"] {
        let mut b = vec![0; CHUNK - 2];
        let pos = b.len();
        if kind.ends_with("ts") {
            for _ in 0..15 {
                if kind == "m2ts" {
                    b.extend([0; 4])
                }
                b.extend([71, 64, 0, 16]);
                b.extend([0; 184])
            }
        } else {
            let tag = if kind == "mkv" { "matroska" } else { "webm" };
            b.extend([
                26,
                69,
                223,
                163,
                131 + tag.len() as u8,
                66,
                130,
                128 + tag.len() as u8,
            ]);
            b.extend(tag.as_bytes());
            b.extend([24, 83, 128, 103, 144]);
            b.extend([0; 16])
        }
        let len = b.len() - pos;
        b.extend([0; 50]);
        let dir = tempfile::tempdir_in(crate::test_root()).unwrap();
        let p = dir.path().join("card.img");
        std::fs::write(&p, b).unwrap();
        let job = start(Source::image(p).unwrap(), Work::Scan(2));
        let found = job
            .rx
            .iter()
            .find_map(|e| {
                if let Event::Found(i) = e {
                    Some(i)
                } else {
                    None
                }
            })
            .unwrap();
        assert_eq!(
            (found.ext(), found.pos, found.len),
            (kind.to_string(), pos as u64, len as u64)
        );
    }
}
