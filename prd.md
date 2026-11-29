# Steamtakt PRD

As of 2026-11-28. Supersedes the browser-prototype draft; reflects the grilling session decisions.

## Summary

Steamtakt is a MIDI composition and sequencing tool for external synths: a Rust daemon that owns MIDI, clock, project state and AI calls, with an FL Studio-style piano roll and song timeline in the browser. Claude writes and varies MIDI from text prompts or from existing notes, and designs FM patches.

Target for v1: Windows desktop "old", Chrome or Edge. Steam Deck returns later.

## Decisions

| # | Decision | Choice |
| --- | --- | --- |
| 1 | Platform | Windows + Chrome/Edge |
| 2 | Core | Rust daemon from day one |
| 3 | Shell | Daemon + browser UI over WebSocket (no Web MIDI) |
| 4 | State | Daemon is the source of truth; all clients mirror; last write wins per note |
| 5 | Network | Binds 127.0.0.1; Tailscale opt-in behind bearer token + Origin check |
| 6 | Storage | One folder per project, git-friendly JSON + `.syx`, crash-safe auto-save |
| 7 | Clock | Master only in v1; slave mode designed for, not built |
| 8 | Composition unit | Full song timeline, note clips only; automation clips later |
| 9 | AI runtime | Inside the Rust core, behind a provider trait; no Python sidecar |
| 10 | AI scope | Clip level and whole arrangement |
| 11 | Song generation | Staged: section map, approve, then fill section by section |
| 12 | Patch scope | FM voices via DX7 SysEx; VA and 8-Bit engines get CC + program change only |
| 13 | Patch writes | Edit buffer by default; bank writes need a per-device confirm |
| 14 | Firmware | Both FM-1s and the SMK-37 run Baud Girl +VA; one shared profile |
| 15 | Carry-over from old V1 | Play-through, swing, polymeter, Euclidean, probability |
| 16 | Dev loop | Claude Code on "old" with hardware attached + loopMIDI virtual-port tests |

## Devices

Each device has a JSON profile: port name, channel, note range, voice limit, CC map, patch capabilities. Profiles are sent to the model with every request and enforced by the editor.

| Device | Voices | Typical role | Control | Patch work |
| --- | --- | --- | --- | --- |
| Arturia MicroFreak | 4, paraphonic (shared filter) | Leads, plucks, short chords | CC | Program change |
| M-VAVE FM-1 x2 (Baud Girl FM-1+VA) | Up to 12 in FM | Chords, keys, bass, bells | CC, single-parameter DX7 SysEx | DX7 voice SysEx to edit buffer |
| M-VAVE SMK-37 (Baud Girl SMK-37+VA) | As FM-1 | Input keyboard, third FM voice | As FM-1 | As FM-1 |
| Korg NTS-1 mkII | 1 by default | Mono bass, lead | CC | None in v1 |

Rules:

- Voice limit: flag or trim overlaps beyond the device's voice count.
- Note range: clamp or octave-fold.
- The SMK-37 is the note input device for recording and for "vary these notes", and plays through to the selected track's device.

## Architecture

```
Browser UI (TypeScript, canvas)  <-- WebSocket -->  steamtaktd (Rust)
                                                     |- clock + scheduler
                                                     |- MIDI I/O (WinMM via midir)
                                                     |- project store (JSON folder)
                                                     |- AI provider (Claude API)
                                                     '- SysEx encoder (DX7 voice)
```

- **Daemon:** single binary. Every edit is a command; the daemon applies it, persists it, and broadcasts the new state to all clients.
- **UI:** no local authority and no offline editing. Reachable from other devices over Tailscale when enabled.
- **AI key:** environment variable or Windows Credential Manager; never sent to the browser.
- **Auth:** bearer token for non-loopback connections, Origin check on the WebSocket upgrade.
- **Preview:** Web Audio synth in the browser for auditioning without hardware.

### Clip contract

Times in ticks at 960 PPQ.

```json
{
  "clip": "bass-a",
  "device": "nts1mk2",
  "lengthTicks": 15360,
  "key": "D", "scale": "dorian", "bpm": 92,
  "notes": [
    { "pitch": 38, "start": 0, "length": 480, "velocity": 100 }
  ],
  "cc": [
    { "cc": 43, "tick": 0, "value": 64 }
  ]
}
```

### Project folder

```
my-song/
  project.json        tempo, key, tracks, device assignments, timeline
  clips/*.json        one file per clip
  devices/*.json      optional device profile overrides (built-ins ship with the daemon)
  patches/*.syx       DX7 voices, plus *.json with named parameters
  history/            per-clip variation history and AI conversations
```

## Piano roll

FL Studio conventions.

- **Tools:** draw, paint, select, slice, mute, delete; right-click deletes; last note length remembered.
- **Editing:** move, edge-resize, Shift-drag copy, Ctrl+arrow transpose, marquee and lasso.
- **Grid:** snap 1/64 to bar, triplets, per-track swing, per-clip length for polymeter.
- **Lanes:** velocity plus CC lanes from the device profile.
- **Helpers:** scale highlight and scale lock, ghost notes from other tracks, chord stamp, strum, quantize, humanize.
- **Undo:** notes, CC and arrangement; an AI commit is one undo step.

## Timeline

- FL-style playlist: one lane per device track, pattern clips placed and repeated over time.
- Loop region, markers for sections, per-track mute and solo.
- Note clips only in v1. CC lives inside clips. Automation clips later.

## AI

The model never writes MIDI bytes. It returns notes in the clip contract through a tool call; the daemon validates against the device profile before anything is shown.

### Clip level

- **Inputs:** text prompt on an empty clip, or existing notes (selection, SMK-37 take, imported `.mid`) plus an action.
- **Context:** key, scale, tempo, clip length, target device profile, other tracks' notes in the same region.
- **Actions:** vary (amount slider), harmonize, continue, fill gaps, simplify, counter-melody or bassline for another device, re-voice for a device's voice limit.
- **Review:** 3 or 4 candidates as ghost notes; audition in the loop; keep, merge part, or discard. Follow-up prompts refine, with the conversation held per clip.
- **Locks:** scale lock, rhythm lock (pitch only changes), pitch lock (rhythm only changes), locked bars or notes.

### Song level (staged)

1. Prompt describes the song. The model returns a section map: sections, bar counts, and a role per device per section.
2. User edits and approves the map; sections become timeline markers.
3. The model fills clips section by section as ghost candidates; each section is accepted or regenerated on its own.
4. Each accepted section is one undo step.

### Offline tools (no API)

Transpose, invert, retrograde, rotate, humanize, Euclidean rhythm, per-step probability, random within scale and range.

### Cost

Fast model for variations, larger model for from-scratch and song planning; both configurable. Device profiles live in a cached system prompt. With no API key the app is fully usable and AI panels are hidden.

## Patches

- **Send:** DX7 single voice to the edit buffer. `.syx` import and export.
- **AI patch design:** the model returns a DX7 voice as named parameters; the daemon packs SysEx and computes the checksum. From a text prompt or by mutating the current patch.
- **Live tweak:** single-parameter DX7 SysEx from sliders.
- **Recall:** each project stores the voice per FM track and resends it on load.
- **Bank writes:** off by default; explicit confirm per device. Devices cannot be relied on to dump voices back, so the project folder is the source of truth.
- **Out of scope in v1:** VA and 8-Bit engine patch design, FM-1 effects settings beyond CC.

## Milestones

1. **M0 spike:** daemon enumerates ports, sends notes to all devices, master clock out, jitter measured; one DX7 voice sent to an FM-1 on Baud Girl v102; loopMIDI test harness.
2. **M1 piano roll:** WebSocket protocol, draw/select/move/resize, snap, velocity lane, loop playback, undo, project folder save and load.
3. **M2 tracks:** device profiles, routing, ghost notes, scale lock, SMK-37 record and play-through, swing, polymeter, `.mid` import and export.
4. **M3 AI clips:** provider trait, prompt-to-clip, selection actions, ghost candidates, locks, per-clip history. **Cut line for a v0.1 release.**
5. **M4 timeline:** playlist, clip placement, markers, arrangement undo.
6. **M5 song AI:** section map, staged fill.
7. **M6 patches:** voice editor, `.syx`, AI patch design, recall.
8. **M7 polish:** offline generative tools, CC lanes, Tailscale mode with token auth, multi-client sync hardening.

## Deferred

Steam Deck target and Deck controls as CC, Mixxx tempo link, groove templates, automation clips, scenes, clock slave mode, L6 Max mixer and recording, audio-to-MIDI, sampling, Dexed hosting, KO II, DDJ-FLX4.

## Risks and open items

- **DX7 SysEx on Baud Girl v102:** edit-buffer voice send is assumed to behave as on stock firmware. Verify in M0.
- **Windows port sharing:** some USB MIDI drivers are single-client, so FL Studio and the daemon may not share a port. Test in M0; loopMIDI as fallback.
- **CC maps:** numbers must be taken from each manual and from the Baud Girl MIDI and SysEx guide before profiles are hard-coded.
- **Closed-source firmware:** Baud Girl's CC and SysEx surface can change between versions; pin the tested version in the profile.
- **Scope:** daemon, timeline and song AI make v1 large. M3 is the fallback release.
- **AI musicality:** mitigated by locks, multiple candidates and humanize.

## References

- M-VAVE FM-1 notes: https://taoofmac.com/space/com/m-vave/fm-1
- FM-1 resource list: https://github.com/cicloid/awesome-fm-1
- FM-1 custom firmware hub and SysEx docs: https://github.com/aroum/fm1-custom-fw
- FM1 Editor and Librarian: https://github.com/benny-sparra/fm1-dx7-patch-importer
- FM-1 factory presets: https://github.com/KingParamount/fm1-factory-presets
- Baud Girl FM-1+VA and SMK-37+VA: https://baudgirl.com/
- MicroFreak quick reference: https://dbroesch.github.io/cheat-sheets/microfreak-cheatsheet.pdf
- Korg NTS-1 mkII: https://www.korg.com/us/products/synthesizers/nts_1_mk2/
