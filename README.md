# Takt

MIDI composition and sequencing for external synths: a Rust daemon (`taktd`) that owns MIDI, clock and project state, and an FL Studio-style piano roll in the browser. See [prd.md](prd.md).

Status: **M0 spike, M1 piano roll, M2 tracks, M3 AI clips** (the v0.1 cut line), **M4 timeline**, **M5 song AI**, **M6 patches**, **M7 polish**: every PRD milestone is in. Not yet tried on the real hardware rig.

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

Press **Log in to Claude** in the toolbar and paste a Claude Platform API key ([create one](https://platform.claude.com/settings/keys)). The daemon checks it, saves it in your config folder (`%APPDATA%	aktnthropic_key`, or `~/.config/takt/anthropic_key`), never in the project, and turns AI on for every client; **Log out** in the AI panel deletes it. Alternatively start the daemon with `ANTHROPIC_API_KEY` set (optionally `ANTHROPIC_BASE_URL`); that key wins over a saved one and cannot be changed from the UI. Without a key the **AI** button stays hidden and everything else works. The key never reaches the browser.

Open the panel with **AI** (A). Pick an action: **Write from prompt**, **Vary** (Amount sets how far), **Harmonize**, **Continue**, **Fill gaps**, **Simplify**, **Counter part** (for another track; the editor switches to it) or **Re-voice**. Rewriting actions work on the selected notes, or the whole clip when nothing is selected. Add a direction in the prompt box and press **Generate** (Ctrl+Enter).

- **Locks:** Scale keeps every note in key; Rhythm changes only pitches; Pitch changes only rhythm; Bars (e.g. `1, 3-4`) and **Lock selection** protect notes.
- **Candidates** (1-4) appear in the panel; the one you click is drawn in violet over the clip. **Loop** plays it on the hardware in place of the clip. **Keep** applies it as one undo step; fill in **Keep only bars** (e.g. `2-3`) to merge just part of it. **Discard** drops them.
- **Follow up** continues the clip's conversation ("less busy", "higher"); **New conversation** forgets it. Conversations and a log of what was kept are in `history/<clip>.json`.
- Writing from scratch uses the larger model; edits of existing notes use the fast one.

## Song AI

The **Song** tab of the AI panel arranges the whole song in stages.

1. **Plan:** describe the song (optionally a rough length in bars) and press **Plan song**. The model returns a draft map: sections in order, each with bars, a description and a role for every track ("driving 8th bass", or empty / `rest` for silent). **Refine** sends a follow-up ("longer breakdown, no lead in the intro") with the map as you have it.
2. **Edit and approve:** change names, bars, descriptions and roles, reorder, add or remove sections, then **Approve map**. The map is stored with the project and its sections become the playlist markers, as one undo step. **Make a map by hand** / **Edit map** start the editor without the model.
3. **Write section by section:** **Write** (or **Write next section**) asks for a clip per playing track in that section, seeing the map and what other sections already play. The result shows as violet ghost placements on the playlist. **Loop** plays the section as written on the hardware (loop region and Song mode are set for you); **Keep** places the clips as one undo step; **Write again** asks once more; **Discard** drops it.

Keeping a section replaces what the tracks named in it play over its bars: placements that start earlier are cut at the section start, ones that start inside are removed. Tracks not named in the section are left alone, and each track's current clip stays as it was. New clips are named after the section and track (`drop-bass`). **Scale lock** keeps written notes in the project's key. Planning and writing use the larger model; the planning conversation and a log are in `history/song.json`. Written sections waiting to be kept live in the daemon's memory, as clip candidates do.

## Tools, chance and CC lanes

**Tools** (O) works on the selected notes, or the whole clip when nothing is selected; each action is one undo step and needs no API key:

- **Transform:** transpose by semitones, invert (around the middle of the notes' range; in key when **Lock** is on), retrograde, rotate by snap steps (wrapping round the clip), humanize (random timing and velocity), strum (spread chords, up or down), chord stamp (triads, 7ths, sus4 in key, or major, minor, power, octave), and **Chance %**.
- **Euclidean rhythm:** hits spread over steps (Bjorklund), rotated, one step per snap value, added over the whole clip on one note.
- **Random in key:** notes in the clip's key between Low and High, Density per step, seeded (the same seed gives the same notes; Add moves to the next seed).

**Chance** is per-step probability: a note with chance 40 plays on about 40% of passes through the clip, rolled anew each pass and each time playback starts. Notes that only sometimes play are drawn fainter. Chance does not survive `.mid` export (the file gets every note).

**Lane** (toolbar) switches the strip under the notes between **Velocity**, **Chance %** and controller lanes: the device profile's CCs, common ones (mod wheel, volume, pan, expression, sustain, resonance, cutoff), CCs already in the clip, or **Other CC...**. In a CC lane, drag to draw values on the snap grid (fast drags ramp between points), right-drag to erase; values hold until the next point and loop with the clip. Each stroke is one undo step. CC plays in pattern and song mode and goes through `.mid` export and import.

## Remote use (Tailscale)

`taktd serve --tailscale` also listens on this machine's Tailscale address (same port), accepts its MagicDNS names, and requires a token. Without `--token`/`TAKT_TOKEN` it makes one and keeps it in your config folder (`%APPDATA%\takt\token`, or `~/.config/takt/token`), never in the project. It prints a link like `http://studio.tail1234.ts.net:7878/?token=...`; open it on the other device. The browser keeps the token for that host and removes it from the address bar. If the token is wrong or missing the status bar says so.

Several browsers can edit at once. Every change goes through the daemon and reaches every client; track settings change field by field, so two people editing different settings of a track do not undo each other. The status bar shows how many clients are connected. Idle connections are kept alive with pings, and a client that falls behind is resynced in full.

## Patches (DX7 voices)

Tracks on a DX7-type device (the FM-1 and SMK-37 profiles) get a **Patch** button (V) that opens the patch panel.

- **Patch** picks the track's voice from the project's patches; **New** makes an INIT VOICE, **Copy** duplicates, **Delete** removes it from the project. Patches live in `patches/<id>.json` (named parameters) with a `.syx` copy next to each.
- **Recall:** the daemon sends each routed FM track its voice (a single-voice dump to the edit buffer, on the track's channel) when the project loads and whenever the voice, the track's patch, port or channel change, undo included. **Send** sends it again, e.g. after power-cycling the synth.
- **Editing:** every voice parameter is in the panel: algorithm (carriers are highlighted), feedback, LFO, pitch EG, and per operator level, frequency (shown as a ratio or Hz), detune, envelope, keyboard scaling and sensitivities. Changes go to the synth live as single-parameter SysEx while you type or scroll a value; each finished change is one undo step.
- **.syx:** **Import .syx** reads a single voice or a 32-voice bank (pick a voice from the bank and press **Use**). **Export .syx** saves the patch as a single voice; **Export bank** saves every patch in the project as a 32-voice bank file. Nothing is ever written to the synth's own voice memory.
- **AI patch design:** describe a sound and press **Design**, or **Vary patch** to start from the current voice. **Try** sends a candidate to the synth so you can play it, **Back to patch** returns to the patch; **Keep** / **Replace patch** stores it (one undo step), **Keep as new** adds it as a new patch. The model returns named parameters; the daemon clamps every value into range and builds the SysEx and checksum itself. Design uses the larger model, Vary the fast one.

## Daemon commands

| Command | What it does |
| --- | --- |
| `taktd serve [--project DIR] [--bind ADDR] [--token T] [--allow-host NAME] [--tailscale]` | Daemon + UI. Binding beyond loopback requires `--token` (or `TAKT_TOKEN`). `--tailscale`: see Remote use. |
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
| V | Patch panel (DX7 tracks) |
| O | Tools panel |
| M | Pattern / Song mode |
| F5 | Show / hide the playlist |
| Ctrl+B | Duplicate the playlist selection (when the playlist has focus) |
| Wheel / Shift+wheel / Ctrl+wheel / Alt+wheel | Scroll pitch / scroll time / zoom time / row height |
| Lane | Velocity / Chance: drag across bars. CC: drag to draw, right-drag to erase |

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
  dx7.rs      DX7 voice <-> single-voice SysEx and 32-voice banks, parameter changes
  server.rs   WebSocket protocol, Host/Origin checks, bearer token, auto-save
  ai.rs       AI requests: plan, prompt, locks, candidate shaping
  claude.rs   Claude API provider (streaming)
  server_ai.rs per-clip AI sessions, audition, keep, history
  song.rs     song AI: section map, fill prompts, part shaping, keep commands
  server_song.rs song AI session: plan, approve, fill, audition, keep, history
  tailscale.rs Tailscale mode: tailnet address and names, token file
  patch.rs    DX7 tracks, AI patch design prompt, schema and lenient voice reading
  server_patch.rs voice recall, live parameter changes, .syx, patch AI sessions
daemon/devices/ built-in device profiles
ui/src/
  protocol.ts types and client
  pianoroll.ts canvas editor
  ai.ts       AI panel: requests, candidates, keep (helpers unit-tested)
  playlist.ts song playlist canvas
  tools.ts    offline tools: invert, strum, chords, Euclid, random... (unit-tested)
  patch.ts    patch panel: voice editor, .syx, AI design (parameter map unit-tested)
  song.ts     song AI tab: map editor, sections, ghosts (helpers unit-tested)
  arrange.ts  playlist logic: move, resize, duplicate, clip ids (unit-tested)
  music.ts    snap, scales, note edits (unit-tested)
```
