//! AI sessions on the server: one conversation and candidate set per clip.
//!
//! A request runs as a background task; clients see progress and results in
//! `ai` broadcasts. Conversations are append-only (each turn adds the user
//! context and the model's full reply, thinking blocks included) and saved to
//! `history/<clip>.json` with a log of what was asked and kept.

use crate::ai::{self, AiRequest, Candidate, Plan};
use crate::engine::Command;
use crate::model::Note;
use crate::server::App;
use crate::store;
use serde_json::{Value, json};
use std::sync::{Arc, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Default)]
pub struct Session {
    loaded: bool,
    messages: Vec<Value>,
    log: Vec<Value>,
    running: Option<Running>,
    error: Option<String>,
    candidates: Vec<Candidate>,
    plan: Option<Plan>,
    /// Candidate currently auditioned in the loop.
    pub audition: Option<u32>,
}

struct Running {
    model: String,
    chars: usize,
    task: Option<tokio::task::AbortHandle>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl Session {
    pub(crate) fn turns(&self) -> usize {
        self.messages.iter().filter(|m| m["role"] == "assistant").count()
    }
    fn view(&self) -> Value {
        json!({
            "status": if self.running.is_some() { "running" } else if self.error.is_some() { "error" } else { "idle" },
            "error": self.error,
            "model": self.running.as_ref().map(|r| r.model.clone()),
            "chars": self.running.as_ref().map(|r| r.chars).unwrap_or(0),
            "candidates": self.candidates,
            "action": self.plan.as_ref().map(|p| p.req.action),
            "turns": self.turns(),
            "audition": self.audition,
        })
    }
}

impl App {
    pub(crate) fn ai_msg(&self) -> String {
        let sessions = self.sessions.lock().unwrap();
        let views: serde_json::Map<String, Value> = sessions
            .iter()
            .filter(|(_, s)| s.running.is_some() || s.error.is_some() || !s.candidates.is_empty() || s.turns() > 0)
            .map(|(k, s)| (k.clone(), s.view()))
            .collect();
        json!({
            "type": "ai",
            "available": self.provider().is_some(),
            "login": self.ai_login.lock().unwrap().as_str(),
            "models": {"model": self.ai_cfg.model, "fastModel": self.ai_cfg.fast_model},
            "sessions": views,
        })
        .to_string()
    }

    fn history_path(&self, clip: &str) -> std::path::PathBuf {
        self.dir.join("history").join(format!("{clip}.json"))
    }

    fn load_history(&self, s: &mut Session, clip: &str) {
        if s.loaded {
            return;
        }
        s.loaded = true;
        if let Ok(bytes) = std::fs::read(self.history_path(clip)) {
            if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                s.messages = v["messages"].as_array().cloned().unwrap_or_default();
                s.log = v["log"].as_array().cloned().unwrap_or_default();
            }
        }
    }

    fn save_history(&self, clip: &str, s: &Session) {
        let doc = json!({"clip": clip, "messages": s.messages, "log": s.log});
        let path = self.history_path(clip);
        let mut bytes = serde_json::to_vec_pretty(&doc).unwrap_or_default();
        bytes.push(b'\n');
        let r = std::fs::create_dir_all(path.parent().unwrap()).map_err(anyhow::Error::from).and_then(|_| store::write_atomic(&path, &bytes));
        if let Err(e) = r {
            tracing::warn!("could not save AI history for '{clip}': {e:#}");
        }
    }

    /// Start a request in the background. Returns the clip it writes into.
    pub(crate) fn start_ai(self: &Arc<Self>, req: AiRequest) -> Result<String, String> {
        let provider = self.provider().ok_or("AI is off: log in to Claude, or start the daemon with ANTHROPIC_API_KEY set")?;
        let (plan, system) = {
            let e = self.engine.lock().unwrap();
            (ai::plan(&e.project, &e.profiles, &self.ai_cfg, req)?, ai::system_prompt(&e.profiles))
        };
        let clip = plan.target_clip.clone();
        let body = {
            let mut sessions = self.sessions.lock().unwrap();
            let s = sessions.entry(clip.clone()).or_default();
            self.load_history(s, &clip);
            if s.running.is_some() {
                return Err("already working on this clip".into());
            }
            if !plan.req.follow_up || s.turns() >= ai::MAX_TURNS {
                if !s.messages.is_empty() {
                    s.log.push(json!({"at": now(), "event": "new conversation"}));
                }
                s.messages.clear();
            }
            s.messages.push(json!({"role": "user", "content": plan.user_text}));
            s.running = Some(Running { model: plan.model.clone(), chars: 0, task: None });
            s.error = None;
            ai::request_body(&plan.model, plan.effort, &system, &s.messages)
        };
        tracing::info!("AI {:?} on '{clip}' with {}", plan.req.action, plan.model);
        self.broadcast(self.ai_msg());

        let weak: Weak<App> = Arc::downgrade(self);
        let progress_clip = clip.clone();
        let last = std::sync::Mutex::new(0usize);
        let progress: ai::Progress = Box::new(move |chars| {
            let Some(app) = weak.upgrade() else { return };
            if let Some(r) = app.sessions.lock().unwrap().get_mut(&progress_clip).and_then(|s| s.running.as_mut()) {
                r.chars = chars;
            }
            let mut l = last.lock().unwrap();
            if chars >= *l + 400 {
                *l = chars;
                app.broadcast(app.ai_msg());
            }
        });
        let app = self.clone();
        let task_clip = clip.clone();
        let handle = tokio::spawn(async move {
            let r = provider.send(body, progress).await;
            app.finish_ai(&task_clip, plan, r);
        });
        if let Some(r) = self.sessions.lock().unwrap().get_mut(&clip).and_then(|s| s.running.as_mut()) {
            r.task = Some(handle.abort_handle());
        }
        Ok(clip)
    }

    fn finish_ai(&self, clip: &str, plan: Plan, result: Result<Value, String>) {
        let target = self.engine.lock().unwrap().project.clips.get(clip).cloned();
        let mut sessions = self.sessions.lock().unwrap();
        let s = sessions.entry(clip.to_string()).or_default();
        s.running = None;
        match result {
            Err(e) => {
                // The turn never happened: drop the unanswered user message.
                if s.messages.last().is_some_and(|m| m["role"] == "user") {
                    s.messages.pop();
                }
                tracing::warn!("AI request on '{clip}' failed: {e}");
                s.error = Some(e);
            }
            Ok(msg) => {
                s.messages.push(json!({"role": "assistant", "content": msg["content"]}));
                let parsed = ai::parse_output(&msg).and_then(|out| {
                    let t = target.as_ref().ok_or("the clip was removed")?;
                    Ok(ai::candidates(&plan, t, &out))
                });
                let entry = json!({
                    "at": now(),
                    "event": "request",
                    "action": plan.req.action,
                    "prompt": plan.req.prompt,
                    "model": msg["model"],
                    "usage": msg["usage"],
                });
                s.log.push(entry);
                match parsed {
                    Ok(c) if c.is_empty() => s.error = Some("the model returned no candidates".into()),
                    Ok(c) => {
                        s.candidates = c;
                        s.plan = Some(plan);
                        s.error = None;
                    }
                    Err(e) => s.error = Some(e),
                }
                self.save_history(clip, s);
            }
        }
        drop(sessions);
        self.set_audition(clip, None);
        self.broadcast(self.ai_msg());
    }

    pub(crate) fn cancel_ai(&self, clip: &str) {
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(s) = sessions.get_mut(clip) {
            if let Some(r) = s.running.take() {
                if let Some(t) = r.task {
                    t.abort();
                }
                if s.messages.last().is_some_and(|m| m["role"] == "user") {
                    s.messages.pop();
                }
            }
        }
        drop(sessions);
        self.broadcast(self.ai_msg());
    }

    /// Drop the candidates; `reset` also starts a new conversation.
    pub(crate) fn discard_ai(&self, clip: &str, reset: bool) {
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(s) = sessions.get_mut(clip) {
            s.candidates.clear();
            s.plan = None;
            s.error = None;
            if reset {
                self.load_history(s, clip);
                if !s.messages.is_empty() {
                    s.messages.clear();
                    s.log.push(json!({"at": now(), "event": "new conversation"}));
                    self.save_history(clip, s);
                }
            }
        }
        drop(sessions);
        self.set_audition(clip, None);
        self.broadcast(self.ai_msg());
    }

    /// Loop a candidate in place of the clip (None: back to the clip).
    pub(crate) fn set_audition(&self, clip: &str, candidate: Option<u32>) {
        let notes: Option<Vec<Note>> = {
            let mut sessions = self.sessions.lock().unwrap();
            let s = sessions.get_mut(clip);
            match (s, candidate) {
                (Some(s), Some(id)) => {
                    let notes = s.candidates.iter().find(|c| c.id == id).map(|c| c.notes.clone());
                    s.audition = notes.as_ref().map(|_| id);
                    notes
                }
                (Some(s), None) => {
                    s.audition = None;
                    None
                }
                (None, _) => None,
            }
        };
        {
            let mut a = self.audition.lock().unwrap();
            match notes {
                Some(n) => *a = Some((clip.to_string(), n)),
                None if a.as_ref().is_some_and(|(c, _)| c == clip) => *a = None,
                None => {}
            }
        }
        let e = self.engine.lock().unwrap();
        self.player.update(self.snapshot(&e));
    }

    /// Keep a candidate (optionally only bars `a..=b`) as one undo step.
    pub(crate) fn keep_ai(&self, clip: &str, candidate: u32, bars: Option<(u32, u32)>) -> Result<(crate::engine::Outcome, u64), String> {
        let (plan, cand) = {
            let sessions = self.sessions.lock().unwrap();
            let s = sessions.get(clip).ok_or("no candidates for this clip")?;
            let c = s.candidates.iter().find(|c| c.id == candidate).ok_or("no such candidate")?;
            (s.plan.clone().ok_or("no candidates for this clip")?, c.clone())
        };
        let target = self.engine.lock().unwrap().project.clips.get(clip).cloned().ok_or("the clip was removed")?;
        // Recombine against the clip as it is now, so edits made while waiting survive.
        let notes = ai::combine(&target, &plan.scope, &cand.generated, &plan.device, bars);
        let ids: Vec<u64> = target.notes.iter().map(|n| n.id).collect();
        let r = self.apply(Command::Batch {
            cmds: vec![
                Command::DeleteNotes { clip: clip.into(), ids },
                Command::AddNotes { clip: clip.into(), notes: notes.into_iter().map(|n| Note { id: 0, ..n }).collect() },
            ],
        })?;
        {
            let mut sessions = self.sessions.lock().unwrap();
            if let Some(s) = sessions.get_mut(clip) {
                s.log.push(json!({"at": now(), "event": "kept", "candidate": cand.name, "bars": bars}));
                s.candidates.clear();
                s.plan = None;
                self.save_history(clip, s);
            }
        }
        self.set_audition(clip, None);
        self.broadcast(self.ai_msg());
        Ok(r)
    }
}
