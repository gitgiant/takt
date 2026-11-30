//! Takt daemon library: project model, command engine, storage, AI clips,
//! MIDI clock/scheduler, device profiles, MIDI input, .mid files, DX7 SysEx
//! and the WebSocket server.

pub mod ai;
pub mod claude;
pub mod dx7;
pub mod engine;
pub mod input;
pub mod midi;
pub mod model;
pub mod music;
pub mod player;
pub mod profile;
pub mod server;
mod server_ai;
mod server_song;
mod server_patch;
pub mod patch;
pub mod song;
pub mod smf;
pub mod store;
pub mod tailscale;
