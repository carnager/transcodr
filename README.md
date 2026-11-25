# Transcodr

A small GTK4 / libadwaita app for getting movies and shows into shape for a media library:
shrink bloated video and audio, drop unwanted languages, crop black bars, and turn picture
subtitles (PGS / VobSub / DVB) into searchable SRT text.

## Build & run

```sh
cargo build --release
./target/release/transcodr [files or folders…]
# install for your user:
install -Dm755 target/release/transcodr ~/.local/bin/transcodr
install -Dm644 transcodr.desktop ~/.local/share/applications/transcodr.desktop
```

Needs: GTK 4.20+, libadwaita 1.7+, ffmpeg/ffprobe (with libx265, libsvtav1, libopus, zscale; libvmaf
optional). For OCR, one of: `claude`, `codex`, `gemini` CLIs, or `tesseract` (offline).

## How it works

1. **Add** files or folders (drag & drop, `Ctrl+O`, `Ctrl+Shift+O`). Each file is probed and
   analysed in the background: black-bar detection samples 7 points and keeps the *least*
   aggressive crop, so dark scenes or IMAX sections never cut real picture.
2. **Review** the plan per file. Every setting shows its effect live: output size estimate,
   resolution, per-track decisions with reasons, problems and warnings, and the exact ffmpeg
   command. Episodes (`S01E02`, `1x02`) default to the *TV episodes · HEVC 720p* preset.
3. **Compare quality** encodes a 4 s sample with the real settings and shows a draggable
   before/after split, VMAF / SSIM and a projected size.
4. **Start** the queue (`Ctrl+Enter`). Each job:
   - runs OCR first (cached per batch in `~/.cache/transcodr/ocr`, so a retry doesn't redo it;
     missing lines are retried, then fall back to Tesseract, and are always reported),
   - encodes to a hidden `.<name>.transcodr-part` file,
   - reads the result back and checks duration, resolution and track count,
   - only then renames it into place (never overwriting unless you allow it).
   Stopping, quitting or a crash never leaves half-written files under the real name.

Settings are frozen when a job starts; edits to other files don't affect it.

## Notes

- Resolution caps fit the picture *inside* a box (720p = 1280×720), so a cropped scope film
  at 720p becomes 1280×534, not 1728×720.
- HDR is kept as 10-bit HEVC/AV1, or tone-mapped for H.264. Dolby Vision profile 5 can only
  be copied (re-encoding it gives wrong colours).
- Presets: built-ins live in code; your own are in `~/.config/transcodr/user-presets.json`.
  A corrupt file is moved aside instead of being overwritten.
- Appearance: main menu → Follow System / Light / Dark.

## Development

```sh
cargo test                       # unit tests
cargo test -- --include-ignored  # plus integration tests that run real ffmpeg
```
