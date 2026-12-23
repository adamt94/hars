// Control a player from the Overview's Media players page: pause it,
// then mute it. Needs `cast-add.mjs` first and something playing.
//
//   hars-verify browser .claude/skills/verify-hars/scripts/journeys/cast-control.mjs
const { session } = await import(process.env.HARS_BROWSER_LIB);
const s = await session();
const p = s.page;
p.setDefaultTimeout(8000);
let code = 0;
try {
  await s.go("/home/overview");
  await p.getByRole("button", { name: /Media players/ }).click();
  await s.waitText("Living Room TV");
  await s.waitText("A made-up song");
  await s.capture("cast-4-playing");
  await p.getByRole("button", { name: "Pause" }).last().click();
  await p.getByRole("button", { name: "Play", exact: true }).last().waitFor();
  await s.capture("cast-5-paused");
  await p.getByRole("button", { name: "Show more information" }).last().click();
  await p.getByRole("button", { name: "Volume mute", exact: true }).last().click();
  await p.getByRole("button", { name: "Volume unmute", exact: true }).last().waitFor();
  await s.capture("cast-6-muted");
} catch (e) {
  console.error(String(e));
  await s.capture("cast-failed");
  code = 1;
}
await s.close();
process.exit(code);
