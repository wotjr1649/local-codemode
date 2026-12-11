// G deny (m2-run-code spec R1): each pair is outside the announced set and must be refused before any send.
const pairs = [
  ["synth", "annotated"],
  ["synth", "nope"],
  ["__codemode__", "run_code"],
  ["other", "echo"],
];
pairs.map(([server, tool]) => {
  try {
    tools.call(server, tool, {});
    return ["dispatched"];
  } catch (e) {
    return [e.name, e.status, e.code];
  }
});
