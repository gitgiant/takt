//! Tailscale mode: serve the UI on this machine's tailnet address as well as
//! loopback, accept its MagicDNS names, and require a token. The token comes
//! from `--token`/`TAKT_TOKEN`, or is generated once and kept in the user's
//! config folder (never in the project, which may be shared or in git).

use anyhow::{Context, Result, anyhow};
use std::net::IpAddr;
use std::path::PathBuf;
use std::process::Command;

#[derive(Debug, Clone, PartialEq)]
pub struct Tailnet {
    pub ip: IpAddr,
    /// e.g. `studio.tail1234.ts.net`
    pub dns_name: String,
    /// e.g. `studio`
    pub host_name: String,
}

impl Tailnet {
    /// Host names a browser may use to reach this machine over the tailnet.
    pub fn hosts(&self) -> Vec<String> {
        let mut v = vec![self.dns_name.clone(), self.ip.to_string()];
        let short = self.dns_name.split('.').next().unwrap_or("").to_string();
        for h in [short, self.host_name.to_lowercase()] {
            if !h.is_empty() && !v.contains(&h) {
                v.push(h);
            }
        }
        v.retain(|h| !h.is_empty());
        v
    }
}

/// Read `tailscale status --json`: the first IPv4 address and names of this machine.
pub fn parse_status(json: &str) -> Result<Tailnet> {
    let v: serde_json::Value = serde_json::from_str(json).context("tailscale status is not JSON")?;
    if v["BackendState"].as_str().is_some_and(|s| s != "Running") {
        return Err(anyhow!("Tailscale is {} (run `tailscale up`)", v["BackendState"].as_str().unwrap_or("?")));
    }
    let me = &v["Self"];
    let ip = me["TailscaleIPs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str()?.parse::<IpAddr>().ok())
        .find(IpAddr::is_ipv4)
        .ok_or_else(|| anyhow!("Tailscale reports no IPv4 address for this machine"))?;
    let dns_name = me["DNSName"].as_str().unwrap_or("").trim_end_matches('.').to_lowercase();
    let host_name = me["HostName"].as_str().unwrap_or("").to_string();
    Ok(Tailnet { ip, dns_name, host_name })
}

pub fn discover() -> Result<Tailnet> {
    let out = Command::new("tailscale")
        .args(["status", "--json"])
        .output()
        .context("could not run `tailscale` (is Tailscale installed and on PATH?)")?;
    if !out.status.success() {
        return Err(anyhow!("`tailscale status` failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    parse_status(&String::from_utf8_lossy(&out.stdout))
}

pub(crate) fn config_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .map(|d| d.join("takt"))
}

pub fn new_token() -> Result<String> {
    let mut b = [0u8; 18];
    getrandom::fill(&mut b).map_err(|e| anyhow!("no OS randomness: {e}"))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// The saved token, or a new one saved for next time. Returns (token, file).
pub fn load_or_create_token() -> Result<(String, PathBuf)> {
    let dir = config_dir().ok_or_else(|| anyhow!("no config folder (set TAKT_TOKEN instead)"))?;
    token_in(&dir)
}

fn token_in(dir: &std::path::Path) -> Result<(String, PathBuf)> {
    let path = dir.join("token");
    if let Ok(t) = std::fs::read_to_string(&path) {
        let t = t.trim().to_string();
        if t.len() >= 16 {
            return Ok((t, path));
        }
    }
    std::fs::create_dir_all(dir)?;
    let t = new_token()?;
    crate::store::write_atomic(&path, t.as_bytes())?;
    Ok((t, path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_status() {
        let json = r#"{"BackendState":"Running","Self":{"HostName":"Studio","DNSName":"studio.tail1234.ts.net.",
            "TailscaleIPs":["fd7a:115c:a1e0::1","100.101.102.103"]}}"#;
        let t = parse_status(json).unwrap();
        assert_eq!(t.ip.to_string(), "100.101.102.103");
        assert_eq!(t.hosts(), vec!["studio.tail1234.ts.net", "100.101.102.103", "studio"]);
        assert!(parse_status(r#"{"BackendState":"Stopped","Self":{}}"#).unwrap_err().to_string().contains("tailscale up"));
        assert!(parse_status(r#"{"BackendState":"Running","Self":{"TailscaleIPs":[]}}"#).is_err());
    }

    #[test]
    fn token_is_made_once() {
        let dir = tempfile::tempdir().unwrap();
        let (a, path) = token_in(dir.path()).unwrap();
        assert_eq!(a.len(), 36);
        assert!(a.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(token_in(dir.path()).unwrap().0, a);
        assert!(path.ends_with("token"));
        assert_ne!(new_token().unwrap(), new_token().unwrap());
    }
}
