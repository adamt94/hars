// Add Google Cast in Settings > Devices & services as a user does, then open
// a device page. Needs `features/cast.md`'s stand-ins.
//
//   hars-verify browser .claude/skills/verify-hars/scripts/journeys/cast-add.mjs
const { session } = await import(process.env.HARS_BROWSER_LIB);
const s = await session();
const p = s.page;
p.setDefaultTimeout(8000);
let code = 0;
try {
  await s.go("/config/integrations/dashboard");
  await p.getByRole("button", { name: "Add integration" }).click();
  await p.getByPlaceholder("Search for a brand name").fill("Google Cast");
  await s.capture("cast-1-picker");
  await p.getByText("Google Cast", { exact: true }).last().click();
  await s.waitText("Add known host");
  await s.capture("cast-2-form");
  await p.getByRole("button", { name: "Submit" }).click();
  await p.getByRole("button", { name: /finish|skip/i }).click();
  await s.go("/config/integrations/integration/cast");
  await s.waitText("2 devices");
  await s.capture("cast-3-entry");
} catch (e) {
  console.error(String(e));
  await s.capture("cast-failed");
  code = 1;
}
await s.close();
process.exit(code);
