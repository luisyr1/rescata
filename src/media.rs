use serde_json::Value;
use std::{
    fs::File,
    io::{self, Cursor, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

#[derive(Clone, Debug)]
pub struct Source {
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub kind: String,
    pub disk: bool,
}
impl Source {
    pub fn sample() -> Self {
        Self {
            name: "Tarjeta de práctica".into(),
            path: PathBuf::new(),
            size: 8 * 1024 * 1024,
            kind: "Ejemplo · FAT16".into(),
            disk: false,
        }
    }
    pub fn image(path: PathBuf) -> io::Result<Self> {
        let m = path.metadata()?;
        if !m.is_file() || m.len() == 0 {
            return Err(io::Error::other("Elige una imagen de disco con datos."));
        }
        Ok(Self {
            name: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into(),
            size: m.len(),
            path,
            kind: "Imagen de disco".into(),
            disk: false,
        })
    }
    pub fn open(&self) -> io::Result<Media> {
        let data: Box<dyn ReadSeek> = if self.path.as_os_str().is_empty() {
            Box::new(Cursor::new(sample()))
        } else {
            let f = File::open(&self.path).map_err(|e| {
                if e.kind() == io::ErrorKind::PermissionDenied {
                    io::Error::other(
                        "Sin permiso de lectura. Puedes abrir una imagen del disco en su lugar.",
                    )
                } else {
                    e
                }
            })?;
            if !self.disk && f.metadata()?.len() != self.size {
                return Err(io::Error::other("Ha cambiado el tamaño de la imagen."));
            }
            Box::new(f)
        };
        Ok(Media {
            data,
            len: self.size,
            start: 0,
            valid: 0,
            page: vec![0; 65536],
        })
    }
}
trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}
pub struct Media {
    data: Box<dyn ReadSeek>,
    pub len: u64,
    start: u64,
    valid: usize,
    page: Vec<u8>,
}
impl Media {
    pub fn exact(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.valid = 0;
        self.data.seek(SeekFrom::Start(offset))?;
        self.data.read_exact(buf)
    }
    pub fn get(&mut self, mut pos: u64, mut out: &mut [u8]) -> io::Result<()> {
        if pos > self.len || out.len() as u64 > self.len - pos {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        while !out.is_empty() {
            if pos < self.start || pos >= self.start + self.valid as u64 {
                let aligned = pos / 65536 * 65536;
                self.valid = 0;
                self.data.seek(SeekFrom::Start(aligned))?;
                if pos == aligned && out.len() >= 65536 {
                    let n = out.len() / 65536 * 65536;
                    self.data.read_exact(&mut out[..n])?;
                    pos += n as u64;
                    out = &mut out[n..];
                    continue;
                }
                let n = (self.len - aligned).min(65536) as usize;
                self.data.read_exact(&mut self.page[..n])?;
                self.start = aligned;
                self.valid = n;
            }
            let at = (pos - self.start) as usize;
            let n = out.len().min(self.valid - at);
            out[..n].copy_from_slice(&self.page[at..at + n]);
            pos += n as u64;
            out = &mut out[n..];
        }
        Ok(())
    }
    pub fn bytes<const N: usize>(&mut self, p: u64) -> io::Result<[u8; N]> {
        let mut a = [0; N];
        self.get(p, &mut a)?;
        Ok(a)
    }
    pub fn stamp(&mut self) -> io::Result<String> {
        let mut hash = crc32fast::Hasher::new();
        let n = self.len.min(32768);
        let mut b = vec![0; n as usize];
        for p in [0, (self.len - n) / 2, self.len - n] {
            self.get(p, &mut b)?;
            hash.update(&b)
        }
        Ok(format!("{}-{:08x}", self.len, hash.finalize()))
    }
}

fn output(cmd: &str, args: &[&str]) -> Option<Vec<u8>> {
    let o = Command::new(cmd).args(args).output().ok()?;
    o.status.success().then_some(o.stdout)
}
#[cfg(target_os = "macos")]
pub(crate) fn disk_info(args: &[&str]) -> Option<Value> {
    use std::{io::Write, process::Stdio};
    let bytes = output("/usr/sbin/diskutil", args)?;
    let mut child = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(&bytes).ok()?;
    serde_json::from_slice(&child.wait_with_output().ok()?.stdout).ok()
}
pub fn devices() -> Vec<Source> {
    let mut list = Vec::new();
    #[cfg(target_os = "macos")]
    if let Some(v) = disk_info(&["list", "-plist", "physical"]) {
        for disk in v["AllDisksAndPartitions"].as_array().into_iter().flatten() {
            let Some(id) = disk["DeviceIdentifier"].as_str() else {
                continue;
            };
            let info = disk_info(&["info", "-plist", id]).unwrap_or_default();
            for (i, p) in std::iter::once(disk)
                .chain(disk["Partitions"].as_array().into_iter().flatten())
                .enumerate()
            {
                let Some(node) = p["DeviceIdentifier"].as_str() else {
                    continue;
                };
                let size = p["Size"].as_u64().unwrap_or(0);
                if size == 0 || (i > 0 && p["Content"] == "EFI") {
                    continue;
                }
                let name = if i == 0 {
                    info["MediaName"].as_str().unwrap_or(id)
                } else {
                    p["VolumeName"]
                        .as_str()
                        .or(p["Content"].as_str())
                        .unwrap_or(node)
                };
                let kind = if i > 0 {
                    "Partición"
                } else if info["Internal"] == true {
                    "Disco interno"
                } else {
                    "Disco externo"
                };
                list.push(Source {
                    name: name.to_string(),
                    path: format!("/dev/{node}").into(),
                    size,
                    kind: kind.into(),
                    disk: true,
                })
            }
        }
    }
    #[cfg(target_os = "macos")]
    if list.is_empty() {
        // A restricted process may see mounts but lack access to Disk Arbitration.
        if let Some(b) = output("/bin/df", &["-kP"]) {
            for l in String::from_utf8_lossy(&b).lines() {
                let mut f = l.split_whitespace();
                let Some(path) = f.next().filter(|s| s.starts_with("/dev/disk")) else {
                    continue;
                };
                let Some(size) = f.next().and_then(|v| v.parse::<u64>().ok()) else {
                    continue;
                };
                let mount = f.skip(3).collect::<Vec<_>>().join(" ");
                if mount != "/System/Volumes/Data"
                    && (!mount.starts_with("/Volumes/") || mount == "/Volumes/Recovery")
                {
                    continue;
                }
                list.push(Source {
                    name: if mount == "/System/Volumes/Data" {
                        "Datos del sistema".into()
                    } else {
                        format!("Volumen {}", path.trim_start_matches("/dev/"))
                    },
                    path: path.into(),
                    size: size * 1024,
                    kind: "Volumen montado".into(),
                    disk: true,
                })
            }
        }
    }
    #[cfg(target_os = "linux")]
    if let Some(v) = output("lsblk", &["-bJlp", "-o", "NAME,SIZE,TYPE,MODEL,LABEL,TRAN"])
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
    {
        for e in v["blockdevices"].as_array().into_iter().flatten() {
            if !matches!(e["type"].as_str(), Some("disk" | "part")) {
                continue;
            }
            let Some(path) = e["name"].as_str() else {
                continue;
            };
            let size = e["size"]
                .as_u64()
                .or_else(|| e["size"].as_str()?.parse().ok())
                .unwrap_or(0);
            if size > 0 {
                list.push(Source {
                    name: e["label"]
                        .as_str()
                        .or(e["model"].as_str())
                        .unwrap_or(path)
                        .trim()
                        .into(),
                    path: path.into(),
                    size,
                    kind: if e["type"] == "part" {
                        "Partición"
                    } else if e["tran"] == "usb" {
                        "Disco USB"
                    } else {
                        "Disco"
                    }
                    .into(),
                    disk: true,
                })
            }
        }
    }
    #[cfg(windows)]
 if let Some(v)=output("powershell.exe",&["-NoProfile","-NonInteractive","-Command","ConvertTo-Json -Compress -InputObject @(Get-Disk | Select-Object Number,FriendlyName,Size)"]).and_then(|b|serde_json::from_slice::<Value>(&b).ok()){
 for e in v.as_array().into_iter().flatten(){
 if let (Some(n),Some(size))=(e["Number"].as_u64(),e["Size"].as_u64()){
 list.push(Source{name:e["FriendlyName"].as_str().unwrap_or("Disco").into(),path:format!(r"\\.\PhysicalDrive{n}").into(),size,kind:"Disco".into(),disk:true})
 }
 }
 }
    list
}

// Refuse raw-device output when we cannot establish a different backing drive.
pub fn check_destination(src: &Source, folder: &Path) -> io::Result<()> {
    if !src.disk {
        return Ok(());
    }
    let dir = folder.canonicalize()?;
    let error = || {
        io::Error::other(
            "Elige otra unidad física. No se pudo confirmar que el destino esté separado del origen.",
        )
    };
    #[cfg(target_os = "macos")]
    {
        let root = |s: &str| {
            let id = s.trim_start_matches("/dev/");
            format!(
                "disk{}",
                id.trim_start_matches("disk")
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
            )
        };
        let df = output("/bin/df", &["-P", dir.to_str().ok_or_else(error)?]).ok_or_else(error)?;
        let s = std::str::from_utf8(&df)
            .map_err(|_| error())?
            .lines()
            .nth(1)
            .and_then(|l| l.split_whitespace().next())
            .ok_or_else(error)?;
        let dst = disk_info(&["info", "-plist", s]).ok_or_else(error)?;
        let from = root(src.path.to_str().ok_or_else(error)?);
        if !s.starts_with("/dev/disk") || root(s) == from {
            return Err(error());
        }
        if let Some(stores) = dst["APFSPhysicalStores"].as_array() {
            if stores.is_empty()
                || stores.iter().any(|v| {
                    v["APFSPhysicalStore"]
                        .as_str()
                        .is_none_or(|p| root(p) == from)
                })
            {
                return Err(error());
            }
        } else if dst["VirtualOrPhysical"] != "Physical" {
            return Err(error());
        }
    }
    #[cfg(target_os = "linux")]
    {
        let target = output(
            "findmnt",
            &["-no", "SOURCE", "--target", dir.to_str().ok_or_else(error)?],
        )
        .ok_or_else(error)?;
        let parents = |p: &str| -> io::Result<Vec<String>> {
            let b = output("lsblk", &["-snrp", "-o", "NAME,TYPE", p]).ok_or_else(error)?;
            let ids: Vec<_> = String::from_utf8_lossy(&b)
                .lines()
                .filter(|l| l.ends_with(" disk"))
                .filter_map(|s| s.split_whitespace().next().map(str::to_string))
                .collect();
            if ids.is_empty() {
                Err(error())
            } else {
                Ok(ids)
            }
        };
        let a = parents(src.path.to_str().ok_or_else(error)?)?;
        let b = parents(String::from_utf8_lossy(&target).trim())?;
        if a.iter().any(|s| b.contains(s)) {
            return Err(error());
        }
    }
    #[cfg(windows)]
    {
        let path = dir.to_string_lossy();
        let letter = path
            .trim_start_matches(r"\\?\")
            .chars()
            .next()
            .filter(char::is_ascii_alphabetic)
            .ok_or_else(error)?;
        let out = output(
            "powershell.exe",
            &[
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!("(Get-Partition -DriveLetter {letter}).DiskNumber"),
            ],
        )
        .ok_or_else(error)?;
        let n = String::from_utf8_lossy(&out)
            .trim()
            .parse::<u32>()
            .map_err(|_| error())?;
        if src.path == PathBuf::from(format!(r"\\.\PhysicalDrive{n}")) {
            return Err(error());
        }
    }
    Ok(())
}

fn sample() -> &'static [u8] {
    static DATA: OnceLock<Vec<u8>> = OnceLock::new();
    DATA.get_or_init(build_sample)
}
fn build_sample() -> Vec<u8> {
    let mut b = vec![0u8; 8 * 1024 * 1024];
    b[..3].copy_from_slice(&[0xeb, 0x3c, 0x90]);
    for (i, n) in [(11, 512u16), (14, 1), (17, 512), (19, 16384), (22, 64)] {
        b[i..i + 2].copy_from_slice(&n.to_le_bytes())
    }
    b[13] = 1;
    b[16] = 1;
    b[21] = 248;
    b[54..62].copy_from_slice(b"FAT16   ");
    b[510..514].copy_from_slice(&[85, 170, 248, 255]);
    b[514..516].fill(255);
    let mut cluster = 2usize;
    let mut add = |idx: usize, name: &[u8; 11], data: &[u8]| {
        let entry = 65 * 512 + idx * 32;
        b[entry..entry + 11].copy_from_slice(name);
        b[entry + 11] = 32;
        b[entry + 26..entry + 28].copy_from_slice(&(cluster as u16).to_le_bytes());
        b[entry + 28..entry + 32].copy_from_slice(&(data.len() as u32).to_le_bytes());
        let start = (97 + cluster - 2) * 512;
        b[start..start + data.len()].copy_from_slice(data);
        let end = cluster + data.len().div_ceil(512);
        if name[0] != 229 {
            for k in cluster..end {
                let v = if k + 1 == end { 65535 } else { k as u16 + 1 };
                b[512 + k * 2..514 + k * 2].copy_from_slice(&v.to_le_bytes())
            }
        }
        cluster = end + 1;
    };
    add(0,b"\xe5OTAS   TXT","Cuaderno de viaje\n\nDía 1. Llegada al faro.\nDía 2. Sendero de los acantilados.\nDía 3. Regreso por la costa.\n".as_bytes());
    add(
        1,
        b"VIAJE   CSV",
        b"lugar,distancia_km\nFaro,12\nPlaya,4\nPuerto,16\n",
    );
    for (idx, name) in [b"\xe5OSTA   PNG", b"SIERRA  JPG", b"\xe5AGO    PNG"]
        .iter()
        .enumerate()
    {
        let img = image::RgbImage::from_fn(540, 320, |x, y| {
            let t = x as f32 / 50.0;
            let z = y as f32 / 320.;
            let sky = [[100, 170, 250], [250, 146, 92], [110, 182, 193]][idx];
            let mut c = sky.map(|v| (v as f32 + (255. - v as f32) * z) as u8);
            if (x as i32 - 387).pow(2) + (y as i32 - 90).pow(2) < 900 {
                c = [255, 243, 185]
            }
            for j in 0..3 {
                let f = j as f32;
                if z > 0.48
                    + 0.12 * f
                    + 0.09 * (t + f * 3. + idx as f32).sin()
                    + 0.035 * (t * 2.7 + f).cos()
                {
                    c = [[104, 142, 171], [53, 103, 135], [23, 61, 87]][j]
                }
            }
            image::Rgb(c)
        });
        let mut encoded = Cursor::new(Vec::new());
        img.write_to(
            &mut encoded,
            if idx == 1 {
                image::ImageFormat::Jpeg
            } else {
                image::ImageFormat::Png
            },
        )
        .unwrap();
        add(idx + 2, name, encoded.get_ref());
        if idx == 2 {
            let start = b.len() - encoded.get_ref().len() - 1200;
            b[start..start + encoded.get_ref().len()].copy_from_slice(encoded.get_ref());
            break;
        }
    }
    b
}

pub fn check_space(dir: &Path, needed: u64) -> io::Result<()> {
    #[cfg(unix)]
    let bytes = {
        let stats = rustix::fs::statvfs(dir)?;
        stats.f_bavail.saturating_mul(stats.f_frsize)
    };
    #[cfg(windows)]
    let bytes = {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let mut wide: Vec<u16> = dir.canonicalize()?.as_os_str().encode_wide().collect();
        wide.push(0);
        let mut available = 0u64;
        // The path is NUL terminated. Only the available-to-caller output is requested.
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut available,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        available
    };
    #[cfg(not(any(windows, unix)))]
    let bytes = u64::MAX;
    if needed > bytes {
        return Err(io::Error::other(format!(
            "Espacio insuficiente. Se necesitan {} y quedan {} libres.",
            crate::paint::size(needed),
            crate::paint::size(bytes)
        )));
    }
    Ok(())
}
#[cfg(test)]
#[test]
fn unavailable_space() {
    assert!(check_space(Path::new("target"), u64::MAX).is_err());
    check_space(Path::new("target"), 1).unwrap()
}
