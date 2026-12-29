use super::*;
use std::collections::{BTreeMap, HashMap};

// Only compare versions of the same APFS tree node within the same container.
fn intact(page: &[u8]) -> bool {
    let modulus = u32::MAX as u64;
    let (mut sum, mut weighted) = (0u64, 0u64);
    for word in page[8..].as_chunks::<4>().0 {
        sum += le32(word, 0);
        weighted += sum;
    }
    let low = modulus - (sum + weighted) % modulus;
    let high = modulus - (sum + low) % modulus;
    le64(page, 0) == low | (high << 32)
}
fn inode(data: &[u8]) -> Option<(u64, String, u64)> {
    if data.len() < 96
        || le16(data, 80) & 0xf000 != 0x8000
        || le32(data, 68) & 32 != 0
        || le64(data, 48) & 0x200 != 0
    {
        return None;
    }
    let count = le16(data, 92) as usize;
    let mut at = 96 + 4 * count;
    let mut name = None;
    let mut size = None;
    if at > data.len() {
        return None;
    }
    for i in 0..count {
        let d = 96 + i * 4;
        let n = le16(data, d + 2) as usize;
        let v = data.get(at..at + n)?;
        match data[d] {
            4 => name = Some(std::str::from_utf8(v.strip_suffix(&[0])?).ok()?),
            8 if n >= 8 => size = Some(le64(v, 0)),
            _ => {}
        }
        at += n.next_multiple_of(8)
    }
    let s = name?;
    if s.is_empty() || s.contains(['/', '\0']) || matches!(s, "." | "..") {
        return None;
    }
    Some((le64(data, 8), safe_name(s), size?))
}
fn parse(page: &[u8], base: u64, span: u64) -> Option<Vec<Item>> {
    let bs = page.len() as u64;
    let count = le32(page, 36) as usize;
    let table = 56 + le16(page, 40) as usize;
    let keys = table + le16(page, 42) as usize;
    let end = page.len() - if le16(page, 32) & 1 != 0 { 40 } else { 0 };
    if keys > end || count > (keys - table) / 8 {
        return None;
    }
    let mut files = vec![];
    let mut runs = HashMap::<u64, BTreeMap<u64, (u64, u64)>>::new();
    for i in 0..count {
        let d = table + i * 8;
        let key = keys + le16(page, d) as usize;
        let at = end.checked_sub(le16(page, d + 4) as usize)?;
        let stop = at + le16(page, d + 6) as usize;
        let keyend = key + le16(page, d + 2) as usize;
        if keyend > at || keyend < key + 8 || stop > end {
            return None;
        }
        let value = &page[at..stop];
        let id = le64(page, key);
        match id >> 60 {
            3 => {
                if let Some(file) = inode(value) {
                    files.push(file)
                }
            }
            8 if keyend - key == 16 && value.len() >= 24 => {
                let len = le64(value, 0);
                let block = le64(value, 8);
                if len >> 56 != 0
                    || len == 0
                    || block == 0
                    || !len.is_multiple_of(bs)
                    || le64(value, 16) != 0
                {
                    continue;
                }
                let pos = block.checked_mul(bs)?;
                if pos.checked_add(len)? > span {
                    continue;
                }
                if runs
                    .entry(id & 0x0fff_ffff_ffff_ffff)
                    .or_default()
                    .insert(le64(page, key + 8), (base + pos, len))
                    .is_some()
                {
                    return None;
                }
            }
            _ => {}
        }
    }
    let mut items = vec![];
    for (stream, name, len) in files {
        if len == 0 || len > span {
            continue;
        }
        let Some(parts) = runs.get(&stream) else {
            continue;
        };
        let mut offset = 0;
        let mut data = vec![];
        for (&logical, &(pos, n)) in parts {
            if logical != offset || offset == len {
                break;
            }
            let take = n.min(len - offset);
            data.push((pos, take));
            offset += take
        }
        if offset == len {
            items.push(Item {
                name,
                pos: data[0].0,
                len,
                status: 5,
                record: Record::Historical {
                    transaction: le64(page, 16),
                    parts: data,
                },
            })
        }
    }
    Some(items)
}
impl Task {
    pub(super) fn past(&mut self, m: &mut Media) -> io::Result<String> {
        let mut count = 0;
        for base in Self::bases(m)? {
            if m.len.saturating_sub(base) < 4096 {
                continue;
            }
            let head = m.bytes::<48>(base)?;
            if &head[32..36] != b"NXSB" {
                continue;
            }
            let bs = le32(&head, 36);
            if !(4096..=65536).contains(&bs) || !bs.is_power_of_two() {
                continue;
            }
            let Some(span) = le64(&head, 40).checked_mul(bs) else {
                continue;
            };
            if span > m.len - base || span < bs {
                continue;
            }
            let mut buf = vec![0; CHUNK];
            m.get(base, &mut buf[..bs as usize])?;
            if !intact(&buf[..bs as usize]) {
                continue;
            }
            count += 1;
            let mut versions = HashMap::<u64, (u64, Vec<u64>)>::new();
            let mut at = 0;
            let mut nodes = 0;
            while at < span {
                self.check()?;
                let n = (span - at).min(CHUNK as u64) as usize;
                m.get(base + at, &mut buf[..n])?;
                for (i, p) in buf[..n].chunks_exact(bs as usize).enumerate() {
                    if !matches!(le16(p, 24), 2 | 3)
                        || le32(p, 28) != 14
                        || le16(p, 26) & 0x1000 != 0
                        || le16(p, 32) & 6 != 2
                        || le16(p, 34) != 0
                        || !intact(p)
                    {
                        continue;
                    }
                    nodes += 1;
                    if nodes > 1000000 {
                        return Err(err("Demasiados nodos APFS. Analiza una partición menor."));
                    }
                    let (latest, positions) = versions.entry(le64(p, 8)).or_default();
                    *latest = (*latest).max(le64(p, 16));
                    positions.push(base + at + i as u64 * bs);
                }
                at += n as u64;
                self.send(Event::Progress(at, span))
            }
            let mut old = vec![];
            for (latest, positions) in versions.into_values().filter(|(_, v)| v.len() > 1) {
                for pos in positions {
                    old.push((pos, latest))
                }
            }
            old.sort_unstable();
            for (pos, latest) in old {
                self.check()?;
                let page = &mut buf[..bs as usize];
                m.get(pos, page)?;
                if le64(page, 16) >= latest || !intact(page) {
                    continue;
                }
                if let Some(items) = parse(page, base, span) {
                    for i in items {
                        self.found(i)?
                    }
                }
            }
        }
        if count == 0 {
            return Err(err(
                "No se encontró un contenedor APFS con cabecera válida.",
            ));
        }
        Ok(format!(
            "{} candidatos históricos · comprueba el contenido",
            self.seen.len()
        ))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn fix(b: &mut [u8]) {
        let mut a = 0u64;
        let mut t = 0u64;
        for w in b[8..].as_chunks::<4>().0 {
            a += le32(w, 0);
            t += a
        }
        let m = 0xffffffff;
        b[..4].copy_from_slice(&((m - (a + t) % m) as u32).to_le_bytes());
        b[4..8].copy_from_slice(
            &((m - t % m) as u32)
                .wrapping_neg()
                .wrapping_sub(1)
                .to_le_bytes(),
        );
        assert!(intact(b))
    }
    #[test]
    fn history() {
        let mut raw = vec![0; 4096 * 7];
        raw[32..36].copy_from_slice(b"NXSB");
        raw[37] = 16;
        raw[40] = 7;
        fix(&mut raw[..4096]);
        for v in [1, 2] {
            let b = &mut raw[v * 4096..(v + 1) * 4096];
            b[8] = 42;
            b[16] = v as u8;
            b[24] = 3;
            b[28] = 14;
            b[32] = 2;
            if v == 1 {
                b[36] = 3;
                b[42] = 24;
                for (i, r) in [[0u16, 8, 128, 120], [8, 16, 152, 24], [24, 16, 176, 24]]
                    .iter()
                    .enumerate()
                {
                    for (j, w) in r.iter().enumerate() {
                        let p = 56 + i * 8 + j * 2;
                        b[p..p + 2].copy_from_slice(&w.to_le_bytes())
                    }
                }
                b[80] = 12;
                b[87] = 0x30;
                b[88] = 12;
                b[95] = 0x80;
                b[104] = 12;
                b[111] = 0x80;
                b[113] = 16;
                let ino = &mut b[3968..];
                ino[8] = 12;
                ino[81] = 128;
                ino[92] = 2;
                ino[96] = 4;
                ino[98] = 6;
                ino[100] = 8;
                ino[102] = 8;
                ino[104..109].copy_from_slice(b"a.txt");
                ino[112] = 4;
                ino[113] = 16;
                b[3945] = 16;
                b[3952] = 5;
                b[3921] = 16;
                b[3928] = 4;
            }
            fix(b)
        }
        raw[5 * 4096..6 * 4096].fill(42);
        raw[4 * 4096..4 * 4096 + 4].copy_from_slice(b"done");
        let d = tempfile::tempdir_in(crate::test_root()).unwrap();
        let path = d.path().join("history.img");
        std::fs::write(&path, &raw).unwrap();
        let s = Source::image(path.clone()).unwrap();
        let (tx, rx) = mpsc::sync_channel(10);
        let mut task = Task {
            state: Default::default(),
            tx,
            seen: Default::default(),
            extra: 0,
        };
        task.run(&s, Work::Scan(5)).unwrap();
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
        let file = d.path().join(item.relative());
        task.run(
            &s,
            Work::Recover(
                d.path().into(),
                vec![item],
                s.open().unwrap().stamp().unwrap(),
            ),
        )
        .unwrap();
        assert_eq!(
            std::fs::read(file).unwrap(),
            [vec![42; 4096], b"done".to_vec()].concat()
        );
        raw[4190] ^= 1;
        std::fs::write(path, raw).unwrap();
        task.seen.clear();
        task.run(&s, Work::Scan(5)).unwrap();
        assert!(task.seen.is_empty());
    }
}
