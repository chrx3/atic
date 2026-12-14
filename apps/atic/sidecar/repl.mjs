// Modo código de Atic Code: una herramienta `repl` que corre JavaScript en un contexto que
// dura toda la sesión. El modelo junta en un script lo que haría en varias llamadas (leer,
// buscar, editar, correr comandos) y solo devuelve lo que necesita leer: menos vueltas y menos
// contexto. Es el respaldo del modo código original de Claude Code: se enciende con
// ATIC_CODE_MODE=repl o `codeMode: "repl"` al abrir la sesión (ver agent.mjs).
//
// `node:vm` no es una barrera de seguridad: el script puede todo lo que puede este proceso.
// Por eso la herramienta no se deja pasar sola: cada script pide permiso con su código a la
// vista, salvo en «Omitir permisos».
import vm from "node:vm";
import { inspect } from "node:util";
import { AsyncLocalStorage } from "node:async_hooks";
import { spawn } from "node:child_process";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { dirname, resolve as resolvePath } from "node:path";
import { createSdkMcpServer, tool } from "@anthropic-ai/claude-agent-sdk";
import { z } from "zod";

// Los modos código de Atic Code: "original" (el experimental de Claude Code) o "repl" (este).
export const CODE_MODES = ["original", "repl"];

// El de la sesión manda; si no trae, el del entorno del proceso. Cualquier otro valor: apagado.
export function pickCodeMode(param, env = process.env) {
  const mode = param ?? env.ATIC_CODE_MODE;
  return CODE_MODES.includes(mode) ? mode : null;
}

// El modo original solo se enciende desde el env de `settings` (los flag settings del SDK). Pide
// un Claude Code reciente y Opus; si falta algo, Claude Code avisa y sigue con las herramientas
// de siempre. Un `settings` que es ruta a un archivo no se toca: devuelve null.
export function withOriginalCodeMode(settings) {
  if (typeof settings === "string") return null;
  return { ...(settings ?? {}), env: { ...(settings?.env ?? {}), CLAUDE_CODE_EXPERIMENTAL_CODE_MODE: "1" } };
}

export const OUTPUT_MAX = 30_000;
const SHELL_OUTPUT_MAX = 8_000_000;
const DEFAULT_TIMEOUT_MS = 120_000;
const MAX_TIMEOUT_MS = 600_000;

// Lo largo se corta por el medio: el principio y el final suelen ser lo que importa.
export function clip(text, max = OUTPUT_MAX) {
  if (text.length <= max) return text;
  const half = Math.floor((max - 60) / 2);
  return `${text.slice(0, half)}\n… [${text.length - 2 * half} caracteres omitidos] …\n${text.slice(-half)}`;
}

// El script corre dentro de una función async (para el `await` de nivel superior), donde un
// `const` moriría al terminar. Las declaraciones simples al inicio de una línea o tras un `;`
// pasan a `globalThis` y quedan para la llamada siguiente. Destructurar o declarar dentro de
// un bloque queda local.
export function hoistDeclarations(code) {
  return code
    .replace(/(^|;[ \t]*)(?:const|let|var)\s+([A-Za-z_$][\w$]*)\s*=/gm, "$1globalThis.$2 =")
    .replace(/(^|;[ \t]*)(async\s+)?function(\s*\*)?\s+([A-Za-z_$][\w$]*)/gm, (_, lead, a = "", star = "", name) => `${lead}globalThis.${name} = ${a}function${star} ${name}`);
}

export function shellQuote(value) {
  if (Array.isArray(value)) return value.map(shellQuote).join(" ");
  if (value && typeof value === "object" && typeof value.raw === "string") return value.raw;
  return `'${String(value).replace(/'/g, `'\\''`)}'`;
}

function shellCommand() {
  // En Windows Claude Code ya exige Git Bash: se usa el mismo.
  if (process.platform === "win32") return process.env.CLAUDE_CODE_GIT_BASH_PATH || "bash";
  return process.env.SHELL || "/bin/sh";
}

function format(value) {
  if (value === undefined) return "";
  if (typeof value === "string") return value;
  return inspect(value, { depth: 4, maxArrayLength: 200, maxStringLength: 20_000, breakLength: 120 });
}

export const GUIDE = `## Modo código
Tienes la herramienta \`mcp__atic_repl__repl\`: corre JavaScript en un contexto que dura toda la sesión. Cada llamada a una herramienta es una vuelta completa en la que se relee toda la conversación; un script hace muchas cosas en una vuelta. Prefiérela para leer, buscar, editar y correr comandos, sobre todo cuando son varios pasos o pueden ir en paralelo (\`Promise.all\`).
- Devuelve lo que necesitas leer con \`return\`; guarda lo grande en variables y devuelve solo un trozo. \`log(...)\` agrega líneas a la salida.
- \`const x = …\` y \`function f…\` sin sangría quedan para la llamada siguiente; para lo demás usa \`globalThis.x\`.
- Funciones: \`\` await $\`cmd \${valor}\` \`\` (shell; cada valor va entre comillas, un arreglo como varios argumentos, \`{raw}\` sin comillas) → \`{stdout, code}\` con stderr mezclado, sin lanzar si falla; \`await sh(cmd, {timeout})\` lo mismo con un texto; \`await read(ruta)\`; \`await write(ruta, texto)\`; \`await edit(ruta, viejo, nuevo, {all})\` (reemplazo exacto, falla si no hay coincidencia o hay varias sin \`all\`); \`sleep(ms)\`. Las rutas relativas parten de la carpeta del proyecto.
- No hay \`require\` ni \`import\`. La salida se corta a unos 30 000 caracteres.`;

// El motor sin el SDK: así se prueba solo.
export function createRepl(cwd) {
  const calls = new AsyncLocalStorage();
  const at = (path) => resolvePath(cwd, String(path));

  function sh(command, { timeout = DEFAULT_TIMEOUT_MS } = {}) {
    const call = calls.getStore();
    return new Promise((resolve) => {
      const child = spawn(shellCommand(), ["-c", command], { cwd, env: process.env, windowsHide: true });
      call?.children.add(child);
      let out = "";
      const take = (chunk) => {
        if (out.length < SHELL_OUTPUT_MAX) out += chunk.toString("utf8");
      };
      child.stdout.on("data", take);
      child.stderr.on("data", take);
      const timer = setTimeout(() => child.kill("SIGKILL"), timeout);
      const done = (code) => {
        clearTimeout(timer);
        call?.children.delete(child);
        resolve({ stdout: out, code });
      };
      child.on("error", (e) => {
        out += String(e?.message ?? e);
        done(null);
      });
      child.on("close", (code) => done(code));
    });
  }

  function $(strings, ...values) {
    let command = strings[0];
    values.forEach((value, i) => {
      command += shellQuote(value) + strings[i + 1];
    });
    return sh(command);
  }

  async function edit(path, old, next, { all = false } = {}) {
    const file = at(path);
    const text = await readFile(file, "utf8");
    const count = text.split(old).length - 1;
    if (count === 0) throw new Error(`edit: no está el texto en ${path}`);
    if (count > 1 && !all) throw new Error(`edit: el texto aparece ${count} veces en ${path}; usa {all: true} o un trozo más largo`);
    await writeFile(file, all ? text.split(old).join(next) : text.replace(old, () => next), "utf8");
    return { replacements: all ? count : 1 };
  }

  const context = vm.createContext({
    $,
    sh,
    edit,
    read: (path) => readFile(at(path), "utf8"),
    write: async (path, text) => {
      const file = at(path);
      await mkdir(dirname(file), { recursive: true });
      await writeFile(file, String(text), "utf8");
      return Buffer.byteLength(String(text));
    },
    log: (...args) => calls.getStore()?.logs.push(args.map(format).join(" ")),
    sleep: (ms) => new Promise((r) => setTimeout(r, ms)),
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval,
    URL,
    TextEncoder,
    TextDecoder,
    fetch,
  });
  context.console = { log: context.log, info: context.log, warn: context.log, error: context.log };

  async function run(code, timeoutMs = DEFAULT_TIMEOUT_MS) {
    const ms = Math.min(Math.max(Number(timeoutMs) || DEFAULT_TIMEOUT_MS, 1_000), MAX_TIMEOUT_MS);
    const call = { logs: [], children: new Set() };
    return calls.run(call, async () => {
      let timer;
      try {
        const script = new vm.Script(`(async () => {${hoistDeclarations(code)}\n})()`, { filename: "repl.js" });
        const value = await Promise.race([
          script.runInContext(context, { timeout: ms }),
          new Promise((_, reject) => {
            timer = setTimeout(() => reject(new Error(`el script pasó de ${ms / 1000} s y se cortó`)), ms);
          }),
        ]);
        return { ok: true, text: clip([...call.logs, format(value)].filter(Boolean).join("\n")) };
      } catch (e) {
        // Del stack solo sirven las líneas del script: las del sidecar no le dicen nada al modelo.
        // Los errores nacen en el contexto del vm: `instanceof Error` no los reconoce.
        const message = e && typeof e === "object" && typeof e.stack === "string"
          ? [String(e), ...e.stack.split("\n").filter((l) => l.includes("repl.js:"))].join("\n")
          : format(e);
        return { ok: false, text: clip([...call.logs, `Error: ${message}`].join("\n")) };
      } finally {
        clearTimeout(timer);
        for (const child of call.children) child.kill("SIGKILL");
      }
    });
  }

  return { run };
}

// Un servidor por sesión: cada conversación tiene su propio contexto.
export function createReplServer(cwd) {
  const repl = createRepl(cwd);
  return createSdkMcpServer({
    name: "atic_repl",
    version: "0.1.0",
    tools: [
      tool(
        "repl",
        "Corre un script de JavaScript (con await de nivel superior) en un contexto que dura toda la sesión. Ver «Modo código» en las instrucciones.",
        {
          code: z.string().describe("El script. Devuelve con return lo que quieras leer."),
          timeout_ms: z.number().optional().describe("Límite en ms (por defecto 120000, máximo 600000)."),
        },
        async ({ code, timeout_ms }) => {
          const r = await repl.run(code, timeout_ms);
          return { content: [{ type: "text", text: r.text || "(sin salida)" }], isError: !r.ok };
        },
        // Cargada desde el inicio: si no, el modelo gasta una vuelta en buscarla con ToolSearch.
        { alwaysLoad: true },
      ),
    ],
  });
}
