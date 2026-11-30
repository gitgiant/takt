import { test } from "node:test";
import assert from "node:assert/strict";
import { filledSections, ghostsOf, insertSection, isSilent, moveSection, planBars, planProblem, removeSection, roleOf, sectionRanges, setRole } from "../src/song.ts";
import type { Project, SectionCandidate, SongPlan, Track } from "../src/protocol.ts";

const BAR = 3840;
const track = (id: string): Track => ({ id, name: id, device: "generic", port: "", channel: 1, clip: "c", mute: false, solo: false, swing: 50 });
const tracks = [track("lead"), track("bass")];
const plan: SongPlan = {
  sections: [
    { name: "Intro", bars: 4, description: "", roles: [{ track: "lead", role: "pad" }, { track: "bass", role: "rest" }] },
    { name: "Drop", bars: 8, description: "", roles: [{ track: "bass", role: "8ths" }] },
  ],
};

test("sections run back to back", () => {
  assert.deepEqual(sectionRanges(plan), [[0, BAR * 4], [BAR * 4, BAR * 12]]);
  assert.equal(planBars(plan), 12);
});

test("roles: empty and rest are silent; setting replaces", () => {
  assert.ok(isSilent("") && isSilent(" Rest ") && !isSilent("pad"));
  assert.equal(roleOf(plan.sections[1], "lead"), "");
  const s = setRole(plan.sections[0], "lead", "arp");
  assert.equal(roleOf(s, "lead"), "arp");
  assert.equal(s.roles.length, 2);
});

test("editing the map", () => {
  assert.deepEqual(moveSection(plan, 1, -1).sections.map((s) => s.name), ["Drop", "Intro"]);
  assert.equal(moveSection(plan, 0, -1), plan, "no move past the ends");
  assert.deepEqual(removeSection(plan, 0).sections.map((s) => s.name), ["Drop"]);
  const ins = insertSection(plan, 0, tracks);
  assert.deepEqual(ins.sections.map((s) => s.bars), [4, 8, 8]);
  assert.deepEqual(ins.sections[1].roles.map((r) => r.track), ["lead", "bass"]);
  assert.equal(planProblem({ sections: [] }), "add a section");
  assert.equal(planProblem({ sections: [{ ...plan.sections[0], bars: 0 }] }), "sections are 1 to 256 bars");
  assert.equal(planProblem(plan), null);
});

test("filled sections look at the tracks that play there", () => {
  const p = { placements: [{ id: 1, track: "bass", clip: "c", start: 0, length: BAR * 2 }] } as unknown as Project;
  // Bass rests in the intro, so its clip there does not count.
  assert.deepEqual(filledSections(p, plan), [false, false]);
  p.placements.push({ id: 2, track: "bass", clip: "c", start: BAR * 6, length: BAR });
  assert.deepEqual(filledSections(p, plan), [false, true]);
});

test("ghosts cover the written section", () => {
  const c: SectionCandidate = { section: 1, name: "Drop", comment: "", parts: [{ track: "bass", clip: "drop-bass", lengthTicks: BAR, notes: [] }] };
  const g = ghostsOf(plan, [c, { ...c, section: 9 }], null);
  assert.deepEqual(g.placements, [{ id: -1, track: "bass", clip: "drop-bass", start: BAR * 4, length: BAR * 8 }]);
  assert.equal(g.clips["drop-bass"].lengthTicks, BAR);
});
