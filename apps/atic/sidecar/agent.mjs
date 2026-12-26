// la referencia · proceso del agente.
// Un único proceso Node, siempre vivo, que maneja todas las conversaciones con el Claude Agent SDK.
// Usa el binario oficial de Claude Code instalado (ATIC_CLAUDE_PATH) con la sesión del usuario:
// este proceso nunca lee ni guarda credenciales.
//
// Protocolo con Rust (una línea JSON por mensaje):
//   → { id, method, params }            petición
//   ← { id, result } | { id, error }    respuesta
//   ← { event, key?, data, seq? }       evento (streaming, permisos, uso…)
//
// Dos formas de correr:
// - Sin argumentos: por stdin/stdout, y muere con quien lo lanzó (como antes).
// - Con `--daemon`: un proceso propio que sobrevive a la pill (cerrarla o actualizarla no corta
//   a los agentes). Escucha en 127.0.0.1 con un puerto libre y deja en ATIC_SIDECAR_DISCOVERY
//   `{ port, token, pid, version }`. Cada cliente («code», «notch») abre con
//   `{ hello: { token, client, since, persist } }` y recibe `{ hello: { ok, version, pid, seq,
//   fresh, sessions, alive, procs } }`: con `since` (el último `seq` que vio) se le reenvía lo que se
//   perdió; sin él, una foto de sus sesiones vivas (historial, permisos pendientes, lo que va
//   del mensaje en curso) para rearmar los chats. Los eventos de un cliente desconectado quedan
//   en el registro; sus sesiones siguen trabajando.
//
// Una sesión de Claude tiene un solo dueño aunque haya dos procesos como este (la Atic instalada
// y la de desarrollo): ver `owners.mjs`. `start` con `resume` (sin `forkSession`) se la pide al
// otro; si allá está trabajando, falla con `{ id, error, code: "session_elsewhere" }`, y lo mismo
// responden las peticiones de esa clave hasta el próximo `start` o `close`. Con `takeOver: true`
// se le quita igual. El proceso que la entrega la cierra y manda `closed` con `elsewhere: true` (o
// `takenOver: true` si le cortó un turno). Entre dueños se habla con `{ peer: … }` en vez del
// saludo. Los agentes ACP quedan fuera por ahora.
//
// Relevo de agentes ACP (OpenCode, Codex app-server, Cursor, Grok, Antigravity): la pill no los lanza ella
// misma sino que se los pide a este proceso (`procSpawn`), así no mueren al cerrarla. Cada
// proceso va por la clave de su conversación: `procWrite` le escribe una línea, cada línea que
// él escribe sale como el evento `procOut { line }` y su salida como `procExit { code }`. Se
// guardan sus primeras y últimas líneas (las de la pill y las del agente) para que una pill que
// vuelve rearme el chat (`procs` en el saludo). `setTag` guarda un JSON opaco de la pill por
// conversación (de Claude o ACP), que vuelve en la foto como `tag`. `procSpawn` solo lanza esos
// agentes (`PROC_AGENTS`): quien tenga el token de este proceso no le pide cualquier programa.

import {
  query,
  listSessions,
  getSessionMessages,
  getSessionInfo,
  renameSession,
  deleteSession,
  forkSession,
} from "@anthropic-ai/claude-agent-sdk";
import readline from "node:readline";
import { codexSessionMessages, deleteCodexSession, listCodexSessions } from "./codex-history.mjs";
import { createReplServer, GUIDE as REPL_GUIDE, pickCodeMode, withOriginalCodeMode } from "./repl.mjs";
import { createOwners } from "./owners.mjs";
import net from "node:net";
import { randomBytes } from "node:crypto";
import { AsyncLocalStorage } from "node:async_hooks";
import { open as openFile } from "node:fs/promises";
import { appendFileSync, chmodSync, mkdirSync, readFileSync, realpathSync, renameSync, statSync, unlinkSync, watch, writeFileSync } from "node:fs";
import { execFile, execFileSync, spawn } from "node:child_process";
import { homedir, userInfo } from "node:os";
import { join, resolve as resolvePath } from "node:path";

// `let`: la pill lo pone al día con `setPath` si Claude Code se instala con este proceso vivo.
let CLAUDE = process.env.ATIC_CLAUDE_PATH || undefined;

// Artifacts de claude.ai: Claude Code los apaga por defecto cuando corre a través del SDK
// ("sdk_default_off"), aunque en la terminal y en VS Code estén disponibles. Atic Code ya dibuja
// su tarjeta (`code/chat.rs`); sin esto la herramienta nunca se activa. Se encienden salvo que
// el usuario los haya apagado a propósito con la misma variable.
if (process.env.CLAUDE_CODE_ARTIFACT === undefined) process.env.CLAUDE_CODE_ARTIFACT = "1";

// El PATH (y la ruta de Claude Code) que manda la pill al conectarse y antes de lanzar un
// agente: este proceso sobrevive a la pill y a reiniciar Atic, y sin esto se quedaría con el
// entorno de cuando arrancó, sin el Node o los CLI instalados después. En Windows
// `process.env` no distingue mayúsculas: `PATH` pisa el `Path` heredado.
function setPath({ path, claude } = {}) {
  if (typeof path === "string" && path) process.env.PATH = path;
  if (typeof claude === "string" && claude) CLAUDE = claude;
  return { ok: true };
}

// `CLAUDE_CONFIG_DIR` tal como llegó al arrancar: `withConfigDir` lo cambia por un
// rato y lo que se lanza mientras tanto no debe heredar el cambio.
const STARTUP_CONFIG_DIR = process.env.CLAUDE_CONFIG_DIR;

// El entorno para lanzar un proceso: el de este, pero con `CLAUDE_CONFIG_DIR` como
// al arrancar. Si un chat se relanzaba justo mientras se listaba el historial,
// heredaba la carpeta de la cuenta; con la variable puesta (aunque sea `~/.claude`)
// Claude Code busca su sesión en otra entrada del llavero y arrancaba «Not logged in».
export function launchEnv(extra = {}) {
  const env = { ...process.env };
  if (STARTUP_CONFIG_DIR === undefined) delete env.CLAUDE_CONFIG_DIR;
  else env.CLAUDE_CONFIG_DIR = STARTUP_CONFIG_DIR;
  return { ...env, ...extra };
}

// La carpeta de siempre (`~/.claude`, sin `CLAUDE_CONFIG_DIR` al arrancar) no
// necesita tocar el env: el SDK ya lee de ahí.
function isDefaultConfigDir(dir) {
  return STARTUP_CONFIG_DIR === undefined && resolvePath(dir) === resolvePath(join(homedir(), ".claude"));
}

// Corre `fn` con `CLAUDE_CONFIG_DIR` apuntando a la carpeta de la cuenta (`dir`)
// y lo devuelve como estaba. El SDK lee la carpeta del proceso, así que sin esto
// el listado y la lectura siempre saldrían de la cuenta de siempre. En serie
// (candado): dos llamadas con distinta cuenta a la vez pisarían el env global.
// La cuenta de siempre también espera su turno: sin el candado leía la carpeta que
// otra llamada tuviera puesta. Una llamada anidada ya lo tiene y no vuelve a
// esperarlo (se quedaría esperándose a sí misma).
// Lo que se lance entretanto usa `launchEnv`, que no ve este cambio.
let configDirLock = Promise.resolve();
const holdingConfigDir = new AsyncLocalStorage();
export function withConfigDir(dir, fn) {
  const target = typeof dir === "string" && dir && !isDefaultConfigDir(dir) ? dir : STARTUP_CONFIG_DIR;
  const scoped = async () => {
    const key = "CLAUDE_CONFIG_DIR";
    const prev = process.env[key];
    const had = Object.hasOwn(process.env, key);
    if (target === undefined) delete process.env[key];
    else process.env[key] = target;
    const lock = { held: true };
    try {
      return await holdingConfigDir.run(lock, fn);
    } finally {
      lock.held = false;
      if (had) process.env[key] = prev;
      else delete process.env[key];
    }
  };
  if (holdingConfigDir.getStore()?.held) return scoped();
  const run = configDirLock.then(scoped);
  configDirLock = run.catch(() => {});
  return run;
}
const sessions = new Map(); // key → Session

// El registro de dueños entre procesos; solo lo tiene el proceso aparte (`serve`).
let owners = null;
// Claves cuya sesión está esperando que otro proceso la suelte, y las que quedaron en otro.
const opening = new Map(); // key → Promise
const elsewhere = new Set(); // key

class SessionElsewhere extends Error {
  code = "session_elsewhere";
  constructor() {
    super("Esta conversación está trabajando en otro Atic");
  }
}

const DAEMON = process.argv.includes("--daemon");
const VERSION = process.env.ATIC_SIDECAR_VERSION || "dev";
const DISCOVERY = process.env.ATIC_SIDECAR_DISCOVERY || null;

// El registro del proceso aparte (`code-agent.log`, junto al archivo de descubrimiento): quién se
// conecta, qué sesiones abren y cierran, y por qué se retira o se cierra. Sin él, una conversación
// que se cortó no deja rastro. Se vacía al pasar 1 MB.
const LOG = DISCOVERY ? join(DISCOVERY, "..", "code-agent.log") : null;
function dlog(text) {
  if (!LOG) return;
  try {
    if (statSync(LOG, { throwIfNoEntry: false })?.size > 1_000_000) writeFileSync(LOG, "");
    appendFileSync(LOG, `${new Date().toISOString()} [${process.pid}] ${text}\n`);
  } catch {
    /* sin registro no se detiene nada */
  }
}
// Sin clientes ni nada trabajando, el proceso se cierra solo pasado este rato.
const IDLE_EXIT_MS = Number(process.env.ATIC_SIDECAR_IDLE_MS) || 10 * 60_000;
// Un agente ACP sin turno ni mensajes se cierra pasado este rato, para que no se acumulen:
// los de una delegación (`tag.delegation`) al minuto de entregar su resultado, que deja
// tiempo a un seguimiento inmediato del padre (`atic_prompt` lo vuelve a levantar con su
// conversación); los demás a los 20 minutos. El chat se retoma solo al escribirle
// (`session/load`).
const PROC_IDLE_DELEGATED_MS = Number(process.env.ATIC_SIDECAR_PROC_IDLE_DELEGATED_MS) || 60_000;
const PROC_IDLE_MS = Number(process.env.ATIC_SIDECAR_PROC_IDLE_MS) || 20 * 60_000;
// Lo último emitido, para reenviárselo a un cliente que se reconecta (`since`).
const RING_MAX = 5000;

const out = (msg) => process.stdout.write(JSON.stringify(msg) + "\n");
const write = (socket, msg) => {
  if (!socket.destroyed) socket.write(JSON.stringify(msg) + "\n");
};

let seq = 0;
const ring = []; // { seq, client, msg }
const clients = new Map(); // nombre → { name, socket, persist, holding, queue }

// Un evento va al cliente dueño de la sesión (o a todos si no es de ninguna) y queda en el
// registro con su número; si el cliente no está, lo verá en la foto al reconectarse.
function deliver(client, msg) {
  if (!DAEMON) return out(msg);
  msg.seq = ++seq;
  ring.push({ seq: msg.seq, client, msg });
  if (ring.length > RING_MAX) ring.splice(0, ring.length - RING_MAX);
  const targets = client ? [clients.get(client)] : [...clients.values()];
  for (const c of targets) {
    if (!c) continue;
    if (c.holding) c.queue.push(msg);
    else write(c.socket, msg);
  }
}

const emit = (event, key, data) => {
  const s = key ? sessions.get(key) : null;
  if (s) note(s, event, data);
  deliver(s?.client ?? null, { event, key, data });
};

// Lo que hace falta para rearmar un chat sin haber visto sus eventos: lo último de `meta`,
// `init` y `remote`, los permisos que esperan respuesta y lo que va del mensaje en curso.
function note(s, event, data) {
  if (event === "meta" || event === "init" || event === "remote") s.sticky[event] = data;
  else if (event === "permission") s.permData.set(data.requestId, data);
  else if (event === "stream") {
    for (const op of data) {
      if (op.op === "message" && !op.parent) s.inflight = [];
      if (s.inflight.length < INFLIGHT_MAX) s.inflight.push(op);
    }
  } else if (event === "system") noteTask(s, data);
  else if (event === "assistant" && !data.parent) s.inflight = [];
  else if (event === "result") {
    s.inflight = [];
    // Terminó mientras la pill no estaba: al volver se marca «sin leer».
    if (DAEMON && !clients.has(s.client)) s.unseen = true;
  }
}

// Lo que muestra el panel «Agentes»: sin esto, una pill que se reconecta ve 0 subagentes
// aunque sigan trabajando.
const MAX_TASKS = 200;
// Los trozos del mensaje en curso que se guardan para la foto.
const INFLIGHT_MAX = 4000;
function noteTask(s, data) {
  const sub = data?.subtype;
  if (sub === "background_tasks_changed") {
    s.bgTasks = data;
    return;
  }
  if (sub !== "task_started" && sub !== "task_progress" && sub !== "task_notification") return;
  const id = data.task_id;
  if (!id) return;
  const task = s.tasks.get(id) ?? {};
  if (sub === "task_started") task.started = data;
  else task.last = data;
  s.tasks.delete(id);
  s.tasks.set(id, task);
  if (s.tasks.size > MAX_TASKS) s.tasks.delete(s.tasks.keys().next().value);
}

/* ─────────── Streaming: los fragmentos se agrupan para no saturar la interfaz ─────────── */

const FLUSH_MS = 30;

function makeBuffer(key) {
  let pending = [];
  let timer = null;
  const flush = () => {
    timer = null;
    if (!pending.length) return;
    const batch = pending;
    pending = [];
    emit("stream", key, batch);
  };
  return {
    push(item) {
      // Fusiona deltas consecutivos del mismo bloque en uno solo.
      const last = pending[pending.length - 1];
      if (item.op === "delta" && last && last.op === "delta" && last.msg === item.msg && last.index === item.index) {
        last.text += item.text;
      } else pending.push(item);
      if (!timer) timer = setTimeout(flush, FLUSH_MS);
    },
    flush,
  };
}

/* ─────────── Velocidad: tokens por segundo de escritura ─────────── */

// Un mensaje con menos tokens escribe en un instante y dispararía el promedio.
const SPEED_MIN_TOKENS = 10;

// Mide cada mensaje del hilo principal entre su primer y su último token, aparte de la
// espera hasta el primero. Los subagentes corren en paralelo y no entran.
function makeSpeed(now = () => performance.now()) {
  let msg = null;
  let total = { tokens: 0, genMs: 0, ttftMs: 0, messages: 0 };
  return {
    start() {
      msg = { start: now(), first: null, tokens: 0 };
    },
    delta() {
      if (msg && msg.first === null) msg.first = now();
    },
    usage(outputTokens) {
      if (msg && typeof outputTokens === "number") msg.tokens = outputTokens;
    },
    stop() {
      const end = now();
      if (msg && msg.first !== null && msg.tokens >= SPEED_MIN_TOKENS && end > msg.first) {
        total.tokens += msg.tokens;
        total.genMs += end - msg.first;
        total.ttftMs += msg.first - msg.start;
        total.messages += 1;
      }
      msg = null;
    },
    // Lo del turno, y vuelve a cero para el siguiente.
    take() {
      const t = total;
      msg = null;
      total = { tokens: 0, genMs: 0, ttftMs: 0, messages: 0 };
      if (!t.messages) return null;
      return { tokens: t.tokens, genMs: Math.round(t.genMs), ttftMs: Math.round(t.ttftMs / t.messages) };
    },
  };
}

/* ─────────── Sesión ─────────── */

function streamingInput() {
  const queue = [];
  let wake = null;
  let closed = false;
  return {
    iterable: {
      async *[Symbol.asyncIterator]() {
        while (!closed) {
          if (queue.length) yield queue.shift();
          else await new Promise((r) => (wake = r));
        }
      },
    },
    push(message) {
      queue.push(message);
      wake?.();
      wake = null;
    },
    close() {
      closed = true;
      wake?.();
    },
  };
}

let permSeq = 0;
// Cuánto puede tardar el turno que Claude Code abre solo tras avisar que terminó una tarea.
const AUTO_TURN_MS = 15_000;
// Cuánto se espera el turno de un mensaje que quedó en la cola de Claude Code (ver `endTurn`).
const QUEUED_TURN_MS = Number(process.env.ATIC_SIDECAR_QUEUED_TURN_MS) || 30_000;

// Lo fresco que la pill manda al abrir una sesión (`start`): el PATH que resolvió al
// abrir el chat y la ruta de Claude Code. `null` si no trae nada nuevo. Pura, para
// probarla sin levantar nada: `startSession` lo aplica con `setPath`.
export function freshFrom(params = {}) {
  const path = typeof params.path === "string" && params.path ? params.path : null;
  const claude = typeof params.claude === "string" && params.claude ? params.claude : null;
  return path || claude ? { path, claude } : null;
}

function startSession(params, ctx, taken = false) {
  const { key, cwd } = params;
  // Este proceso sobrevive a la pill y a reiniciar Atic: pudo arrancar antes de que se
  // instalaran Node o Claude Code. Lo que la pill resolvió al abrir el chat vale ahora.
  const fresh = freshFrom(params);
  if (fresh) setPath(fresh);
  elsewhere.delete(key);
  // Chats sueltos: su carpeta propia se crea la primera vez.
  if (params.createCwd) mkdirSync(cwd, { recursive: true });
  const live = sessions.get(key);
  if (live) {
    // La pill que vuelve trae el modo que muestra. Si la sesión quedó en otro que ella le había
    // puesto (un «Permitir todo», que la pill no guarda), se pone al día: no sigue sin preguntar
    // a escondidas. Un modo al que entró Claude solo (plan) no se toca.
    if (params.permissionMode && live.mode && live.mode !== params.permissionMode) setMode(live, params.permissionMode);
    return { ok: true, reused: true };
  }
  // Una sesión de Claude, un solo proceso: dos que escriben el mismo archivo la parten en dos
  // cadenas y el modelo deja de ver lo último. Pasaba tras reiniciar la pill: la sesión seguía
  // viva con la clave de la pill anterior y un mensaje la retomaba con una clave nueva. Si la
  // otra está libre se cierra (su cliente recibe `closed`); si trabaja, no se le corta el turno.
  const twin = params.resume && !params.forkSession ? [...sessions.values()].find((s) => s.sessionId === params.resume) : null;
  if (twin) {
    if (inUse(twin)) {
      dlog(`sesión ${key} rechazada: ${params.resume} sigue trabajando con la clave ${twin.key}`);
      throw new Error(`Esta conversación sigue trabajando en otra pestaña (${twin.key}); espera a que termine`);
    }
    dlog(`sesión ${twin.key} se cierra: ${key} retoma la misma sesión`);
    emit("closed", twin.key, {});
    methods.close({ key: twin.key });
  }

  // Una sesión retomada puede tenerla el otro proceso del agente; una bifurcación es otra.
  // Con `taken` ya la pidió `takeOver`.
  const claimed = params.resume && !params.forkSession ? params.resume : null;
  if (owners && claimed && !taken && !owners.claimNow(claimed)) return takeOver(params, ctx);

  const input = streamingInput();
  const buffer = makeBuffer(key);
  const permissions = new Map(); // requestId → resolve

  const options = {
    cwd,
    pathToClaudeCodeExecutable: CLAUDE,
    // Sin esto el SDK anota la sesión como `sdk-ts` y el `/resume` de Claude Code la esconde.
    env: launchEnv({ CLAUDE_CODE_ENTRYPOINT: "atic-code" }),
    includePartialMessages: true,
    enableFileCheckpointing: true,
    // Lo que el usuario probablemente escriba después: llega tras el resultado de cada turno y
    // la pill lo ofrece en gris en la caja (Tab lo toma). Usa la caché del turno: casi gratis.
    promptSuggestions: true,
    // Claude in Chrome se decide al iniciar la sesión (es un flag del binario).
    extraArgs: { "replay-user-messages": null, ...(params.chrome ? { chrome: null } : {}) },
    canUseTool: (toolName, toolInput, ctx) =>
      new Promise((resolve) => {
        const requestId = `p${++permSeq}`;
        permissions.set(requestId, resolve);
        ctx.signal?.addEventListener("abort", () => {
          if (permissions.delete(requestId)) {
            emit("permission_cancel", key, { requestId });
            resolve({ behavior: "deny", message: "Cancelado" });
          }
        });
        buffer.flush();
        emit("permission", key, {
          requestId,
          toolName,
          input: toolInput,
          toolUseID: ctx.toolUseID,
          title: ctx.title,
          displayName: ctx.displayName,
          description: ctx.description,
          decisionReason: ctx.decisionReason,
          blockedPath: ctx.blockedPath,
          suggestions: ctx.suggestions,
          defaultToNo: ctx.defaultToNo,
          suppressAlwaysAllowRule: ctx.suppressAlwaysAllowRule,
        });
      }),
  };
  // `mcpServers` y `allowedTools`: el chat del editor de grabaciones registra su servidor MCP y lo deja pasar.
  // `disallowedTools` y `settingSources`: el revisor de solo lectura quita las herramientas que escriben y no
  // lee los ajustes del repo que revisa.
  for (const k of ["model", "effort", "permissionMode", "resume", "resumeSessionAt", "forkSession", "additionalDirectories", "settings", "mcpServers", "allowedTools", "disallowedTools", "settingSources"]) {
    if (params[k] !== undefined && params[k] !== null) options[k] = params[k];
  }
  // Variables del entorno preparado del worktree (`.atic/worktree.json` o
  // `CARGO_TARGET_DIR` autodetectado): la pill las manda en `params.env` y aquí
  // se suman al proceso del agente. La pill solo manda sus variables del
  // worktree, así que pisan lo heredado a propósito (p. ej. un
  // `CARGO_TARGET_DIR` global); nunca se mezclan con las del servidor MCP.
  if (params.env && typeof params.env === "object") {
    for (const [name, value] of Object.entries(params.env)) {
      if (typeof name === "string" && name && typeof value === "string") options.env[name] = value;
    }
  }
  // Como la extensión de VS Code: el modo "Omitir permisos" queda disponible para activarlo en vivo
  // (no se activa solo; el modo inicial es el que eligió el usuario).
  options.allowDangerouslySkipPermissions = true;
  // Contexto del workspace de la referencia: el system prompt de Claude Code + qué carpetas forman el proyecto.
  // Modo código: el original de Claude Code (experimental) o, de respaldo, la herramienta `repl`
  // de repl.mjs. Apagado salvo que la sesión o ATIC_CODE_MODE lo pidan. En el banco
  // (bench-repl.mjs) el original leyó la mitad de contexto que las herramientas de siempre.
  const codeMode = pickCodeMode(params.codeMode);
  if (codeMode === "original") {
    const settings = withOriginalCodeMode(options.settings);
    if (settings) {
      options.settings = settings;
      // Claude Code no enciende el modo código con un entrypoint propio como `atic-code` (solo
      // con `cli` o los del SDK), y los del SDK esconden la sesión del `/resume`.
      options.env.CLAUDE_CODE_ENTRYPOINT = "cli";
    } else dlog(`sesión ${key}: modo código original sin aplicar (settings es una ruta)`);
  }
  const repl = codeMode === "repl";
  if (repl) options.mcpServers = { ...(options.mcpServers ?? {}), atic_repl: createReplServer(cwd) };
  const append = [params.appendSystemPrompt, repl ? REPL_GUIDE : null].filter(Boolean).join("\n\n");
  options.systemPrompt = append
    ? { type: "preset", preset: "claude_code", append }
    : { type: "preset", preset: "claude_code" };
  // Razonamiento visible (resumido), como en la extensión de VS Code; los modelos nuevos lo omiten si no se pide.
  if (params.thinking === true) options.thinking = { type: "adaptive", display: "summarized" };

  const q = query({ prompt: input.iterable, options });
  const session = {
    key,
    cwd,
    // La carpeta de la cuenta (de `params.env.CLAUDE_CONFIG_DIR`): sus archivos viven ahí.
    configDir: params.env && typeof params.env.CLAUDE_CONFIG_DIR === "string" ? params.env.CLAUDE_CONFIG_DIR : (STARTUP_CONFIG_DIR || null),
    q,
    input,
    buffer,
    permissions,
    sessionId: params.resume ?? null,
    // La sesión que tiene a su nombre en el registro de dueños (ninguna si no se pudo marcar).
    claimed: owners?.holds(claimed) ? claimed : null,
    // El modo de permisos que le puso la pill (al abrirla o con `setPermissionMode`).
    mode: params.permissionMode ?? null,
    known: new Set(),
    busy: false,
    lastIo: Date.now(),
    // Mensajes mandados cuyo eco no ha llegado: Claude Code todavía no los toma.
    unconsumed: 0,
    // De esos, cuántos alcanzó un Detener (`cutTurn`), y si el turno en curso es uno de ellos.
    doomed: 0,
    cutting: false,
    // Terminó un turno con mensajes en la cola de Claude Code: viene otro (`endTurn`).
    awaitingTurn: false,
    // Una tarea en segundo plano terminó durante el turno en curso (`endTurn`).
    lateNotice: false,
    queuedTimer: null,
    speed: makeSpeed(),
    // De qué cliente es (los eventos van solo a él) y lo que guarda para rearmarlo.
    client: ctx?.client ?? null,
    sticky: {},
    permData: new Map(),
    inflight: [],
    unseen: false,
    // Subagentes y tareas en segundo plano: su inicio y su último aviso, por id de tarea.
    tasks: new Map(),
    bgTasks: null,
  };
  sessions.set(key, session);
  dlog(`sesión ${key} abierta (cliente ${session.client ?? "-"}${params.resume ? ", retomada" : ""})`);
  void watchSession(session);

  // Metadatos (modelos, comandos, agentes, cuenta, estilos) sin gastar ningún mensaje.
  (async () => {
    try {
      const meta = await q.initializationResult();
      emit("meta", key, meta);
      if (params.flags && Object.keys(params.flags).length) await q.applyFlagSettings(params.flags);
      if (params.remoteControl) await setRemoteControl(session, true, params.title);
    } catch (e) {
      emit("error", key, { message: String(e?.message ?? e) });
    }
  })();

  // Lector de mensajes del SDK
  session.done = (async () => {
    try {
      for await (const m of q) {
        // Ya se cerró: lo que alcance a salir de su proceso no revive la conversación en la pill.
        if (sessions.get(key) !== session) continue;
        // Un fallo al procesar un mensaje no debe cerrar la conversación: se avisa y se sigue.
        try {
          handleMessage(session, m);
        } catch (e) {
          emit("error", key, { message: String(e?.message ?? e) });
        }
      }
      // Solo si sigue siendo la sesión vigente de esa clave: al reiniciar un chat (cerrar y volver a abrir
      // con la misma clave) el cierre tardío del proceso viejo no debe tocar al nuevo.
      if (sessions.get(key) === session) emit("closed", key, {});
      dlog(`sesión ${key} terminó (el proceso de Claude Code salió)`);
    } catch (e) {
      if (sessions.get(key) === session) emit("closed", key, { error: String(e?.message ?? e) });
      dlog(`sesión ${key} terminó con error: ${e?.message ?? e}`);
    } finally {
      buffer.flush();
      unwatch(session);
      if (sessions.get(key) === session) {
        sessions.delete(key);
        releaseClaim(session);
      }
    }
  })();

  return { ok: true };
}

/* ─────────── Un solo dueño entre procesos ─────────── */

// Se la pide al proceso que la tiene y, cuando la suelta, abre como siempre.
function takeOver(params, ctx) {
  const { key, resume } = params;
  const open = (async () => {
    if (!(await owners.claim(resume, { force: params.takeOver === true }))) {
      elsewhere.add(key);
      dlog(`sesión ${key} rechazada: ${resume} está trabajando en otro proceso`);
      throw new SessionElsewhere();
    }
    opening.delete(key);
    return startSession(params, ctx, true);
  })().finally(() => opening.delete(key));
  opening.set(key, open);
  return open;
}

function releaseClaim(s) {
  if (!owners || !s.claimed) return;
  // Otra sesión de este proceso puede tener la misma a su nombre.
  if ([...sessions.values()].some((o) => o !== s && o.claimed === s.claimed)) return;
  owners.release(s.claimed);
}

// Los subagentes que esta conversación delegó (el `tag` de la pill) y siguen en su turno, o los
// de ellos.
function delegating(key, depth = 4) {
  return (
    depth > 0 &&
    [...tags].some(([child, { tag }]) => {
      if (tag?.delegation?.parent !== key) return false;
      const s = sessions.get(child);
      const p = procs.get(child);
      return (s && inUse(s)) || (p && procBusy(p)) || delegating(child, depth - 1);
    })
  );
}

// Otro proceso del agente pide la sesión. Libre, se cierra y se suelta; trabajando, solo a la fuerza.
async function surrender({ sessionId, force }) {
  const mine = () => [...sessions.values()].filter((s) => s.claimed === sessionId);
  const busy = (s) => inUse(s) || delegating(s.key);
  if (!force && mine().some(busy)) return "busy";
  for (const s of mine()) {
    const cut = busy(s);
    dlog(`sesión ${s.key} se entrega a otro proceso${cut ? " (se corta lo que hacía)" : ""}`);
    elsewhere.add(s.key);
    emit("closed", s.key, cut ? { takenOver: true } : { elsewhere: true });
    drop(s);
    // Que su Claude Code termine de escribir antes de que el otro la retome.
    await Promise.race([s.done, new Promise((r) => setTimeout(r, 3000).unref?.())]);
  }
  // Se volvió a abrir aquí mientras salía.
  if (mine().length) return "busy";
  owners?.release(sessionId);
  return "released";
}

// Cierra una sesión sin soltar su marca.
function drop(s) {
  if (!procs.has(s.key)) tags.delete(s.key);
  dlog(`sesión ${s.key} cerrada (cliente ${s.client ?? "-"}, trabajando=${s.busy}, segundo plano=${backgroundRunning(s)})`);
  unwatch(s);
  s.input.close();
  s.q.close();
  sessions.delete(s.key);
}

// Remote Control: el ajuste remoteControlAtStartup solo deja el puente "ready" en sesiones del SDK;
// hay que pedirlo para que se conecte y la conversación aparezca en claude.ai/code y la app móvil.
// La autenticación la hace el binario de Claude Code: la referencia nunca ve credenciales.
async function setRemoteControl(s, enabled, name) {
  const r = await s.q.enableRemoteControl(enabled, name || undefined);
  emit("remote", s.key, enabled ? { on: true, url: r?.session_url ?? null } : { on: false });
  return r ?? null;
}

function handleMessage(s, m) {
  const { key, buffer } = s;
  if (m.session_id && m.session_id !== s.sessionId) {
    s.sessionId = m.session_id;
    // Recién se sabe cuál es (nueva, bifurcada o tras `/clear`): queda a su nombre.
    if (owners && s.claimed !== m.session_id) {
      releaseClaim(s);
      owners.claimNow(m.session_id);
      s.claimed = owners.holds(m.session_id) ? m.session_id : null;
    }
    emit("session", key, { sessionId: m.session_id });
  }
  // Empezó el turno que se esperaba: ya no vence (`endTurn`); dura hasta su resultado.
  if (s.awaitingTurn && opensTurn(m)) {
    clearTimeout(s.queuedTimer);
    s.queuedTimer = null;
    s.awaitingTurn = false;
  }
  s.lastIo = Date.now();
  switch (m.type) {
    case "stream_event": {
      const ev = m.event;
      const msg = m.message_id ?? s.currentMsg;
      // La hora se toma aquí, antes del lote de 30 ms del buffer.
      if (!m.parent_tool_use_id) {
        if (ev.type === "message_start") s.speed.start();
        else if (ev.type === "content_block_delta") s.speed.delta();
        else if (ev.type === "message_delta") s.speed.usage(ev.usage?.output_tokens);
        else if (ev.type === "message_stop") s.speed.stop();
      }
      if (ev.type === "message_start") {
        s.currentMsg = ev.message.id;
        buffer.push({ op: "message", msg: ev.message.id, parent: m.parent_tool_use_id ?? null, model: ev.message.model });
      } else if (ev.type === "content_block_start") {
        const b = ev.content_block;
        buffer.push({ op: "start", msg: s.currentMsg, index: ev.index, kind: b.type, id: b.id, name: b.name, parent: m.parent_tool_use_id ?? null });
      } else if (ev.type === "content_block_delta") {
        const d = ev.delta;
        const text = d.type === "text_delta" ? d.text : d.type === "thinking_delta" ? d.thinking : d.type === "input_json_delta" ? d.partial_json : null;
        if (text) buffer.push({ op: "delta", msg: s.currentMsg, index: ev.index, text });
      } else if (ev.type === "content_block_stop") {
        buffer.push({ op: "stop", msg: s.currentMsg, index: ev.index });
      }
      void msg;
      return;
    }
    case "assistant":
      buffer.flush();
      if (m.uuid) s.known.add(m.uuid);
      emit("assistant", key, {
        uuid: m.uuid,
        id: m.message.id,
        model: m.message.model,
        parent: m.parent_tool_use_id ?? null,
        content: m.message.content,
        error: m.error,
      });
      return;
    case "user":
      buffer.flush();
      if (m.uuid) s.known.add(m.uuid);
      // Un mensaje que no escribimos aquí (p. ej. desde claude.ai/code con Remote Control) abre un turno.
      if (!m.isReplay && !m.isSynthetic && !m.parent_tool_use_id && hasText(m.message?.content)) s.busy = true;
      // El eco de uno de los nuestros: Claude Code ya lo tomó (al abrir un turno o dentro del que
      // corre). Los avisos de tareas y de otras sesiones también llegan como eco, con su `origin`.
      if (m.isReplay && !m.isSynthetic && !m.parent_tool_use_id && isOwnOrigin(m.origin) && hasText(m.message?.content)) {
        s.unconsumed = Math.max(0, s.unconsumed - 1);
        if (s.doomed > 0) {
          s.doomed -= 1;
          cutTurn(s);
        }
      }
      emit("user", key, {
        uuid: m.uuid,
        parent: m.parent_tool_use_id ?? null,
        content: m.message?.content,
        isReplay: !!m.isReplay,
        isSynthetic: !!m.isSynthetic,
        // De dónde viene según Claude Code (otra sesión, por ejemplo): la pill dibuja el mensaje
        // de otra sesión por esto y no por su texto, que cualquiera puede escribir o pegar.
        origin: m.origin ?? null,
      });
      return;
    case "result":
      buffer.flush();
      // El archivo de la sesión ya existe (en conversaciones nuevas aparece con el primer mensaje).
      void watchSession(s);
      scheduleCheck(s);
      emit("result", key, {
        subtype: m.subtype,
        isError: m.is_error,
        result: m.result,
        durationMs: m.duration_ms,
        durationApiMs: m.duration_api_ms,
        numTurns: m.num_turns,
        costUsd: m.total_cost_usd,
        usage: m.usage,
        modelUsage: m.modelUsage,
        errors: m.errors,
        speed: s.speed.take(),
        // Lo cortó un Detener de antes de que el turno empezara: la pill no lo toma por una falla.
        ...(s.cutting ? { stopped: true } : null),
      });
      s.cutting = false;
      // Después del resultado: la pill lo toma como fin de turno y el aviso de `endTurn` la
      // vuelve a dejar trabajando.
      endTurn(s);
      // Claude Code puede escribir el título un poco después del resultado: se mira de nuevo.
      void sendAiTitle(s);
      setTimeout(() => void sendAiTitle(s), 6000);
      return;
    case "prompt_suggestion":
      if (m.suggestion?.trim()) emit("suggestion", key, { text: m.suggestion });
      return;
    case "rate_limit_event":
      emit("rate_limit", key, m.rate_limit_info);
      return;
    case "system":
      buffer.flush();
      if (m.subtype === "init") {
        // Terminó una tarea en segundo plano con el chat en reposo: Claude Code abre un turno solo
        // (sin mensaje del usuario) para contarlo. Se marca ya, antes del primer token, para que la
        // interfaz muestre «Trabajando…», encole lo que se escriba y no lo tome por un cambio externo.
        if (!s.busy && s.autoTurn && Date.now() - s.autoTurn < AUTO_TURN_MS) {
          s.busy = true;
          emit("turn", key, { auto: true });
        }
        s.autoTurn = 0;
        emit("init", key, {
          model: m.model,
          permissionMode: m.permissionMode,
          tools: m.tools,
          mcpServers: m.mcp_servers,
          slashCommands: m.slash_commands,
          outputStyle: m.output_style,
          apiKeySource: m.apiKeySource,
          cwd: m.cwd,
          fastModeState: m.fast_mode_state,
        });
      } else {
        if (m.subtype === "task_notification" && !m.skip_transcript && !m.ambient) {
          if (s.busy) s.lateNotice = true;
          else s.autoTurn = Date.now();
        }
        emit("system", key, m);
      }
      return;
    default:
      // Progreso de herramientas, tareas en segundo plano, hooks, avisos…
      emit("other", key, m);
  }
}

// El `interrupt` de Claude Code corta el turno en curso, pero lo que tiene en su cola (dirigido,
// o mandado mientras la sesión abría) sobrevive y abre otro turno: al llegar su eco se corta
// también, así Detener detiene todo lo que ya estaba mandado.
function cutTurn(s) {
  s.cutting = true;
  s.q.interrupt().catch((e) => dlog(`sesión ${s.key}: no se pudo cortar el turno en cola: ${e?.message ?? e}`));
}

// Un eco sin `origin` (o de una persona) es de un mensaje mandado con `send`.
const isOwnOrigin = (origin) => !origin?.kind || origin.kind === "human";

// Lo que solo llega con un turno corriendo (los avisos de tareas en segundo plano no).
const opensTurn = (m) =>
  m.type === "stream_event" || m.type === "assistant" || (m.type === "system" && m.subtype === "init") || (m.type === "user" && !m.parent_tool_use_id);

// Terminó un turno. Un mensaje mandado con el turno en curso (dirigir) que Claude Code no alcanzó
// a tomar queda en su cola y abre otro turno apenas termina este, tras sus hooks y la espera de la
// API: hasta entonces solo queda escrito en el archivo. Cerrar o retomar la sesión en ese hueco
// (un «cambio de fuera», retirar el proceso) mata ese turno y el mensaje se queda sin respuesta.
// Así que la sesión sigue trabajando hasta el turno siguiente; si no llega en `QUEUED_TURN_MS`,
// se da por perdido y queda libre.
function endTurn(s) {
  clearTimeout(s.queuedTimer);
  s.queuedTimer = null;
  s.awaitingTurn = s.unconsumed > 0;
  s.busy = s.awaitingTurn;
  // Una tarea en segundo plano terminó con el turno ya cerrando: Claude Code abre otro para contarlo.
  if (s.lateNotice && !s.awaitingTurn) s.autoTurn = Date.now();
  s.lateNotice = false;
  if (!s.awaitingTurn) return;
  emit("turn", s.key, { queued: true });
  s.queuedTimer = setTimeout(() => {
    s.queuedTimer = null;
    if (!s.awaitingTurn || sessions.get(s.key) !== s) return;
    dlog(`sesión ${s.key}: el mensaje en cola no abrió turno; queda libre`);
    s.awaitingTurn = false;
    s.unconsumed = 0;
    s.doomed = 0;
    s.busy = false;
    emit("turn", s.key, { queued: false });
    scheduleCheck(s);
  }, QUEUED_TURN_MS);
}

/* ─────────── Última actividad real de una sesión ─────────── */
// `lastModified` es la fecha del archivo, y Claude Code escribe metadatos al reanudar una sesión aunque
// no se envíe nada: una conversación de hace días aparecería como "ahora". Se usa la hora del último
// mensaje, leída del final del archivo.

// Con la carpeta del arranque: `process.env` puede tener por un rato la de otra cuenta.
const defaultProjects = () => join(STARTUP_CONFIG_DIR || join(homedir(), ".claude"), "projects");
// La carpeta `projects` de una cuenta (`configDir` de la pill; sin él, la de siempre).
const projectsOf = (configDir) => (typeof configDir === "string" && configDir ? join(configDir, "projects") : defaultProjects());
const projectDir = (cwd, configDir) => join(projectsOf(configDir), String(cwd).replace(/[^a-zA-Z0-9]/g, "-"));

async function lastMessageTime(file) {
  let fh;
  try {
    fh = await openFile(file, "r");
    const { size } = await fh.stat();
    for (const span of [64 * 1024, 1024 * 1024]) {
      const len = Math.min(span, size);
      const buf = Buffer.alloc(len);
      await fh.read(buf, 0, len, size - len);
      const lines = buf.toString("utf8").split("\n");
      for (let i = lines.length - 1; i >= 0; i--) {
        const l = lines[i];
        if (!l.includes('"timestamp"') || !(l.includes('"type":"user"') || l.includes('"type":"assistant"'))) continue;
        try {
          const r = JSON.parse(l);
          if ((r.type === "user" || r.type === "assistant") && r.timestamp && !r.isSidechain) return { time: Date.parse(r.timestamp), state: endState(r) };
        } catch {
          /* línea cortada al inicio del bloque */
        }
      }
      if (len === size) break;
    }
  } catch {
    /* archivo no encontrado: se queda la fecha del SDK */
  } finally {
    await fh?.close();
  }
  return null;
}

/** En qué quedó la conversación según su último mensaje: `done`, `asking` (terminó preguntando) o `stopped`. */
function endState(entry) {
  const content = entry.message?.content;
  if (entry.type === "assistant") {
    const blocks = Array.isArray(content) ? content : [{ type: "text", text: String(content ?? "") }];
    const last = blocks.filter((b) => b?.type === "text" || b?.type === "tool_use").at(-1);
    if (!last || last.type === "tool_use") return "stopped";
    return /\?[*_`)"»”]*\s*$/.test(last.text ?? "") ? "asking" : "done";
  }
  // Lo último es tuyo (o el resultado de una herramienta): el turno no llegó a cerrarse.
  return "stopped";
}

/** Modelo y nivel de la última respuesta de la conversación principal (para retomarla con los mismos). */
async function lastSettings(file) {
  let fh;
  try {
    fh = await openFile(file, "r");
    const { size } = await fh.stat();
    for (const span of [256 * 1024, 4 * 1024 * 1024]) {
      const len = Math.min(span, size);
      const buf = Buffer.alloc(len);
      await fh.read(buf, 0, len, size - len);
      const lines = buf.toString("utf8").split("\n");
      for (let i = lines.length - 1; i >= 0; i--) {
        const l = lines[i];
        if (!l.includes('"type":"assistant"')) continue;
        try {
          const r = JSON.parse(l);
          const model = r.message?.model;
          if (r.type === "assistant" && !r.isSidechain && model && !model.startsWith("<")) return { model, effort: r.effort ?? null };
        } catch {
          /* línea cortada al inicio del bloque */
        }
      }
      if (len === size) break;
    }
  } catch {
    /* sin archivo */
  } finally {
    await fh?.close();
  }
  return null;
}

async function withLastActivity(list, dir, configDir) {
  await Promise.all(
    list.map(async (s) => {
      const last = await lastMessageTime(join(projectDir(s.cwd || dir, configDir), `${s.sessionId}.jsonl`));
      if (last?.time) s.lastModified = last.time;
      if (last?.state) s.endState = last.state;
    }),
  );
  return list.sort((a, b) => b.lastModified - a.lastModified);
}

/* ─────────── Cambios hechos desde fuera (VS Code, la terminal, otra app) ─────────── */
// Otro cliente de Claude Code puede seguir la misma conversación y escribir en su archivo. Si la referencia no se
// entera, su proceso continúa desde un punto viejo y la conversación se parte en dos ramas. Se vigila el
// archivo de cada sesión viva: si aparece un mensaje que este proceso no conoce (y no está en medio de
// un turno), se avisa a la interfaz para que recargue y reconecte el chat en el punto más reciente.

const hasText = (content) =>
  typeof content === "string" ? content.trim().length > 0 : Array.isArray(content) && content.some((b) => b?.type === "text" && b.text?.trim());

/** UUID del último mensaje (usuario o Claude) de la conversación principal, leído del final del archivo. */
async function lastEntryUuid(file) {
  let fh;
  try {
    fh = await openFile(file, "r");
    const { size } = await fh.stat();
    const len = Math.min(256 * 1024, size);
    const buf = Buffer.alloc(len);
    await fh.read(buf, 0, len, size - len);
    const lines = buf.toString("utf8").split("\n");
    for (let i = lines.length - 1; i >= 0; i--) {
      const l = lines[i];
      if (!(l.includes('"type":"user"') || l.includes('"type":"assistant"'))) continue;
      try {
        const r = JSON.parse(l);
        // Lo que Claude Code agrega solo (el compañero `isMeta` de un mensaje con imagen, el relleno
        // sintético al retomar con un mensaje sin respuesta) nunca llega como evento: no es de fuera.
        if (r.isMeta || r.message?.model === "<synthetic>") continue;
        if ((r.type === "user" || r.type === "assistant") && r.uuid && !r.isSidechain) return r.uuid;
      } catch {
        /* línea cortada */
      }
    }
  } catch {
    /* todavía no existe */
  } finally {
    await fh?.close();
  }
  return null;
}

// El archivo de una sesión, en la carpeta de su cuenta (`s.configDir` o la de siempre).
const sessionFile = (s) => join(projectDir(s.cwd, s.configDir), `${s.sessionId}.jsonl`);

// El título que Claude Code le genera a la sesión (`{"type":"ai-title","aiTitle":…}`), el último
// que aparezca. Se escribe al principio: la primera vez se lee el archivo desde el inicio
// (hasta 4 MB); después basta el final, por si lo rehace.
async function aiTitleOf(file, fromStart) {
  let fh;
  try {
    fh = await openFile(file, "r");
    const { size } = await fh.stat();
    const len = Math.min(fromStart ? 4 * 1024 * 1024 : 256 * 1024, size);
    const buf = Buffer.alloc(len);
    await fh.read(buf, 0, len, fromStart ? 0 : size - len);
    let title = null;
    for (const l of buf.toString("utf8").split("\n")) {
      if (!l.includes('"type":"ai-title"')) continue;
      try {
        const t = JSON.parse(l).aiTitle?.trim();
        if (t) title = t;
      } catch {
        /* línea cortada */
      }
    }
    return title;
  } catch {
    return null;
  } finally {
    await fh?.close();
  }
}

// Al terminar un turno: si el título generado es nuevo, la pill lo usa en vez del primer mensaje.
async function sendAiTitle(s) {
  if (!s.sessionId) return;
  const title = await aiTitleOf(sessionFile(s), !s.aiTitle);
  if (!title || title === s.aiTitle || sessions.get(s.key) !== s) return;
  s.aiTitle = title;
  emit("title", s.key, { title });
}

async function watchSession(s) {
  if (s.watcher || !s.sessionId) return;
  const file = sessionFile(s);
  const base = await lastEntryUuid(file);
  if (s.watcher || sessions.get(s.key) !== s) return;
  if (base) s.lastSeen = base; // lo que ya estaba al abrir la sesión cuenta como conocido
  try {
    s.watcher = watch(file, () => scheduleCheck(s));
  } catch {
    /* el archivo aparece con el primer mensaje: se vuelve a intentar al terminar el turno */
  }
}

function unwatch(s) {
  clearTimeout(s.checkTimer);
  clearTimeout(s.queuedTimer);
  s.watcher?.close();
  s.watcher = null;
}

function scheduleCheck(s) {
  clearTimeout(s.checkTimer);
  s.checkTimer = setTimeout(() => void checkExternal(s), 700);
}

async function checkExternal(s) {
  if (sessions.get(s.key) !== s || !s.sessionId) return;
  // En medio de un turno propio (o del que se abre tras una tarea en segundo plano, o del que
  // espera un mensaje en cola): se revisa al terminar.
  if (s.busy || s.autoTurn || s.awaitingTurn) return;
  const u = await lastEntryUuid(sessionFile(s));
  // Mientras se leía pudo cerrarse o empezar un turno: lo nuevo puede ser de ese turno.
  if (sessions.get(s.key) !== s || s.busy || s.awaitingTurn) return;
  if (!u || u === s.lastSeen || s.known.has(u)) {
    if (u) s.lastSeen = u;
    return;
  }
  s.lastSeen = u;
  emit("external", s.key, { sessionId: s.sessionId });
}

/* ─────────── Métodos ─────────── */

// Cambia el modo de permisos de la sesión y recuerda cuál le puso la pill.
function setMode(s, mode) {
  s.mode = mode;
  return s.q.setPermissionMode(mode);
}

const need = (key) => {
  if (elsewhere.has(key)) throw new SessionElsewhere();
  const s = sessions.get(key);
  if (!s) throw new Error(`No hay una sesión activa (${key})`);
  return s;
};

const methods = {
  ping: () => ({ pong: true, claude: CLAUDE ?? "bundled" }),
  start: startSession,
  send: ({ key, text, images }) => {
    const s = need(key);
    const content = [];
    for (const img of images ?? []) content.push({ type: "image", source: { type: "base64", media_type: img.mediaType, data: img.data } });
    content.push({ type: "text", text });
    // Trabaja desde ya, no desde la primera respuesta: entre medio Claude Code corre sus hooks y
    // espera a la API, y la sesión no se puede cerrar ni retomar.
    // Libre no queda nada mandado que un Detener anterior deba cortar.
    if (!s.busy) s.doomed = 0;
    s.busy = true;
    s.lastIo = Date.now();
    s.unconsumed += 1;
    s.input.push({ type: "user", message: { role: "user", content }, parent_tool_use_id: null, session_id: s.sessionId ?? "" });
    return { ok: true };
  },
  interrupt: async ({ key }) => {
    const s = need(key);
    // Antes de esperar: lo que se mande después de este Detener no lo alcanza.
    s.doomed = s.unconsumed;
    for (const [id, resolve] of s.permissions) {
      resolve({ behavior: "deny", message: "Interrumpido por el usuario", interrupt: true });
      s.permissions.delete(id);
    }
    await s.q.interrupt();
    return { ok: true };
  },
  // Con `idle` (la pill la cierra solo por no usarse) se niega si trabaja: el turno que abre una
  // tarea en segundo plano pudo empezar mientras el pedido venía en camino.
  close: ({ key, idle }) => {
    const s = sessions.get(key);
    if (idle && s && inUse(s)) return { ok: false, busy: true, turn: s.busy };
    elsewhere.delete(key);
    if (s) {
      drop(s);
      releaseClaim(s);
    } else if (!procs.has(key)) tags.delete(key);
    return { ok: true };
  },
  permission: ({ key, requestId, result }) => {
    const s = need(key);
    const resolve = s.permissions.get(requestId);
    if (!resolve) return { ok: false };
    s.permissions.delete(requestId);
    resolve(result);
    return { ok: true };
  },
  setModel: ({ key, model }) => need(key).q.setModel(model),
  setPermissionMode: ({ key, mode }) => setMode(need(key), mode),
  applyFlags: ({ key, settings }) => need(key).q.applyFlagSettings(settings),
  // Thinking en vivo: activado = razonamiento resumido visible; desactivado = sin razonamiento.
  setThinking: ({ key, on }) => (on ? need(key).q.setMaxThinkingTokens(null, "summarized") : need(key).q.setMaxThinkingTokens(0)),
  rewindFiles: ({ key, messageId, dryRun }) => need(key).q.rewindFiles(messageId, { dryRun }),
  usage: ({ key }) => need(key).q.usage_EXPERIMENTAL_MAY_CHANGE_DO_NOT_RELY_ON_THIS_API_YET({ skipBehaviors: true }),
  context: ({ key }) => need(key).q.getContextUsage({ detail: "summary" }),
  account: ({ key }) => need(key).q.accountInfo(),
  mcpStatus: ({ key }) => need(key).q.mcpServerStatus(),
  mcpToggle: ({ key, name, enabled }) => need(key).q.toggleMcpServer(name, enabled),
  mcpReconnect: ({ key, name }) => need(key).q.reconnectMcpServer(name),
  reloadPlugins: ({ key }) => need(key).q.reloadPlugins(),
  remoteControl: ({ key, enabled, name }) => setRemoteControl(need(key), enabled, name),
  stopTask: ({ key, taskId }) => need(key).q.stopTask(taskId),
  backgroundTasks: ({ key, toolUseId }) => need(key).q.backgroundTasks(toolUseId),
  listSessions: async ({ dir, limit, configDir, configDirs, codexHomes }) => {
    // Las sesiones de todas las cuentas de Claude: el SDK lee `CLAUDE_CONFIG_DIR`
    // del proceso, así que se lista una carpeta cada vez (en serie, por el candado).
    const claudeDirs = Array.isArray(configDirs) && configDirs.length ? configDirs : [typeof configDir === "string" && configDir ? configDir : null];
    const seen = new Map();
    for (const cfg of claudeDirs) {
      try {
        const list = await withConfigDir(cfg, () => listSessions({ dir, limit }));
        await withLastActivity(list, dir, typeof cfg === "string" && cfg ? cfg : configDir);
        for (const s of list) {
          if (seen.has(s.sessionId)) continue;
          if (typeof cfg === "string" && cfg) s.configDir = cfg;
          seen.set(s.sessionId, s);
        }
      } catch {
        /* una cuenta sin carpeta o ilegible no quita las demás */
      }
    }
    // Las de Codex se suman a las de Claude; si no se pueden leer, quedan solo las de Claude.
    const homes = Array.isArray(codexHomes) && codexHomes.length ? codexHomes : [null];
    const codexLists = await Promise.all(
      homes.map((home) =>
        (typeof home === "string" && home ? listCodexSessions({ dir, limit, root: join(home, "sessions") }) : listCodexSessions({ dir, limit })).catch(() => []),
      ),
    );
    const all = [...seen.values(), ...codexLists.flat()].sort((a, b) => b.lastModified - a.lastModified);
    return limit ? all.slice(0, limit) : all;
  },
  deleteSession: ({ sessionId, dir, agent, configDir, codexHome }) =>
    agent === "codex"
      ? deleteCodexSession({ sessionId, root: typeof codexHome === "string" && codexHome ? join(codexHome, "sessions") : undefined })
      : withConfigDir(configDir, () => deleteSession(sessionId, { dir })),
  sessionMessages: ({ sessionId, dir, agent, configDir, codexHome }) =>
    agent === "codex"
      ? codexSessionMessages({ sessionId, root: typeof codexHome === "string" && codexHome ? join(codexHome, "sessions") : undefined })
      : withConfigDir(configDir, () => getSessionMessages(sessionId, { dir })),
  // Con el título generado (`aiTitle`), que `getSessionInfo` no separa del primer mensaje.
  sessionInfo: async ({ sessionId, dir, configDir }) => {
    const [info, aiTitle] = await Promise.all([
      withConfigDir(configDir, () => getSessionInfo(sessionId, { dir })),
      aiTitleOf(join(projectDir(dir, configDir), `${sessionId}.jsonl`), true),
    ]);
    return info ? { ...info, aiTitle, ...(typeof configDir === "string" && configDir ? { configDir } : null) } : info;
  },
  renameSession: ({ sessionId, title, dir, configDir }) => withConfigDir(configDir, () => renameSession(sessionId, title, { dir })),
  // Volver atrás desde el celular: la rama se guarda al tiro, con su id (el PC la abre con
  // `resumeSessionAt`, pero ahí el id llega recién con el primer mensaje).
  forkSession: ({ sessionId, upToMessageId, dir, title, configDir }) => withConfigDir(configDir, () => forkSession(sessionId, { dir, upToMessageId, title })),
  sessionSettings: ({ sessionId, dir, configDir }) => lastSettings(join(projectDir(dir, configDir), `${sessionId}.jsonl`)),
  claudeInfo: () => claudeInfo(),
  claudeUpdate: () => claudeUpdate(),
  // Agentes ACP que corren aquí y no en la pill (ver «Procesos de agentes ACP»).
  setPath: (params) => setPath(params),
  procSpawn: (params, ctx) => procSpawn(params, ctx),
  procWrite: ({ key, line }) => {
    const p = procs.get(key);
    if (!p || !p.alive) throw new Error(`No hay un agente vivo (${key})`);
    procWrite(p, String(line));
    return { ok: true };
  },
  procKill: ({ key }) => {
    const p = procs.get(key);
    if (p) procKill(p);
    if (!sessions.has(key)) tags.delete(key);
    return { ok: true };
  },
  procList: (_, ctx) => procSnapshot(ctx?.client ?? null, false),
  // Lo que la pill quiere recuperar de una conversación al volver (opaco para este proceso).
  setTag: ({ key, tag }, ctx) => {
    if (tag === undefined || tag === null) tags.delete(key);
    else tags.set(key, { client: ctx?.client ?? null, tag });
    return { ok: true };
  },
  // Cerrar el proceso (Claude Code recién instalado, por ejemplo); con algo trabajando, no.
  shutdown: ({ force } = {}) => {
    if (!DAEMON) return { ok: false };
    if (!force && working()) return { ok: false, busy: true };
    setTimeout(quit, 100);
    return { ok: true };
  },
  // Una pill de otra versión: este proceso se reemplaza apenas no haya nada trabajando.
  retire: () => {
    if (!retiring) dlog(`retiro pedido por una pill de otra versión (trabajando=${working()})`);
    retiring = true;
    return { ok: true };
  },
};

/* ─────────── Claude Code instalado: versión y actualización ─────────── */
// Se usa el mismo binario que las conversaciones; la actualización la hace el propio `claude update`.

const claudeBin = () => CLAUDE || "claude";

function claudeVersion() {
  return new Promise((resolve) =>
    execFile(claudeBin(), ["--version"], { timeout: 15_000 }, (err, stdout) => resolve(err ? null : (/(\d+\.\d+\.\d+)/.exec(String(stdout))?.[1] ?? null))),
  );
}

async function latestVersion() {
  try {
    const r = await fetch("https://registry.npmjs.org/@anthropic-ai/claude-code/latest", { signal: AbortSignal.timeout(8000) });
    return (await r.json()).version ?? null;
  } catch {
    return null;
  }
}

async function claudeInfo() {
  const [version, latest] = await Promise.all([claudeVersion(), latestVersion()]);
  let target = null;
  try {
    target = CLAUDE ? realpathSync(CLAUDE) : null;
  } catch {
    /* sin enlace */
  }
  return { version, latest, path: CLAUDE ?? null, target };
}

let updating = null;
function claudeUpdate() {
  // Un solo `claude update` a la vez: si ya hay uno en curso se espera ese mismo.
  updating ??= new Promise((resolve) => {
    const p = spawn(claudeBin(), ["update"], { env: launchEnv() });
    const chunk = (d) => emit("claudeUpdate", null, { text: String(d) });
    p.stdout.on("data", chunk);
    p.stderr.on("data", chunk);
    p.on("error", (e) => resolve({ ok: false, message: String(e.message) }));
    p.on("close", async (code) => resolve({ ok: code === 0, code, version: await claudeVersion() }));
  }).finally(() => (updating = null));
  return updating;
}

/* ─────────── Procesos de agentes ACP ─────────── */
// La pill manda el programa y sus argumentos ya resueltos (los shims `.cmd` de npm van tras
// `cmd /C`). Este proceso no entiende ACP: solo pasa líneas y mira lo justo para saber si hay
// un turno en curso, para no retirarse ni cerrarse con un agente trabajando:
// - ACP: desde que la pill escribe `session/prompt` hasta la respuesta con el mismo id.
// - Codex (`app-server`): desde `turn/start` hasta el aviso `turn/completed` (o un error en la
//   respuesta a `turn/start`).
//
// El registro de dueños (`owners.mjs`) es solo de las sesiones de Claude: a los agentes ACP,
// por ahora, dos Atic sí los pueden retomar a la vez.

const procs = new Map(); // clave → Proc
const tags = new Map(); // clave → { client, tag }
// Lo que se guarda de cada proceso para rearmar su chat: las primeras líneas (abrir la sesión,
// sus opciones) y las últimas, con un tope de líneas y de bytes.
const PROC_HEAD = 40;
const PROC_TAIL = Number(process.env.ATIC_PROC_HISTORY) || 3000;
const PROC_TAIL_BYTES = 6_000_000;

function procRemember(p, d, line) {
  p.lastIo = Date.now();
  const entry = { d, line };
  if (p.head.length < PROC_HEAD) return void p.head.push(entry);
  p.tail.push(entry);
  p.tailBytes += line.length;
  while (p.tail.length > PROC_TAIL || (p.tailBytes > PROC_TAIL_BYTES && p.tail.length > 1)) {
    p.tailBytes -= p.tail.shift().line.length;
    p.dropped += 1;
  }
}

const parseLine = (line) => {
  try {
    const msg = JSON.parse(line);
    return msg && typeof msg === "object" ? msg : null;
  } catch {
    return null;
  }
};

// Lo que escribe la pill: abre un turno.
function procTurnIn(p, msg) {
  if (!msg || msg.id === undefined || msg.id === null) return;
  if (msg.method === "session/prompt") p.turns.add(String(msg.id));
  else if (msg.method === "turn/start") {
    p.codexStart = String(msg.id);
    p.codexTurn = true;
  }
}

// Lo que escribe el agente: cierra el turno.
function procTurnOut(p, msg) {
  if (!msg) return;
  if (msg.method === "turn/completed") {
    p.codexTurn = false;
    return;
  }
  if (msg.method || msg.id === undefined || msg.id === null) return;
  const id = String(msg.id);
  p.turns.delete(id);
  if (id === p.codexStart) {
    p.codexStart = null;
    if (msg.error) p.codexTurn = false;
  }
}

const procBusy = (p) => p.alive && (p.turns.size > 0 || p.codexTurn);

function procWrite(p, line) {
  procRemember(p, "in", line);
  procTurnIn(p, parseLine(line));
  p.child.stdin.write(line + "\n");
}

function procKill(p) {
  if (!p.alive) return;
  p.killed = true;
  try {
    p.child.stdin.end();
  } catch {
    /* ya cerrado */
  }
  // Los shims de npm y Cursor corren tras un `cmd`/`powershell`: hay que llevarse el árbol.
  if (process.platform === "win32") {
    execFile("taskkill", ["/PID", String(p.child.pid), "/T", "/F"], { windowsHide: true }, () => {});
  } else {
    try {
      process.kill(-p.child.pid, "SIGTERM");
    } catch {
      p.child.kill("SIGTERM");
    }
    // Un hijo que no hace caso (un servidor de OpenCode, por ejemplo) no se queda
    // ocupando memoria: a los 3 s va todo el grupo con SIGKILL.
    setTimeout(() => {
      if (!p.alive) return;
      try {
        process.kill(-p.child.pid, "SIGKILL");
      } catch {
        try {
          p.child.kill("SIGKILL");
        } catch {
          /* ya salió */
        }
      }
    }, 3000).unref?.();
  }
}

// Los agentes ACP que lanza la pill (`AGENTS` en `acp.rs`), cada uno con sus argumentos.
const PROC_AGENTS = new Map([
  ["codex", ["app-server"]],
  ["opencode", ["acp"]],
  ["cursor-agent", ["acp"]],
  ["grok", ["agent", "stdio"]],
  ["agy", ["acp"]],
]);
// Un programa más, por su ruta exacta: lo fija quien arranca este proceso (las pruebas lanzan
// un agente de mentira con Node), no quien le habla.
const PROC_EXTRA = process.env.ATIC_SIDECAR_PROC_ALLOW || null;

const leaf = (path) => String(path).split(/[\\/]/).pop();

// ¿Es uno de los agentes de `PROC_AGENTS` con sus argumentos? Por el nombre del ejecutable: en
// Windows los que son un guion (`opencode.cmd`) llegan tras `cmd /C`, como los arma la pill.
function procAllowed(program, args) {
  if (PROC_EXTRA && program === PROC_EXTRA) return true;
  let name = String(program);
  let rest = args;
  if (process.platform === "win32" && /^cmd(\.exe)?$/i.test(leaf(name)) && rest.length >= 2 && /^\/c$/i.test(rest[0])) {
    name = rest[1];
    // `cmd` interpreta estos caracteres: una ruta con ellos correría otra cosa.
    if (!/\.(cmd|bat)$/i.test(name) || /[&|<>^%"\r\n]/.test(name)) return false;
    rest = rest.slice(2);
  }
  const expected = PROC_AGENTS.get(leaf(name).replace(/\.(exe|com|cmd|bat)$/i, "").toLowerCase());
  return !!expected && expected.length === rest.length && expected.every((arg, i) => arg === rest[i]);
}

// Las variables extra que manda la pill (el entorno preparado del worktree del hijo): solo
// nombres válidos y valores de texto, y nunca las que identifican la sesión ante el hub.
function extraEnv(env) {
  const out = {};
  if (!env || typeof env !== "object") return out;
  for (const [name, value] of Object.entries(env)) {
    if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(name) || typeof value !== "string") continue;
    if (/^ATIC_(SESSION|ROOT|DELEGATE_DEPTH|HUB_TOKEN)$/.test(name)) continue;
    out[name] = value;
  }
  return out;
}

function procSpawn({ key, program, args, cwd, meta, tag, path, env }, ctx) {
  if (!key || !program) throw new Error("procSpawn necesita key y program");
  // Un CLI de npm (`codex.cmd`) busca `node` en el PATH: el fresco de la pill.
  if (path) setPath({ path });
  const argv = Array.isArray(args) ? args.map(String) : [];
  if (!procAllowed(program, argv)) throw new Error("procSpawn solo lanza los agentes de Atic Code");
  // Una pill que lo lanza de nuevo ya no tiene el anterior: se reemplaza.
  const old = procs.get(key);
  if (old) {
    old.replaced = true;
    procKill(old);
    procs.delete(key);
  }
  if (tag !== undefined && tag !== null) tags.set(key, { client: ctx?.client ?? null, tag });
  return new Promise((resolve, reject) => {
    let child;
    try {
      // La carpeta puede no existir todavía (perfil nuevo): se crea antes de
      // lanzar, que un `cwd` ausente falla igual que si faltara el programa.
      if (cwd) mkdirSync(cwd, { recursive: true });
      child = spawn(program, argv, {
        cwd: cwd || undefined,
        env: launchEnv(extraEnv(env)),
        stdio: ["pipe", "pipe", "pipe"],
        windowsHide: true,
        // En Unix, su propio grupo: así se mata con sus hijos.
        detached: process.platform !== "win32",
      });
    } catch (e) {
      return reject(e);
    }
    const p = {
      key,
      child,
      client: ctx?.client ?? null,
      meta: meta ?? null,
      head: [],
      tail: [],
      tailBytes: 0,
      dropped: 0,
      turns: new Set(),
      codexTurn: false,
      codexStart: null,
      lastIo: Date.now(),
      alive: true,
      started: false,
      killed: false,
      replaced: false,
      announced: false,
    };
    procs.set(key, p);
    child.stdin.on("error", () => {});
    // Lo último que escribió por stderr va con su salida: es lo que explica por qué se cayó.
    // La pill lo limpia y le tapa las credenciales antes de mostrarlo.
    const errTail = [];
    const errLines = readline.createInterface({ input: child.stderr, crlfDelay: Infinity });
    errLines.on("error", () => {});
    errLines.on("line", (line) => {
      if (!line.trim()) return;
      errTail.push(line.slice(0, 400));
      if (errTail.length > 20) errTail.shift();
    });
    const lines = readline.createInterface({ input: child.stdout, crlfDelay: Infinity });
    lines.on("error", () => {});
    lines.on("line", (line) => {
      if (!line.trim()) return;
      procRemember(p, "out", line);
      procTurnOut(p, parseLine(line));
      deliver(p.client, { event: "procOut", key, data: { line } });
    });
    child.once("spawn", () => {
      p.started = true;
      dlog(`agente ${key} lanzado (pid ${child.pid}, cliente ${p.client ?? "-"}, ${meta?.cli ?? program})`);
      resolve({ ok: true, pid: child.pid });
    });
    child.once("error", (e) => {
      if (!p.started) {
        p.alive = false;
        if (procs.get(key) === p) procs.delete(key);
        reject(e);
      } else dlog(`agente ${key}: ${e?.message ?? e}`);
    });
    // Se cierra al soltar sus tubos (`close`: ya salieron todas sus líneas). Si un nieto se queda
    // con ellos, se da por terminado igual un rato después de `exit`.
    let finished = false;
    const finish = (code) => {
      if (finished || !p.started) return;
      finished = true;
      p.alive = false;
      if (procs.get(key) === p) procs.delete(key);
      dlog(`agente ${key} terminó (código ${code}${p.killed ? ", cerrado" : ""})`);
      // Uno reemplazado por otro con la misma clave no avisa: el chat sigue con el nuevo.
      if (!p.replaced && !p.announced) deliver(p.client, { event: "procExit", key, data: { code, stderr: errTail } });
      if (!p.replaced && !sessions.has(key) && !procs.has(key)) tags.delete(key);
    };
    child.once("close", (code, signal) => finish(code ?? signal ?? null));
    child.once("exit", (code, signal) => {
      p.alive = false;
      setTimeout(() => finish(code ?? signal ?? null), 2000).unref();
    });
  });
}

// Los agentes vivos de un cliente; con `withLines`, lo guardado para rearmar sus chats.
function procSnapshot(client, withLines) {
  return [...procs.values()]
    .filter((p) => p.alive && p.client === client)
    .map((p) => {
      const item = { key: p.key, meta: p.meta, tag: tags.get(p.key)?.tag ?? null, busy: procBusy(p), pid: p.child.pid };
      if (withLines) {
        item.lines = [...p.head, ...p.tail];
        item.dropped = p.dropped;
      }
      return item;
    });
}

/* ─────────── Bucle principal ─────────── */

async function handle(req, ctx, reply) {
  const fn = methods[req.method];
  try {
    if (!fn) throw new Error(`Método desconocido: ${req.method}`);
    // Lo que llega mientras su `start` espera a otro proceso va después de él.
    const wait = opening.get(req.params?.key);
    if (wait) await wait.catch(() => {});
    const result = await fn(req.params ?? {}, ctx);
    reply({ id: req.id, result: result ?? null });
  } catch (e) {
    reply({ id: req.id, error: String(e?.message ?? e), ...(e instanceof SessionElsewhere ? { code: e.code } : null) });
  }
}

/* ─────────── Proceso propio (`--daemon`) ─────────── */

// Una sesión que no se puede cerrar: con turno (o el que viene), permiso o tareas en segundo plano.
const inUse = (s) =>
  s.busy || (s.autoTurn && Date.now() - s.autoTurn < AUTO_TURN_MS) || s.awaitingTurn || s.permissions.size > 0 || backgroundRunning(s);
// Algo que no se puede cortar: un turno en curso o un permiso esperando respuesta.
// Algo trabaja: un turno, un permiso que espera o un subagente o tarea en segundo plano. Las
// tareas cuentan aunque el turno haya terminado: retirarse o cerrarse por inactividad las mataría.
const backgroundRunning = (s) =>
  (s.bgTasks?.tasks ?? []).some((t) => !t.ambient) || [...s.tasks.values()].some((t) => t.started && t.last?.subtype !== "task_notification");
// Un agente ACP con un turno en curso también: cerrarlo lo cortaría.
const working = () =>
  opening.size > 0 || [...sessions.values()].some((s) => s.busy || s.permissions.size > 0 || backgroundRunning(s)) || [...procs.values()].some(procBusy);

let retiring = false;
let idleSince = null;

function closeAll(announce) {
  for (const s of [...sessions.values()]) {
    // `close` no avisa (borra la sesión antes de que termine su lector): se avisa aquí para que
    // la pill la deje como cerrada y la retome al escribirle, sin mostrar un error.
    if (announce) emit("closed", s.key, {});
    methods.close({ key: s.key });
  }
  // Los agentes ACP se van con este proceso (sin turno: si no, no se habría cerrado).
  for (const p of [...procs.values()]) {
    if (announce && p.alive) {
      p.announced = true;
      deliver(p.client, { event: "procExit", key: p.key, data: { code: null } });
    }
    procKill(p);
  }
}

function dropDiscovery() {
  if (!DISCOVERY) return;
  try {
    if (JSON.parse(readFileSync(DISCOVERY, "utf8")).pid === process.pid) unlinkSync(DISCOVERY);
  } catch {
    /* ya no está o es de otro proceso */
  }
}

function quit() {
  dlog(`se cierra (retiro=${retiring}, sesiones=${sessions.size})`);
  dropDiscovery();
  closeAll(true);
  setTimeout(() => process.exit(0), 300);
}

// ¿Ya cumplió un agente o sesión su plazo de inactividad? Pura, para probarla sin
// levantar el proceso: `alive` sigue en el daemon, `busy` es turno en curso (para una
// sesión de Claude, además sin permisos ni tareas en segundo plano ni espera de turno).
export function shouldReap({ alive, busy, delegated, now, lastIo, delegatedMs, idleMs }) {
  if (!alive || busy) return false;
  return now - lastIo >= (delegated ? delegatedMs : idleMs);
}

// Cierra los agentes ACP que llevan rato sin hacer nada (ver `PROC_IDLE_*`).
function reapIdleProcs(now = Date.now()) {
  for (const p of [...procs.values()]) {
    if (!shouldReap({ alive: p.alive, busy: procBusy(p), delegated: !!tags.get(p.key)?.tag?.delegation, now, lastIo: p.lastIo, delegatedMs: PROC_IDLE_DELEGATED_MS, idleMs: PROC_IDLE_MS })) continue;
    dlog(`agente ${p.key} sin actividad hace ${Math.round((now - p.lastIo) / 1000)} s: se cierra`);
    procKill(p);
  }
  // Las sesiones de Claude de una delegación, igual: ya entregaron su resultado.
  for (const s of [...sessions.values()]) {
    if (!tags.get(s.key)?.tag?.delegation) continue;
    const busy = s.busy || s.autoTurn || s.awaitingTurn || s.permissions.size > 0 || backgroundRunning(s);
    if (!shouldReap({ alive: true, busy, delegated: true, now, lastIo: s.lastIo, delegatedMs: PROC_IDLE_DELEGATED_MS, idleMs: PROC_IDLE_MS })) continue;
    dlog(`sesión ${s.key} de una delegación sin actividad hace ${Math.round((now - s.lastIo) / 1000)} s: se cierra`);
    // Se avisa antes de borrarla: la pill la deja como terminada y la retoma al escribirle.
    emit("closed", s.key, {});
    methods.close({ key: s.key });
  }
}

// Revisa cada tanto: reemplazarse si lo pidió una pill más nueva, o cerrarse si quedó solo.
function tick() {
  reapIdleProcs();
  const busy = working();
  if (retiring && !busy) {
    // Sin el archivo, la próxima petición de la pill levanta el proceso nuevo.
    dropDiscovery();
    emit("retire", null, {});
    return quit();
  }
  if (clients.size || busy) {
    idleSince = null;
    return;
  }
  idleSince ??= Date.now();
  if (Date.now() - idleSince >= IDLE_EXIT_MS) quit();
}

// Lo que esperaba en la cola de un cliente que se reconecta, sin lo que su foto ya trae:
// repetirlo duplicaba el texto en curso y ponía cada permiso en dos tarjetas. `photos` dice,
// por sesión, con qué número se armó (`seq`) y qué incluye. Todo lo demás (un `result`, lo
// posterior, lo que la foto no trae) pasa igual. Pura.
export function withoutPhotographed(queue, photos) {
  return queue.flatMap((msg) => {
    const photo = photos.get(msg.key);
    if (!photo || msg.seq > photo.seq) return [msg];
    if (msg.event === "assistant") return photo.uuids.has(msg.data?.uuid) ? [] : [msg];
    if (msg.event === "permission") return photo.permissions.has(msg.data?.requestId) ? [] : [msg];
    if (msg.event !== "stream") return [msg];
    // Los trozos anteriores ya van en la foto: en el mensaje en curso o dentro de la respuesta
    // entera. Salvo lo que no cupo del mensaje aún abierto (`open`).
    const rest = photo.open ? msg.data.filter((op) => op.msg === photo.open && !photo.ops.has(op)) : [];
    return rest.length ? [{ ...msg, data: rest }] : [];
  });
}

// Las sesiones de un cliente, con lo necesario para rearmar sus chats. `from` es el último
// número emitido al empezar; en `photos` queda lo que incluye cada una.
async function snapshot(client, from, photos) {
  const list = [...sessions.values()].filter((s) => s.client === client);
  return Promise.all(
    list.map(async (s) => {
      let messages = [];
      let title = null;
      if (s.sessionId) {
        try {
          messages = await withConfigDir(s.configDir, () => getSessionMessages(s.sessionId, { dir: s.cwd }));
        } catch (e) {
          // Sin el motivo y la carpeta, un historial vacío no dice si la sesión es nueva
          // o se buscó donde no está (un `cwd` suelto deja el chat vacío): queda en el registro.
          dlog(`foto sin mensajes de ${s.key} (${s.sessionId ?? "sin sesión"}): ${e?.message ?? e} [dir=${s.cwd}]`);
        }
        try {
          const info = await withConfigDir(s.configDir, () => getSessionInfo(s.sessionId, { dir: s.cwd }));
          title = info?.customTitle || info?.summary || null;
        } catch {
          /* sin datos */
        }
      }
      const events = [];
      for (const kind of ["meta", "init", "remote"]) if (s.sticky[kind]) events.push({ event: kind, data: s.sticky[kind] });
      // Desde aquí no hay más esperas: la foto es la sesión tal como está en este número.
      const photo = { seq, uuids: new Set(messages.map((m) => m.uuid)), permissions: new Set(), ops: new Set(), open: null };
      photos.set(s.key, photo);
      for (const [id, data] of s.permData) {
        if (!s.permissions.has(id)) continue;
        events.push({ event: "permission", data });
        photo.permissions.add(id);
      }
      // Las tareas antes que el mensaje en curso: su inicio y luego su último aviso.
      for (const task of s.tasks.values()) {
        if (task.started) events.push({ event: "system", data: task.started });
        if (task.last) events.push({ event: "system", data: task.last });
      }
      if (s.bgTasks) events.push({ event: "system", data: s.bgTasks });
      // Respuestas que terminaron mientras se leía el historial: van aquí, antes del mensaje en curso.
      for (const e of ring) {
        if (e.seq <= from || e.msg.key !== s.key || e.msg.event !== "assistant" || photo.uuids.has(e.msg.data.uuid)) continue;
        events.push({ event: "assistant", data: e.msg.data });
        photo.uuids.add(e.msg.data.uuid);
      }
      // Copia: la sesión sigue escribiendo en la suya mientras se arman las demás fotos.
      const inflight = [...s.inflight];
      if (inflight.length) events.push({ event: "stream", data: inflight });
      photo.ops = new Set(inflight);
      if (inflight.length >= INFLIGHT_MAX) photo.open = s.currentMsg;
      const tag = tags.get(s.key)?.tag ?? null;
      const item = { key: s.key, sessionId: s.sessionId, cwd: s.cwd, busy: s.busy, unseen: s.unseen, title, messages, events, tag };
      s.unseen = false;
      return item;
    }),
  );
}

// Un cliente se presentó: reemplaza a la conexión anterior con su nombre y recibe lo que se
// perdió. Mientras se arma la respuesta, lo nuevo espera en su cola para no llegar antes.
function attach(socket, hello) {
  const name = String(hello.client || "code");
  const old = clients.get(name);
  if (old && old.socket !== socket) old.socket.destroy();
  const conn = { name, socket, persist: hello.persist !== false, holding: true, queue: [] };
  dlog(`cliente ${name} conectado (since=${Number(hello.since) || 0}, sesiones=${[...sessions.values()].filter((s) => s.client === name).length})`);
  clients.set(name, conn);
  idleSince = null;
  const since = Number(hello.since) || 0;
  const first = ring.length ? ring[0].seq : seq + 1;
  const resumable = since > 0 && since >= first - 1 && since <= seq;
  const replay = resumable ? ring.filter((e) => e.seq > since && (e.client === null || e.client === name)).map((e) => e.msg) : [];
  (async () => {
    const photos = new Map();
    const list = resumable ? [] : await snapshot(name, seq, photos);
    const alive = [...sessions.values()].filter((s) => s.client === name).map((s) => s.key);
    // Los agentes ACP vivos; sus líneas solo en la foto (al reanudar llegan en lo reenviado).
    const agents = procSnapshot(name, !resumable);
    write(socket, { hello: { ok: true, version: VERSION, pid: process.pid, seq, fresh: !resumable, sessions: list, alive, procs: agents } });
    for (const m of replay) write(socket, m);
    for (const m of withoutPhotographed(conn.queue, photos)) write(socket, m);
    conn.queue = [];
    conn.holding = false;
  })();
  return conn;
}

// Escribe un archivo que trae un token, solo para el usuario. En Unix, con su modo (`mode` no
// cambia un archivo que ya estaba: por eso también `chmod`). En Windows, con una lista de
// permisos propia que no hereda la de la carpeta: se arma en un archivo aparte, todavía vacío,
// y recién entonces se escribe y toma su nombre (quien lo lee nunca lo ve a medias).
function writePrivate(file, text) {
  if (process.platform !== "win32") {
    writeFileSync(file, text, { mode: 0o600 });
    try {
      chmodSync(file, 0o600);
    } catch {
      /* un sistema de archivos sin permisos Unix */
    }
    return;
  }
  const draft = `${file}.${process.pid}.tmp`;
  try {
    writeFileSync(draft, "");
    const { USERDOMAIN, USERNAME, SystemRoot } = process.env;
    const user = USERDOMAIN && USERNAME ? `${USERDOMAIN}\\${USERNAME}` : userInfo().username;
    execFileSync(join(SystemRoot || "C:\\Windows", "System32", "icacls.exe"), [draft, "/inheritance:r", "/grant:r", `${user}:F`], {
      stdio: "ignore",
      windowsHide: true,
      timeout: 10_000,
    });
    writeFileSync(draft, text);
    renameSync(draft, file);
  } catch (e) {
    // Sin la lista propia queda con los permisos de la carpeta (el perfil del usuario).
    dlog(`no se pudo dejar ${file} solo para este usuario: ${e?.message ?? e}`);
    try {
      unlinkSync(draft);
    } catch {
      /* no llegó a crearse */
    }
    writeFileSync(file, text);
  }
}

function serve() {
  const token = randomBytes(24).toString("hex");
  const server = net.createServer((socket) => {
    socket.setNoDelay(true);
    socket.on("error", () => {});
    let conn = null;
    const lines = readline.createInterface({ input: socket });
    // Una pill que se cierra de golpe corta con ECONNRESET: no es un error del agente.
    lines.on("error", () => {});
    lines.on("line", (line) => {
      if (!line.trim()) return;
      let msg;
      try {
        msg = JSON.parse(line);
      } catch {
        return;
      }
      if (!conn) {
        // Otro proceso del agente, por una sesión: se contesta y se corta.
        if (msg.peer) {
          if (msg.peer.token !== token || msg.peer.op !== "release") return socket.destroy();
          void surrender(msg.peer).then(
            (state) => socket.end(JSON.stringify({ peer: { state } }) + "\n"),
            (e) => {
              dlog(`no se pudo entregar la sesión: ${e?.message ?? e}`);
              socket.end(JSON.stringify({ peer: { state: "busy" } }) + "\n");
            },
          );
          return;
        }
        if (msg.hello?.token !== token) return socket.destroy();
        conn = attach(socket, msg.hello);
        return;
      }
      void handle(msg, { client: conn.name }, (reply) => write(socket, reply));
    });
    socket.on("close", () => {
      if (!conn || clients.get(conn.name) !== conn) return;
      clients.delete(conn.name);
      dlog(`cliente ${conn.name} desconectado`);
      // Un cliente sin `persist` (el chat del notch) no deja sesiones colgando.
      if (!conn.persist) {
        for (const s of [...sessions.values()]) if (s.client === conn.name) methods.close({ key: s.key });
        for (const p of [...procs.values()]) if (p.client === conn.name) procKill(p);
      }
    });
  });
  server.listen(0, "127.0.0.1", () => {
    const { port } = server.address();
    // Antes de anunciarse: nadie puede pedir nada todavía.
    if (DISCOVERY) {
      owners = createOwners({
        dir: join(DISCOVERY, "..", "session-owners"),
        address: { port, token },
        writePrivate,
        timeoutMs: Number(process.env.ATIC_SIDECAR_PEER_TIMEOUT_MS) || undefined,
        log: dlog,
      });
    }
    // Trae el token: solo para el usuario.
    if (DISCOVERY) writePrivate(DISCOVERY, JSON.stringify({ port, token, pid: process.pid, version: VERSION }));
    dlog(`arrancó (versión ${VERSION}, puerto ${port})`);
  });
  // Con delegaciones que se cierran al minuto, hay que mirar seguido: cada 15 s a lo más.
  setInterval(tick, Math.min(15_000, IDLE_EXIT_MS));
  process.on("exit", () => {
    dropDiscovery();
    owners?.releaseAll();
  });
}

// Al importarse (los tests) no se arranca nada: solo al correrlo directo.
const asMain = /(^|\/)agent\.mjs$/.test(String(process.argv[1] ?? "").replace(/\\/g, "/"));

if (asMain && DAEMON) {
  serve();
} else if (asMain) {
  const rl = readline.createInterface({ input: process.stdin });
  rl.on("line", (line) => {
    if (!line.trim()) return;
    let req;
    try {
      req = JSON.parse(line);
    } catch {
      return;
    }
    void handle(req, { client: null }, out);
  });
  rl.on("close", () => {
    for (const s of sessions.values()) s.q.close();
    for (const p of procs.values()) procKill(p);
    process.exit(0);
  });
  out({ event: "ready", data: { pid: process.pid } });
}

process.on("uncaughtException", (e) => emit("fatal", null, { message: String(e?.stack ?? e) }));
process.on("unhandledRejection", (e) => emit("fatal", null, { message: String(e?.stack ?? e) }));
