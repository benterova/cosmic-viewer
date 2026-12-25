// SPDX-License-Identifier: GPL-3.0-only

//! Decoding for small devices: a picture is decoded to the size that the screen needs, turned as its camera says, and
//! nothing else is kept. A 48 megapixel photo takes about 12 MB in this way instead of 190 MB.

use crate::loader::{
    LoadError, decode_jpeg_scaled, extract_exif_thumbnail, fast_resize_rgba, load_heif, load_svg_at,
};
use cosmic::widget::image::Handle;
use image::{
    AnimationDecoder, DynamicImage, ImageDecoder, ImageReader, RgbaImage,
    codecs::{gif::GifDecoder, webp::WebPDecoder},
    metadata::Orientation,
};
use std::{
    fs::File,
    io::BufReader,
    path::Path,
    sync::{Arc, OnceLock},
    time::{Duration, SystemTime},
};

/// The pixels of the tablet's screen
const SCREEN: (f32, f32) = (1920.0, 1200.0);

/// The frames of an animation may take this much memory. A longer one shows only its first frame.
const MAX_ANIMATION: usize = 96 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct Picture {
    pub handle: Handle,
    /// Size of the file's picture as it is shown, not of the decoded one
    pub width: u32,
    pub height: u32,
    /// The longest side that was decoded
    pub decoded: u32,
    pub frames: Option<Arc<Vec<(Handle, Duration)>>>,
    pub modified: Option<SystemTime>,
}

/// Decoding all of a folder at once on 8 cores would need more memory than there is
fn pool() -> &'static rayon::ThreadPool {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .thread_name(|i| format!("decode-{i}"))
            .build()
            .expect("two threads can be started")
    })
}

/// Run `f` on one of the few threads for decoding
///
/// # Errors
///
/// Returns [`LoadError`] if `f` does, or if it panics.
pub async fn run<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, LoadError> + Send + 'static,
) -> Result<T, LoadError> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    pool().spawn(move || {
        // Damaged files make some decoders panic, which would end the whole pool
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        let _ = tx.send(result.unwrap_or(Err(LoadError::Cancelled)));
    });
    rx.await.map_err(|_| LoadError::Cancelled)?
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|x| x.to_str())
        .map(str::to_lowercase)
        .unwrap_or_default()
}

fn exif(path: &Path) -> Option<exif::Exif> {
    let mut reader = BufReader::new(File::open(path).ok()?);
    exif::Reader::new().read_from_container(&mut reader).ok()
}

fn orientation(path: &Path) -> Orientation {
    exif(path)
        .and_then(|x| {
            let field = x.get_field(exif::Tag::Orientation, exif::In::PRIMARY)?;
            Orientation::from_exif(field.value.get_uint(0)? as u8)
        })
        .unwrap_or(Orientation::NoTransforms)
}

const fn swaps_sides(orientation: Orientation) -> bool {
    matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    )
}

/// Camera and time of a photo
#[must_use]
pub fn photo_details(path: &Path) -> Vec<String> {
    let Some(exif) = exif(path) else {
        return Vec::new();
    };
    [
        exif::Tag::DateTimeOriginal,
        exif::Tag::Model,
        exif::Tag::ExposureTime,
        exif::Tag::FNumber,
        exif::Tag::PhotographicSensitivity,
    ]
    .into_iter()
    .filter_map(|tag| exif.get_field(tag, exif::In::PRIMARY))
    .map(|x| {
        let value = x.display_value().with_unit(&exif).to_string();
        let value = value.trim_matches('"').to_string();
        if x.tag == exif::Tag::PhotographicSensitivity {
            format!("ISO {value}")
        } else {
            value
        }
    })
    .filter(|x| !x.is_empty())
    .collect()
}

/// The longest side of a picture that fills the screen, whichever way the tablet is turned. So a turn needs no new
/// decoding, and a photo of 8 or 12 megapixels can be decoded at half its size.
fn screen_side(width: u32, height: u32) -> u32 {
    let (long, short) = (width.max(height) as f32, width.min(height).max(1) as f32);
    (SCREEN.1 * long / short).ceil().min(SCREEN.0) as u32
}

/// Decode a picture so that its longest side is at most `side`
///
/// # Errors
///
/// Returns [`LoadError`] if the file cannot be read or decoded.
pub fn decode(path: &Path, side: u32) -> Result<Picture, LoadError> {
    decode_to(path, |_, _| side)
}

/// Decode a picture for the whole screen
///
/// # Errors
///
/// Returns [`LoadError`] if the file cannot be read or decoded.
pub fn preview(path: &Path) -> Result<Picture, LoadError> {
    decode_to(path, screen_side)
}

/// `side` tells the longest side for the size of the file's picture
fn decode_to(path: &Path, side: impl Fn(u32, u32) -> u32) -> Result<Picture, LoadError> {
    let modified = path.metadata().and_then(|x| x.modified()).ok();
    let extension = extension(path);
    if matches!(extension.as_str(), "gif" | "webp")
        && let Some(mut picture) = animation(path, &extension, &side)?
    {
        picture.modified = modified;
        return Ok(picture);
    }
    let ((width, height), (w, h, pixels)) = match extension.as_str() {
        "svg" => {
            // Its size is not known yet, so it gets the most
            let x = load_svg_at(path, side(u32::MAX, 1))?;
            let pixels = x.image.to_rgba8().into_raw();
            // Vectors are sharp at each size, so there is always more to see
            ((x.width * 4, x.height * 4), (x.width, x.height, pixels))
        }
        "heif" | "heic" | "avif" => {
            let x = load_heif(path)?;
            shrink(x.image.into_rgba8(), &side)?
        }
        "jpg" | "jpeg" => {
            let scaled = image::image_dimensions(path)
                .ok()
                .and_then(|(w, h)| Some(((w, h), decode_jpeg_scaled(path, side(w, h)).ok()?)));
            match scaled {
                Some(x) => x,
                None => shrink(open(path)?.into_rgba8(), &side)?,
            }
        }
        "jxl" | "qoi" | "ff" | "farbfeld" | "hdr" | "pbm" | "pgm" | "ppm" | "pnm" => {
            let x = crate::loader::load_with_zune(path)?;
            shrink(x.image.into_rgba8(), &side)?
        }
        _ => shrink(open(path)?.into_rgba8(), &side)?,
    };
    // libheif turns the picture itself
    let orientation = if matches!(extension.as_str(), "heif" | "heic" | "avif" | "svg") {
        Orientation::NoTransforms
    } else {
        orientation(path)
    };
    let (w, h, pixels) = turn(w, h, pixels, orientation)?;
    let (width, height) = if swaps_sides(orientation) {
        (height, width)
    } else {
        (width, height)
    };
    Ok(Picture {
        handle: Handle::from_rgba(w, h, pixels),
        width,
        height,
        decoded: w.max(h),
        frames: None,
        modified,
    })
}

fn open(path: &Path) -> Result<DynamicImage, LoadError> {
    // Many files have the wrong extension
    Ok(ImageReader::open(path)?.with_guessed_format()?.decode()?)
}

type Pixels = (u32, u32, Vec<u8>);

fn shrink(
    image: RgbaImage,
    side: &impl Fn(u32, u32) -> u32,
) -> Result<((u32, u32), Pixels), LoadError> {
    let (width, height) = image.dimensions();
    let side = side(width, height);
    let pixels = image.into_raw();
    let pixels = if width.max(height) > side {
        fast_resize_rgba(&pixels, width, height, side)?
    } else {
        (width, height, pixels)
    };
    Ok(((width, height), pixels))
}

fn turn(
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    orientation: Orientation,
) -> Result<Pixels, LoadError> {
    if orientation == Orientation::NoTransforms {
        return Ok((width, height, pixels));
    }
    let image = RgbaImage::from_raw(width, height, pixels)
        .ok_or_else(|| LoadError::UnsupportedFormat("wrong size of the picture".into()))?;
    let mut image = DynamicImage::ImageRgba8(image);
    image.apply_orientation(orientation);
    Ok((image.width(), image.height(), image.into_rgba8().into_raw()))
}

/// The frames of a GIF or WebP, or `None` if it does not move
fn animation(
    path: &Path,
    extension: &str,
    side: &impl Fn(u32, u32) -> u32,
) -> Result<Option<Picture>, LoadError> {
    let reader = BufReader::new(File::open(path)?);
    let (size, frames) = if extension == "gif" {
        let Ok(decoder) = GifDecoder::new(reader) else {
            return Ok(None);
        };
        (decoder.dimensions(), decoder.into_frames())
    } else {
        let Ok(decoder) = WebPDecoder::new(reader) else {
            return Ok(None);
        };
        if !decoder.has_animation() {
            return Ok(None);
        }
        (decoder.dimensions(), decoder.into_frames())
    };
    let mut list = Vec::new();
    let mut memory = 0;
    for frame in frames {
        let Ok(frame) = frame else { break };
        let delay = Duration::from(frame.delay());
        let (_, (w, h, pixels)) = shrink(frame.into_buffer(), side)?;
        memory += pixels.len();
        if memory > MAX_ANIMATION {
            list.truncate(1);
            break;
        }
        // Browsers do the same with files that ask for no delay at all
        let delay = if delay < Duration::from_millis(20) {
            Duration::from_millis(100)
        } else {
            delay
        };
        list.push((Handle::from_rgba(w, h, pixels), delay));
    }
    let Some((handle, _)) = list.first().cloned() else {
        return Ok(None);
    };
    Ok(Some(Picture {
        handle,
        width: size.0,
        height: size.1,
        decoded: size.0.max(size.1).min(side(size.0, size.1)),
        frames: (list.len() > 1).then(|| Arc::new(list)),
        modified: None,
    }))
}

/// A small version of a picture for a grid, and whether it is as sharp as `side` asks for. If not, [`decode`] gives a
/// better one.
///
/// # Errors
///
/// Returns [`LoadError`] if the file cannot be read or decoded.
pub fn thumbnail(path: &Path, side: u32) -> Result<(Handle, bool), LoadError> {
    // The camera puts a small one into the file, which is read much faster
    if matches!(extension(path).as_str(), "jpg" | "jpeg")
        && let Ok((w, h, pixels)) = extract_exif_thumbnail(path, side)
        && w.max(h) >= side / 2
    {
        let (w, h, pixels) = turn(w, h, pixels, orientation(path))?;
        return Ok((Handle::from_rgba(w, h, pixels), w.max(h) >= side));
    }
    decode(path, side).map(|x| (x.handle, true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, codecs::gif::GifEncoder};

    fn folder(name: &str) -> std::path::PathBuf {
        let folder = std::env::temp_dir().join(format!("viewer-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn large_pictures_shrink() {
        let folder = folder("shrink");
        let image = RgbaImage::from_pixel(3000, 1000, Rgba([10, 20, 30, 255]));
        for name in ["a.png", "b.jpg", "c.webp"] {
            let path = folder.join(name);
            DynamicImage::ImageRgba8(image.clone())
                .into_rgb8()
                .save(&path)
                .unwrap();
            let picture = decode(&path, 600).unwrap();
            assert_eq!((picture.width, picture.height), (3000, 1000), "{name}");
            assert_eq!(picture.decoded, 600, "{name}");
            // Small ones stay as they are
            assert_eq!(decode(&path, 5000).unwrap().decoded, 3000, "{name}");
        }
        // The name is wrong, the content counts
        std::fs::copy(folder.join("a.png"), folder.join("d.bmp")).unwrap();
        assert_eq!(decode(&folder.join("d.bmp"), 600).unwrap().width, 3000);
        std::fs::write(folder.join("e.png"), "nothing").unwrap();
        assert!(decode(&folder.join("e.png"), 600).is_err());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_preview_fills_the_screen_both_ways() {
        // Half of a photo with 8 or 12 megapixels is enough
        assert_eq!(screen_side(4032, 3024), 1600);
        assert_eq!(screen_side(2448, 3264), 1600);
        assert_eq!(screen_side(1000, 1000), 1200);
        assert_eq!(screen_side(3264, 1836), 1920);
        assert_eq!(screen_side(20_000, 100), 1920);
        assert_eq!(screen_side(u32::MAX, 1), 1920);

        let folder = folder("preview");
        let path = folder.join("a.jpg");
        image::RgbImage::new(4032, 3024).save(&path).unwrap();
        let picture = preview(&path).unwrap();
        assert_eq!((picture.width, picture.height), (4032, 3024));
        assert_eq!(picture.decoded, 1600);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn animations_have_frames() {
        let folder = folder("animation");
        let path = folder.join("a.gif");
        let mut encoder = GifEncoder::new(File::create(&path).unwrap());
        for i in 0..3 {
            let image = RgbaImage::from_pixel(80, 40, Rgba([i * 80, 0, 0, 255]));
            encoder.encode_frame(image::Frame::new(image)).unwrap();
        }
        drop(encoder);
        let picture = decode(&path, 600).unwrap();
        let frames = picture.frames.unwrap();
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0].1, Duration::from_millis(100));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn turns_pictures() {
        let pixels = [[1; 4], [2; 4]].concat();
        let (w, h, pixels) = turn(2, 1, pixels, Orientation::Rotate90).unwrap();
        assert_eq!((w, h), (1, 2));
        assert_eq!(pixels, [[1; 4], [2; 4]].concat());
        assert!(swaps_sides(Orientation::Rotate90));
        assert!(!swaps_sides(Orientation::Rotate180));
    }
}
