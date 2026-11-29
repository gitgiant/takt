// Tiny Web Audio voice for auditioning notes without hardware.

let ctx: AudioContext | null = null;

export function audition(pitch: number, velocity: number, seconds = 0.25) {
  ctx ??= new AudioContext();
  const t = ctx.currentTime;
  const osc = ctx.createOscillator();
  const filter = ctx.createBiquadFilter();
  const gain = ctx.createGain();
  osc.type = "sawtooth";
  osc.frequency.value = 440 * 2 ** ((pitch - 69) / 12);
  filter.type = "lowpass";
  filter.frequency.setValueAtTime(600 + velocity * 25, t);
  filter.frequency.exponentialRampToValueAtTime(400, t + seconds);
  const peak = 0.04 + (velocity / 127) * 0.12;
  gain.gain.setValueAtTime(0, t);
  gain.gain.linearRampToValueAtTime(peak, t + 0.005);
  gain.gain.exponentialRampToValueAtTime(0.0001, t + seconds);
  osc.connect(filter).connect(gain).connect(ctx.destination);
  osc.start(t);
  osc.stop(t + seconds + 0.02);
}
