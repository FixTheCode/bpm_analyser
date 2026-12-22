// These tests generate their own mp3s in the system's temporary folder. They need no other tools
// and never touch real music.

use super::*;
use id3::frame::{EncapsulatedObject, ExtendedText, Picture, PictureType, Private};
use std::process::{Command, Stdio};

struct TestFolder(PathBuf);

impl TestFolder {
    fn new(name: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("safe-save-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    fn file_names(&self) -> Vec<String> {
        fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }
}

impl Drop for TestFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// silent MPEG-1 Layer III frames, 128 kbps at 44.1 kHz
fn audio(frame_count: usize) -> Vec<u8> {
    let mut frame = vec![0; 417];
    frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x00]);
    frame.repeat(frame_count)
}

fn dj_tag(version: Version) -> Tag {
    let mut tag = Tag::with_version(version);
    tag.set_title("Title");
    tag.set_artist("Artist");
    tag.add_frame(Picture {
        mime_type: "image/png".to_string(),
        picture_type: PictureType::CoverFront,
        description: "cover".to_string(),
        data: (0..=255).cycle().take(50_000).collect(),
    });
    for name in ["Serato Markers2", "Serato BeatGrid"] {
        tag.add_frame(EncapsulatedObject {
            mime_type: "application/octet-stream".to_string(),
            filename: String::new(),
            description: name.to_string(),
            data: vec![1, 1, 0xff, 0, 0xff, 0xfb, 0],
        });
    }
    tag.add_frame(ExtendedText {
        description: "EnergyLevel".to_string(),
        value: "7".to_string(),
    });
    if version != Version::Id3v22 {
        tag.add_frame(Private {
            owner_identifier: "TRAKTOR4".to_string(),
            private_data: vec![0xff, 0, 0xfe, 9],
        });
    }
    tag
}

fn mp3(tag: &Tag, unsynchronisation: bool, frame_count: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    Encoder::new()
        .version(tag.version())
        .unsynchronisation(unsynchronisation)
        .encode(tag, &mut bytes)
        .unwrap();
    bytes.extend(audio(frame_count));
    bytes
}

// a tag built by hand, for frames that the id3 crate would not write
fn raw_mp3(version: u8, flags: u8, frames: &[u8]) -> Vec<u8> {
    let mut bytes = vec![b'I', b'D', b'3', version, 0, flags];
    bytes.extend(encode_syncsafe(frames.len() as u32));
    bytes.extend(frames);
    bytes.extend(audio(20));
    bytes
}

fn v23_frame(id: &str, flags: [u8; 2], content: &[u8]) -> Vec<u8> {
    let mut frame = id.as_bytes().to_vec();
    frame.extend((content.len() as u32).to_be_bytes());
    frame.extend(flags);
    frame.extend(content);
    frame
}

fn set_bpm(tag: &mut Tag) -> bool {
    tag.set_text("TBPM", "128.00");
    true
}

fn audio_of(path: &Path) -> Vec<u8> {
    let start = RawTag::read(path).unwrap().audio_start as usize;
    fs::read(path).unwrap()[start..].to_vec()
}

fn assert_unchanged(folder: &TestFolder, path: &Path, before: &[u8]) {
    assert!(fs::read(path).unwrap() == before, "the original changed");
    assert_eq!(folder.file_names().len(), 1, "a temporary copy was left");
}

#[test]
fn save_keeps_audio_artwork_and_dj_data() {
    for version in [Version::Id3v22, Version::Id3v23, Version::Id3v24] {
        for unsynchronisation in [false, true] {
            let folder = TestFolder::new(&format!("keeps-{version}-{unsynchronisation}"));
            let path = folder.write("song.mp3", &mp3(&dj_tag(version), unsynchronisation, 20));
            let before = RawTag::read(&path).unwrap().frames;

            edit_tag(&path, set_bpm).unwrap();

            let mut after = RawTag::read(&path).unwrap().frames;
            let bpm = after.pop().unwrap();
            assert_eq!(bpm.0, "TBPM");
            assert_eq!(after, before);
            assert_eq!(audio_of(&path), audio(20));

            let tag = Tag::read_from_path(&path).unwrap();
            assert_eq!(tag.version(), version);
            assert_eq!(tag.text_for_frame_id("TBPM"), Some("128.00"));
            assert_eq!(tag.pictures().count(), 1);
            assert_eq!(folder.file_names(), ["song.mp3"]);
        }
    }
}

#[test]
fn save_keeps_frames_that_the_id3_crate_would_alter() {
    let frames = [
        // a second artist after a zero byte
        v23_frame("TPE2", [0, 0], b"\0One\0Two"),
        // two frames with the same identity
        v23_frame("TXXX", [0, 0], b"\0Same\0first"),
        v23_frame("TXXX", [0, 0], b"\0Same\0second"),
        // flags that ask for special treatment
        v23_frame("PRIV", [0x40, 0], b"owner\0data"),
        v23_frame("XYZW", [0, 0], b"unknown"),
    ]
    .concat();
    let folder = TestFolder::new("verbatim");
    let path = folder.write("song.mp3", &raw_mp3(3, 0, &frames));

    edit_tag(&path, set_bpm).unwrap();

    let saved = fs::read(&path).unwrap();
    assert_eq!(&saved[HEADER_LEN..HEADER_LEN + frames.len()], frames);
}

#[test]
fn save_replaces_an_edited_frame() {
    let folder = TestFolder::new("replace");
    let path = folder.write("song.mp3", &mp3(&dj_tag(Version::Id3v23), false, 20));

    edit_tag(&path, |tag| {
        tag.set_artist("AC/DC");
        tag.remove("TIT2");
        true
    })
    .unwrap();

    let raw = RawTag::read(&path).unwrap();
    assert_eq!(raw.frames.iter().filter(|(id, _)| id == "TPE1").count(), 1);
    assert!(raw.frames.iter().all(|(id, _)| id != "TIT2"));
}

#[test]
fn edit_that_would_drop_a_hidden_value_is_refused() {
    for (name, content, refused) in [
        ("latin", &b"\0A\0B"[..], true),
        ("utf16", b"\x01\xff\xfeA\0\0\0\xff\xfeB\0", true),
        ("terminated", b"\0A\0", false),
        ("utf16-terminated", b"\x01\xff\xfeA\0\0\0", false),
    ] {
        let folder = TestFolder::new(name);
        let before = raw_mp3(3, 0, &v23_frame("TPE1", [0, 0], content));
        let path = folder.write("song.mp3", &before);

        let result = edit_tag(&path, |tag| {
            tag.set_artist("New");
            true
        });

        assert_eq!(result.is_err(), refused, "{name}");
        if refused {
            assert_unchanged(&folder, &path, &before);
        }
    }
}

#[test]
fn save_without_id3v2_starts_from_id3v1() {
    let mut v1 = vec![0; 128];
    v1[..3].copy_from_slice(b"TAG");
    v1[3..12].copy_from_slice(b"Old title");
    v1[127] = 255;
    let mut bytes = audio(20);
    bytes.extend(&v1);
    let folder = TestFolder::new("id3v1");
    let path = folder.write("song.mp3", &bytes);

    edit_tag(&path, |tag| {
        assert_eq!(tag.version(), Version::Id3v23);
        set_bpm(tag)
    })
    .unwrap();

    let tag = Tag::read_from_path(&path).unwrap();
    assert_eq!(tag.version(), Version::Id3v23);
    assert_eq!(tag.title(), Some("Old title"));
    assert_eq!(audio_of(&path), bytes);
}

#[test]
fn edit_that_changes_nothing_does_not_write() {
    let folder = TestFolder::new("no-change");
    let before = mp3(&dj_tag(Version::Id3v24), false, 20);
    let path = folder.write("song.mp3", &before);
    edit_tag(&path, |_| false).unwrap();
    assert_unchanged(&folder, &path, &before);
}

#[test]
fn unreadable_tags_are_refused() {
    let truncated = {
        let mut bytes = b"ID3\x03\0\0".to_vec();
        bytes.extend(encode_syncsafe(1_000_000));
        bytes.extend(audio(20));
        bytes
    };
    let mut damaged = v23_frame("TIT2", [0, 0], b"\0Title");
    damaged[7] = 200;
    let cases = [
        ("truncated", truncated),
        ("damaged", raw_mp3(3, 0, &damaged)),
        ("extended", raw_mp3(3, EXTENDED_HEADER, &[0; 20])),
        (
            "encrypted",
            raw_mp3(3, 0, &v23_frame("TIT2", [0, 0x40], b"\0Title")),
        ),
    ];
    for (name, before) in cases {
        let folder = TestFolder::new(name);
        let path = folder.write("song.mp3", &before);
        assert!(edit_tag(&path, set_bpm).is_err(), "{name}");
        assert_unchanged(&folder, &path, &before);
    }
}

#[test]
fn change_by_another_program_is_not_overwritten() {
    let folder = TestFolder::new("conflict");
    let path = folder.write("song.mp3", &mp3(&dj_tag(Version::Id3v23), false, 20));
    let other = mp3(&dj_tag(Version::Id3v23), false, 21);

    let result = edit_tag(&path, |tag| {
        fs::write(&path, &other).unwrap();
        set_bpm(tag)
    });

    assert!(result.is_err());
    assert_unchanged(&folder, &path, &other);
}

#[test]
fn write_protected_file_is_refused() {
    let folder = TestFolder::new("read-only");
    let before = mp3(&dj_tag(Version::Id3v23), false, 20);
    let path = folder.write("song.mp3", &before);
    let writable = fs::metadata(&path).unwrap().permissions();
    let mut read_only = writable.clone();
    read_only.set_readonly(true);
    fs::set_permissions(&path, read_only).unwrap();

    // an administrator may write to protected files on some systems
    let may_write = OpenOptions::new().write(true).open(&path).is_ok();
    let result = edit_tag(&path, set_bpm);
    if !may_write {
        assert!(result.is_err());
        assert_unchanged(&folder, &path, &before);
    }
    fs::set_permissions(&path, writable).unwrap();
}

#[test]
fn check_rejects_a_bad_copy() {
    let folder = TestFolder::new("check");
    let path = folder.write("song.mp3", &mp3(&dj_tag(Version::Id3v23), false, 20));
    let raw = RawTag::read(&path).unwrap();
    let original = Tag::read_from_path(&path).unwrap();
    let mut edited = original.clone();
    set_bpm(&mut edited);
    let new_tag = build_tag(&raw, &original, &edited).unwrap();
    let good = [new_tag.clone(), audio(20)].concat();

    let check = |bytes: &[u8]| {
        let copy = folder.write("copy", bytes);
        check_copy(&copy, &path, &raw, &new_tag, &original, &edited).is_ok()
    };
    assert!(check(&good));
    assert!(!check(&good[..good.len() - 1]));
    assert!(!check(&[&good[..], &[0]].concat()));
    for position in [20, good.len() - 10] {
        let mut bad = good.clone();
        bad[position] ^= 1;
        assert!(!check(&bad));
    }
}

#[test]
fn close_waits_for_pending_saves() {
    let pending = Arc::new(PendingSaves::default());
    let guard = pending.begin().unwrap();
    assert_eq!(pending.close(), 1);
    assert!(pending.begin().is_none());

    let finished = Arc::new(AtomicBool::new(false));
    let worker = std::thread::spawn({
        let finished = Arc::clone(&finished);
        move || {
            std::thread::sleep(Duration::from_millis(200));
            finished.store(true, Ordering::SeqCst);
            drop(guard);
        }
    });
    pending.close_and_wait();
    assert!(finished.load(Ordering::SeqCst));
    worker.join().unwrap();
}

// run as a separate process by killed_save_leaves_a_complete_file
#[test]
#[ignore = "helper process"]
fn save_repeatedly() {
    let Some(path) = std::env::var_os("SAFE_SAVE_TEST_FILE") else {
        return;
    };
    for bpm in 0.. {
        edit_tag(Path::new(&path), |tag| {
            tag.set_text("TBPM", format!("{}", 100 + bpm % 100));
            true
        })
        .unwrap();
    }
}

#[test]
fn killed_save_leaves_a_complete_file() {
    let folder = TestFolder::new("killed");
    // about 8 MB, so that a kill often lands in the middle of a write
    let path = folder.write("song.mp3", &mp3(&dj_tag(Version::Id3v23), false, 20_000));
    let dj_frames = RawTag::read(&path).unwrap().frames;
    let expected_audio = audio(20_000);

    let mut kills_during_a_save = 0;
    for round in 0..40 {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["save_repeatedly", "--ignored"])
            .env("SAFE_SAVE_TEST_FILE", &path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(60 + round * 7));
        assert!(
            child.try_wait().unwrap().is_none(),
            "the helper stopped early"
        );
        child.kill().unwrap();
        child.wait().unwrap();

        let mut frames = RawTag::read(&path).unwrap().frames;
        frames.retain(|(id, _)| id != "TBPM");
        assert!(frames == dj_frames, "tags changed in round {round}");
        assert!(
            audio_of(&path) == expected_audio,
            "audio changed in round {round}"
        );

        for name in folder.file_names() {
            if name != "song.mp3" {
                kills_during_a_save += 1;
                fs::remove_file(folder.0.join(name)).unwrap();
            }
        }
    }
    assert!(kills_during_a_save > 0, "no kill landed during a save");
    println!("{kills_during_a_save} of 40 kills landed during a save");
}

#[test]
fn only_old_temporary_copies_are_removed() {
    let folder = TestFolder::new("stale");
    let old = folder.write(".bpm-analyser-1-1.tmp", b"old");
    folder.write(".bpm-analyser-2-2.tmp", b"new");
    folder.write("other.tmp", b"not ours");
    File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(SystemTime::now() - STALE_TEMP_AGE * 2)
        .unwrap();

    remove_stale_temps(&folder.0);

    let mut names = folder.file_names();
    names.sort();
    assert_eq!(names, [".bpm-analyser-2-2.tmp", "other.tmp"]);
}

// the id3 crate reads one picture of each type, so it never sees the first back cover here
#[test]
fn new_front_cover_keeps_pictures_that_the_id3_crate_hides() {
    let folder = TestFolder::new("hidden-pictures");
    let apic = |kind: u8, name: &str| {
        let content = [b"\0image/png\0", &[kind][..], name.as_bytes(), b"\0", name.as_bytes()];
        v23_frame("APIC", [0, 0], &content.concat())
    };
    let backs = [apic(4, "back one"), apic(4, "back two")].concat();
    let path = folder.write("a.mp3", &raw_mp3(3, 0, &[apic(3, "front"), backs.clone()].concat()));

    edit_tag(&path, |tag| {
        crate::artwork::replace_cover(tag, b"new front");
        true
    })
    .unwrap();

    let saved = fs::read(&path).unwrap();
    assert!(saved.windows(backs.len()).any(|bytes| bytes == backs));
    assert!(saved.windows(9).any(|bytes| bytes == b"new front"));
}
