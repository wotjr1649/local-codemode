// G shared (long-parallel-runs spec S11): eight of these share a Worker. Their slow calls are answered together and
// newest first, so the replies cross; each script must get back its own token.
const token = Math.floor(Math.random() * 2 ** 48);
const echo = () => tools.call("synth", "echo", { token });
const [met, early] = await Promise.all([
  tools.call("synth", "slow", { meet: 8, ms: 10000 }),
  echo(),
]);
const late = await echo();
({
  token,
  met: met.isError !== true,
  own: early.structuredContent.token === token && late.structuredContent.token === token,
});
