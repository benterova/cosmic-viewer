// SPDX-License-Identifier: GPL-3.0-only

pub mod app;
pub mod icon_cache;
pub mod key_binds;
pub mod localize;
pub mod menu;
pub mod message;
pub mod tablet;
pub mod watcher;

use app::CosmicViewer;
use cosmic::{
    app::{Settings, run},
    iced::Limits,
    widget::icon,
};
use std::{
    env::{args, var},
    path::PathBuf,
    sync::{Mutex, OnceLock},
};

use crate::icon_cache::IconCache;

static ICON_CACHE: OnceLock<Mutex<IconCache>> = OnceLock::new();

pub fn icon_cache_get(name: &'static str) -> icon::Handle {
    let mut icon_cache = ICON_CACHE.get().unwrap().lock().unwrap();
    icon_cache.get(name)
}

fn main() -> cosmic::iced::Result {
    let mut arguments = args().skip(1).peekable();
    let edit = arguments.next_if(|x| x == "--edit").is_some();
    if cosmic::config::tablet_mode() {
        tablet::limit_memory();
        if !edit {
            return tablet::run(arguments.next().map(PathBuf::from));
        }
    }

    ICON_CACHE.get_or_init(|| Mutex::new(IconCache::new()));

    let settings = Settings::default()
        .exit_on_close(false)
        .size_limits(Limits::NONE.min_width(360.0).min_height(300.0));

    // Get the image if opened from the file manager or cli
    let mut optional_image = arguments.next().map(PathBuf::from);

    // Make /home/$USER/Pictures the default directory to open to.
    if optional_image.is_none() {
        optional_image = Some(
            var("HOME")
                .map(PathBuf::from)
                .expect("/home/$USER should exist")
                .join("Pictures"),
        );
    }

    run::<CosmicViewer>(settings, optional_image)
}
