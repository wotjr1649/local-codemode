// G deny (m2-run-code spec R1): each pair is outside the announced set and must be refused before any send.
const pairs = [
  ["synth", "annotated"],
  ["synth", "nope"],
  ["__codemode__", "run_code"],
  ["other", "echo"],
];
const refusals = [];
for (const [server, tool] of pairs) {
  try {
    await tools.call(server, tool, {});
    refusals.push(["dispatched"]);
  } catch (e) {
    refusals.push([e.name, e.status, e.code]);
  }
}
refusals;
