// SPDX-License-Identifier: GPL-3.0-only

//! The viewer for a tablet: folders, a grid of pictures and documents, and one of them on the whole screen. It is an
//! application of its own beside the one for the desktop, which it starts for editing. So it starts fast and keeps
//! only what the screen shows.

mod pager;
mod style;

use crate::fl;
use cosmic::{
    Application, Apply, Element,
    app::{Core, Task},
    executor,
    iced::{
        Alignment, Background, Color, ContentFit, Event, Length, Size, Subscription, event,
        keyboard::{self, Key, Modifiers, key::Named},
        runtime::image::{Allocation, allocate},
        widget::stack,
        window,
    },
    theme,
    widget::{self, image::Handle},
};
use lru::LruCache;
use pager::{Pager, PagerEvent, Sheet};
use std::{
    collections::HashSet,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use style::{card, overlay_button, scrim, sheet};
use viewer_core::{
    LoadError,
    fit::{self, Picture},
    nav::{EXTENSIONS, natural_cmp},
    pdf::{self, Document, Drawn},
};

const TOUCH: f32 = 48.0;
const MARGIN: u16 = 24;
const GAP: f32 = 12.0;
const HEADER: f32 = 72.0;
const FOLDER_HEIGHT: f32 = 72.0;
/// The space between the grid's pictures, which are as wide as the window allows
const TILE_GAP: f32 = 6.0;
const TILE: f32 = 190.0;
const THUMBNAIL: u32 = 320;
/// 96 small pictures are about 30 MB. The window shows less than half of them at once.
const MAX_THUMBNAILS: usize = 96;
/// Pixels of the longest side of a page at zoom 1. Pictures know better what the screen needs.
const PREVIEW: u32 = 2048;
/// 4096 by 3072 pixels are 48 MB
const MAX_DETAIL: u32 = 4096;
const LOADERS: usize = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Folder,
    Picture,
    Document,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    kind: Kind,
    name: String,
    path: PathBuf,
}

#[derive(Clone, Debug)]
pub enum Message {
    Back,
    Decoded(PathBuf, Result<Picture, String>),
    Delete,
    DeleteCancel,
    DeleteConfirm,
    Detail(PathBuf, usize, u32, Option<Handle>),
    Details(bool),
    Edit,
    Focused,
    Folder(Option<PathBuf>),
    Key(Key, Modifiers),
    Listed(PathBuf, Vec<Entry>),
    Menu(bool),
    Open(PathBuf),
    OpenedDocument(PathBuf, Result<Document, String>),
    Page(usize),
    PageDrawn(PathBuf, usize, Drawn),
    Pager(PagerEvent),
    Resized(Size),
    Scrolled(f32),
    /// A picture was not decoded, because it was not on the screen any more
    Skipped(PathBuf),
    /// The last one tells if it is sharp
    Thumbnail(PathBuf, Option<Handle>, bool),
    Uploaded(Option<Allocation>),
    Wallpaper,
}

/// What is on the screen besides the library
struct Shown {
    path: PathBuf,
    kind: Kind,
    /// A picture has one page
    page: usize,
    document: Option<Document>,
    error: Option<String>,
    detail: Option<(usize, Handle)>,
    /// Pixels of the longest side that are asked for
    wanted: u32,
    /// While the editor is open: what `wanted` was before
    editing: Option<u32>,
}

pub struct Viewer {
    core: Core,
    size: Size,
    folder: Option<PathBuf>,
    places: Vec<Entry>,
    entries: Option<Vec<Entry>>,
    scroll: f32,
    thumbnails: LruCache<PathBuf, Option<Handle>>,
    loading: HashSet<PathBuf>,
    /// Photos that show the tiny picture of their camera until there is time for a better one
    rough: HashSet<PathBuf>,
    /// The files that a swipe goes through
    files: Vec<PathBuf>,
    pictures: LruCache<PathBuf, Result<Picture, String>>,
    /// Keeps the pictures beside the shown one in the graphics memory, or a swipe would begin with nothing
    uploads: Vec<Allocation>,
    pages: LruCache<(PathBuf, usize), Handle>,
    requested: HashSet<(PathBuf, usize)>,
    /// The picture on the screen and those beside it, for the threads that decode
    near: Arc<Mutex<Vec<PathBuf>>>,
    shown: Option<Shown>,
    /// Started for one file, so going back from it ends the program
    single: bool,
    bars: bool,
    menu: bool,
    details: bool,
    delete: bool,
    notice: Option<String>,
}

fn kind(path: &Path) -> Option<Kind> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    if extension == "pdf" {
        Some(Kind::Document)
    } else {
        EXTENSIONS
            .contains(&extension.as_str())
            .then_some(Kind::Picture)
    }
}

/// Folders first, then files, 2 before 10
fn list(folder: &Path) -> Vec<Entry> {
    let mut entries: Vec<Entry> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|x| {
            let path = x.path();
            let name = x.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name == "lost+found" {
                return None;
            }
            let kind = if path.is_dir() {
                Kind::Folder
            } else {
                kind(&path)?
            };
            Some(Entry { kind, name, path })
        })
        .collect();
    entries.sort_by(|a, b| {
        (a.kind != Kind::Folder)
            .cmp(&(b.kind != Kind::Folder))
            .then_with(|| natural_cmp(&a.name, &b.name))
    });
    entries
}

fn places() -> Vec<Entry> {
    let entry = |path: PathBuf| {
        Some(Entry {
            kind: Kind::Folder,
            name: path.file_name()?.to_string_lossy().into_owned(),
            path,
        })
    };
    let home = dirs::home_dir();
    let mut places: Vec<Entry> = [
        dirs::picture_dir(),
        dirs::document_dir(),
        dirs::download_dir(),
    ]
    .into_iter()
    .flatten()
    .filter(|x| x.is_dir() && Some(x) != home.as_ref())
    .filter_map(entry)
    .collect();
    if let Some(user) = home.as_ref().and_then(|x| x.file_name()) {
        for root in ["/media", "/run/media"] {
            let mounts = std::fs::read_dir(Path::new(root).join(user));
            let mut mounts: Vec<_> = mounts.into_iter().flatten().flatten().collect();
            mounts.sort_by_key(std::fs::DirEntry::path);
            for mount in mounts.into_iter().map(|x| x.path()).filter(|x| x.is_dir()) {
                places.extend(entry(mount));
            }
        }
    }
    places
}

/// The rows of the grid that a window shows, with one more on each side
fn visible_rows(scroll: f32, height: f32, above: f32, row: f32, rows: usize) -> (usize, usize) {
    let first = ((scroll - above) / row).floor() - 1.0;
    let last = ((scroll + height - above) / row).ceil() + 1.0;
    let first = (first.max(0.0) as usize).min(rows);
    (first, (last.max(0.0) as usize).clamp(first, rows))
}

fn text_of(err: &LoadError) -> String {
    match err {
        LoadError::Password => fl!("error-password"),
        _ => fl!("error-open"),
    }
}

fn key_of(path: &Path, page: usize) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    (path, page).hash(&mut hasher);
    hasher.finish()
}

fn app(message: Message) -> cosmic::Action<Message> {
    cosmic::Action::App(message)
}

fn is_near(near: &Mutex<Vec<PathBuf>>, path: &Path) -> bool {
    near.lock().is_ok_and(|x| x.iter().any(|x| x == path))
}

fn decode(path: PathBuf, near: Arc<Mutex<Vec<PathBuf>>>) -> Task<Message> {
    Task::future(async move {
        let file = path.clone();
        // Somebody who swipes quickly does not wait for the pictures in between
        let picture = fit::run(move || {
            is_near(&near, &file)
                .then(|| fit::preview(&file))
                .transpose()
        });
        app(match picture.await {
            Ok(Some(picture)) => Message::Decoded(path, Ok(picture)),
            Ok(None) => Message::Skipped(path),
            Err(err) => Message::Decoded(path, Err(text_of(&err))),
        })
    })
}

impl Viewer {
    fn list_folder(folder: PathBuf) -> Task<Message> {
        Task::future(async move {
            let path = folder.clone();
            let entries = tokio::task::spawn_blocking(move || list(&path))
                .await
                .unwrap_or_default();
            app(Message::Listed(folder, entries))
        })
    }

    fn columns(&self) -> usize {
        let width = self.size.width - 2.0 * f32::from(MARGIN);
        ((width / TILE).round() as usize).max(2)
    }

    fn tile(&self) -> f32 {
        let columns = self.columns() as f32;
        let width = self.size.width - 2.0 * f32::from(MARGIN);
        ((width - TILE_GAP * (columns - 1.0)) / columns).floor()
    }

    const fn folder_columns(&self) -> usize {
        if self.size.width >= 1000.0 { 3 } else { 2 }
    }

    /// Folders and files of the open folder
    fn parts(&self) -> (&[Entry], &[Entry]) {
        let entries = self.entries.as_deref().unwrap_or_default();
        entries.split_at(entries.partition_point(|x| x.kind == Kind::Folder))
    }

    fn visible(&self) -> (usize, usize) {
        let (folders, files) = self.parts();
        let above = folders.len().div_ceil(self.folder_columns()) as f32 * (FOLDER_HEIGHT + GAP);
        visible_rows(
            self.scroll,
            self.size.height - HEADER,
            above,
            self.tile() + TILE_GAP,
            files.len().div_ceil(self.columns()),
        )
    }

    /// Load what the grid shows, a few at a time, so that a quick scroll does not queue the whole folder
    fn load_thumbnails(&mut self) -> Task<Message> {
        if self.shown.is_some() || self.folder.is_none() {
            return Task::none();
        }
        let (first, last) = self.visible();
        let columns = self.columns();
        let (_, files) = self.parts();
        let visible: Vec<Entry> = files
            .iter()
            .skip(first * columns)
            .take((last - first) * columns)
            .cloned()
            .collect();
        // What the grid shows is the last to go
        for entry in &visible {
            self.thumbnails.promote(&entry.path);
        }
        // First something for each tile, then the sharp ones
        let missing = |x: &&Entry| !self.thumbnails.contains(&x.path);
        let rough = |x: &&Entry| !missing(x) && self.rough.contains(&x.path);
        let next: Vec<(Entry, bool)> = (visible.iter().filter(missing).map(|x| (x, false)))
            .chain(visible.iter().filter(rough).map(|x| (x, true)))
            .filter(|(x, _)| !self.loading.contains(&x.path))
            .take(LOADERS.saturating_sub(self.loading.len()))
            .map(|(x, again)| (x.clone(), again))
            .collect();
        Task::batch(next.into_iter().map(|(entry, again)| {
            self.loading.insert(entry.path.clone());
            let Entry { kind, path, .. } = entry;
            Task::future(async move {
                let file = path.clone();
                let result = fit::run(move || match kind {
                    Kind::Document => pdf::thumbnail(&file, THUMBNAIL).map(|x| (x, true)),
                    _ if again => fit::decode(&file, THUMBNAIL).map(|x| (x.handle, true)),
                    _ => fit::thumbnail(&file, THUMBNAIL),
                });
                let (handle, sharp) = result.await.map_or((None, true), |x| (Some(x.0), x.1));
                app(Message::Thumbnail(path, handle, sharp))
            })
        }))
    }

    fn open(&mut self, path: PathBuf) -> Task<Message> {
        let Some(kind) = kind(&path).or_else(|| path.is_file().then_some(Kind::Picture)) else {
            return Task::none();
        };
        let was_open = self.shown.is_some();
        self.shown = Some(Shown {
            path: path.clone(),
            kind,
            page: 0,
            document: None,
            error: None,
            detail: None,
            wanted: 0,
            editing: None,
        });
        self.menu = false;
        self.details = false;
        self.notice = None;
        self.pages.clear();
        let load = if kind == Kind::Document {
            Task::future(async move {
                let document = pdf::open(&path).await.map_err(|x| text_of(&x));
                app(Message::OpenedDocument(path, document))
            })
        } else {
            self.load_picture(path)
        };
        if was_open {
            load
        } else {
            Task::batch([load, self.fullscreen(true)])
        }
    }

    fn load_picture(&mut self, path: PathBuf) -> Task<Message> {
        self.tell_near();
        if self.pictures.contains(&path) || !self.requested.insert((path.clone(), 0)) {
            return self.load_neighbors();
        }
        decode(path, self.near.clone())
    }

    fn tell_near(&self) {
        let mut paths = Vec::with_capacity(3);
        if let Some(shown) = &self.shown {
            paths.extend(
                [-1, 1]
                    .map(|x| self.neighbor(&shown.path, x).cloned())
                    .into_iter()
                    .flatten(),
            );
            paths.push(shown.path.clone());
        }
        if let Ok(mut near) = self.near.lock() {
            *near = paths;
        }
    }

    /// Once a picture is there, get those beside it ready
    fn load_neighbors(&mut self) -> Task<Message> {
        let Some(shown) = &self.shown else {
            return Task::none();
        };
        let (path, page) = (shown.path.clone(), shown.page);
        let shown_editing = shown.editing.is_some();
        if shown.kind == Kind::Document {
            self.uploads.clear();
            let Some(document) = shown.document.clone() else {
                return Task::none();
            };
            document.show(page);
            let missing: Vec<usize> = [Some(page), page.checked_add(1), page.checked_sub(1)]
                .into_iter()
                .flatten()
                .filter(|x| *x < document.pages.len())
                .filter(|x| !self.pages.contains(&(path.clone(), *x)))
                .filter(|x| self.requested.insert((path.clone(), *x)))
                .collect();
            return Task::batch(missing.into_iter().map(|page| {
                let (path, document) = (path.clone(), document.clone());
                Task::future(async move {
                    let drawn = document.draw(page, PREVIEW).await;
                    app(Message::PageDrawn(path, page, drawn))
                })
            }));
        }
        self.tell_near();
        // The editor needs the memory now
        if shown_editing || !self.pictures.contains(&path) {
            return Task::none();
        }
        let missing: Vec<PathBuf> = [1, -1]
            .into_iter()
            .filter_map(|x| self.neighbor(&path, x))
            .filter(|x| kind(x) == Some(Kind::Picture) && !self.pictures.contains(*x))
            .cloned()
            .collect();
        let mut tasks: Vec<_> = missing
            .into_iter()
            .filter(|x| self.requested.insert((x.clone(), 0)))
            .map(|x| decode(x, self.near.clone()))
            .collect();
        tasks.push(self.upload_neighbors());
        Task::batch(tasks)
    }

    /// The picture as it is drawn, unless it moves
    fn still(&self, path: &Path) -> Option<&Handle> {
        match self.pictures.peek(path)? {
            Ok(x) if x.frames.is_none() => Some(&x.handle),
            _ => None,
        }
    }

    fn beside(&self) -> Vec<Handle> {
        let Some(shown) = &self.shown else {
            return Vec::new();
        };
        [1, -1]
            .into_iter()
            .filter_map(|x| self.neighbor(&shown.path, x))
            .filter_map(|x| self.still(x).cloned())
            .collect()
    }

    fn upload_neighbors(&mut self) -> Task<Message> {
        let mut beside = self.beside();
        let shown = self.shown.as_ref().and_then(|x| self.still(&x.path));
        let shown = shown.map(Handle::id);
        self.uploads.retain(|x| {
            let id = x.handle().id();
            Some(id) == shown || beside.iter().any(|x| x.id() == id)
        });
        beside.retain(|x| self.uploads.iter().all(|y| y.handle().id() != x.id()));
        Task::batch(
            beside
                .into_iter()
                .map(|x| allocate(x).map(|x| app(Message::Uploaded(x.ok())))),
        )
    }

    /// Load what is on the screen if it is not there, and then what is beside it
    fn load_shown(&mut self) -> Task<Message> {
        match &self.shown {
            Some(shown) if shown.kind == Kind::Picture => self.load_picture(shown.path.clone()),
            _ => self.load_neighbors(),
        }
    }

    /// Mark what is on the screen and beside it as used, so that something new pushes out something else
    fn keep_shown(&mut self) {
        let Some(shown) = &self.shown else { return };
        if shown.kind == Kind::Document {
            let page = shown.page;
            for page in [page.checked_sub(1), page.checked_add(1), Some(page)] {
                if let Some(page) = page {
                    self.pages.promote(&(shown.path.clone(), page));
                }
            }
        } else {
            let beside = [-1, 1].map(|x| self.neighbor(&shown.path, x).cloned());
            let current = shown.path.clone();
            for path in beside.into_iter().flatten().chain([current]) {
                self.pictures.promote(&path);
            }
        }
    }

    fn neighbor(&self, path: &Path, step: isize) -> Option<&PathBuf> {
        let i = self.files.iter().position(|x| x == path)?;
        self.files.get(i.checked_add_signed(step)?)
    }

    fn fullscreen(&self, on: bool) -> Task<Message> {
        let mode = if on {
            window::Mode::Fullscreen
        } else {
            window::Mode::Windowed
        };
        self.core
            .main_window_id()
            .map_or_else(Task::none, |id| window::set_mode(id, mode))
    }

    fn close(&mut self) -> Task<Message> {
        if self.single {
            std::process::exit(0);
        }
        self.shown = None;
        self.menu = false;
        self.details = false;
        self.bars = true;
        self.requested.clear();
        self.tell_near();
        // The grid needs the memory more than a picture that may not come back
        self.uploads.clear();
        self.pictures.clear();
        self.pages.clear();
        // SAFETY: it only gives unused memory back
        unsafe { libc::malloc_trim(0) };
        Task::batch([self.fullscreen(false), self.load_thumbnails()])
    }

    fn back(&mut self) -> Task<Message> {
        if self.delete {
            self.delete = false;
        } else if self.details {
            self.details = false;
        } else if self.menu {
            self.menu = false;
        } else if self.shown.is_some() {
            return self.close();
        } else if let Some(folder) = &self.folder {
            let is_place = self.places.iter().any(|x| x.path == *folder);
            let parent = folder.parent().filter(|x| x.parent().is_some());
            let parent = parent.map(Path::to_path_buf).filter(|_| !is_place);
            return self.update(Message::Folder(parent));
        }
        Task::none()
    }

    fn step(&mut self, step: i32) -> Task<Message> {
        let Some(shown) = &self.shown else {
            return Task::none();
        };
        if let Some(document) = &shown.document {
            let page = shown.page.saturating_add_signed(step as isize);
            return self.go_to_page(page.min(document.pages.len() - 1));
        }
        let path = shown.path.clone();
        match self.neighbor(&path, step as isize).cloned() {
            Some(path) => self.open(path),
            None => Task::none(),
        }
    }

    fn go_to_page(&mut self, page: usize) -> Task<Message> {
        if let Some(shown) = &mut self.shown {
            shown.page = page;
            shown.detail = None;
            shown.wanted = 0;
        }
        self.load_neighbors()
    }

    /// Get more pixels when the zoom can show them
    fn sharpen(&mut self, pixels: u32) -> Task<Message> {
        let Some(shown) = &mut self.shown else {
            return Task::none();
        };
        let (decoded, available) = if shown.kind == Kind::Document {
            (PREVIEW, MAX_DETAIL)
        } else {
            match self.pictures.peek(&shown.path) {
                Some(Ok(x)) if x.frames.is_none() => {
                    (x.decoded, x.width.max(x.height).min(MAX_DETAIL))
                }
                _ => return Task::none(),
            }
        };
        // Nobody sees a few pixels more, and the size on the screen is rounded up
        if pixels <= decoded + decoded / 20 || available <= decoded {
            shown.detail = None;
            shown.wanted = 0;
            return Task::none();
        }
        // In steps, so that a little more zoom does not decode again
        let pixels = pixels.next_multiple_of(1024).min(available);
        if pixels <= shown.wanted {
            return Task::none();
        }
        shown.wanted = pixels;
        let (path, page, document) = (shown.path.clone(), shown.page, shown.document.clone());
        Task::future(async move {
            let handle = if let Some(document) = document {
                match document.draw(page, pixels).await {
                    Drawn::Page(handle) => Some(handle),
                    Drawn::Skipped | Drawn::Failed => None,
                }
            } else {
                let file = path.clone();
                fit::run(move || fit::decode(&file, pixels))
                    .await
                    .ok()
                    .map(|x| x.handle)
            };
            app(Message::Detail(path, page, pixels, handle))
        })
    }

    fn sheet_of(&self, path: &Path, page: usize) -> Sheet {
        let mut sheet = Sheet {
            key: key_of(path, page),
            size: Size::new(4.0, 3.0),
            preview: None,
            detail: None,
            frames: None,
        };
        let shown = self.shown.as_ref().filter(|x| x.path == path);
        if let Some(document) = shown.and_then(|x| x.document.as_ref()) {
            if let Some((width, height)) = document.pages.get(page) {
                sheet.size = Size::new(*width, *height);
            }
            sheet.preview = self.pages.peek(&(path.to_path_buf(), page)).cloned();
        } else if let Some(Ok(picture)) = self.pictures.peek(path) {
            sheet.size = Size::new(picture.width as f32, picture.height as f32);
            sheet.preview = Some(picture.handle.clone());
            sheet.frames.clone_from(&picture.frames);
        }
        sheet.detail = shown
            .and_then(|x| x.detail.as_ref())
            .filter(|x| x.0 == page)
            .map(|x| x.1.clone());
        sheet
    }

    fn viewer<'a>(&'a self, shown: &'a Shown) -> Element<'a, Message> {
        let path = &shown.path;
        let error = match self.pictures.peek(path) {
            Some(Err(err)) => Some(err),
            _ => shown.error.as_ref(),
        };
        let is_document = shown.document.is_some();
        let pages = shown.document.as_ref().map_or(1, |x| x.pages.len());
        let neighbor = |step: isize| {
            if is_document {
                let page = shown.page.checked_add_signed(step).filter(|x| *x < pages)?;
                Some(self.sheet_of(path, page))
            } else {
                self.neighbor(path, step).map(|x| self.sheet_of(x, 0))
            }
        };
        let pager = Pager {
            current: self.sheet_of(path, shown.page),
            previous: neighbor(-1),
            next: neighbor(1),
            document: is_document,
            on_event: Box::new(Message::Pager),
        };
        let mut layers: Vec<Element<'_, Message>> = vec![pager.into()];
        if let Some(err) = error {
            layers.push(
                widget::text::title4(err.as_str())
                    .apply(widget::container)
                    .center(Length::Fill)
                    .into(),
            );
        }
        if self.bars {
            layers.push(self.bars(shown, pages));
        }
        if self.menu || self.details {
            // A touch beside the menu closes it
            layers.push(
                widget::mouse_area(
                    widget::container(widget::space::vertical())
                        .width(Length::Fill)
                        .height(Length::Fill),
                )
                .on_press(Message::Back)
                .into(),
            );
            layers.push(if self.details {
                details(path, self.pictures.peek(path))
            } else {
                menu(shown.kind)
            });
        }
        let dark = shown.kind != Kind::Document;
        widget::container(stack(layers).width(Length::Fill).height(Length::Fill))
            .class(theme::Container::custom(move |_| {
                widget::container::Style {
                    background: Some(Background::Color(if dark {
                        Color::BLACK
                    } else {
                        Color::from_rgb(0.2, 0.2, 0.2)
                    })),
                    text_color: Some(Color::WHITE),
                    icon_color: Some(Color::WHITE),
                    ..Default::default()
                }
            }))
            .into()
    }

    fn bars<'a>(&'a self, shown: &'a Shown, pages: usize) -> Element<'a, Message> {
        let count = if shown.document.is_some() {
            (shown.page + 1, pages)
        } else {
            let i = self.files.iter().position(|x| *x == shown.path);
            (i.map_or(1, |x| x + 1), self.files.len())
        };
        let solid = shown.kind == Kind::Document;
        let name = shown.path.file_stem().unwrap_or_default();
        let mut top = widget::row::with_capacity(4)
            .spacing(GAP)
            .align_y(Alignment::Center)
            .push(overlay_button("go-previous-symbolic", Message::Back))
            .push(
                widget::text::title4(name.to_string_lossy().into_owned())
                    .wrapping(cosmic::iced::core::text::Wrapping::None)
                    .width(Length::Fill),
            );
        if count.1 > 1 {
            top = top.push(widget::text::body(format!("{} / {}", count.0, count.1)));
        }
        top = top.push(overlay_button("view-more-symbolic", Message::Menu(true)));
        let mut column = widget::column::with_capacity(4)
            .push(
                widget::container(top)
                    .padding([12, MARGIN])
                    .class(scrim(true, solid)),
            )
            .push(widget::space::vertical());
        if let Some(notice) = &self.notice {
            column = column.push(
                widget::text::heading(notice)
                    .apply(widget::container)
                    .center_x(Length::Fill)
                    .padding([12, 24, 40, 24])
                    .class(scrim(false, solid)),
            );
        }
        if pages > 1 {
            let last = (pages - 1) as f32;
            let slider = widget::slider(0.0..=last, shown.page as f32, |x| {
                Message::Page(x.round() as usize)
            })
            .step(1.0)
            .height(TOUCH);
            // The compositor keeps the lowest edge for its own gestures
            column = column.push(
                widget::container(slider)
                    .padding([12, MARGIN + 16, 28, MARGIN + 16])
                    .class(scrim(false, solid)),
            );
        }
        column.into()
    }

    fn library(&self) -> Element<'_, Message> {
        let mut header = widget::row::with_capacity(2)
            .spacing(GAP)
            .align_y(Alignment::Center)
            .height(HEADER);
        let title = match &self.folder {
            Some(folder) => {
                header = header.push(
                    widget::icon::from_name("go-previous-symbolic")
                        .size(24)
                        .apply(widget::container)
                        .center(TOUCH)
                        .apply(widget::button::custom)
                        .padding(0)
                        .class(theme::Button::Icon)
                        .on_press(Message::Back),
                );
                let name = folder.file_name().unwrap_or_default();
                name.to_string_lossy().into_owned()
            }
            None => fl!("viewer"),
        };
        header = header.push(widget::text::title2(title).width(Length::Fill));
        let content: Element<'_, Message> = if self.folder.is_none() {
            if self.places.is_empty() {
                widget::text::body(fl!("no-places")).into()
            } else {
                self.folders(&self.places)
            }
        } else if self.entries.as_ref().is_some_and(Vec::is_empty) {
            widget::text::body(fl!("empty-folder")).into()
        } else {
            let (folders, files) = self.parts();
            widget::column::with_capacity(2)
                .push(self.folders(folders))
                .push(self.grid(files))
                .into()
        };
        // Another folder starts at its top, not where the last one was
        let id = self.folder.as_deref().unwrap_or_else(|| Path::new("/"));
        widget::column::with_capacity(2)
            .push(widget::container(header).padding([0, MARGIN]))
            .push(
                widget::container(content)
                    .padding([0, MARGIN, 40, MARGIN])
                    .width(Length::Fill)
                    .apply(widget::scrollable)
                    .id(widget::Id::from(id.to_string_lossy().into_owned()))
                    .on_scroll(|x| Message::Scrolled(x.absolute_offset().y))
                    .height(Length::Fill),
            )
            .into()
    }

    fn folders<'a>(&self, folders: &'a [Entry]) -> Element<'a, Message> {
        let columns = self.folder_columns();
        let mut column = widget::column::with_capacity(folders.len() / columns + 1);
        for entries in folders.chunks(columns) {
            let mut row = widget::row::with_capacity(columns).spacing(GAP);
            for entry in entries {
                row = row.push(
                    widget::row::with_capacity(2)
                        .spacing(16)
                        .align_y(Alignment::Center)
                        .push(widget::icon::from_name("folder-symbolic").size(28))
                        .push(
                            widget::text::heading(&entry.name)
                                .width(Length::Fill)
                                .ellipsize(cosmic::iced::core::text::Ellipsize::End(
                                    cosmic::iced::core::text::EllipsizeHeightLimit::Lines(1),
                                )),
                        )
                        .apply(widget::container)
                        .center_y(Length::Fill)
                        .apply(widget::button::custom)
                        .width(Length::Fill)
                        .height(FOLDER_HEIGHT)
                        .padding([0, 20])
                        .class(card())
                        .on_press(Message::Folder(Some(entry.path.clone()))),
                );
            }
            for _ in entries.len()..columns {
                row = row.push(widget::space::horizontal());
            }
            column = column.push(row).push(widget::space::vertical().height(GAP));
        }
        column.into()
    }

    /// Only the rows on the screen are real, which matters for a folder with thousands of photos
    fn grid<'a>(&self, files: &'a [Entry]) -> Element<'a, Message> {
        let columns = self.columns();
        let tile = self.tile();
        let row_height = tile + TILE_GAP;
        let rows = files.len().div_ceil(columns);
        let (first, last) = self.visible();
        let mut column = widget::column::with_capacity(2 * (last - first) + 2)
            .push(widget::space::vertical().height(first as f32 * row_height));
        for entries in files.chunks(columns).skip(first).take(last - first) {
            let mut row = widget::row::with_capacity(columns).spacing(TILE_GAP);
            for entry in entries {
                row = row.push(self.file(entry, tile));
            }
            column = column
                .push(row)
                .push(widget::space::vertical().height(TILE_GAP));
        }
        column
            .push(widget::space::vertical().height((rows - last) as f32 * row_height))
            .into()
    }

    fn file<'a>(&self, entry: &'a Entry, tile: f32) -> Element<'a, Message> {
        let is_document = entry.kind == Kind::Document;
        let icon = |name: &'static str| {
            widget::icon::from_name(name)
                .size(40)
                .apply(widget::container)
                .center(Length::Fill)
        };
        let picture: Element<'_, Message> = match self.thumbnails.peek(&entry.path) {
            Some(Some(handle)) => widget::image(handle.clone())
                .content_fit(ContentFit::Cover)
                .width(Length::Fill)
                .height(Length::Fill)
                .border_radius([8.0; 4])
                .into(),
            Some(None) if is_document => icon("x-office-document-symbolic").into(),
            Some(None) => icon("image-x-generic-symbolic").into(),
            None => widget::space::vertical().into(),
        };
        // Photos have names that say nothing, documents do not
        let content: Element<'_, Message> = if is_document {
            stack(vec![
                picture,
                widget::column::with_capacity(2)
                    .push(widget::space::vertical())
                    .push(
                        widget::text::caption_heading(&entry.name)
                            .ellipsize(cosmic::iced::core::text::Ellipsize::End(
                                cosmic::iced::core::text::EllipsizeHeightLimit::Lines(2),
                            ))
                            .apply(widget::container)
                            .padding(8)
                            .width(Length::Fill)
                            .class(style::label()),
                    )
                    .into(),
            ])
            .into()
        } else {
            picture
        };
        widget::button::custom(content)
            .width(tile)
            .height(tile)
            .padding(0)
            .class(card())
            .on_press(Message::Open(entry.path.clone()))
            .into()
    }

    fn move_to_trash(&mut self) -> Task<Message> {
        self.delete = false;
        let Some(path) = self.shown.as_ref().map(|x| x.path.clone()) else {
            return Task::none();
        };
        if let Err(err) = trash::delete(&path) {
            self.bars = true;
            self.notice = Some(err.to_string());
            return Task::none();
        }
        let next = self.neighbor(&path, 1).or_else(|| self.neighbor(&path, -1));
        let next = next.cloned();
        self.files.retain(|x| *x != path);
        if let Some(entries) = &mut self.entries {
            entries.retain(|x| x.path != path);
        }
        match next {
            Some(path) => self.open(path),
            None => self.close(),
        }
    }

    /// The desktop's viewer has the tools for editing
    fn edit(&mut self) {
        self.menu = false;
        let Some(shown) = &mut self.shown else {
            return;
        };
        let child = std::env::current_exe().and_then(|x| {
            std::process::Command::new(x)
                .arg("--edit")
                .arg(&shown.path)
                .spawn()
        });
        match child {
            // Somebody has to wait for it, or it stays as a zombie
            Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
            Err(err) => {
                self.notice = Some(err.to_string());
                return;
            }
        }
        // The editor holds the whole photo, so only what is on the screen stays here
        shown.editing = Some(shown.wanted);
        shown.detail = None;
        shown.wanted = 0;
        let picture = self.pictures.pop_entry(&shown.path);
        self.pictures.clear();
        if let Some((path, picture)) = picture {
            self.pictures.put(path, picture);
        }
        self.uploads.clear();
        // SAFETY: it only gives unused memory back
        unsafe { libc::malloc_trim(0) };
    }

    /// Load the picture again if it was edited, and get back what was dropped for the editor
    fn check_change(&mut self) -> Task<Message> {
        let editing = self.shown.as_mut().and_then(|x| x.editing.take());
        if let Some(shown) = &mut self.shown
            && let Some(Ok(picture)) = self.pictures.peek(&shown.path)
            && shown.path.metadata().and_then(|x| x.modified()).ok() != picture.modified
        {
            let path = shown.path.clone();
            shown.detail = None;
            shown.wanted = 0;
            self.pictures.pop(&path);
            self.thumbnails.pop(&path);
            return self.load_picture(path);
        }
        match editing {
            Some(pixels) => Task::batch([self.load_shown(), self.sharpen(pixels)]),
            None => Task::none(),
        }
    }

    fn key(&mut self, key: &Key, modifiers: Modifiers) -> Task<Message> {
        match key {
            Key::Named(Named::ArrowLeft) if modifiers == Modifiers::ALT => self.back(),
            Key::Named(Named::BrowserBack | Named::Escape) => self.back(),
            Key::Named(Named::ArrowRight | Named::PageDown) => self.step(1),
            Key::Character(x) if x == " " => self.step(1),
            Key::Named(Named::ArrowLeft | Named::PageUp) => self.step(-1),
            Key::Named(Named::Delete) if self.shown.is_some() => {
                self.delete = true;
                Task::none()
            }
            _ => Task::none(),
        }
    }
}

impl Application for Viewer {
    type Executor = executor::Default;
    type Flags = Option<PathBuf>;
    type Message = Message;
    const APP_ID: &'static str = "com.system76.CosmicViewer";

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    fn init(mut core: Core, path: Self::Flags) -> (Self, Task<Message>) {
        core.window.show_headerbar = false;
        core.window.content_container = false;
        let few = NonZeroUsize::new(4).unwrap_or(NonZeroUsize::MIN);
        let mut app = Self {
            core,
            size: Size::new(1280.0, 800.0),
            folder: None,
            places: places(),
            entries: None,
            scroll: 0.0,
            thumbnails: LruCache::new(NonZeroUsize::new(MAX_THUMBNAILS).unwrap_or(few)),
            loading: HashSet::new(),
            rough: HashSet::new(),
            files: Vec::new(),
            pictures: LruCache::new(few),
            uploads: Vec::new(),
            pages: LruCache::new(few),
            requested: HashSet::new(),
            near: Arc::default(),
            shown: None,
            single: false,
            bars: true,
            menu: false,
            details: false,
            delete: false,
            notice: None,
        };
        let task = match path.and_then(|x| x.canonicalize().ok()) {
            Some(path) if path.is_dir() => app.update(Message::Folder(Some(path))),
            Some(path) => {
                app.single = true;
                app.folder = path.parent().map(Path::to_path_buf);
                let list = app
                    .folder
                    .clone()
                    .map_or_else(Task::none, Self::list_folder);
                Task::batch([app.open(path), list])
            }
            None => Task::none(),
        };
        (app, task)
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Back => return self.back(),
            Message::Folder(folder) => {
                self.folder.clone_from(&folder);
                self.entries = None;
                self.scroll = 0.0;
                match folder {
                    Some(folder) => return Self::list_folder(folder),
                    None => self.places = places(),
                }
            }
            Message::Listed(folder, entries) => {
                if self.folder.as_ref() != Some(&folder) {
                    return Task::none();
                }
                self.files = entries
                    .iter()
                    .filter(|x| x.kind != Kind::Folder)
                    .map(|x| x.path.clone())
                    .collect();
                self.entries = Some(entries);
                return Task::batch([self.load_thumbnails(), self.load_neighbors()]);
            }
            Message::Scrolled(y) => {
                self.scroll = y;
                return self.load_thumbnails();
            }
            Message::Resized(size) => {
                self.size = size;
                return self.load_thumbnails();
            }
            Message::Thumbnail(path, handle, sharp) => {
                self.loading.remove(&path);
                if sharp {
                    let was_rough = self.rough.remove(&path);
                    if handle.is_none() && was_rough {
                        // The tiny picture is better than none
                        return self.load_thumbnails();
                    }
                } else {
                    self.rough.insert(path.clone());
                }
                self.thumbnails.put(path, handle);
                return self.load_thumbnails();
            }
            Message::Uploaded(Some(upload)) => {
                // It may be too late
                let id = upload.handle().id();
                if self.beside().iter().any(|x| x.id() == id)
                    && self.uploads.iter().all(|x| x.handle().id() != id)
                {
                    self.uploads.push(upload);
                }
            }
            Message::Uploaded(None) => {}
            Message::Open(path) => {
                self.bars = true;
                return self.open(path);
            }
            Message::Decoded(path, picture) => {
                self.requested.remove(&(path.clone(), 0));
                // It may be too late
                if self.shown.is_some() {
                    self.keep_shown();
                    self.pictures.put(path, picture);
                    return self.load_shown();
                }
            }
            Message::OpenedDocument(path, document) => {
                if let Some(shown) = self.shown.as_mut().filter(|x| x.path == path) {
                    match document {
                        Ok(document) => shown.document = Some(document),
                        Err(err) => shown.error = Some(err),
                    }
                    return self.load_neighbors();
                }
            }
            Message::Skipped(path) => {
                self.requested.remove(&(path, 0));
                // It may be on the screen again
                return self.load_shown();
            }
            Message::PageDrawn(path, page, drawn) => {
                self.requested.remove(&(path.clone(), page));
                let Some(shown) = self.shown.as_ref().filter(|x| x.path == path) else {
                    return Task::none();
                };
                match drawn {
                    Drawn::Page(handle) => {
                        if shown.page.abs_diff(page) <= 2 {
                            self.keep_shown();
                            self.pages.put((path, page), handle);
                        }
                        return self.load_neighbors();
                    }
                    // It may be on the screen again
                    Drawn::Skipped => return self.load_neighbors(),
                    // Asking again would not help
                    Drawn::Failed => {}
                }
            }
            Message::Detail(path, page, pixels, handle) => {
                if let Some(shown) = &mut self.shown
                    && shown.path == path
                    && shown.page == page
                    && shown.wanted == pixels
                {
                    shown.detail = handle.map(|x| (page, x));
                }
            }
            Message::Page(page) => return self.go_to_page(page),
            Message::Pager(PagerEvent::Tap) => {
                self.bars = !self.bars;
                self.notice = None;
            }
            Message::Pager(PagerEvent::Step(step)) => return self.step(step),
            Message::Pager(PagerEvent::Pixels(pixels)) => return self.sharpen(pixels),
            Message::Menu(open) => self.menu = open,
            Message::Details(open) => {
                self.menu = false;
                self.details = open;
            }
            Message::Edit => self.edit(),
            Message::Focused => return self.check_change(),
            Message::Wallpaper => {
                self.menu = false;
                self.bars = true;
                if let Some(shown) = &self.shown {
                    let result = crate::app::set_wallpaper_cosmic_on(&shown.path, None);
                    self.notice = Some(result.map_or_else(|err| err, |()| fl!("wallpaper-is-set")));
                }
            }
            Message::Delete => {
                self.menu = false;
                self.delete = true;
            }
            Message::DeleteCancel => self.delete = false,
            Message::DeleteConfirm => return self.move_to_trash(),
            Message::Key(key, modifiers) => return self.key(&key, modifiers),
        }
        Task::none()
    }

    fn dialog(&self) -> Option<Element<'_, Message>> {
        if !self.delete {
            return None;
        }
        let name = self.shown.as_ref()?.path.file_name()?.to_string_lossy();
        let button = |name: String, class, message| {
            widget::text::heading(name)
                .apply(widget::container)
                .center_y(Length::Fill)
                .apply(widget::button::custom)
                .height(TOUCH)
                .padding([0, 24])
                .class(class)
                .on_press(message)
        };
        Some(
            widget::dialog()
                .title(fl!("menu-move-to-trash"))
                .body(fl!("trash-body", name = name.into_owned()))
                .secondary_action(button(
                    fl!("wallpaper-cancel"),
                    theme::Button::Standard,
                    Message::DeleteCancel,
                ))
                .primary_action(button(
                    fl!("menu-move-to-trash"),
                    theme::Button::Destructive,
                    Message::DeleteConfirm,
                ))
                .into(),
        )
    }

    fn view(&self) -> Element<'_, Message> {
        match &self.shown {
            Some(shown) => self.viewer(shown),
            None => self.library(),
        }
    }

    fn subscription(&self) -> Subscription<Message> {
        event::listen_with(|event, status, _| match event {
            Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. })
                if status == event::Status::Ignored =>
            {
                Some(Message::Key(key, modifiers))
            }
            Event::Window(window::Event::Opened { size, .. } | window::Event::Resized(size)) => {
                Some(Message::Resized(size))
            }
            Event::Window(window::Event::Focused) => Some(Message::Focused),
            _ => None,
        })
    }
}

fn menu<'a>(kind: Kind) -> Element<'a, Message> {
    let item = |icon: &'static str, name: String, message: Message| {
        widget::row::with_capacity(2)
            .spacing(16)
            .align_y(Alignment::Center)
            .push(widget::icon::from_name(icon).size(20))
            .push(widget::text::body(name))
            .apply(widget::container)
            .center_y(Length::Fill)
            .apply(widget::button::custom)
            .width(Length::Fill)
            .height(52)
            .padding([0, 20])
            .class(theme::Button::MenuItem)
            .on_press(message)
    };
    let mut column = widget::column::with_capacity(4);
    if kind == Kind::Picture {
        column = column
            .push(item("edit-symbolic", fl!("menu-edit"), Message::Edit))
            .push(item(
                "preferences-desktop-wallpaper-symbolic",
                fl!("menu-set-wallpaper"),
                Message::Wallpaper,
            ));
    }
    column = column
        .push(item(
            "dialog-information-symbolic",
            fl!("details"),
            Message::Details(true),
        ))
        .push(item(
            "user-trash-symbolic",
            fl!("menu-move-to-trash"),
            Message::Delete,
        ));
    sheet(column.into(), 300.0)
}

fn details<'a>(path: &Path, picture: Option<&Result<Picture, String>>) -> Element<'a, Message> {
    let mut lines = Vec::new();
    if let Some(Ok(picture)) = picture {
        lines.push(format!("{} × {}", picture.width, picture.height));
    }
    if let Ok(data) = path.metadata() {
        lines.push(crate::app::format_file_size(data.len()));
        if let Ok(time) = data.modified() {
            lines.push(crate::app::format_system_time(time));
        }
    }
    lines.extend(fit::photo_details(path));
    if let Some(folder) = path.parent() {
        lines.push(folder.to_string_lossy().into_owned());
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut column = widget::column::with_capacity(lines.len() + 1)
        .spacing(10)
        .padding([12, 20])
        .push(widget::text::heading(name.into_owned()));
    for line in lines {
        column = column.push(widget::text::body(line));
    }
    sheet(column.into(), 380.0)
}

/// Keep the memory of the program close to what it uses. This has to be called before there are other threads.
pub fn limit_memory() {
    // Without this glibc keeps the memory of pictures that are gone, for each thread that decoded one
    // SAFETY: there are no other threads yet
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
        libc::mallopt(libc::M_MMAP_THRESHOLD, 256 * 1024);
    }
}

/// Start the viewer with a file, a folder, or the library
///
/// # Errors
///
/// Returns an error if the window cannot be opened.
pub fn run(path: Option<PathBuf>) -> cosmic::iced::Result {
    let settings = cosmic::app::Settings::default().size_limits(
        cosmic::iced::Limits::NONE
            .min_width(360.0)
            .min_height(300.0),
    );
    cosmic::app::run::<Viewer>(settings, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_visible_rows() {
        // 100 rows of 200 below 80 points of folders, in a window of 700
        assert_eq!(visible_rows(0.0, 700.0, 80.0, 200.0, 100), (0, 5));
        assert_eq!(visible_rows(10_080.0, 700.0, 80.0, 200.0, 100), (49, 55));
        assert_eq!(visible_rows(19_500.0, 700.0, 80.0, 200.0, 100), (96, 100));
        assert_eq!(visible_rows(0.0, 700.0, 5000.0, 200.0, 100), (0, 0));
        assert_eq!(visible_rows(0.0, 700.0, 0.0, 200.0, 0), (0, 0));
    }

    fn viewer(files: usize) -> Viewer {
        let (mut app, _) = Viewer::init(Core::default(), None);
        app.files = (0..files).map(file).collect();
        app
    }

    fn file(i: usize) -> PathBuf {
        PathBuf::from(format!("/none/{i}.png"))
    }

    fn picture() -> Picture {
        Picture {
            handle: Handle::from_rgba(1, 1, vec![0; 4]),
            width: 4000,
            height: 3000,
            decoded: 1600,
            frames: None,
            modified: None,
        }
    }

    /// Answer everything that was asked for, in some order
    fn decode_all(app: &mut Viewer) {
        while let Some((path, _)) = app.requested.iter().next().cloned() {
            let _ = app.update(Message::Decoded(path, Ok(picture())));
        }
    }

    #[test]
    fn the_shown_picture_stays() {
        let mut app = viewer(12);
        let _ = app.update(Message::Open(file(5)));
        decode_all(&mut app);
        for step in [1, 1, -1, -1, -1, 1, 1, 1, 1, -1, -1] {
            let _ = app.step(step);
            decode_all(&mut app);
            let path = app.shown.as_ref().unwrap().path.clone();
            for beside in [-1, 0, 1] {
                let path = app.neighbor(&path, beside).unwrap();
                assert!(app.pictures.contains(path), "{}", path.display());
            }
        }
    }

    #[test]
    fn only_neighbors_stay_uploaded() {
        let mut app = viewer(9);
        let _ = app.update(Message::Open(file(4)));
        decode_all(&mut app);
        // What the renderer does
        let upload = |app: &mut Viewer| {
            for handle in app.beside() {
                // SAFETY: nothing is drawn here
                let upload =
                    unsafe { cosmic::iced::core::image::allocate(&handle, Size::new(1, 1)) };
                let _ = app.update(Message::Uploaded(Some(upload)));
            }
        };
        upload(&mut app);
        upload(&mut app);
        assert_eq!(app.uploads.len(), 2);
        let _ = app.step(1);
        // The one that is shown now, but not the one two pictures away
        assert_eq!(app.uploads.len(), 1);
        decode_all(&mut app);
        upload(&mut app);
        assert_eq!(app.uploads.len(), 3);
        let _ = app.close();
        assert!(app.uploads.is_empty());
    }

    #[test]
    fn visible_thumbnails_stay() {
        let mut app = viewer(0);
        let folder = PathBuf::from("/none");
        app.folder = Some(folder.clone());
        let entries = (0..500)
            .map(|i| Entry {
                kind: Kind::Picture,
                name: String::new(),
                path: file(i),
            })
            .collect();
        let _ = app.update(Message::Listed(folder, entries));
        let load = |app: &mut Viewer| {
            while let Some(path) = app.loading.iter().next().cloned() {
                let _ = app.update(Message::Thumbnail(path, None, true));
            }
        };
        load(&mut app);
        // Down and back up, until the first ones would be the oldest
        for y in [300.0, 0.0, 600.0, 0.0, 1200.0, 0.0, 1800.0, 0.0, 2400.0] {
            let _ = app.update(Message::Scrolled(y));
            load(&mut app);
        }
        assert_eq!(app.thumbnails.len(), MAX_THUMBNAILS);
        assert!(app.thumbnails.contains(&file(0)));
        assert!(!app.thumbnails.contains(&file(499)));
    }

    #[test]
    fn rough_thumbnails_come_first() {
        let mut app = viewer(0);
        let folder = PathBuf::from("/none");
        app.folder = Some(folder.clone());
        let entries = (0..4)
            .map(|i| Entry {
                kind: Kind::Picture,
                name: String::new(),
                path: file(i),
            })
            .collect();
        let _ = app.update(Message::Listed(folder, entries));
        let handle = || Some(Handle::from_rgba(1, 1, vec![0; 4]));
        for i in 0..4 {
            assert!(app.loading.contains(&file(i)) && app.rough.len() == i);
            let _ = app.update(Message::Thumbnail(file(i), handle(), false));
        }
        assert!(!app.loading.is_empty());
        while let Some(path) = app.loading.iter().next().cloned() {
            let _ = app.update(Message::Thumbnail(path, None, true));
        }
        assert!(app.rough.is_empty());
        assert!((0..4).all(|i| matches!(app.thumbnails.peek(&file(i)), Some(Some(_)))));
    }

    #[test]
    fn a_skipped_picture_is_asked_for_again() {
        let mut app = viewer(9);
        let _ = app.update(Message::Open(file(4)));
        let _ = app.step(1);
        let _ = app.step(1);
        assert!(is_near(&app.near, &file(5)) && is_near(&app.near, &file(7)));
        assert!(!is_near(&app.near, &file(4)));
        let _ = app.update(Message::Skipped(file(4)));
        assert!(!app.requested.contains(&(file(4), 0)));
        // Back before the answer comes
        let _ = app.step(-1);
        let _ = app.step(-1);
        assert!(app.requested.contains(&(file(4), 0)));
        let _ = app.update(Message::Skipped(file(4)));
        assert!(app.requested.contains(&(file(4), 0)));
        let _ = app.close();
        assert!(!is_near(&app.near, &file(4)));
    }

    #[test]
    fn only_zoom_needs_more_pixels() {
        let mut app = viewer(1);
        let _ = app.update(Message::Open(file(0)));
        decode_all(&mut app);
        let mut wanted = |pixels| {
            let _ = app.sharpen(pixels);
            app.shown.as_ref().unwrap().wanted
        };
        assert_eq!(wanted(1200), 0);
        assert_eq!(wanted(1601), 0);
        assert_eq!(wanted(2400), 3072);
        assert_eq!(wanted(9000), 4000);
        assert_eq!(wanted(1601), 0);
    }

    /// A document with empty pages
    fn document(pages: usize) -> Document {
        let kids: String = (0..pages).map(|i| format!("{} 0 R ", i + 3)).collect();
        let mut objects = vec![
            "<</Type/Catalog/Pages 2 0 R>>".to_string(),
            format!("<</Type/Pages/Kids[{kids}]/Count {pages}>>"),
        ];
        objects.extend((0..pages).map(|_| {
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 100]/Resources<<>>>>".to_string()
        }));
        let mut data = String::from("%PDF-1.4\n");
        let mut table = String::from("0000000000 65535 f \n");
        for (i, object) in objects.iter().enumerate() {
            table += &format!("{:010} 00000 n \n", data.len());
            data += &format!("{} 0 obj\n{object}\nendobj\n", i + 1);
        }
        let (start, size) = (data.len(), objects.len() + 1);
        data += &format!("xref\n0 {size}\n{table}trailer<</Size {size}/Root 1 0 R>>\n");
        data += &format!("startxref\n{start}\n%%EOF");
        let path = std::env::temp_dir().join(format!("viewer-pages-{}.pdf", std::process::id()));
        std::fs::write(&path, data).unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let document = runtime.block_on(pdf::open(&path)).unwrap();
        std::fs::remove_file(path).unwrap();
        document
    }

    #[test]
    fn the_shown_page_stays() {
        let mut app = viewer(0);
        let path = PathBuf::from("/none/a.pdf");
        let _ = app.update(Message::Open(path.clone()));
        let _ = app.update(Message::OpenedDocument(path.clone(), Ok(document(8))));
        for page in [0, 1, 2, 3, 2, 1, 2, 3, 4, 5, 4, 3, 7, 0] {
            let _ = app.update(Message::Page(page));
            while let Some((path, page)) = app.requested.iter().next().cloned() {
                let drawn = Drawn::Page(Handle::from_rgba(1, 1, vec![0; 4]));
                let _ = app.update(Message::PageDrawn(path, page, drawn));
            }
            assert!(app.pages.contains(&(path.clone(), page)), "{page}");
        }
    }

    #[test]
    fn kinds() {
        assert_eq!(kind(Path::new("a.PDF")), Some(Kind::Document));
        assert_eq!(kind(Path::new("a.jpeg")), Some(Kind::Picture));
        assert_eq!(kind(Path::new("a.txt")), None);
    }
}
