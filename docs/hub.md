# Steamtakt — PRD

Nov 19, 2026 · @giant

## Overview and goals

A Steam Deck app that is the master clock and sequencer for a USB-connected hardware rig, with cloud AI that generates patterns and variations.

- Act as the single MIDI clock master for every device, with tight, jitter-free timing.
- Sequence each synth on its own MIDI channel, with tracks that can also fan out to several devices.
- Let the SMK-37 play synths live through the Deck and record into the sequencer.
- Generate new patterns and variations with Claude (provider swappable to Codex or others), from existing MIDI or from audio recorded on the L6 Max.
- Run Mixxx alongside for two-deck DJing on the DDJ-FLX4, tempo-linked to the sequencer.
- Deck screen, mouse and keyboard are the main control surface; Desktop Mode only.

**Latency is a top priority.** Proposed targets, to be confirmed in the first spike:

| Path | Target |
| --- | --- |
| MIDI clock jitter | < 1 ms |
| SMK-37 key to synth note through the Deck | < 3 ms |
| Audio round-trip, virtual channels | < 10 ms (PipeWire, 48 kHz, 128-sample buffer or lower) |
| AI or UI work impact on timing | none: separate threads and processes |

Approach: real-time thread priority for the clock and audio threads, PipeWire tuned for low latency, no allocation or locks on the audio path, latency measured in CI-style tests on the Deck.

**Platforms.** Cross-platform Rust from day one: Steam Deck (SteamOS Linux, ALSA/PipeWire) is the first target; Windows (WASAPI/ASIO) and macOS (CoreMIDI/CoreAudio) are power options with more plugin headroom. Use portable crates (midir, cpal) and keep OS-specific code behind one audio/MIDI layer.

**iPad.** A touch control surface for the piano roll, playlist and mixer, connected to the Deck or Mac over the network; not an audio host in V1. Giant's existing plugins are likely AUv3: they run on macOS and iPadOS only, so the Mac build hosts AU/AUv3, while the Deck relies on Linux-native plugins (Dexed etc.). Hosting AUv3 on the iPad itself is a later option.

**Build and test.** Built with Claude Code running directly on the Steam Deck (reachable over Tailscale), so builds and latency/device tests run against the real USB rig.

## Hardware and MIDI routing

Everything hangs off the Deck over a powered USB hub; each synth gets its own default channel.

| Device | Role | MIDI direction | Default channel | Notes |
| --- | --- | --- | --- | --- |
| M-VAVE FM-1 | Sound source | In from Deck | 1 | Model TBD |
| M-VAVE FM-1 (second) | Sound source | In from Deck | 2 | Model TBD |
| Arturia MiniFreak | Sound source | In from Deck, clock in | 3 | Can also send CC for recording |
| SMK-37 | Keyboard + built-in synth | Both | 4 (in), any (out) | Same FM engine as the FM-1, so same SysEx patch programming; turn local control off to avoid double notes |
| Pioneer DDJ-FLX4 | DJ controller for Mixxx | Out to Mixxx, LEDs in | Device default | No sound of its own; mapped by Mixxx |
| Zoom LiveTrak L6 Max | Mixer, audio interface, recorder | Audio to Deck | n/a | Source for audio-to-MIDI capture |

Open: does the L6 Max show up as a class-compliant USB audio interface on SteamOS, and can it take MIDI clock?

**Teenage Engineering EP-133 K.O. II** is also in the rig: USB MIDI, synced to the Deck's clock, its own MIDI channel, two modes per project: the Deck sequences its pads note by note, or sends only clock and start/stop so it runs its own patterns; its audio goes into an L6 Max input. Sample prep for it stays in SampleMiner, a separate app.

## Architecture

A Rust core owns timing and MIDI I/O; a Python sidecar does slow work (AI calls, audio-to-MIDI) and talks to the core over local IPC.

&#91;embedded content: system architecture · Rust core + Python sidecar\]

The core runs the clock on a real-time thread and never waits on the sidecar; AI results arrive as staged patterns the core picks up on the next bar. Suggested crates: midir for ALSA MIDI, egui for UI.

## Features

V1 ships the clock, the sequencer, live play-through and offline AI generation; nothing AI-related sits on the timing path.

**Scope.** V1 = clock and transport, routing to all devices, basic pattern sequencer with swing, groove templates, polymeter and offline generative tools, SMK-37 play-through, patch recall with FM-1 SysEx, Deck controls as CC, offline mode and auto-save, Mixxx tempo link. After V1: piano roll and playlist, mixer (L6 Max + virtual channels), sampler, AI generation and patch design, Dexed hosting, scenes, set recording and export, iPad control surface.

**Clock and transport**

- 24 PPQN MIDI clock out to all devices, start/stop/continue, tempo 40–240 BPM, tap tempo.
- Per-device clock enable and per-port latency offset (ms).
- Tempo link to Mixxx (mechanism to be proven in the first spike).

**Sequencer**

- Pattern-based tracks: notes, velocity, gate, CC lanes.
- Each track routes to one or more device/channel pairs.
- Patterns chain into songs; queue the next pattern to switch on the bar.
- Save and load projects as plain files; export and import standard .mid.

**Piano roll (FL Studio style)**

- Draw, paint, slice, resize and delete notes with mouse; keyboard shortcuts for tools.
- Velocity and CC lanes under the grid; per-note velocity, pan, fine pitch.
- Snap and quantize (bar to 1/64, triplets), strum, arpeggiate, chop, humanize.
- Ghost notes from other tracks, scale highlighting, multi-select, copy/paste, undo history.
- Audition notes on the target device while editing; AI variations open here for review.

**Playlist (FL Studio style arrangement)**

- Timeline of free tracks; drop any clip on any track, not locked to one device.
- Note clips: instances of patterns, edited in the piano roll; editing one updates all instances, or make unique.
- Automation clips: curves for any CC, pitch bend or tempo, targeting a device/channel, with point and curve shapes.
- Move, slice, resize, loop, mute and colour clips; snap to the grid; markers and loop region.
- Pattern chaining from the sequencer becomes a quick way to fill the playlist.

**Mixer (Zoom L6 Max integrated)**

- One strip per device and software synth: level, pan, mute, solo, meters.
- Hardware synth strips map to their L6 Max input channels; software strips (Dexed) mix on the Deck.
- Show L6 Max input levels from its USB audio stream; record arm per channel for sampling.
- Mixer moves can be recorded as automation clips.
- L6 Max is remote-controllable: its USB "Mixer Control" MIDI port carries faders, EQ, pans, mutes, sound pads and scenes, mapped to CCs in ZOOM L6 Editor; it also takes MIDI clock for its delay. Mixer strips drive it two-way. Sources: \[Zoom\](https://zoomcorp.com/en/us/news/midi-capabilities-of-the-livetrak-l6/), \[L6 Companion\](https://zooml6.webmidi.cc/), \[CC list\](https://midi.guide/d/zoom/livetrak-l6max/).

**Virtual mixer channels**

- Software channels on the Deck alongside the L6 Max strips: Dexed and other plugins, sample playback, and buses.
- Each virtual channel has level, pan, mute, solo, an insert FX chain and sends to return buses.
- A master bus on the Deck feeds an L6 Max input over USB, so hardware and virtual channels end in one mix.

**Sampler**

- Record clips from any L6 Max input or the master bus, tempo-synced to the clock.
- Chop: waveform editor with transient detection, manual slice markers, trim, fades, reverse, normalize.
- Slice to pads: map slices to notes/pads (Fruity Slicer style), playable from the SMK-37 and sequenced in the piano roll.
- Playback: one-shot and loop modes, pitch, time-stretch to tempo, ADSR, per-slice choke groups; plays on a virtual mixer channel.
- Audio clips can also sit directly on the playlist.

**Patch recall and programming**

- Each project stores a patch per device and sends program changes on load.
- MiniFreak presets backed up and restored over SysEx.
- M-VAVE FM-1: full patch programming over SysEx; it imports single voices and 32-voice banks and reads DX7 SysEx ([FM-1 editor](https://fm1-editor.com/), [SysEx tools](https://github.com/aroum/fm1-custom-fw)). AI patch design for all three FM engines: new patches from a text prompt ("glassy bell pad") and variations of existing patches, sent as DX7-style voices for audition before saving.

**Live play**

- SMK-37 notes route through the Deck to any synth, with record-arm per track.
- Quantize on record, overdub and undo.

**Reliability**

- Fully offline: everything except AI works with no network.
- Auto-save continuously (journaled, crash-safe); on restart, restore the project, patches and transport state.

**Undo.** Undo/redo covers notes, patterns and arrangement only for now; patch edits sent to synths and L6 Max mixer moves are not undoable yet.

**Groove.** Per-track swing, groove templates (including ones extracted from recorded MIDI), and per-track pattern length for polymeter (e.g. a 7-step hat against a 16-step kick).

**Generative tools (offline, no AI).** Euclidean rhythm generator per track, per-step probability and conditions (every Nth loop, fill), random note within a range or scale, ratchets.

**Performance recording and export**

- One record button captures the whole set: all MIDI per device, automation, and multitrack audio from the L6 Max plus virtual channels, on one timeline.
- Export per-track stems (WAV) and MIDI files, tempo map included, ready to drop into FL Studio or Ableton.

**Deck controls as performance controllers**

- Sticks, trackpads, gyro, triggers and back buttons map to CC, pitch bend or mixer parameters on any device: XY pads, mod wheels, filter sweeps.
- Per-project mapping with learn mode, curves and ranges; movements recordable as automation clips.

**Scenes**

- A scene snapshots patterns, device patches, mixer state (including L6 Max scenes) and controller mappings.
- One button switches scenes, quantized to the next bar or phrase; triggerable from the Deck, SMK-37 or iPad.

**AI generation**

- Variation: send a selected pattern as text to the AI with a short prompt ("busier hats", "darker bassline"); get back new patterns.
- Audio to MIDI: record a clip from the L6 Max, convert locally with Basic Pitch, then optionally send to the AI to clean up or vary.
- Results land in a staging area to audition before committing; generation never blocks playback.
- Providers behind one interface: Claude first, Codex and others pluggable.

**Software instruments**

- Dexed (Linux-native, DX7-style FM synth) hosted on the Deck, e.g. in Carla, as an extra sound source on its own MIDI channel.
- Runs as a separate process so plugin load never touches the clock thread.

## Non-goals, risks and open questions

**Non-goals for V1**

- Game Mode launch, a custom DJ deck engine, real-time AI jamming, audio playback on the Deck, Windows VSTs via yabridge.

**Risks**

- Mixxx tempo sync: its MIDI clock support is limited, so the link to the sequencer may need a workaround.
- USB power and bandwidth: six devices on one Deck port needs a powered hub; test for dropouts.
- Clock jitter under load: keep the Rust core on a real-time thread, apart from UI and AI work.
- Audio-to-MIDI quality: Basic Pitch handles melodic lines well, drums and dense mixes poorly.
- Gigs without Wi-Fi: AI is unavailable, so everything else must work offline.

**Open questions**

- [ ] Which two FM synths, and do they accept MIDI clock?
- [ ] Do the SMK-37 and DDJ-FLX4 become sequencer control surfaces later?
- [ ] Should the AI ever see audio directly, or only MIDI as text?
- [ ] UI toolkit for the Rust side: egui, or a web UI served locally?
- [ ] Does the L6 Max record and stream to the Deck at the same time?

**Milestones**

1. Spike: enumerate all USB MIDI ports on SteamOS, send clock, measure jitter and latency; prove Mixxx tempo link.
2. V1 core: clock, transport, routing, SMK-37 play-through, Deck controls as CC.
3. V1 sequencer and recall: pattern sequencer, save/load with auto-save, program changes, FM-1 SysEx patches. V1 ships here.
4. Piano roll and playlist: FL Studio-style note editor plus arrangement with note and automation clips.
5. Audio engine: PipeWire, mixer with L6 Max and virtual channels, Dexed hosting.
6. Sampler and set recording: capture, chop, slice to pads, stem and MIDI export.
7. AI: pattern variations, patch design, audio to MIDI.
8. Scenes and iPad control surface.

## UI mockups

V1 main screen at the Deck's 16:10 resolution: transport always visible, one 16-step row per device, live controller mappings along the bottom.

&#91;embedded content: V1 main screen mockup · Steam Deck 1280×800\]

Tap a row's name to open its patch and channel settings; tap a step to toggle it, hold to set velocity.

&#91;embedded content: Piano roll mockup · one clip, 1 bar\]

Piano roll: tools and snap on top, ghost notes from another track, scale highlighting, velocity lane underneath; "AI vary" sends the clip for variations.

&#91;embedded content: Playlist mockup · 8 bars, 6 tracks\]

Playlist: any clip on any track; automation clips can target device CCs or L6 Max faders.

&#91;embedded content: Mixer mockup · 6 hardware + 2 virtual + master\]

Mixer: hardware strips drive the L6 Max over its Mixer Control port and follow its physical faders; virtual strips mix on the Deck.
