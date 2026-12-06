# Woodshed

A music player for transcription and rehearsal, for the desktop and
[Android](#android), built with [egui](https://github.com/emilk/egui). Open a recording, slow it down, loop
the hard bar, and read the notes off a pitch-axis spectrogram.

- **Zoomable display** of the waveform, a spectrogram, or both, with its own
  time ruler and playhead. `F` gives the display the whole screen.
- **Spectrogram with a pitch axis**: a piano ribbon down the left with every
  C labelled by octave; hovering shows the note, cents offset and frequency
  under the cursor.
- **Piano mode**: lays the piano along the bottom, low notes on the left,
  with the spectrogram above it and time running vertically. With playhead
  following on, the playhead stays on the piano's edge, so the notes about to
  sound fall onto their keys; "Reverse direction" instead shows what has
  just been played rising from the keys.
- **MIDI files** (`.mid`) are played through a SoundFont and can then be
  looped, slowed and viewed like any recording. Opening one adds a **MIDI**
  view beside the others: a piano roll with a colour per channel, where
  clicking a channel's name hides it and right-clicking shows it alone. The
  SoundFont (`.sf2`) is chosen in Preferences; a General MIDI one installed
  with the system is used if you choose none, and with none at all a plain
  built-in tone stands in.
- **Reference tones**: click or drag on the piano to hear that note, as a
  sine tone or, if set in Preferences, as any instrument from the SoundFont.
- **Display settings** fold out at the bottom of the sidebar. Spectrogram:
  theme, frequency axis (pitch, mel, or linear hertz, which is analysed on
  its own evenly spaced grid), range, brightness,
  level scale (decibels, square root or linear) and contrast, smoothing, octave and semitone lines, and markers for the
  harmonics of the pitch under the cursor (up to a chosen number, at most
  256). Its analysis settings set the FFT
  window length (pitch against time resolution), the time step, the window
  shape, whether low notes get longer windows than high ones, and whether
  the spectrogram stops at C9 or runs to half the sample rate; changing
  them analyses the track again, with the old picture staying on screen
  until each stretch of the new one is ready. Waveform: zoom,
  decibel scale, centre line and colour. In the "Both" view, drag the
  divider to resize waveform against spectrogram.
- **Stereo**: a third fold-out section. Listen to the left or right channel
  alone, the mid, or the side (which drops whatever is centred, often the
  lead vocal); adjust balance and width; invert the right channel. The
  waveform can show left and right, or mid and side, in separate lanes, and
  the spectrogram can analyse any one of them, or show left and right
  together: side by side, each with its own piano, or overlaid in two
  colour schemes that are added, averaged, or merged by taking the brighter.
- **Oscilloscope mode** for the waveform: a live, triggered trace of the
  audio at the playhead, or left plotted against right.
- **Full-song seek bar** in the usual place, which also shows the bookmarks,
  the loop, and the stretch the zoomed display is looking at.
- **Loops**: a dragged selection, the section between two bookmarks, or the
  whole track, with an optional gap between repeats.
- **Playhead options**: the display can page along, keep the playhead
  centred, or stay put; with "Return" ticked beside the play button,
  pausing goes back to where playback started.
- **Labelled bookmarks**: `B` drops one at the playhead, `[` and `]` skip
  between them, `1`–`9` jump straight to one. Bookmarks, the loop selection
  and speed are remembered per file.
- **Speed** from 25% to 150%. With "Keep pitch" on it time-stretches, so the
  notes stay where they are; with it off it resamples like a tape machine,
  so half speed is also an octave down. "Reverse" (`R`) plays backwards.
  Preferences can raise the fastest speed (up to 800%) and make the speed
  control run from minus that to plus it, through zero into reverse.
- **Playlists**: any number of named playlists of files. Add files from the
  playlist tab, by dropping several on the window, or on the command line.
  `N` and `P` skip between tracks, and the next track starts by itself when
  one ends (unless a loop is on).
- **Playlist files**: M3U / M3U8, PLS and XSPF. Opening or dropping one adds
  it as a playlist named after the file, "+ Files…" merges it into the
  current playlist, and "Export…" writes any of the three formats. Entries
  that are web streams are skipped.
- **Playlist view** (a toggle in Preferences): the playlist becomes a view
  alongside waveform and spectrogram, so `V` cycles to it and `F` makes it
  full screen. It is a table with title, artist, album, track number, length
  and type read from the files' tags; clicking a column header sorts the
  playlist by it (again to reverse). Off, the playlist is a compact list in
  the sidebar.
- **Spectrogram themes**: Inferno, Magma, Viridis, Ice, Phosphor, Greyscale,
  Paper (dark on white), and the complementary pair Amber and Azure for
  overlaying left and right.
- **Preferences** (`Ctrl+,`): playback behaviour, seek steps, playhead
  following, interface size, spectrogram theme and range.

## Projects: play mode and edit mode

Woodshed is also a multitrack recorder. A project is a small `.woodshed`
file that opens like any other music file: in **play mode** it is simply its
mixdown, with the same waveform, spectrogram, loops, bookmarks and playlist
entries as a recording. **Edit mode** (`E`, or the Play / Edit switch) shows
what it is made of.

- **Starting one**: "Make a project from this file" in edit mode puts the
  open file on the first track of a new project beside it; "New project…"
  starts an empty one; or name a `.woodshed` file that does not exist yet on
  the command line.
- **Tracks and clips**: add audio and MIDI tracks, then drop files on a
  track (or use "Add clip…"). Drag a clip to move it, also between tracks;
  drag its edges to trim; drag the squares at its top corners for fades. `S`
  splits at the playhead, `Delete` removes the clip, or with no clip
  selected cuts the loop selection out of the track, `Ctrl+D` duplicates,
  and `X` crossfades a clip with the ones it overlaps (equal-power or
  linear). Clips snap to each other and the playhead unless Alt is held.
- **Recording**: `Ctrl+R` or "Record" records to every armed track at once
  from the playhead, while the rest plays. Each audio track has its own
  **input**, chosen in the inspector: which device (or the default one) and
  which of its channels, as a stereo pair or one channel in mono, so a
  multi-channel interface can feed several tracks in one take. Takes are
  saved as WAV files in a `.media` folder beside the project. Preferences
  has a latency setting that moves new takes earlier.
- **Mixer** (`M`): a strip per track with fader, pan, mute, solo and a level
  meter; **buses** that tracks can be routed through; **VCAs** that move and
  mute a group of tracks' faders without the sound passing through them;
  and the master. Click its title bar (or press `M`) to fold it down to that
  bar, leaving the room to the tracks.
- **Track height**: make the tracks taller to see clips in more detail, or
  shorter to fit more of them: `Ctrl+wheel` (or a pinch) over the track
  names, `Alt+wheel` over the tracks, the − / + beside "Height" above the
  names, or drag the lower edge of a track (double-click it for the usual
  height). All the tracks resize together, and what is under the pointer
  stays put. Short tracks show only as much of their controls as fits. For
  tracks of different heights, turn on "Each track its own height" in
  Preferences: the wheel and the edges then resize just that track (kept
  per project), while − / + still resize them all. The mixer's state and
  the height are remembered.
- **Effects** on any track, bus or the master, edited in the inspector on
  the right: EQ, high- and low-pass filter, compressor, delay, reverb, gain.
- **In-place processing** of a clip: normalize, reverse, or any of the
  effects, written into a new audio file so it costs nothing afterwards.
- **Freezing** a track (`F` on it) renders its clips and effects to a file
  that is played instead, and locks them until it is unfrozen.
- **MIDI tracks** hold MIDI files as clips, played through the SoundFont
  and shown as a small piano roll. They can be moved, trimmed, split and
  faded like audio; editing the notes themselves is still to come.
- Every change is saved to the project file and can be undone
  (`Ctrl+Z`, `Ctrl+Shift+Z`).
- **It plays in real time**: in edit mode the project is mixed as it plays,
  so a fader, an effect setting or a moved clip is heard at once, with
  effects' tails carrying on through the change. The mixdown that play mode
  shows (and that other speeds and reverse play, since time-stretching
  needs finished audio) is brought up to date in the background when
  playback is stopped or play mode is entered.
- **Nothing slow runs in the interface**: importing files (several are read
  at once), in-place processing, freezing, saving takes and the mixdown
  (tracks shared out among the processor's cores) all happen on other
  threads, with a note in the toolbar while they do.
- **Clips are streamed from disk** by default rather than loaded whole, so
  a long project opens quickly and takes little memory. Float WAV files at
  the project's sample rate (which is what Woodshed records and writes)
  are played as they are; anything else is converted once into
  `<project>.media/cache`. "Stream clips from disk" in Preferences turns
  this off, to decode everything into memory instead.
- **Cleaning up**: recordings, processed clips and frozen tracks are files,
  and by default they are never deleted. With "Automatically clean up
  unused audio files (data can be lost)" on in Preferences, files in the
  project's media folder are deleted once nothing can reach them: not the
  project, and not any step of undo or redo. The undo history lasts until
  the project is closed, so after that what was deleted or undone is gone.

### Benchmark

`woodshed --benchmark [tracks] [seconds]` builds a project of generated
audio (each track with an EQ and a compressor, a reverb bus, a delay bus
and a compressor on the master) and times the engine on it. A release
build on a 4-core virtual machine, 16 tracks of 2 minutes (737 MB of audio):

| | |
|---|---|
| Opening the audio, streamed | 0.20 s, 59 MB of the program's own memory |
| Opening the audio, decoded into memory | 0.51 s, 821 MB |
| Mixdown, 1 thread | 1.13 s (109x real time) |
| Mixdown, 4 threads | 0.59 s (208x real time) |
| Mixdown from streamed clips, 4 threads | 0.62 s (199x real time) |
| Live mixer, per 256-frame block (5.33 ms allowed) | mean 0.038 ms, 99th percentile 0.069 ms, worst 4.3 ms |
| Blocks over the deadline in a minute of playing | 0 of 11,249 |
| Building a mixer after an edit / swapping it in | 0.98 ms / 0.04 ms |

Streamed files still pass through the system's file cache (709 MB here
after opening, since drawing the waveforms reads each file once), but that
memory is the system's to take back, and all the mixdowns are
sample-for-sample identical. The mixdown gains only 2x from 4 threads
because the buses, the master and the summing are done on one. The worst
live block is a one-off stall well above the 99th percentile, most likely
the machine rather than the mixer; it is the number to watch on a real one.

## File types

- **Built in**: MP3 (and MP1/MP2), FLAC, WAV, Ogg Vorbis, Opus, AAC/M4A/M4B,
  ALAC, AIFF, CAF, and the audio track of MP4, MOV, Matroska and WebM video.
- **MIDI**: `.mid`, `.midi`, karaoke `.kar` and RIFF `.rmi`.
- **Through ffmpeg**, when it is installed and on the `PATH`: anything else it
  can read, such as WMA, WavPack, Monkey's Audio, Musepack, TTA, AC-3, DTS,
  AMR, DSD, AVI, and tracker modules. Without ffmpeg these give an error
  saying so.
- **Playlists**: M3U / M3U8, PLS and XSPF (read and write); ASX and WPL
  (read).
- **CUE sheets**: opening a `.cue` opens the audio file it names and turns
  its tracks into labelled bookmarks.

## Build and run

```sh
cd woodshed
cargo run --release -- path/to/song.mp3   # optional; several files go into the playlist
```

On Linux, the ALSA headers are needed to build (`libasound2-dev` on
Debian/Ubuntu). Without an audio device the player still runs, silently.

On a Wayland desktop the window is opened through X11 (XWayland), because
the windowing library cannot receive dropped files on Wayland. A preference
turns this off; dropping files then stops working, but text may be sharper
with fractional display scaling.

This crate is deliberately not part of the workspace at the repository root:
it has its own `Cargo.lock`.

## Android

Woodshed also runs on Android phones and tablets (Android 8.0 or later,
64-bit ARM). It is the same app, drawn the same way, with a few changes for
touch screens and Android's storage rules:

- **Files**: Android has no file dialog a native app can use, so "Open…",
  "+ Files…", "Add clip…", saving projects and exporting playlists use a
  file browser inside the app, with shortcuts to Music, Download, Documents
  and Recordings. To list your files it needs **All files access**; the
  browser offers a button that opens that setting (on Android 10 and older,
  the usual storage permission prompt).
- **Touch**: drag on the display to scrub, pinch to zoom, and drag with two
  fingers to pan. Selections that a mouse makes with `Ctrl`+drag are made
  with the **In** and **Out** buttons beside the loop menu instead, which
  set the loop's start and end at the playhead (`I` and `O` on a keyboard).
  Hover hints are not available.
- **Recording** asks for microphone permission the first time.
- **No SoundFont is preinstalled**: copy an `.sf2` file to the device and
  choose it in Preferences to play MIDI files with real instruments.
- Settings, playlists and per-track sessions are kept in the app's private
  storage. The app runs in landscape.
- There is no FFmpeg fallback on Android, so files Symphonia cannot decode
  will not open.

### Building the APK

`android/build-apk.sh` builds `target/android/woodshed.apk` with nothing but
the Android SDK and NDK (no Gradle):

```sh
sdkmanager "platforms;android-35" "build-tools;35.0.0" "ndk;28.2.13676358"
rustup target add aarch64-linux-android
ANDROID_HOME=~/Android/Sdk woodshed/android/build-apk.sh
adb install woodshed/target/android/woodshed.apk
```

It compiles the library as `libwoodshed.so` for each ABI in `ABIS` (default
`arm64-v8a`; `x86_64` and `armeabi-v7a` also work, after `rustup target add`
for each), packages it with the manifest and icon in `android/` as a
`NativeActivity` app, and signs it. Without a `KEYSTORE` (with
`KEYSTORE_PASS` and `KEY_ALIAS`) it signs with a debug key made at
`~/.android/debug.keystore`. Android only installs an update over an app
signed with the same key, so keep one key for the APKs you share.
The "Android APK" GitHub workflow runs the same script and keeps the APK as
a build artifact.

## Controls

| Key | |
|---|---|
| `Space` | Play / pause |
| `←` `→` | Seek back / forward (`Shift`: further; steps set in Preferences) |
| `Home` | Back to the start |
| `↑` `↓` | Speed up / slow down by 5% |
| `T` | Speed keeps pitch (time-stretch) on / off |
| `R` | Play backwards / forwards |
| `E` | Play mode / edit mode |
| `S`, `X`, `Delete`, `Ctrl+D` | Edit mode: split, crossfade, delete, duplicate the clip |
| `Ctrl+Z`, `Ctrl+Shift+Z` | Edit mode: undo, redo |
| `Ctrl+R` | Edit mode: record / stop |
| `M` | Edit mode: unfold or fold the mixer |
| Wheel | Edit mode: over the track names, scroll the tracks; over the ruler or the lanes, scroll the timeline |
| `Ctrl+wheel`, `Shift+wheel` | Edit mode: zoom the timeline (over the track names, resize the tracks); scroll the tracks from over the lanes |
| `Alt+wheel` | Edit mode: resize the tracks (or with "Each track its own height", the one under the pointer) |
| `N` `P` | Next / previous track in the playlist |
| `B` | Drop a bookmark at the playhead (`Shift+B`: and name it) |
| `[` `]` | Previous / next bookmark (also `PgUp` / `PgDn`) |
| `1`–`9` | Jump to bookmark 1–9 |
| `L` | Loop on / off |
| `I` `O` | Set the loop start / end at the playhead |
| `Esc` | Leave full screen, or clear the selection |
| `V` | Cycle waveform / spectrogram / both |
| `F` | Full-screen display |
| `+` `-` | Zoom in / out |
| `Z` | Zoom out to the whole track |
| `Ctrl+O` | Open a file or playlist (or drop one on the window) |
| `Ctrl+,` | Preferences |

| Mouse, in the display | |
|---|---|
| Click or drag | Move the playhead |
| `Ctrl`+click | Place loop points: start, then end; after that, move the nearer one |
| `Ctrl`+drag | Select a loop region; drag its edges to adjust |
| Click the piano | Play that note |
| Drag the divider | Resize waveform against spectrogram |

Double-clicking any slider puts it back to its default. In Preferences, a
Reset button appears beside each setting that has been changed.
| Right-drag | Pan |
| Scroll | Zoom the timeline (`Shift`: pan) |
| `Alt`+scroll | Zoom the pitch axis |
| Scroll on the piano | Pan the pitch axis (`Ctrl`: zoom) |
| Drag a bookmark flag | Move the bookmark |

## How it works

- `track.rs` decodes the whole file into memory with Symphonia (plus a
  pure-Rust Opus decoder), falling back to an `ffmpeg` subprocess.
- `midi.rs` parses MIDI files into notes and renders them to audio with
  rustysynth.
- `engine.rs` plays it: an optional WSOLA time-stretcher for the speed control, loop
  handling, and resampling to the output device, driven by a cpal stream.
- `analysis.rs` builds the waveform peak pyramid and, on background threads,
  the spectrogram: three FFT sizes blended onto a grid of four rows per
  semitone, so bass notes are resolved without smearing the treble in time.
- `playlist_io.rs` reads and writes M3U, PLS and XSPF playlists.
- `metadata.rs` reads tags and durations on a worker thread for the playlist
  table, and sorts by them.
- `display.rs` draws the zoomable view; the spectrogram is cached as texture
  tiles at power-of-two zoom levels.
- `project.rs` is the multitrack project: tracks, clips, buses, VCAs, the
  edits (split, cut, crossfade, in-place processing), and the pool of
  audio the clips play, which is either decoded into memory or
  memory-mapped from float WAV files. `effects.rs` has the effects, each a
  processor that keeps its state from one block to the next.
- `mix.rs` is the mixer, `Live`: built from a project, it mixes any block
  of it without allocating or locking. The audio engine runs it in 256-frame
  blocks to play a project being edited; each change builds a new one on
  the interface thread, which takes over the old one's effect state and
  fader positions inside the audio lock (a pointer swap) and is glided to
  over one block. The mixdown runs the same code in large blocks with the
  tracks divided among threads, so both sound the same. At normal speed
  the engine plays the live mixer; play mode, other speeds and reverse use
  the mixdown, which is what lets a project behave like a file.
- `record.rs` captures every channel of each input device in use, and
  `edit.rs` is edit mode's timeline, mixer and inspector, with a small
  queue of background jobs whose results are applied on the interface
  thread. `bench.rs` is `woodshed --benchmark [tracks] [seconds]`.
- `app.rs` holds the state, hotkeys, transport bar and bookmark sidebar;
  `session.rs` saves settings, playlists and per-file bookmarks under the
  user data directory.
