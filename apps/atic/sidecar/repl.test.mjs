import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { clip, createRepl, GUIDE, hoistDeclarations, pickCodeMode, shellQuote, withOriginalCodeMode } from "./repl.mjs";

const dir = () => mkdtempSync(join(tmpdir(), "atic-repl-"));

test("pickCodeMode: la sesión manda, luego el entorno, y lo desconocido apaga", () => {
  assert.equal(pickCodeMode("repl", { ATIC_CODE_MODE: "original" }), "repl");
  assert.equal(pickCodeMode(undefined, { ATIC_CODE_MODE: "original" }), "original");
  assert.equal(pickCodeMode(null, {}), null);
  assert.equal(pickCodeMode("si", {}), null);
});

test("withOriginalCodeMode suma la variable sin perder lo que ya traía settings", () => {
  assert.deepEqual(withOriginalCodeMode(undefined), { env: { CLAUDE_CODE_EXPERIMENTAL_CODE_MODE: "1" } });
  assert.deepEqual(withOriginalCodeMode({ model: "opus", env: { FOO: "1" } }), { model: "opus", env: { FOO: "1", CLAUDE_CODE_EXPERIMENTAL_CODE_MODE: "1" } });
  assert.equal(withOriginalCodeMode("/ruta/settings.json"), null);
});

test("clip corta por el medio y deja el principio y el final", () => {
  const out = clip("a".repeat(500) + "b".repeat(500), 200);
  assert.ok(out.length <= 220);
  assert.ok(out.startsWith("a") && out.endsWith("b"));
  assert.equal(clip("corto", 200), "corto");
});

test("hoistDeclarations sube las declaraciones de inicio de línea o tras ;", () => {
  const out = hoistDeclarations("const a = 1; let d = 4;\n  const b = 2;\nasync function f() {}\nconst { c } = x;");
  assert.match(out, /; globalThis\.d = 4;/);
  assert.match(out, /^globalThis\.a = 1;/m);
  assert.match(out, /^  const b = 2;/m);
  assert.match(out, /^globalThis\.f = async function f\(\) \{\}/m);
  assert.match(out, /^const \{ c \} = x;/m);
});

test("shellQuote protege comillas simples, arreglos y raw", () => {
  assert.equal(shellQuote("it's"), `'it'\\''s'`);
  assert.equal(shellQuote(["a", "b c"]), "'a' 'b c'");
  assert.equal(shellQuote({ raw: "*.mjs" }), "*.mjs");
});

test("la guía muestra el ejemplo de shell sin barras", () => {
  assert.ok(GUIDE.includes("`` await $`cmd ${valor}` ``"));
});

test("las variables quedan entre llamadas y return devuelve el valor", async () => {
  const repl = createRepl(dir());
  assert.deepEqual(await repl.run("const n = 20; function doble(x) { return x * 2 }"), { ok: true, text: "" });
  assert.deepEqual(await repl.run("log('hola'); return doble(n) + 2"), { ok: true, text: "hola\n42" });
  const err = await repl.run("return nada.x");
  assert.equal(err.ok, false);
  assert.match(err.text, /^Error: ReferenceError: nada is not defined/);
  assert.doesNotMatch(err.text, /repl\.mjs|node:/);
});

test("shell, archivos y edit trabajan en la carpeta del proyecto", async () => {
  const cwd = dir();
  writeFileSync(join(cwd, "a.txt"), "uno dos dos");
  const repl = createRepl(cwd);
  const r = await repl.run("const [s, t] = await Promise.all([$`echo ${'it is'}`, read('a.txt')]); return s.stdout.trim() + '|' + s.code + '|' + t");
  assert.deepEqual(r, { ok: true, text: "it is|0|uno dos dos" });
  const twice = await repl.run("await edit('a.txt', 'dos', 'tres')");
  assert.equal(twice.ok, false);
  assert.match(twice.text, /aparece 2 veces/);
  assert.equal((await repl.run("await edit('a.txt', 'dos', 'tres', {all: true}); await write('sub/b.txt', 'x')")).ok, true);
  assert.equal(readFileSync(join(cwd, "a.txt"), "utf8"), "uno tres tres");
  assert.equal(readFileSync(join(cwd, "sub", "b.txt"), "utf8"), "x");
});

test("un comando que falla no lanza y devuelve su código", async () => {
  const r = await createRepl(dir()).run("const r = await sh('echo malo >&2; exit 3'); return r.code + ':' + r.stdout.trim()");
  assert.deepEqual(r, { ok: true, text: "3:malo" });
});

test("un script que se pasa del límite se corta y mata sus comandos", async () => {
  const started = Date.now();
  const r = await createRepl(dir()).run("await sh('sleep 30')", 1000);
  assert.equal(r.ok, false);
  assert.match(r.text, /se cortó/);
  assert.ok(Date.now() - started < 5000);
});

test("los logs de dos scripts a la vez no se mezclan", async () => {
  const repl = createRepl(dir());
  const [a, b] = await Promise.all([
    repl.run("log('a1'); await sleep(50); log('a2')"),
    repl.run("log('b1'); await sleep(10); log('b2')"),
  ]);
  assert.equal(a.text, "a1\na2");
  assert.equal(b.text, "b1\nb2");
});
