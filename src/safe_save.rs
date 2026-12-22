//! Safe saving of ID3 tags.
//!
//! We never write to the original mp3. Each save builds a temporary copy in the same folder,
//! checks the copy, and then renames it over the original. If any step fails, or the program is
//! killed, the original stays as it was.
//!
//! We only re-encode the frames that an edit changed. Every other frame (artwork, Serato, Traktor
//! and Mixed In Key data, and anything we don't recognise) is carried over byte for byte.

use id3::frame::{Content, Frame};
use id3::{Encoder, Tag, TagLike, Version};

use std::collections::BTreeSet;
use std::error::Error;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const TEMP_PREFIX: &str = ".bpm-analyser-";
const TEMP_SUFFIX: &str = ".tmp";

// a temporary copy this old was left behind by a crash or power cut
const STALE_TEMP_AGE: Duration = Duration::from_secs(60 * 60);

const HEADER_LEN: usize = 10;
const PADDING_LEN: usize = 1024;
const MAX_TAG_LEN: usize = (1 << 28) - 1;

const UNSYNCHRONISATION: u8 = 0x80;
const EXTENDED_HEADER: u8 = 0x40;
const FOOTER: u8 = 0x10;

// one save at a time, so two edits of the same file can't overwrite each other
static SAVE_LOCK: Mutex<()> = Mutex::new(());

/// Reads the tag, runs `edit` on it, and saves the result safely if `edit` returns true.
///
/// `tag.version()` inside `edit` is the version that will be written. A file with no ID3v2 tag
/// starts as ID3v2.3, filled from its ID3v1 tag if it has one.
pub fn edit_tag(path: &Path, edit: impl FnOnce(&mut Tag) -> bool) -> Result<()> {
    let _lock = SAVE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);

    // follow links, so we replace the real file and not the link to it
    let path = &fs::canonicalize(path)?;
    let before_edit = fingerprint(path)?;

    let raw = RawTag::read(path)?;
    let original = raw.decode()?;
    let mut tag = if raw.audio_start > 0 {
        original.clone()
    } else {
        tag_from_id3v1(path)
    };

    if !edit(&mut tag) {
        return Ok(());
    }

    let new_tag = build_tag(&raw, &original, &tag)?;

    // a rename would replace a write-protected file, so check that we may write to this one
    OpenOptions::new().write(true).open(path)?;

    let folder = path.parent().ok_or("the mp3 has no parent folder")?;
    remove_stale_temps(folder);

    let temp = TempCopy::create(path, folder)?;
    temp.write(path, raw.audio_start, &new_tag)?;
    check_copy(&temp.path, path, &raw, &new_tag, &original, &tag)?;

    if fingerprint(path)? != before_edit {
        return Err("another program changed the mp3 during the save".into());
    }

    temp.swap_into(path)?;
    sync_folder(folder);
    Ok(())
}

/// Counts the work that must finish before the window may close.
#[derive(Default)]
pub struct PendingSaves {
    active: AtomicUsize,
    closing: AtomicBool,
}

/// Keeps the window open until it is dropped.
pub struct SaveGuard(Arc<PendingSaves>);

impl PendingSaves {
    /// Registers work that ends in a save. Returns None once the window is closing.
    pub fn begin(self: &Arc<Self>) -> Option<SaveGuard> {
        // count first, then look at `closing`, so close() can't miss us
        self.active.fetch_add(1, Ordering::SeqCst);
        let guard = SaveGuard(Arc::clone(self));
        (!self.is_closing()).then_some(guard)
    }

    /// Refuses new work and returns how many saves are still pending.
    pub fn close(&self) -> usize {
        self.closing.store(true, Ordering::SeqCst);
        self.active.load(Ordering::SeqCst)
    }

    pub fn is_closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }

    /// Blocks until every pending save has finished.
    pub fn close_and_wait(&self) {
        while self.close() > 0 {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for SaveGuard {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

// without this, a new ID3v2 tag would hide the title and artist in an ID3v1 tag
fn tag_from_id3v1(path: &Path) -> Tag {
    let mut tag = Tag::with_version(Version::Id3v23);
    if let Ok(v1) = id3::v1::Tag::read_from_path(path) {
        for frame in Tag::from(v1).frames() {
            tag.add_frame(frame.clone());
        }
    }
    tag
}

fn fingerprint(path: &Path) -> io::Result<(u64, SystemTime)> {
    let metadata = fs::metadata(path)?;
    Ok((metadata.len(), metadata.modified()?))
}

/// An ID3v2 tag as it is stored, before any decoding.
struct RawTag {
    version: Version,
    flags: u8,
    /// Frame ID in its four letter form, and the whole frame including its header.
    frames: Vec<(String, Vec<u8>)>,
    /// Where the audio starts. Everything from here on is copied unchanged.
    audio_start: u64,
}

impl RawTag {
    fn read(path: &Path) -> Result<Self> {
        let mut file = BufReader::new(File::open(path)?);
        let mut header = Vec::new();
        file.by_ref()
            .take(HEADER_LEN as u64)
            .read_to_end(&mut header)?;

        if header.starts_with(b"RIFF") || header.starts_with(b"FORM") {
            return Err("WAV and AIFF files are not supported".into());
        }

        if header.len() < HEADER_LEN || !header.starts_with(b"ID3") {
            return Ok(Self {
                version: Version::Id3v23,
                flags: 0,
                frames: Vec::new(),
                audio_start: 0,
            });
        }

        let version = match header[3] {
            2 => Version::Id3v22,
            3 => Version::Id3v23,
            4 => Version::Id3v24,
            other => return Err(format!("unsupported tag version 2.{other}").into()),
        };
        let flags = header[5];
        if flags & EXTENDED_HEADER != 0 {
            return Err("tags with an extended header are not supported".into());
        }

        let body_len = decode_syncsafe(&header[6..10]) as usize;
        let mut body = Vec::new();
        file.take(body_len as u64).read_to_end(&mut body)?;
        if body.len() != body_len {
            return Err("the existing tag is cut short".into());
        }

        // ID3v2.4 applies unsynchronisation inside each frame, which we leave alone
        if version != Version::Id3v24 && flags & UNSYNCHRONISATION != 0 {
            body = remove_unsynchronisation(&body);
        }

        let footer_len = if version == Version::Id3v24 && flags & FOOTER != 0 {
            HEADER_LEN
        } else {
            0
        };

        Ok(Self {
            version,
            flags,
            frames: split_frames(&body, version)?,
            audio_start: (HEADER_LEN + body_len + footer_len) as u64,
        })
    }

    // decode what we read and not the file: the id3 crate can run past the end of an
    // unsynchronised ID3v2.3 tag and into the audio
    fn decode(&self) -> Result<Tag> {
        let frames: Vec<u8> = self
            .frames
            .iter()
            .flat_map(|(_, frame)| frame.clone())
            .collect();
        Ok(Tag::read_from2(Cursor::new(self.with_frames(&frames)?))?)
    }

    fn key(&self, id: &str, frame: &[u8]) -> Result<String> {
        if id != "APIC" {
            return Ok(id.to_string());
        }
        let tag = Tag::read_from2(Cursor::new(self.with_frames(frame)?))?;
        let picture = tag.frames().next().ok_or("a picture could not be read")?;
        Ok(frame_key(picture))
    }

    /// Returns the bytes of a tag with the same version and flags, holding `frames`.
    fn with_frames(&self, frames: &[u8]) -> Result<Vec<u8>> {
        let body_len = frames.len() + PADDING_LEN;
        if body_len > MAX_TAG_LEN {
            return Err("the tag is too large".into());
        }

        let flags = match self.version {
            Version::Id3v24 => self.flags & !FOOTER,
            _ => self.flags & !UNSYNCHRONISATION,
        };

        let mut tag = vec![b'I', b'D', b'3', self.version.minor(), 0, flags];
        tag.extend_from_slice(&encode_syncsafe(body_len as u32));
        tag.extend_from_slice(frames);
        tag.resize(HEADER_LEN + body_len, 0);
        Ok(tag)
    }
}

fn split_frames(mut body: &[u8], version: Version) -> Result<Vec<(String, Vec<u8>)>> {
    let (id_len, header_len) = match version {
        Version::Id3v22 => (3, 6),
        _ => (4, 10),
    };

    let mut frames = Vec::new();
    // a zero byte in place of a frame ID marks the start of the padding
    while body.len() >= header_len && body[0] != 0 {
        let id = std::str::from_utf8(&body[..id_len])?;
        let size = match version {
            Version::Id3v22 => u32::from_be_bytes([0, body[3], body[4], body[5]]),
            Version::Id3v23 => u32::from_be_bytes([body[4], body[5], body[6], body[7]]),
            Version::Id3v24 => decode_syncsafe(&body[4..8]),
        };
        let frame_len = header_len + size as usize;
        if frame_len > body.len() {
            return Err(format!("the existing {id} frame is damaged").into());
        }

        frames.push((canonical_id(id), body[..frame_len].to_vec()));
        body = &body[frame_len..];
    }
    Ok(frames)
}

// the id3 crate turns three letter ID3v2.2 names into their four letter form
fn canonical_id(id: &str) -> String {
    Frame::text(id, "").id().to_string()
}

/// Builds the bytes of the new tag. Only frames whose content changed are encoded again.
fn build_tag(raw: &RawTag, original: &Tag, edited: &Tag) -> Result<Vec<u8>> {
    // if we and the id3 crate disagree on what is in the tag, a save could lose data
    let raw_ids: BTreeSet<&str> = raw.frames.iter().map(|(id, _)| id.as_str()).collect();
    let decoded_ids: BTreeSet<&str> = original.frames().map(Frame::id).collect();
    if raw_ids != decoded_ids {
        return Err("the existing tag could not be read in full".into());
    }

    let changed = changed_keys(original, edited);

    let mut frames = Vec::new();
    for (id, bytes) in &raw.frames {
        if !changed.contains(&raw.key(id, bytes)?) {
            frames.extend_from_slice(bytes);
        } else if has_hidden_values(id, bytes, raw.version) {
            return Err(format!("the {id} frame holds several values and would lose some").into());
        }
    }

    let mut new_frames = Tag::with_version(raw.version);
    for frame in edited.frames().filter(|frame| changed.contains(&frame_key(frame))) {
        new_frames.add_frame(frame.clone());
    }
    let mut encoded = Vec::new();
    Encoder::new()
        .version(raw.version)
        .encode(&new_frames, &mut encoded)?;
    frames.extend_from_slice(&encoded[HEADER_LEN..]);

    raw.with_frames(&frames)
}

// before ID3v2.4, the id3 crate reads only the first of several values separated by zeros
fn has_hidden_values(id: &str, frame: &[u8], version: Version) -> bool {
    let header_len = match version {
        Version::Id3v22 => 6,
        Version::Id3v23 => 10,
        Version::Id3v24 => return false,
    };
    if !id.starts_with('T') || id == "TXXX" || frame.len() <= header_len {
        return false;
    }

    let text = &frame[header_len + 1..];
    let character_len = match frame[header_len] {
        1 | 2 => 2,
        _ => 1,
    };
    text.chunks(character_len)
        .skip_while(|character| character.iter().any(|byte| *byte != 0))
        .any(|character| character.iter().any(|byte| *byte != 0))
}

// frames with the same key are replaced together. pictures are told apart by type, so a new front
// cover leaves a back cover alone, even one the id3 crate hides because it reads one per type
fn frame_key(frame: &Frame) -> String {
    match frame.content() {
        Content::Picture(picture) => format!("{} {}", frame.id(), picture.picture_type),
        _ => frame.id().to_string(),
    }
}

fn contents<'a>(tag: &'a Tag, key: &str) -> Vec<&'a Content> {
    tag.frames()
        .filter(|frame| frame_key(frame) == key)
        .map(Frame::content)
        .collect()
}

fn changed_keys(original: &Tag, edited: &Tag) -> BTreeSet<String> {
    original
        .frames()
        .chain(edited.frames())
        .map(frame_key)
        .filter(|key| contents(original, key) != contents(edited, key))
        .collect()
}

/// A temporary copy that is deleted when it is dropped. After a swap there is nothing to delete.
struct TempCopy {
    path: PathBuf,
}

impl TempCopy {
    fn create(original: &Path, folder: &Path) -> Result<Self> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let name = format!("{TEMP_PREFIX}{}-{nanos}{TEMP_SUFFIX}", std::process::id());
        let temp = Self {
            path: folder.join(name),
        };

        // fs::copy also carries over permissions, and more where the platform supports it
        fs::copy(original, &temp.path)?;
        Ok(temp)
    }

    fn write(&self, original: &Path, audio_start: u64, new_tag: &[u8]) -> io::Result<()> {
        let mut audio = File::open(original)?;
        audio.seek(SeekFrom::Start(audio_start))?;

        let mut file = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&self.path)?;
        file.write_all(new_tag)?;
        io::copy(&mut audio, &mut file)?;

        // the copy must be on the disk before it replaces the original
        file.sync_all()
    }

    fn swap_into(self, original: &Path) -> io::Result<()> {
        fs::rename(&self.path, original)
    }
}

impl Drop for TempCopy {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Reads the copy back and compares it with what we meant to write.
fn check_copy(
    copy: &Path,
    original_path: &Path,
    raw: &RawTag,
    new_tag: &[u8],
    original: &Tag,
    edited: &Tag,
) -> Result<()> {
    let mut copy_file = BufReader::new(File::open(copy)?);
    let mut original_file = BufReader::new(File::open(original_path)?);
    original_file.seek(SeekFrom::Start(raw.audio_start))?;

    if !same_bytes(
        &mut copy_file.by_ref().take(new_tag.len() as u64),
        &mut &new_tag[..],
    )? {
        return Err("the tag in the temporary copy is wrong".into());
    }
    if !same_bytes(&mut copy_file, &mut original_file)? {
        return Err("the audio in the temporary copy is wrong".into());
    }

    let saved = Tag::read_from_path(copy)?;
    let changed = changed_keys(original, edited);
    let keys: BTreeSet<String> = [original, edited, &saved]
        .into_iter()
        .flat_map(|tag| tag.frames().map(frame_key))
        .collect();
    for key in keys {
        let matches = if changed.contains(&key) {
            let normalise = |tag| -> Vec<Content> {
                contents(tag, &key).into_iter().map(normalise_text).collect()
            };
            normalise(&saved) == normalise(edited)
        } else {
            contents(&saved, &key) == contents(original, &key)
        };
        if !matches {
            return Err(format!("the {key} frame in the temporary copy is wrong").into());
        }
    }
    Ok(())
}

// before ID3v2.4, "/" separates multiple values and the id3 crate reads it back as a zero byte
fn normalise_text(content: &Content) -> Content {
    match content {
        Content::Text(text) => Content::Text(text.replace('\0', "/")),
        other => other.clone(),
    }
}

fn same_bytes(left: &mut impl Read, right: &mut impl Read) -> io::Result<bool> {
    const CHUNK: u64 = 64 * 1024;
    let (mut a, mut b) = (Vec::new(), Vec::new());
    loop {
        a.clear();
        b.clear();
        left.by_ref().take(CHUNK).read_to_end(&mut a)?;
        right.by_ref().take(CHUNK).read_to_end(&mut b)?;
        if a != b {
            return Ok(false);
        }
        if a.is_empty() {
            return Ok(true);
        }
    }
}

// failing to tidy up must not stop a save
fn remove_stale_temps(folder: &Path) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(TEMP_PREFIX) || !name.ends_with(TEMP_SUFFIX) {
            continue;
        }
        let is_stale = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > STALE_TEMP_AGE);
        if is_stale {
            let _ = fs::remove_file(entry.path());
        }
    }
}

// makes the rename itself survive a power cut. Windows can't open a folder this way
fn sync_folder(folder: &Path) {
    #[cfg(unix)]
    if let Ok(folder) = File::open(folder) {
        let _ = folder.sync_all();
    }
    #[cfg(not(unix))]
    let _ = folder;
}

fn decode_syncsafe(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(0, |size, byte| (size << 7) | u32::from(byte & 0x7f))
}

fn encode_syncsafe(size: u32) -> [u8; 4] {
    [21, 14, 7, 0].map(|shift| ((size >> shift) & 0x7f) as u8)
}

fn remove_unsynchronisation(bytes: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(bytes.len());
    let mut after_ff = false;
    for &byte in bytes {
        if !(after_ff && byte == 0) {
            result.push(byte);
        }
        after_ff = byte == 0xff;
    }
    result
}

#[cfg(test)]
#[path = "safe_save_tests.rs"]
mod tests;
