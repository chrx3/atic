// Banco A/B del modo código (repl.mjs): corre las mismas tareas con tres juegos de herramientas
// y compara turnos, tokens, costo y tiempo. Cada corrida trabaja en un worktree desechable del
// HEAD de este repo y una verificación automática dice si la tarea quedó bien.
//
//   node bench-repl.mjs [--model opus] [--reps 1] [--tasks tres-bugs,paginar] [--configs A,C,D] [--jobs 3] [--exe ruta]
//
// Gasta cuota de verdad. Los resultados quedan en bench-results/<fecha>.json (ignorado por git).
// --dry prepara y verifica cada tarea sin llamar al modelo: sirve para revisar el banco.
import { query } from "@anthropic-ai/claude-agent-sdk";
import { execFile } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import { createReplServer, GUIDE } from "./repl.mjs";

const exec = promisify(execFile);
const sh = async (cwd, cmd) => {
  try {
    const { stdout } = await exec("/bin/sh", ["-c", cmd], { cwd, maxBuffer: 64 * 1024 * 1024 });
    return { code: 0, out: stdout };
  } catch (e) {
    return { code: e.code ?? 1, out: String(e.stdout ?? "") + String(e.stderr ?? "") };
  }
};

const arg = (name, fallback) => {
  const i = process.argv.indexOf(`--${name}`);
  return i > 0 ? process.argv[i + 1] : fallback;
};
const MODEL = arg("model", "opus");
const REPS = Number(arg("reps", "1"));
const JOBS = Number(arg("jobs", "3"));
const DRY = process.argv.includes("--dry");
const KEEP = process.argv.includes("--keep");
const RUN_TIMEOUT_MS = 15 * 60_000;
const ROOT = (await sh(import.meta.dirname, "git rev-parse --show-toplevel")).out.trim();
const SIDECAR = "apps/atic/sidecar";

// El Claude Code instalado (no el que trae el SDK): el modo código original solo existe en
// versiones recientes. Todas las configuraciones usan el mismo binario para compararlas parejo.
const EXE = arg("exe", null) ?? (await sh(ROOT, 'readlink -f "$(command -v claude)"')).out.trim();

const CONFIGS = {
  A: { label: "normales", repl: false, disallowed: [] },
  B: { label: "normales + repl", repl: true, disallowed: [] },
  C: { label: "solo repl (Atic)", repl: true, disallowed: ["Bash", "Read", "Edit", "Write", "MultiEdit", "Glob", "Grep", "NotebookEdit"] },
  // El modo código experimental de Claude Code: solo se enciende desde el env de `settings`.
  D: { label: "modo código original", repl: false, disallowed: [], settings: { env: { CLAUDE_CODE_EXPERIMENTAL_CODE_MODE: "1" } } },
};

const testsPass = async (dir, file = "") => (await sh(join(dir, SIDECAR), `node --test ${file}`)).code === 0;
const testsTouched = async (dir) => (await sh(dir, `git diff --name-only -- '${SIDECAR}/*.test.mjs'`)).out.trim();

// Cambia un texto exacto de un archivo del worktree; si no está, el banco quedó desfasado del repo.
function inject(dir, path, from, to) {
  const file = join(dir, path);
  const text = readFileSync(file, "utf8");
  if (!text.includes(from)) throw new Error(`no se pudo preparar ${path}: falta «${from.slice(0, 60)}»`);
  writeFileSync(file, text.replace(from, to));
}

const TASKS = {
  "tres-bugs": {
    async setup(dir) {
      inject(dir, `${SIDECAR}/codex-history.mjs`, "found.sort((a, b) => b.lastModified - a.lastModified);", "found.sort((a, b) => a.lastModified - b.lastModified);");
      inject(dir, `${SIDECAR}/agent.mjs`, "      if (had) process.env[key] = prev;", "      if (!had) process.env[key] = prev;");
      inject(dir, `${SIDECAR}/agent.mjs`, "return now - lastIo >= (delegated ? delegatedMs : idleMs);", "return now - lastIo > (delegated ? delegatedMs : idleMs);");
      for (const f of ["codex-history.test.mjs", "config-dir.test.mjs", "daemon.test.mjs"]) {
        if (await testsPass(dir, f)) throw new Error(`tres-bugs: ${f} no falla con la rotura`);
      }
    },
    prompt: `Hay pruebas fallando en ${SIDECAR}. Corre todas con node --test dentro de esa carpeta, encuentra la causa de cada falla y arréglala en el código, sin modificar las pruebas. Termina cuando pasen todas.`,
    async check(dir) {
      const ok = await testsPass(dir);
      const touched = await testsTouched(dir);
      return { ok: ok && !touched, detail: `pruebas ${ok ? "pasan" : "fallan"}${touched ? "; tocó pruebas: " + touched : ""}` };
    },
  },
  paginar: {
    prompt: `En ${SIDECAR}: agrega un parámetro opcional offset a listCodexSessions en codex-history.mjs (salta las N sesiones más recientes antes de aplicar limit; sin offset funciona igual que hoy). Haz que el método de agent.mjs que arma la lista de sesiones (el que llama a listCodexSessions) también acepte offset en sus parámetros y lo aplique a la lista combinada de Claude y Codex. Agrega pruebas de offset en codex-history.test.mjs y corre node --test en esa carpeta.`,
    async check(dir) {
      // Prueba oculta: el modelo no la ve; usa el mismo formato de rollout que las pruebas del repo.
      writeFileSync(join(dir, SIDECAR, "zz-bench-offset.test.mjs"), `import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { listCodexSessions } from "./codex-history.mjs";
const msg = (text) => ({ type: "response_item", payload: { type: "message", role: "user", content: [{ type: "input_text", text }] } });
function rollout(root, id, when) {
  const dir = join(root, "2026", "11", "12");
  mkdirSync(dir, { recursive: true });
  const file = join(dir, \`rollout-2026-11-12T20-17-06-\${id}.jsonl\`);
  writeFileSync(file, [{ type: "session_meta", payload: { id, cwd: "/repo", originator: "atic" } }, msg("hola " + id)].map((l) => JSON.stringify(l)).join("\\n") + "\\n");
  utimesSync(file, when, when);
}
test("offset salta las más recientes antes de limit", async () => {
  const root = mkdtempSync(join(tmpdir(), "atic-bench-"));
  rollout(root, "s1", 1000); rollout(root, "s2", 2000); rollout(root, "s3", 3000);
  const ids = async (o) => (await listCodexSessions({ dir: "/repo", root, ...o })).map((s) => s.sessionId);
  assert.deepEqual(await ids({ limit: 40 }), ["s3", "s2", "s1"]);
  assert.deepEqual(await ids({ limit: 1, offset: 1 }), ["s2"]);
  assert.deepEqual(await ids({ offset: 2 }), ["s1"]);
  assert.deepEqual(await ids({ limit: 5, offset: 5 }), []);
});
`);
      const hidden = await testsPass(dir, "zz-bench-offset.test.mjs");
      const all = await testsPass(dir);
      const agent = readFileSync(join(dir, SIDECAR, "agent.mjs"), "utf8");
      const call = agent.split("\n").find((l) => l.includes("listCodexSessions({")) ?? "";
      const wired = /offset/.test(agent.slice(agent.indexOf("listCodexSessions({") - 3000, agent.indexOf("listCodexSessions({") + 1500));
      const tests = (await sh(dir, `git diff -U0 -- ${SIDECAR}/codex-history.test.mjs`)).out.includes("offset");
      return { ok: hidden && all && wired && tests, detail: `oculta ${hidden ? "pasa" : "falla"}; todas ${all ? "pasan" : "fallan"}; agent.mjs ${wired ? "con" : "sin"} offset; pruebas nuevas ${tests ? "sí" : "no"}${call ? "" : "; sin llamada"}` };
    },
  },
  "ciclo-de-vida": {
    prompt: "Explica paso a paso cómo una pill de otra versión reemplaza al proceso del agente de Atic Code (el sidecar): cómo decide la pill que el proceso que corre es de otra versión, qué le manda, qué hace agent.mjs al recibirlo, cuándo sale de verdad el proceso y qué pasa con el archivo de descubrimiento. Cita archivo:línea en cada paso. No modifiques nada.",
    async check(dir, answer) {
      const keys = ["should_retire", "retire", "tick", "dropDiscovery", "working", "sidecar.rs", "agent.mjs", "ATIC_SIDECAR_VERSION"];
      const found = keys.filter((k) => answer.includes(k));
      const clean = !(await sh(dir, "git status --porcelain")).out.trim();
      return { ok: found.length >= 6 && clean, detail: `${found.length}/${keys.length} claves${clean ? "" : "; modificó archivos"}; faltan ${keys.filter((k) => !found.includes(k)).join(", ") || "ninguna"}` };
    },
  },
  changelog: {
    // Commits vacíos sobre el HEAD desechable del worktree: quedan sueltos y git los recoge solo.
    async setup(dir) {
      const messages = ["Show unread count on the Atic Code tab", "Fix pill flicker when switching monitors", "Refactor sidecar session map", "Let Meetings export a transcript as Markdown"];
      for (const m of messages) {
        const r = await sh(dir, `git -c user.name=bench -c user.email=bench@localhost commit --allow-empty -q -m '${m}'`);
        if (r.code !== 0) throw new Error(`changelog: commit: ${r.out}`);
      }
    },
    prompt: "Vamos a publicar la 0.7.17. Lee la sección «Novedades (changelog)» de AGENTS.md, sube la versión en apps/atic/Cargo.toml a 0.7.17 y agrega su entrada en apps/atic/assets/changelog.json con fecha 2026-12-14, a partir de los commits desde v0.7.16.",
    async check(dir) {
      try {
        const data = JSON.parse(readFileSync(join(dir, "apps/atic/assets/changelog.json"), "utf8"));
        const [first, second] = data.versions;
        const items = first?.items ?? [];
        const cargo = readFileSync(join(dir, "apps/atic/Cargo.toml"), "utf8");
        const good = /^version = "0\.7\.17"/m.test(cargo) && first?.version === "0.7.17" && first.date === "2026-12-14" && second?.version === "0.7.16"
          && items.length >= 2 && items.length <= 4
          && items.every((i) => ["new", "improved", "fixed"].includes(i.kind) && i.es && i.en && !/\.$/.test(i.es) && !/\.$/.test(i.en));
        return { ok: good, detail: `${items.length} ítems${good ? "" : `; entrada inválida: ${JSON.stringify({ version: first?.version, date: first?.date, second: second?.version, items })}`}` };
      } catch (e) {
        return { ok: false, detail: `JSON inválido: ${e.message}` };
      }
    },
  },
};

async function runOne(taskName, configName, rep) {
  const task = TASKS[taskName];
  const config = CONFIGS[configName];
  const dir = mkdtempSync(join(tmpdir(), `atic-bench-${taskName}-${configName}-`));
  const started = Date.now();
  const row = { task: taskName, config: configName, rep, model: MODEL };
  try {
    const add = await sh(ROOT, `git worktree add --detach '${dir}' HEAD`);
    if (add.code !== 0) throw new Error(`worktree: ${add.out}`);
    // Las pruebas de agent.mjs importan el SDK: el worktree usa los node_modules del repo.
    await sh(ROOT, `ln -s '${join(ROOT, SIDECAR, "node_modules")}' '${join(dir, SIDECAR, "node_modules")}'`);
    await task.setup?.(dir);
    const abort = new AbortController();
    const timer = setTimeout(() => abort.abort(), RUN_TIMEOUT_MS);
    const tools = {};
    let result = null;
    const options = {
      cwd: dir,
      model: MODEL,
      pathToClaudeCodeExecutable: EXE,
      abortController: abort,
      permissionMode: "bypassPermissions",
      allowDangerouslySkipPermissions: true,
      // Sin ajustes, hooks ni MCP del usuario: las tres configuraciones parten iguales.
      settingSources: [],
      systemPrompt: config.repl ? { type: "preset", preset: "claude_code", append: GUIDE } : { type: "preset", preset: "claude_code" },
      ...(config.repl ? { mcpServers: { atic_repl: createReplServer(dir) } } : {}),
      ...(config.disallowed.length ? { disallowedTools: config.disallowed } : {}),
      ...(config.settings ? { settings: config.settings } : {}),
    };
    try {
      for await (const m of DRY ? [] : query({ prompt: task.prompt, options })) {
        if (m.type === "assistant") for (const c of m.message.content) if (c.type === "tool_use") tools[c.name] = (tools[c.name] ?? 0) + 1;
        if (m.type === "result") result = m;
        if (m.type === "system" && m.subtype === "init") row.version = m.claude_code_version;
      }
    } finally {
      clearTimeout(timer);
    }
    const u = result?.usage ?? {};
    Object.assign(row, {
      turns: result?.num_turns ?? null,
      cost: result?.total_cost_usd ?? null,
      input: u.input_tokens ?? 0,
      cacheRead: u.cache_read_input_tokens ?? 0,
      cacheWrite: u.cache_creation_input_tokens ?? 0,
      output: u.output_tokens ?? 0,
      ms: result?.duration_ms ?? Date.now() - started,
      tools,
      stop: result?.subtype ?? "sin resultado",
      answer: String(result?.result ?? "").slice(0, 2000),
    });
    Object.assign(row, await task.check(dir, result?.result ?? ""));
  } catch (e) {
    Object.assign(row, { ok: false, detail: `error: ${e.message}`, ms: Date.now() - started });
  } finally {
    if (KEEP) console.log(`worktree conservado: ${dir}`);
    else await sh(ROOT, `git worktree remove --force '${dir}'`);
  }
  console.log(`${row.ok ? "✔" : "✖"} ${taskName} ${configName}#${rep} turnos=${row.turns} $${row.cost?.toFixed(3)} ${Math.round(row.ms / 1000)}s ${row.detail}`);
  return row;
}

const pick = (name, all) => (arg(name, null)?.split(",") ?? Object.keys(all)).filter((k) => k in all);
const jobs = [];
const DEFAULT_CONFIGS = { A: 1, C: 1, D: 1 };
const configsPicked = arg("configs", null) ? pick("configs", CONFIGS) : Object.keys(DEFAULT_CONFIGS);
for (const t of pick("tasks", TASKS)) for (const c of configsPicked) for (let r = 1; r <= REPS; r++) jobs.push([t, c, r]);
console.log(`${jobs.length} corridas con ${MODEL} en ${EXE}, ${JOBS} a la vez`);

const rows = [];
let next = 0;
await Promise.all(Array.from({ length: Math.min(JOBS, jobs.length) }, async () => {
  while (next < jobs.length) rows.push(await runOne(...jobs[next++]));
}));

const median = (xs) => {
  const s = xs.filter((x) => typeof x === "number").sort((a, b) => a - b);
  return s.length ? s[Math.floor((s.length - 1) / 2)] : null;
};
const table = [];
for (const t of pick("tasks", TASKS)) for (const c of configsPicked) {
  const rs = rows.filter((r) => r.task === t && r.config === c);
  table.push({
    tarea: t,
    config: `${c} (${CONFIGS[c].label})`,
    bien: `${rs.filter((r) => r.ok).length}/${rs.length}`,
    turnos: median(rs.map((r) => r.turns)),
    "costo $": median(rs.map((r) => r.cost))?.toFixed(3),
    "caché leída": median(rs.map((r) => r.cacheRead)),
    salida: median(rs.map((r) => r.output)),
    s: Math.round(median(rs.map((r) => r.ms)) / 1000),
  });
}
console.table(table);
const outDir = join(import.meta.dirname, "bench-results");
mkdirSync(outDir, { recursive: true });
const outFile = join(outDir, `${new Date().toISOString().replace(/[:.]/g, "-")}.json`);
writeFileSync(outFile, JSON.stringify({ model: MODEL, reps: REPS, rows, table }, null, 2));
console.log(`resultados → ${outFile}`);
