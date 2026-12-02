# Handwritten File Loader

Windows 10/11 app (Rust + egui) that loads Scribe chip files one card or drive at a time:
`.bin` files onto **SD cards** (old machines) or `.saf` files onto **USB drives** (new machines).

## Using it

1. Pick **SD CARD** (`.bin` files only) or **USB DRIVE** (`.saf` files only). The choice is remembered.
2. Pick **LETTERS**, **ENVELOPES** or **OTHER** (names, signatures, greetings…). A batch holds only one of them.
3. Type file numbers, e.g. `2345, 2347` or `2345-2350`, **or part of a file name**, e.g. `Ashley Buck T1`.
   Name search matches whole words for anything with a digit (`T1` won't find `T10`) and the start of other words
   (`ash` finds `Ashley`). The record range at the end of the name is ignored.
4. Check the list. If a number exists in two series (e.g. Nurture and Bulk Nurture), click which one.
   Each file is one SD card or USB drive. Untick any you don't want.
5. Press **Load N files → N SD cards**, then follow the prompts:
   insert card → **Load card** → the new file is copied and verified → the old file is deleted →
   label it (e.g. `2350 - 1 of 4`) → pull it out (no need to eject) → insert the next card → repeat.

## Safety checks

- Writes only to *removable* drives that have a card in them, never to C:, G: or fixed disks.
- Refuses to continue if more than one card is inserted.
- Only the batch's file type is touched: `.bin` on SD cards, `.saf` on USB drives. Other files are kept, and so is any
  file with "setup" in its name (e.g. `USE_FOR_INTIAL_SETUP.saf`).
- Reads the file back from the card and compares SHA-256 with the source. It also checks that exactly one `.bin` (SD) or `.saf` (USB) file is left.
- **Wrong-card error:** if any file on the inserted card has the same name as a file in the queue
  (already loaded or still to load), the card is refused. This replaces matching by serial number, because cloned cards all share one serial.
- Copies the new file first and deletes the old file only after the copy is verified. If anything fails, the old file is kept.
- No ejecting: the file is flushed to the card and read back before the app says it's done, so the card can simply be
  pulled out. The app notices it's gone (even if the drive letter stays) and moves on to the next one.
- **Choose the drive at the start of every batch:** insert the first card and click its drive. The whole batch then uses only
  that drive letter, and other USB drives or card readers are ignored. The last drive picked is highlighted next time.
- Warns when a number exists in more than one series. Loading is blocked until you click which series.
- Warns about missing or overlapping record ranges (e.g. 1-250 and 501-750 with no 251-500).
- Hides files in "Used …" folders and "- Copy" files by default.
- **Failures stay visible:** a chip file that fails or is skipped is marked in red in the list on the left, with the
  reason, and listed again on the batch summary. Each one has a **↻ Retry** button, and the summary has **Retry all**.
  Failed files are never retried by themselves, so the batch can't loop.
- Writes every load, failure and skip to `%APPDATA%\Handwritten File Loader\load_log.csv`
  (**Open load log** on the summary screen and in Settings).

## Folders

By default the app searches Scribe Nurture, Scribe Bulk Nurture and `Mailing Files\White Glove Service`
(the last one is added automatically to older settings too). White Glove files don't follow
"<Series> <Number>", so they're labeled by their name instead, e.g. `Ashley Buck T1 Envelopes - 1 of 6`.

## Error log

Failed loads, folders that can't be read, failed updates, failed moves to "Used" and crashes are written to
`Scribe Tools\Handwritten File Loader Logs` on the shared drive (created automatically), one file per computer
per month, e.g. `2026-12 DESKTOP-DPSKJOM.csv`, so two machines never write the same Drive file. A copy is always kept
in `%APPDATA%\Handwritten File Loader\errors.csv`, so nothing is lost when Google Drive isn't running. The folder can
be changed (or cleared) in Settings → Error log, which also has an **Open error log** button.

## Settings (⚙)

Settings is a page, not a pop-up. It scrolls, and a bar pinned to the bottom shows **● Unsaved changes** with
**Save settings** / **Discard changes** whenever something differs from what is saved. Text size changes show right
away as a preview and are only kept after saving.

Source folders (add, remove, turn on/off), default drive letter, auto-load on insert,
move loaded files into a "Used" folder, excluded drive letters, and text size.
Stored in `%APPDATA%\Handwritten File Loader\config.json`.

## Updates

The app checks GitHub for a newer release when it starts and every 4 hours after that. When one exists, a green
**⬇ Update to x.y.z** button appears in the top bar. Clicking it shows the release notes. **Update and restart**
downloads the new exe, checks it, swaps it in place of the running one and restarts. Updating is blocked while a batch
is loading. Settings → Updates has a **Check for updates now** button.

Get the app from https://github.com/Scribe-Handwritten/handwritten-file-loader/releases/latest
(download `Handwritten-File-Loader.exe`). Keep it in a folder you can write to, such as Documents or the Desktop,
so it can update itself.

## Releasing a new version

Commit your changes on `main`, then run:

```powershell
.\release.ps1 0.3.0 "What changed, in a sentence or two."
```

This sets the version in `Cargo.toml`, commits, tags `v0.3.0` with your notes and pushes. GitHub Actions
(`.github/workflows/release.yml`) then runs the tests, builds the exe and publishes the release. Every copy of the
app sees the update on its next check.

## Building

```powershell
cargo build --release
```

The exe is `target\release\handwritten_file_loader.exe`. Run the tests with `cargo test`.
