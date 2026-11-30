//! MIDI I/O behind a small trait so the scheduler can run against real ports
//! (midir: WinMM on Windows, ALSA on Linux with `--features alsa`) or a mock.

use anyhow::Result;
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub trait MidiOut: Send {
    fn send(&mut self, msg: &[u8]) -> Result<()>;
}

pub trait MidiBackend: Send + Sync {
    fn output_names(&self) -> Vec<String>;
    fn input_names(&self) -> Vec<String>;
    /// Open the first output whose name contains `pattern` (case-insensitive).
    fn open_output(&self, pattern: &str) -> Result<(String, Box<dyn MidiOut>)>;
    /// Listen on the first input matching `pattern`. The callback gets
    /// (arrival time, bytes). Dropping the handle closes the port.
    fn open_input(
        &self,
        pattern: &str,
        on_msg: Box<dyn FnMut(Instant, &[u8]) + Send>,
    ) -> Result<(String, Box<dyn Send>)>;
}

pub fn matches(name: &str, pattern: &str) -> bool {
    !pattern.is_empty() && name.to_lowercase().contains(&pattern.to_lowercase())
}

/// Index of the port for `pattern`: an exact (case-insensitive) name wins over
/// a substring match, so two units named "FM-1" and "2- FM-1" stay distinct.
pub fn pick<S: AsRef<str>>(names: &[S], pattern: &str) -> Option<usize> {
    names
        .iter()
        .position(|n| !pattern.is_empty() && n.as_ref().eq_ignore_ascii_case(pattern))
        .or_else(|| names.iter().position(|n| matches(n.as_ref(), pattern)))
}

/// Numbers repeated port names in order ("FM-1 Midi", "FM-1 Midi #2"), so two
/// identical units (WinMM gives both the same name) can be told apart and
/// picked separately. The numbering follows the driver's port order.
pub fn dedupe(names: Vec<String>) -> Vec<String> {
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    names
        .into_iter()
        .map(|n| {
            let k = seen.entry(n.to_lowercase()).or_insert(0);
            *k += 1;
            if *k == 1 { n } else { format!("{n} #{k}") }
        })
        .collect()
}

pub fn default_backend() -> Arc<dyn MidiBackend> {
    #[cfg(any(windows, feature = "alsa"))]
    {
        Arc::new(real::Midir)
    }
    #[cfg(not(any(windows, feature = "alsa")))]
    {
        tracing::warn!("built without a MIDI backend (Linux without --features alsa); no ports");
        Arc::new(Mock::new(vec![]))
    }
}

#[cfg(any(windows, feature = "alsa"))]
mod real {
    use super::*;
    use anyhow::anyhow;
    use midir::{MidiInput, MidiOutput, MidiOutputConnection};

    pub struct Midir;

    struct Conn(MidiOutputConnection);
    impl MidiOut for Conn {
        fn send(&mut self, msg: &[u8]) -> Result<()> {
            self.0.send(msg).map_err(|e| anyhow!("send: {e}"))
        }
    }

    impl MidiBackend for Midir {
        fn output_names(&self) -> Vec<String> {
            let Ok(out) = MidiOutput::new("takt") else { return vec![] };
            dedupe(out.ports().iter().map(|p| out.port_name(p).unwrap_or_default()).collect())
        }
        fn input_names(&self) -> Vec<String> {
            let Ok(inp) = MidiInput::new("takt") else { return vec![] };
            dedupe(inp.ports().iter().map(|p| inp.port_name(p).unwrap_or_default()).collect())
        }
        fn open_output(&self, pattern: &str) -> Result<(String, Box<dyn MidiOut>)> {
            let out = MidiOutput::new("takt")?;
            let ports = out.ports();
            let names = dedupe(ports.iter().map(|p| out.port_name(p).unwrap_or_default()).collect());
            let i = pick(&names, pattern).ok_or_else(|| anyhow!("no MIDI output matching '{pattern}'"))?;
            let name = names[i].clone();
            let conn = out
                .connect(&ports[i], "takt-out")
                .map_err(|e| anyhow!("open '{name}': {e} (port may be in use by another app)"))?;
            Ok((name, Box::new(Conn(conn))))
        }
        fn open_input(
            &self,
            pattern: &str,
            mut on_msg: Box<dyn FnMut(Instant, &[u8]) + Send>,
        ) -> Result<(String, Box<dyn Send>)> {
            let mut inp = MidiInput::new("takt")?;
            // Drop SysEx and timing (clock, active sensing) at the driver.
            inp.ignore(midir::Ignore::All);
            let ports = inp.ports();
            let names = dedupe(ports.iter().map(|p| inp.port_name(p).unwrap_or_default()).collect());
            let i = pick(&names, pattern).ok_or_else(|| anyhow!("no MIDI input matching '{pattern}'"))?;
            let name = names[i].clone();
            let conn = inp
                .connect(&ports[i], "takt-in", move |_, msg, _| on_msg(Instant::now(), msg), ())
                .map_err(|e| anyhow!("open '{name}': {e} (port may be in use by another app)"))?;
            Ok((name, Box::new(conn)))
        }
    }
}

type Listener = Box<dyn FnMut(Instant, &[u8]) + Send>;

/// Records everything sent, for tests and builds without a backend. Inputs
/// are fed by [`Mock::inject`].
pub struct Mock {
    ports: Vec<String>,
    inputs: Vec<String>,
    pub sent: Arc<Mutex<Vec<(String, Instant, Vec<u8>)>>>,
    listeners: Arc<Mutex<Vec<(u64, String, Listener)>>>,
    next_listener: Mutex<u64>,
}

impl Mock {
    pub fn new(ports: Vec<String>) -> Self {
        Self::with_inputs(ports, vec![])
    }
    pub fn with_inputs(ports: Vec<String>, inputs: Vec<String>) -> Self {
        Mock {
            ports,
            inputs,
            sent: Arc::new(Mutex::new(vec![])),
            listeners: Arc::new(Mutex::new(vec![])),
            next_listener: Mutex::new(0),
        }
    }
    /// Deliver a message as if it arrived on input port `name`.
    pub fn inject(&self, name: &str, msg: &[u8]) {
        for (_, n, f) in self.listeners.lock().unwrap().iter_mut() {
            if n == name {
                f(Instant::now(), msg);
            }
        }
    }
    pub fn open_inputs(&self) -> usize {
        self.listeners.lock().unwrap().len()
    }
}

struct MockOut {
    name: String,
    sent: Arc<Mutex<Vec<(String, Instant, Vec<u8>)>>>,
}
impl MidiOut for MockOut {
    fn send(&mut self, msg: &[u8]) -> Result<()> {
        self.sent.lock().unwrap().push((self.name.clone(), Instant::now(), msg.to_vec()));
        Ok(())
    }
}

struct MockIn {
    id: u64,
    listeners: Arc<Mutex<Vec<(u64, String, Listener)>>>,
}
impl Drop for MockIn {
    fn drop(&mut self) {
        self.listeners.lock().unwrap().retain(|(id, _, _)| *id != self.id);
    }
}

impl MidiBackend for Mock {
    fn output_names(&self) -> Vec<String> {
        self.ports.clone()
    }
    fn input_names(&self) -> Vec<String> {
        self.inputs.clone()
    }
    fn open_output(&self, pattern: &str) -> Result<(String, Box<dyn MidiOut>)> {
        let i = pick(&self.ports, pattern).ok_or_else(|| anyhow::anyhow!("no MIDI output matching '{pattern}'"))?;
        let name = self.ports[i].clone();
        Ok((name.clone(), Box::new(MockOut { name, sent: self.sent.clone() })))
    }
    fn open_input(&self, pattern: &str, on_msg: Listener) -> Result<(String, Box<dyn Send>)> {
        let i = pick(&self.inputs, pattern).ok_or_else(|| anyhow::anyhow!("no MIDI input matching '{pattern}'"))?;
        let name = self.inputs[i].clone();
        let id = {
            let mut n = self.next_listener.lock().unwrap();
            *n += 1;
            *n
        };
        self.listeners.lock().unwrap().push((id, name.clone(), on_msg));
        Ok((name, Box::new(MockIn { id, listeners: self.listeners.clone() })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_name_beats_substring() {
        let names = ["FM-1", "2- FM-1", "Arturia MicroFreak"];
        assert_eq!(pick(&names, "2- fm-1"), Some(1));
        assert_eq!(pick(&names, "fm-1"), Some(0));
        assert_eq!(pick(&names, "freak"), Some(2));
        assert_eq!(pick(&names, ""), None);
        let names = ["2- FM-1", "FM-1"];
        assert_eq!(pick(&names, "FM-1"), Some(1));
    }

    #[test]
    fn identical_units_get_numbered_and_stay_pickable() {
        let names = dedupe(vec!["FM-1 Midi".into(), "ZOOM L6max".into(), "FM-1 Midi".into(), "fm-1 midi".into()]);
        assert_eq!(names, ["FM-1 Midi", "ZOOM L6max", "FM-1 Midi #2", "fm-1 midi #3"]);
        assert_eq!(pick(&names, "FM-1 Midi"), Some(0));
        assert_eq!(pick(&names, "FM-1 Midi #2"), Some(2));
    }
}
