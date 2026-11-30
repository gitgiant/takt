//! The song AI session on the server: one per project. Planning keeps a
//! conversation (so the map can be refined); each section fill is a fresh
//! single-turn request that sees the map and what is already placed. One
//! request runs at a time. Clients see everything in `song` broadcasts; the
//! log and planning conversation are saved to `history/song.json`.

use crate::ai;
use crate::model::SongPlan;
use crate::server::App;
use crate::song::{self, FillRequest, PlanRequest, RawFill, RawPlan, SectionCandidate};
use crate::store;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Default)]
pub struct SongSession {
    loaded: bool,
    messages: Vec<Value>,
    log: Vec<Value>,
    running: Option<Running>,
    error: Option<String>,
    /// A map from the model, waiting for the user to edit and approve it.
    draft: Option<SongPlan>,
    comment: String,
    /// Written sections waiting to be kept, by section index.
    candidates: BTreeMap<usize, SectionCandidate>,
    /// Section whose candidate plays in place of the song there.
    pub audition: Option<usize>,
}

struct Running {
    /// "plan" or "fill".
    kind: &'static str,
    section: Option<usize>,
    model: String,
    chars: usize,
    task: Option<tokio::task::AbortHandle>,
}

enum Job {
    Plan,
    Fill(FillRequest),
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl SongSession {
    fn turns(&self) -> usize {
        self.messages.iter().filter(|m| m["role"] == "assistant").count()
    }

    /// Candidate to audition, if it is still there.
    pub(crate) fn auditioned(&self) -> Option<&SectionCandidate> {
        self.candidates.get(&self.audition?)
    }
}

impl App {
    pub(crate) fn song_msg(&self) -> String {
        let s = self.song.lock().unwrap();
        json!({
            "type": "song",
            "available": self.provider().is_some(),
            "status": if s.running.is_some() { "running" } else if s.error.is_some() { "error" } else { "idle" },
            "kind": s.running.as_ref().map(|r| r.kind),
            "section": s.running.as_ref().and_then(|r| r.section),
            "model": s.running.as_ref().map(|r| r.model.clone()),
            "chars": s.running.as_ref().map(|r| r.chars).unwrap_or(0),
            "error": s.error,
            "draft": s.draft,
            "comment": s.comment,
            "candidates": s.candidates.values().collect::<Vec<_>>(),
            "audition": s.audition,
            "turns": s.turns(),
        })
        .to_string()
    }

    fn song_history_path(&self) -> std::path::PathBuf {
        self.dir.join("history").join("song.json")
    }

    fn load_song_history(&self, s: &mut SongSession) {
        if s.loaded {
            return;
        }
        s.loaded = true;
        if let Ok(v) = std::fs::read(self.song_history_path()).map_err(|_| ()).and_then(|b| serde_json::from_slice::<Value>(&b).map_err(|_| ())) {
            s.messages = v["messages"].as_array().cloned().unwrap_or_default();
            s.log = v["log"].as_array().cloned().unwrap_or_default();
        }
    }

    fn save_song_history(&self, s: &SongSession) {
        let doc = json!({"messages": s.messages, "log": s.log});
        let path = self.song_history_path();
        let mut bytes = serde_json::to_vec_pretty(&doc).unwrap_or_default();
        bytes.push(b'\n');
        let r = std::fs::create_dir_all(path.parent().unwrap()).map_err(anyhow::Error::from).and_then(|_| store::write_atomic(&path, &bytes));
        if let Err(e) = r {
            tracing::warn!("could not save song AI history: {e:#}");
        }
    }

    /// Ask for a song map (or a refined one) in the background.
    pub(crate) fn start_song_plan(self: &Arc<Self>, req: PlanRequest) -> Result<(), String> {
        let (text, system) = {
            let e = self.engine.lock().unwrap();
            (song::plan_text(&e.project, &e.profiles, &req), song::system_prompt(&e.profiles))
        };
        let model = self.ai_cfg.model.clone();
        let mut s = self.song.lock().unwrap();
        self.load_song_history(&mut s);
        let provider = self.provider().ok_or("AI is off: log in to Claude, or start the daemon with ANTHROPIC_API_KEY set")?;
        if s.running.is_some() {
            return Err("song AI is already working".into());
        }
        if req.prompt.trim().is_empty() && !req.follow_up {
            return Err("describe the song".into());
        }
        if !req.follow_up || s.turns() >= ai::MAX_TURNS {
            if !s.messages.is_empty() {
                s.log.push(json!({"at": now(), "event": "new conversation"}));
            }
            s.messages.clear();
        }
        s.messages.push(json!({"role": "user", "content": text}));
        let body = ai::request_with_schema(&model, "high", &system, &s.messages, song::plan_schema());
        s.log.push(json!({"at": now(), "event": "plan", "prompt": req.prompt}));
        drop(s);
        self.run_song(provider, body, "plan", None, model, Job::Plan);
        Ok(())
    }

    /// Write one section in the background.
    pub(crate) fn start_song_fill(self: &Arc<Self>, req: FillRequest) -> Result<(), String> {
        let (text, system) = {
            let e = self.engine.lock().unwrap();
            (song::fill_text(&e.project, &req)?, song::system_prompt(&e.profiles))
        };
        let model = self.ai_cfg.model.clone();
        let mut s = self.song.lock().unwrap();
        self.load_song_history(&mut s);
        let provider = self.provider().ok_or("AI is off: log in to Claude, or start the daemon with ANTHROPIC_API_KEY set")?;
        if s.running.is_some() {
            return Err("song AI is already working".into());
        }
        let body = ai::request_with_schema(&model, "high", &system, &[json!({"role": "user", "content": text})], song::fill_schema());
        s.log.push(json!({"at": now(), "event": "fill", "section": req.section, "prompt": req.prompt}));
        drop(s);
        self.run_song(provider, body, "fill", Some(req.section), model, Job::Fill(req));
        Ok(())
    }

    fn run_song(self: &Arc<Self>, provider: Arc<dyn ai::Provider>, body: Value, kind: &'static str, section: Option<usize>, model: String, job: Job) {
        {
            let mut s = self.song.lock().unwrap();
            s.running = Some(Running { kind, section, model: model.clone(), chars: 0, task: None });
            s.error = None;
        }
        tracing::info!("song AI {kind} with {model}");
        self.broadcast(self.song_msg());
        let weak: Weak<App> = Arc::downgrade(self);
        let last = std::sync::Mutex::new(0usize);
        let progress: ai::Progress = Box::new(move |chars| {
            let Some(app) = weak.upgrade() else { return };
            if let Some(r) = app.song.lock().unwrap().running.as_mut() {
                r.chars = chars;
            }
            let mut l = last.lock().unwrap();
            if chars >= *l + 400 {
                *l = chars;
                app.broadcast(app.song_msg());
            }
        });
        let app = self.clone();
        let handle = tokio::spawn(async move {
            let r = provider.send(body, progress).await;
            app.finish_song(job, r);
        });
        if let Some(r) = self.song.lock().unwrap().running.as_mut() {
            r.task = Some(handle.abort_handle());
        }
    }

    fn finish_song(&self, job: Job, result: Result<Value, String>) {
        // Shape against the project as it is now (engine before song lock).
        let shaped: Result<Shaped, String> = result.as_ref().map_err(Clone::clone).and_then(|msg| {
            let e = self.engine.lock().unwrap();
            match &job {
                Job::Plan => {
                    let raw: RawPlan = ai::parse_json(msg)?;
                    Ok(Shaped::Plan(song::sanitize_plan(&e.project, raw.sections, song::MAX_PLAN_BARS)?, raw.comment))
                }
                Job::Fill(req) => {
                    let raw: RawFill = ai::parse_json(msg)?;
                    Ok(Shaped::Fill(song::shape_fill(&e.project, &e.profiles, req, &raw)?))
                }
            }
        });
        let mut s = self.song.lock().unwrap();
        s.running = None;
        let is_plan = matches!(job, Job::Plan);
        match &result {
            Ok(msg) => {
                if is_plan {
                    s.messages.push(json!({"role": "assistant", "content": msg["content"]}));
                }
                s.log.push(json!({"at": now(), "event": "reply", "model": msg["model"], "usage": msg["usage"]}));
            }
            Err(_) => {
                if is_plan && s.messages.last().is_some_and(|m| m["role"] == "user") {
                    s.messages.pop();
                }
            }
        }
        let mut stop_audition = false;
        match shaped {
            Ok(Shaped::Plan(plan, comment)) => {
                s.draft = Some(plan);
                s.comment = comment.trim().chars().take(400).collect();
                s.error = None;
            }
            Ok(Shaped::Fill(c)) => {
                stop_audition = s.audition == Some(c.section);
                s.candidates.insert(c.section, c);
                s.error = None;
            }
            Err(e) => {
                tracing::warn!("song AI failed: {e}");
                s.error = Some(e);
            }
        }
        self.save_song_history(&s);
        drop(s);
        if stop_audition {
            // The auditioned section was rewritten: play the new version.
            self.refresh_player();
        }
        self.broadcast(self.song_msg());
    }

    pub(crate) fn cancel_song(&self) {
        let mut s = self.song.lock().unwrap();
        if let Some(r) = s.running.take() {
            if let Some(t) = r.task {
                t.abort();
            }
            if r.kind == "plan" && s.messages.last().is_some_and(|m| m["role"] == "user") {
                s.messages.pop();
            }
        }
        drop(s);
        self.broadcast(self.song_msg());
    }

    /// Drop a section's candidate, or with no section the draft map.
    pub(crate) fn discard_song(&self, section: Option<usize>) {
        let mut s = self.song.lock().unwrap();
        s.error = None;
        let mut refresh = false;
        match section {
            Some(i) => {
                s.candidates.remove(&i);
                if s.audition == Some(i) {
                    s.audition = None;
                    refresh = true;
                }
            }
            None => {
                s.draft = None;
                s.comment.clear();
            }
        }
        drop(s);
        if refresh {
            self.refresh_player();
        }
        self.broadcast(self.song_msg());
    }

    /// Approve a map (the edited draft, or an edit of the current map): it is
    /// stored and its sections become the markers, as one undo step. Written
    /// sections that are waiting are dropped, since their sections may have moved.
    pub(crate) fn approve_song(&self, plan: SongPlan) -> Result<(crate::engine::Outcome, u64), String> {
        let cmds = {
            let e = self.engine.lock().unwrap();
            let plan = song::sanitize_plan(&e.project, plan.sections, 256)?;
            song::approve_commands(&e.project, &plan)
        };
        let r = self.apply(crate::engine::Command::Batch { cmds })?;
        {
            let mut s = self.song.lock().unwrap();
            s.draft = None;
            s.comment.clear();
            s.candidates.clear();
            s.audition = None;
            s.error = None;
            s.log.push(json!({"at": now(), "event": "approved"}));
            self.save_song_history(&s);
        }
        self.refresh_player();
        self.broadcast(self.song_msg());
        Ok(r)
    }

    /// Loop a written section in place of what the song has there; None stops.
    pub(crate) fn audition_song(&self, section: Option<usize>) {
        {
            let mut s = self.song.lock().unwrap();
            s.audition = section.filter(|i| s.candidates.contains_key(i));
        }
        self.refresh_player();
        self.broadcast(self.song_msg());
    }

    /// Keep a written section as one undo step.
    pub(crate) fn keep_song(&self, section: usize) -> Result<(crate::engine::Outcome, u64), String> {
        let cand = self.song.lock().unwrap().candidates.get(&section).cloned().ok_or("nothing written for this section")?;
        let cmds = {
            let e = self.engine.lock().unwrap();
            song::fill_commands(&e.project, &cand)?
        };
        let r = self.apply(crate::engine::Command::Batch { cmds })?;
        {
            let mut s = self.song.lock().unwrap();
            s.candidates.remove(&section);
            let was = s.audition == Some(section);
            if was {
                s.audition = None;
            }
            s.log.push(json!({"at": now(), "event": "kept", "section": section, "name": cand.name}));
            self.save_song_history(&s);
            drop(s);
            if was {
                self.refresh_player();
            }
        }
        self.broadcast(self.song_msg());
        Ok(r)
    }

    fn refresh_player(&self) {
        let e = self.engine.lock().unwrap();
        self.player.update(self.snapshot(&e));
    }
}

enum Shaped {
    Plan(SongPlan, String),
    Fill(SectionCandidate),
}
