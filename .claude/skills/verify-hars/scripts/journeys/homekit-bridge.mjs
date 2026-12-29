// Add a HomeKit Bridge in Settings > Devices & services as a user does, look
// at its QR code, and leave the lights out in its options. Needs a debug
// build with `HARS_DEV_HOMEKIT=9` (`features/homekit.md`).
//
//   hars-verify browser .claude/skills/verify-hars/scripts/journeys/homekit-bridge.mjs
const { session } = await import(process.env.HARS_BROWSER_LIB);
const s = await session();
const p = s.page;
p.setDefaultTimeout(8000);
let code = 0;
try {
  await s.go("/config/integrations/dashboard");
  await p.getByRole("button", { name: "Add integration" }).click();
  await p.getByPlaceholder("Search for a brand name").fill("HomeKit Bridge");
  await p.getByText("HomeKit Bridge", { exact: true }).last().click();
  await s.waitText("Domains to include");
  await s.capture("homekit-1-domains");
  await p.getByRole("button", { name: "Submit" }).click();
  await s.waitText("To complete pairing");
  await s.capture("homekit-2-pairing");
  await p.getByRole("button", { name: "Submit" }).click();
  await p.getByRole("button", { name: /finish|skip/i }).click();
  await s.go("/config/integrations/integration/homekit");
  await s.waitText("HASS Bridge:");
  await s.capture("homekit-3-entry");
  await p.getByRole("button", { name: /Notifications/ }).first().click();
  await s.waitText("scan the QR code");
  const picture = p.locator('img[src*="pairingqr"]').first();
  await picture.waitFor({ state: "visible" });
  await p.waitForFunction((img) => img.complete && img.naturalWidth === 165, await picture.elementHandle());
  // Once the drawer has slid in.
  await p.waitForFunction((img) => img.getBoundingClientRect().x >= 0, await picture.elementHandle());
  await s.capture("homekit-4-code");
  await s.go("/config/integrations/integration/homekit");
  await p.getByRole("button", { name: "Configure" }).last().click();
  await s.waitText("Select mode and domains");
  await s.capture("homekit-5-options");
  await p.getByRole("button", { name: "Submit" }).click();
  await s.waitText("Select the entities to be excluded");
  await s.capture("homekit-6-exclude");
  await p.getByRole("button", { name: "Submit" }).click();
  await s.waitText(/success/i);
  await s.capture("homekit-7-done");
} catch (e) {
  console.error(String(e));
  await s.capture("homekit-failed");
  code = 1;
}
await s.close();
process.exit(code);
