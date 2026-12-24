// El modo `--daemon` del agente: archivo de descubrimiento, saludo con token, peticiones,
// números de secuencia, reemplazo de la conexión de un cliente y cierre ordenado.
// Correr con `node --test` dentro de sidecar/ (no abre conversaciones: no gasta nada).
import { test } from "node:test";
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { appendFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, statSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir, userInfo } from "node:os";
import { join } from "node:path";
import net from "node:net";
import readline from "node:readline";
import { fileURLToPath } from "node:url";
import { freshFrom, shouldReap, withoutPhotographed } from "./agent.mjs";
import { createOwners } from "./owners.mjs";

const here = fileURLToPath(new URL(".", import.meta.url));

async function startDaemon(env = {}, { dir = mkdtempSync(join(tmpdir(), "atic-daemon-")), name = "code-agent.json" } = {}) {
  const discovery = join(dir, name);
  const child = spawn(process.execPath, [join(here, "agent.mjs"), "--daemon"], {
    // El agente de mentira de estas pruebas corre con Node: se le permite por su ruta.
    env: { ...process.env, ATIC_SIDECAR_DISCOVERY: discovery, ATIC_SIDECAR_VERSION: "v-test", ATIC_SIDECAR_PROC_ALLOW: process.execPath, ...env },
    stdio: "ignore",
  });
  // Puede existir antes de que el daemon termine de escribirlo: se reintenta hasta leerlo entero.
  let found = null;
  for (let i = 0; i < 200 && !found; i++) {
    try {
      found = JSON.parse(readFileSync(discovery, "utf8"));
    } catch {
      await new Promise((r) => setTimeout(r, 50));
    }
  }
  if (!found) throw new Error("el daemon no dejó su archivo de descubrimiento");
  return { child, discovery, found };
}

function connect(found, hello) {
  return new Promise((resolve, reject) => {
    const socket = net.connect(found.port, "127.0.0.1");
    const inbox = [];
    let waiter = null;
    const lines = readline.createInterface({ input: socket });
    lines.on("error", () => {});
    lines.on("line", (line) => {
      inbox.push(JSON.parse(line));
      waiter?.();
    });
    const next = async () => {
      while (!inbox.length) await new Promise((r) => (waiter = r));
      return inbox.shift();
    };
    // Como `next`, pero se rinde pasados `ms` (`null`) sin perder lo que llegue después.
    const poll = async (ms) => {
      const end = Date.now() + ms;
      while (!inbox.length) {
        const left = end - Date.now();
        if (left <= 0) return null;
        await new Promise((r) => {
          waiter = r;
          setTimeout(r, left);
        });
      }
      return inbox.shift();
    };
    const send = (msg) => socket.write(JSON.stringify(msg) + "\n");
    socket.on("error", reject);
    socket.on("connect", () => {
      send({ hello: { token: found.token, ...hello } });
      resolve({ socket, next, poll, send });
    });
  });
}

test("el daemon saluda, responde y se reemplaza la conexión de un cliente", async () => {
  const { child, discovery, found } = await startDaemon();
  try {
    assert.equal(found.version, "v-test");
    assert.equal(found.pid, child.pid);

    const first = await connect(found, { client: "code", since: 0 });
    const hello = (await first.next()).hello;
    assert.equal(hello.ok, true);
    assert.equal(hello.fresh, true);
    assert.deepEqual(hello.sessions, []);

    first.send({ id: 1, method: "ping", params: {} });
    const pong = await first.next();
    assert.equal(pong.id, 1);
    assert.equal(pong.result.pong, true);

    // Un segundo saludo del mismo cliente deja fuera al primero.
    const closed = new Promise((r) => first.socket.on("close", r));
    const second = await connect(found, { client: "code", since: hello.seq });
    assert.equal((await second.next()).hello.ok, true);
    await closed;

    // Con un token equivocado, corta.
    const intruder = net.connect(found.port, "127.0.0.1");
    intruder.on("error", () => {});
    intruder.write(JSON.stringify({ hello: { token: "nop", client: "code" } }) + "\n");
    await new Promise((r) => intruder.on("close", r));

    second.send({ id: 2, method: "shutdown", params: {} });
    assert.equal((await second.next()).result.ok, true);
    await new Promise((r) => child.on("exit", r));
    assert.equal(existsSync(discovery), false, "al salir borra su archivo");
  } finally {
    child.kill();
  }
});

test("una pill de otra versión lo retira apenas no hay nada trabajando", async () => {
  const { child, discovery, found } = await startDaemon({ ATIC_SIDECAR_IDLE_MS: "200" });
  try {
    const pill = await connect(found, { client: "code", since: 0 });
    assert.equal((await pill.next()).hello.version, "v-test");
    pill.send({ id: 1, method: "retire", params: {} });
    assert.equal((await pill.next()).result.ok, true);
    // Avisa a sus clientes y se va; su archivo se borra antes para que la pill levante otro.
    let event;
    do event = await pill.next();
    while (event.event !== "retire");
    await new Promise((r) => child.on("exit", r));
    assert.equal(existsSync(discovery), false);
  } finally {
    child.kill();
  }
});

test("sin clientes ni trabajo, se cierra solo", async () => {
  const { child, discovery } = await startDaemon({ ATIC_SIDECAR_IDLE_MS: "300" });
  try {
    const code = await new Promise((r) => child.on("exit", r));
    assert.equal(code, 0);
    assert.equal(existsSync(discovery), false);
  } finally {
    child.kill();
  }
});

/* ─────────── Agentes ACP que corren en el daemon (relevo) ─────────── */

// Un agente de juguete: contesta cada petición con eco; `session/prompt` avisa un trozo y
// responde después; `turn/start` (Codex) responde al tiro y avisa `turn/completed` después.
const FAKE_AGENT = `
const rl = require("readline").createInterface({ input: process.stdin });
const out = (m) => process.stdout.write(JSON.stringify(m) + "\\n");
const delay = Number(process.env.FAKE_DELAY || 400);
rl.on("line", (l) => {
  const m = JSON.parse(l);
  if (m.method === "session/prompt") {
    out({ jsonrpc: "2.0", method: "session/update", params: { update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "hola" } } } });
    setTimeout(() => out({ jsonrpc: "2.0", id: m.id, result: { stopReason: "end_turn" } }), delay);
  } else if (m.method === "turn/start") {
    out({ id: m.id, result: { turn: { id: "t1" } } });
    setTimeout(() => out({ method: "turn/completed", params: { turn: { status: "completed" } } }), delay);
  } else if (m.id !== undefined) out({ jsonrpc: "2.0", id: m.id, result: { echo: m.method } });
});
`;

const spawnParams = (key, extra = {}) => ({ key, program: process.execPath, args: ["-e", FAKE_AGENT], cwd: tmpdir(), meta: { cli: "opencode" }, ...extra });

// El siguiente mensaje que cumple `pred` (los demás se descartan).
async function until(conn, pred) {
  for (;;) {
    const msg = await conn.next();
    if (pred(msg)) return msg;
  }
}

let rpc = 100;
async function call(conn, method, params) {
  const id = ++rpc;
  conn.send({ id, method, params });
  const reply = await until(conn, (m) => m.id === id);
  if (reply.error) throw new Error(reply.error);
  return reply.result;
}

const procOut = (key, pred = () => true) => (m) => m.event === "procOut" && m.key === key && pred(JSON.parse(m.data.line));

test("un agente ACP corre en el daemon: líneas de ida y vuelta, turno en curso y salida", async () => {
  const { child, found } = await startDaemon({ ATIC_SIDECAR_IDLE_MS: "200" });
  try {
    const pill = await connect(found, { client: "code", since: 0 });
    await pill.next();
    const spawned = await call(pill, "procSpawn", spawnParams("c1", { tag: { acp: "opencode", title: "Prueba" } }));
    assert.equal(spawned.ok, true);

    pill.send({ id: 1, method: "procWrite", params: { key: "c1", line: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: {} }) } });
    const echo = await until(pill, procOut("c1", (m) => m.id === 1));
    assert.equal(JSON.parse(echo.data.line).result.echo, "initialize");

    // Un `session/prompt` abre el turno: el daemon trabaja hasta la respuesta con ese id.
    await call(pill, "procWrite", { key: "c1", line: JSON.stringify({ jsonrpc: "2.0", id: 7, method: "session/prompt", params: { prompt: [] } }) });
    let [listed] = await call(pill, "procList", {});
    assert.equal(listed.busy, true);
    assert.deepEqual(listed.tag, { acp: "opencode", title: "Prueba" });
    // Con un turno en curso no se retira ni se deja cerrar.
    assert.equal((await call(pill, "retire", {})).ok, true);
    assert.equal((await call(pill, "shutdown", {})).busy, true);
    await until(pill, procOut("c1", (m) => m.id === 7));
    [listed] = await call(pill, "procList", {});
    assert.equal(listed?.busy ?? false, false);
    // Terminó el turno: ahora sí se retira, y avisa que el agente se fue con él.
    await until(pill, (m) => m.event === "procExit" && m.key === "c1");
    await new Promise((r) => child.on("exit", r));
  } finally {
    child.kill();
  }
});

test("un agente ACP inactivo se cierra solo: el de una delegación pronto, el de un chat más tarde", async () => {
  const { child, found } = await startDaemon({
    ATIC_SIDECAR_IDLE_MS: "200",
    ATIC_SIDECAR_PROC_IDLE_DELEGATED_MS: "400",
    ATIC_SIDECAR_PROC_IDLE_MS: "60000",
  });
  try {
    const pill = await connect(found, { client: "code", since: 0 });
    await pill.next();
    await call(pill, "procSpawn", spawnParams("hija", { tag: { delegation: { parent: "c1" } } }));
    await call(pill, "procSpawn", spawnParams("chat", { tag: { acp: "opencode", title: "Chat" } }));
    await until(pill, (m) => m.event === "procExit" && m.key === "hija");
    const left = await call(pill, "procList", {});
    assert.deepEqual(left.map((p) => p.key), ["chat"]);
    await call(pill, "shutdown", { force: true });
  } finally {
    child.kill();
  }
});

test("freshFrom saca lo fresco de un start, sin inventar nada", () => {
  assert.deepEqual(freshFrom({}), null);
  assert.deepEqual(freshFrom({ path: "", claude: "" }), null);
  assert.deepEqual(freshFrom({ path: 7, claude: null }), null, "lo que no es texto no vale");
  assert.deepEqual(freshFrom({ path: "/a:/b" }), { path: "/a:/b", claude: null });
  assert.deepEqual(freshFrom({ claude: "/x/claude" }), { path: null, claude: "/x/claude" });
});

test("shouldReap cierra al cumplir el plazo y respeta el turno y el tipo", () => {
  const now = 1_000_000;
  const base = { alive: true, busy: false, now, lastIo: 0, delegatedMs: 60_000, idleMs: 1_200_000 };
  // Sin vida o con turno en curso, nunca.
  assert.equal(shouldReap({ ...base, alive: false, delegated: true, lastIo: now - 600_000 }), false);
  assert.equal(shouldReap({ ...base, busy: true, delegated: true, lastIo: now - 600_000 }), false);
  // Delegada: se cierra al minuto, ni antes.
  assert.equal(shouldReap({ ...base, delegated: true, lastIo: now - 59_999 }), false);
  assert.equal(shouldReap({ ...base, delegated: true, lastIo: now - 60_000 }), true);
  // De un chat: al minuto sigue viva, a los 20 minutos se cierra.
  assert.equal(shouldReap({ ...base, delegated: false, lastIo: now - 60_000 }), false);
  assert.equal(shouldReap({ ...base, delegated: false, lastIo: now - 1_200_000 }), true);
});

test("una delegación con turno en curso no se cierra por inactividad", async () => {
  const { child, found } = await startDaemon({
    ATIC_SIDECAR_IDLE_MS: "1000",
    ATIC_SIDECAR_PROC_IDLE_DELEGATED_MS: "400",
    ATIC_SIDECAR_PROC_IDLE_MS: "60000",
    FAKE_DELAY: "3000",
  });
  try {
    const pill = await connect(found, { client: "code", since: 0 });
    await pill.next();
    await call(pill, "procSpawn", spawnParams("ocupada", { tag: { delegation: { parent: "c1" } } }));
    await call(pill, "procWrite", { key: "ocupada", line: JSON.stringify({ jsonrpc: "2.0", id: 7, method: "session/prompt", params: { prompt: [] } }) });
    let busy = false;
    for (let i = 0; i < 50 && !busy; i++) {
      await new Promise((r) => setTimeout(r, 100));
      busy = (await call(pill, "procList", {})).some((p) => p.key === "ocupada" && p.busy);
    }
    assert.equal(busy, true, "el turno figura en curso");
    // Pasa el plazo de sobra sin que se cierre.
    await new Promise((r) => setTimeout(r, 900));
    assert.ok((await call(pill, "procList", {})).some((p) => p.key === "ocupada"), "con turno en curso no se cierra");
    // Termina el turno y ahí sí se cierra sola.
    await until(pill, (m) => m.event === "procExit" && m.key === "ocupada");
    await call(pill, "shutdown", { force: true });
  } finally {
    child.kill();
  }
});

test("procKill avisa procExit y el turno de Codex dura hasta turn/completed", async () => {
  const { child, found } = await startDaemon();
  try {
    const pill = await connect(found, { client: "code", since: 0 });
    await pill.next();
    await call(pill, "procSpawn", spawnParams("cx", { meta: { cli: "codex" } }));
    await call(pill, "procWrite", { key: "cx", line: JSON.stringify({ id: 3, method: "turn/start", params: {} }) });
    await until(pill, procOut("cx", (m) => m.id === 3));
    // La respuesta a `turn/start` no cierra el turno: lo cierra el aviso.
    assert.equal((await call(pill, "procList", {}))[0].busy, true);
    await until(pill, procOut("cx", (m) => m.method === "turn/completed"));
    assert.equal((await call(pill, "procList", {}))[0].busy, false);

    await call(pill, "procKill", { key: "cx" });
    await until(pill, (m) => m.event === "procExit" && m.key === "cx");
    assert.deepEqual(await call(pill, "procList", {}), []);
    await assert.rejects(call(pill, "procWrite", { key: "cx", line: "{}" }));
    await call(pill, "shutdown", { force: true });
  } finally {
    child.kill();
  }
});

test("sin la pill, lo del agente se guarda: se reenvía al volver o llega en la foto", async () => {
  const { child, found } = await startDaemon();
  try {
    const first = await connect(found, { client: "code", since: 0 });
    const hello = (await first.next()).hello;
    await call(first, "procSpawn", spawnParams("c2", { tag: { delegation: { parent: "c1" } } }));
    await call(first, "procWrite", { key: "c2", line: JSON.stringify({ jsonrpc: "2.0", id: 9, method: "session/prompt", params: { prompt: [{ type: "text", text: "hola" }] } }) });
    const chunk = await until(first, procOut("c2", (m) => m.method === "session/update"));
    // La pill se cierra a mitad de turno; el agente sigue y termina sin ella.
    first.socket.destroy();
    await new Promise((r) => setTimeout(r, 700));

    // Una reconexión del mismo proceso recibe lo que se perdió.
    const back = await connect(found, { client: "code", since: chunk.seq });
    const resumed = (await back.next()).hello;
    assert.equal(resumed.fresh, false);
    assert.equal(resumed.procs[0].key, "c2");
    assert.equal(resumed.procs[0].lines, undefined, "al reanudar no hace falta la foto");
    const missed = await until(back, procOut("c2"));
    assert.equal(JSON.parse(missed.data.line).result.stopReason, "end_turn");
    back.socket.destroy();
    await new Promise((r) => setTimeout(r, 100));

    // Una pill nueva (sin `since`) recibe la foto: el tag y las líneas de ida y vuelta.
    const fresh = await connect(found, { client: "code", since: 0 });
    const snap = (await fresh.next()).hello;
    assert.equal(snap.fresh, true);
    const [agent] = snap.procs;
    assert.deepEqual(agent.tag, { delegation: { parent: "c1" } });
    assert.deepEqual(agent.meta, { cli: "opencode" });
    assert.equal(agent.busy, false);
    assert.deepEqual(agent.lines.map((l) => [l.d, JSON.parse(l.line).id ?? JSON.parse(l.line).method]), [
      ["in", 9],
      ["out", "session/update"],
      ["out", 9],
    ]);
    // Otro cliente no ve los agentes de «code».
    const notch = await connect(found, { client: "notch", since: 0 });
    assert.deepEqual((await notch.next()).hello.procs, []);
    void hello;
    await call(fresh, "shutdown", { force: true });
  } finally {
    child.kill();
  }
});

test("procSpawn solo lanza los agentes de Atic Code y el archivo de descubrimiento es del usuario", async () => {
  // Sin el permiso de las pruebas: Node (con que se corre el agente de mentira) tampoco pasa.
  const { child, discovery, found } = await startDaemon({ ATIC_SIDECAR_PROC_ALLOW: "" });
  try {
    // El archivo trae el token y solo lo lee el usuario: en Unix por su modo; en Windows, con una
    // lista de permisos de una sola entrada (la suya) que no hereda nada de la carpeta.
    if (process.platform !== "win32") assert.equal(statSync(discovery).mode & 0o777, 0o600);
    else {
      const entries = execFileSync("icacls", [discovery], { encoding: "utf8" }).split(/\r?\n/).filter((line) => line.includes(":("));
      assert.equal(entries.length, 1, `una sola entrada: ${entries.join(" | ")}`);
      assert.match(entries[0], /:\(F\)\s*$/);
      assert.doesNotMatch(entries[0], /\(I\)/);
      assert.match(entries[0].toLowerCase(), new RegExp(`\\\\${userInfo().username.toLowerCase()}:\\(f\\)`));
    }
    const pill = await connect(found, { client: "code", since: 0 });
    await pill.next();
    const refused = /solo lanza los agentes/;
    await assert.rejects(call(pill, "procSpawn", spawnParams("x1")), refused);
    await assert.rejects(call(pill, "procSpawn", { key: "x2", program: "cmd.exe", args: ["/C", "calc.exe"] }), refused);
    await assert.rejects(call(pill, "procSpawn", { key: "x3", program: "powershell", args: ["-Command", "codex app-server"] }), refused);
    // El nombre de un agente con otros argumentos, o tras un `cmd /C` con más de una orden, no pasa.
    await assert.rejects(call(pill, "procSpawn", { key: "x4", program: "codex", args: ["exec", "rm -rf ."] }), refused);
    await assert.rejects(call(pill, "procSpawn", { key: "x5", program: "cmd.exe", args: ["/C", "C:\\x\\opencode.cmd & calc.exe", "acp"] }), refused);
    await assert.rejects(call(pill, "procSpawn", { key: "x6", program: "cmd.exe", args: ["/C", "C:\\a&calc&\\opencode.cmd", "acp"] }), refused);
    assert.deepEqual(await call(pill, "procList", {}), []);
    // Un agente de verdad sí pasa el filtro: aquí no existe, y lo que falla es lanzarlo.
    const missing = join(tmpdir(), "atic-no-existe", process.platform === "win32" ? "codex.exe" : "codex");
    const launched = await call(pill, "procSpawn", { key: "x7", program: missing, args: ["app-server"] }).then(
      () => null,
      (error) => error,
    );
    assert.ok(launched === null || !refused.test(String(launched.message ?? launched)), "codex app-server pasa el filtro");
    await call(pill, "shutdown", { force: true });
  } finally {
    child.kill();
  }
});

/* ─────────── Conversaciones de Claude con un Claude Code de mentira ─────────── */

// Habla el protocolo del SDK lo justo: responde las peticiones de control y, por cada mensaje,
// abre un turno (`init`, el eco, una respuesta y `result`) y lo anota en el archivo de la sesión
// como Claude Code. Lo que llega con un turno en curso queda en su cola: al terminar el turno lo
// anota en el archivo al tiro (con su compañero `isMeta`) y abre el siguiente turno después de
// `FAKE_GAP_MS`, como los hooks y la API. El eco de un mensaje de la cola lleva otro uuid que el
// del archivo (el del adjunto `queued_command`), como en Claude Code. Un `interrupt` corta el turno
// en curso y deja la cola. Con `FAKE_START_MS` lee los mensajes tarde, como una sesión que abre.
const FAKE_CLAUDE = `
import readline from "node:readline";
import { appendFileSync, mkdirSync } from "node:fs";
import { join } from "node:path";
import { randomUUID } from "node:crypto";
const SID = "0f0f0f0f-1111-4222-8333-444444444444";
const out = (m) => process.stdout.write(JSON.stringify(m) + "\\n");
mkdirSync(process.env.FAKE_PROJECT_DIR, { recursive: true });
const file = join(process.env.FAKE_PROJECT_DIR, SID + ".jsonl");
const log = (e) => appendFileSync(file, JSON.stringify({ ...e, sessionId: SID, timestamp: new Date().toISOString() }) + "\\n");
const TURN_MS = Number(process.env.FAKE_TURN_MS || 500);
const GAP_MS = Number(process.env.FAKE_GAP_MS || 1500);
let running = false;
let timer = null;
let last = null;
let noticed = false;
const queue = [];
const write = (message) => {
  const uuid = randomUUID();
  log({ type: "user", uuid, parentUuid: last, message });
  log({ type: "user", uuid: randomUUID(), parentUuid: uuid, isMeta: true, message: { role: "user", content: [{ type: "text", text: "[meta]" }] } });
  last = uuid;
  return uuid;
};
function turn(prompts) {
  running = true;
  out({ type: "system", subtype: "init", session_id: SID, model: "fake", tools: [], mcp_servers: [], slash_commands: [], permissionMode: "default", cwd: process.cwd() });
  for (const p of prompts) out({ type: "user", uuid: p.echo ?? write(p.message), session_id: SID, parent_tool_use_id: null, isReplay: true, message: p.message });
  timer = setTimeout(() => {
    const uuid = randomUUID();
    const message = { id: "m-" + uuid, model: "fake", role: "assistant", content: [{ type: "text", text: "ok" }] };
    log({ type: "assistant", uuid, parentUuid: last, message });
    last = uuid;
    out({ type: "assistant", uuid, session_id: SID, parent_tool_use_id: null, message });
    // Con FAKE_NOTICE, una tarea en segundo plano termina justo antes del resultado del primer turno
    // y Claude Code abre otro solo para contarlo.
    const notice = process.env.FAKE_NOTICE && !noticed;
    noticed = true;
    if (notice) out({ type: "system", subtype: "task_notification", session_id: SID, task_id: "t1", status: "completed" });
    out({ type: "result", subtype: "success", is_error: false, session_id: SID, duration_ms: TURN_MS, num_turns: 1, result: "ok" });
    if (notice) setTimeout(() => turn([]), GAP_MS);
    finish();
  }, TURN_MS);
}
function finish() {
  running = false;
  if (!queue.length) return;
  const next = queue.splice(0);
  for (const p of next) {
    log({ type: "queue-operation", operation: "dequeue" });
    write(p.message);
    p.echo = randomUUID();
  }
  running = true;
  setTimeout(() => turn(next), GAP_MS);
}
function take(m) {
  if (running) {
    log({ type: "queue-operation", operation: "enqueue" });
    // Con FAKE_DROP_QUEUE, lo de la cola se pierde sin eco ni turno.
    if (!process.env.FAKE_DROP_QUEUE) queue.push({ message: m.message });
  } else turn([{ message: m.message }]);
}
readline.createInterface({ input: process.stdin }).on("line", (line) => {
  const m = JSON.parse(line);
  if (m.type === "control_request") {
    out({ type: "control_response", response: { subtype: "success", request_id: m.request_id, response: {} } });
    if (m.request.subtype === "interrupt" && running && timer) {
      clearTimeout(timer);
      timer = null;
      out({ type: "result", subtype: "error_during_execution", is_error: false, session_id: SID, duration_ms: 1, num_turns: 1, errors: [] });
      finish();
    }
    return;
  }
  if (m.type !== "user") return;
  if (process.env.FAKE_START_MS) setTimeout(() => take(m), Number(process.env.FAKE_START_MS));
  else take(m);
}).on("close", () => process.exit(0));
`;

// Un daemon que usa el Claude Code de mentira, con su carpeta de proyectos aparte.
// Con `shared` (otro ya levantado), un segundo daemon en sus mismas carpetas: la pill de desarrollo.
async function startWithFakeClaude(env = {}, shared = null) {
  const dir = shared?.dir ?? mkdtempSync(join(tmpdir(), "atic-claude-"));
  const fake = join(dir, "fake-claude.mjs");
  writeFileSync(fake, FAKE_CLAUDE);
  const config = join(dir, "config");
  const cwd = join(dir, "proyecto");
  mkdirSync(cwd, { recursive: true });
  const projectDir = join(config, "projects", cwd.replace(/[^a-zA-Z0-9]/g, "-"));
  const name = shared ? "code-agent-dev.json" : "code-agent.json";
  const daemon = await startDaemon({ ATIC_CLAUDE_PATH: fake, CLAUDE_CONFIG_DIR: config, FAKE_PROJECT_DIR: projectDir, ...env }, { dir, name });
  return { ...daemon, dir, cwd, transcript: join(projectDir, "0f0f0f0f-1111-4222-8333-444444444444.jsonl") };
}

// Los eventos de la sesión `key` que llegan en `ms` (o hasta el primero que cumple `pred`).
async function collect(conn, key, ms, pred = () => false) {
  const seen = [];
  const end = Date.now() + ms;
  for (;;) {
    const msg = await conn.poll(end - Date.now());
    if (!msg) return seen;
    if (msg.key !== key) continue;
    seen.push(msg);
    if (pred(msg)) return seen;
  }
}

const isResult = (m) => m.event === "result";
const external = (events) => events.filter((m) => m.event === "external");

test("un mensaje dirigido que queda para el turno siguiente no deja la sesión libre ni parece un cambio de fuera", async () => {
  const { child, found, cwd } = await startWithFakeClaude();
  try {
    const pill = await connect(found, { client: "code", since: 0 });
    await pill.next();
    await call(pill, "start", { key: "k1", cwd });
    // Un primer turno deja el archivo vigilado, como en una conversación que ya venía.
    await call(pill, "send", { key: "k1", text: "cero" });
    await collect(pill, "k1", 5000, isResult);
    // Sin nada en la cola, el resultado deja la sesión libre.
    assert.deepEqual((await collect(pill, "k1", 1200)).filter((m) => m.event === "turn" || m.event === "external"), []);

    await call(pill, "send", { key: "k1", text: "uno" });
    await collect(pill, "k1", 5000, (m) => m.event === "user" && m.data.isReplay);
    // Dirigido: entra con el turno en curso y Claude Code lo deja en su cola.
    await call(pill, "send", { key: "k1", text: "dos" });
    let events = await collect(pill, "k1", 5000, isResult);
    assert.ok(events.some(isResult), "terminó el primer turno");
    // Entre ese resultado y el turno siguiente, el archivo ya tiene el mensaje (y su `isMeta`).
    events = await collect(pill, "k1", 1000);
    assert.deepEqual(external(events), [], "lo que escribe la propia sesión no es un cambio de fuera");
    assert.ok(events.some((m) => m.event === "turn" && m.data.queued === true), "avisa que sigue trabajando");
    // Con el mensaje en la cola, el proceso no se deja cerrar ni retirar.
    const refused = await call(pill, "shutdown", {});
    assert.equal(refused.busy, true);
    events = [...events, ...(await collect(pill, "k1", 6000, isResult))];
    assert.ok(events.some((m) => m.event === "user" && m.data.isReplay), "el mensaje de la cola abrió su turno");
    assert.ok(events.some(isResult), "y terminó");
    events = await collect(pill, "k1", 1500);
    assert.deepEqual(external(events), []);
    await call(pill, "shutdown", { force: true });
  } finally {
    child.kill();
  }
});

test("cerrar por inactividad no corta el turno que abre una tarea en segundo plano", async () => {
  const { child, found, cwd } = await startWithFakeClaude({ FAKE_NOTICE: "1" });
  try {
    const pill = await connect(found, { client: "code", since: 0 });
    await pill.next();
    await call(pill, "start", { key: "k9", cwd });
    await call(pill, "send", { key: "k9", text: "uno" });
    await collect(pill, "k9", 5000, isResult);
    // Entre el resultado y el turno siguiente la sesión parece libre.
    assert.equal((await call(pill, "close", { key: "k9", idle: true })).busy, true);
    const events = await collect(pill, "k9", 6000, isResult);
    assert.ok(events.some((m) => m.event === "turn" && m.data.auto === true), "avisa que Claude Code abrió un turno solo");
    assert.ok(events.some(isResult), "y el turno terminó");
    assert.equal((await call(pill, "close", { key: "k9", idle: true })).ok, true, "libre de verdad: se cierra");
    assert.deepEqual(await collect(pill, "k9", 1000), [], "y no llega nada más de ella");
    await call(pill, "shutdown", { force: true });
  } finally {
    child.kill();
  }
});

test("si el mensaje en cola no abre un turno, la sesión queda libre pasado el plazo", async () => {
  const { child, found, cwd } = await startWithFakeClaude({ FAKE_DROP_QUEUE: "1", ATIC_SIDECAR_QUEUED_TURN_MS: "800" });
  try {
    const pill = await connect(found, { client: "code", since: 0 });
    await pill.next();
    await call(pill, "start", { key: "k3", cwd });
    await call(pill, "send", { key: "k3", text: "uno" });
    await collect(pill, "k3", 5000, (m) => m.event === "user" && m.data.isReplay);
    await call(pill, "send", { key: "k3", text: "dos" });
    await collect(pill, "k3", 5000, isResult);
    const events = await collect(pill, "k3", 3000, (m) => m.event === "turn" && m.data.queued === false);
    assert.deepEqual(
      events.filter((m) => m.event === "turn").map((m) => m.data.queued),
      [true, false],
    );
    assert.equal((await call(pill, "shutdown", {})).ok, true, "ya no trabaja: se deja cerrar");
    await new Promise((r) => child.on("exit", r));
  } finally {
    child.kill();
  }
});

test("un cambio de fuera se avisa con la sesión libre; los mensajes isMeta y sintéticos no cuentan", async () => {
  const { child, found, cwd, transcript } = await startWithFakeClaude();
  try {
    const pill = await connect(found, { client: "code", since: 0 });
    await pill.next();
    await call(pill, "start", { key: "k2", cwd });
    await call(pill, "send", { key: "k2", text: "hola" });
    await collect(pill, "k2", 5000, isResult);
    await collect(pill, "k2", 1200);
    const line = (entry) => appendFileSync(transcript, JSON.stringify({ sessionId: "s", timestamp: new Date().toISOString(), parentUuid: null, ...entry }) + "\n");
    // Lo que agrega Claude Code solo (el relleno al retomar, un `isMeta`) no es otra conversación.
    line({ type: "user", uuid: "meta-1", isMeta: true, message: { role: "user", content: "[meta]" } });
    line({ type: "assistant", uuid: "synthetic-1", message: { model: "<synthetic>", role: "assistant", content: [{ type: "text", text: "No response requested." }] } });
    assert.deepEqual(external(await collect(pill, "k2", 1500)), []);
    // Un mensaje escrito desde otro cliente sí.
    line({ type: "user", uuid: "foreign-1", message: { role: "user", content: "desde la terminal" } });
    const events = await collect(pill, "k2", 3000, (m) => m.event === "external");
    assert.equal(external(events).length, 1);
    await call(pill, "shutdown", { force: true });
  } finally {
    child.kill();
  }
});

test("una sesión de Claude tiene un solo proceso: retomarla con otra clave no abre un segundo", async () => {
  const { child, found, cwd } = await startWithFakeClaude({ FAKE_TURN_MS: "2500" });
  const sid = "0f0f0f0f-1111-4222-8333-444444444444";
  try {
    const pill = await connect(found, { client: "code", since: 0 });
    await pill.next();
    await call(pill, "start", { key: "vieja", cwd });
    await call(pill, "send", { key: "vieja", text: "uno" });
    await collect(pill, "vieja", 5000, (m) => m.event === "user" && m.data.isReplay);
    // Como tras reiniciar la pill: la sesión sigue en su turno con la clave de la pill anterior y
    // un mensaje la retoma con una clave nueva. Un segundo proceso partiría el archivo en dos.
    await assert.rejects(call(pill, "start", { key: "nueva", cwd, resume: sid }), /sigue trabajando/);
    await assert.rejects(call(pill, "send", { key: "nueva", text: "dos" }), /No hay una sesión activa/);
    const events = await collect(pill, "vieja", 6000, isResult);
    assert.ok(events.some(isResult), "el turno en curso no se cortó");
    // Libre, sí se retoma con la clave nueva: la vieja se cierra y su cliente lo sabe.
    pill.send({ id: 9001, method: "start", params: { key: "nueva", cwd, resume: sid } });
    const seen = [];
    for (;;) {
      const msg = await pill.next();
      seen.push(msg);
      if (msg.id === 9001) break;
    }
    assert.equal(seen.at(-1).error, undefined);
    assert.ok(seen.some((m) => m.event === "closed" && m.key === "vieja"), "la vieja avisa que se cerró");
    await assert.rejects(call(pill, "send", { key: "vieja", text: "tres" }), /No hay una sesión activa/);
    await call(pill, "send", { key: "nueva", text: "tres" });
    assert.ok((await collect(pill, "nueva", 6000, isResult)).some(isResult));
    // Una rama del Rewind sale de la misma sesión, pero es otra: no cierra nada.
    await call(pill, "start", { key: "rama", cwd, resume: sid, resumeSessionAt: "x", forkSession: true });
    await call(pill, "send", { key: "nueva", text: "cuatro" });
    assert.ok((await collect(pill, "nueva", 6000, isResult)).some(isResult), "la nueva sigue abierta");
    await call(pill, "shutdown", { force: true });
  } finally {
    child.kill();
  }
});

test("una sesión de Claude delegada e inactiva se cierra y avisa", async () => {
  const { child, found, cwd } = await startWithFakeClaude({
    ATIC_SIDECAR_IDLE_MS: "300",
    ATIC_SIDECAR_PROC_IDLE_DELEGATED_MS: "400",
  });
  try {
    const pill = await connect(found, { client: "code", since: 0 });
    await pill.next();
    await call(pill, "start", { key: "k9", cwd });
    await call(pill, "send", { key: "k9", text: "hola" });
    await collect(pill, "k9", 5000, isResult);
    await call(pill, "setTag", { key: "k9", tag: { delegation: { parent: "c1", root: "c1", depth: 1, backend: "claude" } } });
    // Al pasar el plazo se cierra sola y la pill lo sabe: queda terminada, lista para retomarse.
    await until(pill, (m) => m.event === "closed" && m.key === "k9");
    await call(pill, "shutdown", { force: true });
  } finally {
    child.kill();
  }
});

const interrupt = (conn, key) => conn.send({ id: 7000, method: "interrupt", params: { key } });
const stopped = (events) => events.filter(isResult).map((m) => !!m.data.stopped);

test("Detener corta también el mensaje que quedó en la cola de Claude Code, y no el siguiente", async () => {
  const { child, found, cwd } = await startWithFakeClaude({ FAKE_TURN_MS: "1500", FAKE_GAP_MS: "200" });
  try {
    const pill = await connect(found, { client: "code", since: 0 });
    await pill.next();
    await call(pill, "start", { key: "s1", cwd });
    await call(pill, "send", { key: "s1", text: "uno" });
    await collect(pill, "s1", 5000, (m) => m.event === "user" && m.data.isReplay);
    await call(pill, "send", { key: "s1", text: "dos" });
    interrupt(pill, "s1");
    let results = 0;
    const events = await collect(pill, "s1", 6000, (m) => isResult(m) && ++results === 2);
    assert.deepEqual(stopped(events), [false, true], "el turno de «dos» se cortó antes de responder");
    assert.equal(events.filter((m) => m.event === "assistant").length, 0);
    await call(pill, "send", { key: "s1", text: "tres" });
    const next = await collect(pill, "s1", 6000, isResult);
    assert.deepEqual(stopped(next), [false]);
    assert.ok(next.some((m) => m.event === "assistant"), "lo mandado después sí corre");
    await call(pill, "shutdown", { force: true });
  } finally {
    child.kill();
  }
});

test("Detener mientras la sesión abre no deja correr el mensaje", async () => {
  const { child, found, cwd } = await startWithFakeClaude({ FAKE_START_MS: "700", FAKE_TURN_MS: "1500" });
  try {
    const pill = await connect(found, { client: "code", since: 0 });
    await pill.next();
    await call(pill, "start", { key: "s2", cwd });
    await call(pill, "send", { key: "s2", text: "borra todo" });
    // Llega antes de que el proceso lea el mensaje: su interrupt no tiene qué cortar.
    interrupt(pill, "s2");
    const events = await collect(pill, "s2", 6000, isResult);
    assert.deepEqual(stopped(events), [true]);
    assert.equal(events.filter((m) => m.event === "assistant").length, 0);
    await call(pill, "shutdown", { force: true });
  } finally {
    child.kill();
  }
});

test("la foto de una sesión lee el historial de la carpeta de su cuenta", async () => {
  // El daemon arranca con una carpeta y el chat usa la de otra cuenta.
  const { child, found, dir } = await startWithFakeClaude();
  const cwd = join(realpathSync(dir), "proyecto");
  const account = join(dir, "cuenta");
  const env = { CLAUDE_CONFIG_DIR: account, FAKE_PROJECT_DIR: join(account, "projects", cwd.replace(/[^a-zA-Z0-9]/g, "-")) };
  try {
    const pill = await connect(found, { client: "code", since: 0 });
    await pill.next();
    await call(pill, "start", { key: "a1", cwd, env });
    await call(pill, "send", { key: "a1", text: "hola" });
    await collect(pill, "a1", 5000, isResult);
    const again = await connect(found, { client: "code", since: 0 });
    const [session] = (await again.next()).hello.sessions;
    assert.deepEqual(session.messages.map((m) => m.type), ["user", "assistant"]);
    await call(again, "shutdown", { force: true });
  } finally {
    child.kill();
  }
});

test("al reconectar, de la cola sale solo lo que la foto ya trae", () => {
  const delta = (msg, text) => ({ op: "delta", msg, index: 0, text });
  const photographed = delta("m1", "Ho");
  const beyond = delta("m2", "no cupo");
  const event = (seq, name, data, key = "k") => ({ seq, key, event: name, data });
  const photo = { seq: 10, uuids: new Set(["a1"]), permissions: new Set(["p1"]), ops: new Set([photographed]), open: null };
  const queue = [
    event(1, "stream", [photographed]),
    event(2, "assistant", { uuid: "a1" }),
    event(3, "assistant", { uuid: "sin-foto" }),
    event(4, "permission", { requestId: "p1" }),
    event(5, "permission", { requestId: "p2" }),
    event(6, "result", {}),
    event(7, "stream", [photographed], "otra"),
    event(11, "stream", [delta("m1", "la")]),
    event(12, "assistant", { uuid: "a1" }),
  ];
  const left = withoutPhotographed(queue, new Map([["k", photo]]));
  assert.deepEqual(left.map((m) => m.seq), [3, 5, 6, 7, 11, 12]);
  // Con la foto llena, lo que no cupo del mensaje abierto pasa.
  const full = { ...photo, open: "m2" };
  const [rest] = withoutPhotographed([event(8, "stream", [photographed, beyond])], new Map([["k", full]]));
  assert.deepEqual(rest.data, [beyond]);
});

/* ─────────── Un solo dueño entre dos procesos (`owners.mjs`) ─────────── */

const SID = "0f0f0f0f-1111-4222-8333-444444444444";

// La respuesta entera (con `code`), sin lanzar.
function request(conn, method, params) {
  const id = ++rpc;
  conn.send({ id, method, params });
  return id;
}
const replyTo = (conn, id) => until(conn, (m) => m.id === id);
const ask = async (conn, method, params) => replyTo(conn, request(conn, method, params));
const event = (name, key) => (m) => m.event === name && m.key === key;

// La pill instalada y la de desarrollo, cada una con su daemon sobre los mismos datos.
async function twoPills(env = {}) {
  const installed = await startWithFakeClaude(env);
  const dev = await startWithFakeClaude(env, installed);
  const [a, b] = await Promise.all([installed, dev].map(async (d) => {
    const conn = await connect(d.found, { client: "code", since: 0 });
    await conn.next();
    return conn;
  }));
  const marker = join(installed.dir, "session-owners", `${SID}.json`);
  const stop = () => {
    installed.child.kill();
    dev.child.kill();
  };
  return { installed, dev, a, b, cwd: installed.cwd, marker, stop };
}

const owner = (marker) => JSON.parse(readFileSync(marker, "utf8")).pid;

test("una sesión libre pasa al otro proceso sin preguntar, y al cerrarla se suelta", async () => {
  const { installed, dev, a, b, cwd, marker, stop } = await twoPills();
  try {
    await call(a, "start", { key: "a1", cwd, resume: SID });
    assert.equal(owner(marker), installed.child.pid);
    if (process.platform !== "win32") assert.equal(statSync(marker).mode & 0o777, 0o600, "trae el token");

    const id = request(b, "start", { key: "b1", cwd, resume: SID });
    const closed = await until(a, event("closed", "a1"));
    assert.deepEqual(closed.data, { elsewhere: true });
    assert.equal((await replyTo(b, id)).error, undefined);
    assert.equal(owner(marker), dev.child.pid);

    // Lo que la primera le mande a la que entregó dice por qué.
    const late = await ask(a, "send", { key: "a1", text: "hola" });
    assert.equal(late.code, "session_elsewhere");

    await call(b, "close", { key: "b1" });
    assert.equal(existsSync(marker), false);
  } finally {
    stop();
  }
});

test("trabajando no se le corta: falla con su código, y solo «takeOver» la trae", async () => {
  const { dev, a, b, cwd, marker, stop } = await twoPills({ FAKE_TURN_MS: "2500" });
  try {
    await call(a, "start", { key: "a1", cwd, resume: SID });
    await call(a, "send", { key: "a1", text: "trabaja" });

    // Como la pill: `start` y el mensaje, uno tras otro sin esperar.
    const starting = request(b, "start", { key: "b1", cwd, resume: SID });
    const sending = request(b, "send", { key: "b1", text: "yo también" });
    const [started, sent] = [await replyTo(b, starting), await replyTo(b, sending)];
    assert.equal(started.code, "session_elsewhere");
    assert.equal(sent.code, "session_elsewhere");

    // Una bifurcación es otra conversación: no choca.
    assert.equal((await ask(b, "start", { key: "rama", cwd, resume: SID, forkSession: true })).error, undefined);

    // El turno de allá termina bien, sin que nadie lo cortara.
    const seen = await collect(a, "a1", 6000, (m) => m.event === "result");
    assert.equal(seen.at(-1)?.data.subtype, "success");
    assert.equal(seen.some((m) => m.event === "closed"), false);

    await call(a, "send", { key: "a1", text: "otra vez" });
    const id = request(b, "start", { key: "b1", cwd, resume: SID, takeOver: true });
    const closed = await until(a, event("closed", "a1"));
    assert.deepEqual(closed.data, { takenOver: true });
    assert.equal((await replyTo(b, id)).error, undefined);
    assert.equal(owner(marker), dev.child.pid);
    assert.equal((await ask(b, "send", { key: "b1", text: "ahora sí" })).error, undefined);
  } finally {
    stop();
  }
});

test("un subagente delegado que sigue en su turno cuenta como trabajo", async () => {
  const { a, b, cwd, stop } = await twoPills({ FAKE_DELAY: "20000" });
  try {
    await call(a, "start", { key: "a1", cwd, resume: SID });
    await call(a, "procSpawn", spawnParams("hijo", { tag: { delegation: { parent: "a1" } } }));
    await call(a, "procWrite", { key: "hijo", line: JSON.stringify({ jsonrpc: "2.0", id: 7, method: "session/prompt", params: { prompt: [] } }) });
    assert.equal((await ask(b, "start", { key: "b1", cwd, resume: SID })).code, "session_elsewhere");
    await call(a, "procKill", { key: "hijo" });
    assert.equal((await ask(b, "start", { key: "b1", cwd, resume: SID })).error, undefined);
  } finally {
    stop();
  }
});

test("dos procesos a la vez por la misma sesión: solo uno corre el turno", async () => {
  const { a, b, cwd, marker, installed, dev, stop } = await twoPills({ FAKE_TURN_MS: "1500" });
  try {
    for (let round = 0; round < 3; round++) {
      const tries = [
        [a, `a${round}`, installed],
        [b, `b${round}`, dev],
      ].map(([conn, key, daemon]) => ({
        conn,
        key,
        daemon,
        start: request(conn, "start", { key, cwd, resume: SID }),
        send: request(conn, "send", { key, text: "a la vez" }),
      }));
      for (const t of tries) {
        // Las respuestas llegan en orden; los eventos, entremedio.
        await replyTo(t.conn, t.start);
        t.sent = await replyTo(t.conn, t.send);
      }
      const winners = tries.filter((t) => !t.sent.error);
      assert.equal(winners.length, 1, tries.map((t) => t.sent.error ?? "ok").join(" / "));
      assert.equal(tries.find((t) => t.sent.error).sent.code, "session_elsewhere");
      assert.equal(owner(marker), winners[0].daemon.child.pid);
      await until(winners[0].conn, event("result", winners[0].key));
      for (const t of tries) await call(t.conn, "close", { key: t.key });
    }
  } finally {
    stop();
  }
});

test("la marca de un proceso muerto o de un pid reutilizado no bloquea; una que no contesta, solo sin «takeOver»", async () => {
  const { installed, dev, a, cwd, marker, stop } = await twoPills({ ATIC_SIDECAR_PEER_TIMEOUT_MS: "300" });
  const mute = net.createServer(() => {});
  await new Promise((r) => mute.listen(0, "127.0.0.1", r));
  try {
    mkdirSync(join(installed.dir, "session-owners"), { recursive: true });
    const leave = (mark) => writeFileSync(marker, JSON.stringify({ id: "otro", sessionId: SID, token: "nop", ...mark }));
    const gone = spawn(process.execPath, ["-e", ""]);
    await new Promise((r) => gone.on("exit", r));
    const takes = async (key, extra = {}) => {
      const reply = await ask(a, "start", { key, cwd, resume: SID, ...extra });
      if (!reply.error) {
        assert.equal(owner(marker), installed.child.pid);
        await call(a, "close", { key });
      }
      return reply;
    };

    leave({ pid: gone.pid, port: mute.address().port });
    assert.equal((await takes("muerto")).error, undefined);
    // El pid es de otro programa vivo y en el puerto no hay nadie…
    leave({ pid: process.pid, port: 1 });
    assert.equal((await takes("sin-puerto")).error, undefined);
    // …o hay otro agente, que no reconoce el token.
    leave({ pid: process.pid, port: dev.found.port });
    assert.equal((await takes("otro-agente")).error, undefined);

    leave({ pid: process.pid, port: mute.address().port });
    assert.equal((await takes("mudo")).code, "session_elsewhere");
    assert.equal((await takes("a-la-fuerza", { takeOver: true })).error, undefined);
  } finally {
    mute.close();
    stop();
  }
});

test("al salir el proceso suelta sus marcas, y si lo matan el otro la toma igual", async () => {
  const { installed, dev, a, b, cwd, marker, stop } = await twoPills();
  try {
    await call(a, "start", { key: "a1", cwd, resume: SID });
    const gone = new Promise((r) => installed.child.on("exit", r));
    installed.child.kill("SIGKILL");
    await gone;
    assert.equal(existsSync(marker), true);
    await call(b, "start", { key: "b1", cwd, resume: SID });
    assert.equal(owner(marker), dev.child.pid);

    const quit = new Promise((r) => dev.child.on("exit", r));
    await call(b, "shutdown", { force: true });
    await quit;
    assert.equal(existsSync(marker), false);
  } finally {
    stop();
  }
});

// Seis procesos de verdad toman la misma sesión en el mismo instante. Cada uno atiende como
// dueño ocupado: gana el que primero deja su marca.
const CONTENDER = `
const [, url, dir, at] = process.argv;
const { createOwners } = await import(url);
const net = await import("node:net");
const { writeFileSync } = await import("node:fs");
const server = net.createServer((s) => s.once("data", () => s.end(JSON.stringify({ peer: { state: "busy" } }) + "\\n")));
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const owners = createOwners({ dir, address: { port: server.address().port, token: "t" }, writePrivate: (f, text) => writeFileSync(f, text, { mode: 0o600 }) });
await new Promise((r) => setTimeout(r, Number(at) - Date.now()));
console.log(await owners.claim("sesion"));
process.stdin.on("data", () => {});
process.stdin.on("end", () => process.exit(0));
`;

test("la marca es atómica: entre varios procesos gana uno solo", async () => {
  const url = new URL("./owners.mjs", import.meta.url).href;
  for (let round = 0; round < 3; round++) {
    const dir = join(mkdtempSync(join(tmpdir(), "atic-owners-")), "session-owners");
    const at = String(Date.now() + 700);
    const contenders = Array.from({ length: 6 }, () =>
      spawn(process.execPath, ["--input-type=module", "-e", CONTENDER, url, dir, at], { stdio: ["pipe", "pipe", "inherit"] }),
    );
    try {
      const results = await Promise.all(contenders.map((c) => new Promise((r) => c.stdout.once("data", (d) => r(String(d).trim())))));
      assert.equal(results.filter((r) => r === "true").length, 1, results.join(" "));
    } finally {
      for (const c of contenders) c.stdin.end();
    }
  }
});

// El registro es una protección: si falla, se conversa igual.

test("sin poder crear la carpeta de marcas la sesión abre igual y avisa su id", async () => {
  const { child, found, cwd, dir } = await startWithFakeClaude();
  try {
    writeFileSync(join(dir, "session-owners"), "no es una carpeta");
    const pill = await connect(found, { client: "code", since: 0 });
    await pill.next();
    await call(pill, "start", { key: "nueva", cwd });
    await call(pill, "send", { key: "nueva", text: "hola" });
    assert.equal((await until(pill, event("session", "nueva"))).data.sessionId, SID);
    await until(pill, event("result", "nueva"));
    await call(pill, "close", { key: "nueva" });

    await call(pill, "start", { key: "retomada", cwd, resume: SID });
    await call(pill, "send", { key: "retomada", text: "sigue" });
    await until(pill, event("result", "retomada"));
  } finally {
    child.kill();
  }
});

test("un candado que un proceso vivo no suelta no congela más que el plazo", async () => {
  const { child, found, cwd, dir } = await startWithFakeClaude();
  try {
    mkdirSync(join(dir, "session-owners"));
    writeFileSync(join(dir, "session-owners", `${SID}.lock`), String(process.pid));
    const pill = await connect(found, { client: "code", since: 0 });
    await pill.next();
    const before = Date.now();
    await call(pill, "start", { key: "k1", cwd, resume: SID });
    const waited = Date.now() - before;
    assert.ok(waited >= 1500 && waited < 8000, `esperó ${waited} ms`);
    assert.equal(existsSync(join(dir, "session-owners", `${SID}.json`)), false, "siguió sin marca");
    await call(pill, "send", { key: "k1", text: "hola" });
    await until(pill, event("result", "k1"));
  } finally {
    child.kill();
  }
});

test("si no se puede escribir la marca no queda nada a medias, y un candado viejo se rompe al tiro", async () => {
  const dir = mkdtempSync(join(tmpdir(), "atic-owners-"));
  const address = { port: 1, token: "t" };
  const full = createOwners({
    dir,
    address,
    writePrivate: () => {
      throw Object.assign(new Error("disco lleno"), { code: "ENOSPC" });
    },
  });
  assert.equal(full.claimNow("s"), true);
  assert.equal(await full.claim("s"), true);
  assert.equal(full.holds("s"), false);
  assert.equal(existsSync(join(dir, "s.lock")), false);
  full.release("s");

  // Un pid vivo (reutilizado) con un candado de hace un minuto.
  const lock = join(dir, "s.lock");
  writeFileSync(lock, String(process.pid));
  const old = new Date(Date.now() - 60_000);
  utimesSync(lock, old, old);
  const owners = createOwners({ dir, address, writePrivate: (path, text) => writeFileSync(path, text) });
  const before = Date.now();
  assert.equal(owners.claimNow("s"), true);
  assert.ok(Date.now() - before < 1000);
  assert.equal(owners.holds("s"), true);
  owners.release("s");
});
