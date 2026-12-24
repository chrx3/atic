// Un solo dueño por sesión de Claude aunque haya dos procesos del agente (el de la Atic instalada
// y el de la de desarrollo): cada uno deja una marca por sesión en `session-owners/`, junto a los
// archivos de descubrimiento, que los dos comparten.
//
// La marca `<sessionId>.json` dice quién la tiene (`id`, `pid`) y cómo hablarle (`port`, `token`);
// trae el token, así que se escribe solo para el usuario, como el archivo de descubrimiento. Se
// lee y se cambia con su candado (`<sessionId>.lock`, creado en exclusiva). A un dueño vivo se le
// pide que la suelte con un saludo propio, `{ peer: { token, op: "release", sessionId, force } }`,
// que contesta `{ peer: { state: "released" | "busy" } }`. Con el pid muerto, o si quien contesta en
// ese puerto no reconoce el token (pid o puerto reutilizados), la marca no vale.

import net from "node:net";
import readline from "node:readline";
import { randomBytes } from "node:crypto";
import { closeSync, mkdirSync, openSync, readFileSync, statSync, unlinkSync, writeSync } from "node:fs";
import { join } from "node:path";

// Lo que se hace con el candado puesto dura milisegundos (en Windows, lo que tarde `icacls`).
const STALE_LOCK_MS = 15_000;

const nap = (ms) => Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);

function alive(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    return e.code === "EPERM";
  }
}

/**
 * Le pide algo al proceso dueño. `gone`: ahí no hay nadie con ese token (no es, o ya no es, ese
 * agente). `silent`: aceptó la conexión y no contestó a tiempo.
 */
export function askPeer({ port, token }, request, timeoutMs) {
  return new Promise((resolve) => {
    const socket = net.connect(port, "127.0.0.1");
    let done = false;
    const finish = (state) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      socket.destroy();
      resolve(state);
    };
    const timer = setTimeout(() => finish("silent"), timeoutMs);
    socket.on("error", () => finish("gone"));
    socket.on("close", () => finish("gone"));
    socket.on("connect", () => socket.write(JSON.stringify({ peer: { token, ...request } }) + "\n"));
    const lines = readline.createInterface({ input: socket });
    lines.on("error", () => {});
    lines.on("line", (line) => {
      let state = null;
      try {
        state = JSON.parse(line)?.peer?.state;
      } catch {
        /* no es un agente */
      }
      finish(state === "released" || state === "busy" ? state : "gone");
    });
  });
}

/**
 * El registro de este proceso. `address` es cómo hablarle (`{ port, token }`) y `writePrivate`
 * escribe un archivo que solo lee el usuario.
 */
export function createOwners({ dir, address, writePrivate, timeoutMs = 10_000, log = () => {} }) {
  const id = randomBytes(12).toString("hex");
  const held = new Set();
  const fileOf = (sessionId, ext) => join(dir, `${String(sessionId).replace(/[^A-Za-z0-9_-]/g, "_")}.${ext}`);

  function locked(sessionId, fn) {
    mkdirSync(dir, { recursive: true, mode: 0o700 });
    const lock = fileOf(sessionId, "lock");
    for (;;) {
      try {
        const fd = openSync(lock, "wx", 0o600);
        writeSync(fd, String(process.pid));
        closeSync(fd);
        break;
      } catch (e) {
        // En Windows, uno que se está borrando responde EPERM.
        if (e.code !== "EEXIST" && e.code !== "EPERM") throw e;
        // Quien murió con el candado puesto no bloquea a nadie.
        try {
          const owner = Number(readFileSync(lock, "utf8"));
          if ((owner && !alive(owner)) || Date.now() - statSync(lock).mtimeMs > STALE_LOCK_MS) unlinkSync(lock);
        } catch {
          /* ya lo soltaron */
        }
        nap(5);
      }
    }
    try {
      return fn();
    } finally {
      try {
        unlinkSync(lock);
      } catch {
        /* lo dieron por vencido */
      }
    }
  }

  function read(sessionId) {
    try {
      const mark = JSON.parse(readFileSync(fileOf(sessionId, "json"), "utf8"));
      return typeof mark?.id === "string" && Number.isInteger(mark.pid) ? mark : null;
    } catch {
      return null;
    }
  }

  // Siempre con el candado puesto.
  function write(sessionId) {
    const { port, token } = address;
    writePrivate(fileOf(sessionId, "json"), JSON.stringify({ id, sessionId, pid: process.pid, port, token }));
    held.add(sessionId);
  }

  // La toma si no es de otro proceso vivo; si lo es, devuelve su marca.
  const take = (sessionId) =>
    locked(sessionId, () => {
      const mark = read(sessionId);
      if (mark && mark.id !== id && alive(mark.pid)) return mark;
      write(sessionId);
      return null;
    });

  return {
    /** La toma sin preguntarle a nadie; `false` si la tiene otro proceso vivo. */
    claimNow: (sessionId) => !take(sessionId),

    /**
     * La toma, pidiéndosela a su dueño si hace falta. `false` si está trabajando (o no contesta) y
     * no se pidió con `force`.
     */
    async claim(sessionId, { force = false } = {}) {
      for (let attempt = 0; attempt < 5; attempt++) {
        const holder = take(sessionId);
        if (!holder) return true;
        const state = await askPeer(holder, { op: "release", sessionId, force }, timeoutMs);
        log(`sesión ${sessionId} la tiene el proceso ${holder.pid}: ${state}${force ? " (a la fuerza)" : ""}`);
        if ((state === "busy" || state === "silent") && !force) return false;
        const taken = locked(sessionId, () => {
          const mark = read(sessionId);
          // Entre medio la tomó un tercero: se le pregunta a él.
          if (mark && mark.id !== holder.id) return false;
          write(sessionId);
          return true;
        });
        if (taken) return true;
      }
      return false;
    },

    /** Suelta la marca si sigue siendo de este proceso. */
    release(sessionId) {
      held.delete(sessionId);
      try {
        locked(sessionId, () => {
          if (read(sessionId)?.id === id) unlinkSync(fileOf(sessionId, "json"));
        });
      } catch (e) {
        log(`no se pudo soltar la sesión ${sessionId}: ${e?.message ?? e}`);
      }
    },

    releaseAll() {
      for (const sessionId of [...held]) this.release(sessionId);
    },
  };
}
