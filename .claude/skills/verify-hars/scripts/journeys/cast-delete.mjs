// Delete the Google Cast entry in Settings > Devices & services.
//
//   hars-verify browser .claude/skills/verify-hars/scripts/journeys/cast-delete.mjs
const { session } = await import(process.env.HARS_BROWSER_LIB);
const s = await session();
const p = s.page;
p.setDefaultTimeout(8000);
let code = 0;
try {
  await s.go("/config/integrations/integration/cast");
  await s.waitText("2 devices");
  // The entry's own menu comes after the page's and before the devices'.
  await p.getByRole("button", { name: "Menu" }).nth(1).click();
  await p.getByRole("menuitem", { name: "Delete" }).click();
  await p.getByRole("button", { name: "Delete" }).last().click();
  await s.go("/config/integrations/dashboard");
  await s.capture("cast-7-deleted");
} catch (e) {
  console.error(String(e));
  await s.capture("cast-failed");
  code = 1;
}
await s.close();
process.exit(code);
