// Only the OS receives the credential. Never pass it in an argument or a log.
use super::*;
#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn with_pass(command: &mut Command, secret: &str, newline: bool) -> io::Result<()> {
    use std::process::Stdio;
    if secret.is_empty() || secret.contains('\0') || newline && secret.contains(['\n', '\r']) {
        return Err(error("Contraseña no válida."));
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let written = (|| -> io::Result<()> {
        let mut input = child
            .stdin
            .take()
            .ok_or_else(|| error("No se pudo enviar la contraseña."))?;
        input.write_all(secret.as_bytes())?;
        if newline {
            input.write_all(b"\n")?
        }
        Ok(())
    })();
    let status = child.wait()?;
    if !status.success() || written.is_err() {
        return Err(error(
            "No se pudo abrir el volumen. Revisa la clave, el formato y los permisos.",
        ));
    }
    Ok(())
}
#[cfg(any(target_os = "linux", test))]
pub fn luks(
    src: &Path,
    out: &Path,
    secret: zeroize::Zeroizing<String>,
    ctl: &Control,
) -> io::Result<()> {
    if out.try_exists()? || !src.is_file() {
        return Err(error(
            "Selecciona una imagen LUKS normal y un destino nuevo.",
        ));
    }
    let src = src.canonicalize()?;
    let mut header = [0; 8];
    File::open(&src)?.read_exact(&mut header)?;
    if &header[..6] != b"LUKS\xba\xbe" || !matches!(&header[6..], [0, 1] | [0, 2]) {
        return Err(error("Se necesita una imagen de partición LUKS 1 o 2."));
    }
    let exe = [
        "/usr/sbin/cryptsetup",
        "/sbin/cryptsetup",
        "/usr/bin/cryptsetup",
    ]
    .into_iter()
    .find(|p| Path::new(p).is_file())
    .ok_or_else(|| {
        error("Se necesita cryptsetup y permiso para crear un volumen de solo lectura.")
    })?;
    let dir = out.parent().ok_or_else(|| error("Destino no válido."))?;
    let mut tmp = tempfile::Builder::new()
        .prefix("rescata-")
        .tempfile_in(dir)?;
    let name = tmp
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let mapped = Path::new("/dev/mapper").join(&name);
    ctl.check()?;
    with_pass(
        Command::new(exe)
            .args(["open", "--type", "luks", "--readonly", "--key-file=-"])
            .arg(&src)
            .arg(&name),
        &secret,
        false,
    )?;
    drop(secret);
    let result = (|| -> io::Result<()> {
        let mut f = File::open(mapped)?;
        let len = f.seek(SeekFrom::End(0))?;
        if len == 0 || len > src.metadata()?.len() {
            return Err(error("Longitud incorrecta."));
        }
        crate::media::check_space(dir, len)?;
        ctl.total.store(len, Ordering::Relaxed);
        f.rewind()?;
        let mut b = zeroize::Zeroizing::new(vec![0; 1048576]);
        let mut left = len;
        while left > 0 {
            ctl.check()?;
            let n = left.min(b.len() as u64) as usize;
            f.read_exact(&mut b[..n])?;
            tmp.write_all(&b[..n])?;
            ctl.tick(n as u64);
            left -= n as u64;
        }
        tmp.as_file().sync_all()
    })();
    if !Command::new(exe)
        .args(["close", &name])
        .output()
        .is_ok_and(|r| r.status.success())
    {
        return Err(error(format!(
            "No se ha podido cerrar el volumen temporal {name}. Compruébalo en el sistema."
        )));
    }
    result?;
    ctl.check()?;
    tmp.persist_noclobber(out).map_err(error)?;
    Ok(())
}

#[cfg(target_os = "macos")]
pub mod apple {
    use super::*;
    const DISK: &str = "/usr/sbin/diskutil";
    #[derive(Clone, Debug, PartialEq)]
    pub struct Locked {
        pub id: String,
        pub title: String,
        uuid: String,
        stores: Vec<String>,
    }
    fn parse(list: &Value) -> Vec<Locked> {
        let mut items = vec![];
        for container in list["Containers"].as_array().into_iter().flatten() {
            for vol in container["Volumes"].as_array().into_iter().flatten() {
                let Some(id) = vol["DeviceIdentifier"].as_str() else {
                    continue;
                };
                let Some(uuid) = vol["APFSVolumeUUID"]
                    .as_str()
                    .or_else(|| vol["VolumeUUID"].as_str())
                else {
                    continue;
                };
                if !id.starts_with("disk")
                    || !id[4..].contains('s')
                    || !id[4..].bytes().all(|c| c.is_ascii_digit() || c == b's')
                    || uuid.is_empty()
                    || vol["Locked"] != true
                    || vol["MountPoint"].as_str().is_some_and(|p| !p.is_empty())
                {
                    continue;
                }
                let name = vol["Name"].as_str().unwrap_or("APFS");
                items.push(Locked {
                    id: id.into(),
                    uuid: uuid.into(),
                    stores: container["PhysicalStores"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|s| s["DeviceIdentifier"].as_str().map(str::to_owned))
                        .collect(),
                    title: format!("{name} · {id}"),
                })
            }
        }
        items
    }
    pub fn locked() -> io::Result<Vec<Locked>> {
        let data = crate::media::disk_info(&["apfs", "list", "-plist"])
            .ok_or_else(|| error("No se pudo consultar APFS en macOS."))?;
        let list = parse(&data);
        if list.is_empty() {
            return Err(error("No hay volúmenes APFS bloqueados disponibles."));
        }
        Ok(list)
    }
    pub struct ReadOnly {
        volume: Locked,
        pub root: PathBuf,
        active: bool,
    }
    impl ReadOnly {
        fn info(&self) -> io::Result<Value> {
            let v = crate::media::disk_info(&["info", "-plist", &self.volume.id])
                .ok_or_else(|| error("El volumen ya no está disponible."))?;
            if v["VolumeUUID"] != self.volume.uuid && v["APFSVolumeUUID"] != self.volume.uuid {
                return Err(error("La identidad del volumen ha cambiado."));
            }
            Ok(v)
        }
        pub fn close(&mut self) -> io::Result<()> {
            if !self.active {
                return Ok(());
            }
            self.info()?;
            if !Command::new(DISK)
                .args(["apfs", "lockVolume", &self.volume.id])
                .output()?
                .status
                .success()
            {
                return Err(error(
                    "Cierra los archivos abiertos y vuelve a bloquear el volumen.",
                ));
            }
            self.active = false;
            Ok(())
        }
        pub fn folder(&self, selected: &Path, dest: &Path) -> io::Result<PathBuf> {
            if self.volume.stores.is_empty() {
                return Err(error("No se pudo identificar la unidad física de origen."));
            }
            for physical in &self.volume.stores {
                if !physical.starts_with("disk")
                    || !physical[4..]
                        .bytes()
                        .all(|v| v == b's' || v.is_ascii_digit())
                {
                    return Err(error("Identificador de disco no válido."));
                }
                let src = crate::media::Source {
                    name: self.volume.title.clone(),
                    path: Path::new("/dev").join(physical),
                    size: 0,
                    kind: "APFS".into(),
                    disk: true,
                };
                crate::media::check_destination(&src, dest)?;
            }
            let info = self.info()?;
            let path = selected.canonicalize()?;
            if info["WritableVolume"] != false
                || info["MountPoint"].as_str().map(Path::new) != Some(self.root.as_path())
                || !path.starts_with(&self.root)
            {
                return Err(error(
                    "Elige una carpeta del volumen abierto en solo lectura.",
                ));
            }
            Ok(path)
        }
    }
    impl Drop for ReadOnly {
        fn drop(&mut self) {
            let _ = self.close();
        }
    }
    pub fn open(volume: Locked, secret: zeroize::Zeroizing<String>) -> io::Result<ReadOnly> {
        if !locked()?.contains(&volume) {
            return Err(error("Ha cambiado el volumen. Actualiza la lista."));
        }
        with_pass(
            Command::new(DISK).args([
                "apfs",
                "unlockVolume",
                &volume.id,
                "-stdinpassphrase",
                "-nomount",
            ]),
            &secret,
            true,
        )?;
        drop(secret);
        let mut session = ReadOnly {
            volume,
            active: true,
            root: PathBuf::new(),
        };
        session.info()?;
        if !Command::new(DISK)
            .args(["mount", "readOnly", "nobrowse", &session.volume.id])
            .output()?
            .status
            .success()
        {
            return Err(error("No se ha podido montar en solo lectura."));
        }
        let info = session.info()?;
        let root = info["MountPoint"]
            .as_str()
            .ok_or_else(|| error("No se ha podido verificar el montaje."))?;
        if !root.starts_with("/Volumes/") || info["WritableVolume"] != false {
            return Err(error("No se ha confirmado el acceso de solo lectura."));
        }
        session.root = PathBuf::from(root);
        Ok(session)
    }
    #[test]
    fn selects_only_locked() {
        let data = serde_json::json!({"Containers":[{"Volumes":[
            {"DeviceIdentifier":"disk9s3","Locked":true,"APFSVolumeUUID":"a"},
            {"DeviceIdentifier":"disk9s2","Locked":false,"APFSVolumeUUID":"b"},
            {"DeviceIdentifier":"disk9s4","Locked":true,"APFSVolumeUUID":"c","MountPoint":"/"},
            {"DeviceIdentifier":"disk../bad","Locked":true,"APFSVolumeUUID":"d"}]}]});
        let v = parse(&data);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].id, "disk9s3");
    }
}
#[cfg(test)]
#[test]
fn luks_invalid() {
    let d = tempfile::tempdir_in(crate::test_root()).unwrap();
    let p = d.path().join("not-luks");
    let out = d.path().join("out");
    fs::write(&p, [0; 1024]).unwrap();
    assert!(luks(&p, &out, Default::default(), &Control::default()).is_err());
    assert!(!out.exists())
}
