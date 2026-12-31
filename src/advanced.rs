/// the Advanced window, which puts the same artwork, album, year, artist, genre and comment in every
/// file in the list.
///
/// only the ticked items are written. the user has to confirm the change on a second page, which
/// lists the new values and the number of files.
use crate::artwork::{self, Cover};
use crate::safe_save::edit_tag;
use crate::text_tags::{Field, TextTags};
use crate::{
    BpmMessage, ERROR_COLOUR, FONT_SCALE, MyApp, NewArtwork, SavedArtwork, TAG_ROW_SPACING,
    TEXT_BOX_HEIGHT, TEXT_COLOUR, artwork_texture, artwork_thumbnail, show_artwork,
};

use eframe::egui;

use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const FIELDS: [Field; 5] = [
    Field::Album,
    Field::Year,
    Field::Artist,
    Field::Genre,
    Field::Comment,
];

const WINDOW_WIDTH: f32 = 500.0 * FONT_SCALE;
const LABEL_WIDTH: f32 = 90.0 * FONT_SCALE;

// values that are not ticked are dimmed, because they won't be written
const UNUSED_TEXT_COLOUR: egui::Color32 = egui::Color32::from_gray(150);

// tells the image that was asked for last from one that arrives late
static NEXT_IMAGE_REQUEST: AtomicU64 = AtomicU64::new(0);

pub enum BulkMessage {
    // None means that the file picker was cancelled
    ImagePicked(Option<PathBuf>),
    // None means that the selected mp3 has no artwork
    CoverReady(u64, Result<Option<(Cover, egui::ColorImage)>, String>),
    // one file is done
    Saved(usize, Result<TextTags, String>),
    // every file is done, or the user stopped
    Finished,
}

// what is written to every file
#[derive(Clone, Default)]
struct BulkEdit {
    // an empty value removes the tag
    text: Vec<(Field, String)>,
    cover: Option<Cover>,
}

impl BulkEdit {
    // returns a message for the user if this can't be written
    fn validate(&self) -> Result<(), String> {
        if self.text.is_empty() && self.cover.is_none() {
            return Err("Tick at least one item".to_string());
        }

        let mut tags = TextTags::default();
        for (field, value) in &self.text {
            *tags.get_mut(*field) = value.clone();
        }
        tags.validate(&TextTags::default())
    }

    // compares with what the file holds now, not with the list, and leaves the file alone if it
    // already has these values. returns the tags as they are in the file afterwards
    fn save_to(&self, path: &Path) -> Result<TextTags, Box<dyn Error>> {
        edit_tag(path, |tag| {
            let current = TextTags::from_tag(tag);
            let mut edited = current.clone();
            for (field, value) in &self.text {
                *edited.get_mut(*field) = value.clone();
            }

            let text_changed = edited.apply_changes(&current, tag);
            let cover_changed = self
                .cover
                .as_ref()
                .is_some_and(|cover| artwork::set_cover(tag, cover));

            text_changed || cover_changed
        })?;

        Ok(TextTags::read(path)?)
    }
}

enum Image {
    Loading(u64),
    // with the reason, shown in place of the image
    Missing(String),
    Ready(Cover, egui::TextureHandle),
}

// progress and result of the change
struct Run {
    edit: BulkEdit,
    thumbnail: Option<egui::TextureHandle>,
    total: usize,
    saved: usize,
    // file name and reason
    failures: Vec<(String, String)>,
    stop: Arc<AtomicBool>,
}

impl Run {
    fn summary(&self) -> String {
        if self.saved == self.total {
            return match self.total {
                1 => "The file now has these values.".to_string(),
                total => format!("All {total} files now have these values."),
            };
        }

        let mut text = format!("{} of {} now have these values.", self.saved, files(self.total));
        if !self.failures.is_empty() {
            text += &format!(" {} could not be changed.", files(self.failures.len()));
        }
        let skipped = self.total - self.saved - self.failures.len();
        if skipped > 0 {
            text += &format!(" {} not reached before the change was stopped.", files(skipped));
        }
        text
    }
}

enum Page {
    Edit,
    Confirm,
    Running(Run),
    Finished(Run),
}

pub struct Advanced {
    page: Page,
    // the file whose values were filled in at the start
    source: String,
    // one entry per item in FIELDS: whether it is ticked, and its value
    text: [(bool, String); FIELDS.len()],
    use_image: bool,
    image: Image,
    picking_image: bool,
}

impl Advanced {
    fn edit(&self) -> BulkEdit {
        BulkEdit {
            text: FIELDS
                .into_iter()
                .zip(&self.text)
                .filter(|(_, (ticked, _))| *ticked)
                .map(|(field, (_, value))| (field, value.trim().to_string()))
                .collect(),
            cover: match &self.image {
                Image::Ready(cover, _) if self.use_image => Some(cover.clone()),
                _ => None,
            },
        }
    }

    fn validate(&self) -> Result<(), String> {
        if self.use_image {
            match &self.image {
                Image::Loading(_) => return Err("The artwork is still loading".to_string()),
                Image::Missing(_) => return Err("Choose an image, or untick Artwork".to_string()),
                Image::Ready(..) => {}
            }
        }

        self.edit().validate()
    }

    fn thumbnail(&self) -> Option<&egui::TextureHandle> {
        match &self.image {
            Image::Ready(_, thumbnail) => Some(thumbnail),
            _ => None,
        }
    }
}

// what the user pressed. handled after drawing, when the whole app can be changed again
enum Action {
    Close,
    ShowPage(Page),
    ChooseImage,
    Start,
}

fn files(count: usize) -> String {
    match count {
        1 => "1 file".to_string(),
        _ => format!("{count} files"),
    }
}

fn existing_cover(path: &Path) -> Result<Option<(Cover, egui::ColorImage)>, Box<dyn Error>> {
    let Some(data) = artwork::read_cover(path)? else {
        return Ok(None);
    };
    let image = artwork_thumbnail(&data)?;

    Ok(Some((Cover::from_mp3(data)?, image)))
}

fn new_cover(path: &Path) -> Result<Option<(Cover, egui::ColorImage)>, Box<dyn Error>> {
    let (jpeg, image) = crate::prepare_artwork(path)?;

    Ok(Some((Cover::from_prepared(jpeg), image)))
}

impl MyApp {
    // the list must not change under the window, and a save that is still running could
    // overwrite the result
    pub fn can_open_advanced(&self) -> bool {
        self.advanced.is_none()
            && self.tracks.iter().any(|track| track.tag_error.is_none())
            && !self.tracks.iter().any(|track| track.saving || track.preparing_artwork)
            && !self.is_searching_folders()
            && !self.pending_saves.is_closing()
    }

    fn is_searching_folders(&self) -> bool {
        self.folder_search
            .as_ref()
            .is_some_and(|search| search.running > 0)
    }

    // starts with the values of the selected file, but with nothing ticked
    pub fn open_advanced(&mut self, ctx: &egui::Context) {
        let mut advanced = Advanced {
            page: Page::Edit,
            source: String::new(),
            text: Default::default(),
            use_image: false,
            image: Image::Missing("No artwork. Drop an image here".to_string()),
            picking_image: false,
        };

        let selected = self
            .tracks
            .iter()
            .find(|track| Some(track.id) == self.selected_track_id && track.tag_error.is_none());

        if let Some(track) = selected {
            advanced.source = track.file_name.clone();
            advanced.text = FIELDS.map(|field| (false, track.edited_tags.get(field).to_string()));

            if let Some(new) = &track.new_artwork {
                advanced.image = Image::Ready(
                    Cover::from_prepared(new.jpeg.clone()),
                    new.thumbnail.clone(),
                );
            } else {
                advanced.image = self.request_cover(ctx, track.path.clone(), existing_cover);
            }
        }

        self.advanced = Some(advanced);
    }

    // read or resize an image in the background
    fn request_cover(
        &self,
        ctx: &egui::Context,
        path: PathBuf,
        load: fn(&Path) -> Result<Option<(Cover, egui::ColorImage)>, Box<dyn Error>>,
    ) -> Image {
        let request = NEXT_IMAGE_REQUEST.fetch_add(1, Ordering::Relaxed);
        let sender = self.bpm_sender.clone();
        let ctx = ctx.clone();

        std::thread::spawn(move || {
            let result = load(&path).map_err(|error| error.to_string());

            let _ = sender.send(BpmMessage::Bulk(BulkMessage::CoverReady(request, result)));

            ctx.request_repaint();
        });

        Image::Loading(request)
    }

    // use a dropped or chosen image for every file. nothing is written until the user confirms
    pub fn add_bulk_artwork(&mut self, ctx: &egui::Context, path: PathBuf) {
        if !matches!(&self.advanced, Some(advanced) if matches!(advanced.page, Page::Edit)) {
            return;
        }

        let image = self.request_cover(ctx, path, new_cover);

        if let Some(advanced) = &mut self.advanced {
            advanced.image = image;
            advanced.use_image = true;
        }
    }

    fn choose_bulk_artwork(&mut self, ctx: &egui::Context, window: &eframe::Frame) {
        // file name matching can be case sensitive on Linux
        let extensions: Vec<_> = artwork::readable_extensions()
            .flat_map(|extension| [extension.to_string(), extension.to_uppercase()])
            .collect();

        // macOS needs the dialog to be created on the main thread
        let dialog = rfd::AsyncFileDialog::new()
            .set_title("Choose artwork")
            .add_filter("Images", &extensions)
            .set_parent(window)
            .pick_file();

        if let Some(advanced) = &mut self.advanced {
            advanced.picking_image = true;
        }

        let sender = self.bpm_sender.clone();
        let ctx = ctx.clone();

        std::thread::spawn(move || {
            let path = pollster::block_on(dialog).map(|file| file.path().to_path_buf());

            let _ = sender.send(BpmMessage::Bulk(BulkMessage::ImagePicked(path)));

            ctx.request_repaint();
        });
    }

    // change every file in the list, one after the other
    fn start_bulk_edit(&mut self, ctx: &egui::Context) {
        let Some(advanced) = &mut self.advanced else {
            return;
        };

        // None means the window is already closing
        let Some(save_guard) = self.pending_saves.begin() else {
            return;
        };

        let edit = advanced.edit();
        let stop = Arc::<AtomicBool>::default();

        // This also blocks Clear and keeps the window open until the end
        let mut targets = Vec::new();
        for track in self.tracks.iter_mut().filter(|track| track.tag_error.is_none()) {
            track.saving = true;
            targets.push((track.id, track.path.clone()));
        }

        advanced.page = Page::Running(Run {
            thumbnail: advanced.thumbnail().filter(|_| edit.cover.is_some()).cloned(),
            edit: edit.clone(),
            total: targets.len(),
            saved: 0,
            failures: Vec::new(),
            stop: Arc::clone(&stop),
        });

        let sender = self.bpm_sender.clone();
        let ctx = ctx.clone();
        let pending_saves = Arc::clone(&self.pending_saves);

        std::thread::spawn(move || {
            for (track_id, path) in targets {
                // The computer may be shutting down, so don't hold up closing with a long list
                if stop.load(Ordering::SeqCst) || pending_saves.is_closing() {
                    break;
                }

                let result = edit.save_to(&path).map_err(|error| error.to_string());

                let _ = sender.send(BpmMessage::Bulk(BulkMessage::Saved(track_id, result)));
                ctx.request_repaint();
            }

            let _ = sender.send(BpmMessage::Bulk(BulkMessage::Finished));

            // Let the window close, then wake the GUI so that it notices
            drop(save_guard);

            ctx.request_repaint();
        });
    }

    pub fn receive_bulk(&mut self, ctx: &egui::Context, message: BulkMessage) {
        match message {
            BulkMessage::ImagePicked(path) => {
                if let Some(advanced) = &mut self.advanced {
                    advanced.picking_image = false;
                }

                if let Some(path) = path {
                    self.add_bulk_artwork(ctx, path);
                }
            }

            BulkMessage::CoverReady(request, result) => {
                // Ignore the result if the window was closed or another image was chosen
                if let Some(advanced) = &mut self.advanced
                    && matches!(advanced.image, Image::Loading(current) if current == request)
                {
                    advanced.image = match result {
                        Ok(Some((cover, image))) => {
                            Image::Ready(cover, artwork_texture(ctx, image))
                        }
                        Ok(None) => Image::Missing("No artwork. Drop an image here".to_string()),
                        Err(error) => Image::Missing(format!("Can't use this image: {error}")),
                    };
                }
            }

            BulkMessage::Saved(track_id, result) => self.receive_bulk_save(track_id, result),

            BulkMessage::Finished => {
                // Files that were not reached because the user stopped
                for track in &mut self.tracks {
                    track.saving = false;
                }

                if let Some(advanced) = &mut self.advanced
                    && let Page::Running(run) = std::mem::replace(&mut advanced.page, Page::Edit)
                {
                    self.message = run.summary();

                    // The user should see what failed, even if the window was about to close
                    if !run.failures.is_empty() {
                        self.close_after_save = false;
                    }

                    advanced.page = Page::Finished(run);
                }
            }
        }
    }

    fn receive_bulk_save(&mut self, track_id: usize, result: Result<TextTags, String>) {
        let Some(track) = self.tracks.iter_mut().find(|track| track.id == track_id) else {
            return;
        };
        track.saving = false;

        let Some(Advanced { page: Page::Running(run), .. }) = &mut self.advanced else {
            return;
        };

        match result {
            Ok(tags) => {
                run.saved += 1;

                // Unsaved edits of the other fields are kept
                for field in Field::ALL {
                    let written = run.edit.text.iter().any(|(changed, _)| *changed == field);
                    let edited =
                        track.edited_tags.get(field).trim() != track.saved_tags.get(field).trim();

                    if written || !edited {
                        *track.edited_tags.get_mut(field) = tags.get(field).to_string();
                    }
                }
                track.saved_tags = tags;

                if let Some(thumbnail) = &run.thumbnail {
                    track.new_artwork = None::<NewArtwork>;

                    if self.selected_track_id == Some(track_id) {
                        self.saved_artwork =
                            Some((track_id, SavedArtwork::Loaded(thumbnail.clone())));
                    }
                }
            }

            Err(error) => run.failures.push((track.file_name.clone(), error)),
        }
    }

    pub fn show_advanced(
        &mut self,
        ctx: &egui::Context,
        window: &eframe::Frame,
        hovering_image: bool,
    ) {
        // The question about closing comes first
        if self.confirm_close {
            return;
        }

        let unreadable = self.tracks.iter().filter(|track| track.tag_error.is_some()).count();
        let file_count = self.tracks.len() - unreadable;
        // Files that are dropped now would change the number that the user confirms
        let searching = self.is_searching_folders();

        let Some(advanced) = &mut self.advanced else {
            return;
        };

        let action = egui::Modal::new(egui::Id::new("advanced"))
            .show(ctx, |ui| {
                ui.set_width(WINDOW_WIDTH);

                match &advanced.page {
                    Page::Edit => show_edit_page(ui, advanced, file_count, hovering_image),
                    Page::Confirm => {
                        show_confirm_page(ui, advanced, file_count, unreadable, searching)
                    }
                    Page::Running(run) => show_running_page(ui, run),
                    Page::Finished(run) => show_finished_page(ui, run),
                }
            })
            .inner;

        match action {
            Some(Action::Close) => self.advanced = None,
            Some(Action::ShowPage(page)) => advanced.page = page,
            Some(Action::ChooseImage) => self.choose_bulk_artwork(ctx, window),
            Some(Action::Start) => self.start_bulk_edit(ctx),
            None => {}
        }
    }
}

fn show_edit_page(
    ui: &mut egui::Ui,
    advanced: &mut Advanced,
    file_count: usize,
    hovering_image: bool,
) -> Option<Action> {
    let mut action = None;

    ui.heading("Advanced: change every file in the list");
    ui.add_space(5.0);
    let mut intro = "Tick what you want to change. Items without a tick stay as they are in each file.".to_string();
    if !advanced.source.is_empty() {
        intro += &format!(" The values shown come from {}.", advanced.source);
    }
    ui.label(intro);
    ui.add_space(10.0);

    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            ui.checkbox(&mut advanced.use_image, "Artwork");

            let note = match &advanced.image {
                Image::Loading(_) => "Loading...",
                Image::Missing(reason) => reason,
                Image::Ready(..) => "",
            };
            show_artwork(ui, advanced.thumbnail(), note, hovering_image)
                .on_hover_text("Drop an image on the window to use it for every file");

            ui.add_space(2.0);

            if ui
                .add_enabled(!advanced.picking_image, egui::Button::new("Choose image..."))
                .clicked()
            {
                action = Some(Action::ChooseImage);
            }
        });

        ui.add_space(8.0);

        // A grid cell ignores the editor's own width, so set the size here
        let width = (ui.available_width() - LABEL_WIDTH - 10.0).max(80.0);

        egui::Grid::new("advanced_fields")
            .spacing([10.0, TAG_ROW_SPACING])
            .min_col_width(LABEL_WIDTH)
            .show(ui, |ui| {
                for (field, (ticked, value)) in FIELDS.into_iter().zip(&mut advanced.text) {
                    let checkbox = ui.checkbox(ticked, field.label());

                    let (editor, rows) = if field == Field::Comment {
                        (egui::TextEdit::multiline(value).desired_rows(3), 3.0)
                    } else {
                        (egui::TextEdit::singleline(value), 1.0)
                    };
                    let editor = editor
                        .text_color(if *ticked { TEXT_COLOUR } else { UNUSED_TEXT_COLOUR })
                        .hint_text(if *ticked { "Empty: removes it from every file" } else { "" });

                    let edited = ui
                        .add_sized([width, TEXT_BOX_HEIGHT * rows], editor)
                        .labelled_by(checkbox.id)
                        .changed();

                    // Typing a value means that the user wants it
                    if edited {
                        *ticked = true;
                    }

                    ui.end_row();
                }
            });
    });

    ui.add_space(10.0);

    let validation = advanced.validate();

    ui.horizontal(|ui| {
        if ui.button("Cancel").clicked() {
            action = Some(Action::Close);
        }

        let apply = egui::Button::new(format!("Apply to {}...", files(file_count)));
        if ui.add_enabled(validation.is_ok(), apply).clicked() {
            action = Some(Action::ShowPage(Page::Confirm));
        }

        if let Err(problem) = validation {
            ui.label(problem);
        }
    });

    action
}

fn show_confirm_page(
    ui: &mut egui::Ui,
    advanced: &Advanced,
    file_count: usize,
    unreadable: usize,
    searching: bool,
) -> Option<Action> {
    let mut action = None;
    let edit = advanced.edit();

    let target = match file_count {
        1 => "the 1 file".to_string(),
        count => format!("all {count} files"),
    };

    ui.heading(format!("Change {target}?"));
    ui.add_space(5.0);
    ui.label("This replaces the values below in every file in the list. It can't be undone.");
    ui.add_space(10.0);

    egui::Grid::new("advanced_changes")
        .spacing([10.0, TAG_ROW_SPACING])
        .min_col_width(LABEL_WIDTH)
        .show(ui, |ui| {
            if let Some(thumbnail) = advanced.thumbnail().filter(|_| edit.cover.is_some()) {
                ui.label("Artwork");
                ui.add(egui::Image::new(thumbnail).max_size(egui::Vec2::splat(64.0 * FONT_SCALE)));
                ui.end_row();
            }

            for (field, value) in &edit.text {
                ui.label(field.label());
                if value.is_empty() {
                    ui.colored_label(ERROR_COLOUR, "Removed from every file");
                } else {
                    ui.add(egui::Label::new(egui::RichText::new(value).strong()).truncate())
                        .on_hover_text(value);
                }
                ui.end_row();
            }
        });

    if unreadable > 0 {
        ui.add_space(10.0);
        ui.colored_label(
            ERROR_COLOUR,
            format!("Skipped because the tags can't be read: {}", files(unreadable)),
        );
    }

    ui.add_space(10.0);

    ui.horizontal(|ui| {
        if ui.button("Go back").clicked() {
            action = Some(Action::ShowPage(Page::Edit));
        }

        let confirm = egui::Button::new(format!("Change {target}"));
        if ui.add_enabled(!searching, confirm).clicked() {
            action = Some(Action::Start);
        }

        if searching {
            ui.spinner();
            ui.label("Adding files...");
        }
    });

    action
}

fn show_running_page(ui: &mut egui::Ui, run: &Run) -> Option<Action> {
    let done = run.saved + run.failures.len();

    ui.heading("Changing files");
    ui.add_space(5.0);
    ui.label(format!("{done} of {}", files(run.total)));
    ui.add(egui::ProgressBar::new(done as f32 / run.total.max(1) as f32));
    ui.add_space(10.0);

    let stopping = run.stop.load(Ordering::SeqCst);
    if ui
        .add_enabled(!stopping, egui::Button::new("Stop"))
        .on_hover_text("Files that are already changed stay changed")
        .clicked()
    {
        run.stop.store(true, Ordering::SeqCst);
    }

    None
}

fn show_finished_page(ui: &mut egui::Ui, run: &Run) -> Option<Action> {
    ui.heading(if run.saved == run.total { "Finished" } else { "Not every file was changed" });
    ui.add_space(5.0);
    ui.label(run.summary());

    if !run.failures.is_empty() {
        ui.add_space(5.0);
        egui::ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
            for (name, error) in &run.failures {
                ui.colored_label(ERROR_COLOUR, format!("{name}: {error}"));
            }
        });
    }

    ui.add_space(10.0);

    ui.button("Close").clicked().then_some(Action::Close)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TrackStatus;
    use id3::frame::{Picture, PictureType};
    use id3::{Tag, TagLike, Version};
    use std::time::Duration;

    // a folder of its own for each test, removed when the test ends
    struct TestFolder(PathBuf);

    impl TestFolder {
        fn new(name: &str) -> Self {
            let folder = std::env::temp_dir()
                .join(format!("bpm-analyser-advanced-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&folder).unwrap();
            Self(folder)
        }

        // a silent mp3 with a title, artist, BPM and key, so it needs no analysis
        fn add_mp3(&self, name: &str, version: Version) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, audio()).unwrap();

            let mut tag = Tag::with_version(version);
            tag.set_text("TIT2", format!("Title of {name}"));
            tag.set_text("TPE1", "Old artist");
            tag.set_text("TBPM", "120");
            tag.set_text("TKEY", "Am");
            tag.write_to_path(&path, version).unwrap();
            path
        }

        fn add_image(&self) -> PathBuf {
            let path = self.0.join("cover.png");
            image::RgbImage::from_pixel(40, 40, image::Rgb([200, 30, 30])).save(&path).unwrap();
            path
        }
    }

    impl Drop for TestFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn audio() -> Vec<u8> {
        let mut frame = vec![0u8; 417];
        frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
        frame.repeat(40)
    }

    fn tick(app: &mut MyApp, field: Field, value: &str) {
        let index = FIELDS.iter().position(|known| *known == field).unwrap();
        app.advanced.as_mut().unwrap().text[index] = (true, value.to_string());
    }

    // does what update does with these messages, until `done`
    fn receive_until(app: &mut MyApp, ctx: &egui::Context, done: impl Fn(&Advanced) -> bool) {
        while !done(app.advanced.as_ref().unwrap()) {
            if let BpmMessage::Bulk(message) =
                app.bpm_receiver.recv_timeout(Duration::from_secs(60)).unwrap()
            {
                app.receive_bulk(ctx, message);
            }
        }
    }

    fn finish(app: &mut MyApp, ctx: &egui::Context) {
        app.start_bulk_edit(ctx);
        receive_until(app, ctx, |advanced| matches!(advanced.page, Page::Finished(_)));
    }

    fn result(app: &MyApp) -> &Run {
        match &app.advanced.as_ref().unwrap().page {
            Page::Finished(run) => run,
            _ => panic!("not finished"),
        }
    }

    #[test]
    fn ticked_items_are_written_to_every_file_and_the_rest_is_kept() {
        let folder = TestFolder::new("all");
        let versions = [Version::Id3v22, Version::Id3v23, Version::Id3v24];
        let paths: Vec<_> = versions
            .into_iter()
            .map(|version| folder.add_mp3(&format!("{version:?}.mp3"), version))
            .collect();

        let ctx = egui::Context::default();
        let mut app = MyApp::default();
        for path in &paths {
            app.add_file(&ctx, path.clone());
        }

        app.open_advanced(&ctx);
        app.add_bulk_artwork(&ctx, folder.add_image());
        receive_until(&mut app, &ctx, |advanced| advanced.thumbnail().is_some());
        tick(&mut app, Field::Album, " New album ");
        tick(&mut app, Field::Year, "1999");
        tick(&mut app, Field::Genre, "House");
        tick(&mut app, Field::Comment, "one\ntwo");
        assert_eq!(app.advanced.as_ref().unwrap().validate(), Ok(()));
        finish(&mut app, &ctx);

        assert_eq!(result(&app).summary(), "All 3 files now have these values.");

        for (index, path) in paths.iter().enumerate() {
            let tags = TextTags::read(path).unwrap();
            for (field, value) in [
                (Field::Album, "New album"),
                (Field::Year, "1999"),
                (Field::Genre, "House"),
                (Field::Comment, "one\ntwo"),
                // Not ticked
                (Field::Artist, "Old artist"),
            ] {
                assert_eq!(tags.get(field), value, "{field:?} {path:?}");
            }
            assert!(tags.get(Field::Title).starts_with("Title of Id3v2"));

            let tag = Tag::read_from_path(path).unwrap();
            assert_eq!(tag.version(), versions[index]);
            assert_eq!(tag.text_for_frame_id("TBPM"), Some("120"));
            assert_eq!(tag.text_for_frame_id("TKEY"), Some("Am"));
            assert_eq!(tag.pictures().count(), 1);
            let cover = image::load_from_memory(&tag.pictures().next().unwrap().data).unwrap();
            assert_eq!((cover.width(), cover.height()), (800, 800));
            assert!(std::fs::read(path).unwrap().ends_with(&audio()));

            let track = &app.tracks[index];
            assert_eq!(track.saved_tags, tags);
            assert!(!track.saving && !track.has_unsaved_edits());
            assert_eq!(track.status, TrackStatus::Completed);
        }
    }

    #[test]
    fn opening_fills_in_the_selected_file_but_ticks_nothing() {
        let folder = TestFolder::new("prefill");
        let first = folder.add_mp3("1.mp3", Version::Id3v23);
        let second = folder.add_mp3("2.mp3", Version::Id3v23);
        // A front cover that is not an 800 pixel JPEG must be copied exactly
        let png = std::fs::read(folder.add_image()).unwrap();
        edit_tag(&first, |tag| {
            tag.add_frame(Picture {
                mime_type: "image/png".to_string(),
                picture_type: PictureType::CoverFront,
                description: "mine".to_string(),
                data: png.clone(),
            });
            true
        })
        .unwrap();
        let before = [&first, &second].map(|path| std::fs::read(path).unwrap());

        let ctx = egui::Context::default();
        let mut app = MyApp::default();
        app.add_file(&ctx, first.clone());
        app.add_file(&ctx, second.clone());
        app.open_advanced(&ctx);
        receive_until(&mut app, &ctx, |advanced| advanced.thumbnail().is_some());

        let advanced = app.advanced.as_mut().unwrap();
        assert_eq!(advanced.source, "1.mp3");
        assert_eq!(advanced.text[2], (false, "Old artist".to_string()));
        assert!(!advanced.use_image && advanced.validate().is_err());

        advanced.use_image = true;
        finish(&mut app, &ctx);

        // The first file already had this cover, so it was not rewritten
        assert_eq!(std::fs::read(&first).unwrap(), before[0]);
        assert_ne!(std::fs::read(&second).unwrap(), before[1]);
        let tag = Tag::read_from_path(&second).unwrap();
        let cover = tag.pictures().next().unwrap();
        assert_eq!((cover.mime_type.as_str(), &cover.data), ("image/png", &png));
    }

    #[test]
    fn unsaved_edits_of_other_fields_are_kept() {
        let folder = TestFolder::new("unsaved");
        let path = folder.add_mp3("1.mp3", Version::Id3v23);
        let ctx = egui::Context::default();
        let mut app = MyApp::default();
        app.add_file(&ctx, path.clone());
        *app.tracks[0].edited_tags.get_mut(Field::Title) = "Unsaved title".to_string();
        *app.tracks[0].edited_tags.get_mut(Field::Artist) = "Unsaved artist".to_string();

        app.open_advanced(&ctx);
        tick(&mut app, Field::Artist, "");
        finish(&mut app, &ctx);

        let track = &app.tracks[0];
        assert_eq!(track.edited_tags.get(Field::Title), "Unsaved title");
        assert_eq!(track.edited_tags.get(Field::Artist), "");
        assert!(track.has_unsaved_edits());

        let tags = TextTags::read(&path).unwrap();
        assert_eq!(tags.get(Field::Title), "Title of 1.mp3");
        assert_eq!(tags.get(Field::Artist), "");
    }

    #[test]
    fn a_file_that_fails_is_reported_and_the_others_are_changed() {
        let folder = TestFolder::new("failure");
        let missing = folder.add_mp3("missing.mp3", Version::Id3v23);
        let good = folder.add_mp3("good.mp3", Version::Id3v23);
        let ctx = egui::Context::default();
        let mut app = MyApp::default();
        app.add_file(&ctx, missing.clone());
        app.add_file(&ctx, good.clone());
        std::fs::remove_file(&missing).unwrap();

        app.open_advanced(&ctx);
        tick(&mut app, Field::Album, "New");
        finish(&mut app, &ctx);

        let run = result(&app);
        assert_eq!(run.failures.len(), 1);
        assert_eq!(run.failures[0].0, "missing.mp3");
        assert_eq!(
            run.summary(),
            "1 of 2 files now have these values. 1 file could not be changed."
        );
        assert_eq!(TextTags::read(&good).unwrap().get(Field::Album), "New");
        assert!(app.can_clear());
    }

    #[test]
    fn stopping_leaves_the_remaining_files_alone() {
        let folder = TestFolder::new("stop");
        let ctx = egui::Context::default();
        let mut app = MyApp::default();
        let paths: Vec<_> = (0..30)
            .map(|index| folder.add_mp3(&format!("{index}.mp3"), Version::Id3v23))
            .collect();
        for path in &paths {
            app.add_file(&ctx, path.clone());
        }

        app.open_advanced(&ctx);
        tick(&mut app, Field::Album, "New");
        app.start_bulk_edit(&ctx);
        assert!(!app.can_clear());
        if let Page::Running(run) = &app.advanced.as_ref().unwrap().page {
            run.stop.store(true, Ordering::SeqCst);
        }
        receive_until(&mut app, &ctx, |advanced| matches!(advanced.page, Page::Finished(_)));

        // How many were reached depends on timing, but the count must match the files
        let changed = paths
            .iter()
            .filter(|path| TextTags::read(path).unwrap().get(Field::Album) == "New")
            .count();
        let run = result(&app);
        assert_eq!(run.saved, changed);
        assert!(run.saved < run.total, "{}", run.summary());
        assert!(run.failures.is_empty());
        assert!(app.can_clear());
    }

    #[test]
    fn a_change_that_makes_no_sense_is_refused() {
        let folder = TestFolder::new("refused");
        let ctx = egui::Context::default();
        let mut app = MyApp::default();
        assert!(!app.can_open_advanced());

        app.add_file(&ctx, folder.add_mp3("1.mp3", Version::Id3v23));
        assert!(app.can_open_advanced());
        app.open_advanced(&ctx);
        receive_until(&mut app, &ctx, |advanced| !matches!(advanced.image, Image::Loading(_)));

        assert!(app.advanced.as_ref().unwrap().validate().is_err());
        tick(&mut app, Field::Year, "99");
        assert!(app.advanced.as_ref().unwrap().validate().is_err());
        tick(&mut app, Field::Year, "1999");
        assert!(app.advanced.as_ref().unwrap().validate().is_ok());
        // This file has no artwork to copy
        app.advanced.as_mut().unwrap().use_image = true;
        assert!(app.advanced.as_ref().unwrap().validate().is_err());
    }
}
