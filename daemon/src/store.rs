//! Project folder: `project.json` + `clips/*.json`. Every file is written to a
//! temp file, flushed, then renamed over the old one, so a crash mid-save
//! leaves either the old or the new file, never half of one.

use crate::model::*;
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;

pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension().and_then(|e| e.to_str()).unwrap_or("")
    ));
    {
        let mut f = fs::File::create(&tmp).with_context(|| format!("create {}", tmp.display()))?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path).with_context(|| format!("rename into {}", path.display()))?;
    Ok(())
}

fn to_json<T: serde::Serialize>(v: &T) -> Result<Vec<u8>> {
    let mut s = serde_json::to_vec_pretty(v)?;
    s.push(b'\n');
    Ok(s)
}

pub fn save(dir: &Path, p: &Project) -> Result<()> {
    let clips_dir = dir.join("clips");
    fs::create_dir_all(&clips_dir)?;
    fs::create_dir_all(dir.join("patches"))?;
    fs::create_dir_all(dir.join("history"))?;
    for (id, clip) in &p.clips {
        if !valid_id(id) {
            bail!("invalid clip id '{id}'");
        }
        let path = clips_dir.join(format!("{id}.json"));
        let bytes = to_json(clip)?;
        // Skip unchanged files so git diffs and disk writes stay small.
        if fs::read(&path).ok().as_deref() != Some(&bytes[..]) {
            write_atomic(&path, &bytes)?;
        }
    }
    // Remove clip files for clips that no longer exist.
    for entry in fs::read_dir(&clips_dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "json") {
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if !p.clips.contains_key(stem) {
                fs::remove_file(&path)?;
            }
        }
    }
    // Patches: named parameters plus a single-voice .syx for other tools.
    let patches_dir = dir.join("patches");
    for (id, patch) in &p.patches {
        if !valid_id(id) {
            bail!("invalid patch id '{id}'");
        }
        let path = patches_dir.join(format!("{id}.json"));
        let bytes = to_json(patch)?;
        if fs::read(&path).ok().as_deref() != Some(&bytes[..]) {
            write_atomic(&path, &bytes)?;
            if let Ok(syx) = patch.voice.to_syx(1) {
                write_atomic(&patches_dir.join(format!("{id}.syx")), &syx)?;
            }
        }
    }
    // A removed patch takes its .syx copy with it; other .syx files stay.
    for entry in fs::read_dir(&patches_dir)? {
        let path = entry?.path();
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        if path.extension().is_some_and(|e| e == "json") && !p.patches.contains_key(stem) {
            fs::remove_file(&path)?;
            let _ = fs::remove_file(path.with_extension("syx"));
        }
    }
    write_atomic(&dir.join("project.json"), &to_json(&p.meta)?)?;
    Ok(())
}

pub fn load(dir: &Path) -> Result<Project> {
    let meta: ProjectMeta = serde_json::from_slice(
        &fs::read(dir.join("project.json")).with_context(|| format!("read {}/project.json", dir.display()))?,
    )
    .context("parse project.json")?;
    if meta.version > PROJECT_VERSION {
        bail!("project version {} is newer than this build ({PROJECT_VERSION})", meta.version);
    }
    let mut clips = BTreeMap::new();
    let clips_dir = dir.join("clips");
    if clips_dir.is_dir() {
        for entry in fs::read_dir(&clips_dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "json") {
                let clip: Clip = serde_json::from_slice(&fs::read(&path)?)
                    .with_context(|| format!("parse {}", path.display()))?;
                clips.insert(clip.clip.clone(), clip);
            }
        }
    }
    let mut patches = BTreeMap::new();
    let patches_dir = dir.join("patches");
    if patches_dir.is_dir() {
        for entry in fs::read_dir(&patches_dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "json") {
                let patch: Patch = serde_json::from_slice(&fs::read(&path)?).with_context(|| format!("parse {}", path.display()))?;
                patches.insert(patch.id.clone(), patch);
            }
        }
    }
    let mut p = Project { meta, clips, patches };
    // Repair: ids must be unique and below next_note_id.
    let mut max_id = 0;
    for c in p.clips.values_mut() {
        for n in &mut c.notes {
            if n.id == 0 {
                n.id = u64::MAX; // placeholder, reassigned below
            }
            if n.id != u64::MAX {
                max_id = max_id.max(n.id);
            }
        }
    }
    let mut next = p.meta.next_note_id.max(max_id + 1);
    for c in p.clips.values_mut() {
        for n in &mut c.notes {
            if n.id == u64::MAX {
                n.id = next;
                next += 1;
            }
        }
    }
    p.meta.next_note_id = next;
    Ok(p)
}

pub fn load_or_create(dir: &Path, name: &str) -> Result<Project> {
    if dir.join("project.json").exists() {
        load(dir)
    } else {
        let p = Project::new(name);
        save(dir, &p)?;
        Ok(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_clip_removal() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = Project::new("song");
        p.clips.get_mut("clip-1").unwrap().notes.push(Note {
            id: 1,
            pitch: 38,
            start: 0,
            length: 480,
            velocity: 100,
            muted: false, chance: 100,
        });
        let mut extra = p.clips["clip-1"].clone();
        extra.clip = "bass-a".into();
        p.clips.insert("bass-a".into(), extra);
        p.meta.next_note_id = 2;
        save(dir.path(), &p).unwrap();
        assert_eq!(load(dir.path()).unwrap(), p);

        p.clips.remove("bass-a");
        save(dir.path(), &p).unwrap();
        assert!(!dir.path().join("clips/bass-a.json").exists());
        assert_eq!(load(dir.path()).unwrap(), p);
    }

    #[test]
    fn patches_roundtrip_with_syx_copies() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = Project::new("song");
        let voice = crate::dx7::Voice { name: "PAD".into(), ..crate::dx7::Voice::init() };
        p.patches.insert("pad".into(), Patch { id: "pad".into(), voice: voice.clone() });
        fs::create_dir_all(dir.path().join("patches")).unwrap();
        fs::write(dir.path().join("patches/imported.syx"), b"keep me").unwrap();
        save(dir.path(), &p).unwrap();
        assert_eq!(load(dir.path()).unwrap(), p);
        let syx = fs::read(dir.path().join("patches/pad.syx")).unwrap();
        assert_eq!(crate::dx7::Voice::from_syx(&syx).unwrap(), voice);
        p.patches.clear();
        save(dir.path(), &p).unwrap();
        assert!(!dir.path().join("patches/pad.json").exists() && !dir.path().join("patches/pad.syx").exists());
        assert!(dir.path().join("patches/imported.syx").exists(), "other .syx files stay");
    }

    #[test]
    fn hand_written_clip_without_ids_gets_ids() {
        let dir = tempfile::tempdir().unwrap();
        save(dir.path(), &Project::new("x")).unwrap();
        fs::write(
            dir.path().join("clips/bass-a.json"),
            r#"{"clip":"bass-a","device":"nts1mk2","lengthTicks":15360,"key":"D","scale":"dorian","bpm":92,
               "notes":[{"pitch":38,"start":0,"length":480,"velocity":100},{"pitch":41,"start":480,"length":480,"velocity":90}],
               "cc":[{"cc":43,"tick":0,"value":64}]}"#,
        )
        .unwrap();
        let p = load(dir.path()).unwrap();
        let ids: Vec<u64> = p.clips["bass-a"].notes.iter().map(|n| n.id).collect();
        assert_eq!(ids, vec![1, 2]);
        assert_eq!(p.meta.next_note_id, 3);
    }
}
