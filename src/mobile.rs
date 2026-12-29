use super::*;
use rusqlite::types::ValueRef;
pub const TYPES: [&str; 4] = ["Contactos", "Mensajes", "Llamadas", "Notas"];
fn query(path: &str, kind: usize) -> Option<&'static str> {
    let file = path.rsplit('/').next()?.to_ascii_lowercase();
    Some(match (file.as_str(), kind) {
        ("addressbook.sqlitedb", 0) => {
            "SELECT p.ROWID AS id,p.First AS nombre,p.Last AS apellidos,p.Organization AS empresa,m.property AS tipo,m.value AS valor FROM ABPerson p LEFT JOIN ABMultiValue m ON m.record_id=p.ROWID"
        }
        ("contacts2.db", 0) => {
            "SELECT r._id AS id, r.display_name AS nombre, m.mimetype AS tipo, d.data1 AS valor FROM raw_contacts r LEFT JOIN data d ON d.raw_contact_id=r._id LEFT JOIN mimetypes m ON m._id=d.mimetype_id WHERE r.deleted=0"
        }
        ("sms.db", 1) => {
            "SELECT m.ROWID AS id,h.id AS contacto,m.text AS texto,m.date AS fecha_apple,m.is_from_me AS enviado FROM message m LEFT JOIN handle h ON h.ROWID=m.handle_id"
        }
        ("mmssms.db", 1) => {
            "SELECT _id AS id,address AS contacto,body AS texto,date AS fecha_unix_ms,type AS tipo FROM sms"
        }
        ("callhistory.storedata", 2) => {
            "SELECT Z_PK AS id,ZADDRESS AS contacto,ZDATE AS fecha_apple,ZDURATION AS segundos,ZORIGINATED AS saliente FROM ZCALLRECORD"
        }
        ("calllog.db" | "contacts2.db", 2) => {
            "SELECT _id AS id,number AS contacto,date AS fecha_unix_ms,duration AS segundos,type AS tipo FROM calls"
        }
        ("notestore.sqlite", 3) => {
            "SELECT Z_PK AS id,ZTITLE1 AS titulo,ZSNIPPET AS resumen FROM ZICCLOUDSYNCINGOBJECT WHERE ZTITLE1 IS NOT NULL OR ZSNIPPET IS NOT NULL"
        }
        ("notes.sqlite", 3) => {
            "SELECT n.Z_PK AS id,n.ZTITLE AS titulo,b.ZCONTENT AS texto FROM ZNOTE n LEFT JOIN ZNOTEBODY b ON b.Z_PK=n.ZBODY"
        }
        _ => return None,
    })
}
pub fn available(entries: &[Entry], kind: usize) -> bool {
    entries.iter().any(|e| query(&e.rel, kind).is_some())
}
pub fn records(entries: &[Entry], kind: usize, out: &Path, ctl: &Control) -> io::Result<String> {
    if out.try_exists()? {
        return Err(error("Elige otro nombre para el archivo."));
    }
    let mut tmp =
        tempfile::NamedTempFile::new_in(out.parent().ok_or_else(|| error("Destino no válido."))?)?;
    let mut n = 0;
    let mut unsupported = 0;
    tmp.write_all(b"[\n")?;
    for e in entries {
        let Some(sql) = query(&e.rel, kind) else {
            continue;
        };
        e.verify()?;
        let conn = readonly_db(&e.file)?;
        let Ok(mut stmt) = conn.prepare(sql) else {
            unsupported += 1;
            continue;
        };
        let keys: Vec<String> = stmt.column_names().map(String::from).collect();
        let mut rows = stmt.query([]).map_err(error)?;
        while let Some(row) = rows.next().map_err(error)? {
            ctl.check()?;
            let mut item = serde_json::json!({"archivo":e.rel});
            for (i, key) in keys.iter().enumerate() {
                item[key] = match row.get_ref(i).map_err(error)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(v) => Value::from(v),
                    ValueRef::Real(v) => Value::from(v),
                    ValueRef::Text(s) if s.len() <= 8 * 1048576 => {
                        Value::from(String::from_utf8_lossy(s).as_ref())
                    }
                    _ => return Err(error("El contenido de un registro no es compatible.")),
                }
            }
            if n > 0 {
                tmp.write_all(b",\n")?
            }
            serde_json::to_writer(&mut tmp, &item)?;
            n += 1;
            ctl.tick(1);
        }
        e.verify()?;
    }
    if n == 0 {
        return Err(error(
            "No se encontraron registros compatibles en esta copia.",
        ));
    }
    tmp.write_all(b"\n]\n")?;
    tmp.as_file().sync_all()?;
    ctl.check()?;
    tmp.persist_noclobber(out).map_err(error)?;
    Ok(format!(
        "{n} filas guardadas · {unsupported} bases de datos no compatibles"
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ios_and_android() {
        let d = tempfile::tempdir_in(crate::test_root()).unwrap();
        let root = d.path().canonicalize().unwrap();
        let ctl = Control::default();
        for (file, sql) in [
            (
                "sms.db",
                "CREATE TABLE handle(id); INSERT INTO handle VALUES('test');CREATE TABLE message(handle_id,text,date,is_from_me); INSERT INTO message VALUES(1,'hola',7,1);",
            ),
            (
                "mmssms.db",
                "CREATE TABLE sms(_id,address,body,date,type);INSERT INTO sms VALUES(1,'otro','adiós',100,1);",
            ),
            (
                "calllog.db",
                "CREATE TABLE calls(_id,number,date,duration,type); INSERT INTO calls VALUES(1,'1',9,16,2);",
            ),
            (
                "AddressBook.sqlitedb",
                "CREATE TABLE ABPerson(First,Last,Organization); CREATE TABLE ABMultiValue(record_id,property,value);INSERT INTO ABPerson VALUES('Ana','A',NULL);",
            ),
            (
                "NoteStore.sqlite",
                "CREATE TABLE ZICCLOUDSYNCINGOBJECT(Z_PK,ZTITLE1,ZSNIPPET);INSERT INTO ZICCLOUDSYNCINGOBJECT VALUES(1,'titulo','texto');",
            ),
        ] {
            rusqlite::Connection::open(root.join(file))
                .unwrap()
                .execute_batch(sql)
                .unwrap()
        }
        let entries = walk(&root, &ctl).unwrap();
        for (kind, name) in TYPES.iter().enumerate() {
            let out = root.join(format!("{name}.json"));
            records(&entries, kind, &out, &ctl).unwrap();
            let rows: Vec<Value> = serde_json::from_slice(&fs::read(&out).unwrap()).unwrap();
            assert_eq!(rows.len(), if kind == 1 { 2 } else { 1 });
            assert!(records(&entries, kind, &out, &ctl).is_err())
        }
    }
}
