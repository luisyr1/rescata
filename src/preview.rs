//! Read-only preview worker, with bounded work and results queues.
use crate::{engine::Item, media::Source};
use eframe::egui::{ColorImage, Context};
use std::{io, sync::mpsc};

pub enum Data {
    Photo(ColorImage),
    Text(String),
}
pub struct Reply {
    pub id: usize,
    pub thumbnail: bool,
    pub data: Option<Data>,
    pub chance: String,
}
struct Request {
    id: usize,
    item: Item,
    thumbnail: bool,
}
pub struct Loader {
    tx: mpsc::SyncSender<Request>,
    pub rx: mpsc::Receiver<Reply>,
}

pub fn can_thumbnail(item: &Item) -> bool {
    !matches!(item.record, crate::engine::Record::Deleted(_))
        && item.len > 0
        && item.len <= 16 * 1024 * 1024
        && matches!(
            item.ext().as_str(),
            "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp"
        )
}
impl Loader {
    pub fn new(source: Source, ctx: Context) -> Self {
        let (tx, requests) = mpsc::sync_channel::<Request>(2);
        let (replies, rx) = mpsc::sync_channel(4);
        std::thread::spawn(move || {
            while let Ok(req) = requests.recv() {
                let mut chance = "Sin determinar".to_owned();
                let data = match read(&source, &req.item, req.thumbnail, &mut chance) {
                    Ok(data) => data,
                    Err(e) if !req.thumbnail => Some(Data::Text(e.to_string())),
                    Err(_) => None,
                };
                if replies
                    .send(Reply {
                        id: req.id,
                        thumbnail: req.thumbnail,
                        data,
                        chance,
                    })
                    .is_err()
                {
                    break;
                }
                ctx.request_repaint();
            }
        });
        Self { tx, rx }
    }
    pub fn request(&self, id: usize, item: &Item, thumbnail: bool) -> bool {
        self.tx
            .try_send(Request {
                id,
                item: item.clone(),
                thumbnail,
            })
            .is_ok()
    }
}
fn read(
    source: &Source,
    item: &Item,
    thumbnail: bool,
    chance: &mut String,
) -> io::Result<Option<Data>> {
    // Separate read-only handle keeps the scan's seek position untouched.
    let mut m = source.open()?;
    let photo = if thumbnail {
        can_thumbnail(item)
    } else {
        item.group() == 1 && item.len <= 16 * 1024 * 1024
    };
    if thumbnail && !photo {
        return Ok(None);
    }
    let mut data = vec![0; if photo { item.len } else { item.len.min(1024) } as usize];
    item.read_preview(&mut m, &mut data)?;
    *chance = if data.iter().all(|v| *v == 0) {
        "Baja · muestra nula"
    } else if item.status == 1 {
        "Alta · legible"
    } else {
        "Media · datos parciales"
    }
    .into();
    if photo {
        let mut reader = image::ImageReader::new(io::Cursor::new(&data)).with_guessed_format()?;
        let mut lim = image::Limits::default();
        lim.max_alloc = Some(96 * 1024 * 1024);
        lim.max_image_width = Some(8192);
        lim.max_image_height = Some(8192);
        reader.limits(lim);
        if let Ok(img) = reader.decode() {
            *chance = "Alta · imagen legible".into();
            let (w, h) = if thumbnail { (160, 120) } else { (620, 520) };
            let thumb = img.thumbnail(w, h).into_rgba8();
            return Ok(Some(Data::Photo(ColorImage::from_rgba_unmultiplied(
                [thumb.width() as usize, thumb.height() as usize],
                thumb.as_raw(),
            ))));
        }
    }
    if thumbnail {
        return Ok(None);
    }
    if let Ok(text) = std::str::from_utf8(&data)
        && !text.contains('\0')
    {
        return Ok(Some(Data::Text(text.chars().take(360).collect())));
    }
    Ok(Some(Data::Text(
        data.chunks(8)
            .take(9)
            .map(|row| row.iter().map(|b| format!("{b:02X} ")).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n"),
    )))
}
