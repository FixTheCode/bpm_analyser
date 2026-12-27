# BPM Analyser architecture

BPM Analyser is one desktop program that works entirely on your computer. Three diagrams describe it, from the outside in:

1. [Context](#1-context): the app and everything it works with.
2. [Components](#2-components): the source files and how they depend on each other.
3. [Analysing a dropped MP3](#3-analysing-a-dropped-mp3): the most important flow, step by step.

The first two follow the [C4 model](https://c4model.com), which draws software at increasing levels of zoom. The third is a UML sequence diagram. All three describe version 1.0.0.

## 1. Context

The app needs only MP3s. It has no network code, and it keeps no settings or database of its own.

```mermaid
flowchart TB
    you(["<b>You</b>"])
    app["<b>BPM Analyser</b><br/>Finds BPM and key, edits tags and cover art"]

    music[("<b>Your MP3s</b><br/>Sound, tags and cover art")]
    images[("<b>Image files</b><br/>JPEG, PNG and others")]

    you -->|"Drops files and folders,<br/>edits tags"| app
    app -->|"Reads the sound and tags,<br/>saves changed tags"| music
    app -->|"Reads new<br/>cover art"| images

    classDef person fill:#08427b,stroke:#052e56,color:#ffffff
    classDef ours fill:#1168bd,stroke:#0b4884,color:#ffffff
    classDef outside fill:#666666,stroke:#444444,color:#ffffff
    class you person
    class app ours
    class music,images outside
```

- **The app does change your MP3s.** It saves a missing BPM or key as soon as the analysis finishes. It saves other edits only when you select **Save**.
- **It never edits an MP3 in place.** It writes a temporary copy in the same folder, checks the copy, then swaps it in.
- **The sound is copied unchanged.** Only the tags differ between the old and the new file.

## 2. Components

`main.rs` uses the other four source files, and none of those four uses another. An arrow means "uses". The grey box is a library that somebody else wrote.

```mermaid
flowchart TB
    subgraph window["Window and analysis"]
        main["<b>main.rs</b><br/>App state, file list, tag editor, analysis"]
    end

    subgraph find["Finding music"]
        folders["<b>folders.rs</b><br/>Finds MP3s in a folder"]
    end

    subgraph tags["Tags and saving"]
        text_tags["<b>text_tags.rs</b><br/>Reads, checks and changes text tags"]
        artwork["<b>artwork.rs</b><br/>Prepares and replaces cover art"]
        safe_save["<b>safe_save.rs</b><br/>Saves through a checked copy"]
    end

    bpm_key["<b>bpm-key</b><br/>Works out BPM and key"]

    main --> folders
    main --> text_tags
    main --> artwork
    main --> safe_save
    main --> bpm_key

    classDef file fill:#1168bd,stroke:#0b4884,color:#ffffff
    classDef outside fill:#666666,stroke:#444444,color:#ffffff
    class main,folders,text_tags,artwork,safe_save file
    class bpm_key outside
```

This table lists every link:

| File | Uses | Reaches outside the app |
|---|---|---|
| `main.rs` | `folders.rs`, `text_tags.rs`, `artwork.rs`, `safe_save.rs`, and the `bpm-key` library | MP3s (reads only), file picker |
| `folders.rs` | | Dropped folders |
| `text_tags.rs` | | MP3s (reads only) |
| `artwork.rs` | | MP3s (reads only), image files |
| `safe_save.rs` | | MP3s (reads and writes) |

- **Only `safe_save.rs` writes to disk.** `text_tags.rs` and `artwork.rs` change a tag in memory. `main.rs` passes those changes to `edit_tag` in `safe_save.rs`, which saves them.
- **`main.rs` does more than draw the window.** It also checks that a file is an MP3, reads the BPM and key tags, and runs the analysis.
- **The tests add links that the diagram leaves out.** The tests in `artwork.rs` and `text_tags.rs` use `safe_save.rs`. `safe_save_tests.rs` holds the tests of `safe_save.rs`, and uses `artwork.rs`.

## 3. Analysing a dropped MP3

The window never waits for the analysis. Up to four background workers analyse one MP3 each, and send messages back to the window.

```mermaid
sequenceDiagram
    actor You
    participant W as Window<br/>main.rs
    participant B as Background worker<br/>main.rs
    participant K as Analysis library<br/>bpm-key
    participant S as Safe save<br/>safe_save.rs
    participant F as Your MP3<br/>and its folder

    Note over You,F: Add the file
    You->>W: Drop an MP3
    W->>F: Check that it is an MP3, read its tags
    F-->>W: BPM, key and text tags
    W->>You: Show it in the list

    opt BPM or key is missing
        Note over You,F: Analyse the sound
        W->>B: Join the queue
        B-->>W: Started
        W->>You: Status "Calculating..."
        B->>K: analyze_file
        K->>F: Read the sound
        K-->>B: Tempo and key

        Note over You,F: Save the result
        B->>B: Stop if the list was cleared
        B->>S: edit_tag
        S->>S: Wait for any other save to finish
        S->>F: Read the current tag
        S->>B: Which values change?
        B-->>S: Only those still missing
        S->>F: Write a temporary copy with the new tag
        S->>F: Read the copy back and compare it
        S->>F: Check that no other program changed the MP3
        S->>F: Swap the copy in for the MP3
        S-->>B: Saved
        B-->>W: Finished
        W->>You: Show BPM, key and "Complete"
    end
```

- **A failed step leaves the MP3 as it was.** The app deletes the temporary copy, marks the file **Failed** and shows the reason. If the app is killed during a save, the copy stays behind. A later save in that folder removes it once it is over an hour old.
- **Nothing is written if nothing is missing.** The worker checks the tag again just before the save, so it never replaces a BPM or key that appeared in the meantime.
- **A dropped folder takes a different first step.** A background thread searches it with `folders.rs` and checks each MP3, then the window adds each one to the list. The rest is the same.
- **The window checks single files itself.** Adding many at once can freeze it briefly. Folders are checked in the background.
- **Left out of the diagram:** the analysis finding only one of the two values, clearing the list, and closing the window. The window stays open until saves that have started are finished.
- **Save in the tag editor uses the same `edit_tag`.** It runs on its own thread, so it doesn't wait behind queued analysis.
