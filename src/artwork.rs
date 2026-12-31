/// prepares and stores cover art.
///
/// a dropped image becomes an 800x800 JPEG at quality 85. images that are not square are cropped
/// around the centre, not stretched. smaller images are enlarged.
use id3::frame::{Picture, PictureType};
use id3::{ErrorKind, Tag, TagLike};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, ImageReader, RgbaImage};

use std::error::Error;
use std::io::{BufRead, Cursor, Seek};
use std::path::Path;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub const ARTWORK_SIZE: u32 = 800;
pub const JPEG_QUALITY: u8 = 85;

// large enough to stay sharp on a high resolution screen
const THUMBNAIL_SIZE: u32 = 256;

// heic, heif and avif can't be decoded. they are listed so that the user is told about the image
// and not about an invalid mp3
const IMAGE_EXTENSIONS: [&str; 12] = [
    "jpg", "jpeg", "jfif", "png", "webp", "gif", "bmp", "tif", "tiff", "heic", "heif", "avif",
];

/// The formats that `prepare` can read, for the file picker.
pub fn readable_extensions() -> impl Iterator<Item = &'static str> {
    IMAGE_EXTENSIONS
        .into_iter()
        .filter(|extension| !["heic", "heif", "avif"].contains(extension))
}

/// Tells dropped artwork from dropped music by the file name.
pub fn is_image(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            IMAGE_EXTENSIONS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(extension))
        })
}

/// Turns an image file into the JPEG that is stored in the mp3.
pub fn prepare(path: &Path) -> Result<Vec<u8>> {
    prepare_image(ImageReader::open(path)?)
}

fn prepare_image<R: BufRead + Seek>(reader: ImageReader<R>) -> Result<Vec<u8>> {
    let (image, colour_profile) = decode(reader)?;

    let side = image.width().min(image.height());
    let left = (image.width() - side) / 2;
    let top = (image.height() - side) / 2;

    // crop first, because enlarging a long thin image could use up the memory
    let square = flatten(image.crop_imm(left, top, side, side));
    let resized = square
        .resize_exact(ARTWORK_SIZE, ARTWORK_SIZE, FilterType::Lanczos3)
        .into_rgb8();

    let mut jpeg = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut jpeg, JPEG_QUALITY);
    if let Some(profile) = colour_profile {
        encoder.set_icc_profile(profile)?;
    }
    encoder.encode_image(&resized)?;

    Ok(jpeg)
}

/// Makes a small preview that keeps the proportions of the image.
pub fn thumbnail(bytes: &[u8]) -> Result<RgbaImage> {
    let (image, _) = decode(ImageReader::new(Cursor::new(bytes)))?;

    Ok(image.thumbnail(THUMBNAIL_SIZE, THUMBNAIL_SIZE).into_rgba8())
}

/// A picture that is ready to be stored as the front cover.
#[derive(Clone)]
pub struct Cover {
    pub mime_type: &'static str,
    pub data: Vec<u8>,
}

impl Cover {
    /// For an image that `prepare` made.
    pub fn from_prepared(jpeg: Vec<u8>) -> Self {
        Self { mime_type: "image/jpeg", data: jpeg }
    }

    /// For a cover that is already in an mp3. A JPEG or PNG is used exactly as it is, so that
    /// copying it to other files doesn't lower its quality. Other formats become an 800x800 JPEG.
    pub fn from_mp3(data: Vec<u8>) -> Result<Self> {
        match image::guess_format(&data)? {
            ImageFormat::Jpeg => Ok(Self::from_prepared(data)),
            ImageFormat::Png => Ok(Self { mime_type: "image/png", data }),
            _ => Ok(Self::from_prepared(prepare_image(ImageReader::new(Cursor::new(data)))?)),
        }
    }
}

/// Reads the cover stored in an mp3. None means it has no artwork.
pub fn read_cover(path: &Path) -> Result<Option<Vec<u8>>> {
    let tag = match Tag::read_from_path(path) {
        Ok(tag) => tag,
        Err(error) if matches!(error.kind, ErrorKind::NoTag) => return Ok(None),
        Err(error) => return Err(error.into()),
    };

    Ok(main_picture(&tag).map(|picture| picture.data.clone()))
}

fn main_picture(tag: &Tag) -> Option<&Picture> {
    [PictureType::CoverFront, PictureType::Other]
        .into_iter()
        .find_map(|kind| tag.pictures().find(|picture| picture.picture_type == kind))
        .or_else(|| tag.pictures().next())
}

/// Like `replace_cover`, but leaves a file that already shows this cover alone. Returns whether
/// anything changed.
pub fn set_cover(tag: &mut Tag, cover: &Cover) -> bool {
    if main_picture(tag).is_some_and(|picture| picture.data == cover.data) {
        return false;
    }

    put_cover(tag, cover.mime_type, &cover.data);
    true
}

/// Replaces the front cover. Back covers, artist photos and other pictures are kept.
pub fn replace_cover(tag: &mut Tag, jpeg: &[u8]) {
    put_cover(tag, "image/jpeg", jpeg);
}

fn put_cover(tag: &mut Tag, mime_type: &str, data: &[u8]) {
    let has_front_cover = tag
        .pictures()
        .any(|picture| picture.picture_type == PictureType::CoverFront);

    // some programs store the cover as "other". leaving it would keep the old art in the file
    tag.remove_picture_by_type(if has_front_cover {
        PictureType::CoverFront
    } else {
        PictureType::Other
    });

    tag.add_frame(Picture {
        mime_type: mime_type.to_string(),
        picture_type: PictureType::CoverFront,
        description: String::new(),
        data: data.to_vec(),
    });
}

// returns the image the right way up, and its colour profile if the JPEG can use it
fn decode<R: BufRead + Seek>(reader: ImageReader<R>) -> Result<(DynamicImage, Option<Vec<u8>>)> {
    // go by the content, because the file name can be wrong
    let mut decoder = reader.with_guessed_format()?.into_decoder()?;

    // damaged extra data should not stop the image from being used
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let colour_profile = decoder
        .icc_profile()
        .unwrap_or_default()
        .filter(|profile| profile.get(16..20) == Some(b"RGB ".as_slice()));

    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);

    Ok((image, colour_profile))
}

// JPEG has no transparency, so put transparent images on white
fn flatten(image: DynamicImage) -> DynamicImage {
    if !image.color().has_alpha() {
        return image;
    }

    let mut image = image.into_rgba8();
    for pixel in image.pixels_mut() {
        let alpha = u32::from(pixel[3]);
        for channel in &mut pixel.0[..3] {
            *channel = ((u32::from(*channel) * alpha + 255 * (255 - alpha)) / 255) as u8;
        }
        pixel[3] = 255;
    }

    image.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::safe_save::edit_tag;
    use id3::Version;
    use image::{ImageFormat, Rgb, RgbImage, Rgba};
    use std::path::PathBuf;

    // stands in for the audio. artwork must never touch it
    const AUDIO: &[u8] = &[0xFF, 0xFB, 0x90, 0x64, 1, 2, 3, 4, 5, 6, 7, 8];

    struct TestFile(PathBuf);

    impl TestFile {
        fn new(name: &str) -> Self {
            Self(std::env::temp_dir().join(format!("artwork-{}-{name}", std::process::id())))
        }

        fn image(name: &str, image: impl Into<DynamicImage>, format: ImageFormat) -> Self {
            let file = Self::new(name);
            image.into().save_with_format(&file.0, format).unwrap();
            file
        }

        fn mp3(name: &str, tag: &Tag) -> Self {
            let file = Self::new(name);
            std::fs::write(&file.0, AUDIO).unwrap();
            tag.write_to_path(&file.0, tag.version()).unwrap();
            file
        }
    }

    impl Drop for TestFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn picture(picture_type: PictureType, description: &str, data: &[u8]) -> Picture {
        Picture {
            mime_type: "image/png".to_string(),
            picture_type,
            description: description.to_string(),
            data: data.to_vec(),
        }
    }

    fn assert_near(pixel: &Rgb<u8>, expected: [u8; 3]) {
        for (actual, expected) in pixel.0.iter().zip(expected) {
            assert!(actual.abs_diff(expected) < 12, "{pixel:?} is not {expected:?}");
        }
    }

    fn prepared(file: &TestFile) -> RgbImage {
        let jpeg = prepare(&file.0).unwrap();
        assert_eq!(image::guess_format(&jpeg).unwrap(), ImageFormat::Jpeg);
        let image = image::load_from_memory(&jpeg).unwrap().into_rgb8();
        assert_eq!(image.dimensions(), (800, 800));
        image
    }

    #[test]
    fn every_supported_format_and_shape_becomes_800_square() {
        for (format, extension) in [
            (ImageFormat::Jpeg, "jpg"),
            (ImageFormat::Png, "png"),
            (ImageFormat::WebP, "webp"),
            (ImageFormat::Gif, "gif"),
            (ImageFormat::Bmp, "bmp"),
            (ImageFormat::Tiff, "tiff"),
        ] {
            let source = RgbImage::from_pixel(60, 40, Rgb([200, 40, 90]));
            let file = TestFile::image(&format!("format.{extension}"), source, format);

            assert!(is_image(&file.0));
            assert_near(prepared(&file).get_pixel(400, 400), [200, 40, 90]);
        }

        for (width, height) in [(1600, 900), (300, 500), (800, 800), (2000, 1)] {
            let source = RgbImage::from_pixel(width, height, Rgb([200, 40, 90]));
            let name = format!("shape-{width}x{height}.png");
            let file = TestFile::image(&name, source, ImageFormat::Png);

            assert_near(prepared(&file).get_pixel(400, 400), [200, 40, 90]);
        }
    }

    // the standard luminance table scaled to quality 85 starts with 5, 3, 4, 4
    #[test]
    fn jpeg_is_written_at_quality_85() {
        let file = TestFile::image("quality.png", RgbImage::new(10, 10), ImageFormat::Png);
        let jpeg = prepare(&file.0).unwrap();
        let table = jpeg.windows(2).position(|w| w == [0xFF, 0xDB]).unwrap();

        assert_eq!(jpeg[table + 5..table + 9], [5, 3, 4, 4]);
    }

    #[test]
    fn wide_image_is_cropped_around_the_centre_and_not_stretched() {
        // red and blue ends with a green square in the middle
        let source = RgbImage::from_fn(900, 300, |x, _| match x {
            0..300 => Rgb([255, 0, 0]),
            300..600 => Rgb([0, 255, 0]),
            _ => Rgb([0, 0, 255]),
        });
        let image = prepared(&TestFile::image("crop.png", source, ImageFormat::Png));

        for x in [5, 400, 795] {
            assert_near(image.get_pixel(x, 400), [0, 255, 0]);
        }
    }

    #[test]
    fn transparent_areas_become_white() {
        let source = RgbaImage::from_pixel(50, 50, Rgba([10, 200, 10, 0]));
        let image = prepared(&TestFile::image("clear.png", source, ImageFormat::Png));

        assert_near(image.get_pixel(400, 400), [255, 255, 255]);
    }

    #[test]
    fn sideways_photo_is_turned_upright() {
        // left half red, right half blue. EXIF orientation 6 turns it clockwise, so red is on top
        let source = RgbImage::from_fn(400, 400, |x, _| {
            if x < 200 { Rgb([255, 0, 0]) } else { Rgb([0, 0, 255]) }
        });
        let mut jpeg = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut jpeg, 95);
        encoder
            .set_exif_metadata(b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0".to_vec())
            .unwrap();
        encoder.encode_image(&source).unwrap();
        let file = TestFile::new("sideways.jpg");
        std::fs::write(&file.0, jpeg).unwrap();

        let image = prepared(&file);
        assert_near(image.get_pixel(400, 100), [255, 0, 0]);
        assert_near(image.get_pixel(400, 700), [0, 0, 255]);
    }

    #[test]
    fn files_that_are_not_images_are_refused() {
        let file = TestFile::new("fake.png");
        std::fs::write(&file.0, b"not an image").unwrap();

        assert!(prepare(&file.0).is_err());
        assert!(!is_image(Path::new("song.mp3")));
        assert!(is_image(Path::new("COVER.JPG")));
    }

    #[test]
    fn new_cover_replaces_only_the_old_cover() {
        for version in [Version::Id3v22, Version::Id3v23, Version::Id3v24] {
            let mut tag = Tag::with_version(version);
            tag.set_title("Title");
            tag.add_frame(picture(PictureType::CoverFront, "front", b"old"));
            tag.add_frame(picture(PictureType::CoverBack, "back", b"back"));
            tag.add_frame(picture(PictureType::Other, "other", b"other"));
            let file = TestFile::mp3(&format!("replace-{version:?}.mp3"), &tag);
            assert_eq!(read_cover(&file.0).unwrap().unwrap(), b"old");

            edit_tag(&file.0, |tag| {
                replace_cover(tag, b"new");
                true
            })
            .unwrap();

            let saved = Tag::read_from_path(&file.0).unwrap();
            assert_eq!(saved.version(), version);
            assert_eq!(saved.title(), Some("Title"));
            assert_eq!(saved.pictures().count(), 3);
            for data in [b"back".as_slice(), b"other"] {
                assert!(saved.pictures().any(|picture| picture.data == data));
            }
            assert_eq!(read_cover(&file.0).unwrap().unwrap(), b"new");
            assert!(std::fs::read(&file.0).unwrap().ends_with(AUDIO));
        }
    }

    #[test]
    fn cover_stored_as_other_is_replaced() {
        let mut tag = Tag::with_version(Version::Id3v23);
        tag.add_frame(picture(PictureType::Other, "", b"old"));

        replace_cover(&mut tag, b"new");

        let types: Vec<_> = tag.pictures().map(|picture| picture.picture_type).collect();
        assert_eq!(types, [PictureType::CoverFront]);
    }

    #[test]
    fn cover_is_added_to_a_file_with_no_tag() {
        let file = TestFile::new("untagged.mp3");
        std::fs::write(&file.0, AUDIO).unwrap();
        assert!(read_cover(&file.0).unwrap().is_none());

        edit_tag(&file.0, |tag| {
            replace_cover(tag, b"new");
            true
        })
        .unwrap();

        assert_eq!(read_cover(&file.0).unwrap().unwrap(), b"new");
        assert!(std::fs::read(&file.0).unwrap().ends_with(AUDIO));
    }
}
