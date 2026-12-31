# BPM Analyser

A desktop app that finds the tempo (BPM) and musical key of your MP3s and saves them in the files' tags. You can also edit the other tags and replace the cover art. It is written in Rust with [egui](https://github.com/emilk/egui).

![BPM Analyser showing a list of MP3s with their BPM and key, and the tag editor with cover art below](docs/screenshot.png)

## Features

- Works out BPM and key for up to four MP3s at once.
- Adds every MP3 in a folder you drop on the window, including those in its subfolders.
- Fills in only what is missing. It never replaces a BPM or key that is already in the file.
- Edits title, artist, album, album artist, year, genre, track number, disc number and comment.
- Shows the cover art, and replaces it with an image you drop on the window.
- Puts the same cover art, album, year, artist, genre or comment in every file in the list, after you confirm.
- Empties the list with one button, without touching the MP3s.
- Saves through a checked copy, so an interrupted save leaves the original MP3 intact.

**BPM and key are saved automatically.** If either is missing, the app writes it to the MP3 as soon as the analysis finishes. Other edits are written only when you select **Save**, or confirm a change in **Advanced**.

## Build and run

You need [Rust](https://www.rust-lang.org/tools/install) 1.92 or later.

On Windows, Rust also needs the Visual Studio C++ Build Tools. On macOS, it needs the Xcode command line tools: `xcode-select --install`.

On Debian or Ubuntu, install these packages first:

```sh
sudo apt install build-essential pkg-config libxkbcommon-x11-0 zenity
```

`zenity` provides the file dialog on systems that don't already have one.

Then run this in the folder that holds `Cargo.toml`:

```sh
cargo run --release
```

The finished program is `target/release/bpm-analyser`, or `target\release\bpm-analyser.exe` on Windows.

### Make a Mac app

`cargo run` starts the app from Terminal. To make an app that you can open from Finder, run this on a Mac:

```sh
bash build-mac.sh
```

It creates `target/release/BPM Analyser.app`, which you can drag into Applications. After a code change, run the script again and replace that copy.

The app is not approved by Apple, so macOS warns about it or blocks it if you send it to someone else.

### Supported systems

| System | Status |
|---|---|
| Linux | Builds and runs, tested on Ubuntu |
| Windows | The code compiles, but running it is not confirmed |
| macOS | Builds and runs. The Mac app made by `build-mac.sh` is not confirmed |

## Use

Dropping a folder starts the analysis of every MP3 in it that has no BPM or key, and saves the results in those files. Select **Clear** to stop.

1. Select **Open files...** and choose your MP3s, or drop MP3s or folders onto the window. The result of a folder search is shown beside the buttons.
2. Wait for the status of each file to change to **Complete**. Files that already have a BPM and key are complete at once.
3. Select a file in the list to edit its tags.
4. To change the cover art, drop an image anywhere on the window. It applies to the selected file.
5. Select **Save**, or **Undo edits** to go back to what is in the file.
6. Select **Clear** to empty the window and start again. Your MP3s are not deleted. Files that are still being analysed are left without the missing BPM or key, and the app asks first if you have unsaved edits.

### Change every file at once

1. Select the file whose values you want to start from, then select **Advanced**. It is available when files are listed and no save or folder search is running.
2. Tick the items to change: artwork, album, year, artist, genre or comment. Typing a value ticks its box. Items without a tick stay as they are in each file.
3. For new artwork, select **Choose image...** or drop an image on the window.
4. Select **Apply to ... files...**. The next page lists the new values and asks you to confirm.
5. Select **Change all ... files**. **Stop** ends the change early, but files that are already changed stay changed.

![The Advanced window with artwork, album, year and genre ticked](docs/advanced.png)

- **This can't be undone.** The old values are not kept anywhere.
- **A ticked item with an empty box is removed from every file.** The confirmation page shows this in red. Artwork can't be removed.
- **Artwork that comes from the selected file is copied exactly** if it is a JPEG or PNG. Other formats, and images you choose or drop, become an 800 x 800 JPEG.
- **Unsaved edits of the ticked items are replaced.** Unsaved edits of other items are kept.
- If a file can't be changed, the app says why and carries on with the rest.

A star beside a file name marks edits that are not saved yet. The app asks before it closes with unsaved edits.

**Failed** means that the analysis or its save did not work, or that no BPM or no key was found. A message at the top of the window gives the reason if there was an error.

## What it writes

| Item | How it is stored |
|---|---|
| BPM | A whole number, such as `120` |
| Key | The short form, such as `C`, `Am` or `F#m` |
| Cover art | An 800 x 800 JPEG at quality 85 |

- Existing BPMs with decimals, such as `120.18`, are shown rounded but stay unchanged in the file.
- Existing keys in a long form, such as `A minor`, also stay unchanged.
- Cover images that aren't square are cropped around the centre. Smaller images are enlarged.
- Cover images can be JPEG, PNG, WebP, GIF, BMP or TIFF.
- Files keep the tag version they already have. Files without an ID3v2 tag get ID3v2.3, which older players can read.

## How saving protects your files

The app never edits an MP3 in place. It writes a temporary copy in the same folder, checks the copy, then swaps it in for the original.

It copies the tags you didn't change byte for byte, including data from Serato, Traktor and Mixed In Key. If it can't read a tag safely, it reports an error and leaves the file alone.

The tests use generated MP3s with imitation DJ data, not files from real DJ software. Keep a backup of your music before you use the app on a whole collection.

## Known limits

- Only MP3 files can be opened.
- BPM and key can't be edited by hand or calculated again once they are in the file.
- Single files can't be removed from the list. **Clear** removes all of them.
- iPhone HEIC photos and AVIF images can't be used as cover art.
- Dropping files onto the window doesn't work on Linux under Wayland. Use **Open files...** for MP3s. Folders can't be added there. Cover art can only be changed there for every file, with **Choose image...** in **Advanced**.
- Adding many single files at once can freeze the window briefly while they are checked. Dropped folders are checked in the background.
- Links and shortcuts to other folders are not followed when a dropped folder is searched.

## Code

| File | Purpose |
|---|---|
| `src/main.rs` | The window, the file list, and the BPM and key analysis |
| `src/advanced.rs` | The Advanced window, which changes every file in the list |
| `src/folders.rs` | Finds the MP3s in a dropped folder |
| `src/text_tags.rs` | Reads, checks and changes the text tags |
| `src/artwork.rs` | Prepares and replaces the cover art |
| `src/safe_save.rs` | Saves tags without risking the MP3 |
| `src/safe_save_tests.rs` | Tests for saving |
| `assets/bpm-analyser.png` | The window icon, which the build needs |
| `assets/bpm-analyser.icns` | The icon of the Mac app |
| `assets/bpm-analyser.ico` | The icon of the Windows program |
| `build.rs` | Puts the icon in the Windows program |
| `build-mac.sh` | Builds the Mac app |

The analysis itself comes from the [bpm-key](https://crates.io/crates/bpm-key) library.

Run the tests with:

```sh
cargo test
```

The tests cover tags, cover art, saving, key names, folder searches, clearing the list and changing every file. They don't cover the window or the accuracy of the BPM and key.
