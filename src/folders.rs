//! Finds the mp3 files in a dropped folder and in all the folders inside it.

use std::fs;
use std::path::{Path, PathBuf};

pub enum Found {
    Mp3(PathBuf),
    /// A folder, or an entry in one, that could not be read.
    Unreadable,
}

/// Calls `visit` for each mp3, in name order with the files of a folder before its subfolders.
/// Stops early when `visit` returns false.
///
/// Links to files are followed. Links to folders are not, because they can lead back to a folder
/// that contains them, and the walk would never end.
pub fn walk(folder: &Path, mut visit: impl FnMut(Found) -> bool) {
    let mut waiting = vec![folder.to_path_buf()];

    while let Some(folder) = waiting.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            if !visit(Found::Unreadable) {
                return;
            }
            continue;
        };

        let mut files = Vec::new();
        let mut subfolders = Vec::new();

        for entry in entries {
            let Ok((path, kind)) = entry.and_then(|entry| Ok((entry.path(), entry.file_type()?)))
            else {
                if !visit(Found::Unreadable) {
                    return;
                }
                continue;
            };

            if kind.is_dir() {
                subfolders.push(path);
            } else if is_mp3_name(&path) && (kind.is_file() || path.is_file()) {
                files.push(path);
            }
        }

        files.sort_by_cached_key(|path| sort_name(path));
        for path in files {
            if !visit(Found::Mp3(path)) {
                return;
            }
        }

        // the last one is taken first, so put them in reverse
        subfolders.sort_by_cached_key(|path| std::cmp::Reverse(sort_name(path)));
        waiting.extend(subfolders);
    }
}

fn is_mp3_name(path: &Path) -> bool {
    // macOS keeps extra data in files such as "._song.mp3" on USB sticks and network drives.
    // they hold no audio
    let is_mac_data = path
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with("._"));

    !is_mac_data
        && path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("mp3"))
}

fn sort_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    // a folder of its own for each test, removed when the test ends
    struct TestFolder(PathBuf);

    impl TestFolder {
        fn new(name: &str) -> Self {
            let folder = std::env::temp_dir().join(format!(
                "bpm-analyser-folders-{}-{name}",
                std::process::id()
            ));
            fs::create_dir_all(&folder).unwrap();
            Self(folder)
        }

        fn add(&self, name: &str) {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"").unwrap();
        }

        // paths inside the folder, with / on every system
        fn found(&self) -> Vec<String> {
            let mut names = Vec::new();
            walk(&self.0, |found| {
                let Found::Mp3(path) = found else {
                    panic!("something could not be read");
                };
                let path = path.strip_prefix(&self.0).unwrap();
                names.push(path.to_string_lossy().replace('\\', "/"));
                true
            });
            names
        }
    }

    impl Drop for TestFolder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn finds_mp3s_at_every_depth_in_name_order() {
        let folder = TestFolder::new("depth");
        for name in [
            "b/2.mp3",
            "b/1.MP3",
            "A/disc 1/deep/er/song.Mp3",
            "A/z.mp3",
            "loose.mp3",
            ".5 The Gray Chapter/01.mp3",
        ] {
            folder.add(name);
        }
        fs::create_dir(folder.0.join("empty")).unwrap();

        assert_eq!(
            folder.found(),
            [
                "loose.mp3",
                ".5 The Gray Chapter/01.mp3",
                "A/z.mp3",
                "A/disc 1/deep/er/song.Mp3",
                "b/1.MP3",
                "b/2.mp3",
            ]
        );
    }

    #[test]
    fn ignores_everything_else() {
        let folder = TestFolder::new("others");
        for name in ["cover.jpg", "song.lrc", "song.flac", "mp3", "song.mp3.part", "._song.mp3"] {
            folder.add(name);
        }
        // a folder can be named like an mp3
        folder.add("album.mp3/real.mp3");

        assert_eq!(folder.found(), ["album.mp3/real.mp3"]);
    }

    #[test]
    fn stops_when_asked() {
        let folder = TestFolder::new("stops");
        for name in ["1.mp3", "2.mp3", "a/3.mp3"] {
            folder.add(name);
        }

        let mut count = 0;
        walk(&folder.0, |_| {
            count += 1;
            count < 2
        });
        assert_eq!(count, 2);
    }

    #[test]
    fn reports_a_folder_that_is_gone() {
        let folder = TestFolder::new("gone");
        let mut unreadable = 0;
        walk(&folder.0.join("missing"), |found| {
            assert!(matches!(found, Found::Unreadable));
            unreadable += 1;
            true
        });
        assert_eq!(unreadable, 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_back_to_the_folder_does_not_loop() {
        use std::os::unix::fs::symlink;

        let folder = TestFolder::new("links");
        folder.add("a/song.mp3");
        symlink(&folder.0, folder.0.join("a/loop")).unwrap();
        symlink(folder.0.join("a/song.mp3"), folder.0.join("linked.mp3")).unwrap();
        symlink(folder.0.join("nowhere"), folder.0.join("broken.mp3")).unwrap();

        assert_eq!(folder.found(), ["linked.mp3", "a/song.mp3"]);
    }
}
