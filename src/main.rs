#! [cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
/// calculates BPM and key for mp3 files dropped onto the window or chosen with the Open files button. a dropped
/// folder is searched for mp3 files, including all of its subfolders. it will only calculate the the tags
/// are missing values
///
/// we avoid unecessarily converting ID3v2.3 tags to v2.4. we preserve exisitng metadata whereever the library supports it.
/// new tags are created with ID3v2.3 tags for legacy compatability. we don't update when a BPM and TKEY tag both exist.
///
/// TODO: Test with copies of MP3s containing artwork and
/// specialist DJ metadata to see what gets lost.
///
/// TODO: VecDeque for log - prevent unlimited memory growth
/// TODO: HashSet<PathBuf> - Efficient duplication detection.
///
/// uses a thread pool allowing concurrent BPM calculations
///
/// title, artist, album and other text tags can be edited. these edits are only written when the user
/// presses Save.
///
/// the cover art is shown beside the text tags. an image dropped onto the window becomes the new
/// art of the selected file, and is also only written by Save.
///
/// the Advanced window puts the same artwork and text tags in every file in the list. it asks the
/// user to confirm first.
mod advanced;
mod artwork;
mod folders;
mod safe_save;
mod text_tags;

use advanced::{Advanced, BulkMessage};
use safe_save::{PendingSaves, edit_tag};
use text_tags::{Field, TextTags};

use bpm_key::{Config, Key, analyze_file};

use eframe::{egui, icon_data};
use egui_extras::{Column, TableBuilder};
use id3::{Tag, TagLike};
use rayon::{ThreadPool, ThreadPoolBuilder};
use symphonia::core::codecs::{CODEC_TYPE_MP3, DecoderOptions};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::probe::Hint;

use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

const APP_NAME: &str = "BPM Analyser";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

// shown above the buttons when the list is empty
const START_MESSAGE: &str = "Open MP3 files, or drop files or folders onto the window";

const MAX_BPM_THREADS: usize = 4;

const BORDER_WIDTH_LARGE: f32 = 5.0;
const BORDER_WIDTH_NORMAL: f32 = 1.0;

// change this to make all of the text larger or smaller. rows, columns and text boxes scale with it
const DEFAULT_FONT_SIZE: f32 = 12.5;

// sizes below were chosen for 12.5 point text
const FONT_SCALE: f32 = DEFAULT_FONT_SIZE / 12.5;

const TABLE_ROW_HEIGHT: f32 = 26.0 * FONT_SCALE;
const TEXT_BOX_HEIGHT: f32 = 20.0 * FONT_SCALE;

// space between the window edge and the text in both the file list and the tag editor
const CONTENT_PADDING: i8 = 16;
// part of CONTENT_PADDING that lies inside a list row, so the row highlight extends past the text
const ROW_PADDING: i8 = 8;

// the artwork is as tall as the five rows of tag fields beside it
const ARTWORK_SIZE: f32 = 5.0 * TEXT_BOX_HEIGHT + 4.0 * TAG_ROW_SPACING;
const TAG_ROW_SPACING: f32 = 6.0;

// narrower than this, the artwork would push the tag fields out of the window
const MIN_WINDOW_WIDTH: f32 = 570.0 * FONT_SCALE;

// space around the text in every button
const BUTTON_PADDING: egui::Vec2 = egui::vec2(16.0, 8.0);

// Open files, Clear and Advanced are the same size
const TOP_BUTTON_SIZE: egui::Vec2 = egui::vec2(110.0 * FONT_SCALE, 30.0 * FONT_SCALE);
const TOP_BUTTON_SPACING: f32 = 8.0;

// the window is always dark. these are used instead of the system's light or dark colours, so that
// the text stays readable whichever one macOS or Windows is set to
const BACKGROUND_COLOUR: egui::Color32 = egui::Color32::from_gray(30);
const DROP_BACKGROUND_COLOUR: egui::Color32 = egui::Color32::from_rgb(40, 60, 100);
const SELECTED_ROW_COLOUR: egui::Color32 = egui::Color32::from_rgb(0, 92, 128);
const TEXT_COLOUR: egui::Color32 = egui::Color32::from_gray(225);
const STRONG_TEXT_COLOUR: egui::Color32 = egui::Color32::WHITE;
const COMPLETE_COLOUR: egui::Color32 = egui::Color32::LIGHT_GREEN;
const ERROR_COLOUR: egui::Color32 = egui::Color32::LIGHT_RED;

// processing status for background threads
#[derive(Debug, Clone, Copy, PartialEq)]
enum TrackStatus {
    Queued,
    Calculating,
    Completed,
    Failed,
}

// we need them to notify the GUI when file start processing
enum BpmMessage {
    Started(usize),
    Finished(usize, Result<AudioAnalysis, String>),
    TagsSaved(usize, Result<TextTags, String>),
    // artwork stored in the file. None means it has none
    ArtworkLoaded(usize, Result<Option<egui::ColorImage>, String>),
    // a dropped image that is ready to be saved: the JPEG and its thumbnail
    ArtworkPrepared(usize, Result<(Vec<u8>, egui::ColorImage), String>),
    // one result from a dropped folder. None means it could not be read. the flag is the one that
    // Clear sets, so results that were already on their way can be ignored
    FolderFile(Arc<AtomicBool>, Option<Mp3File>),
    FolderSearched(Arc<AtomicBool>),
    // everything the Advanced window waits for
    Bulk(BulkMessage),
}

// what we read from an mp3 before it is added to the list
struct Mp3File {
    path: PathBuf,
    bpm: Option<f32>,
    key: Option<String>,
    tags: TextTags,
    tag_error: Option<String>,
}

// progress of the dropped folders, shown beside the buttons
struct FolderSearch {
    // the folder's name, or the number of folders
    name: String,
    folder_count: usize,
    // a second folder can be dropped before the first is finished
    running: usize,
    added: usize,
    already_listed: usize,
    unreadable: usize,
}

impl FolderSearch {
    fn summary(&self) -> String {
        if self.running > 0 {
            return format!("Searching {}: {} added", self.name, self.added);
        }

        if self.added + self.already_listed + self.unreadable == 0 {
            return format!("No MP3 files in {}", self.name);
        }

        let mut text = format!("{}: {} added", self.name, self.added);
        if self.already_listed > 0 {
            text += &format!(", {} already listed", self.already_listed);
        }
        if self.unreadable > 0 {
            text += &format!(", {} could not be read", self.unreadable);
        }
        text
    }
}

// artwork that was dropped but not saved yet
struct NewArtwork {
    jpeg: Vec<u8>,
    thumbnail: egui::TextureHandle,
}

// artwork stored in the selected file
enum SavedArtwork {
    Loading,
    Missing,
    Unreadable(String),
    Loaded(egui::TextureHandle),
}

// bpm keeps any decimals already stored in the file. it is rounded for display. id and calculating is to support background threads
struct Track {
    id: usize,
    path: PathBuf,
    file_name: String,
    bpm: Option<f32>,
    key: Option<String>,
    status: TrackStatus,

    // text tags as stored in the file, and as edited but not yet saved
    saved_tags: TextTags,
    edited_tags: TextTags,
    // set when the tags could not be read. editing is blocked because saving would fail too
    tag_error: Option<String>,
    saving: bool,

    new_artwork: Option<NewArtwork>,
    // a dropped image is being resized
    preparing_artwork: bool,
}

impl Track {
    fn has_unsaved_edits(&self) -> bool {
        self.edited_tags.is_changed(&self.saved_tags)
            || self.new_artwork.is_some()
            || self.preparing_artwork
    }
}

struct AudioAnalysis {
    bpm: Option<f32>,
    key: Option<String>,
}

struct MyApp {
    tracks: Vec<Track>,
    message: String,

    bpm_sender: mpsc::Sender<BpmMessage>,
    bpm_receiver: mpsc::Receiver<BpmMessage>,

    // present while the file picker is open. receives None if nothing was chosen
    file_picker: Option<mpsc::Receiver<Option<Vec<PathBuf>>>>,

    // the last folders that were dropped
    folder_search: Option<FolderSearch>,

    next_track_id: usize,

    // Thread pool for concurrent BPM calculations
    bpm_pool: ThreadPool,

    // set by Clear to stop the folder search, and the analysis of the files it removed. each new list gets a new flag
    analysis_cancelled: Arc<AtomicBool>,

    // track shown in the tag editor
    selected_track_id: Option<usize>,
    // only the selected track's artwork is kept in memory, together with its track id
    saved_artwork: Option<(usize, SavedArtwork)>,

    // changes every file in the list. present while its window is open
    advanced: Option<Advanced>,

    // clearing the list with unsaved edits asks first
    confirm_clear: bool,

    // closing the window with unsaved edits asks first
    confirm_close: bool,
    // the window was asked to close while a tag save was running
    close_after_save: bool,
    discard_edits: bool,
    // the window stays open until these have finished
    pending_saves: Arc<PendingSaves>,
}

fn main() -> Result<(), eframe::Error> {
    let options = eframe::NativeOptions {
        // ensure the window cannot be resized too small
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([MIN_WINDOW_WIDTH.max(800.0), 600.0])
            .with_min_inner_size([MIN_WINDOW_WIDTH, 400.0])
            .with_icon(load_icon()),
        ..Default::default()
    };

    eframe::run_native(
        &format!("{} v{}", APP_NAME, APP_VERSION),
        options,
        Box::new(|cc| {
            apply_style(&cc.egui_ctx);

            Ok(Box::new(MyApp::default()))
        }),
    )
}

// set the colours, text size and button padding for the whole window
fn apply_style(ctx: &egui::Context) {
    // By default egui follows the system, which puts dark text on our dark background in light mode
    ctx.set_theme(egui::Theme::Dark);

    ctx.all_styles_mut(|style| {
        for font in style.text_styles.values_mut() {
            font.size *= FONT_SCALE;
        }

        style.spacing.button_padding = BUTTON_PADDING;

        let visuals = &mut style.visuals;

        visuals.panel_fill = BACKGROUND_COLOUR;
        visuals.selection.bg_fill = SELECTED_ROW_COLOUR;
        // The table uses this for the text in the selected row
        visuals.selection.stroke.color = STRONG_TEXT_COLOUR;

        // Labels and headings, then buttons and text boxes
        visuals.widgets.noninteractive.fg_stroke.color = TEXT_COLOUR;
        visuals.widgets.inactive.fg_stroke.color = TEXT_COLOUR;
        // Column titles use the active colour
        visuals.widgets.active.fg_stroke.color = STRONG_TEXT_COLOUR;
    });
}

// BPM is shown and saved as a whole number, as the ID3 standard asks for
fn round_bpm(bpm: f32) -> f32 {
    bpm.round()
}

// ID3 allows at most three characters in TKEY: the note, an optional # or b, and m for minor.
// e.g. "Am", "C", "F#m". The library's default text is the long form, "A minor"
fn key_tag_text(key: Key) -> String {
    key.short_name()
}

// avoid decoding and analysing the same mp3 twice
fn analyse_audio(path: &std::path::Path) -> Result<AudioAnalysis, Box<dyn std::error::Error>> {
    let analysis = analyze_file(path, &Config::default())?;

    let bpm = analysis.tempo.map(|tempo| round_bpm(tempo.bpm as f32));

    let key = analysis.key.map(|key| key_tag_text(key.key));

    Ok(AudioAnalysis { bpm, key })
}

// get the BPM and TKEY tags
fn read_audio_tags(path: &Path) -> (Option<f32>, Option<String>) {
    let tag = match Tag::read_from_path(path) {
        Ok(tag) => tag,
        Err(_) => return (None, None),
    };

    let bpm = tag
        .text_for_frame_id("TBPM")
        .and_then(|value| value.trim().parse::<f32>().ok())
        .filter(|value| value.is_finite() && *value > 0.0);

    let key = tag
        .text_for_frame_id("TKEY")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    (bpm, key)
}

// saves the edited text tags and any new artwork, then reads them back so the GUI shows what the file really holds
fn save_tags(
    path: &Path,
    saved: &TextTags,
    edited: &TextTags,
    new_artwork: Option<&[u8]>,
) -> Result<TextTags, Box<dyn std::error::Error>> {
    edit_tag(path, |tag| {
        let text_changed = edited.apply_changes(saved, tag);

        if let Some(jpeg) = new_artwork {
            artwork::replace_cover(tag, jpeg);
        }

        text_changed || new_artwork.is_some()
    })?;

    Ok(TextTags::read(path)?)
}

fn artwork_thumbnail(bytes: &[u8]) -> Result<egui::ColorImage, Box<dyn std::error::Error>> {
    let image = artwork::thumbnail(bytes)?;
    let size = [image.width() as usize, image.height() as usize];

    Ok(egui::ColorImage::from_rgba_unmultiplied(size, &image))
}

fn load_artwork(path: &Path) -> Result<Option<egui::ColorImage>, Box<dyn std::error::Error>> {
    artwork::read_cover(path)?
        .map(|bytes| artwork_thumbnail(&bytes))
        .transpose()
}

fn prepare_artwork(path: &Path) -> Result<(Vec<u8>, egui::ColorImage), Box<dyn std::error::Error>> {
    let jpeg = artwork::prepare(path)?;
    let thumbnail = artwork_thumbnail(&jpeg)?;

    Ok((jpeg, thumbnail))
}

fn artwork_texture(ctx: &egui::Context, image: egui::ColorImage) -> egui::TextureHandle {
    ctx.load_texture("artwork", image, egui::TextureOptions::LINEAR)
}

fn update_audio_tags(
    path: &Path,
    bpm: Option<f32>,
    key: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    // edit_tag preserves the existing tag version and never writes to the original file directly
    edit_tag(path, |tag| {
        // Track whether metadata has changed
        let mut changed = false;

        // Update BPM only if missing
        if tag
            .text_for_frame_id("TBPM")
            .and_then(|text| text.trim().parse::<f32>().ok())
            .filter(|value| value.is_finite() && *value > 0.0)
            .is_none()
        {
            if let Some(bpm) = bpm.map(round_bpm) {
                if bpm.is_finite() && bpm > 0.0 {
                    tag.set_text("TBPM", format!("{:.0}", bpm));
                    changed = true;
                }
            }
        }

        // Update musical key only if missing
        if tag
            .text_for_frame_id("TKEY")
            .is_none_or(|value| value.trim().is_empty())
        {
            if let Some(key) = key {
                if !key.trim().is_empty() {
                    tag.set_text("TKEY", key.to_string());
                    changed = true;
                }
            }
        }

        // Only write if metadata changed
        changed
    })
}

// check the file is an actual mp3 file using Symphonia
//TODO: update to decode audio packet rather than just header data
//TODO: single files are still validated on the GUI thread. only dropped folders are read in the background.
fn is_valid_mp3(path: &Path) -> bool {
    // Open the file
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(_) => return false,
    };

    // Create a media stream
    let stream = MediaSourceStream::new(Box::new(file), Default::default());

    // Probe the actual audio format
    let format = match symphonia::default::get_probe().format(
        &Hint::new(),
        stream,
        &Default::default(),
        &Default::default(),
    ) {
        Ok(probed) => probed.format,
        Err(_) => return false,
    };

    // Find an MP3 audio track
    let track = match format
        .tracks()
        .iter()
        .find(|track| track.codec_params.codec == CODEC_TYPE_MP3)
    {
        Some(track) => track,
        None => return false,
    };

    // Check that a decoder can be created
    symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .is_ok()
}

// check an mp3 and read its metadata
fn read_mp3(path: PathBuf) -> Option<Mp3File> {
    // Validate the actual audio format
    if !is_valid_mp3(&path) {
        return None;
    }

    let (bpm, key) = read_audio_tags(&path);

    let (tags, tag_error) = match TextTags::read(&path) {
        Ok(tags) => (tags, None),
        Err(error) => (TextTags::default(), Some(error.to_string())),
    };

    Some(Mp3File {
        path,
        bpm,
        key,
        tags,
        tag_error,
    })
}

// add app icon.
// the png is embedded in the executable at compile time. there is no runtime dependency
fn load_icon() -> egui::IconData {
    // a Mac app made by build-mac.sh has its own icon, which macOS rounds to match the others. an
    // icon set here would replace it. empty data leaves it alone
    let in_mac_app = cfg!(target_os = "macos")
        && std::env::current_exe().is_ok_and(|path| {
            path.parent().is_some_and(|folder| folder.ends_with("Contents/MacOS"))
        });
    if in_mac_app {
        return egui::IconData::default();
    }

    let bytes = include_bytes!("../assets/bpm-analyser.png");

    icon_data::from_png_bytes(bytes).expect("Failed to load application icon")
}

impl Default for MyApp {
    fn default() -> Self {
        let (sender, receiver) = mpsc::channel();

        // Create a fixed pool of worker threads
        let bpm_pool = ThreadPoolBuilder::new()
            .num_threads(MAX_BPM_THREADS)
            .build()
            .expect("Failed to create BPM thread pool");

        Self {
            tracks: Vec::new(),

            message: START_MESSAGE.to_string(),

            bpm_sender: sender,
            bpm_receiver: receiver,
            file_picker: None,
            folder_search: None,
            next_track_id: 0,
            bpm_pool,
            analysis_cancelled: Arc::default(),
            selected_track_id: None,
            saved_artwork: None,
            advanced: None,
            confirm_clear: false,
            confirm_close: false,
            close_after_save: false,
            discard_edits: false,
            pending_saves: Arc::default(),
        }
    }
}

impl MyApp {
    // validate an mp3 and add it to the list. used by both drag-and-drop and the file picker.
    // files in a dropped folder go through add_folders instead
    fn add_file(&mut self, ctx: &egui::Context, path: PathBuf) {
        if self.pending_saves.is_closing() {
            return;
        }

        // Check whether the file is already in the list
        if self.is_listed(&path) {
            return;
        }

        match read_mp3(path) {
            Some(file) => self.add_track(ctx, file),
            None => {
                self.message = "Invalid MP3 file or unsupported audio format".to_string();
            }
        }
    }

    fn is_listed(&self, path: &Path) -> bool {
        self.tracks.iter().any(|track| track.path == path)
    }

    // search dropped folders in the background, because a music library can take a while to read
    fn add_folders(&mut self, ctx: &egui::Context, folders: Vec<PathBuf>) {
        if folders.is_empty() || self.pending_saves.is_closing() {
            return;
        }

        // Folders dropped during a search are counted together with it
        let mut search = self
            .folder_search
            .take()
            .filter(|search| search.running > 0)
            .unwrap_or(FolderSearch {
                name: String::new(),
                folder_count: 0,
                running: 0,
                added: 0,
                already_listed: 0,
                unreadable: 0,
            });

        search.running += 1;
        search.folder_count += folders.len();
        search.name = if search.folder_count == 1 {
            // A whole drive has no name
            let folder = &folders[0];
            let name = folder.file_name().unwrap_or(folder.as_os_str());
            name.to_string_lossy().to_string()
        } else {
            format!("{} folders", search.folder_count)
        };
        self.folder_search = Some(search);

        let sender = self.bpm_sender.clone();
        let ctx = ctx.clone();
        let pending_saves = Arc::clone(&self.pending_saves);
        let cancelled = Arc::clone(&self.analysis_cancelled);

        std::thread::spawn(move || {
            for folder in folders {
                folders::walk(&folder, |found| {
                    if cancelled.load(Ordering::SeqCst) || pending_saves.is_closing() {
                        return false;
                    }

                    let file = match found {
                        folders::Found::Mp3(path) => read_mp3(path),
                        folders::Found::Unreadable => None,
                    };

                    let _ = sender.send(BpmMessage::FolderFile(Arc::clone(&cancelled), file));
                    ctx.request_repaint();

                    true
                });
            }

            let _ = sender.send(BpmMessage::FolderSearched(cancelled));
            ctx.request_repaint();
        });
    }

    // add an mp3 from a dropped folder to the list
    fn receive_folder_file(&mut self, ctx: &egui::Context, file: Option<Mp3File>) {
        let listed = file.as_ref().is_some_and(|file| self.is_listed(&file.path));

        if let Some(search) = &mut self.folder_search {
            match &file {
                None => search.unreadable += 1,
                Some(_) if listed => search.already_listed += 1,
                Some(_) => search.added += 1,
            }
        }

        if let Some(file) = file
            && !listed
        {
            self.add_track(ctx, file);
        }
    }

    // add a file to the list and start its analysis if it needs one
    fn add_track(&mut self, ctx: &egui::Context, file: Mp3File) {
        let Mp3File {
            path,
            bpm,
            key,
            tags: saved_tags,
            tag_error,
        } = file;

        // Determine whether analysis is needed
        let needs_analysis = bpm.is_none() || key.is_none();

        // Determine initial status
        let status = if needs_analysis {
            TrackStatus::Queued
        } else {
            TrackStatus::Completed
        };

        // Assign a unique track ID
        let track_id = self.next_track_id;
        self.next_track_id += 1;

        // Extract filename
        let file_name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        // Add track to list
        self.tracks.push(Track {
            id: track_id,
            path: path.clone(),
            file_name,
            bpm,
            key,
            status,
            edited_tags: saved_tags.clone(),
            saved_tags,
            tag_error,
            saving: false,
            new_artwork: None,
            preparing_artwork: false,
        });

        // Show the first file in the editor straight away
        self.selected_track_id.get_or_insert(track_id);

        // Start background analysis if required
        if needs_analysis {
            let sender = self.bpm_sender.clone();
            let ctx = ctx.clone();
            let pending_saves = Arc::clone(&self.pending_saves);
            let cancelled = Arc::clone(&self.analysis_cancelled);

            self.bpm_pool.spawn(move || {
                // The file was cleared from the list while it was queued
                if cancelled.load(Ordering::SeqCst) {
                    return;
                }

                // Don't start new work once the window is closing
                let Some(save_guard) = pending_saves.begin() else {
                    return;
                };

                // Notify GUI that processing has started
                let _ = sender.send(BpmMessage::Started(track_id));

                ctx.request_repaint();

                // Calculate BPM and key together
                let result = analyse_audio(&path)
                    .map_err(|error| error.to_string())
                    .and_then(|analysis| {
                        // Don't write to a file that was cleared during its analysis
                        if cancelled.load(Ordering::SeqCst) {
                            return Err("Cleared from the list".to_string());
                        }

                        update_audio_tags(&path, analysis.bpm, analysis.key.as_deref())
                            .map_err(|error| error.to_string())?;

                        Ok(analysis)
                    });

                // Send result back to GUI
                let _ = sender.send(BpmMessage::Finished(track_id, result));

                // Let the window close, then wake the GUI so that it notices
                drop(save_guard);

                ctx.request_repaint();
            });
        }
    }

    // go back to an empty window. the mp3 files stay where they are, and results that are still on
    // their way are ignored because their track is gone
    fn clear(&mut self) {
        // Analysis that hasn't written its result yet must not write it later
        self.analysis_cancelled.store(true, Ordering::SeqCst);
        self.analysis_cancelled = Arc::default();

        self.tracks.clear();
        self.selected_track_id = None;
        self.saved_artwork = None;
        self.folder_search = None;
        self.confirm_clear = false;
        self.message = START_MESSAGE.to_string();
    }

    // clear the list, but ask first if that would lose edits
    fn request_clear(&mut self) {
        if self.unsaved_track_count() > 0 {
            self.confirm_clear = true;
        } else {
            self.clear();
        }
    }

    // a failed save would have nowhere to show its error or keep its edits
    fn can_clear(&self) -> bool {
        !self.tracks.iter().any(|track| track.saving)
    }

    fn unsaved_track_count(&self) -> usize {
        self.tracks
            .iter()
            .filter(|track| track.has_unsaved_edits())
            .count()
    }

    // use a dropped image as the new artwork of the selected track. nothing is written until Save
    fn add_artwork(&mut self, ctx: &egui::Context, path: PathBuf) {
        if self.pending_saves.is_closing() {
            return;
        }

        let Some(track) = self
            .tracks
            .iter_mut()
            .find(|track| Some(track.id) == self.selected_track_id)
        else {
            self.message = "Add an MP3 file before dropping artwork".to_string();
            return;
        };

        if track.tag_error.is_some() {
            self.message = format!("The tags in {} can't be edited", track.file_name);
            return;
        }

        if track.saving || track.preparing_artwork {
            self.message = format!("{} is busy. Drop the artwork again", track.file_name);
            return;
        }

        track.preparing_artwork = true;

        let track_id = track.id;
        let sender = self.bpm_sender.clone();
        let ctx = ctx.clone();

        std::thread::spawn(move || {
            let result = prepare_artwork(&path).map_err(|error| error.to_string());

            let _ = sender.send(BpmMessage::ArtworkPrepared(track_id, result));

            ctx.request_repaint();
        });
    }

    // read the selected track's artwork in the background when the selection changes
    fn load_selected_artwork(&mut self, ctx: &egui::Context) {
        let Some(track) = self
            .tracks
            .iter()
            .find(|track| Some(track.id) == self.selected_track_id)
        else {
            return;
        };

        if self
            .saved_artwork
            .as_ref()
            .is_some_and(|(id, _)| *id == track.id)
        {
            return;
        }

        let track_id = track.id;
        self.saved_artwork = Some((track_id, SavedArtwork::Loading));

        let path = track.path.clone();
        let sender = self.bpm_sender.clone();
        let ctx = ctx.clone();

        std::thread::spawn(move || {
            let result = load_artwork(&path).map_err(|error| error.to_string());

            let _ = sender.send(BpmMessage::ArtworkLoaded(track_id, result));

            ctx.request_repaint();
        });
    }

    // open the native file picker without blocking the GUI
    fn open_file_picker(&mut self, ctx: &egui::Context, window: &eframe::Frame) {
        // macOS needs the dialog to be created on the main thread, so only the waiting is
        // done in the background
        let dialog = rfd::AsyncFileDialog::new()
            .set_title("Open MP3 files")
            // file name matching can be case sensitive on Linux
            .add_filter("MP3 files", &["mp3", "MP3"])
            .set_parent(window)
            .pick_files();

        let (sender, receiver) = mpsc::channel();
        self.file_picker = Some(receiver);

        let ctx = ctx.clone();

        std::thread::spawn(move || {
            let paths = pollster::block_on(dialog)
                .map(|files| files.iter().map(|file| file.path().to_path_buf()).collect());

            let _ = sender.send(paths);

            ctx.request_repaint();
        });
    }

    // add the chosen files once the file picker has closed
    fn receive_picked_files(&mut self, ctx: &egui::Context) {
        let Some(receiver) = &self.file_picker else {
            return;
        };

        let paths = match receiver.try_recv() {
            Ok(paths) => paths.unwrap_or_default(),
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Vec::new(),
        };

        self.file_picker = None;

        if paths.is_empty() {
            self.message = "No files selected".to_string();
        }

        for path in paths {
            self.add_file(ctx, path);
        }
    }
}

impl eframe::App for MyApp {
    // some ways of quitting skip the close request in update, so wait here as well
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.pending_saves.close_and_wait();
    }

    fn update(&mut self, ctx: &egui::Context, window: &mut eframe::Frame) {
        // ------------------------------------------
        // Receive worker messages
        // ------------------------------------------

        while let Ok(message) = self.bpm_receiver.try_recv() {
            match message {
                BpmMessage::Started(track_id) => {
                    if let Some(track) = self.tracks.iter_mut().find(|track| track.id == track_id) {
                        track.status = TrackStatus::Calculating;
                    }
                }

                BpmMessage::Finished(track_id, result) => {
                    if let Some(track) = self.tracks.iter_mut().find(|track| track.id == track_id) {
                        match result {
                            Ok(analysis) => {
                                // Preserve existing BPM if present
                                if track.bpm.is_none() {
                                    track.bpm = analysis.bpm;
                                }

                                // Preserve existing key if present
                                if track.key.is_none() {
                                    track.key = analysis.key;
                                }

                                // Determine whether both values are available
                                track.status = if track.bpm.is_some() && track.key.is_some() {
                                    TrackStatus::Completed
                                } else {
                                    TrackStatus::Failed
                                };

                                self.message = format!("Analysis finished: {}", track.file_name);
                            }

                            Err(error) => {
                                track.status = TrackStatus::Failed;

                                self.message =
                                    format!("Analysis failed for {}: {}", track.file_name, error);
                            }
                        }
                    }
                }

                BpmMessage::TagsSaved(track_id, result) => {
                    if let Some(track) = self.tracks.iter_mut().find(|track| track.id == track_id) {
                        track.saving = false;

                        match result {
                            Ok(tags) => {
                                track.edited_tags = tags.clone();
                                track.saved_tags = tags;

                                if let Some(new) = track.new_artwork.take()
                                    && self.selected_track_id == Some(track_id)
                                {
                                    self.saved_artwork =
                                        Some((track_id, SavedArtwork::Loaded(new.thumbnail)));
                                }

                                self.message = format!("Saved tags: {}", track.file_name);
                            }

                            // Keep the edits so the user can try again
                            Err(error) => {
                                self.message =
                                    format!("Could not save {}: {}", track.file_name, error);
                            }
                        }
                    }
                }

                BpmMessage::ArtworkLoaded(track_id, result) => {
                    // Ignore the result if another track was selected or new artwork was saved
                    if let Some((id, artwork @ SavedArtwork::Loading)) = &mut self.saved_artwork
                        && *id == track_id
                    {
                        *artwork = match result {
                            Ok(Some(image)) => SavedArtwork::Loaded(artwork_texture(ctx, image)),
                            Ok(None) => SavedArtwork::Missing,
                            Err(error) => SavedArtwork::Unreadable(error),
                        };
                    }
                }

                BpmMessage::FolderFile(cancelled, file) => {
                    if !cancelled.load(Ordering::SeqCst) {
                        self.receive_folder_file(ctx, file);
                    }
                }

                BpmMessage::FolderSearched(cancelled) => {
                    if !cancelled.load(Ordering::SeqCst)
                        && let Some(search) = &mut self.folder_search
                    {
                        search.running -= 1;
                    }
                }

                BpmMessage::Bulk(message) => self.receive_bulk(ctx, message),

                BpmMessage::ArtworkPrepared(track_id, result) => {
                    if let Some(track) = self.tracks.iter_mut().find(|track| track.id == track_id) {
                        track.preparing_artwork = false;

                        match result {
                            Ok((jpeg, image)) => {
                                track.new_artwork = Some(NewArtwork {
                                    jpeg,
                                    thumbnail: artwork_texture(ctx, image),
                                });

                                self.message =
                                    format!("Press Save to store the artwork in {}", track.file_name);
                            }

                            Err(error) => {
                                self.message = format!("Could not use that image: {error}");
                            }
                        }
                    }
                }
            }
        }

        self.load_selected_artwork(ctx);

        self.show_clear_question(ctx);

        let keep_open_for_edits = self.keep_open_for_tag_edits(ctx);

        // --------------------------------------------------
        // Keep the window open until pending saves finish
        // --------------------------------------------------

        let close_requested = ctx.input(|i| i.viewport().close_requested());

        // Closing pending saves can't be undone, so settle unsaved edits first
        if !keep_open_for_edits && (close_requested || self.pending_saves.is_closing()) {
            // Tracks that are still queued are skipped from here on
            let pending = self.pending_saves.close();

            if pending > 0 {
                if close_requested {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                }

                self.message = format!("Closing after {} pending save(s)...", pending);
                ctx.request_repaint_after(Duration::from_millis(100));
            } else if !close_requested {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }

        // --------------------------------------------------
        // 2. Handle dropped and picked files
        // --------------------------------------------------

        let dropped_files = ctx.input(|i| i.raw.dropped_files.clone());

        let (folders, files): (Vec<_>, Vec<_>) = dropped_files
            .into_iter()
            .filter_map(|file| file.path)
            .partition(|path| path.is_dir());

        self.add_folders(ctx, folders);

        let (images, music): (Vec<_>, Vec<_>) = files
            .into_iter()
            .partition(|path| artwork::is_image(path));

        for path in music {
            self.add_file(ctx, path);
        }

        // The windowing library doesn't say where a file was dropped, so an image counts as artwork
        // for the selected track wherever it lands
        if images.len() > 1 {
            self.message = "Drop one image at a time".to_string();
        } else if let Some(path) = images.into_iter().next() {
            if self.advanced.is_some() {
                self.add_bulk_artwork(ctx, path);
            } else {
                self.add_artwork(ctx, path);
            }
        }

        self.receive_picked_files(ctx);

        // --------------------------------------------------
        // 3. Detect drag-and-drop hover
        // --------------------------------------------------

        let (hovering_image, hovering_file) = ctx.input(|i| {
            let is_image = |file: &egui::HoveredFile| {
                file.path.as_deref().is_some_and(artwork::is_image)
            };
            let files = &i.raw.hovered_files;

            (files.iter().any(is_image), files.iter().any(|file| !is_image(file)))
        });

        // --------------------------------------------------
        // 4. Define window appearance
        // --------------------------------------------------

        let frame = if hovering_file {
            // Highlight window while dragging
            egui::Frame::default()
                .fill(DROP_BACKGROUND_COLOUR)
                .stroke(egui::Stroke::new(
                    BORDER_WIDTH_LARGE,
                    egui::Color32::LIGHT_BLUE,
                ))
        } else {
            // Normal window appearance
            egui::Frame::default()
                .fill(BACKGROUND_COLOUR)
                .stroke(egui::Stroke::new(
                    BORDER_WIDTH_NORMAL,
                    egui::Color32::DARK_GRAY,
                ))
        };

        // --------------------------------------------------
        // 5. Draw GUI
        // --------------------------------------------------

        // While the Advanced window is open, a dropped image goes there
        self.show_tag_editor(ctx, hovering_image && self.advanced.is_none());

        self.show_advanced(ctx, window, hovering_image);

        egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(20.0);

                // Status message
                if hovering_file {
                    ui.label("Release to add MP3 files");
                } else if hovering_image
                    && self.selected_track_id.is_some()
                    && self.advanced.is_none()
                {
                    ui.label("Release to replace the artwork");
                } else {
                    ui.label(&self.message);
                }

                ui.add_space(10.0);
            });

            ui.add_space(10.0);

            ui.horizontal(|ui| {
                // Line the buttons up with the text in the list and the tag editor
                ui.add_space(f32::from(CONTENT_PADDING) - BORDER_WIDTH_NORMAL);
                ui.spacing_mut().item_spacing.x = TOP_BUTTON_SPACING;

                // Only one file picker can be open at a time
                let open_button = ui
                    .add_enabled_ui(self.file_picker.is_none(), |ui| {
                        ui.add_sized(TOP_BUTTON_SIZE, egui::Button::new("Open files..."))
                    })
                    .inner;

                if open_button.clicked() {
                    self.open_file_picker(ctx, window);
                }

                let clear_button = ui
                    .add_enabled_ui(self.can_clear(), |ui| {
                        ui.add_sized(TOP_BUTTON_SIZE, egui::Button::new("Clear"))
                    })
                    .inner
                    .on_hover_text("Empty the list. Your MP3 files are not deleted");

                if clear_button.clicked() {
                    self.request_clear();
                }

                let advanced_button = ui
                    .add_enabled_ui(self.can_open_advanced(), |ui| {
                        ui.add_sized(TOP_BUTTON_SIZE, egui::Button::new("Advanced"))
                    })
                    .inner
                    .on_hover_text("Change the artwork or tags of every file in the list");

                if advanced_button.clicked() {
                    self.open_advanced(ctx);
                }

                if let Some(search) = &self.folder_search {
                    ui.add_space(TOP_BUTTON_SPACING);

                    if search.running > 0 {
                        ui.spinner();
                    }

                    // Long folder names are shortened. hover shows the full text
                    ui.add(egui::Label::new(search.summary()).truncate());
                }
            });

            ui.add_space(10.0);

            ui.separator();

            ui.add_space(10.0);

            // --------------------------------------------------
            // 6. Results table
            // --------------------------------------------------

            // The header stays in place and only the visible rows are drawn
            if !self.tracks.is_empty() {
                // Keep the scroll bar visible instead of only showing it on hover
                ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();

                // Clicking anywhere on a row selects it, so labels must not catch the click
                ui.style_mut().interaction.selectable_labels = false;

                // Line the text up with the tag editor below, which has no border
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(
                        CONTENT_PADDING - ROW_PADDING - BORDER_WIDTH_NORMAL as i8,
                        0,
                    ))
                    .show(ui, |ui| {
                        TableBuilder::new(ui)
                            .sense(egui::Sense::click())
                            .id_salt("bpm_results")
                            .striped(true)
                            .auto_shrink(false)
                            .min_scrolled_height(0.0)
                            .max_scroll_height(f32::INFINITY)
                            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                            .column(Column::remainder().at_least(100.0).clip(true))
                            .column(Column::remainder().at_least(60.0).clip(true))
                            .column(Column::remainder().at_least(60.0).clip(true))
                            .column(Column::exact(60.0 * FONT_SCALE))
                            .column(Column::exact(80.0 * FONT_SCALE))
                            .column(Column::exact(110.0 * FONT_SCALE))
                            .header(TABLE_ROW_HEIGHT, |mut header| {
                                for (index, title) in
                                    ["Filename", "Title", "Artist", "BPM", "Key", "Status"]
                                        .into_iter()
                                        .enumerate()
                                {
                                    header.col(|ui| {
                                        if index == 0 {
                                            ui.add_space(ROW_PADDING.into());
                                        }

                                        ui.strong(title);
                                    });
                                }
                            })
                            .body(|body| {
                                body.rows(TABLE_ROW_HEIGHT, self.tracks.len(), |mut row| {
                                    let track = &self.tracks[row.index()];

                                    let selected = self.selected_track_id == Some(track.id);
                                    row.set_selected(selected);

                                    // Green and red are hard to read on the highlight, so the
                                    // selected row shows its status in white
                                    let status_colour = |colour| {
                                        if selected { STRONG_TEXT_COLOUR } else { colour }
                                    };

                                    row.col(|ui| {
                                        ui.add_space(ROW_PADDING.into());

                                        // Long names are shortened. hover shows the full name
                                        // a star marks files with unsaved edits
                                        let name = if track.has_unsaved_edits() {
                                            format!("* {}", track.file_name)
                                        } else {
                                            track.file_name.clone()
                                        };

                                        ui.add(egui::Label::new(name).truncate());
                                    });

                                    for field in [Field::Title, Field::Artist] {
                                        row.col(|ui| {
                                            ui.add(
                                                egui::Label::new(track.saved_tags.get(field))
                                                    .truncate(),
                                            );
                                        });
                                    }

                                    row.col(|ui| {
                                        ui.label(match track.bpm {
                                            Some(bpm) => format!("{:.0}", round_bpm(bpm)),
                                            None => "-".to_string(),
                                        });
                                    });

                                    row.col(|ui| {
                                        ui.label(track.key.as_deref().unwrap_or("-"));
                                    });

                                    row.col(|ui| match track.status {
                                        TrackStatus::Queued => {
                                            ui.label("Queued");
                                        }

                                        TrackStatus::Calculating => {
                                            ui.spinner();
                                            ui.label("Calculating...");
                                        }

                                        TrackStatus::Completed => {
                                            ui.colored_label(
                                                status_colour(COMPLETE_COLOUR),
                                                "Complete",
                                            );
                                        }

                                        TrackStatus::Failed => {
                                            ui.colored_label(status_colour(ERROR_COLOUR), "Failed");
                                        }
                                    });

                                    if row.response().clicked() {
                                        self.selected_track_id = Some(track.id);
                                    }
                                });
                            });
                    });
            }

            // --------------------------------------------------
            // 7. Empty list message
            // --------------------------------------------------

            if self.tracks.is_empty() {
                ui.add_space(100.0);

                ui.vertical_centered(|ui| {
                    ui.label(
                        egui::RichText::new("♫")
                            .size(80.0)
                            .color(egui::Color32::from_rgb(0, 212, 255)),
                    );

                    ui.add_space(15.0);

                    ui.heading("Drop MP3 Files or Folders Here");

                    ui.add_space(10.0);

                    ui.label("Folders are searched for MP3 files, including their subfolders");
                });
            }
        });
    }
}

// draws the artwork, or `note` when there is none to show
fn show_artwork(
    ui: &mut egui::Ui,
    thumbnail: Option<&egui::TextureHandle>,
    note: &str,
    highlight: bool,
) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::Vec2::splat(ARTWORK_SIZE), egui::Sense::hover());

    ui.painter()
        .rect_filled(rect, 2.0, ui.visuals().extreme_bg_color);

    if let Some(thumbnail) = thumbnail {
        // Artwork already in a file may not be square
        let size = thumbnail.size_vec2();
        let size = size * (ARTWORK_SIZE / size.max_elem());

        egui::Image::new(thumbnail).paint_at(ui, egui::Rect::from_center_size(rect.center(), size));
    } else {
        // A separate ui, so that the note doesn't move the tag fields
        ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink(8.0))
                .layout(egui::Layout::centered_and_justified(egui::Direction::TopDown)),
        )
        .add(egui::Label::new(note).wrap());
    }

    if highlight {
        ui.painter().rect_stroke(
            rect,
            2.0,
            egui::Stroke::new(3.0_f32, egui::Color32::LIGHT_BLUE),
            egui::StrokeKind::Inside,
        );
    }

    response
}

impl MyApp {
    // tag and artwork editor for the selected track. nothing is written until Save is pressed
    fn show_tag_editor(&mut self, ctx: &egui::Context, hovering_image: bool) {
        let Some(track) = self
            .tracks
            .iter_mut()
            .find(|track| Some(track.id) == self.selected_track_id)
        else {
            return;
        };

        let frame = egui::Frame::side_top_panel(&ctx.style())
            .inner_margin(egui::Margin::symmetric(CONTENT_PADDING, 6));

        egui::TopBottomPanel::bottom("tag_editor").frame(frame).show(ctx, |ui| {
            ui.add_space(5.0);
            ui.strong(format!("Edit tags: {}", track.file_name));
            ui.add_space(5.0);

            if let Some(error) = &track.tag_error {
                ui.colored_label(
                    ERROR_COLOUR,
                    format!("The tags in this file could not be read, so they can't be edited: {error}"),
                );
                ui.add_space(5.0);
                return;
            }

            // Unsaved artwork is shown in place of the artwork in the file
            let (thumbnail, note) = match (&track.new_artwork, &self.saved_artwork) {
                _ if track.preparing_artwork => (None, "Resizing..."),
                (Some(new), _) => (Some(&new.thumbnail), ""),
                (None, Some((id, saved))) if *id == track.id => match saved {
                    SavedArtwork::Loading => (None, "Loading..."),
                    SavedArtwork::Missing => (None, "No artwork. Drop an image here"),
                    SavedArtwork::Unreadable(_) => (None, "This artwork can't be shown"),
                    SavedArtwork::Loaded(thumbnail) => (Some(thumbnail), ""),
                },
                // The selection changed in this frame
                _ => (None, "Loading..."),
            };

            ui.horizontal_top(|ui| {
                let artwork = show_artwork(ui, thumbnail, note, hovering_image);

                match &self.saved_artwork {
                    Some((_, SavedArtwork::Unreadable(error))) if thumbnail.is_none() => {
                        artwork.on_hover_text(error)
                    }
                    _ => artwork.on_hover_text("Drop an image here to replace the artwork"),
                };

                ui.add_space(8.0);

                ui.vertical(|ui| {
                    // Two fields per row
                    let field_width = ((ui.available_width() - 230.0 * FONT_SCALE) / 2.0).max(80.0);

                    ui.add_enabled_ui(!track.saving, |ui| {
                        egui::Grid::new(("tag_fields", track.id))
                            .spacing([10.0, TAG_ROW_SPACING])
                            .show(ui, |ui| {
                                for (index, field) in Field::ALL.into_iter().enumerate() {
                                    let label = ui.label(field.label());
                                    let value = track.edited_tags.get_mut(field);

                                    let editor = if field == Field::Comment {
                                        egui::TextEdit::multiline(value).desired_rows(1)
                                    } else {
                                        egui::TextEdit::singleline(value)
                                    };

                                    // A grid cell ignores the editor's own width, so set the size here
                                    ui.add_sized([field_width, TEXT_BOX_HEIGHT], editor)
                                        .labelled_by(label.id);

                                    if index % 2 == 1 {
                                        ui.end_row();
                                    }
                                }
                            });
                    });
                });
            });

            ui.add_space(5.0);

            let unsaved = track.has_unsaved_edits();
            let validation = track.edited_tags.validate(&track.saved_tags);

            let busy = track.saving || track.preparing_artwork;

            ui.horizontal(|ui| {
                // Both buttons stay highlighted when there is nothing to save or undo, so check
                // that here instead of disabling them
                let can_save = unsaved && validation.is_ok() && !busy;

                let save_clicked = ui
                    .add_enabled(!busy, egui::Button::new("Save"))
                    .clicked();

                if save_clicked && !unsaved {
                    self.message = "No edits to save".to_string();
                }

                if save_clicked
                    && can_save
                    // None means the window is already closing
                    && let Some(save_guard) = self.pending_saves.begin()
                {
                    track.saving = true;

                    let track_id = track.id;
                    let path = track.path.clone();
                    let saved = track.saved_tags.clone();
                    let edited = track.edited_tags.clone();
                    let new_artwork = track.new_artwork.as_ref().map(|new| new.jpeg.clone());
                    let sender = self.bpm_sender.clone();
                    let ctx = ctx.clone();

                    // Not the BPM pool, because the save would wait behind queued analysis
                    std::thread::spawn(move || {
                        let result = save_tags(&path, &saved, &edited, new_artwork.as_deref())
                            .map_err(|error| error.to_string());

                        let _ = sender.send(BpmMessage::TagsSaved(track_id, result));

                        // Let the window close, then wake the GUI so that it notices
                        drop(save_guard);

                        ctx.request_repaint();
                    });
                }

                if ui
                    .add_enabled(!busy, egui::Button::new("Undo edits"))
                    .clicked()
                {
                    if unsaved {
                        track.edited_tags = track.saved_tags.clone();
                        track.new_artwork = None;
                    } else {
                        self.message = "No edits to undo".to_string();
                    }
                }

                if track.saving {
                    ui.spinner();
                    ui.label("Saving...");
                } else if let Err(problem) = validation {
                    ui.colored_label(ERROR_COLOUR, problem);
                } else if unsaved {
                    ui.label("Not saved yet");
                }
            });

            ui.add_space(5.0);
        });
    }

    // asks before Clear discards edits
    fn show_clear_question(&mut self, ctx: &egui::Context) {
        if !self.confirm_clear {
            return;
        }

        let unsaved = self.unsaved_track_count();

        egui::Modal::new(egui::Id::new("confirm_clear")).show(ctx, |ui| {
            ui.heading("Clear without saving?");
            ui.add_space(5.0);
            ui.label(format!("Files with unsaved tag edits: {unsaved}"));
            ui.add_space(10.0);

            ui.horizontal(|ui| {
                if ui.button("Keep editing").clicked() {
                    self.confirm_clear = false;
                }

                if ui.button("Discard edits and clear").clicked() {
                    self.clear();
                }
            });
        });
    }

    // closing the window would silently lose edits, so ask first. returns true while the window
    // must stay open
    fn keep_open_for_tag_edits(&mut self, ctx: &egui::Context) -> bool {
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        let saving = self.tracks.iter().any(|track| track.saving);

        // Wait for the result, because a failed save leaves unsaved edits to ask about
        if saving && (close_requested || self.close_after_save) {
            if close_requested {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }

            self.close_after_save = true;

            return true;
        }

        if self.close_after_save {
            self.close_after_save = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        let unsaved = self.unsaved_track_count();

        if close_requested && unsaved > 0 && !self.discard_edits {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm_close = true;
            // Closing replaces the question about clearing, so that only one is shown
            self.confirm_clear = false;
        }

        if !self.confirm_close {
            return false;
        }

        egui::Modal::new(egui::Id::new("confirm_close")).show(ctx, |ui| {
            ui.heading("Close without saving?");
            ui.add_space(5.0);
            ui.label(format!("Files with unsaved tag edits: {unsaved}"));
            ui.add_space(10.0);

            ui.horizontal(|ui| {
                if ui.button("Keep editing").clicked() {
                    self.confirm_close = false;
                }

                if ui.button("Discard edits and close").clicked() {
                    self.confirm_close = false;
                    self.discard_edits = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });

        self.confirm_close
    }
}

#[cfg(test)]
mod colour_tests {
    use super::*;

    // contrast ratio as defined by WCAG 2, from 1 (invisible) to 21 (black on white)
    fn contrast(a: egui::Color32, b: egui::Color32) -> f32 {
        let luminance = |colour| {
            let linear = egui::Rgba::from(colour);
            0.2126 * linear.r() + 0.7152 * linear.g() + 0.0722 * linear.b()
        };
        let (a, b) = (luminance(a), luminance(b));

        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    // the colours must hold up whether the system is set to light or dark
    #[test]
    fn text_is_readable_in_light_and_dark_mode() {
        for system_theme in [egui::Theme::Light, egui::Theme::Dark] {
            let ctx = egui::Context::default();
            apply_style(&ctx);

            let input = egui::RawInput {
                system_theme: Some(system_theme),
                ..Default::default()
            };
            let _ = ctx.run(input, |_| {});

            let visuals = ctx.style().visuals.clone();
            let button = visuals.widgets.inactive.weak_bg_fill;
            let selected = visuals.selection.bg_fill;

            for (name, text, background) in [
                ("message", visuals.text_color(), BACKGROUND_COLOUR),
                ("message during a drop", visuals.text_color(), DROP_BACKGROUND_COLOUR),
                ("column title", visuals.strong_text_color(), BACKGROUND_COLOUR),
                ("tag editor", visuals.text_color(), visuals.panel_fill),
                ("text box", visuals.widgets.inactive.text_color(), visuals.extreme_bg_color),
                ("button", visuals.widgets.inactive.text_color(), button),
                ("selected row", visuals.selection.stroke.color, selected),
                ("complete", COMPLETE_COLOUR, BACKGROUND_COLOUR),
                ("error", ERROR_COLOUR, BACKGROUND_COLOUR),
            ] {
                let ratio = contrast(text, background);
                println!("{system_theme:?} {name}: {ratio:.1}");

                // 4.5 is the WCAG AA minimum for normal text
                assert!(ratio >= 4.5, "{name} in {system_theme:?}: {ratio:.1}");
            }
        }
    }
}

#[cfg(test)]
mod clear_tests {
    use super::*;
    use std::time::Instant;

    // a folder with silent mp3s that have no tags, removed when the test ends
    struct TestMp3s(PathBuf);

    impl TestMp3s {
        fn new(name: &str) -> Self {
            let folder = std::env::temp_dir().join(format!(
                "bpm-analyser-clear-{}-{name}",
                std::process::id()
            ));
            std::fs::create_dir_all(&folder).unwrap();
            Self(folder)
        }

        // 128 kbps at 44.1 kHz, about 38 frames per second
        fn add(&self, name: &str, frame_count: usize) -> PathBuf {
            let mut frame = vec![0u8; 417];
            frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);

            let path = self.0.join(name);
            std::fs::write(&path, frame.repeat(frame_count)).unwrap();
            path
        }
    }

    impl Drop for TestMp3s {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn clear_empties_the_window_and_leaves_the_files_alone() {
        let files = TestMp3s::new("empties");
        let ctx = egui::Context::default();
        let mut app = MyApp::default();

        // More files than threads, so that some are still queued
        let paths: Vec<_> = (0..MAX_BPM_THREADS + 4)
            .map(|index| files.add(&format!("{index}.mp3"), 400))
            .collect();
        let before: Vec<_> = paths.iter().map(|path| std::fs::read(path).unwrap()).collect();

        // Hold every thread, so that no analysis can finish before the list is cleared
        let (release, wait) = mpsc::channel::<()>();
        let wait = Arc::new(std::sync::Mutex::new(wait));
        for _ in 0..MAX_BPM_THREADS {
            let wait = Arc::clone(&wait);
            app.bpm_pool.spawn(move || {
                let _ = wait.lock().unwrap().recv();
            });
        }

        for path in &paths {
            app.add_file(&ctx, path.clone());
        }
        assert_eq!(app.tracks.len(), paths.len());

        app.message = "Analysis failed".to_string();
        app.request_clear();

        assert!(app.tracks.is_empty());
        assert!(app.selected_track_id.is_none());
        assert!(app.saved_artwork.is_none());
        assert_eq!(app.message, START_MESSAGE);

        // Let the queue run out, then check that nothing was analysed or written
        drop(release);
        let (done, finished) = mpsc::channel();
        app.bpm_pool.spawn_broadcast(move |_| {
            let _ = done.send(());
        });
        assert_eq!(finished.iter().count(), MAX_BPM_THREADS);

        assert!(app.bpm_receiver.try_recv().is_err());
        for (path, before) in paths.iter().zip(before) {
            assert_eq!(std::fs::read(path).unwrap(), before);
        }
    }

    #[test]
    fn a_cleared_file_can_be_added_and_analysed_again() {
        let files = TestMp3s::new("again");
        let path = files.add("song.mp3", 400);
        let ctx = egui::Context::default();
        let mut app = MyApp::default();

        app.add_file(&ctx, path.clone());
        let first_id = app.tracks[0].id;
        app.clear();
        app.add_file(&ctx, path);

        assert_eq!(app.tracks.len(), 1);
        let second_id = app.tracks[0].id;
        assert_ne!(first_id, second_id);

        // The new list has its own flag, so its analysis is not cancelled
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if let BpmMessage::Finished(id, result) = app.bpm_receiver.recv_timeout(left).unwrap()
                && id == second_id
            {
                if let Err(error) = result {
                    assert_ne!(error, "Cleared from the list");
                }
                break;
            }
        }
    }

    #[test]
    fn unsaved_edits_are_kept_until_the_question_is_answered() {
        let files = TestMp3s::new("edits");
        let ctx = egui::Context::default();
        let mut app = MyApp::default();

        app.add_file(&ctx, files.add("song.mp3", 40));
        *app.tracks[0].edited_tags.get_mut(Field::Title) = "New title".to_string();

        app.request_clear();
        assert!(app.confirm_clear);
        assert_eq!(app.tracks.len(), 1);

        app.clear();
        assert!(!app.confirm_clear);
        assert!(app.tracks.is_empty());
    }

    #[test]
    fn clear_waits_for_a_running_save() {
        let files = TestMp3s::new("saving");
        let ctx = egui::Context::default();
        let mut app = MyApp::default();
        assert!(app.can_clear());

        app.add_file(&ctx, files.add("song.mp3", 40));
        app.tracks[0].saving = true;
        assert!(!app.can_clear());
    }
}

#[cfg(test)]
mod folder_tests {
    use super::*;

    // a folder of its own for each test, removed when the test ends
    struct TestFolder(PathBuf);

    impl TestFolder {
        fn new(name: &str) -> Self {
            let folder = std::env::temp_dir().join(format!(
                "bpm-analyser-drop-{}-{name}",
                std::process::id()
            ));
            std::fs::create_dir_all(folder.join("album/disc 2")).unwrap();
            Self(folder)
        }

        // a silent mp3 that already has a BPM and key, so it needs no analysis
        fn add_mp3(&self, name: &str) -> PathBuf {
            let mut frame = vec![0u8; 417];
            frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);

            let path = self.0.join(name);
            std::fs::write(&path, frame.repeat(40)).unwrap();

            let mut tag = Tag::new();
            tag.set_text("TBPM", "120");
            tag.set_text("TKEY", "Am");
            tag.write_to_path(&path, id3::Version::Id3v23).unwrap();
            path
        }
    }

    impl Drop for TestFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    // does what update does with these messages, until the search has finished
    fn finish_search(app: &mut MyApp, ctx: &egui::Context) {
        while app.folder_search.as_ref().is_some_and(|search| search.running > 0) {
            match app.bpm_receiver.recv_timeout(Duration::from_secs(60)).unwrap() {
                BpmMessage::FolderFile(_, file) => app.receive_folder_file(ctx, file),
                BpmMessage::FolderSearched(_) => app.folder_search.as_mut().unwrap().running -= 1,
                _ => {}
            }
        }
    }

    #[test]
    fn a_folder_adds_its_mp3s_once_and_counts_the_rest() {
        let folder = TestFolder::new("counts");
        let listed = folder.add_mp3("1.mp3");
        folder.add_mp3("album/2.mp3");
        folder.add_mp3("album/disc 2/3.mp3");
        std::fs::write(folder.0.join("fake.mp3"), b"not audio").unwrap();
        std::fs::write(folder.0.join("album/cover.jpg"), b"").unwrap();

        let ctx = egui::Context::default();
        let mut app = MyApp::default();
        app.add_file(&ctx, listed);

        app.add_folders(&ctx, vec![folder.0.clone()]);
        finish_search(&mut app, &ctx);

        let names: Vec<_> = app.tracks.iter().map(|track| track.file_name.as_str()).collect();
        assert_eq!(names, ["1.mp3", "2.mp3", "3.mp3"]);

        let summary = app.folder_search.as_ref().unwrap().summary();
        assert!(
            summary.ends_with(": 2 added, 1 already listed, 1 could not be read"),
            "{summary}"
        );
    }

    #[test]
    fn an_empty_folder_says_so() {
        let folder = TestFolder::new("empty");
        let ctx = egui::Context::default();
        let mut app = MyApp::default();

        app.add_folders(&ctx, vec![folder.0.clone()]);
        finish_search(&mut app, &ctx);

        assert!(app.tracks.is_empty());
        let summary = app.folder_search.as_ref().unwrap().summary();
        assert!(summary.starts_with("No MP3 files in "), "{summary}");
    }

    #[test]
    fn clear_cancels_a_search() {
        let folder = TestFolder::new("cancel");
        folder.add_mp3("1.mp3");
        let ctx = egui::Context::default();
        let mut app = MyApp::default();

        app.add_folders(&ctx, vec![folder.0.clone()]);
        app.clear();
        assert!(app.folder_search.is_none());

        // Whatever the search still sends is marked as cancelled, so update ignores it
        loop {
            match app.bpm_receiver.recv_timeout(Duration::from_secs(60)).unwrap() {
                BpmMessage::FolderFile(cancelled, _) => assert!(cancelled.load(Ordering::SeqCst)),
                BpmMessage::FolderSearched(cancelled) => {
                    assert!(cancelled.load(Ordering::SeqCst));
                    break;
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use id3::Version;

    // (long form, standard form) for every key the analyser can report
    const KEYS: [(&str, &str); 24] = [
        ("C major", "C"),
        ("C minor", "Cm"),
        ("C# major", "C#"),
        ("C# minor", "C#m"),
        ("D major", "D"),
        ("D minor", "Dm"),
        ("Eb major", "Eb"),
        ("Eb minor", "Ebm"),
        ("E major", "E"),
        ("E minor", "Em"),
        ("F major", "F"),
        ("F minor", "Fm"),
        ("F# major", "F#"),
        ("F# minor", "F#m"),
        ("G major", "G"),
        ("G minor", "Gm"),
        ("Ab major", "Ab"),
        ("Ab minor", "Abm"),
        ("A major", "A"),
        ("A minor", "Am"),
        ("Bb major", "Bb"),
        ("Bb minor", "Bbm"),
        ("B major", "B"),
        ("B minor", "Bm"),
    ];

    // a file of its own for each test, removed when the test ends
    struct TempFile(PathBuf);

    impl TempFile {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "bpm-analyser-{}-{}.mp3",
                std::process::id(),
                name
            ));
            std::fs::write(&path, [0u8; 256]).unwrap();
            Self(path)
        }

        fn set_key(&self, key: &str) {
            let mut tag = Tag::new();
            tag.set_text("TKEY", key);
            tag.write_to_path(&self.0, Version::Id3v23).unwrap();
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn every_key_uses_the_standard_form() {
        for (code, (long, standard)) in KEYS.iter().enumerate() {
            let key = Key::from_code(code as u8).unwrap();

            assert_eq!(key.to_string(), *long);
            assert_eq!(key_tag_text(key), *standard);
            assert!(key_tag_text(key).len() <= 3);
        }
    }

    #[test]
    fn alternative_sharp_and_flat_names_use_the_standard_form() {
        for (name, standard) in [
            ("Db major", "C#"),
            ("Db minor", "C#m"),
            ("D# major", "Eb"),
            ("D# minor", "Ebm"),
            ("Gb major", "F#"),
            ("Gb minor", "F#m"),
            ("G# major", "Ab"),
            ("G# minor", "Abm"),
            ("A# major", "Bb"),
            ("A# minor", "Bbm"),
        ] {
            assert_eq!(key_tag_text(name.parse().unwrap()), standard);
        }
    }

    #[test]
    fn every_key_survives_a_write_and_read() {
        let file = TempFile::new("round-trip");

        for code in 0..24 {
            std::fs::write(&file.0, [0u8; 256]).unwrap();
            let text = key_tag_text(Key::from_code(code).unwrap());

            update_audio_tags(&file.0, None, Some(&text)).unwrap();

            assert_eq!(read_audio_tags(&file.0).1, Some(text));
        }
    }

    // files tagged by earlier versions hold "A minor". they count as having a key and are left alone
    #[test]
    fn existing_long_form_keys_are_recognised_and_kept() {
        let file = TempFile::new("existing");

        for (long, _) in KEYS {
            file.set_key(long);

            assert_eq!(read_audio_tags(&file.0).1.as_deref(), Some(long));

            update_audio_tags(&file.0, Some(120.0), Some("G")).unwrap();

            assert_eq!(read_audio_tags(&file.0).1.as_deref(), Some(long));
        }
    }

    fn stored_bpm(file: &TempFile) -> Option<String> {
        Tag::read_from_path(&file.0)
            .unwrap()
            .text_for_frame_id("TBPM")
            .map(str::to_string)
    }

    #[test]
    fn new_bpm_is_saved_as_a_whole_number() {
        let file = TempFile::new("rounded-bpm");

        for (bpm, stored) in [(120.18, "120"), (120.5, "121"), (127.96, "128")] {
            std::fs::write(&file.0, [0u8; 256]).unwrap();

            update_audio_tags(&file.0, Some(bpm), None).unwrap();

            assert_eq!(stored_bpm(&file).as_deref(), Some(stored));
        }
    }

    // a BPM that is already in the file is never rewritten, even when the key is added
    #[test]
    fn existing_decimal_bpm_is_kept() {
        let file = TempFile::new("decimal-bpm");
        let mut tag = Tag::new();
        tag.set_text("TBPM", "120.18");
        tag.write_to_path(&file.0, Version::Id3v23).unwrap();

        update_audio_tags(&file.0, Some(99.0), Some("Am")).unwrap();

        assert_eq!(stored_bpm(&file).as_deref(), Some("120.18"));
        assert_eq!(read_audio_tags(&file.0).1.as_deref(), Some("Am"));
    }
}
