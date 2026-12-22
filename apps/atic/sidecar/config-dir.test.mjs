// `withConfigDir` cambia `CLAUDE_CONFIG_DIR` por un rato; lo que se lanza mientras
// tanto no debe heredarlo (un chat relanzado arrancaba «Not logged in»).
// Correr con `node --test` dentro de sidecar/.
import { test } from "node:test";
import assert from "node:assert/strict";
import { homedir } from "node:os";
import { join } from "node:path";
import { launchEnv, withConfigDir } from "./agent.mjs";

test("lo que se lanza durante withConfigDir no hereda la carpeta de la cuenta", async () => {
  const original = process.env.CLAUDE_CONFIG_DIR;
  let during;
  let seen;
  await withConfigDir("/tmp/cuenta-extra", async () => {
    seen = process.env.CLAUDE_CONFIG_DIR;
    during = launchEnv({ CLAUDE_CODE_ENTRYPOINT: "atic-code" });
  });
  assert.equal(seen, "/tmp/cuenta-extra");
  assert.equal(during.CLAUDE_CONFIG_DIR, original);
  assert.equal(during.CLAUDE_CODE_ENTRYPOINT, "atic-code");
  assert.equal(process.env.CLAUDE_CONFIG_DIR, original);
});

test("la carpeta de siempre no toca el env", { skip: process.env.CLAUDE_CONFIG_DIR !== undefined }, async () => {
  let seen = "sin correr";
  await withConfigDir(join(homedir(), ".claude"), async () => {
    seen = process.env.CLAUDE_CONFIG_DIR;
  });
  assert.equal(seen, undefined);
});

test("la carpeta de siempre espera a que la otra cuenta suelte la suya", async () => {
  const original = process.env.CLAUDE_CONFIG_DIR;
  const slow = withConfigDir("/tmp/cuenta-extra", () => new Promise((r) => setTimeout(r, 50)));
  const seen = await withConfigDir(null, async () => process.env.CLAUDE_CONFIG_DIR);
  await slow;
  assert.equal(seen, original);
});

test("una llamada anidada no se queda esperando el candado", { timeout: 2000 }, async () => {
  const original = process.env.CLAUDE_CONFIG_DIR;
  const seen = await withConfigDir("/tmp/cuenta-a", async () => {
    const inner = await withConfigDir("/tmp/cuenta-b", async () => process.env.CLAUDE_CONFIG_DIR);
    return [inner, process.env.CLAUDE_CONFIG_DIR];
  });
  assert.deepEqual(seen, ["/tmp/cuenta-b", "/tmp/cuenta-a"]);
  assert.equal(process.env.CLAUDE_CONFIG_DIR, original);
});
