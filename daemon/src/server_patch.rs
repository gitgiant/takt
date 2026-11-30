//! Patches on the server: keeping each DX7 track's device in step with its
//! patch, live parameter tweaks, `.syx` import and export, and AI patch
//! design sessions (one per track).
//!
//! The daemon remembers the voice dump last sent to each track. After every
//! edit (and at startup) it sends a full voice to any track whose dump would
//! differ, so loading a project, undo, re-routing and assigning a patch all
//! recall the right voice. Live tweaks send single-parameter changes and
//! patch the remembered dump, so committing the tweak does not resend.

use crate::dx7::{self, Voice};
use crate::engine::Command;
use crate::model::Patch;
use crate::patch::{self, PatchCandidate, PatchRequest};
use crate::server::App;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Weak};

#[derive(Default)]
pub struct PatchSession {
    running: Option<Running>,
    error: Option<String>,
    candidates: Vec<PatchCandidate>,
    /// Candidate sent to the device in place of the track's patch.
    pub trying: Option<u32>,
    mutate: bool,
}

struct Running {
    model: String,
    chars: usize,
    task: Option<tokio::task::AbortHandle>,
}

impl PatchSession {
    fn tried(&self) -> Option<&Voice> {
        self.candidates.iter().find(|c| Some(c.id) == self.trying).map(|c| &c.voice)
    }
}

impl App {
    pub(crate) fn patch_msg(&self) -> String {
        let sessions = self.patch_ai.lock().unwrap();
        let views: serde_json::Map<String, Value> = sessions
            .iter()
            .filter(|(_, s)| s.running.is_some() || s.error.is_some() || !s.candidates.is_empty())
            .map(|(k, s)| {
                (
                    k.clone(),
                    json!({
                        "status": if s.running.is_some() { "running" } else if s.error.is_some() { "error" } else { "idle" },
                        "error": s.error,
                        "model": s.running.as_ref().map(|r| r.model.clone()),
                        "chars": s.running.as_ref().map(|r| r.chars).unwrap_or(0),
                        "candidates": s.candidates,
                        "trying": s.trying,
                        "mutate": s.mutate,
                    }),
                )
            })
            .collect();
        json!({"type": "patch", "available": self.provider().is_some(), "sessions": views}).to_string()
    }

    /// Send a full voice to every routed DX7 track whose device does not have
    /// it yet. `force` resends one track regardless.
    pub(crate) fn sync_patches(&self, force: Option<&str>) {
        let wanted: Vec<(String, String, Vec<u8>)> = {
            let e = self.engine.lock().unwrap();
            let trying = self.patch_ai.lock().unwrap();
            patch::routed(&e.project, &e.profiles)
                .into_iter()
                .chain(
                    // A candidate being tried counts even before the track has a patch.
                    e.project.meta.tracks.iter().filter(|t| !t.port.is_empty() && t.patch.is_none()).filter_map(|t| {
                        let v = trying.get(&t.id)?.tried()?.clone();
                        Some((t.id.clone(), t.port.clone(), t.channel, v))
                    }),
                )
                .filter_map(|(id, port, ch, v)| {
                    let v = trying.get(&id).and_then(|s| s.tried()).cloned().unwrap_or(v);
                    Some((id, port, v.to_syx(ch).ok()?))
                })
                .collect()
        };
        let thru = self.player.thru();
        let mut sent = self.patch_sent.lock().unwrap();
        for (track, port, bytes) in wanted {
            let entry = (port.clone(), bytes);
            if force != Some(track.as_str()) && sent.get(&track) == Some(&entry) {
                continue;
            }
            thru.send(&port, &entry.1);
            tracing::info!("sent voice to {track} ({port})");
            sent.insert(track, entry);
        }
    }

    /// A live tweak: one parameter to the device now, not an undo step.
    /// The client commits the edited patch with `setPatch` when done.
    pub(crate) fn patch_param(&self, track: &str, param: u16, value: u8) -> Result<(), String> {
        let (port, channel) = {
            let e = self.engine.lock().unwrap();
            let t = e.project.meta.tracks.iter().find(|t| t.id == track).ok_or("no such track")?;
            if !patch::takes_dx7(&e.project, &e.profiles, track) {
                return Err("this track's device does not take DX7 voices".into());
            }
            (t.port.clone(), t.channel)
        };
        let msg = dx7::param_change(channel, param, value)?;
        if port.is_empty() {
            return Ok(());
        }
        self.player.thru().send(&port, &msg);
        // The device now holds the tweaked voice: keep the remembered dump in step.
        if (param as usize) < dx7::VCED_LEN {
            if let Some((_, d)) = self.patch_sent.lock().unwrap().get_mut(track) {
                if d.len() == dx7::SINGLE_VOICE_SYX_LEN {
                    d[6 + param as usize] = value;
                    d[6 + dx7::VCED_LEN] = dx7::checksum(&d[6..6 + dx7::VCED_LEN]);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn start_patch_ai(self: &Arc<Self>, req: PatchRequest) -> Result<(), String> {
        let provider = self.provider().ok_or("AI is off: log in to Claude, or start the daemon with ANTHROPIC_API_KEY set")?;
        let (text, _device, _current) = {
            let e = self.engine.lock().unwrap();
            patch::user_text(&e.project, &e.profiles, &req)?
        };
        // New voices get the larger model; variations the fast one.
        let (model, effort) = if req.mutate { (self.ai_cfg.fast_model.clone(), "medium") } else { (self.ai_cfg.model.clone(), "high") };
        let body = crate::ai::request_with_schema(&model, effort, &patch::system_prompt(), &[json!({"role": "user", "content": text})], patch::schema());
        let track = req.track.clone();
        {
            let mut sessions = self.patch_ai.lock().unwrap();
            let s = sessions.entry(track.clone()).or_default();
            if s.running.is_some() {
                return Err("already designing a voice for this track".into());
            }
            s.running = Some(Running { model: model.clone(), chars: 0, task: None });
            s.error = None;
            s.mutate = req.mutate;
        }
        tracing::info!("patch AI for '{track}' with {model}");
        self.broadcast(self.patch_msg());
        let weak: Weak<App> = Arc::downgrade(self);
        let progress_track = track.clone();
        let last = std::sync::Mutex::new(0usize);
        let progress: crate::ai::Progress = Box::new(move |chars| {
            let Some(app) = weak.upgrade() else { return };
            if let Some(r) = app.patch_ai.lock().unwrap().get_mut(&progress_track).and_then(|s| s.running.as_mut()) {
                r.chars = chars;
            }
            let mut l = last.lock().unwrap();
            if chars >= *l + 400 {
                *l = chars;
                app.broadcast(app.patch_msg());
            }
        });
        let app = self.clone();
        let task_track = track.clone();
        let handle = tokio::spawn(async move {
            let r = provider.send(body, progress).await;
            app.finish_patch_ai(&task_track, r);
        });
        if let Some(r) = self.patch_ai.lock().unwrap().get_mut(&track).and_then(|s| s.running.as_mut()) {
            r.task = Some(handle.abort_handle());
        }
        Ok(())
    }

    fn finish_patch_ai(&self, track: &str, r: Result<Value, String>) {
        let was_trying;
        {
            let mut sessions = self.patch_ai.lock().unwrap();
            let s = sessions.entry(track.to_string()).or_default();
            s.running = None;
            was_trying = s.trying.take().is_some();
            match r.and_then(|m| patch::candidates(&m)) {
                Ok(c) => {
                    s.candidates = c;
                    s.error = None;
                }
                Err(e) => {
                    tracing::warn!("patch AI for '{track}' failed: {e}");
                    s.error = Some(e);
                }
            }
        }
        if was_trying {
            self.sync_patches(None);
        }
        self.broadcast(self.patch_msg());
    }

    pub(crate) fn cancel_patch_ai(&self, track: &str) {
        if let Some(s) = self.patch_ai.lock().unwrap().get_mut(track) {
            if let Some(t) = s.running.take().and_then(|r| r.task) {
                t.abort();
            }
        }
        self.broadcast(self.patch_msg());
    }

    /// Send a candidate to the device in place of the patch; None goes back.
    pub(crate) fn try_patch(&self, track: &str, candidate: Option<u32>) {
        if let Some(s) = self.patch_ai.lock().unwrap().get_mut(track) {
            s.trying = candidate.filter(|id| s.candidates.iter().any(|c| c.id == *id));
        }
        self.sync_patches(None);
        self.broadcast(self.patch_msg());
    }

    pub(crate) fn discard_patch_ai(&self, track: &str) {
        self.patch_ai.lock().unwrap().remove(track);
        self.sync_patches(None);
        self.broadcast(self.patch_msg());
    }

    /// Keep a candidate as the track's patch, as one undo step. With
    /// `as_new` (or no patch yet) it becomes a new patch; otherwise it
    /// replaces the voice of the track's patch.
    pub(crate) fn keep_patch(&self, track: &str, candidate: u32, as_new: bool) -> Result<(crate::engine::Outcome, u64), String> {
        let voice = {
            let sessions = self.patch_ai.lock().unwrap();
            let s = sessions.get(track).ok_or("no voices for this track")?;
            s.candidates.iter().find(|c| c.id == candidate).ok_or("no such voice")?.voice.clone()
        };
        let cmd = {
            let e = self.engine.lock().unwrap();
            let t = e.project.meta.tracks.iter().find(|t| t.id == track).ok_or("no such track")?;
            match (&t.patch, as_new) {
                (Some(id), false) => Command::SetPatch { patch: Patch { id: id.clone(), voice } },
                _ => {
                    let id = patch::patch_id(&e.project, &voice.name);
                    Command::Batch {
                        cmds: vec![
                            Command::SetPatch { patch: Patch { id: id.clone(), voice } },
                            Command::UpdateTrack { track: crate::model::Track { patch: Some(id), ..t.clone() } },
                        ],
                    }
                }
            }
        };
        self.patch_ai.lock().unwrap().remove(track);
        let r = self.apply(cmd);
        self.sync_patches(None);
        self.broadcast(self.patch_msg());
        r
    }

    /// `.syx` export: one patch as a single voice, or several as a 32-voice bank.
    pub(crate) fn export_syx(&self, ids: &[String]) -> Result<(String, Vec<u8>), String> {
        let e = self.engine.lock().unwrap();
        let voices: Vec<&Voice> = ids
            .iter()
            .map(|id| e.project.patches.get(id).map(|p| &p.voice).ok_or_else(|| format!("no patch '{id}'")))
            .collect::<Result<_, _>>()?;
        match voices.as_slice() {
            [] => Err("no patches to export".into()),
            [v] => Ok((format!("{}.syx", ids[0]), v.to_syx(1)?)),
            vs if vs.len() <= 32 => {
                let owned: Vec<Voice> = vs.iter().map(|v| (*v).clone()).collect();
                Ok((format!("{}-bank.syx", e.project.meta.name), dx7::bank_syx(&owned, 1)))
            }
            _ => Err("a bank holds 32 voices".into()),
        }
    }
}

/// Last voice dump sent per track, with the port it went to.
pub type Sent = HashMap<String, (String, Vec<u8>)>;
