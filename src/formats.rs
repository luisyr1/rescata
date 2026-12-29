use super::*;
use std::io::{BufReader, Read};

pub(super) const MAGIC: &[&[u8]] = &[
    b"ustar",
    b"7z\xbc\xaf\x27\x1c",
    b"\x1f\x8b\x08",
    b"Rar!\x1a\x07\0",
    b"MSCF",
    b"{\\rtf",
    b"SQLite format 3\0",
    b"icns",
    b"MThd",
    b"FLV\x01",
    b"OggS\x00\x02",
    b"FORM",
    b".snd",
    b"caff\0\x01",
    b"AT&TFORM",
    b"8BPS\0\x01",
    b"\xfd7zXZ\0",
];
fn be16(b: &[u8], p: usize) -> u64 {
    u16::from_be_bytes(b[p..p + 2].try_into().unwrap()) as u64
}
fn octal(buf: &[u8]) -> Option<u64> {
    let s = std::str::from_utf8(buf).ok()?.trim_matches([' ', '\0']);
    u64::from_str_radix(s, 8).ok()
}
struct Input<'a> {
    m: &'a mut Media,
    offset: u64,
    remaining: u64,
    task: &'a Task,
    failure: Option<io::Error>,
}
impl Read for Input<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.remaining.min(buf.len() as u64) as usize;
        if let Err(e) = self
            .task
            .check()
            .and_then(|_| self.m.get(self.offset, &mut buf[..n]))
        {
            self.failure = Some(e);
            return Err(err("Error de lectura."));
        }
        self.remaining -= n as u64;
        self.offset += n as u64;
        Ok(n)
    }
}
impl Task {
    fn gzip(&self, m: &mut Media, p: u64) -> io::Result<Option<u64>> {
        let remaining = (m.len - p).min(LIMIT);
        let mut source = BufReader::with_capacity(
            32768,
            Input {
                m,
                remaining,
                offset: p,
                task: self,
                failure: None,
            },
        );
        let mut decoder = flate2::bufread::GzDecoder::new(&mut source);
        let mut output = 0;
        let mut buf = [0; 16384];
        let ok = loop {
            self.check()?;
            match decoder.read(&mut buf) {
                Ok(0) => break true,
                Ok(n) => {
                    output += n as u64;
                    if output > LIMIT {
                        break false;
                    }
                }
                Err(_) => break false,
            }
        };
        drop(decoder);
        if let Some(e) = source.get_mut().failure.take() {
            return Err(e);
        }
        Ok(ok.then(|| source.get_ref().offset - p - source.buffer().len() as u64))
    }
    fn tar(&self, m: &mut Media, p: u64) -> io::Result<Option<u64>> {
        let mut q = p;
        for _ in 0..100000 {
            self.check()?;
            if m.len - q < 512 {
                break;
            }
            let b = m.bytes::<512>(q)?;
            if b == [0; 512] {
                if q > p && m.len - q >= 1024 && m.bytes::<512>(q + 512)? == [0; 512] {
                    return Ok(Some(q + 1024 - p));
                }
                break;
            }
            if &b[257..262] != b"ustar" {
                break;
            }
            let sum = b
                .iter()
                .enumerate()
                .map(|(i, &c)| {
                    if (148..156).contains(&i) {
                        32
                    } else {
                        c as u64
                    }
                })
                .sum::<u64>();
            if octal(&b[148..156]) != Some(sum) {
                break;
            }
            let Some(size) = octal(&b[124..136]) else {
                break;
            };
            let len = 512 + size.next_multiple_of(512);
            if len > m.len - q {
                break;
            }
            q += len;
        }
        Ok(None)
    }
    fn ogg(&self, m: &mut Media, p: u64) -> io::Result<Option<(&'static str, u64)>> {
        let mut q = p;
        let mut stream = 0;
        let mut ext = "ogg";
        let mut page = vec![0; 65307];
        for seq in 0..1000000 {
            self.check()?;
            if m.len - q < 27 {
                break;
            }
            let h = m.bytes::<27>(q)?;
            if &h[..5] != b"OggS\0" || le32(&h, 18) != seq || h[5] & 0xf8 != 0 {
                break;
            }
            let segments = h[26] as usize;
            let header = 27 + segments;
            if m.len - q < header as u64 {
                break;
            }
            m.get(q, &mut page[..header])?;
            let n = header + page[27..header].iter().map(|&v| v as usize).sum::<usize>();
            if n as u64 > m.len - q {
                break;
            }
            m.get(q, &mut page[..n])?;
            if seq == 0 {
                stream = le32(&h, 14);
                if page[header..n].starts_with(b"OpusHead") {
                    ext = "opus"
                }
                if page[header..n].starts_with(b"\x80theora") {
                    ext = "ogv"
                }
            }
            if le32(&h, 14) != stream {
                break;
            }
            page[22..26].fill(0);
            let mut crc = 0u32;
            for &byte in &page[..n] {
                crc ^= (byte as u32) << 24;
                for _ in 0..8 {
                    crc = if crc >> 31 != 0 {
                        (crc << 1) ^ 0x04c11db7
                    } else {
                        crc << 1
                    }
                }
            }
            if crc as u64 != le32(&h, 22) {
                break;
            }
            q += n as u64;
            if h[5] & 4 != 0 {
                return Ok(Some((ext, q - p)));
            }
        }
        Ok(None)
    }
    fn xz(&self, m: &mut Media, p: u64) -> io::Result<Option<u64>> {
        let head = m.bytes::<12>(p)?;
        if crc32fast::hash(&head[6..8]) as u64 != le32(&head, 8) {
            return Ok(None);
        }
        let end = p + (m.len - p).min(LIMIT);
        let mut q = p + 30;
        let needle = [head[6], head[7], b'Y', b'Z'];
        for _ in 0..128 {
            if q >= end {
                break;
            }
            let Some(marker) = self.marker(m, q, end, &needle)? else {
                break;
            };
            q = marker + 1;
            let f = m.bytes::<12>(marker - 8)?;
            let index = (le32(&f, 4) + 1) * 4;
            if index > marker - 8 - p - 12
                || !(8..=4 * 1048576).contains(&index)
                || crc32fast::hash(&f[4..10]) as u64 != le32(&f, 0)
            {
                continue;
            }
            let mut b = vec![0; index as usize];
            m.get(marker - 8 - index, &mut b)?;
            if b[0] == 0 && crc32fast::hash(&b[..b.len() - 4]) as u64 == le32(&b, b.len() - 4) {
                return Ok(Some(marker + 4 - p));
            }
        }
        Ok(None)
    }
    fn rtf(&self, m: &mut Media, p: u64) -> io::Result<Option<u64>> {
        let limit = (m.len - p).min(16 * 1048576);
        let mut depth = 0u32;
        let mut escape = false;
        let mut b = [0; 8192];
        let mut at = 0;
        while at < limit {
            self.check()?;
            let n = (limit - at).min(b.len() as u64) as usize;
            m.get(p + at, &mut b[..n])?;
            for &byte in &b[..n] {
                at += 1;
                if escape {
                    escape = false;
                    continue;
                }
                match byte {
                    0 => return Ok(None),
                    b'\\' => escape = true,
                    b'{' => depth += 1,
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            return Ok(Some(at));
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(None)
    }
    pub(super) fn more(
        &self,
        m: &mut Media,
        id: usize,
        p: u64,
    ) -> io::Result<Option<(&'static str, u64)>> {
        let left = m.len - p;
        let mut b = [0; 100];
        m.get(p, &mut b[..left.min(100) as usize])?;
        let result = match id {
            0 => return Ok(self.tar(m, p)?.map(|n| ("tar", n))),
            1 if left >= 32 && b[6] == 0 && crc32fast::hash(&b[12..32]) as u64 == le32(&b, 8) => {
                let offset = le64(&b, 12);
                let size = le64(&b, 20);
                if offset > left - 32 || size > left - 32 - offset || size > 16 * 1048576 {
                    return Ok(None);
                }
                let mut header = vec![0; size as usize];
                m.get(p + 32 + offset, &mut header)?;
                if crc32fast::hash(&header) as u64 != le32(&b, 28) {
                    return Ok(None);
                }
                ("7z", 32 + offset + size)
            }
            2 if b[3] & 0xe0 == 0 => return Ok(self.gzip(m, p)?.map(|n| ("gz", n))),
            3 if b[9] == 0x73 => {
                let mut at = 7;
                for _ in 0..100000 {
                    self.check()?;
                    if left - at < 7 {
                        break;
                    }
                    let h = m.bytes::<7>(p + at)?;
                    let n = le16(&h, 5);
                    if n < 7 || n > left - at || !(0x73..=0x7b).contains(&h[2]) {
                        break;
                    }
                    let mut data = vec![0; n as usize];
                    m.get(p + at, &mut data)?;
                    if crc32fast::hash(&data[2..]) as u16 != le16(&h, 0) as u16 {
                        break;
                    }
                    let size = if h[2] == 0x74 || le16(&h, 3) & 0x8000 != 0 {
                        if n < 11 || h[2] == 0x74 && le16(&h, 3) & 0x100 != 0 {
                            break;
                        }
                        le32(&data, 7)
                    } else {
                        0
                    };
                    if size > left - at - n {
                        break;
                    }
                    at += n + size;
                    if h[2] == 0x7b {
                        return Ok(Some(("rar", at)));
                    }
                }
                return Ok(None);
            }
            4 if left >= 36
                && le32(&b, 4) == 0
                && le32(&b, 8) >= 36
                && le32(&b, 16) < le32(&b, 8)
                && b[25] == 1
                && le16(&b, 26) > 0 =>
            {
                ("cab", le32(&b, 8))
            }
            5 if b[5].is_ascii_digit() => return Ok(self.rtf(m, p)?.map(|n| ("rtf", n))),
            6 if left >= 100
                && matches!(b[18], 1 | 2)
                && matches!(b[19], 1 | 2)
                && b[21..24] == [64, 32, 32] =>
            {
                let unit = match be16(&b, 16) {
                    1 => 65536,
                    n if n >= 512 && n.is_power_of_two() => n,
                    _ => return Ok(None),
                };
                let pages = be32(&b, 28);
                if pages == 0 || be32(&b, 24) != be32(&b, 92) {
                    return Ok(None);
                }
                ("sqlite", unit * pages)
            }
            7 if be32(&b, 4) >= 17 && be32(&b, 4) <= left => {
                let mut q = 8;
                let len = be32(&b, 4);
                while q < len {
                    self.check()?;
                    if len - q < 8 {
                        return Ok(None);
                    }
                    let n = be32(&m.bytes::<8>(p + q)?, 4);
                    if n < 8 || n > len - q {
                        return Ok(None);
                    }
                    q += n;
                }
                ("icns", len)
            }
            8 if be32(&b, 4) == 6 && be16(&b, 8) <= 2 && be16(&b, 10) > 0 && be16(&b, 12) != 0 => {
                let mut at = 14;
                for _ in 0..be16(&b, 10) {
                    self.check()?;
                    if at + 8 > left {
                        return Ok(None);
                    }
                    let h = m.bytes::<8>(p + at)?;
                    if &h[..4] != b"MTrk" {
                        return Ok(None);
                    }
                    at += 8 + be32(&h, 4);
                }
                ("mid", at)
            }
            9 if b[4] & 0xfa == 0 && b[4] != 0 && be32(&b, 5) == 9 && be32(&b, 9) == 0 => {
                let mut at = 13;
                let mut media = false;
                while at + 15 <= left {
                    self.check()?;
                    let tag = m.bytes::<11>(p + at)?;
                    if !matches!(tag[0], 8 | 9 | 18) || tag[8..11] != [0; 3] {
                        break;
                    }
                    let len = (be32(&tag, 0) & 0xffffff) + 11;
                    if at + len + 4 > left || be32(&m.bytes::<4>(p + at + len)?, 0) != len {
                        break;
                    }
                    at += len + 4;
                    media |= tag[0] != 18;
                }
                if !media {
                    return Ok(None);
                }
                ("flv", at)
            }
            10 => return self.ogg(m, p),
            11 if matches!(&b[8..12], b"AIFF" | b"AIFC") && be32(&b, 4) >= 18 => {
                ("aiff", 8 + be32(&b, 4))
            }
            12 if be32(&b, 4) >= 24
                && be32(&b, 8) != 0xffffffff
                && (1..=27).contains(&be32(&b, 12))
                && (1..=256).contains(&be32(&b, 20))
                && be32(&b, 4) + be32(&b, 8) >= 111 =>
            {
                ("au", be32(&b, 4) + be32(&b, 8))
            }
            13 if &b[8..12] == b"desc" && b[12..20] == 32u64.to_be_bytes() => {
                let mut at = 52;
                while at + 12 <= left {
                    self.check()?;
                    let h = m.bytes::<12>(p + at)?;
                    let size = u64::from_be_bytes(h[4..].try_into().unwrap());
                    if size > left - at - 12 {
                        break;
                    }
                    at += 12 + size;
                    if &h[..4] == b"data" && size >= 4 {
                        return Ok(Some(("caf", at)));
                    }
                }
                return Ok(None);
            }
            14 if matches!(&b[12..16], b"DJVU" | b"DJVM" | b"DJVI") && be32(&b, 8) >= 4 => {
                ("djvu", 12 + be32(&b, 8))
            }
            15 if b[6..12] == [0; 6] && (1..=56).contains(&be16(&b, 12)) => {
                let (h, w, depth) = (be32(&b, 14), be32(&b, 18), be16(&b, 22));
                if !(1..=30000).contains(&h)
                    || !(1..=30000).contains(&w)
                    || !matches!(depth, 1 | 8 | 16 | 32)
                {
                    return Ok(None);
                }
                let channels = be16(&b, 12);
                let mut at = 26;
                for _ in 0..3 {
                    if at + 4 > left {
                        return Ok(None);
                    }
                    at += 4 + be32(&m.bytes::<4>(p + at)?, 0);
                }
                if at + 2 > left {
                    return Ok(None);
                }
                let compression = be16(&m.bytes::<2>(p + at)?, 0);
                at += 2;
                match compression {
                    0 => at += (w * depth).div_ceil(8) * h * channels,
                    1 => {
                        let n = h * channels * 2;
                        if n > left - at {
                            return Ok(None);
                        }
                        let mut sizes = vec![0; n as usize];
                        m.get(p + at, &mut sizes)?;
                        at += n + sizes
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .map(|b| be16(b, 0))
                            .sum::<u64>()
                    }
                    _ => return Ok(None),
                }
                ("psd", at)
            }
            16 => return Ok(self.xz(m, p)?.map(|n| ("xz", n))),
            _ => return Ok(None),
        };
        Ok((result.1 <= left).then_some(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    fn scan(entries: &[(&str, Vec<u8>)]) {
        let d = tempfile::tempdir_in(crate::test_root()).unwrap();
        let mut bytes = vec![0; CHUNK - 2];
        let mut offsets = vec![];
        for (_, data) in entries {
            offsets.push(bytes.len() as u64);
            bytes.extend(data);
            bytes.extend([0x42; 37])
        }
        let path = d.path().join("mix.img");
        fs::write(&path, &bytes).unwrap();
        let source = Source::image(path).unwrap();
        let job = start(source.clone(), Work::Scan(2));
        let mut stamp = String::new();
        let mut items = vec![];
        for e in job.rx.iter() {
            match e {
                Event::Found(i) => items.push(i),
                Event::Stamp(s) => stamp = s,
                Event::Done(r) => {
                    r.unwrap();
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(items.len(), entries.len(), "{items:?}");
        let mut results = vec![];
        for ((item, (ext, data)), pos) in items.iter().zip(entries).zip(offsets) {
            assert_eq!(item.ext(), *ext);
            assert_eq!(item.pos, pos);
            assert_eq!(item.len, data.len() as u64, "{ext}");
            results.push(d.path().join(&item.name))
        }
        let job = start(source, Work::Recover(d.path().into(), items, stamp));
        let result = job
            .rx
            .iter()
            .find_map(|e| {
                if let Event::Done(r) = e {
                    Some(r)
                } else {
                    None
                }
            })
            .unwrap();
        result.unwrap();
        for (out, (_, data)) in results.iter().zip(entries) {
            assert_eq!(fs::read(out).unwrap(), *data)
        }
    }
    fn gzip() -> Vec<u8> {
        let mut gz = flate2::write::GzEncoder::new(vec![], Default::default());
        gz.write_all(b"synthetic data").unwrap();
        gz.finish().unwrap()
    }
    fn archive() -> Vec<u8> {
        let mut b = vec![0; 2048];
        b[0] = b'a';
        b[124..136].copy_from_slice(b"00000000001\0");
        b[148..156].fill(32);
        b[257..263].copy_from_slice(b"ustar\0");
        b[512] = 76;
        let sum = b[..512].iter().map(|&x| x as u64).sum::<u64>();
        b[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        b
    }
    #[test]
    fn containers() {
        let mut seven = vec![0; 33];
        seven[..6].copy_from_slice(MAGIC[1]);
        seven[20] = 1;
        seven[28..32].copy_from_slice(&crc32fast::hash(&[0]).to_le_bytes());
        let crc = crc32fast::hash(&seven[12..32]);
        seven[8..12].copy_from_slice(&crc.to_le_bytes());
        let mut cab = vec![0; 64];
        cab[..4].copy_from_slice(b"MSCF");
        cab[8] = 64;
        cab[16] = 44;
        cab[25] = 1;
        cab[26] = 1;
        let mut rar = MAGIC[3].to_vec();
        for (t, n) in [(0x73, 13), (0x7b, 7)] {
            let mut h = vec![0; n];
            h[2] = t;
            h[5] = n as u8;
            let crc = crc32fast::hash(&h[2..]) as u16;
            h[..2].copy_from_slice(&crc.to_le_bytes());
            rar.extend(h);
        }
        scan(&[
            ("tar", archive()),
            ("gz", gzip()),
            ("7z", seven),
            ("rar", rar),
            ("cab", cab),
        ])
    }
    #[test]
    fn checksums_and_truncation() {
        let mut b = archive();
        b[4] = 1;
        let mut g = gzip();
        g.pop();
        b.extend(g);
        for m in MAGIC {
            b.extend(*m);
            b.extend([255; 120])
        }
        let dir = tempfile::tempdir_in(crate::test_root()).unwrap();
        let path = dir.path().join("broken");
        fs::write(&path, b).unwrap();
        let job = start(Source::image(path).unwrap(), Work::Scan(2));
        for e in job.rx.iter() {
            match e {
                Event::Found(i) => panic!("unexpected {i:?}"),
                Event::Done(r) => {
                    r.unwrap();
                    return;
                }
                _ => {}
            }
        }
        panic!("no result")
    }
    #[test]
    fn docs_and_images() {
        let d = tempfile::tempdir_in(crate::test_root()).unwrap();
        let path = d.path().join("db");
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE sample(content); INSERT INTO sample VALUES('test');")
            .unwrap();
        let mut psd = vec![0; 43];
        psd[..6].copy_from_slice(MAGIC[15]);
        psd[13] = 3;
        psd[17] = 1;
        psd[21] = 1;
        psd[23] = 8;
        psd[25] = 3;
        scan(&[
            ("sqlite", fs::read(path).unwrap()),
            ("rtf", br"{\rtf1 a {b} \{test\}}".to_vec()),
            ("djvu", b"AT&TFORM\0\0\0\x04DJVU".to_vec()),
            ("icns", b"icns\0\0\0\x11is32\0\0\0\x09x".to_vec()),
            ("psd", psd),
        ])
    }
    #[test]
    fn media() {
        let mut au = vec![0; 124];
        au[..4].copy_from_slice(b".snd");
        au[7] = 24;
        au[11] = 100;
        au[15] = 2;
        au[23] = 1;
        let mut aiff = vec![0; 38];
        aiff[..4].copy_from_slice(b"FORM");
        aiff[7] = 30;
        aiff[8..16].copy_from_slice(b"AIFFCOMM");
        let mut caf = vec![0; 72];
        caf[..6].copy_from_slice(MAGIC[13]);
        caf[8..12].copy_from_slice(b"desc");
        caf[19] = 32;
        caf[52..56].copy_from_slice(b"data");
        caf[63] = 8;
        let mut flv = vec![0; 29];
        flv[..4].copy_from_slice(MAGIC[9]);
        flv[4] = 1;
        flv[8] = 9;
        flv[13] = 9;
        flv[16] = 1;
        flv[28] = 12;
        let mid = b"MThd\0\0\0\x06\0\0\0\x01\0\x60MTrk\0\0\0\x04\0\xff\x2f\0".to_vec();
        scan(&[
            ("au", au),
            ("aiff", aiff),
            ("caf", caf),
            ("flv", flv),
            ("mid", mid),
        ])
    }
    #[test]
    fn externally_encoded() {
        if let Some(dir) = std::env::var_os("RESCATA_FORMATS") {
            let list = ["xz", "7z", "gz", "flv", "ogg", "aiff", "au", "caf", "opus"];
            let samples = list
                .into_iter()
                .map(|ext| {
                    (
                        ext,
                        fs::read(Path::new(&dir).join(format!("sample.{ext}"))).unwrap(),
                    )
                })
                .collect::<Vec<_>>();
            scan(&samples)
        }
    }
}
