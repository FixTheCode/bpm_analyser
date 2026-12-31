/// reads, checks and changes the text tags that the user can edit by hand.
///
/// only fields the user changed are written. every other frame in the tag is left as it was,
/// including artwork, DJ data and fields that this app does not show.
use id3::frame::Comment;
use id3::{v1, ErrorKind, Tag, TagLike, Version};

use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Field {
    Title,
    Artist,
    Album,
    AlbumArtist,
    Year,
    Genre,
    TrackNumber,
    DiscNumber,
    Comment,
}

impl Field {
    // the order here is the order shown in the editor
    pub const ALL: [Field; 9] = [
        Field::Title,
        Field::Artist,
        Field::Album,
        Field::AlbumArtist,
        Field::Year,
        Field::Genre,
        Field::TrackNumber,
        Field::DiscNumber,
        Field::Comment,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Field::Title => "Title",
            Field::Artist => "Artist",
            Field::Album => "Album",
            Field::AlbumArtist => "Album artist",
            Field::Year => "Year",
            Field::Genre => "Genre",
            Field::TrackNumber => "Track number",
            Field::DiscNumber => "Disc number",
            Field::Comment => "Comment",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TextTags {
    // one value per entry in Field::ALL. an empty value means the tag is missing
    values: [String; Field::ALL.len()],
}

impl TextTags {
    pub fn get(&self, field: Field) -> &str {
        &self.values[field as usize]
    }

    pub fn get_mut(&mut self, field: Field) -> &mut String {
        &mut self.values[field as usize]
    }

    // a file with no tag at all is not an error. it just has nothing filled in yet
    pub fn read(path: &Path) -> Result<Self, id3::Error> {
        match Tag::read_from_path(path) {
            Ok(tag) => Ok(Self::from_tag(&tag)),

            // Older files may only have an ID3v1 tag
            Err(error) if matches!(error.kind, ErrorKind::NoTag) => {
                match v1::Tag::read_from_path(path) {
                    Ok(tag) => Ok(Self::from_tag(&tag.into())),
                    Err(error) if matches!(error.kind, ErrorKind::NoTag) => Ok(Self::default()),
                    Err(error) => Err(error),
                }
            }

            Err(error) => Err(error),
        }
    }

    pub fn from_tag(tag: &Tag) -> Self {
        let mut tags = Self::default();

        for field in Field::ALL {
            *tags.get_mut(field) = read_field(tag, field);
        }

        tags
    }

    // returns a message for the user if a changed value cannot be stored
    pub fn validate(&self, original: &Self) -> Result<(), String> {
        for field in self.changed_fields(original) {
            let value = self.get(field).trim();

            if value.is_empty() {
                continue;
            }

            match field {
                Field::Year if !is_number(value, 4, 4) => {
                    return Err("Year must be four digits, such as 2014".to_string());
                }

                Field::TrackNumber | Field::DiscNumber if !is_position(value) => {
                    return Err(format!(
                        "{} must be a number, or a number and total such as 3/12",
                        field.label()
                    ));
                }

                _ => {}
            }
        }

        Ok(())
    }

    pub fn is_changed(&self, original: &Self) -> bool {
        self.changed_fields(original).next().is_some()
    }

    // writes only the changed fields into the tag. returns whether anything changed
    pub fn apply_changes(&self, original: &Self, tag: &mut Tag) -> bool {
        let mut changed = false;

        for field in self.changed_fields(original) {
            write_field(tag, field, self.get(field).trim());
            changed = true;
        }

        changed
    }

    fn changed_fields<'a>(&'a self, original: &'a Self) -> impl Iterator<Item = Field> + 'a {
        Field::ALL
            .into_iter()
            .filter(|field| self.get(*field).trim() != original.get(*field).trim())
    }
}

fn is_number(value: &str, min_digits: usize, max_digits: usize) -> bool {
    (min_digits..=max_digits).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit())
}

// "3" or "3/12"
fn is_position(value: &str) -> bool {
    match value.split_once('/') {
        Some((number, total)) => is_number(number, 1, 4) && is_number(total, 1, 4),
        None => is_number(value, 1, 4),
    }
}

// the frame for fields that are stored as plain text
fn frame_id(field: Field, version: Version) -> Option<&'static str> {
    match field {
        Field::Title => Some("TIT2"),
        Field::Artist => Some("TPE1"),
        Field::Album => Some("TALB"),
        Field::AlbumArtist => Some("TPE2"),
        // ID3v2.4 replaced the year frame with a recording time
        Field::Year if version == Version::Id3v24 => Some("TDRC"),
        Field::Year => Some("TYER"),
        Field::Genre => Some("TCON"),
        Field::TrackNumber => Some("TRCK"),
        Field::DiscNumber => Some("TPOS"),
        Field::Comment => None,
    }
}

// the id3 library joins multiple values with a null character. ID3v2.4 has real multiple values.
// older versions separate them with "/", which the library also splits, so "AC/DC" needs joining again
fn separator(version: Version) -> &'static str {
    if version == Version::Id3v24 { "; " } else { "/" }
}

fn read_field(tag: &Tag, field: Field) -> String {
    let text = match field {
        // Some programs use the frame from the other ID3 version, so accept either
        Field::Year => ["TDRC", "TYER"]
            .into_iter()
            .filter_map(|id| tag.text_for_frame_id(id))
            .find(|value| !value.trim().is_empty())
            .map(str::to_string),

        // Turns numbered genres such as "(31)" into names
        Field::Genre => Some(tag.genres_parsed().join("\0")),

        Field::Comment => main_comment(tag).map(|comment| comment.text.clone()),

        _ => frame_id(field, tag.version())
            .and_then(|id| tag.text_for_frame_id(id))
            .map(str::to_string),
    };

    text.unwrap_or_default()
        .trim_end_matches('\0')
        .replace('\0', separator(tag.version()))
}

fn write_field(tag: &mut Tag, field: Field, value: &str) {
    let version = tag.version();

    let Some(id) = frame_id(field, version) else {
        write_comment(tag, value);
        return;
    };

    let had_multiple_values = tag
        .text_for_frame_id(id)
        .is_some_and(|text| text.trim_end_matches('\0').contains('\0'));

    // Remove both year frames so that an old value cannot contradict the new one
    if field == Field::Year {
        tag.remove("TDRC");
        tag.remove("TYER");
    }

    tag.remove(id);

    if value.is_empty() {
        return;
    }

    if version == Version::Id3v24 && had_multiple_values {
        let values = value.split(';').map(str::trim).filter(|v| !v.is_empty());
        tag.set_text_values(id, values);
    } else {
        tag.set_text(id, value);
    }
}

// files can hold several comments. the ones with a description belong to other programs,
// such as iTunes volume data, so only the plain comment is shown and edited
fn main_comment(tag: &Tag) -> Option<&Comment> {
    tag.comments().find(|comment| comment.description.is_empty())
}

fn write_comment(tag: &mut Tag, value: &str) {
    let old = main_comment(tag).cloned();

    if let Some(old) = &old {
        tag.remove_comment(Some(""), Some(&old.text));
    }

    if !value.is_empty() {
        tag.add_frame(Comment {
            lang: old.map_or_else(|| "eng".to_string(), |old| old.lang),
            description: String::new(),
            text: value.to_string(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use id3::frame::{Content, ExtendedText, Picture, PictureType, Private};
    use id3::Frame;
    use std::path::PathBuf;

    // stands in for the audio. tag editing must never touch it
    const AUDIO: &[u8] = &[0xFF, 0xFB, 0x90, 0x64, 1, 2, 3, 4, 5, 6, 7, 8];

    struct TestFile(PathBuf);

    impl TestFile {
        fn new(name: &str) -> Self {
            let name = format!("text-tags-{}-{name}.mp3", std::process::id());
            let path = std::env::temp_dir().join(name);
            std::fs::write(&path, AUDIO).unwrap();
            Self(path)
        }

        fn with_tag(name: &str, tag: &Tag) -> Self {
            let file = Self::new(name);
            tag.write_to_path(&file.0, tag.version()).unwrap();
            file
        }

        fn tag(&self) -> Tag {
            Tag::read_from_path(&self.0).unwrap()
        }

        // edit fields the way the app does
        fn edit(&self, changes: &[(Field, &str)]) -> TextTags {
            let saved = TextTags::read(&self.0).unwrap();
            let mut edited = saved.clone();
            for (field, value) in changes {
                *edited.get_mut(*field) = value.to_string();
            }
            edited.validate(&saved).unwrap();

            crate::safe_save::edit_tag(&self.0, |tag| edited.apply_changes(&saved, tag)).unwrap();
            assert!(std::fs::read(&self.0).unwrap().ends_with(AUDIO));

            TextTags::read(&self.0).unwrap()
        }
    }

    impl Drop for TestFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn comment(lang: &str, description: &str, text: &str) -> Comment {
        Comment {
            lang: lang.to_string(),
            description: description.to_string(),
            text: text.to_string(),
        }
    }

    // artwork, DJ data and other frames the editor does not show
    fn full_tag(version: Version) -> Tag {
        let mut tag = Tag::with_version(version);
        tag.set_text("TIT2", "Old title");
        tag.set_text("TPE1", "Old artist");
        tag.set_text("TBPM", "128.00");
        tag.set_text("TKEY", "Am");
        tag.set_text("TCOM", "Composer");
        tag.add_frame(comment("eng", "iTunNORM", " 00000A2C"));
        tag.add_frame(comment("deu", "", "Alt"));
        tag.add_frame(ExtendedText {
            description: "SERATO_PLAYCOUNT".to_string(),
            value: "7".to_string(),
        });
        tag.add_frame(Picture {
            mime_type: "image/png".to_string(),
            picture_type: PictureType::CoverFront,
            description: "cover".to_string(),
            data: (0..=255).cycle().take(5000).collect(),
        });
        tag.add_frame(id3::frame::EncapsulatedObject {
            mime_type: "application/octet-stream".to_string(),
            filename: String::new(),
            description: "Serato Markers2".to_string(),
            data: vec![0, 255, 1, 254, 0, 0],
        });
        // ID3v2.2 has no private frame
        if version != Version::Id3v22 {
            tag.add_frame(Frame::with_content(
                "PRIV",
                Content::Private(Private {
                    owner_identifier: "TRAKTOR4".to_string(),
                    private_data: vec![9, 0, 255, 0],
                }),
            ));
        }
        tag
    }

    fn other_frames(tag: &Tag, edited: &[&str]) -> Vec<(String, Content)> {
        let mut frames: Vec<_> = tag
            .frames()
            .filter(|frame| !edited.contains(&frame.id()))
            .map(|frame| (frame.id().to_string(), frame.content().clone()))
            .collect();
        frames.sort_by_key(|(id, content)| (id.clone(), format!("{content:?}")));
        frames
    }

    const EVERY_FIELD: [(Field, &str); 9] = [
        (Field::Title, "Ünïcode – 日本語"),
        (Field::Artist, "AC/DC"),
        (Field::Album, "Album"),
        (Field::AlbumArtist, "Various"),
        (Field::Year, "1999"),
        (Field::Genre, "Drum & Bass"),
        (Field::TrackNumber, "3/12"),
        (Field::DiscNumber, "1"),
        (Field::Comment, "line one\nline two"),
    ];

    #[test]
    fn every_field_reads_back_in_each_version() {
        for version in [Version::Id3v22, Version::Id3v23, Version::Id3v24] {
            let file = TestFile::with_tag(&format!("every-{version:?}"), &full_tag(version));
            let tags = file.edit(&EVERY_FIELD);

            for (field, value) in EVERY_FIELD {
                assert_eq!(tags.get(field), value, "{field:?} {version:?}");
            }
            assert_eq!(file.tag().version(), version);
        }
    }

    #[test]
    fn other_frames_survive_an_edit() {
        for version in [Version::Id3v22, Version::Id3v23, Version::Id3v24] {
            let file = TestFile::with_tag(&format!("others-{version:?}"), &full_tag(version));
            let before = file.tag();
            file.edit(&[(Field::Title, "New"), (Field::Artist, "New")]);
            let after = file.tag();

            let edited = ["TIT2", "TPE1"];
            assert_eq!(other_frames(&before, &edited), other_frames(&after, &edited));
            assert_eq!(after.pictures().count(), 1);
            assert_eq!(after.frames().count(), before.frames().count());
        }
    }

    #[test]
    fn clearing_a_field_removes_it() {
        let file = TestFile::with_tag("clear", &full_tag(Version::Id3v23));
        let tags = file.edit(&[(Field::Title, "  ")]);
        assert_eq!(tags.get(Field::Title), "");
        assert!(file.tag().get("TIT2").is_none());
    }

    #[test]
    fn comment_edit_keeps_language_and_other_comments() {
        let file = TestFile::with_tag("comment", &full_tag(Version::Id3v23));
        file.edit(&[(Field::Comment, "Neu")]);
        let tag = file.tag();
        let mut comments: Vec<_> = tag.comments().cloned().collect();
        comments.sort_by_key(|comment| comment.description.clone());
        assert_eq!(
            comments,
            [comment("deu", "", "Neu"), comment("eng", "iTunNORM", " 00000A2C")]
        );
    }

    #[test]
    fn year_uses_the_right_frame_and_drops_the_other() {
        for (version, kept, dropped) in [
            (Version::Id3v23, "TYER", "TDRC"),
            (Version::Id3v24, "TDRC", "TYER"),
        ] {
            let mut tag = Tag::with_version(version);
            tag.set_text(dropped, "1980");
            let file = TestFile::with_tag(&format!("year-{version:?}"), &tag);
            assert_eq!(TextTags::read(&file.0).unwrap().get(Field::Year), "1980");

            file.edit(&[(Field::Year, "2001")]);
            assert_eq!(file.tag().text_for_frame_id(kept), Some("2001"));
            assert!(file.tag().get(dropped).is_none());
        }
    }

    #[test]
    fn multiple_artists_stay_separate_in_v24() {
        let mut tag = Tag::with_version(Version::Id3v24);
        tag.set_text_values("TPE1", ["A", "B"]);
        let file = TestFile::with_tag("multi", &tag);
        assert_eq!(TextTags::read(&file.0).unwrap().get(Field::Artist), "A; B");

        file.edit(&[(Field::Artist, "A; C")]);
        assert_eq!(file.tag().text_for_frame_id("TPE1"), Some("A\0C"));
    }

    #[test]
    fn numbered_genre_is_shown_by_name_and_not_rewritten() {
        let mut tag = Tag::with_version(Version::Id3v23);
        tag.set_text("TCON", "(31)");
        let file = TestFile::with_tag("genre", &tag);
        assert_eq!(TextTags::read(&file.0).unwrap().get(Field::Genre), "Trance");

        file.edit(&[(Field::Title, "New")]);
        assert_eq!(file.tag().text_for_frame_id("TCON"), Some("(31)"));
    }

    #[test]
    fn id3v1_only_file_is_read() {
        let file = TestFile::new("v1");
        let mut bytes = AUDIO.to_vec();
        let mut v1 = vec![0u8; 128];
        v1[..3].copy_from_slice(b"TAG");
        v1[3..9].copy_from_slice(b"Old v1");
        bytes.extend(v1);
        std::fs::write(&file.0, bytes).unwrap();
        assert_eq!(TextTags::read(&file.0).unwrap().get(Field::Title), "Old v1");
    }

    #[test]
    fn id3v1_fields_survive_an_edit() {
        let file = TestFile::new("v1-edit");
        let mut bytes = AUDIO.to_vec();
        let mut v1 = vec![0u8; 128];
        v1[..3].copy_from_slice(b"TAG");
        v1[3..9].copy_from_slice(b"Old v1");
        bytes.extend(v1);
        std::fs::write(&file.0, bytes).unwrap();

        let saved = TextTags::read(&file.0).unwrap();
        let mut edited = saved.clone();
        *edited.get_mut(Field::Artist) = "New".to_string();
        crate::safe_save::edit_tag(&file.0, |tag| edited.apply_changes(&saved, tag)).unwrap();

        let tags = TextTags::read(&file.0).unwrap();
        assert_eq!(tags.get(Field::Title), "Old v1");
        assert_eq!(tags.get(Field::Artist), "New");
    }

    #[test]
    fn file_without_tags_reads_as_empty() {
        let file = TestFile::new("none");
        assert_eq!(TextTags::read(&file.0).unwrap(), TextTags::default());
    }

    #[test]
    fn bad_numbers_are_rejected_only_when_changed() {
        let original = TextTags::default();
        for (field, value) in [
            (Field::Year, "99"),
            (Field::Year, "abcd"),
            (Field::TrackNumber, "x"),
            (Field::TrackNumber, "3/"),
            (Field::DiscNumber, "1/2/3"),
        ] {
            let mut edited = original.clone();
            *edited.get_mut(field) = value.to_string();
            assert!(edited.validate(&original).is_err(), "{field:?} {value}");
            assert!(edited.validate(&edited.clone()).is_ok());
        }
    }
}
