# Takt

MIDI composition and sequencing for external synths: a Rust daemon (`taktd`) that owns MIDI, clock and project state, and an FL Studio-style piano roll in the browser. See [prd.md](prd.md).

Status: **M0 spike, M1 piano roll, M2 tracks, M3 AI clips** (the v0.1 cut line), **M4 timeline**. Song AI and patches are later milestones.

## Run (Windows)

```powershell
# once
cd ui; npm install; npm run build; cd ..
# daemon + UI on http://127.0.0.1:7878
cargo run --release -p taktd -- serve --project projects\my-song
```

Open http://127.0.0.1:7878 in Chrome or Edge, pick a **Device** (fills in the port when one matches) or a **Port** and **Ch** for the track, and press Space.

## Tracks and devices

Each track has a device profile, an output port and channel, swing, and one looping clip. Clip lengths are independent (set **Steps** for odd lengths), so tracks run in polymeter.

- **Profiles** (`daemon/devices/*.json`, compiled in): note range, voice count, role, patch capabilities. A project can add or override them with its own `devices/*.json`. The piano roll shades notes outside the range and outlines in red the notes that exceed the voice limit. **Fit to device** octave-folds the out-of-range notes and enforces the voice limit (the oldest voice is cut short; extra chord notes are dropped, keeping the lowest), as one undo step. CC maps and note ranges are placeholders until they are checked against the manuals.
- **Input (SMK-37):** pick it under **In**. It plays through to the selected track's port and channel. Play-through is skipped when the track outputs to the input device itself. **Rec** (R) records while playing, overdubbing into the loop, and the take becomes one undo step when you stop or disarm.
- **Swing:** 50 is straight, 66 is a triplet feel, 75 is the maximum. It is applied at playback and on export; stored notes stay on the grid.
- **.mid:** **Import .mid** replaces the clip's notes (all tracks and channels merged, rescaled to 960 PPQ) as one undo step. **Export clip** writes the current track. **Export all** writes every track that would play, each looped to the longest clip.

## Song (playlist)

**Pattern** mode loops each track's current clip; **Song** mode (M) plays the playlist. The playlist (F5) sits above the piano roll; drag the bar between them to resize.

- **Clips:** a track can have many clips. **Clip** picks the track's current clip (what pattern mode loops, the piano roll edits and new placements use); **New**, **Clone** and **Del** manage them. Picking a clip is not an undo step.
- **Placing:** click an empty lane to place the track's current clip; click a placed clip to edit it in the piano roll. Drag to move (across lanes too), Shift-drag to copy, drag the right edge to loop it longer, right-click to delete, Ctrl-drag to select, Ctrl+B to duplicate the selection after itself, Delete to remove it. **Snap** sets the playlist grid; Alt bypasses it.
- **Ruler:** click to set where Space starts the song (the orange triangle); drag to set a loop region (right-click or **Clear loop** loops the whole song again). **+ Marker** adds a section marker at the start position; click a marker to start there, drag to move it, double-click to rename, right-click to delete.
- Every arrangement edit is an undo step. **Export all** in Song mode writes the arrangement to its end.
- Recording follows the track's current clip, so record in Pattern mode.

## AI clips

Start the daemon with `ANTHROPIC_API_KEY` set (optionally `ANTHROPIC_BASE_URL`); without it the **AI** button stays hidden and everything else works. The key never reaches the browser.

Open the panel with **AI** (A). Pick an action: **Write from prompt**, **Vary** (Amount sets how far), **Harmonize**, **Continue**, **Fill gaps**, **Simplify**, **Counter part** (for another track; the editor switches to it) or **Re-voice**. Rewriting actions work on the selected notes, or the whole clip when nothing is selected. Add a direction in the prompt box and press **Generate** (Ctrl+Enter).

- **Locks:** Scale keeps every note in key; Rhythm changes only pitches; Pitch changes only rhythm; Bars (e.g. `1, 3-4`) and **Lock selection** protect notes.
- **Candidates** (1-4) appear in the panel; the one you click is drawn in violet over the clip. **Loop** plays it on the hardware in place of the clip. **Keep** applies it as one undo step; fill in **Keep only bars** (e.g. `2-3`) to merge just part of it. **Discard** drops them.
- **Follow up** continues the clip's conversation ("less busy", "higher"); **New conversation** forgets it. Conversations and a log of what was kept are in `history/<clip>.json`.
- Writing from scratch uses the larger model; edits of existing notes use the fast one.

## Daemon commands

| Command | What it does |
| --- | --- |
| `taktd serve [--project DIR] [--bind ADDR] [--token T] [--allow-host NAME]` | Daemon + UI. Binding beyond loopback requires `--token` (or `TAKT_TOKEN`). |
| `taktd ports` | List MIDI inputs and outputs. |
| `taktd spike [--seconds 10] [--bpm 120] [--port NAME]...` | M0: quarter notes + MIDI clock to every output (or the named ones), then a scheduler-lateness report. |
| `taktd send-voice --port NAME [--channel 1] [--syx F \| --json F] [--export F]` | Send a DX7 voice (INIT VOICE by default) to the edit buffer. |
| `taktd loopback [--port loopMIDI]` | Plays 16ths into a loopMIDI port and measures arrival deviation from the grid. |

Port names match by case-insensitive substring, e.g. `--port fm-1`.

## Piano roll

| Input | Action |
| --- | --- |
| Draw (P) | Click empty space to place a note (last length remembered) and drag it; drag a note to move it; drag its right edge to resize |
| Paint (B), Select (E), Slice (C), Mute (T), Delete (D) | Tools |
| Right-click / right-drag | Delete notes |
| Shift-drag a note | Copy |
| Ctrl-drag, or drag with Select | Marquee; add Alt for lasso; add Shift to extend the selection |
| Alt while dragging | Bypass snap |
| Ctrl+Up / Ctrl+Down | Transpose a semitone (a scale step with Lock on); add Shift for an octave |
| Left / Right | Nudge by one grid step |
| Ctrl+Z, Ctrl+Y | Undo, redo |
| Ctrl+A, Esc, Delete | Select all, deselect, delete selection |
| Ctrl+Q | Quantize the selection, or the whole clip |
| Space | Play / stop |
| R | Arm / disarm recording |
| L | Scale lock: new and moved notes snap into the clip's key and scale |
| G | Ghost notes from other tracks, looped at their own lengths |
| A | AI panel (when an API key is set) |
| M | Pattern / Song mode |
| F5 | Show / hide the playlist |
| Ctrl+B | Duplicate the playlist selection (when the playlist has focus) |
| Wheel / Shift+wheel / Ctrl+wheel / Alt+wheel | Scroll pitch / scroll time / zoom time / row height |
| Velocity lane | Drag across bars to set velocity |

## Develop

```sh
cargo test                     # daemon unit tests (uses a mock MIDI backend)
cd ui && npm test              # UI logic tests
cd ui && npm run watch         # rebuild the UI on change
```

On Linux/WSL the real MIDI backend needs ALSA headers: `sudo apt install pkg-config libasound2-dev` then `cargo build --features alsa`. Without it, the daemon runs with no ports.

## Layout

```
daemon/src/
  model.rs    project, track and clip types (clip contract from the PRD)
  profile.rs  device profiles, octave fold and voice-limit fitting
  engine.rs   commands, validation, undo/redo (a batch is one undo step)
  store.rs    project folder, atomic writes
  player.rs   clock thread: pattern and song playback, loop region, polymeter, swing, MIDI clock, play-through, jitter stats
  input.rs    input keyboard: play-through routing and loop recording
  smf.rs      .mid import and export
  midi.rs     midir (WinMM / ALSA) behind a trait, plus a mock with injectable inputs
  dx7.rs      DX7 VCED voice <-> SysEx, single-parameter changes
  server.rs   WebSocket protocol, Host/Origin checks, bearer token, auto-save
  ai.rs       AI requests: plan, prompt, locks, candidate shaping
  claude.rs   Claude API provider (streaming)
  server_ai.rs per-clip AI sessions, audition, keep, history
daemon/devices/ built-in device profiles
ui/src/
  protocol.ts types and client
  pianoroll.ts canvas editor
  ai.ts       AI panel: requests, candidates, keep (helpers unit-tested)
  playlist.ts song playlist canvas
  arrange.ts  playlist logic: move, resize, duplicate, clip ids (unit-tested)
  music.ts    snap, scales, note edits (unit-tested)
```
