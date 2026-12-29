use super::*;
#[derive(Debug, Clone, PartialEq)]
pub struct Array {
    pub paths: Vec<Option<PathBuf>>,
    pub mode: usize,
    pub chunk: usize,
    pub spans: Vec<Option<(u64, u64)>>,
    uuid: [u8; 16],
    generation: u64,
}
fn checksum(h: &[u8]) -> u32 {
    let mut sum = 0u64;
    for (index, word) in h.chunks(4).enumerate() {
        if index == 54 {
            continue;
        }
        let mut b = [0; 4];
        b[..word.len()].copy_from_slice(word);
        sum += u32::from_le_bytes(b) as u64;
    }
    ((sum >> 32) + sum) as u32
}
pub fn detect(paths: &[Option<PathBuf>]) -> io::Result<Array> {
    let mut result: Option<Array> = None;
    let mut geometry = None;
    for path in paths.iter().flatten() {
        let mut f = File::open(path)?;
        if !f.metadata()?.is_file() {
            return Err(error("Selecciona imágenes de miembros."));
        }
        f.seek(SeekFrom::Start(4096))?;
        let mut h = [0; 4096];
        f.read_exact(&mut h)?;
        let int = |p: usize| u32::from_le_bytes(h[p..p + 4].try_into().unwrap());
        let long = |p: usize| u64::from_le_bytes(h[p..p + 8].try_into().unwrap());
        let uuid: [u8; 16] = h[16..32].try_into().unwrap();
        let count = int(92) as usize;
        let roles = int(220) as usize;
        let dev = int(160) as usize;
        if int(0) != 0xa92b4efc || int(4) != 1 || long(144) != 8 || uuid == [0; 16] {
            return Err(error("No se reconoce la cabecera Linux MD 1.2."));
        }
        if !(2..=32).contains(&count)
            || roles > 1920
            || dev >= roles
            || checksum(&h[..256 + roles * 2]) != int(216)
        {
            return Err(error("Cabecera RAID dañada o incoherente."));
        }
        let slot = u16::from_le_bytes(h[256 + dev * 2..258 + dev * 2].try_into().unwrap()) as usize;
        let mode = match int(72) {
            0 if int(76) <= 2 => 0,
            1 => 1,
            5 if int(76) == 2 && count >= 3 => 2,
            _ => {
                return Err(error(
                    "Distribución no compatible. Usa RAID 0, 1 o 5 izquierdo simétrico.",
                ));
            }
        };
        if slot >= count || int(8) & !1 != 0 || (mode != 0 && long(208) != u64::MAX) {
            return Err(error(
                "Miembro de reserva, en transición o sin sincronizar.",
            ));
        }
        let chunk = if mode == 1 {
            65536
        } else {
            (int(88) as usize).saturating_mul(512)
        };
        let sectors = if mode == 0 && long(80) == 0 {
            long(136)
        } else {
            long(80)
        };
        let start = long(128);
        if !(4096..=1048576).contains(&chunk)
            || !chunk.is_power_of_two()
            || start < 16
            || sectors == 0
            || sectors > long(136)
            || start.saturating_add(sectors) > f.metadata()?.len() / 512
            || mode != 1 && !(sectors * 512).is_multiple_of(chunk as u64)
        {
            return Err(error("Tamaño o banda incompatible con la imagen."));
        }
        let geo = (int(76), sectors);
        let a = result.get_or_insert_with(|| Array {
            paths: vec![None; count],
            mode,
            chunk,
            spans: vec![None; count],
            uuid,
            generation: long(200),
        });
        if a.paths.len() != count
            || a.mode != mode
            || a.chunk != chunk
            || a.uuid != uuid
            || a.generation != long(200)
            || a.paths[slot].is_some()
            || geometry.is_some_and(|v| v != geo)
        {
            return Err(error(
                "Miembros repetidos o de conjuntos, tamaños o versiones diferentes.",
            ));
        }
        geometry = Some(geo);
        a.paths[slot] = Some(path.clone());
        a.spans[slot] = Some((start * 512, sectors * 512));
    }
    let a = result.ok_or_else(|| error("Añade las imágenes de los miembros."))?;
    let missing = a.paths.iter().filter(|v| v.is_none()).count();
    if a.mode == 0 && missing > 0 || a.mode == 2 && missing > 1 {
        return Err(error("Faltan miembros para reconstruir el conjunto."));
    }
    Ok(a)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn member(slot: u32, id: u8) -> Vec<u8> {
        let mut b = vec![0u8; 16384];
        let h = &mut b[4096..8192];
        for (i, n) in [
            (0, 0xa92b4efc),
            (4, 1),
            (80, 8),
            (88, 8),
            (92, 2),
            (128, 16),
            (136, 16),
            (144, 8),
            (160, slot),
            (220, 2),
        ] {
            h[i..i + 4].copy_from_slice(&n.to_le_bytes());
        }
        h[16] = id;
        h[258] = 1;
        let sum = checksum(&h[..260]);
        h[216..220].copy_from_slice(&sum.to_le_bytes());
        b[8192..12288].fill(1 + slot as u8);
        b[12288..].fill(9);
        b
    }
    #[test]
    fn detect_and_order() {
        let temp = tempfile::tempdir_in(crate::test_root()).unwrap();
        let a = temp.path().join("a");
        let b = temp.path().join("b");
        fs::write(&a, member(0, 7)).unwrap();
        fs::write(&b, member(1, 7)).unwrap();
        let paths = [Some(b.clone()), Some(a.clone())];
        let plan = detect(&paths).unwrap();
        assert_eq!(plan.paths[0], Some(a));
        let out = temp.path().join("array.img");
        assemble(
            &plan.paths,
            plan.mode,
            plan.chunk,
            &out,
            &Control::default(),
            Some(&plan),
        )
        .unwrap();
        assert_eq!(
            fs::read(out).unwrap(),
            [vec![1; 4096], vec![2; 4096]].concat()
        );
        fs::write(&b, member(1, 9)).unwrap();
        assert!(detect(&paths).is_err());
        let mut broken = member(1, 7);
        broken[4113] ^= 1;
        fs::write(&b, broken).unwrap();
        assert!(detect(&paths).is_err())
    }
}
