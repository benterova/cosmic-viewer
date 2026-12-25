// SPDX-License-Identifier: GPL-3.0-only

//! PDF files. One thread owns a document and draws its pages, so the window never waits for it.

use crate::loader::LoadError;
use cosmic::widget::image::Handle;
use hayro::{
    PixmapSettings, RenderCache, RenderSettings,
    hayro_interpret::InterpreterSettings,
    hayro_syntax::{LoadPdfError, Pdf},
    render,
    vello_cpu::color::palette::css::WHITE,
};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
};
use tokio::sync::oneshot;

/// The renderer never clears its cache, so it starts with a new one after this many pages
const PAGES_PER_CACHE: usize = 24;

struct Request {
    page: usize,
    side: u32,
    reply: oneshot::Sender<Drawn>,
}

/// What became of a page that was asked for
#[derive(Clone, Debug)]
pub enum Drawn {
    Page(Handle),
    /// Somebody turned on before its turn came. It can be asked for again.
    Skipped,
    /// It cannot be drawn
    Failed,
}

/// An open document. The thread ends when the last clone is gone.
#[derive(Clone, Debug)]
pub struct Document {
    /// Width and height of each page, in points
    pub pages: Arc<Vec<(f32, f32)>>,
    /// The page on the screen
    shown: Arc<AtomicUsize>,
    tx: mpsc::Sender<Request>,
}

/// Open a document
///
/// # Errors
///
/// Returns [`LoadError`] if the file cannot be read, is no PDF, or needs a password.
pub async fn open(path: &Path) -> Result<Document, LoadError> {
    let (ready, opened) = oneshot::channel();
    let (tx, rx) = mpsc::channel();
    let shown = Arc::new(AtomicUsize::new(0));
    let thread_shown = shown.clone();
    let path = path.to_path_buf();
    thread::Builder::new()
        .name("pdf".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            let pdf = match read(&path) {
                Ok(pdf) => pdf,
                Err(err) => {
                    let _ = ready.send(Err(err));
                    return;
                }
            };
            let pages = pdf.pages().iter().map(|x| x.render_dimensions()).collect();
            if ready.send(Ok(pages)).is_err() {
                return;
            }
            while draw_some(&pdf, &rx, &thread_shown) {}
        })?;
    let pages: Vec<(f32, f32)> = opened.await.map_err(|_| LoadError::Cancelled)??;
    if pages.is_empty() {
        return Err(LoadError::UnsupportedFormat("no pages".into()));
    }
    Ok(Document {
        pages: Arc::new(pages),
        shown,
        tx,
    })
}

fn read(path: &Path) -> Result<Pdf, LoadError> {
    Pdf::new(std::fs::read(path)?).map_err(|err| match err {
        LoadPdfError::Decryption(_) => LoadError::Password,
        LoadPdfError::Invalid => LoadError::UnsupportedFormat(err.to_string()),
    })
}

/// Draw pages with one cache. Returns `false` when nobody needs the document any more.
fn draw_some(pdf: &Pdf, rx: &mpsc::Receiver<Request>, shown: &AtomicUsize) -> bool {
    let cache = RenderCache::new();
    let mut count = 0;
    while count < PAGES_PER_CACHE {
        let Ok(request) = rx.recv() else {
            return false;
        };
        // Somebody who turned the pages quickly does not wait for those in between
        if request.page.abs_diff(shown.load(Ordering::Relaxed)) > 1 {
            let _ = request.reply.send(Drawn::Skipped);
            continue;
        }
        count += 1;
        let handle = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            draw(pdf, &cache, request.page, request.side)
        }));
        let failed = handle.is_err();
        let handle = handle.unwrap_or(None);
        let _ = request
            .reply
            .send(handle.map_or(Drawn::Failed, Drawn::Page));
        if failed {
            break;
        }
    }
    true
}

fn draw<'a>(pdf: &'a Pdf, cache: &RenderCache<'a>, page: usize, side: u32) -> Option<Handle> {
    let page = pdf.pages().get(page)?;
    let (width, height) = page.render_dimensions();
    let scale = side as f32 / width.max(height).max(1.0);
    let pixmap = render(
        page,
        cache,
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        },
    );
    let (width, height) = (u32::from(pixmap.width()), u32::from(pixmap.height()));
    if width == 0 || height == 0 {
        return None;
    }
    // The paper is opaque, so premultiplied colours are the same as others
    let pixels = pixmap.data_as_u8_slice().to_vec();
    Some(Handle::from_rgba(width, height, pixels))
}

impl Document {
    /// Tell which page is on the screen. Only this one and those beside it are drawn.
    pub fn show(&self, page: usize) {
        self.shown.store(page, Ordering::Relaxed);
    }

    /// Draw a page so that its longest side has `side` pixels
    pub async fn draw(&self, page: usize, side: u32) -> Drawn {
        let (reply, answer) = oneshot::channel();
        if self.tx.send(Request { page, side, reply }).is_err() {
            return Drawn::Failed;
        }
        answer.await.unwrap_or(Drawn::Failed)
    }
}

/// The first page, for a grid
///
/// # Errors
///
/// Returns [`LoadError`] if the file cannot be read or is no PDF.
pub fn thumbnail(path: &Path, side: u32) -> Result<Handle, LoadError> {
    // Reading a scanned book only for its cover takes too long
    if path.metadata()?.len() > 30 * 1024 * 1024 {
        return Err(LoadError::Cancelled);
    }
    let pdf = read(path)?;
    draw(&pdf, &RenderCache::new(), 0, side).ok_or(LoadError::Cancelled)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page of 200 by 100 points with a black square
    pub fn sample() -> Vec<u8> {
        let content = "0 0 0 rg 0 0 100 100 re f";
        let objects = [
            "<</Type/Catalog/Pages 2 0 R>>".to_string(),
            "<</Type/Pages/Kids[3 0 R]/Count 1>>".to_string(),
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 100]/Contents 4 0 R/Resources<<>>>>".into(),
            format!("<</Length {}>>stream\n{content}\nendstream", content.len()),
        ];
        let mut pdf = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (i, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf += &format!("{} 0 obj\n{object}\nendobj\n", i + 1);
        }
        let start = pdf.len();
        pdf += "xref\n0 5\n0000000000 65535 f \n";
        for x in offsets {
            pdf += &format!("{x:010} 00000 n \n");
        }
        pdf += &format!("trailer<</Size 5/Root 1 0 R>>\nstartxref\n{start}\n%%EOF");
        pdf.into_bytes()
    }

    #[tokio::test]
    async fn draws_a_page() {
        let path = std::env::temp_dir().join(format!("viewer-{}.pdf", std::process::id()));
        std::fs::write(&path, sample()).unwrap();
        let document = open(&path).await.unwrap();
        assert_eq!(document.pages.as_slice(), [(200.0, 100.0)]);
        let Drawn::Page(Handle::Rgba {
            width,
            height,
            pixels,
            ..
        }) = document.draw(0, 400).await
        else {
            panic!("no picture");
        };
        assert_eq!((width, height), (400, 200));
        let at = |x: usize| &pixels[(100 * 400 + x) * 4..][..4];
        assert_eq!(at(100), [0, 0, 0, 255]);
        assert_eq!(at(300), [255, 255, 255, 255]);
        assert!(matches!(document.draw(1, 400).await, Drawn::Failed));
        // Far from the page on the screen
        document.show(2);
        assert!(matches!(document.draw(0, 400).await, Drawn::Skipped));
        document.show(1);
        assert!(matches!(document.draw(0, 400).await, Drawn::Page(_)));
        std::fs::write(&path, "no document").unwrap();
        assert!(open(&path).await.is_err());
        std::fs::remove_file(path).unwrap();
    }
}
