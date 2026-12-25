//! Delegar en otro agente desde Atic Code (como los subagentes de t3code): un agente de
//! una conversación llama a `atic_delegate` (de `atic-mcp`), el hub (`hub.rs`) le pasa
//! el pedido a la ventana y aquí se abre una conversación hija con el agente pedido
//! (Claude, Codex, Cursor, OpenCode, Grok o Antigravity), en la misma carpeta que la del padre.
//!
//! Por defecto no se espera: `atic_delegate` contesta `running` al tiro y, cuando el
//! hijo termina su turno, su última respuesta le llega sola a la conversación padre
//! como un mensaje `<atic-subagent>` (que la vista dibuja como tarjeta, no como burbuja),
//! que entra en el turno en curso o queda en la cola. Con `mode: "wait"` (o `/v1/wait`)
//! el pedido espera el resultado.
//!
//! Cada conversación registra `atic-mcp --delegate` con su token del hub (`ATIC_HUB_TOKEN`):
//! el hub saca de él quién pide, a qué profundidad está y cuál es su raíz. Lo que diga el
//! cuerpo del pedido (`parent`, `from`, `depth`) solo vale para quien pide desde fuera.
//!
//! Los permisos de un hijo los contesta el usuario. Quien delegó puede rechazarlos, y
//! aprobarlos solo si su propio modo ya no pregunta (`parent_may_allow`); y ningún hijo
//! deja hacer más que su padre, sea Claude o un agente ACP (`capped_mode`, `capped_acp_mode`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

use futures::future::{select, Either};
use futures::StreamExt;
use gpui::Context;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::chat::{AcpConfig, AcpOption, Chat};
use super::child_worktree::{ChildWorktree, Integrate, IsolateOpts, Isolation, TurnClose};
use super::config::{ModelMode, ModelPrefs, ModelRef, ModelSpend};
use super::hub::{self, Caller, HubCall, HubFault, HubReply};
use super::{acp, child_worktree, integrate, loose_dir, model_spend, worktrees, CodeView, LOOSE};
use crate::i18n::tf;

mod reviewer;

/// Lo que se le explica a cada agente de Atic Code sobre los subagentes.
pub const DELEGATION_GUIDE: &str = "## Subagentes en Atic Code

Las tareas comunes no necesitan estas herramientas.

- Tienes `atic_delegate` para encargarle trabajo a otro agente: Claude, Codex, Cursor, OpenCode, Grok o Antigravity. Usa tu herramienta nativa de subagentes (Agent o Task) cuando el hijo es de tu mismo proveedor y modelo, sin ajustes distintos de los tuyos. Usa `atic_delegate` cuando el usuario pida otro proveedor u otro modelo, o un agente por su nombre.
- Las herramientas de Atic pueden llegar diferidas o tarde: si no las ves, cárgalas con ToolSearch (`select:mcp__atic__atic_delegate,mcp__atic__atic_list_agents`) antes de darlas por ausentes. No lances a mano la CLI del otro agente (`codex exec`, `cursor-agent`…): delega con `atic_delegate`.
- Antes del primer `atic_delegate` de la conversación, llama una vez a `atic_list_agents` (y a `atic_list_models` si el usuario nombró un modelo). Si el agente o el modelo no está disponible, dilo. No cambies a otro sin que te lo pidan. Con OpenCode, `atic_list_agents` y `atic_list_models` traen tus `subscriptions` (Go, Zen, claves) con su estado, y cada modelo su `requires` y si está `available`: elige uno con `available: true`, de preferencia `opencode-go/…` (la suscripción); los `opencode/…` de pago cobran saldo de Zen.
- Si `model`/`backend`/`effort` van vacíos, el hub los rellena según el modo vigente (ver `selection` en `atic_list_models`; sin `selection`, vale orquestador): `orquestador` (vacío = el del agente), `configurado` (tus predeterminados por `role` y `kind`) o `único` (un solo modelo para todo). Un `model` explícito siempre gana: si el usuario escribe un `@id` de modelo, pásalo en `model` con su `backend` (o `auto` si no trae prefijo) en vez de elegir otro; entre varios, elige uno con `available: true`, de preferencia `opencode-go/…` antes que `opencode/…` de pago.
- No gastes por tu cuenta: si `selection.spend` es `ask` o `deny`, usa un modelo con `free: true`, el predeterminado o uno de `spend_allowed`. Con `ask`, cualquier otro se lo pregunta Atic al usuario (`awaiting_user`): termina tu turno, que el subagente arranca solo si acepta.
- Antes de lanzar varios, mira `quota` en `atic_list_agents` (lo que queda y cuántos subagentes caben): no lances más de los que caben. Si va a faltar cuota o la tanda pasó su tope, Atic se lo pregunta al usuario (`awaiting_user`): termina tu turno y no lo vuelvas a pedir.
- Si ya hay muchos subagentes trabajando, el nuevo queda en cola (`queued`) y arranca solo al liberarse un cupo: no lo vuelvas a pedir. Si un resultado llega recortado, léelo entero con `atic_read` (con `offset`) en vez de pedirle de nuevo al subagente.
- El hijo no ve esta conversación: recibe solo `text`. Escribe un encargo que baste solo: el objetivo, las rutas que importan, lo que ya descartaste, las restricciones y qué debe entregar.
- Para que el hijo trabaje en otra carpeta, pásala en `cwd`: sirven todas las del proyecto. Si queda fuera, Atic le pregunta al usuario y el hijo arranca solo si acepta.
- `atic_delegate` no espera por defecto: cuando el hijo termine, su resultado te llega solo como un mensaje `<atic-subagent>` con su `session`, `status` y `result`. Sigue su `hint`: termina tu turno. No llames `atic_wait` ni consultes en bucle. Usa `mode: \"wait\"` solo si este mismo turno necesita el resultado. Si un subagente pasa mucho rato sin dar señales, te llega un aviso de que parece pegado (`stalled`): no terminó ni se detuvo; sigue sin él, o córtalo con `atic_cancel` y delega de nuevo.
- Cada revisión o re-chequeo nuevo es un `atic_delegate` nuevo, con el encargo, los hallazgos y las objeciones. Los arreglos chicos que salgan de una revisión, hazlos tú. Si te piden seguir sin un delegado, o con menos, corta los que sobran con `atic_cancel`.
- Antes de integrar, `atic_review` le encarga a un revisor independiente, de solo lectura, la rama de un hijo que ya terminó: úsala si el usuario pide una revisión o el cambio es grande. Su veredicto te llega solo como mensaje; no lo esperes.
- Si terminaste algo que no pudiste comprobar tú y la persona sí (un arrastre de verdad, cómo se ve una pantalla), anótalo con `atic_request_test` (si no la ves, `select:mcp__atic__atic_request_test`). No la uses para lo que puedes probar solo (tests, compilar, correr un comando). Si eres un subagente no la uses: dilo en tu respuesta final, que quien integra es tu padre.
- Para ver la app que estás cambiando usa `atic_app` (`select:mcp__atic__atic_app`): abre una copia aparte según `.atic/app.json`, le saca capturas y te las devuelve, sin clics ni teclado. Pide la aprobación de la persona, y ciérrala con `stop` al terminar.
- Si un subagente pide un permiso, sigue el `hint` que llega con él. Lo normal es que lo conteste el usuario en Atic Code: no lo apruebes por él, con `atic_permission` puedes rechazarlo (`deny`) y aprobarlo solo si tu propio modo de permisos ya no pregunta; termina tu turno. Si el hint dice que el usuario dejó que decidas tú, contéstalo tú con `atic_permission` y sigue.
- Si eres un subagente (te delegaron esta tarea), hazla tú mismo: no delegues salvo que el encargo lo pida. Tu última respuesta es lo único que recibe quien te delegó: que sea completa y se entienda sola (qué hiciste, qué encontraste, qué archivos tocaste, qué quedó pendiente o sin verificar).
- Si el proyecto tiene `.atic/checks.json`, Atic comprueba solo el trabajo de los hijos que implementan antes de entregártelo (el veredicto llega con su resultado), y cualquiera corre esas comprobaciones con `atic_check` en vez de compilar o probar todo por su cuenta: hacen fila para no tumbar el equipo.
- Cuando un subagente termine y ya no lo necesites, ciérralo con `atic_close` (libera su memoria); si lo necesitas de nuevo, mándale otro mensaje con `atic_prompt` y se vuelve a levantar solo con su conversación. Atic además cierra solo a los subagentes quietos (a los ~60 s de terminar).
- Si tu encargo dice que trabajas aislado en tu worktree y rama: quédate en tu carpeta, no cambies de rama ni toques `main`/`dev` ni ramas `atic/…` ajenas, y no hagas push jamás. Al terminar deja tu trabajo commiteado en tu rama con un mensaje claro, y tu última respuesta dice qué archivos tocaste y en qué rama quedaron. Tu padre puede declarar `owns` (las rutas de cada hijo): si otro hijo declara las tuyas, coordinen. Si trabajas compartido en su carpeta (solo lectura), no escribas nada: mira y responde.";

/// El nombre del servidor MCP en cada conversación (Claude ve `mcp__atic__…`).
const SERVER: &str = "atic";
/// Quien pide con esta profundidad (o más) ya no puede delegar: hijo y nieto, nada más.
const MAX_DEPTH: u64 = 2;
/// El tope de la respuesta que viaja al padre.
const MAX_REPLY: usize = 16_000;
/// Cuántos hijos de un mismo padre pueden esperar un cupo (`atic_delegate` con el tope lleno).
const MAX_QUEUED: usize = 30;
/// Cuánto devuelve `atic_read` por llamada si no se pide otra cosa, y lo más que devuelve.
const READ_DEFAULT: usize = 16_000;
const READ_MAX: usize = 48_000;
/// Cuánto del input de una herramienta se muestra al pedir un permiso.
const MAX_INPUT: usize = 600;
/// El padre de un hijo pedido desde fuera de Atic Code (una CLI suelta).
const EXTERNAL: &str = "external";
/// Cuánto puede pasar un hijo sin mandar ningún evento (texto, herramientas, avisos) antes de
/// avisarle a quien lo espera que parece pegado. Holgado: un comando largo de un agente ACP
/// puede no avisar nada mientras corre.
const STALL_AFTER: Duration = Duration::from_secs(15 * 60);
/// Lo mínimo entre dos revisiones de un mismo hijo.
const STALL_RECHECK: Duration = Duration::from_secs(60);
/// Lo más que `atic_close` y `atic_discard` esperan a git antes de contestar que sigue en eso:
/// bajo el plazo del hub (`hub::answer_limit`), o el agente vería un error de algo que sí ocurre.
const SLOW_REPLY: Duration = Duration::from_secs(20);

const HINT_ASYNC: &str = "Cuando termine, su resultado te llega solo como mensaje. Termina tu turno: no lo esperes ni consultes su estado.";
const HINT_QUEUED: &str = "Ya hay tantos subagentes trabajando como permite el tope, así que este quedó en cola: arranca solo cuando se libere un cupo y su resultado te llega como mensaje. Termina tu turno; puedes cortarlo con atic_cancel.";
const HINT_TIMEOUT: &str = "Sigue trabajando; su resultado te llegará solo como mensaje. Termina tu turno.";
const HINT_TIMEOUT_EXTERNAL: &str = "Sigue trabajando. Pide su resultado con atic_wait cuando lo necesites.";
const HINT_PERMISSION: &str = "El subagente espera un permiso, que el usuario contesta en Atic Code. No lo apruebes por él: con atic_permission solo puedes rechazarlo (deny), o aprobarlo si tu propio modo de permisos ya no pregunta. Termina tu turno; su resultado te llega solo como mensaje cuando el usuario conteste.";
const HINT_PERMISSION_EXTERNAL: &str = "El subagente espera un permiso, que el usuario contesta en Atic Code. Con atic_permission solo puedes rechazarlo (deny). Avísale al usuario y pide el resultado con atic_wait cuando haya contestado.";
const HINT_STALLED: &str = "No terminó ni se detuvo: puede estar pegado o en un comando largo. Si termina, su resultado te llega solo como mensaje. Sigue con lo que puedas sin él y termina tu turno; si ya no lo necesitas o quieres reintentar, córtalo con atic_cancel y delega de nuevo. No consultes su estado en bucle.";
const HINT_STALLED_EXTERNAL: &str = "No terminó ni se detuvo: puede estar pegado o en un comando largo. Pide su resultado con atic_wait más tarde, o córtalo con atic_cancel y delega de nuevo.";
const HINT_PERMISSION_DECIDES: &str = "El subagente espera un permiso y el usuario dejó que lo decidas tú: no está mirando. Revisa qué pide y contéstalo ya con atic_permission: allow si sirve al encargo y no es destructivo fuera de él, deny si no. Si es una pregunta (AskUserQuestion) o un plan (ExitPlanMode), contéstala con deny y tu respuesta o tus instrucciones en `message`: le llegan al subagente y sigue trabajando. Después su resultado te llega solo como mensaje.";
/// Quien delegó está en un modo que no pregunta («Omitir permisos»): el permiso lo puede
/// contestar él. Con el aviso de siempre («no lo apruebes por él») se quedaba esperando al
/// usuario aunque nadie se lo iba a preguntar.
const HINT_PERMISSION_PARENT: &str = "El subagente espera un permiso y tu modo de permisos no pregunta, así que lo contestas tú. Revisa qué pide y contéstalo ya con atic_permission: allow si sirve al encargo y no es destructivo fuera de él, deny si no. Después su resultado te llega solo como mensaje.";
const DENIED: &str = "Quien te delegó la tarea rechazó este permiso.";
const NEEDS_USER: &str = "Ese permiso lo contesta el usuario en Atic Code: tu modo de permisos no te deja aprobarlo por él. Puedes rechazarlo (deny) o terminar tu turno; el resultado del subagente te llega cuando el usuario conteste.";

/// El id de cada espera (`/v1/wait` o `mode: "wait"`), para soltarla al vencer.
static NEXT_WAITER: AtomicU64 = AtomicU64::new(1);

/// El turno en curso de un hijo, para saber si se quedó pegado: cuál es y cuándo llegó su
/// último evento.
struct Watch {
    turn: u64,
    seen: Instant,
}

/// Los turnos vigilados, por la clave del hijo. Aparte de `Delegation`: es de esta ejecución
/// y no viaja al daemon.
static WATCHES: Mutex<Vec<(String, Watch)>> = Mutex::new(Vec::new());
static NEXT_TURN: AtomicU64 = AtomicU64::new(1);

fn watches() -> std::sync::MutexGuard<'static, Vec<(String, Watch)>> {
    WATCHES.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Empieza a vigilar un turno del hijo `key` (y deja de vigilar el anterior): su número.
fn watch_turn(key: &str) -> u64 {
    let turn = NEXT_TURN.fetch_add(1, Ordering::Relaxed);
    let mut watches = watches();
    watches.retain(|(watched, _)| watched != key);
    watches.push((key.to_string(), Watch { turn, seen: Instant::now() }));
    turn
}

/// Deja de vigilar al hijo `key`; con `turn`, solo si sigue en ese turno.
fn unwatch(key: &str, turn: Option<u64>) {
    watches().retain(|(watched, watch)| watched != key || turn.is_some_and(|turn| watch.turn != turn));
}

/// Cuánto lleva el turno `turn` del hijo `key` sin eventos; `None` si ya no se vigila.
fn watch_idle(key: &str, turn: u64) -> Option<Duration> {
    watches().iter().find(|(watched, watch)| watched == key && watch.turn == turn).map(|(_, watch)| watch.seen.elapsed())
}

/// Llegó un evento de la conversación `key`: si es un hijo vigilado, sigue vivo.
pub(super) fn touch(key: &str) {
    if let Some((_, watch)) = watches().iter_mut().find(|(watched, _)| watched == key) {
        watch.seen = Instant::now();
    }
}

/// ¿El permiso pendiente lo espera el usuario (y no quien delegó)? Un hijo externo siempre
/// espera al usuario; uno interno solo si ni el orquestador decide por él ni el modo de su
/// padre le deja aprobarlo.
fn permission_waits_user(external: bool, decides: bool, parent_allows: bool) -> bool {
    external || !(decides || parent_allows)
}

/// ¿Parece pegado un hijo que lleva `idle` sin eventos? No si espera que el usuario le
/// conteste un permiso: ahí el silencio es del usuario.
fn stalled(idle: Duration, waiting_user: bool) -> bool {
    !waiting_user && idle >= STALL_AFTER
}

/// En cuánto volver a mirar a un hijo que lleva `idle` sin eventos y todavía no se da por
/// pegado: cuando se le cumpliría el plazo, sin bajar de `STALL_RECHECK`.
fn stall_recheck(idle: Duration) -> Duration {
    STALL_AFTER.saturating_sub(idle).max(STALL_RECHECK)
}

/// Le devuelve a la conversación `key` el token del hub que su `tag` guardó en el daemon:
/// si siguió viva mientras la pill se reiniciaba, su `atic-mcp` sigue pidiendo con ese.
pub(super) fn adopt_token(key: &str, tag: &Value) {
    if let Some(token) = tag.get("hubToken").and_then(Value::as_str) {
        hub::adopt_session_token(key, token);
    }
}

/// ¿Es `chat` una hija cuya madre ya no está abierta con la clave que se anotó?
fn orphan(chats: &[Chat], chat: &Chat) -> bool {
    chat.delegation.as_ref().is_some_and(|d| !d.external && !chats.iter().any(|c| c.key == d.parent))
}

/// Las madres que hay que volver a abrir (como al tenerlas en la barra antes de reiniciar la
/// pill) para que sus hijas retomadas tengan a quién volver: el espacio de la hija (el de su
/// madre) y la sesión de la madre, una vez cada una.
pub(super) fn missing_parents(chats: &[Chat]) -> Vec<(u64, String)> {
    let mut missing: Vec<(u64, String)> = Vec::new();
    for chat in chats.iter().filter(|chat| orphan(chats, chat)) {
        let Some(session) = chat.delegation.as_ref().and_then(|d| d.parent_session.clone()) else {
            continue;
        };
        let open = chats.iter().any(|c| c.session_id.as_deref() == Some(session.as_str()));
        if !open && !missing.iter().any(|(_, s)| *s == session) {
            missing.push((chat.workspace, session));
        }
    }
    missing
}

/// Le devuelve su madre a cada hija cuya madre volvió con otra clave (se reabrió tras
/// reiniciar la pill): la busca por su sesión. Devuelve las hijas que cambiaron, para
/// guardarles el `tag` de nuevo.
pub(super) fn relink_children(chats: &mut [Chat]) -> Vec<String> {
    let moves: Vec<(usize, String)> = chats
        .iter()
        .enumerate()
        .filter(|(_, chat)| orphan(chats, chat))
        .filter_map(|(at, chat)| {
            let session = chat.delegation.as_ref()?.parent_session.as_deref()?;
            let parent = chats.iter().find(|c| c.key != chat.key && c.session_id.as_deref() == Some(session))?;
            Some((at, parent.key.clone()))
        })
        .collect();
    let mut moved = Vec::new();
    for (at, parent) in moves {
        let Some(old) = chats[at].delegation.as_mut().map(|d| std::mem::replace(&mut d.parent, parent.clone())) else {
            continue;
        };
        // La cadena que empezaba en la madre (la hija y sus nietos) empieza ahora en su clave nueva.
        for delegation in chats.iter_mut().filter_map(|c| c.delegation.as_mut()).filter(|d| d.root == old) {
            delegation.root = parent.clone();
        }
        moved.push(chats[at].key.clone());
    }
    moved
}

/// Cada subagente con sesión, con la sesión de su madre, para anotarlo en las marcas
/// (`Marks::set_subagent`) y que la barra no lo muestre suelto. Los de Claude se anotan al
/// llegar su evento `session`; los ACP (OpenCode, Cursor, Grok…) reciben la sesión en la
/// respuesta de `start` y quedaban en la barra como conversaciones comunes.
pub(super) fn subagent_sessions(chats: &[Chat]) -> Vec<(String, String)> {
    chats
        .iter()
        .filter_map(|chat| {
            let delegation = chat.delegation.as_ref().filter(|d| !d.external)?;
            let child = chat.listed_session()?;
            let parent = chats.iter().find(|c| c.key == delegation.parent).and_then(Chat::listed_session).or(delegation.parent_session.as_deref())?;
            Some((child.to_string(), parent.to_string()))
        })
        .collect()
}

/// Las conversaciones ACP anotadas (`acp_sessions`) que fueron subagentes de `parent`, según
/// las tarjetas `<atic-subagent>` de su historial: mismo agente y mismo título. Es para las
/// guardadas antes de que se anotara su madre, que si no seguían sueltas en la barra.
pub(super) fn delegated_sessions(parent: &Chat, entries: &[super::acp_sessions::Entry]) -> Vec<String> {
    let notes: Vec<(&str, &str)> = parent
        .items
        .iter()
        .filter_map(|item| match item {
            super::chat::Item::Task(note) => note.agent.as_deref().filter(|a| *a != "claude").map(|agent| (agent, note.summary.trim())),
            _ => None,
        })
        .filter(|(_, title)| !title.is_empty())
        .collect();
    entries
        .iter()
        .filter(|entry| Some(entry.session_id.as_str()) != parent.listed_session())
        .filter(|entry| notes.iter().any(|(agent, title)| *agent == backend_of(Some(&entry.cli)) && *title == entry.title.trim()))
        .map(|entry| entry.session_id.clone())
        .collect()
}

/// Una conversación abierta por otra para hacerle un encargo.
pub struct Delegation {
    /// La clave de la conversación que la delegó (o `external`).
    pub parent: String,
    /// La sesión de Claude de quien la delegó, si tenía. La clave es de esta ejecución de la
    /// pill: tras reiniciarla, la madre que no seguía viva en el proceso del agente vuelve con
    /// otra clave, y con esto se la vuelve a encontrar (`relink_children`).
    pub parent_session: Option<String>,
    /// La conversación con que empezó la cadena.
    pub root: String,
    /// 1 para un hijo, 2 para un nieto.
    pub depth: u8,
    pub role: Option<String>,
    /// `claude`, `codex`, `cursor`, `opencode`, `grok` o `antigravity`.
    pub backend: String,
    /// La cuenta del proveedor con que trabaja (`None` es la de siempre).
    pub account: Option<String>,
    /// El modo de permisos de un hijo Claude (con techo en el del padre). El de un hijo ACP
    /// va en su `acp_cfg`, con el mismo techo.
    pub permission_mode: Option<String>,
    /// El padre no es una conversación de Atic Code: no hay a quién despertar.
    pub external: bool,
    /// Cuándo empezó el turno en curso.
    pub started: Instant,
    /// Al terminar el turno, su resultado despierta al padre.
    pub wake: bool,
    /// Los pedidos que esperan el resultado (`wait`).
    pub waiters: Vec<(u64, mpsc::Sender<HubReply>)>,
    /// El resultado del último turno terminado.
    pub last: Option<Value>,
    /// Las rutas que el padre declaró para este hijo (`owns`): si se solapan
    /// con las de un hermano, se avisa pero no se bloquea.
    pub owns: Vec<String>,
    /// Su worktree y rama aislados, si delegó con aislamiento.
    pub worktree: Option<ChildWorktree>,
    /// Hay algo suyo corriendo en segundo plano: todavía no está libre.
    pub hold: Option<Hold>,
    /// Qué turno es (cuándo se mandó, en milisegundos Unix): con él su resultado se entrega
    /// una sola vez aunque haya dos Atic abiertos (`delegation_log`).
    pub turn: u64,
    /// Las comprobaciones de su trabajo (`gate.rs`).
    pub gate: super::gate::Gate,
}

/// Lo que corre en segundo plano para un hijo aislado.
pub enum Hold {
    /// Terminó su turno y se está guardando su trabajo (commit de seguridad)
    /// antes de entregar el resultado.
    Finishing {
        /// Otro turno que terminó entre medio: se entrega después de este.
        again: Option<(Ended, Option<String>)>,
        /// Un hermano esperaba este commit para integrar solo.
        auto: bool,
        /// Su cola pidió salir entre medio (con «lo detuvieron»): sale al terminar.
        queue: Option<bool>,
    },
    /// Se está recreando su worktree para darle otro turno (el número
    /// distingue este intento de uno anterior que se cortó).
    Restoring(u64),
    /// Se está revisando o quitando su worktree (lo cerraron o lo descartaron): hasta saber
    /// qué quedó no se le manda otro turno ni se integra su rama.
    Cleaning {
        /// Un turno que terminó entre medio: se entrega después.
        again: Option<(Ended, Option<String>)>,
        /// Su cola pidió salir entre medio: sale al terminar.
        queue: Option<bool>,
    },
}

impl Delegation {
    /// Hay git suyo corriendo en segundo plano: no está libre.
    pub(super) fn held(&self) -> bool {
        self.hold.is_some()
    }

    /// Trabaja en un turno que aún no se ve como en curso (guardándolo o preparándolo).
    fn turn_in_flight(&self) -> bool {
        matches!(self.hold, Some(Hold::Finishing { .. } | Hold::Restoring(_)))
    }

    fn cleaning(&self) -> bool {
        matches!(self.hold, Some(Hold::Cleaning { .. }))
    }

    /// El worktree que hay que revisar al cerrar su conversación. `None` si no va aislado o su
    /// turno aún se guarda o se prepara: quien lo corre lo revisa al ver que ya no está.
    pub(super) fn worktree_to_clean(&self) -> Option<ChildWorktree> {
        if self.turn_in_flight() {
            return None;
        }
        self.worktree.clone()
    }

    /// Deja de recrear su worktree (lo cortaron o lo cerraron).
    fn cancel_restore(&mut self) {
        if matches!(self.hold, Some(Hold::Restoring(_))) {
            self.hold = None;
        }
    }

    /// Hay alguien esperando el turno en curso.
    pub(super) fn pending(&self) -> bool {
        self.wake || !self.waiters.is_empty()
    }

    /// Todavía le debe un resultado a su padre (o lo está guardando).
    pub(super) fn owes_delivery(&self) -> bool {
        self.pending() || self.held()
    }

    /// Lo que se guarda en el daemon para rearmarla si la pill se reinicia (sin quienes
    /// esperan: esos pedidos mueren con la pill).
    pub fn to_tag(&self) -> Value {
        let now = unix_millis();
        let tag = DelegationTag {
            parent: self.parent.clone(),
            parent_session: self.parent_session.clone(),
            root: self.root.clone(),
            depth: self.depth,
            role: self.role.clone(),
            backend: self.backend.clone(),
            account: self.account.clone(),
            permission_mode: self.permission_mode.clone(),
            external: self.external,
            wake: self.wake,
            started_ms: now.saturating_sub(self.started.elapsed().as_millis() as u64),
            last: self.last.clone(),
            owns: self.owns.clone(),
            worktree: self.worktree.clone(),
            turn: self.turn,
            gate: self.gate.clone(),
        };
        serde_json::to_value(tag).unwrap_or(Value::Null)
    }

    /// La delegación guardada con `to_tag`; `None` si no viene o no se entiende.
    pub fn from_tag(tag: &Value) -> Option<Self> {
        let tag: DelegationTag = serde_json::from_value(tag.clone()).ok()?;
        let elapsed = Duration::from_millis(unix_millis().saturating_sub(tag.started_ms));
        Some(Self {
            parent: tag.parent,
            parent_session: tag.parent_session,
            root: tag.root,
            depth: tag.depth,
            role: tag.role,
            backend: tag.backend,
            account: tag.account,
            permission_mode: tag.permission_mode,
            external: tag.external,
            started: Instant::now().checked_sub(elapsed).unwrap_or_else(Instant::now),
            wake: tag.wake,
            waiters: Vec::new(),
            last: tag.last,
            owns: tag.owns,
            worktree: tag.worktree,
            hold: None,
            turn: tag.turn,
            gate: tag.gate.restored(),
        })
    }
}

/// `Delegation` como se guarda en el daemon (`setTag`).
#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct DelegationTag {
    parent: String,
    #[serde(default)]
    parent_session: Option<String>,
    root: String,
    depth: u8,
    #[serde(default)]
    role: Option<String>,
    backend: String,
    /// La cuenta del proveedor (`None` es la de siempre; los tags viejos no la traen).
    #[serde(default)]
    account: Option<String>,
    #[serde(default)]
    permission_mode: Option<String>,
    #[serde(default)]
    external: bool,
    #[serde(default)]
    wake: bool,
    /// Cuándo empezó el turno, en milisegundos Unix (un `Instant` no sobrevive a la pill).
    #[serde(default)]
    started_ms: u64,
    #[serde(default)]
    last: Option<Value>,
    /// Las rutas declaradas (`owns`) y el worktree del hijo: el registro
    /// reconoce los worktrees vivos al reabrir, sin crearlos ni borrarlos.
    #[serde(default)]
    owns: Vec<String>,
    #[serde(default)]
    worktree: Option<ChildWorktree>,
    /// Los tags viejos no lo traen.
    #[serde(default)]
    turn: u64,
    #[serde(default)]
    gate: super::gate::Gate,
}

fn unix_millis() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Lo que se sabe de un turno al terminar, para entregarlo aunque la conversación
/// se cierre mientras se guarda su trabajo.
pub(super) struct FinishedTurn {
    pub(super) key: String,
    pub(super) ended: Ended,
    pub(super) reply: String,
    pub(super) title: String,
    pub(super) parent: String,
    pub(super) backend: String,
    pub(super) role: Option<String>,
    pub(super) elapsed: Duration,
    /// Alguien esperaba este turno.
    pub(super) pending: bool,
    /// El veredicto de las comprobaciones (`gate.rs`), si hubo.
    pub(super) checks: Option<Value>,
}

/// Cómo terminó el turno de un hijo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    Done,
    Failed,
    Cancelled,
}

impl Ended {
    /// Del evento `result`: detenido, con error o bien.
    pub fn of(interrupted: bool, result: &Value) -> Self {
        if interrupted {
            Ended::Cancelled
        } else if result.get("isError").and_then(Value::as_bool).unwrap_or(false) {
            Ended::Failed
        } else {
            Ended::Done
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Ended::Done => "done",
            Ended::Failed => "failed",
            Ended::Cancelled => "cancelled",
        }
    }
}

// --- Piezas puras ------------------------------------------------------------------------

/// El id del proveedor de una conversación (`None` es Claude).
pub fn backend_of(cli: Option<&str>) -> &'static str {
    match cli {
        None => "claude",
        Some("cursor-agent") => "cursor",
        Some("agy") => "antigravity",
        Some(cli) => acp::agent(cli).map_or("claude", |agent| agent.cli),
    }
}

/// El agente de un id de proveedor: `Some(None)` es Claude; `None`, uno que no existe.
fn backend_cli(backend: &str) -> Option<Option<&'static str>> {
    match backend.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude-code" => Some(None),
        "cursor" | "cursor-agent" => Some(Some("cursor-agent")),
        "antigravity" | "agy" => Some(Some("agy")),
        other => acp::agent(other).map(|agent| Some(agent.cli)),
    }
}

/// El rol en español, para el encargo; `None` si no hay o es general.
fn role_name(role: Option<&str>) -> Option<&'static str> {
    let role = role?.trim().to_lowercase();
    Some(match role.as_str() {
        "implementation" | "implement" | "implementer" | "implementación" | "implementacion" => "implementación",
        "research" | "investigation" | "explore" | "investigación" | "investigacion" => "investigación",
        "review" | "reviewer" | "revisión" | "revision" => "revisión",
        "design" | "designer" | "diseño" | "diseno" => "diseño",
        "test" | "tests" | "testing" | "tester" | "pruebas" => "pruebas",
        _ => return None,
    })
}

/// El encargo como lo recibe el hijo: con su rol delante, si tiene uno.
pub fn role_prefix(role: Option<&str>, text: &str) -> String {
    match role_name(role) {
        Some(name) => format!("Actúa como el subagente de {name} para esta tarea.\n\n{text}"),
        None => text.to_string(),
    }
}

/// Qué tanto deja hacer cada modo de permisos de Claude.
fn mode_rank(mode: &str) -> Option<u8> {
    match mode {
        "plan" => Some(0),
        "default" => Some(1),
        "acceptEdits" => Some(2),
        "bypassPermissions" => Some(3),
        _ => None,
    }
}

/// El modo de un hijo Claude: el pedido, si no deja hacer más que el del padre.
pub fn capped_mode(requested: Option<&str>, parent: &str) -> String {
    match (requested.and_then(mode_rank), mode_rank(parent)) {
        (Some(wanted), Some(ceiling)) if wanted <= ceiling => requested.unwrap_or(parent).to_string(),
        (Some(wanted), None) if wanted <= 1 => requested.unwrap_or(parent).to_string(),
        _ => parent.to_string(),
    }
}

/// El modo de un agente ACP en términos de los de Claude, para usarlo de techo: solo el
/// acceso total de Codex y el `auto` de Antigravity cuentan como no preguntar; lo que no se
/// conoce pregunta.
fn acp_mode_as_claude(cli: &str, mode: Option<&str>) -> &'static str {
    match (cli, mode) {
        ("codex", Some("full-access")) => "bypassPermissions",
        ("codex", Some("workspace-write")) => "acceptEdits",
        ("agy", Some("auto")) => "bypassPermissions",
        ("agy", Some("accept-edits")) => "acceptEdits",
        (_, Some("read-only" | "plan" | "ask")) => "plan",
        _ => "default",
    }
}

/// La nota que lleva el resultado cuando el hijo se abrió desde fuera de Atic
/// Code (o tras perder la conexión): no cuelga de ninguna conversación.
pub fn nota_externa(nombre: &str) -> String {
    format!("Se abrió como conversación suelta en «{nombre}»: no cuelga de ninguna conversación tuya (pediste desde fuera de Atic Code, o tu conversación perdió la conexión tras un reinicio).")
}

/// El techo de lo que se pide desde fuera de Atic Code (con el token de `hub.json`, que lee
/// cualquier programa del usuario): el modo guardado, pero nunca uno que no pregunta. Así
/// leer `hub.json` no le sirve a un subagente para saltarse el techo de su padre; si el
/// usuario quiere que ese hijo no pregunte, se lo dice en su conversación («Permitir todo»).
fn external_ceiling(saved: &str) -> String {
    capped_mode(Some("default"), saved)
}

/// El modo de un hijo Claude cuando el usuario cambia el modo de permisos (`global`): el
/// suyo (`own`) si el nuevo deja hacer lo mismo o más, y el nuevo si deja hacer menos. El
/// cambio nunca le sube el techo que heredó de su padre.
pub(super) fn child_mode(global: &str, own: &str) -> String {
    capped_mode(Some(global), own)
}

/// Calcula qué hijos Claude vivos deben bajar su modo de permisos al cambiar el modo global
/// a `mode` y actualiza su `delegation.permission_mode`. Si `decides` está activo, los hijos
/// internos no se acotan (el orquestador decide por ellos).
fn cap_live_children(chats: &mut [Chat], mode: &str, decides: bool) -> Vec<(String, String)> {
    chats
        .iter_mut()
        .filter(|chat| chat.live && chat.acp.is_none())
        .filter_map(|chat| {
            let delegation = chat.delegation.as_mut()?;
            if decides && !delegation.external {
                return None;
            }
            let own = delegation.permission_mode.as_mut()?;
            let capped = child_mode(mode, own.as_str());
            if capped == *own {
                return None;
            }
            *own = capped.clone();
            Some((chat.key.clone(), capped))
        })
        .collect()
}

/// Un modo de un agente ACP que no deja editar ni correr comandos sin pedirlo.
fn acp_read_only(mode: &str) -> bool {
    matches!(mode, "read-only" | "plan" | "ask")
}

/// El modo con que se abre un hijo ACP: el que tenía elegido (`wanted`, del borrador del
/// usuario), si no deja hacer más que `ceiling` (el modo del padre, en términos de Claude).
/// `None`: se deja el del agente.
///
/// Codex: el acceso total (que no pregunta nada) solo con un padre que tampoco pregunta;
/// con uno que acepta ediciones, a lo más escribir en el proyecto; con los demás, solo
/// lectura, que pide permiso antes de escribir o de salir del sandbox. Y siempre con un
/// modo explícito: sin él vale el de `~/.codex/config.toml`, que puede ser acceso total.
///
/// Antigravity: «accept-edits» (edita sin preguntar) solo con un padre que tampoco pregunta
/// antes de editar, y «auto» (además corre lo que juzga seguro) solo con uno que no pregunta
/// nada; si no, lo más que deje el padre, o «default».
///
/// Los demás agentes (OpenCode, Cursor, Grok) no tienen un modo que Atic conozca como «sin
/// preguntar»: lo que preguntan lo decide su propia configuración. Solo con un padre en
/// modo plan se les pone su modo de solo lectura, si lo tienen.
fn capped_acp_mode(cli: &str, wanted: Option<&str>, available: &[&str], ceiling: &str) -> Option<String> {
    let rank = mode_rank(ceiling).unwrap_or(1);
    if cli == "codex" {
        let top = match rank {
            // Un padre que no pregunta: lo elegido, o el acceso total. Sin modo explícito
            // valdría el de `~/.codex/config.toml`, que puede preguntar todo, y el hijo
            // quedaba pidiendo permisos aunque su padre (o el orquestador) los diera.
            3 => return Some(wanted.unwrap_or("full-access").to_string()),
            2 => "workspace-write",
            _ => "read-only",
        };
        let codex_rank = |mode: &str| match mode {
            "read-only" => 1,
            "workspace-write" => 2,
            _ => 3,
        };
        let mode = wanted.filter(|mode| codex_rank(*mode) <= codex_rank(top)).unwrap_or(top);
        return Some(mode.to_string());
    }
    if cli == "agy" {
        if rank == 3 {
            // Igual que Codex: con un padre que no pregunta (o cuando el orquestador decide),
            // sin modo explícito (o con el `default` que deja el borrador) queda en `auto`.
            return Some(wanted.filter(|mode| *mode != "default").unwrap_or("auto").to_string());
        }
        if (1..=2).contains(&rank) {
            let agy_rank = |mode: &str| match mode {
                "plan" => 0,
                "default" => 1,
                "accept-edits" => 2,
                _ => 3,
            };
            let top = if rank == 2 { "accept-edits" } else { "default" };
            let mode = match wanted {
                Some(mode) if agy_rank(mode) <= agy_rank(top) => mode,
                Some(_) => top,
                // Explícito: sin modo valdría el que dejó el usuario en su configuración.
                None => "default",
            };
            return Some(mode.to_string());
        }
    }
    if rank == 0 && !wanted.is_some_and(acp_read_only) {
        if let Some(mode) = available.iter().find(|mode| acp_read_only(mode)) {
            return Some(mode.to_string());
        }
    }
    wanted.map(str::to_string)
}

/// Deja el modo de la configuración de un hijo ACP dentro del techo (`capped_acp_mode`).
///
/// `open`: el orquestador decide por sus hijos, que se abren sin preguntar: no vale el modo
/// que el usuario dejó elegido para ese agente (p. ej. Codex en «workspace-write»), sino el
/// más abierto que deje el techo.
fn cap_acp_config(config: &mut AcpConfig, cli: &str, ceiling: &str, open: bool) {
    let available: Vec<&str> = config.modes.iter().map(|(id, _, _)| id.as_str()).collect();
    let wanted = if open { None } else { config.mode.as_deref() };
    let Some(mode) = capped_acp_mode(cli, wanted, &available, ceiling) else {
        return;
    };
    if config.mode.as_deref() == Some(mode.as_str()) {
        return;
    }
    match config.mode_config.clone() {
        Some(id) => config.set(&id, &mode),
        None => config.mode = Some(mode.clone()),
    }
    // Sin nada leído del agente todavía, al abrir la sesión se tomaría el borrador en vez
    // de esta configuración (`ensure_live` mira `is_empty`): con el modo en la lista, no.
    if config.is_empty() {
        config.modes.push((mode.clone(), mode, String::new()));
    }
}

/// ¿Puede quien delegó aprobar un permiso de su hijo? Solo si su propio modo ya no
/// pregunta (`parent_mode`; `None` es alguien de fuera de Atic Code, del que no se sabe).
/// Las preguntas al usuario y la salida del modo plan son siempre del usuario. Rechazar
/// se puede siempre.
///
/// Con `decides` (el usuario dejó que quien delega decida por sus subagentes) una
/// conversación de Atic Code aprueba lo que sea de sus hijos, preguntas incluidas. Quien
/// pide desde fuera, nunca.
fn parent_may_allow(parent_mode: Option<&str>, tool: &str, decides: bool) -> bool {
    // Gastar cuota que va a faltar, como un modelo que gasta, lo decide solo la persona.
    if tool == MODEL_TOOL || tool == super::quota_gate::QUOTA_TOOL {
        return false;
    }
    if decides && parent_mode.is_some() {
        return true;
    }
    parent_mode == Some("bypassPermissions") && !matches!(tool, "AskUserQuestion" | "ExitPlanMode")
}

/// El hint que acompaña a un permiso pendiente, según quién lo va a contestar.
/// `parent_allows`: el modo de quien delegó le deja aprobar este permiso.
fn permission_hint(external: bool, decides: bool, parent_allows: bool) -> &'static str {
    match (external, decides, parent_allows) {
        (true, _, _) => HINT_PERMISSION_EXTERNAL,
        (false, true, _) => HINT_PERMISSION_DECIDES,
        (false, false, true) => HINT_PERMISSION_PARENT,
        (false, false, false) => HINT_PERMISSION,
    }
}

/// Lo que recibe el subagente cuando quien delegó rechaza su permiso: el rechazo a secas, o
/// lo que le haya contestado.
fn denial(message: Option<&str>) -> String {
    match message.map(str::trim).filter(|m| !m.is_empty()) {
        Some(message) => format!("Quien te delegó la tarea respondió: {message}"),
        None => DENIED.to_string(),
    }
}

/// El id de quien pide desde fuera de Atic Code: el que declara (`external:claude-code:123`)
/// o `external`. Nunca la clave de una conversación, aunque la declare.
fn external_id(claimed: Option<&str>) -> String {
    claimed.map(str::trim).filter(|id| id.starts_with(EXTERNAL)).map_or_else(|| EXTERNAL.to_string(), str::to_string)
}

/// ¿`dir` es una de las carpetas `roots` o está dentro de una? Con las rutas ya resueltas.
fn cwd_within(dir: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| dir.starts_with(root))
}

/// La carpeta `.git` compartida del repositorio que contiene `dir`: la misma para el
/// repositorio y para todos sus worktrees (`git worktree add ../otra`), que viven fuera
/// de él pero son el mismo proyecto. Sin lanzar `git`: un worktree tiene un archivo
/// `.git` con `gitdir: <repo>/.git/worktrees/<nombre>`, y ahí `commondir` apunta al
/// `.git` del repositorio.
fn git_common_dir(dir: &Path) -> Option<PathBuf> {
    let mut at = Some(dir);
    while let Some(here) = at {
        let dot_git = here.join(".git");
        if dot_git.is_dir() {
            return Some(real_path(&dot_git));
        }
        if dot_git.is_file() {
            let text = std::fs::read_to_string(&dot_git).ok()?;
            let gitdir = text.lines().find_map(|line| line.strip_prefix("gitdir:")).map(str::trim)?;
            let gitdir = here.join(gitdir);
            let common = std::fs::read_to_string(gitdir.join("commondir"))
                .ok()
                .map(|c| gitdir.join(c.trim()))
                .unwrap_or(gitdir);
            return Some(real_path(&common));
        }
        at = here.parent();
    }
    None
}

/// La tarjeta con que Atic pregunta por una carpeta fuera del proyecto: no la pide ningún
/// agente, la contesta el hub (`answer_outside`).
pub const OUTSIDE_TOOL: &str = "AticDelegateOutside";
const OUTSIDE_PREFIX: &str = "atic-outside-";
static OUTSIDE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Una carpeta fuera del proyecto que necesita decisión antes de delegar:
/// preguntarle al usuario (`Ask`) o dejársela a la conversación sin preguntar
/// (`Allow`, el ajuste «Carpetas fuera del proyecto»).
enum OutsideNeed {
    Ask(String, u64, PathBuf),
    Allow(String, PathBuf),
}

/// Una delegación fuera del proyecto que espera la respuesta del usuario.
pub struct OutsideAsk {
    body: Value,
    caller: Caller,
    parent: String,
    workspace: u64,
    dir: PathBuf,
}

/// La tarjeta con que Atic pregunta por un modelo que gasta cuota o saldo (`ModelSpend`).
/// Solo la contesta el usuario: quien delega no se autoriza el gasto a sí mismo.
pub const MODEL_TOOL: &str = "AticDelegateModel";
const MODEL_PREFIX: &str = "atic-model-";

/// Las tarjetas que hace Atic y no el agente: las contesta el hub y sobreviven a su turno.
pub fn asked_by_atic(tool: &str) -> bool {
    matches!(tool, OUTSIDE_TOOL | MODEL_TOOL | super::quota_gate::QUOTA_TOOL)
}

/// Una delegación con un modelo que gasta, a la espera de la respuesta del usuario.
pub struct ModelAsk {
    body: Value,
    caller: Caller,
    parent: String,
    root: String,
    backend: &'static str,
    model: String,
}

impl ModelAsk {
    fn key(&self) -> String {
        model_spend::spend_key(self.backend, &self.model)
    }

    /// Cómo se nombra el modelo: sin uno pedido, es el que traiga puesto el agente.
    fn label(&self) -> String {
        if self.model.is_empty() { agent_label(self.backend).to_string() } else { self.model.clone() }
    }
}

/// Qué hacer con un modelo, ya sabiendo si gasta y si el usuario lo eligió o lo permitió.
fn spend_action(policy: ModelSpend, free: bool, by_user: bool) -> ModelSpend {
    if free || by_user { ModelSpend::Allow } else { policy }
}

/// Carpetas que nunca se dan a un subagente, ni con permiso: la raíz, la carpeta personal
/// entera, las de llaves y credenciales, y las del sistema.
fn sensitive_dir(dir: &Path, home: Option<&Path>) -> bool {
    const PRIVATE: [&str; 9] = [".ssh", ".aws", ".gnupg", ".kube", ".docker", ".config/gh", ".password-store", "Library/Keychains", ".tauri"];
    const SYSTEM: [&str; 8] = ["/etc", "/private/etc", "/System", "/usr", "/bin", "/sbin", "/Library/Keychains", "C:\\Windows"];
    if dir.parent().is_none() || home.is_some_and(|home| dir == home) {
        return true;
    }
    if home.is_some_and(|home| PRIVATE.iter().any(|name| dir.starts_with(home.join(name)))) {
        return true;
    }
    SYSTEM.iter().any(|system| dir.starts_with(system))
}

/// ¿Puede el hijo trabajar en `dir`? Dentro de una carpeta del proyecto, o en un
/// worktree del mismo repositorio que una de ellas.
/// La carpeta que pidió `request.cwd` (relativa a `base`), ya comprobada: existe y, si hay
/// `roots` (quien delega es una conversación), está dentro del proyecto o es un worktree de
/// su repo. `None` si no pidió ninguna. Es la misma regla que `create_child_with`, pero
/// antes de crear el worktree: no se toca el repo de una carpeta que no estaba permitida.
fn requested_dir(request: &DelegateBody, base: &Path, roots: Option<&[PathBuf]>) -> Result<Option<PathBuf>, HubFault> {
    let Some(dir) = request.cwd.as_deref().map(str::trim).filter(|dir| !dir.is_empty()).map(|dir| base.join(dir)) else {
        return Ok(None);
    };
    if !dir.is_dir() {
        return Err(bad_request(format!("la carpeta «{}» no existe: créala antes de delegar, o pídelo sin `cwd` para que trabaje en la tuya", dir.display())));
    }
    if let Some(roots) = roots {
        let roots = unique_paths(roots.iter().map(|root| real_path(root)).collect());
        if !cwd_allowed(&real_path(&dir), &roots) {
            return Err(bad_request(format!(
                "la carpeta «{}» está fuera del proyecto de esta conversación: pídelo sin `cwd` para que trabaje en la tuya",
                dir.display()
            )));
        }
    }
    Ok(Some(dir))
}

fn cwd_allowed(dir: &Path, roots: &[PathBuf]) -> bool {
    cwd_within(dir, roots)
        || git_common_dir(dir).is_some_and(|common| roots.iter().any(|root| git_common_dir(root).as_ref() == Some(&common)))
}

/// ¿`dir` es `folder` o está dentro de ella, componente a componente? Con las rutas ya
/// resueltas es `starts_with`; si alguna no se pudo canonicalizar (no existe), en macOS y
/// Windows se compara sin distinguir mayúsculas, el mismo criterio que `workspaces::same`
/// (ahí los sistemas de archivos no distinguen), y en los demás, exacto.
fn path_within(dir: &Path, folder: &Path) -> bool {
    if dir == folder || dir.starts_with(folder) {
        return true;
    }
    if !(cfg!(target_os = "macos") || cfg!(windows)) {
        return false;
    }
    let mut dir_parts = dir.components();
    for part in folder.components() {
        match dir_parts.next() {
            Some(head) if head.as_os_str().to_string_lossy().eq_ignore_ascii_case(&part.as_os_str().to_string_lossy()) => {}
            _ => return false,
        }
    }
    true
}

/// El espacio cuya carpeta contiene a `dir` (la carpeta misma o algo dentro de ella); si
/// calzan varios, el de la carpeta más larga. Las rutas van por la de verdad (sin enlaces)
/// cuando existen, como en `cwd_allowed`.
fn espacio_que_contiene<'a>(spaces: &'a [crate::kit::workspaces::Workspace], dir: &Path) -> Option<&'a crate::kit::workspaces::Workspace> {
    let dir = real_path(dir);
    let mut best: Option<(&crate::kit::workspaces::Workspace, usize)> = None;
    for space in spaces {
        for folder in &space.folders {
            let folder = real_path(folder);
            if path_within(&dir, &folder) {
                let depth = folder.components().count();
                if best.is_none_or(|(_, known)| depth > known) {
                    best = Some((space, depth));
                }
            }
        }
    }
    best.map(|(space, _)| space)
}

/// El espacio de algún repositorio del que `dir` es carpeta o worktree: el `.git` común
/// (`git_common_dir`) es el mismo para el repo y sus worktrees administrados, que viven
/// fuera de sus carpetas.
fn espacio_del_repo<'a>(spaces: &'a [crate::kit::workspaces::Workspace], dir: &Path) -> Option<&'a crate::kit::workspaces::Workspace> {
    let common = git_common_dir(dir)?;
    spaces.iter().find(|space| space.folders.iter().any(|folder| git_common_dir(folder).as_ref() == Some(&common)))
}

/// Las rutas sin repetir, en su orden (la carpeta de la conversación suele ser también una del
/// proyecto).
fn unique_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut unique: Vec<PathBuf> = Vec::new();
    for path in paths {
        if !unique.contains(&path) {
            unique.push(path);
        }
    }
    unique
}

/// La ruta de verdad (sin `..` ni enlaces), para comparar carpetas.
fn real_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// La respuesta con su tope, cortada en un límite de carácter.
pub fn clip_reply(text: &str) -> String {
    if text.len() <= MAX_REPLY {
        return text.to_string();
    }
    let mut end = MAX_REPLY;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let read = text[..end].chars().count();
    let total = text.chars().count();
    format!("{}\n\n… (recortado: van {read} de {total} caracteres; sigue con atic_read, offset {read})", &text[..end])
}

/// Un campo corto del despertar: sin `&` ni `<` sueltos.
fn escape_field(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;")
}

/// La respuesta del hijo dentro de `<result>`: queda legible (`Vec<String>` sigue igual) y
/// solo se escapan `&` y los cierres (`</…`), que podrían cortar la etiqueta antes de tiempo.
fn escape_result(text: &str) -> String {
    text.replace('&', "&amp;").replace("</", "&lt;/")
}

/// El mensaje que despierta al padre cuando un hijo termina: una etiqueta propia
/// (`chat::split_subagent_notes` la lee y la vista la dibuja como tarjeta) con una línea
/// legible para el modelo delante.
pub fn wake_message(key: &str, title: &str, backend: &str, role: Option<&str>, status: &str, elapsed: Duration, reply: &str) -> String {
    let reply = if reply.trim().is_empty() { "(no dejó respuesta)" } else { reply };
    let lead = format!("El subagente {key} ({backend}) terminó su turno con estado {status}. Su respuesta va abajo, en result: úsala para seguir con tu tarea.");
    subagent_message(&lead, key, title, backend, role, status, elapsed, reply)
}

/// El «agente» de los avisos que manda la propia app, no un subagente.
const ATIC_NOTICE: &str = "atic";

/// El informe de una fusión para el padre: la misma etiqueta que los avisos de subagentes, para
/// que la vista lo dibuje como una tarjeta («Atic avisó: …») y no como un mensaje del usuario.
fn integration_message(report: &str) -> String {
    let lead = "Atic te avisa de la integración de tus ramas (no es un mensaje del usuario). El informe va abajo, en result: úsalo para seguir con tu tarea.";
    atic_message(lead, "integracion", "Fusión de ramas", report)
}

pub(super) const MODEL_LEAD: &str = "Atic te avisa de un subagente que pediste (no es un mensaje del usuario). Lo de result es lo que pasó: úsalo para seguir con tu tarea.";

/// Un aviso de la propia app para quien delegó.
pub(super) fn atic_message(lead: &str, key: &str, title: &str, report: &str) -> String {
    subagent_message(lead, key, title, ATIC_NOTICE, None, "event", Duration::ZERO, report)
}

/// El mensaje que le avisa al padre que un hijo parece pegado (`stalled`): la misma etiqueta
/// que el despertar, pero el hijo sigue en su turno y `result` es el aviso, no su respuesta.
/// En la etiqueta el estado va como `event`, que la tarjeta ya dibuja como un aviso («Codex
/// avisó: …») y no como un turno terminado.
fn stall_message(key: &str, title: &str, backend: &str, role: Option<&str>, elapsed: Duration, idle: Duration) -> String {
    let minutes = idle.as_secs() / 60;
    let lead = format!("El subagente {key} ({backend}) sigue en su turno, pero lleva {minutes} minutos sin dar señales (estado stalled). Lo de result es un aviso de Atic, no su respuesta.");
    subagent_message(&lead, key, title, backend, role, "event", elapsed,&format!("Lleva {minutes} minutos sin actividad. {HINT_STALLED}"))
}

/// El mensaje que le avisa al padre que un hijo espera un permiso que le toca contestar a él:
/// la misma etiqueta que el despertar, con el permiso (id, herramienta y qué quiere hacer) y
/// qué hacer. Va como `event`: el hijo sigue en su turno.
fn permission_message(key: &str, title: &str, backend: &str, role: Option<&str>, elapsed: Duration, permissions: &[Value], hint: &str) -> String {
    let lead = format!("El subagente {key} ({backend}) espera un permiso y te toca contestarlo a ti (estado permission_required). Lo de result es un aviso de Atic, no su respuesta.");
    let field = |permission: &Value, name: &str| permission.get(name).and_then(Value::as_str).unwrap_or_default().to_string();
    let list = permissions
        .iter()
        .map(|p| format!("- id {} · {} · {} · {}", field(p, "id"), field(p, "tool"), field(p, "description"), field(p, "input")))
        .collect::<Vec<_>>()
        .join("\n");
    subagent_message(&lead, key, title, backend, role, "event", elapsed, &format!("{hint}\n\n{list}"))
}

#[allow(clippy::too_many_arguments)]
fn subagent_message(lead: &str, key: &str, title: &str, backend: &str, role: Option<&str>, status: &str, elapsed: Duration, reply: &str) -> String {
    let role = role.map(str::trim).filter(|r| !r.is_empty()).map(|r| format!("<role>{}</role>\n", escape_field(r))).unwrap_or_default();
    format!(
        "<atic-subagent>\n{lead}\n<session>{key}</session>\n<title>{title}</title>\n<agent>{backend}</agent>\n{role}<status>{status}</status>\n<duration_ms>{ms}</duration_ms>\n<result>\n{reply}\n</result>\n</atic-subagent>",
        title = escape_field(title),
        ms = elapsed.as_millis(),
        reply = escape_result(reply),
    )
}

/// El nombre legible de un proveedor (`codex` → «Codex»).
pub fn agent_label(backend: &str) -> &'static str {
    // Los avisos de la propia app (la fusión de ramas) no vienen de un agente.
    if backend == ATIC_NOTICE {
        return "Atic";
    }
    match backend_cli(backend) {
        Some(Some(cli)) => acp::agent(cli).map_or("Claude", |agent| agent.name),
        _ => "Claude",
    }
}

/// El logo de un proveedor (el de la lista de agentes de la pill), si hay uno.
pub fn agent_logo(backend: &str) -> Option<&'static str> {
    let cli = backend_cli(backend)?.unwrap_or("claude");
    crate::agents::AGENTS.iter().find(|agent| agent.cli == cli).map(|agent| agent.logo)
}

/// El rol para mostrar (`review` → «revisión»), si es uno conocido.
pub fn role_label(role: Option<&str>) -> Option<&'static str> {
    let label = match role_name(role)? {
        "implementación" => crate::i18n::t("pill.code.delegate.roleImplementation"),
        "investigación" => crate::i18n::t("pill.code.delegate.roleResearch"),
        "revisión" => crate::i18n::t("pill.code.delegate.roleReview"),
        "diseño" => crate::i18n::t("pill.code.delegate.roleDesign"),
        _ => crate::i18n::t("pill.code.delegate.roleTest"),
    };
    Some(label)
}

/// Qué herramienta de Atic es una llamada: `mcp__atic__atic_delegate` (Claude),
/// `atic · atic_delegate` (Codex) o el nombre a secas (otros agentes ACP).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DelegateTool {
    Delegate,
    Prompt,
}

impl DelegateTool {
    pub fn of(name: &str) -> Option<Self> {
        let tail = ["__", " · ", "/", ".", ":"].iter().fold(name.trim(), |acc, sep| acc.rsplit(sep).next().unwrap_or(acc)).trim();
        match tail {
            "atic_delegate" => Some(DelegateTool::Delegate),
            "atic_prompt" => Some(DelegateTool::Prompt),
            _ => None,
        }
    }
}

/// Lo que devolvió una llamada a `atic_delegate` o `atic_prompt` (`{"session":"c2",…}`, el
/// `Outcome` de `atic-mcp`), aunque venga con texto alrededor.
pub fn delegate_outcome(result: &str) -> Option<Value> {
    let start = result.find('{')?;
    serde_json::Deserializer::from_str(&result[start..]).into_iter::<Value>().next()?.ok()
}

/// El hijo que abrió una llamada a `atic_delegate`: el `session` de lo que devolvió.
pub fn delegate_session(result: &str) -> Option<String> {
    let value = delegate_outcome(result)?;
    value.get("session").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
}

/// Lo que hace ahora un hijo, para su tarjeta en el padre.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChildState {
    /// La llamada todavía no vuelve: el hijo se está abriendo.
    Starting,
    Working,
    /// Terminó su turno y Atic corre las comprobaciones de su trabajo (`gate.rs`).
    Checking,
    /// Espera un permiso (la herramienta que lo pide).
    Permission(String),
    Done,
    Failed,
    Stopped,
    /// Pedido con el tope de subagentes lleno: arranca solo cuando se libere un cupo.
    Queued,
    /// Creado y sin turno (`atic_spawn` sin `atic_prompt`).
    Idle,
    /// Ya no está entre las conversaciones abiertas (se cerró, o es de otra sesión de Atic).
    Gone,
}

/// El estado de un hijo según su conversación: si espera un permiso, si trabaja y cómo
/// terminó su último turno (`Delegation::last`).
pub fn child_state(busy: bool, permission: Option<&str>, last_status: Option<&str>) -> ChildState {
    if let Some(tool) = permission {
        return ChildState::Permission(tool.to_string());
    }
    if busy {
        return ChildState::Working;
    }
    match last_status {
        Some("failed") => ChildState::Failed,
        Some("cancelled") => ChildState::Stopped,
        Some(_) => ChildState::Done,
        None => ChildState::Idle,
    }
}

/// El nombre de la herramienta que pide un permiso, para «pide permiso: Bash».
pub fn permission_tool(permission: &super::chat::Permission) -> String {
    [permission.display_name.as_deref(), permission.title.as_deref(), Some(permission.tool.as_str())]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|name| !name.is_empty())
        .map_or_else(|| crate::i18n::t("pill.code.delegate.toolFallback").to_string(), str::to_string)
}

/// Los textos para `appendSystemPrompt`, juntos; `None` si no hay ninguno.
pub fn join_prompts(parts: &[String]) -> Option<String> {
    let parts: Vec<&str> = parts.iter().map(|p| p.trim()).filter(|p| !p.is_empty()).collect();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// El primer mensaje de una sesión ACP nueva, con las instrucciones delante (ACP no
/// tiene prompt de sistema).
pub fn with_guide(text: &str) -> String {
    with_instructions(DELEGATION_GUIDE, text)
}

/// El mensaje con `instructions` delante (lo que `without_guide` le quita).
pub fn with_instructions(instructions: &str, text: &str) -> String {
    format!("<instrucciones_de_atic>\n{instructions}\n</instrucciones_de_atic>\n\n<pedido_del_usuario>\n{text}\n</pedido_del_usuario>")
}

/// Lo que un agente ACP recibe delante de su primer mensaje (no tiene prompt de sistema):
/// las carpetas del proyecto si son varias, como a Claude, y la guía para delegar si
/// tiene las herramientas. `None` si no hay nada que decirle.
pub fn acp_instructions(can_delegate: bool, folders: &[String]) -> Option<String> {
    let mut parts = Vec::new();
    if folders.len() > 1 {
        parts.push(format!("Este proyecto tiene varias carpetas; puedes leer y editar en todas, y delegar en cualquiera de ellas:\n{}", folders.join("\n")));
    }
    if can_delegate {
        parts.push(DELEGATION_GUIDE.to_string());
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// El mensaje sin las instrucciones de `with_guide` (al rearmar el chat desde el daemon).
pub fn without_guide(text: &str) -> &str {
    if !text.starts_with("<instrucciones_de_atic>") {
        return text;
    }
    text.split_once("<pedido_del_usuario>\n")
        .and_then(|(_, rest)| rest.strip_suffix("\n</pedido_del_usuario>"))
        .unwrap_or(text)
}

/// Las variables con que `atic-mcp` sabe quién lo llama y a qué hub hablar: ninguna config del
/// proyecto las pisa.
fn is_reserved_env(name: &str) -> bool {
    matches!(name, "ATIC_SESSION" | "ATIC_DELEGATE_DEPTH" | "ATIC_ROOT" | "ATIC_HUB_TOKEN" | "ATIC_HUB_JSON")
}

/// Las variables con que `atic-mcp` dice quién lo llama. El hub solo se fía del token
/// (`hub::session_token`); las otras tres quedan para un hub viejo y para el diagnóstico.
/// Más las del entorno preparado del worktree (fase 5): el hijo las hereda en su servidor
/// MCP. Nunca pisan las cuatro de arriba.
fn mcp_env(key: &str, delegation: Option<&Delegation>, token: Option<String>) -> Vec<(String, String)> {
    let depth = delegation.map_or(0, |d| d.depth);
    let root = delegation.map_or_else(|| key.to_string(), |d| d.root.clone());
    let mut env = vec![
        ("ATIC_SESSION".to_string(), key.to_string()),
        ("ATIC_DELEGATE_DEPTH".to_string(), depth.to_string()),
        ("ATIC_ROOT".to_string(), root),
    ];
    if let Some(work) = delegation.and_then(|d| d.worktree.as_ref()) {
        for (name, value) in &work.env_extra {
            if !is_reserved_env(name) && !env.iter().any(|(known, _)| known == name) {
                env.push((name.clone(), value.clone()));
            }
        }
    }
    env.extend(token.map(|token| ("ATIC_HUB_TOKEN".to_string(), token)));
    env
}

/// Las variables con que un `atic-mcp` cualquiera que lance el agente se identifica como
/// esta conversación (el de su configuración global, por ejemplo).
pub fn caller_env(key: &str, delegation: Option<&Delegation>) -> Vec<(String, String)> {
    mcp_env(key, delegation, hub::session_token(key)).into_iter().filter(|(name, _)| is_reserved_env(name)).chain(hub::build_env()).collect()
}

/// `atic-mcp --delegate` en los dos formatos: Claude (un mapa por nombre, `env` como
/// objeto) y ACP (una lista, `env` como pares).
fn server_specs(exe: &Path, env: &[(String, String)]) -> (Value, Value) {
    let as_map: serde_json::Map<String, Value> = env.iter().map(|(name, value)| (name.clone(), json!(value))).collect();
    let as_pairs: Vec<Value> = env.iter().map(|(name, value)| json!({ "name": name, "value": value })).collect();
    let claude = json!({ SERVER: { "type": "stdio", "command": exe, "args": ["--delegate"], "env": as_map } });
    let acp = json!([{ "name": SERVER, "command": exe, "args": ["--delegate"], "env": as_pairs }]);
    (claude, acp)
}

/// El servidor para delegar de una conversación, si `atic-mcp` está instalado.
pub fn mcp_servers(key: &str, delegation: Option<&Delegation>) -> Option<(Value, Value)> {
    let exe = crate::agents_settings::mcp_binary()?;
    let mut env = mcp_env(key, delegation, hub::session_token(key));
    env.extend(hub::build_env());
    Some(server_specs(&exe, &env))
}

/// Las variables del entorno preparado como objeto, para mandarlas en
/// `params["env"]` al abrir la sesión del hijo (`ensure_live` en `mod.rs`): en
/// `agent.mjs` se suman al proceso del agente. Hoy viajan en su servidor MCP
/// (`mcp_env`); esto es el gancho para que lleguen también a su shell.
pub fn worktree_session_env(delegation: Option<&Delegation>) -> Value {
    let mut env = serde_json::Map::new();
    if let Some(work) = delegation.and_then(|d| d.worktree.as_ref()) {
        for (name, value) in &work.env_extra {
            if !is_reserved_env(name) {
                env.insert(name.clone(), Value::String(value.clone()));
            }
        }
    }
    Value::Object(env)
}

/// Suma el servidor a los `mcpServers` de Claude y lo deja pasar sin preguntar: sus
/// herramientas no dan más permisos que los de la conversación (el hub le pone techo al
/// modo del hijo y no deja aprobar por el usuario).
pub fn add_claude_mcp(params: &mut Value, servers: &Value) {
    let mut merged = params.get("mcpServers").and_then(Value::as_object).cloned().unwrap_or_default();
    for (name, spec) in servers.as_object().into_iter().flatten() {
        merged.insert(name.clone(), spec.clone());
    }
    params["mcpServers"] = Value::Object(merged);
    let mut allowed = params.get("allowedTools").and_then(Value::as_array).cloned().unwrap_or_default();
    let tool = json!(format!("mcp__{SERVER}"));
    if !allowed.contains(&tool) {
        allowed.push(tool);
    }
    params["allowedTools"] = Value::Array(allowed);
}

/// Las primeras palabras de un encargo, para el título del hijo.
pub(super) fn first_words(text: &str) -> String {
    const WORDS: usize = 6;
    const CHARS: usize = 48;
    let words: Vec<&str> = text.split_whitespace().take(WORDS).collect();
    let mut title = words.join(" ");
    if title.chars().count() > CHARS {
        title = title.chars().take(CHARS).collect::<String>() + "…";
    } else if text.split_whitespace().count() > WORDS {
        title.push('…');
    }
    title
}

fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        text.chars().take(max).collect::<String>() + "…"
    }
}

/// ¿La tarea `key` es de `caller`: la delegó él, o uno de sus hijos…? `delegation_of` da,
/// de cada conversación delegada, su padre y si se pidió desde fuera de Atic Code. Quien
/// pide con el token de `hub.json` solo es dueño de lo que cuelga de un pedido de fuera.
fn owns(caller: &Caller, key: &str, delegation_of: impl Fn(&str) -> Option<(String, bool)>) -> bool {
    let mut current = key.to_string();
    for _ in 0..8 {
        let Some((parent, external)) = delegation_of(&current) else { return false };
        let theirs = match caller {
            Caller::Session(owner) => !external && parent == *owner,
            Caller::External => external,
        };
        if theirs {
            return true;
        }
        current = parent;
    }
    false
}

/// ¿Ve `caller` la conversación `key` en `/v1/sessions`? Una conversación se ve a sí misma y
/// a lo que delegó (sus hijos y nietos); desde fuera, solo lo que se pidió desde fuera. Lo
/// mismo que puede manejar (`owns`), más ella misma.
fn sees(caller: &Caller, key: &str, delegation_of: impl Fn(&str) -> Option<(String, bool)>) -> bool {
    matches!(caller, Caller::Session(own) if own == key) || owns(caller, key, delegation_of)
}

/// La respuesta de cada pedido sobre un hijo (`Outcome` de `atic-mcp`).
/// El orden de un modelo de OpenCode para un subagente: Go, Zen gratis, claves propias, Zen de pago.
fn opencode_rank(id: &str) -> u8 {
    match id.split_once('/').map_or("", |(p, _)| p) {
        "opencode-go" => 0,
        "opencode" if id.ends_with("-free") => 1,
        "opencode" => 3,
        _ => 2,
    }
}

/// El proveedor de un modelo de OpenCode y qué pide para responder.
fn opencode_needs(id: &str) -> (&str, &'static str) {
    let provider = id.split_once('/').map_or("", |(p, _)| p);
    let needs = match provider {
        "opencode-go" => "opencode-go-subscription",
        "opencode" if id.ends_with("-free") => "free",
        "opencode" => "opencode-zen-balance",
        _ => "provider-key",
    };
    (provider, needs)
}

/// El modelo pedido para un hijo de OpenCode, con su proveedor: `opencode/X` (Zen de pago)
/// pasa a `opencode-go/X` si está, y `X` sin proveedor toma el mejor que lo tenga.
fn prefer_subscription(model: &str, available: &[&str]) -> String {
    match model.split_once('/') {
        Some(("opencode", rest)) if !model.ends_with("-free") => {
            let go = format!("opencode-go/{rest}");
            if available.contains(&go.as_str()) { go } else { model.to_string() }
        }
        Some(_) => model.to_string(),
        None => available
            .iter()
            .filter(|id| id.split_once('/').is_some_and(|(_, m)| m.eq_ignore_ascii_case(model)))
            .min_by_key(|id| opencode_rank(id))
            .map_or(model.to_string(), |id| id.to_string()),
    }
}

/// El modelo con que parte un hijo de OpenCode: el pedido (`prefer_subscription`) o, si su
/// cuenta no responde, el mismo por otra que sí. `None` si ninguna responde.
fn opencode_model(model: &str, ids: &[&str], subs: &[super::subscriptions::Sub]) -> Option<String> {
    let model = prefer_subscription(model, ids);
    if super::subscriptions::model_usable(&model, subs) {
        return Some(model);
    }
    // Lo desactivó el usuario: no se cuela por otra cuenta.
    if super::subscriptions::is_disabled(&model) {
        return None;
    }
    let name = model.split_once('/').map_or(model.as_str(), |(_, m)| m);
    ids.iter()
        .filter(|id| id.split_once('/').is_some_and(|(_, m)| m == name) && super::subscriptions::model_usable(id, subs))
        .min_by_key(|id| opencode_rank(id))
        .map(|id| id.to_string())
}

/// El modo vigente y los predeterminados para delegar (`selection` en `/v1/models`): sin
/// `selection`, vale orquestador. Los consumidores viejos ignoran el campo.
fn selection_json(prefs: &ModelPrefs) -> Value {
    let mode = match prefs.mode {
        ModelMode::Orchestrator => "orchestrator",
        ModelMode::Configured => "configured",
        ModelMode::Single => "single",
    };
    json!({ "mode": mode, "single": prefs.single, "by_role": prefs.by_role, "by_kind": prefs.by_kind })
}

/// La conversación con que empezó la cadena de `chat` (ella misma si nadie la delegó).
fn root_of(chat: &Chat) -> String {
    chat.delegation.as_ref().map_or_else(|| chat.key.clone(), |d| d.root.clone())
}

/// Backend/model/effort efectivos para un hijo y, si algún predeterminado no servía, una
/// nota para el orquestador. Pura: las tres cierres dicen si un valor sirve con el backend
/// efectivo. Lo explícito siempre gana y sus errores los da el hub; lo que vino del
/// predeterminado y no sirve se ignora (como si estuviera vacío: hereda del padre) con una
/// nota. En modo orquestador el pedido pasa tal cual, sin notas.
fn apply_model_prefs(
    prefs: &ModelPrefs,
    role: Option<&str>,
    kind: Option<&str>,
    request: &ModelRef,
    parent_backend: &str,
    backend_usable: &dyn Fn(&str) -> bool,
    model_ok: &dyn Fn(&str, &str) -> bool,
    effort_ok: &dyn Fn(&str, &str) -> bool,
) -> (ModelRef, Option<String>) {
    let resolved = prefs.resolve(role, kind, request);
    if prefs.mode == ModelMode::Orchestrator {
        return (resolved, None);
    }
    let mut out = resolved.clone();
    let mut notes = Vec::new();
    // `got` lo puso el predeterminado si el pedido lo traía vacío.
    let from_pref = |wanted: &str, got: &str| wanted.trim().is_empty() && !got.trim().is_empty();
    if from_pref(&request.backend, &resolved.backend) && !backend_usable(resolved.backend.trim()) {
        notes.push(format!("predeterminado ignorado: el agente «{}» no está disponible", resolved.backend.trim()));
        out.backend.clear();
    }
    // El modelo y el esfuerzo se validan contra el backend que queda (el suyo o el heredado).
    let backend = if out.backend.trim().is_empty() { parent_backend.to_string() } else { out.backend.trim().to_string() };
    if from_pref(&request.model, &resolved.model) && !model_ok(&backend, resolved.model.trim()) {
        notes.push(format!("predeterminado ignorado: «{}» no tiene el modelo «{}»", backend, resolved.model.trim()));
        out.model.clear();
    }
    if from_pref(&request.effort, &resolved.effort) && !effort_ok(&backend, resolved.effort.trim()) {
        notes.push(format!("predeterminado ignorado: «{}» no tiene el esfuerzo «{}»", backend, resolved.effort.trim()));
        out.effort.clear();
    }
    let note = (!notes.is_empty()).then(|| notes.join("; "));
    (out, note)
}

fn outcome(session: &str, backend: &str, status: &str, text: &str, hint: Option<&str>, elapsed: Duration, permissions: Vec<Value>) -> Value {
    let mut out = json!({ "session": session, "backend": backend, "status": status, "text": text, "hint": hint, "elapsed_s": elapsed.as_secs() });
    if !permissions.is_empty() {
        out["permissions"] = Value::Array(permissions);
    }
    out
}

/// Los permisos que el hijo tiene esperando, como los lee `atic-mcp`.
fn pending_permissions(chat: &Chat) -> Vec<Value> {
    chat.permissions
        .iter()
        .map(|p| {
            let description = p.description.clone().or_else(|| p.title.clone()).unwrap_or_default();
            json!({ "id": p.request_id, "tool": p.tool, "description": description, "input": clip_chars(&p.input.to_string(), MAX_INPUT) })
        })
        .collect()
}

/// El trozo de `text` que pide `atic_read`: `limit` caracteres desde `offset` (contados en
/// caracteres, como el aviso de `clip_reply`), y desde dónde seguir (`next_offset`, `null`
/// al llegar al final).
fn read_slice(session: &str, backend: &str, text: &str, offset: usize, limit: Option<usize>) -> Value {
    let limit = limit.unwrap_or(READ_DEFAULT).clamp(1, READ_MAX);
    let total = text.chars().count();
    let chunk: String = text.chars().skip(offset).take(limit).collect();
    let end = offset.saturating_add(chunk.chars().count());
    json!({
        "session": session,
        "backend": backend,
        "offset": offset.min(total),
        "text": chunk,
        "total": total,
        "next_offset": (end < total).then_some(end),
    })
}

fn wait_for(seconds: Option<u64>) -> u64 {
    seconds.unwrap_or(hub::WAIT_DEFAULT).clamp(1, hub::WAIT_MAX)
}

fn bad_request(message: impl Into<String>) -> HubFault {
    HubFault::new("bad_request", message)
}

fn parse<T: for<'de> Deserialize<'de>>(body: Value) -> Result<T, HubFault> {
    serde_json::from_value(body).map_err(|e| bad_request(format!("el cuerpo no tiene la forma esperada: {e}")))
}

fn blurb(backend: &str) -> &'static str {
    match backend {
        "claude" => "Claude Code (Anthropic): el agente por defecto de Atic Code.",
        "codex" => "Codex (OpenAI), por su app-server.",
        "opencode" => "OpenCode: agente abierto con modelos de varios proveedores.",
        "cursor" => "Cursor Agent: el agente de Cursor por línea de comandos.",
        "grok" => "Grok Agent (xAI).",
        "antigravity" => "Antigravity (Google), el sucesor de Gemini CLI: modelos Gemini y otros.",
        _ => "",
    }
}

// --- Cuerpos de los pedidos -------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct DelegateBody {
    backend: Option<String>,
    cwd: Option<String>,
    text: String,
    permission_mode: Option<String>,
    model: Option<String>,
    /// Cuánto razona el hijo: uno de los `efforts` de `/v1/models`.
    effort: Option<String>,
    label: Option<String>,
    /// Quién dice ser y a qué profundidad: solo se le cree a quien pide desde fuera.
    parent: Option<String>,
    depth: u64,
    wait_s: Option<u64>,
    mode: Option<String>,
    role: Option<String>,
    /// Cómo va a trabajar el hijo con backend `auto` (`plan`, `patch`, `review`, `apply`):
    /// refina los predeterminados del modo vigente. Con un backend explícito se ignora.
    kind: Option<String>,
    /// Aislamiento pedido (`worktree` o `shared`); sin valor, según el rol.
    isolation: Option<String>,
    /// Rutas que el hijo declara poseer (para avisar choques con sus hermanos).
    owns: Option<Vec<String>>,
    /// Rama o commit de partida del worktree; sin valor, el HEAD del padre.
    base: Option<String>,
    /// Conservar el worktree al cerrar, sin tocarlo.
    keep: Option<bool>,
    /// Integración pedida (`manual` o `auto`); la fusión es de otra fase.
    integrate: Option<String>,
    /// Id de la cuenta del proveedor (fase B2): sin valor, la del padre si es
    /// el mismo proveedor, si no la del proyecto o la predeterminada.
    account: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct PromptBody {
    session: String,
    text: String,
    wait_s: Option<u64>,
    mode: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct WaitBody {
    session: String,
    wait_s: Option<u64>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SessionBody {
    session: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct PermissionBody {
    session: String,
    permission_id: Option<String>,
    decision: String,
    /// Con `deny`: lo que quien delegó le dice al subagente (su respuesta a una pregunta).
    message: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ReadBody {
    session: String,
    /// Desde qué carácter de la respuesta; sin valor, desde el principio.
    offset: Option<usize>,
    /// Cuántos caracteres, hasta `READ_MAX`.
    limit: Option<usize>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RenameBody {
    session: String,
    label: String,
}

// --- Aislamiento en worktrees ------------------------------------------------------------

// Lo validado de `isolation`/`owns`/`base`/`keep`/`integrate` en el cuerpo de
// `/v1/delegate` (y `/v1/spawn`, que comparten `DelegateBody`).
fn parse_isolate_opts(request: &DelegateBody) -> Result<IsolateOpts, HubFault> {
    let isolation = match request.isolation.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(text) => Some(
            Isolation::parse(text).ok_or_else(|| bad_request(format!("`isolation` es «{text}»: usa «worktree» o «shared»")))?,
        ),
    };
    let integrate = match request.integrate.as_deref().map(str::trim) {
        None | Some("") => Integrate::Manual,
        Some(text) => Integrate::parse(text).ok_or_else(|| bad_request(format!("`integrate` es «{text}»: usa «manual» o «auto»")))?,
    };
    let mut owns = Vec::new();
    if let Some(declared) = request.owns.as_ref() {
        for own in declared {
            let own = own.trim();
            if own.is_empty() {
                return Err(bad_request("`owns` trae una ruta vacía: quítala o escribe la ruta que declara el hijo"));
            }
            owns.push(own.to_string());
        }
    }
    let base = request.base.as_deref().map(str::trim).filter(|base| !base.is_empty()).map(str::to_string);
    Ok(IsolateOpts { isolation, owns, base, keep: request.keep.unwrap_or(false), integrate })
}

/// Lo decidido para un hijo: aislamiento o carpeta compartida (con su aviso).
#[derive(Debug)]
enum IsolatePlan {
    Worktree,
    Shared { note: Option<String> },
}

/// Aislamiento explícito o por defecto según el rol. Un `cwd` dentro del repo no cambia nada:
/// el hijo aislado arranca en esa misma subcarpeta, pero de su worktree.
fn plan_isolation(opts: &IsolateOpts, role: Option<&str>) -> Result<IsolatePlan, HubFault> {
    match opts.isolation {
        Some(Isolation::Worktree) => Ok(IsolatePlan::Worktree),
        Some(Isolation::Shared) => {
            let note = child_worktree::edits_by_default(role)
                .then(|| "compartes la carpeta con tu padre: coordinen los archivos para no pisarse".to_string());
            Ok(IsolatePlan::Shared { note })
        }
        None if child_worktree::edits_by_default(role) => Ok(IsolatePlan::Worktree),
        None => Ok(IsolatePlan::Shared { note: None }),
    }
}

/// Avisos de `owns` solapados con los hermanos vivos del mismo padre.
fn overlap_warnings(chats: &[Chat], queued: &[(String, String)], parent: &str, owns: &[String]) -> Vec<String> {
    if owns.is_empty() {
        return Vec::new();
    }
    let siblings: Vec<(String, Vec<String>)> = chats
        .iter()
        .filter(|c| c.delegation.as_ref().is_some_and(|d| d.parent == parent))
        .filter(|c| c.live || queued.iter().any(|(key, _)| key == &c.key))
        .filter_map(|c| c.delegation.as_ref().map(|d| (c.key.clone(), d.owns.clone())))
        .collect();
    child_worktree::overlap_notes(owns, &siblings)
}

/// Los hijos de `parent` que esperan cupo en la cola.
fn queued_of(chats: &[Chat], queued: &[(String, String)], parent: &str) -> Vec<String> {
    queued
        .iter()
        .map(|(key, _)| key)
        .filter(|key| chats.iter().any(|c| c.key == **key && c.delegation.as_ref().is_some_and(|d| d.parent == parent)))
        .cloned()
        .collect()
}

// --- Git de los worktrees, fuera del hilo ------------------------------------------------

/// ¿Trabaja esta conversación en el worktree `path`?
fn works_in(chat: &Chat, path: &Path) -> bool {
    chat.delegation.as_ref().and_then(|d| d.worktree.as_ref()).is_some_and(|work| work.path == path)
}

/// Quita en segundo plano un worktree que nadie alcanzó a usar (conservador, como siempre).
fn drop_worktree(work: ChildWorktree, cx: &mut Context<CodeView>) {
    cx.background_executor()
        .spawn(async move {
            let _ = child_worktree::cleanup_child(&work);
        })
        .detach();
}

/// La respuesta de `atic_close` según cómo quedó su worktree.
fn closed_reply(mut closed: Value, path: &Path, cleanup: child_worktree::Cleanup) -> Value {
    match cleanup {
        child_worktree::Cleanup::Removed { branch, branch_deleted } => {
            tracing::debug!(branch = %branch, branch_deleted = branch_deleted, "atic code: worktree del subagente borrado");
        }
        child_worktree::Cleanup::Kept { reason } => {
            closed["note"] = json!(format!("se conserva su worktree en «{}»: {}", path.display(), reason));
        }
    }
    closed
}

/// Lo que se sabe de un hijo sin tocar git, para armar su fila de `/v1/worktrees`.
struct FilaWorktree {
    session: String,
    backend: String,
    role: Option<String>,
    worktree: Option<ChildWorktree>,
    en_conflicto: bool,
    descartado: bool,
    /// La rama de integración de su padre.
    rama: String,
}

fn fila_worktree(parent: &str, chat: &Chat) -> FilaWorktree {
    let (backend, role) = chat.delegation.as_ref().map(|d| (d.backend.clone(), d.role.clone())).unwrap_or_default();
    FilaWorktree {
        session: chat.key.clone(),
        backend,
        role,
        worktree: chat.delegation.as_ref().and_then(|d| d.worktree.clone()),
        en_conflicto: integrate::conflicto_de(parent, &chat.key).is_some(),
        descartado: integrate::is_discarded(parent, &chat.key),
        rama: integrate::foto(parent).map(|foto| foto.rama).unwrap_or_else(|| integrate::rama_integracion(parent)),
    }
}

/// Una fila de `/v1/worktrees`: siempre contesta, aunque git no responda (ahí el estado es
/// `ilegible`). Bloqueante: es git.
fn vista_worktree(fila: &FilaWorktree) -> Value {
    let mut vista = json!({ "session": fila.session, "backend": fila.backend, "role": fila.role });
    let Some(trabajo) = fila.worktree.as_ref() else {
        vista["status"] = json!(integrate::Estado::Compartido.nombre());
        vista["integrated"] = json!(false);
        return vista;
    };
    vista["branch"] = json!(trabajo.branch);
    vista["path"] = json!(trabajo.path);
    vista["base"] = json!(trabajo.base_commit);
    let fusionado = worktrees::branch_exists(&trabajo.repo_root, &fila.rama).unwrap_or(false)
        && worktrees::is_ancestor(&trabajo.repo_root, &trabajo.branch, &fila.rama).unwrap_or(false);
    match worktrees::status(&trabajo.path, &trabajo.base_commit) {
        Err(error) => {
            vista["status"] = json!(integrate::Estado::Ilegible.nombre());
            vista["note"] = json!(format!("no pude leer su worktree: {error}"));
            vista["integrated"] = json!(fusionado);
        }
        Ok(estado) => {
            let archivos: Vec<Value> = estado
                .changed
                .iter()
                .map(|cambio| {
                    json!({ "path": cambio.path.to_string_lossy().replace('\\', "/"), "added": cambio.added, "removed": cambio.removed })
                })
                .collect();
            vista["ahead"] = json!(estado.ahead);
            vista["behind"] = json!(estado.behind);
            vista["files_changed"] = json!(archivos);
            vista["status"] = json!(integrate::estado_de(estado.dirty, fusionado, fila.en_conflicto, fila.descartado).nombre());
            vista["integrated"] = json!(fusionado);
        }
    }
    vista
}

/// Lo de `/v1/integration` que se sabe sin tocar git.
struct PedidoIntegracion {
    parent: String,
    rama: String,
    repo: Option<PathBuf>,
    base: Option<String>,
    ruta: Option<PathBuf>,
    /// Sus hijos con worktree y sin descartar: sesión, rama y si ya terminó.
    hijos: Vec<(String, String, bool)>,
    conflictos: Vec<Value>,
    descartados: Vec<String>,
}

/// El informe de la integración. Bloqueante: es git.
fn informe_integracion(pedido: PedidoIntegracion) -> Value {
    let PedidoIntegracion { parent, rama, repo, base, ruta, hijos, conflictos, descartados } = pedido;
    let existe = repo.as_ref().is_some_and(|repo| worktrees::branch_exists(repo, &rama).unwrap_or(false));
    let mut fusionados = Vec::new();
    let mut pendientes = Vec::new();
    for (sesion, propia, terminado) in hijos {
        let fusionado = existe && repo.as_ref().is_some_and(|repo| worktrees::is_ancestor(repo, &propia, &rama).unwrap_or(false));
        if fusionado {
            fusionados.push(sesion);
        } else if terminado {
            pendientes.push(sesion);
        }
    }
    let (adelante, atras) = match (ruta.as_ref().filter(|ruta| ruta.is_dir()), base.as_ref()) {
        (Some(ruta), Some(base)) => worktrees::status(ruta, base).map(|estado| (Some(estado.ahead), Some(estado.behind))).unwrap_or((None, None)),
        _ => (None, None),
    };
    let mut respuesta = json!({
        "parent": parent,
        "integration_branch": rama,
        "worktree": ruta,
        "repo": repo,
        "merged": fusionados,
        "pending": pendientes,
        "conflicts": conflictos,
        "discarded": descartados,
        "ahead": adelante,
        "behind": atras,
    });
    if !existe {
        respuesta["note"] = json!("todavía no hay rama de integración: fusiona con atic_integrate");
    }
    respuesta
}

/// Un hijo pedido en `/v1/discard`.
struct PorDescartar {
    sesion: String,
    padre: String,
    trabajo: Option<ChildWorktree>,
    /// La rama de integración de su padre.
    rama: String,
}

#[derive(Clone, Copy)]
struct OpcionesDescarte {
    borrar_rama: bool,
    quitar_worktree: bool,
    fuerza: bool,
}

impl OpcionesDescarte {
    fn borra(self) -> bool {
        self.borrar_rama || self.quitar_worktree
    }
}

/// El git de `/v1/discard`. Primero se mira todo: con trabajo sin fusionar y sin `force`, no se
/// toca nada. Nada es `--force` sin confirmación. Bloqueante.
fn descartar(pendientes: &[PorDescartar], opciones: OpcionesDescarte) -> Result<Value, HubFault> {
    let mut frenados = Vec::new();
    for pendiente in pendientes {
        let Some(trabajo) = pendiente.trabajo.as_ref() else {
            continue;
        };
        let lock = child_worktree::repo_lock(&trabajo.repo_root);
        let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let sin = integrate::sin_fusionar(&trabajo.repo_root, trabajo, Some(&pendiente.rama))
            .map_err(|motivo| HubFault::new("worktree_failed", format!("no pude revisar «{}»: {motivo}", pendiente.sesion)))?;
        if !opciones.borra() {
            continue;
        }
        if let integrate::Descarte::FaltaConfirmacion(motivo) = integrate::puede_descartar(sin.sucio, sin.por_delante, sin.fusionado, opciones.fuerza) {
            frenados.push(format!("{} ({motivo})", pendiente.sesion));
        }
    }
    if !frenados.is_empty() {
        let mut fault = HubFault::new(
            "needs_confirm",
            format!(
                "no toqué nada: {} tiene trabajo sin fusionar. Pasa `force: true` para borrarlo igual, o fusiona antes con atic_integrate",
                frenados.join(", ")
            ),
        );
        fault.data = Some(json!({ "sessions": frenados }));
        return Err(fault);
    }
    let mut descartados = Vec::new();
    let mut quitados = Vec::new();
    let mut borradas = Vec::new();
    let mut errores = Vec::new();
    for pendiente in pendientes {
        descartados.push(pendiente.sesion.clone());
        let Some(trabajo) = pendiente.trabajo.as_ref() else {
            continue;
        };
        let lock = child_worktree::repo_lock(&trabajo.repo_root);
        let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if opciones.quitar_worktree {
            match worktrees::remove_worktree(&trabajo.repo_root, &trabajo.path, opciones.fuerza) {
                Ok(()) => quitados.push(pendiente.sesion.clone()),
                Err(error) => errores.push(json!({ "session": pendiente.sesion, "error": format!("no pude quitar su worktree: {error}") })),
            }
        }
        if opciones.borrar_rama {
            match worktrees::delete_branch(&trabajo.repo_root, &trabajo.branch, opciones.fuerza) {
                Ok(()) => borradas.push(pendiente.sesion.clone()),
                Err(error) => errores.push(json!({ "session": pendiente.sesion, "error": format!("no pude borrar su rama: {error}") })),
            }
        }
    }
    Ok(json!({ "discarded": descartados, "worktrees_removed": quitados, "branches_deleted": borradas, "errors": errores }))
}

// --- Atic Code ---------------------------------------------------------------------------

/// Lo pedido a `/v1/worktrees`: qué sesiones mostrar. Vacío = todas las que delegué.
#[derive(Deserialize, Default)]
#[serde(default)]
struct WorktreesBody {
    sessions: Option<Vec<String>>,
}

/// Lo pedido a `/v1/integrate`: qué fusionar. `sessions` vacío = todos los
/// terminados sin fusionar, en orden de término.
#[derive(Deserialize, Default)]
#[serde(default)]
struct IntegrateBody {
    sessions: Option<Vec<String>>,
    message: Option<String>,
    resolve_conflicts: Option<bool>,
}

/// Lo pedido a `/v1/integration`: de qué padre. Vacío = quien pide.
#[derive(Deserialize, Default)]
#[serde(default)]
struct IntegrationStatusBody {
    parent: Option<String>,
}

/// Lo pedido a `/v1/discard`. `force` confirma borrar con trabajo sin
/// fusionar (sin él, se niega y se explica).
#[derive(Deserialize, Default)]
#[serde(default)]
struct DiscardBody {
    sessions: Vec<String>,
    delete_branch: Option<bool>,
    remove_worktree: Option<bool>,
    force: Option<bool>,
}

impl CodeView {
    /// Se engancha al hub de la pill y atiende sus pedidos de delegación en el hilo de la ventana.
    pub(super) fn start_hub(&mut self, cx: &mut Context<Self>) {
        self.quota_start(cx);
        // Worktrees de subagentes que quedaron sin hijo (la pill se cerró sin
        // ellos): se avisan una vez, no se borran solos. Con espera para que
        // las conversaciones retomadas ya estén de vuelta.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_secs(30)).await;
            let _ = this.update(cx, |view, cx| view.note_orphan_worktrees(cx));
        })
        .detach();
        let Some((link, mut calls)) = hub::attach_code() else {
            return;
        };
        self.delegate_hub = Some(link);
        self.review_recover(cx);
        cx.spawn(async move |this, cx| {
            while let Some(call) = calls.next().await {
                if this.update(cx, |view, cx| view.hub_call(call, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn hub_call(&mut self, call: HubCall, cx: &mut Context<Self>) {
        let HubCall { caller, method, path, query, body, reply } = call;
        let answer = match path.as_str() {
            "/v1/agents" => {
                self.quota_hub_agents(self.hub_agents(), caller, reply, cx);
                return;
            }
            "/v1/models" => Some(self.hub_models(query.get("backend").map(String::as_str).unwrap_or("claude"))),
            "/v1/sessions" => Some(Ok(self.hub_sessions(&caller, query.get("backend").map(String::as_str)))),
            "/v1/delegate" => {
                self.hub_delegate(body, &caller, reply, cx);
                cx.notify();
                return;
            }
            "/v1/prompt" => {
                self.hub_prompt(body, &caller, reply, cx);
                cx.notify();
                return;
            }
            "/v1/wait" => {
                self.hub_wait(body, &caller, reply, cx);
                return;
            }
            "/v1/cancel" => Some(self.hub_cancel(body, &caller, cx)),
            "/v1/close" => {
                self.hub_close(body, &caller, reply, cx);
                cx.notify();
                return;
            }
            "/v1/permission" => Some(self.hub_permission(body, &caller, cx)),
            "/v1/spawn" => {
                self.hub_spawn(body, &caller, reply, cx);
                cx.notify();
                return;
            }
            "/v1/rename" => Some(self.hub_rename(body, &caller)),
            "/v1/read" => Some(self.hub_read(body, &caller)),
            "/v1/worktrees" => {
                self.hub_worktrees(body, &caller, reply, cx);
                return;
            }
            "/v1/integrate" => {
                self.hub_integrate(body, &caller, reply, cx);
                cx.notify();
                return;
            }
            "/v1/integration" => {
                self.hub_integration_status(body, &caller, reply, cx);
                return;
            }
            "/v1/discard" => {
                self.hub_discard(body, &caller, reply, cx);
                cx.notify();
                return;
            }
            "/v1/check" => {
                self.hub_check(body, &caller, reply, cx);
                return;
            }
            "/v1/request-test" => {
                self.hub_request_test(body, &caller, reply, cx);
                return;
            }
            "/v1/review" => {
                self.hub_review(body, &caller, reply, cx);
                cx.notify();
                return;
            }
            "/v1/app" => {
                self.hub_app(body, &caller, reply, cx);
                return;
            }
            _ => None,
        };
        let answer = answer.unwrap_or_else(|| Err(HubFault::new("not_found", format!("no existe la ruta {method} {path}"))));
        let _ = reply.send(answer);
        cx.notify();
    }

    /// Avisa de los worktrees administrados cuyo hijo ya no está (quedaron de
    /// una pill anterior): purga en segundo plano los ya fusionados y avisa
    /// solo si queda trabajo sin fusionar. Es git y borrar GBs: nunca en el
    /// hilo de la interfaz.
    fn note_orphan_worktrees(&mut self, cx: &mut Context<Self>) {
        // También los anotados bajo conversaciones que aún no se abren, o de otro Atic.
        let live: HashSet<String> = self.chats.iter().map(|c| c.key.clone()).chain(self.recovery.known_keys()).collect();
        let orphans = child_worktree::prune_orphans(&live);
        if orphans.is_empty() {
            return;
        }
        // Rutas con `keep` pedido: la purga no las toca.
        let keep: HashSet<PathBuf> = self
            .chats
            .iter()
            .filter_map(|chat| chat.delegation.as_ref()?.worktree.as_ref())
            .filter(|work| work.keep)
            .map(|work| work.path.clone())
            .collect();
        let scan = cx.background_executor().spawn(async move { child_worktree::cleanup_orphans(orphans, &keep) });
        cx.spawn(async move |this, cx| {
            let report = scan.await;
            let _ = this.update(cx, |view, cx| view.note_orphans_cleaned(report, cx));
        })
        .detach();
    }

    /// Terminó la purga de huérfanos: si no queda trabajo sin fusionar, no se
    /// avisa (lo limpiado ya quedó en el log); si queda, se cuenta lo limpiado
    /// y lo que sigue esperando fusión.
    fn note_orphans_cleaned(&mut self, report: child_worktree::OrphanReport, cx: &mut Context<Self>) {
        if report.kept.is_empty() {
            tracing::info!(cleaned = report.cleaned.len(), "atic code: purga de worktrees huérfanos sin pendientes");
            return;
        }
        let left = report.kept.len();
        for (key, reason) in &report.kept {
            tracing::info!(child = %key, reason = %reason, "atic code: worktree huérfano que sigue esperando fusión");
        }
        let text = if report.cleaned.is_empty() {
            tf("pill.code.worktree.orphansLeft", &[("n", &left.to_string())])
        } else {
            tf("pill.code.worktree.orphansCleaned", &[("cleaned", &report.cleaned.len().to_string()), ("left", &left.to_string())])
        };
        self.show_toast_for(text, 7000, cx);
    }

    /// Las cuentas de un proveedor multicuenta para `atic_list_agents`: la de
    /// siempre primero y luego las extras, con su correo cuando se sabe sin
    /// correr nada (Codex lo trae en su `auth.json`, agy en el llavero).
    fn hub_account_list(&self, provider: super::accounts::AccountProvider) -> Value {
        let implicit_default = !self.configs.accounts.iter().any(|a| a.provider == provider && a.default);
        let mut out = vec![json!({
            "id": "default",
            "name": crate::i18n::t("pill.code.account.implicitName"),
            "email": super::accounts::account_email(provider, &super::accounts::AgentAccount::implicit()),
            "default": implicit_default,
        })];
        for account in self.configs.accounts_for(provider) {
            let name = account.name.trim();
            out.push(json!({
                "id": account.id,
                "name": if name.is_empty() { account.id.clone() } else { name.to_string() },
                "email": super::accounts::account_email(provider, &account),
                "default": account.default,
            }));
        }
        Value::Array(out)
    }

    fn hub_agents(&self) -> Value {
        let mut claude = json!({
            "id": "claude",
            "name": "Claude",
            "available": self.setup.is_none_or(|s| s.node && s.claude),
            "blurb": blurb("claude"),
        });
        if let Some(setup) = self.setup {
            claude["signedIn"] = json!(setup.signed_in);
        }
        if let Some(provider) = super::accounts::AccountProvider::parse("claude") {
            claude["accounts"] = self.hub_account_list(provider);
        }
        let mut agents = vec![claude];
        for agent in &acp::AGENTS {
            let id = backend_of(Some(agent.cli));
            let mut entry = json!({ "id": id, "name": agent.name, "available": self.acp_installed.contains(&agent.cli), "blurb": blurb(id) });
            if let Some(provider) = super::accounts::AccountProvider::parse(id) {
                entry["accounts"] = self.hub_account_list(provider);
            }
            // Con qué cuentas responde: el orquestador elige el modelo según esto.
            if agent.cli == "opencode" {
                entry["subscriptions"] = super::subscriptions::to_json(&super::subscriptions::opencode());
            }
            agents.push(entry);
        }
        json!({ "agents": agents })
    }

    /// `selection` con el filtro de gasto, para que quien delega elija bien a la primera.
    fn hub_selection(&self) -> Value {
        let mut selection = selection_json(&self.configs.model_prefs);
        selection["spend"] = json!(self.configs.model_spend.wire());
        selection["spend_allowed"] = json!(self.configs.model_spend_allowed);
        selection
    }

    /// Los modelos de un agente que ya se conocen (de Claude Code o de la sesión de prueba
    /// del agente ACP); vacío si todavía no se leyeron.
    fn hub_models(&self, backend: &str) -> HubReply {
        let cli = backend_cli(backend).ok_or_else(|| HubFault::new("unknown_backend", format!("no conozco el agente «{backend}»")))?;
        // Los esfuerzos que admite el agente, de menor a mayor: lo que va en `effort` al delegar.
        let efforts: Vec<String> = match cli {
            None => super::config::EFFORTS.iter().map(|(id, _)| id.to_string()).collect(),
            Some(cli) => {
                let mut values: Vec<String> = self
                    .acp_drafts
                    .get(cli)
                    .into_iter()
                    .flat_map(|draft| draft.options.iter().filter(|o| o.category == "thought_level"))
                    .flat_map(|option| option.choices.iter())
                    .filter(|choice| choice.value != "default")
                    .map(|choice| choice.value.clone())
                    .collect();
                values.sort_by_key(|value| super::acp::effort_rank(value));
                values.dedup();
                values
            }
        };
        let models: Vec<Value> = match cli {
            None => self.models.iter().filter(|(id, _)| !id.is_empty()).map(|(id, name)| json!({ "id": id, "name": name })).collect(),
            Some(cli) => {
                let mut ids: Vec<(String, String)> = self
                    .acp_drafts
                    .get(cli)
                    .into_iter()
                    .flat_map(|draft| draft.options.iter().filter(|o| o.category == "model"))
                    .flat_map(|option| option.choices.iter())
                    .map(|choice| (choice.value.clone(), choice.name.clone()))
                    .collect();
                // OpenCode: lo de la suscripción primero (Go), después lo gratis de Zen, las
                // claves propias y al final lo de Zen que cobra saldo. El agente que delega
                // toma el primero que calce: con Zen primero elegía uno sin saldo y fallaba.
                // Y se revisan las suscripciones del usuario: lo que no responde (Go sin cupo,
                // Zen sin saldo) va al final y marcado.
                let subs = if cli == "opencode" { super::subscriptions::opencode() } else { Vec::new() };
                if cli == "opencode" {
                    model_spend::refresh_if_stale();
                    // Con el filtro de gasto, lo gratis primero.
                    let saving = self.configs.model_spend != ModelSpend::Allow;
                    ids.sort_by_key(|(id, _)| (!super::subscriptions::model_usable(id, &subs), saving && !model_spend::is_free(id), opencode_rank(id)));
                }
                let models: Vec<Value> = ids
                    .iter()
                    .map(|(id, name)| {
                        let mut model = json!({ "id": id, "name": name });
                        if cli == "opencode" {
                            let (provider, needs) = opencode_needs(id);
                            model["provider"] = json!(provider);
                            model["requires"] = json!(needs);
                            model["free"] = json!(model_spend::is_free(id));
                            model["available"] = json!(super::subscriptions::model_usable(id, &subs));
                        }
                        model
                    })
                    .collect();
                if cli == "opencode" {
                    return Ok(json!({ "models": models, "efforts": efforts, "subscriptions": super::subscriptions::to_json(&subs), "selection": self.hub_selection() }));
                }
                models
            }
        };
        Ok(json!({ "models": models, "efforts": efforts, "selection": self.hub_selection() }))
    }

    /// Las conversaciones que ve quien pide (`sees`): no las demás del usuario.
    fn hub_sessions(&self, caller: &Caller, backend: Option<&str>) -> Value {
        let delegation_of = |key: &str| self.chats.iter().find(|c| c.key == key).and_then(|c| c.delegation.as_ref()).map(|d| (d.parent.clone(), d.external));
        let sessions: Vec<Value> = self
            .chats
            .iter()
            .filter(|chat| sees(caller, &chat.key, delegation_of))
            .filter(|chat| backend.is_none_or(|b| b == backend_of(chat.acp)))
            .map(|chat| {
                let mut session = json!({ "session": chat.key, "backend": backend_of(chat.acp), "cwd": chat.cwd, "running": chat.busy || chat.delegation.as_ref().is_some_and(Delegation::held), "label": chat.title });
                if let Some(delegation) = &chat.delegation {
                    session["parent"] = json!(delegation.parent);
                    session["role"] = json!(delegation.role);
                }
                session
            })
            .collect();
        json!({ "sessions": sessions })
    }

    /// Una conversación delegada (o error `not_found`).
    fn delegated_mut(&mut self, key: &str) -> Result<&mut Chat, HubFault> {
        self.chats
            .iter_mut()
            .find(|c| c.key == key && c.delegation.is_some())
            .ok_or_else(|| HubFault::new("not_found", format!("no hay una tarea delegada «{key}»")))
    }

    /// ¿La tarea `key` la delegó quien pide (o uno de sus hijos…)?
    fn caller_owns(&self, caller: &Caller, key: &str) -> bool {
        owns(caller, key, |key| self.chats.iter().find(|c| c.key == key).and_then(|c| c.delegation.as_ref()).map(|d| (d.parent.clone(), d.external)))
    }

    /// La tarea delegada `key`, si es de quien pide (`not_found` o `not_your_child`).
    fn owned_mut(&mut self, caller: &Caller, key: &str) -> Result<&mut Chat, HubFault> {
        self.delegated_mut(key)?;
        if !self.caller_owns(caller, key) {
            return Err(HubFault::new("not_your_child", "esa tarea no la delegaste tú"));
        }
        self.delegated_mut(key)
    }

    /// El modo de permisos con que trabaja una conversación, en términos de los de Claude:
    /// el techo de sus hijos y lo que le deja aprobar por ellos.
    /// El modo de quien delegó `child` le deja aprobar el primer permiso que espera.
    fn parent_allows(&self, child: &str) -> bool {
        let Some(chat) = self.chats.iter().find(|c| c.key == child) else { return false };
        let (Some(delegation), Some(permission)) = (chat.delegation.as_ref(), chat.permissions.first()) else { return false };
        if delegation.external {
            return false;
        }
        let Some(parent) = self.chats.iter().find(|c| c.key == delegation.parent) else { return false };
        parent_may_allow(Some(&self.mode_of(parent)), &permission.tool, false)
    }

    pub(super) fn mode_of(&self, chat: &Chat) -> String {
        match chat.acp {
            Some(cli) => acp_mode_as_claude(cli, chat.acp_cfg.mode.as_deref()).to_string(),
            None if super::permissions::allows_all(&chat.key) => "bypassPermissions".to_string(),
            None => chat.delegation.as_ref().and_then(|d| d.permission_mode.clone()).unwrap_or_else(|| self.configs.get(chat.workspace).permission_mode),
        }
    }

    /// El techo de los hijos de una conversación: su modo, o uno que no pregunta si el
    /// usuario dejó que quien delega decida por ellos.
    fn child_ceiling(&self, chat: &Chat) -> String {
        if self.configs.orchestrator_decides {
            "bypassPermissions".to_string()
        } else {
            self.mode_of(chat)
        }
    }

    /// Dónde puede trabajar un hijo de `chat`: su carpeta, las del proyecto y las de fuera que
    /// el usuario le dejó usar (`outside_grants`).
    fn delegate_roots(&self, chat: &Chat) -> Vec<PathBuf> {
        let mut roots = vec![chat.cwd.clone()];
        roots.extend(self.workspaces.get(chat.workspace).into_iter().flat_map(|w| w.folders.iter().cloned()));
        roots.extend(self.outside_grants.iter().filter(|(key, _)| *key == chat.key).map(|(_, dir)| dir.clone()));
        roots
    }

    /// El `cwd` pedido por una conversación, si queda fuera de su proyecto: quién pide, su
    /// proyecto y la carpeta, para preguntarle al usuario (`Ask`) o dejársela sin preguntar
    /// (`Allow`, según el ajuste «Carpetas fuera del proyecto»); o el error si es una que
    /// nunca se da (sensible, o el ajuste es rechazar). `None` si no pidió carpeta, no
    /// existe (lo dice el camino normal) o está permitida.
    fn outside_folder(&self, caller: &Caller, request: &DelegateBody) -> Option<Result<OutsideNeed, HubFault>> {
        let Caller::Session(key) = caller else {
            return None;
        };
        let chat = self.chats.iter().find(|c| &c.key == key)?;
        let dir = request.cwd.as_deref().map(str::trim).filter(|dir| !dir.is_empty()).map(|dir| chat.cwd.join(dir))?;
        if !dir.is_dir() {
            return None;
        }
        let real = real_path(&dir);
        let roots = unique_paths(self.delegate_roots(chat).iter().map(|root| real_path(root)).collect());
        if cwd_allowed(&real, &roots) {
            return None;
        }
        let sensitive = sensitive_dir(&real, crate::paths::home().as_deref());
        match self.configs.outside_folders.action(sensitive) {
            super::config::OutsideAction::Sensitive => Some(Err(bad_request(format!(
                "la carpeta «{}» guarda datos delicados del sistema o del usuario: Atic no delega ahí. Pídelo sin `cwd` o en una carpeta de trabajo",
                real.display()
            )))),
            super::config::OutsideAction::Deny => Some(Err(bad_request(format!(
                "la carpeta «{}» está fuera del proyecto de esta conversación y el ajuste de Atic es no delegar fuera del proyecto: pídelo sin `cwd` o en una carpeta del proyecto",
                real.display()
            )))),
            super::config::OutsideAction::Ask => Some(Ok(OutsideNeed::Ask(key.clone(), chat.workspace, real))),
            super::config::OutsideAction::Allow => Some(Ok(OutsideNeed::Allow(key.clone(), real))),
        }
    }

    /// Le pregunta al usuario, con una tarjeta de permiso en la conversación que delega, si
    /// el hijo puede trabajar en `ask.dir`. Al agente se le contesta ya: `atic-mcp` no espera
    /// más de unos segundos a que arranque un hijo.
    fn ask_outside(&mut self, ask: OutsideAsk, request: &DelegateBody, reply: mpsc::Sender<HubReply>, cx: &mut Context<Self>) {
        let id = format!("{OUTSIDE_PREFIX}{}", OUTSIDE_SEQ.fetch_add(1, Ordering::Relaxed));
        let shown = ask.dir.display().to_string();
        let parent = ask.parent.clone();
        let data = json!({
            "requestId": id,
            "toolName": OUTSIDE_TOOL,
            "input": { "cwd": shown, "encargo": first_words(&request.text) },
            "description": tf("pill.code.permissions.delegateOutsideNote", &[("path", &shown)]),
            "suggestions": [{ "type": "addDirectories", "directories": [shown] }],
        });
        tracing::info!(parent = %parent, dir = %shown, "atic code: delegar fuera del proyecto, se le pregunta al usuario");
        self.outside_asks.insert(id, ask);
        self.incoming(super::sidecar::Incoming::Event { event: "permission".to_string(), key: Some(parent), data }, cx);
        let _ = reply.send(Err(HubFault::new(
            "awaiting_user",
            format!(
                "«{shown}» está fuera del proyecto: Atic le preguntó al usuario si puedes delegar ahí. Si acepta, el subagente arranca solo y su resultado te llega como mensaje. Termina tu turno y no lo vuelvas a pedir."
            ),
        )));
    }

    /// La respuesta del usuario a `ask_outside`. «Permitir» deja la carpeta a esta
    /// conversación y el hijo pregunta antes de actuar; «Permitir siempre» la suma al
    /// proyecto. Rechazar no arranca nada: el agente ya sabe que se le preguntó.
    pub(super) fn answer_outside(&mut self, request_id: &str, result: &Value, cx: &mut Context<Self>) {
        let Some(ask) = self.outside_asks.remove(request_id) else {
            return;
        };
        let allowed = result.get("behavior").and_then(Value::as_str) == Some("allow");
        let always = result.get("updatedPermissions").and_then(Value::as_array).is_some_and(|rules| !rules.is_empty());
        tracing::info!(parent = %ask.parent, dir = %ask.dir.display(), allowed, always, "atic code: respuesta por delegar fuera del proyecto");
        if !allowed {
            return;
        }
        let mut body = ask.body;
        if always && ask.workspace != LOOSE {
            self.workspaces.add_folders(ask.workspace, vec![ask.dir.clone()]);
        } else {
            self.outside_grants.push((ask.parent.clone(), ask.dir.clone()));
            body["permissionMode"] = json!("default");
        }
        // Nadie espera esta respuesta: el resultado le llega al padre como mensaje.
        body["cwd"] = json!(ask.dir);
        body["mode"] = json!("async");
        let (reply, _) = mpsc::channel();
        self.hub_delegate(body, &ask.caller, reply, cx);
    }

    /// El agente, el modelo y el esfuerzo con que partiría un hijo de `parent_cli`: lo pedido
    /// (primero), lo que resulta y la nota de los predeterminados que se ignoraron.
    fn resolve_model(&self, request: &DelegateBody, parent_cli: Option<&'static str>) -> (ModelRef, ModelRef, Option<String>) {
        // Lo pedido para el hijo, más los predeterminados del modo vigente (`selection` en
        // `/v1/models`): lo explícito gana; un predeterminado que no sirve se ignora con una
        // nota en vez de fallar. En modo orquestador (lo de fábrica) el pedido pasa tal cual.
        let req = ModelRef {
            backend: request.backend.as_deref().map(str::trim).filter(|b| !b.is_empty() && *b != "auto").unwrap_or_default().to_string(),
            model: request.model.as_deref().map(str::trim).filter(|m| !m.is_empty()).unwrap_or_default().to_string(),
            effort: request.effort.as_deref().map(str::trim).filter(|e| !e.is_empty()).unwrap_or_default().to_string(),
        };
        let parent_backend = backend_of(parent_cli);
        let backend_usable = |backend: &str| match backend_cli(backend) {
            None => false,
            Some(None) => self.setup.is_none_or(|s| s.node && s.claude),
            Some(Some(cli)) => self.acp_installed.contains(&cli),
        };
        let model_ok = |backend: &str, model: &str| {
            // Claude: el hub no valida el modelo; lo desconocido ya lo filtró el backend.
            let Some(cli) = backend_cli(backend).flatten() else {
                return true;
            };
            let choices: Vec<_> = self
                .acp_drafts
                .get(cli)
                .into_iter()
                .flat_map(|draft| draft.options.iter().filter(|o| o.category == "model"))
                .flat_map(|option| option.choices.iter())
                .collect();
            if cli == "opencode" {
                let ids: Vec<&str> = choices.iter().map(|c| c.value.as_str()).collect();
                return opencode_model(model, &ids, &super::subscriptions::opencode()).is_some();
            }
            // Sin la lista del agente todavía: se acepta, como al pedirlo explícito.
            choices.is_empty() || choices.iter().any(|c| c.value == model || c.name.eq_ignore_ascii_case(model))
        };
        let effort_ok = |backend: &str, effort: &str| match backend_cli(backend).flatten() {
            None => super::config::EFFORTS.iter().any(|(id, _)| id.eq_ignore_ascii_case(effort)),
            Some(cli) => match self.acp_drafts.get(cli) {
                // Sin la lista del agente todavía: se acepta, como al pedirlo explícito.
                None => true,
                Some(draft) => {
                    let choices: Vec<_> =
                        draft.options.iter().filter(|o| o.category == "thought_level").flat_map(|o| o.choices.iter()).collect();
                    if choices.is_empty() {
                        // Sin esfuerzo configurable conocido: vale si tampoco hay opciones.
                        draft.options.is_empty()
                    } else {
                        choices.iter().any(|c| c.value.eq_ignore_ascii_case(effort) || c.name.eq_ignore_ascii_case(effort))
                    }
                }
            },
        };
        let (eff, note) = apply_model_prefs(
            &self.configs.model_prefs,
            request.role.as_deref(),
            request.kind.as_deref(),
            &req,
            parent_backend,
            &backend_usable,
            &model_ok,
            &effort_ok,
        );
        (req, eff, note)
    }

    /// Los modelos que se conocen de un agente ACP y el que tiene puesto.
    fn acp_models(&self, cli: &str) -> (Vec<&str>, Option<&str>) {
        let option = self.acp_drafts.get(cli).and_then(|draft| draft.options.iter().find(|o| o.category == "model"));
        (option.map(|o| o.choices.iter().map(|c| c.value.as_str()).collect()).unwrap_or_default(), option.map(|o| o.current.as_str()))
    }

    /// El filtro de gasto (`ModelSpend`), antes de crear nada: `Ok(None)` deja partir,
    /// `Ok(Some(…))` hay que preguntarle al usuario (agente y modelo), y `Err` no parte.
    /// Pasa lo gratis y lo que el usuario eligió: sus predeterminados, el modelo de quien
    /// delega, los permitidos y el que nombró con `@` en su último mensaje.
    fn model_gate(&self, caller: &Caller, request: &DelegateBody) -> Result<Option<(&'static str, String)>, HubFault> {
        model_spend::refresh_if_stale();
        let policy = self.configs.model_spend;
        if policy == ModelSpend::Allow {
            return Ok(None);
        }
        let parent = match caller {
            Caller::Session(key) => self.chats.iter().find(|c| &c.key == key),
            Caller::External => None,
        };
        let parent_cli = parent.and_then(|chat| chat.acp);
        let (req, eff, _) = self.resolve_model(request, parent_cli);
        let gone = |model: &str| {
            HubFault::new(
                "default_model_unavailable",
                format!("el modelo predeterminado «{model}» no está disponible y el usuario no quiere que se use otro sin preguntarle: dile que elija uno en Ajustes → Agentes, o pide uno con `free: true` de atic_list_models"),
            )
        };
        // Un predeterminado que ya no sirve no se cambia por otro en silencio.
        let wanted = self.configs.model_prefs.resolve(request.role.as_deref(), request.kind.as_deref(), &req);
        if wanted.backend != eff.backend || wanted.model != eff.model {
            return Err(gone(if wanted.model.is_empty() { &wanted.backend } else { &wanted.model }));
        }
        let cli = match eff.backend.trim() {
            "" => parent_cli,
            // Un agente que no existe lo explica `create_child`.
            backend => match backend_cli(backend) {
                Some(cli) => cli,
                None => return Ok(None),
            },
        };
        let backend = backend_of(cli);
        let from_pref = req.model.is_empty() && !eff.model.trim().is_empty();
        let mut model = eff.model.trim().to_string();
        if let Some(cli) = cli {
            let (ids, current) = self.acp_models(cli);
            if cli == "opencode" {
                // Sin modelo parte con el que OpenCode tenga puesto: ese también puede gastar.
                model = match model.is_empty() {
                    true => current.unwrap_or_default().to_string(),
                    false => match opencode_model(&model, &ids, &super::subscriptions::opencode()) {
                        Some(found) => found,
                        None if from_pref => return Err(gone(&model)),
                        // Igual va a fallar: no se le pregunta al usuario, lo explica `create_child`.
                        None => return Ok(None),
                    },
                };
            }
            let named = self.acp_drafts.get(cli).into_iter().flat_map(|d| d.options.iter()).filter(|o| o.category == "model").flat_map(|o| o.choices.iter()).any(|c| c.name.eq_ignore_ascii_case(&model));
            if from_pref && !ids.is_empty() && !ids.contains(&model.as_str()) && !named {
                return Err(gone(&model));
            }
        }
        let inherited = parent.is_some_and(|chat| {
            let own = match chat.acp {
                None => chat.chosen_model(&self.configs.get(chat.workspace)),
                Some(_) => chat.acp_cfg.options.iter().find(|o| o.category == "model").map(|o| o.current.clone()).unwrap_or_default(),
            };
            chat.acp == cli && (model.is_empty() || model == own)
        });
        let from_pref = from_pref || (req.backend.is_empty() && !eff.backend.trim().is_empty() && model.is_empty());
        let key = model_spend::spend_key(backend, &model);
        let by_user = inherited
            || from_pref
            || self.configs.model_prefs.chosen_by_user(backend, &model)
            || self.configs.model_spend_allowed.contains(&key)
            || parent.is_some_and(|chat| {
                let root = root_of(chat);
                self.model_grants.iter().any(|(owner, granted)| *owner == root && *granted == key) || self.user_named(&root, backend, &model)
            });
        let free = backend == "opencode" && model_spend::is_free(&model);
        let refused = |why: &str| {
            let shown = if model.is_empty() { agent_label(backend) } else { model.as_str() };
            HubFault::new("model_spends", format!("«{shown}» gasta cuota o saldo y {why}. Usa un modelo con `free: true` de atic_list_models, o dile al usuario que lo permita en Ajustes → Agentes"))
        };
        match spend_action(policy, free, by_user) {
            ModelSpend::Allow => Ok(None),
            ModelSpend::Deny => Err(refused("el usuario no deja usar modelos así")),
            // Desde fuera no hay una conversación donde preguntar.
            ModelSpend::Ask if parent.is_none() => Err(refused("hace falta el permiso del usuario, que solo se pide desde una conversación de Atic Code")),
            ModelSpend::Ask => Ok(Some((backend, model))),
        }
    }

    /// ¿El último mensaje del usuario en la conversación `root` nombra el modelo con `@`?
    /// Solo la raíz: los «mensajes del usuario» de un hijo los escribe quien le delegó.
    fn user_named(&self, root: &str, backend: &str, model: &str) -> bool {
        let Some(chat) = self.chats.iter().find(|c| c.key == root && c.delegation.is_none()) else {
            return false;
        };
        let last = chat.items.iter().rev().find_map(|item| match item {
            super::chat::Item::User { text, .. } if !text.contains("<atic-subagent>") => Some(text),
            _ => None,
        });
        last.is_some_and(|text| model_spend::mentioned(text, backend, model))
    }

    /// Le pregunta al usuario, en la conversación que delega, si el hijo puede usar un modelo
    /// que gasta. Como `ask_outside`: al agente se le contesta ya.
    fn ask_model(&mut self, ask: ModelAsk, request: &DelegateBody, reply: mpsc::Sender<HubReply>, cx: &mut Context<Self>) {
        let id = format!("{MODEL_PREFIX}{}", OUTSIDE_SEQ.fetch_add(1, Ordering::Relaxed));
        let shown = ask.label();
        let parent = ask.parent.clone();
        let cost = model_spend::cost_note(ask.backend, agent_label(ask.backend), &ask.model);
        let data = json!({
            "requestId": id,
            "toolName": MODEL_TOOL,
            "input": { "model": shown, "encargo": first_words(&request.text) },
            "description": format!("{cost} {}", crate::i18n::t("pill.code.permissions.modelSpendNote")),
            "suggestions": [{ "type": "addRules", "rules": [{ "toolName": shown }] }],
        });
        tracing::info!(parent = %parent, model = %ask.key(), "atic code: el modelo pedido gasta, se le pregunta al usuario");
        self.model_asks.insert(id, ask);
        self.incoming(super::sidecar::Incoming::Event { event: "permission".to_string(), key: Some(parent), data }, cx);
        let _ = reply.send(Err(HubFault::new(
            "awaiting_user",
            format!(
                "«{shown}» gasta cuota o saldo: Atic le preguntó al usuario si lo puedes usar. Si acepta, el subagente arranca solo y su resultado te llega como mensaje; si no, te avisa. Termina tu turno y no lo vuelvas a pedir."
            ),
        )));
    }

    /// La respuesta del usuario a `ask_model`. «Permitir» vale para esta conversación y sus
    /// subagentes; «Permitir siempre», para todas. Las demás delegaciones que esperaban por el
    /// mismo modelo parten también.
    pub(super) fn answer_model(&mut self, request_id: &str, result: &Value, cx: &mut Context<Self>) {
        let Some(ask) = self.model_asks.remove(request_id) else {
            return;
        };
        let allowed = result.get("behavior").and_then(Value::as_str) == Some("allow");
        let always = result.get("updatedPermissions").and_then(Value::as_array).is_some_and(|rules| !rules.is_empty());
        let key = ask.key();
        tracing::info!(parent = %ask.parent, model = %key, allowed, always, "atic code: respuesta por un modelo que gasta");
        if !allowed {
            let report = format!(
                "El usuario no permitió usar «{}» para un subagente: ese encargo no partió. Usa un modelo con `free: true` de atic_list_models o hazlo tú; no pidas otro que gaste.",
                ask.label()
            );
            self.wake_parent(&ask.parent, atic_message(MODEL_LEAD, "modelo", "Modelo no permitido", &report), cx);
            return;
        }
        if always {
            if !self.configs.model_spend_allowed.contains(&key) {
                self.configs.model_spend_allowed.push(key.clone());
                self.configs.save();
            }
        } else {
            self.model_grants.push((ask.root.clone(), key.clone()));
        }
        let waiting: Vec<String> = self.model_asks.iter().filter(|(_, other)| other.key() == key && (always || other.root == ask.root)).map(|(id, _)| id.clone()).collect();
        let mut start = vec![ask];
        for id in waiting {
            let Some(other) = self.model_asks.remove(&id) else { continue };
            if let Some(chat) = self.chats.iter_mut().find(|c| c.key == other.parent) {
                chat.permissions.retain(|p| p.request_id != id);
            }
            self.asks.remove(&id);
            start.push(other);
        }
        for ask in start {
            let mut body = ask.body;
            // Nadie espera esta respuesta: el resultado le llega al padre como mensaje.
            body["mode"] = json!("async");
            let (reply, answer) = mpsc::channel();
            self.hub_delegate(body, &ask.caller, reply, cx);
            // Si no pudo partir, que quien delegó no se quede esperando un resultado.
            // `awaiting_user` es que ahora hay que preguntar por la cuota: ya tiene su tarjeta.
            if let Some(fault) = answer.try_recv().ok().and_then(Result::err).filter(|f| f.code != "awaiting_user") {
                let report = format!("El usuario permitió el modelo, pero el subagente no partió: {}", fault.message);
                self.wake_parent(&ask.parent, atic_message(MODEL_LEAD, "modelo", "Subagente sin partir", &report), cx);
            }
        }
    }

    /// Donde abre un hijo pedido desde fuera (`Caller::External`): si el `cwd` absoluto
    /// que trajo cae en un espacio, ese espacio y esa carpeta; si no, el espacio del
    /// repositorio del que es worktree; si no calza ninguno (o no trajo `cwd`, o es
    /// relativo), el proyecto activo o los chats sueltos, como siempre.
    fn external_place(&self, request: &DelegateBody) -> Option<(u64, PathBuf)> {
        let asked = request.cwd.as_deref().map(str::trim).filter(|dir| !dir.is_empty()).map(PathBuf::from).filter(|dir| dir.is_absolute());
        if let Some(dir) = &asked {
            if let Some(space) = espacio_que_contiene(self.workspaces.list(), dir).or_else(|| espacio_del_repo(self.workspaces.list(), dir)) {
                return Some((space.id, dir.clone()));
            }
        }
        self.workspaces.active().and_then(|w| w.main().cloned().map(|cwd| (w.id, cwd))).or_else(|| loose_dir().map(|dir| (LOOSE, dir)))
    }

    /// El título de la conversación que pide (vacío si es de fuera).
    fn title_of(&self, caller: &Caller) -> String {
        match caller {
            Caller::Session(key) => self.chats.iter().find(|c| &c.key == key).map(|c| c.title.clone()).unwrap_or_default(),
            Caller::External => String::new(),
        }
    }

    /// Dónde trabaja el padre y quién es, sin crear nada: para reservar el
    /// worktree del hijo antes de abrirlo (falla antes de tocar el disco).
    /// Es lo mismo que mira `create_child`; él lo vuelve a mirar al crear.
    fn worktree_context(&self, caller: &Caller, request: &DelegateBody, queue: bool) -> Result<(PathBuf, String), HubFault> {
        let parent = match caller {
            Caller::Session(key) => self.chats.iter().find(|c| &c.key == key),
            Caller::External => None,
        };
        let Some(chat) = parent else {
            if !matches!(caller, Caller::External) {
                return Err(HubFault::new("not_found", "la conversación que delega ya no está abierta en Atic Code"));
            }
            if request.depth >= MAX_DEPTH {
                return Err(HubFault::new("depth_exceeded", "un subagente de un subagente no puede delegar más: haz la tarea tú mismo"));
            }
            let place = self.external_place(request);
            let Some((_, cwd)) = place else {
                return Err(bad_request("Atic Code no tiene una carpeta donde abrir la tarea: abre un proyecto"));
            };
            let dir = requested_dir(request, &cwd, None)?.unwrap_or(cwd);
            return Ok((dir, external_id(request.parent.as_deref())));
        };
        let depth = chat.delegation.as_ref().map_or(0, |d| d.depth as u64);
        if depth >= MAX_DEPTH {
            return Err(HubFault::new("depth_exceeded", "un subagente de un subagente no puede delegar más: haz la tarea tú mismo"));
        }
        let parent_id = chat.key.clone();
        let working = self.chats.iter().filter(|c| super::gate::occupies_slot(c) && c.delegation.as_ref().is_some_and(|d| d.parent == parent_id)).count();
        let waiting = self.queued_children.iter().filter(|(queued, _)| self.chats.iter().any(|c| c.key == *queued && c.delegation.as_ref().is_some_and(|d| d.parent == parent_id))).count();
        if working >= self.configs.subagent_limit() || waiting > 0 {
            if !queue {
                return Err(HubFault::new(
                    "too_many_children",
                    format!("ya tienes {working} subagentes trabajando: espera sus resultados o corta alguno con atic_cancel"),
                ));
            }
            if waiting >= MAX_QUEUED {
                return Err(HubFault::new(
                    "queue_full",
                    format!("ya tienes {waiting} subagentes esperando un cupo: espera sus resultados o corta alguno con atic_cancel"),
                ));
            }
        }
        // Un `cwd` pedido (una subcarpeta del proyecto): el hijo se aísla en el repo de esa
        // carpeta y arranca en la misma subcarpeta de su worktree.
        let roots = self.delegate_roots(chat);
        let dir = requested_dir(request, &chat.cwd, Some(&roots))?.unwrap_or_else(|| chat.cwd.clone());
        Ok((dir, parent_id))
    }

    /// Crea la conversación hija (sin mandarle nada todavía). Va en el espacio y la
    /// carpeta del padre; no cambia la conversación a la vista. Quién es el padre lo dice
    /// el token del pedido (`caller`), no su cuerpo.
    ///
    /// Con el tope de subagentes lleno: `queue` deja al hijo esperando un cupo (el `bool` que
    /// devuelve dice que quedó en cola; `start_queued` lo arranca) y, sin `queue`, falla.
    fn create_child(&mut self, request: &DelegateBody, caller: &Caller, queue: bool) -> Result<(String, bool, Option<String>), HubFault> {
        self.create_child_with(request, caller, queue, None, None)
    }

    /// Como `create_child`, pero con la clave ya reservada y el worktree ya
    /// creado (lo arman `hub_delegate` en segundo plano y `hub_spawn` en el
    /// acto): el hijo trabaja en su rama sin pisar a los demás. Sin
    /// `prebuilt`, comparte la carpeta del padre como hoy.
    fn create_child_with(
        &mut self,
        request: &DelegateBody,
        caller: &Caller,
        queue: bool,
        key: Option<String>,
        prebuilt: Option<child_worktree::WorktreeBuilt>,
    ) -> Result<(String, bool, Option<String>), HubFault> {
        let decides = self.configs.orchestrator_decides;
        let parent = match caller {
            Caller::Session(key) => {
                let chat = self.chats.iter().find(|c| &c.key == key);
                Some(chat.ok_or_else(|| HubFault::new("not_found", "la conversación que delega ya no está abierta en Atic Code"))?)
            }
            Caller::External => None,
        };
        // `roots`: dónde puede trabajar el hijo. `ceiling`: lo más que deja hacer su modo.
        let (workspace, mut cwd, depth, root, parent_cli, parent_id, roots, ceiling) = match parent {
            Some(chat) => {
                let own = chat.delegation.as_ref();
                let depth = own.map_or(0, |d| d.depth as u64);
                let root = own.map_or_else(|| chat.key.clone(), |d| d.root.clone());
                let roots = self.delegate_roots(chat);
                (chat.workspace, chat.cwd.clone(), depth, root, chat.acp, chat.key.clone(), roots, self.child_ceiling(chat))
            }
            // Pedido desde fuera: en el espacio del `cwd` pedido si calza en alguno; si no,
            // en el proyecto abierto (o en los chats sueltos), como siempre.
            None => {
                let place = self.external_place(request);
                let Some((workspace, cwd)) = place else {
                    return Err(bad_request("Atic Code no tiene una carpeta donde abrir la tarea: abre un proyecto"));
                };
                let parent_id = external_id(request.parent.as_deref());
                let roots: Vec<PathBuf> = self.workspaces.list().iter().flat_map(|w| w.folders.iter().cloned()).chain(loose_dir()).collect();
                (workspace, cwd, request.depth, parent_id.clone(), None, parent_id, roots, external_ceiling(&self.configs.get(workspace).permission_mode))
            }
        };
        let external = parent.is_none();
        let parent_session = parent.and_then(|chat| chat.session_id.clone());
        let parent_account = parent.and_then(|chat| chat.account.clone());
        let parent_provider = super::accounts::AccountProvider::from_cli(parent_cli);
        // El aislamiento pedido, validado antes de mirar agentes o modelos.
        let opts = parse_isolate_opts(request)?;
        if depth >= MAX_DEPTH {
            return Err(HubFault::new("depth_exceeded", "un subagente de un subagente no puede delegar más: haz la tarea tú mismo"));
        }
        let working = self.chats.iter().filter(|c| super::gate::occupies_slot(c) && c.delegation.as_ref().is_some_and(|d| d.parent == parent_id)).count();
        let waiting = self.queued_children.iter().filter(|(queued, _)| self.chats.iter().any(|c| c.key == *queued && c.delegation.as_ref().is_some_and(|d| d.parent == parent_id))).count();
        // Con alguien esperando en la cola, el nuevo va detrás aunque justo haya un cupo.
        let full = working >= self.configs.subagent_limit() || waiting > 0;
        if full && !queue {
            return Err(HubFault::new("too_many_children", format!("ya tienes {working} subagentes trabajando: espera sus resultados o corta alguno con atic_cancel")));
        }
        if full && waiting >= MAX_QUEUED {
            return Err(HubFault::new("queue_full", format!("ya tienes {waiting} subagentes esperando un cupo: espera sus resultados o corta alguno con atic_cancel")));
        }
        let (_, eff, note) = self.resolve_model(request, parent_cli);
        let mut notes: Vec<String> = note.into_iter().collect();
        // Rutas que dice poseer y ya declara un hermano vivo: se avisa, no se bloquea.
        notes.extend(overlap_warnings(&self.chats, &self.queued_children, &parent_id, &opts.owns));
        // Con muchos worktrees a la vez, aviso de RAM/disco en el resultado (fase 5).
        notes.extend(super::worktree_env::resource_note(working + waiting));
        // Pedido desde fuera (o tras perder la conexión): el hijo no cuelga de
        // ninguna conversación y se abre suelto, en el espacio de su `cwd` o el activo.
        if external {
            let nombre = self
                .workspaces
                .get(workspace)
                .map(|w| w.name.clone())
                .unwrap_or_else(|| crate::kit::workspaces::short_name(&cwd));
            notes.push(nota_externa(&nombre));
        }
        // Lo que vino del predeterminado (no del pedido): si no sirve, se ignora en vez de fallar.
        let wanted_empty = |value: &Option<String>| value.as_deref().map(str::trim).unwrap_or_default().is_empty();
        let model_from_pref = wanted_empty(&request.model) && !eff.model.trim().is_empty();
        let effort_from_pref = wanted_empty(&request.effort) && !eff.effort.trim().is_empty();
        let cli = match eff.backend.trim() {
            "" => parent_cli,
            backend => backend_cli(backend).ok_or_else(|| {
                let mut fault = HubFault::new("unknown_backend", format!("no conozco el agente «{backend}»; mira atic_list_agents"));
                fault.data = Some(json!({ "known": ["claude", "codex", "cursor", "opencode", "grok", "antigravity"] }));
                fault
            })?,
        };
        let available = match cli {
            None => self.setup.is_none_or(|s| s.node && s.claude),
            Some(cli) => self.acp_installed.contains(&cli),
        };
        if !available {
            return Err(HubFault::new("backend_unavailable", format!("{} no está instalado o no está listo en esta máquina", backend_of(cli))));
        }
        // Una carpeta relativa es relativa a la de quien delega. Si no existe se avisa: callar y
        // trabajar en otra carpeta es peor que un error claro.
        let wanted_cwd = request.cwd.as_deref().map(str::trim).filter(|dir| !dir.is_empty()).map(|dir| cwd.join(dir));
        if let Some(dir) = wanted_cwd.as_ref().filter(|dir| !dir.is_dir()) {
            return Err(bad_request(format!("la carpeta «{}» no existe: créala antes de delegar, o pídelo sin `cwd` para que trabaje en la tuya", dir.display())));
        }
        if let Some(dir) = wanted_cwd {
            let roots = unique_paths(roots.iter().map(|root| real_path(root)).collect());
            if !cwd_allowed(&real_path(&dir), &roots) {
                if !external {
                    let allowed: Vec<String> = roots.iter().map(|root| root.display().to_string()).collect();
                    let mut fault = bad_request(format!(
                        "la carpeta «{}» está fuera del proyecto de esta conversación: el subagente trabaja en una carpeta del proyecto ({}) o en un worktree del mismo repositorio. Crea la carpeta dentro del proyecto, o pídelo sin `cwd` para que trabaje en la tuya",
                        dir.display(),
                        allowed.join(", ")
                    ));
                    fault.data = Some(json!({ "cwd": dir.display().to_string(), "allowed": allowed }));
                    return Err(fault);
                }
                // Desde fuera se puede pedir cualquier carpeta: su techo ya no deja un modo
                // que no pregunta (`external_ceiling`).
            }
            cwd = dir;
        }
        // Aislamiento en su propio worktree: el hijo trabaja en su rama sin
        // pisar a los demás. `prebuilt` lo creó quien delegó antes de abrir el
        // chat; como ya pasó `cwd_allowed`, aquí solo se confirma.
        let mut worktree: Option<ChildWorktree> = None;
        if let Some(built) = prebuilt {
            let path = child_worktree::ensure_managed(&built.child.path)
                .map_err(|message| HubFault::new("worktree_failed", message))?;
            // Con `cwd` pedido, arranca en esa misma subcarpeta pero dentro de su worktree.
            cwd = if built.subdir.as_os_str().is_empty() { path } else { path.join(&built.subdir) };
            if !cwd.is_dir() {
                notes.push(format!("«{}» no existe en el commit del que parte su worktree: trabaja en su raíz", built.subdir.display()));
                cwd = built.child.path.clone();
            }
            let probe = unique_paths(roots.iter().map(|root| real_path(root)).collect());
            if !cwd_allowed(&real_path(&cwd), &probe) {
                return Err(HubFault::new("worktree_failed", format!("su worktree «{}» quedó fuera del proyecto: no lo abro a medias", cwd.display())));
            }
            notes.extend(built.notes);
            worktree = Some(built.child);
        }
        // Lo pedido para el hijo, si no deja hacer más que su padre.
        let ceiling = capped_mode(request.permission_mode.as_deref(), &ceiling);
        let model = (!eff.model.trim().is_empty()).then(|| eff.model.trim().to_string());
        let effort = (!eff.effort.trim().is_empty()).then(|| eff.effort.trim().to_string());
        // Un hijo Claude: el esfuerzo tiene que ser uno de los de Claude Code. Los de un agente
        // ACP se validan más abajo contra sus propias opciones.
        let claude_effort = match (cli, effort.as_deref()) {
            (None, Some(effort)) => match super::config::EFFORTS.iter().find(|(id, _)| id.eq_ignore_ascii_case(effort)) {
                Some((id, _)) => Some(id.to_string()),
                None if effort_from_pref => {
                    notes.push(format!("predeterminado ignorado: Claude no tiene el esfuerzo «{effort}»"));
                    None
                }
                None => {
                    let ids: Vec<&str> = super::config::EFFORTS.iter().map(|(id, _)| *id).collect();
                    let mut fault = bad_request(format!("Claude no tiene el esfuerzo «{effort}»; usa uno de: {}", ids.join(", ")));
                    fault.data = Some(json!({ "efforts": ids }));
                    return Err(fault);
                }
            },
            _ => None,
        };
        // La cuenta del hijo (fase B2): la pedida si existe para su proveedor, si no
        // la del padre con el mismo proveedor, si no la del proyecto o la
        // predeterminada. agy solo usa su cuenta activa: pedir otra es un error claro.
        let child_provider = super::accounts::AccountProvider::from_cli(cli);
        let project_account = self.configs.get(workspace).accounts.get(child_provider.id()).cloned();
        let explicit = request.account.as_deref().map(str::trim).filter(|id| !id.is_empty());
        if let Some(id) = explicit.filter(|id| *id != "default") {
            if !super::accounts::account_known(child_provider, id, &self.configs.accounts) {
                let mut known = vec!["default".to_string()];
                known.extend(self.configs.accounts_for(child_provider).iter().map(|a| a.id.clone()));
                return Err(bad_request(format!("la cuenta «{id}» no existe para {}: usa una de: {}", backend_of(cli), known.join(", "))));
            }
        }
        let account = super::accounts::inherit_account(parent_provider, parent_account.as_deref(), child_provider, explicit, project_account.as_deref(), &self.configs.accounts);
        if child_provider == super::accounts::AccountProvider::Agy {
            if let Some(id) = account.as_deref() {
                if super::accounts::agy_has_live_processes() {
                    return Err(bad_request("hay un agy abierto: ciérralo antes de delegar con otra cuenta".to_string()));
                }
                match super::accounts::agy_blob_for(Some(id)) {
                    None => {
                        return Err(bad_request(format!("la cuenta «{id}» de agy no tiene sesión guardada: actívala en Ajustes → Agentes antes de delegar con ella")));
                    }
                    Some(saved) => {
                        if super::accounts::agy_blob_for(None).as_deref() != Some(saved.as_str()) {
                            return Err(bad_request(format!("la cuenta «{id}» de agy no está activa en este Mac: actívala en Ajustes → Agentes antes de delegar con ella")));
                        }
                    }
                }
            }
        }
        let key = key.unwrap_or_else(|| self.new_key());
        let mut chat = Chat::new(key.clone(), workspace, cwd);
        chat.acp = cli;
        chat.account = account.clone();
        match cli {
            None => {
                chat.want_model = model;
                chat.want_effort = claude_effort;
            }
            Some(cli) => {
                let mut config = self.acp_drafts.get(cli).cloned().unwrap_or_default();
                if let Some(model) = model {
                    let found = config.options.iter().find(|o| o.category == "model").map(|o| (o.id.clone(), o.choices.clone()));
                    // OpenCode: el mismo modelo por Go en vez de por Zen (que cobra saldo), o con
                    // su proveedor si vino sin él.
                    let model = match (cli, &found) {
                        ("opencode", Some((_, choices))) => {
                            let ids: Vec<&str> = choices.iter().map(|c| c.value.as_str()).collect();
                            // Antes de levantarlo, que su cuenta responda: si no, el mismo modelo
                            // por otra que sí, o se le dice al orquestador qué hay.
                            let subs = super::subscriptions::opencode();
                            match opencode_model(&model, &ids, &subs) {
                                Some(found) => Some(found),
                                None if model_from_pref => {
                                    notes.push(format!("predeterminado ignorado: la cuenta de «{model}» no responde ahora"));
                                    None
                                }
                                None => {
                                    if super::subscriptions::is_disabled(&prefer_subscription(&model, &ids)) {
                                        return Err(bad_request(format!(
                                            "el usuario desactivó «{model}» en su consola de OpenCode; elige un modelo con available=true en atic_list_models"
                                        )));
                                    }
                                    let mut fault = bad_request(format!(
                                        "la cuenta de «{model}» no responde ahora; elige un modelo con available=true en atic_list_models"
                                    ));
                                    fault.data = Some(json!({ "subscriptions": super::subscriptions::to_json(&subs) }));
                                    return Err(fault);
                                }
                            }
                        }
                        _ => Some(model),
                    };
                    if let Some(model) = model {
                        match found {
                            Some((_, choices))
                                if !choices.is_empty() && !choices.iter().any(|c| c.value == model || c.name.eq_ignore_ascii_case(&model)) =>
                            {
                                if model_from_pref {
                                    notes.push(format!("predeterminado ignorado: {} no tiene el modelo «{model}»", backend_of(Some(cli))));
                                } else {
                                    let mut fault = bad_request(format!("{} no tiene el modelo «{model}»; mira atic_list_models", backend_of(Some(cli))));
                                    fault.data = Some(json!({ "models": choices.iter().map(|c| c.value.clone()).collect::<Vec<_>>() }));
                                    return Err(fault);
                                }
                            }
                            Some((id, choices)) => {
                                let value = choices.iter().find(|c| c.name.eq_ignore_ascii_case(&model)).map_or(model.clone(), |c| c.value.clone());
                                config.set(&id, &value);
                            }
                            // Sin la lista del agente todavía: se pide igual al abrir la sesión.
                            None => config.options.push(AcpOption { id: "model".into(), name: "Modelo".into(), category: "model".into(), current: model, choices: Vec::new() }),
                        }
                    }
                }
                if let Some(effort) = effort.as_deref() {
                    match config.options.iter().find(|o| o.category == "thought_level").map(|o| (o.id.clone(), o.choices.clone())) {
                        Some((id, choices)) => match choices.iter().find(|c| c.value.eq_ignore_ascii_case(effort) || c.name.eq_ignore_ascii_case(effort)) {
                            Some(choice) => config.set(&id, &choice.value),
                            None => {
                                if effort_from_pref {
                                    notes.push(format!("predeterminado ignorado: {} no tiene el esfuerzo «{effort}»", backend_of(Some(cli))));
                                } else {
                                    let values: Vec<String> = choices.iter().filter(|c| c.value != "default").map(|c| c.value.clone()).collect();
                                    let mut fault = bad_request(format!("{} no tiene el esfuerzo «{effort}»; usa uno de: {}", backend_of(Some(cli)), values.join(", ")));
                                    fault.data = Some(json!({ "efforts": values }));
                                    return Err(fault);
                                }
                            }
                        },
                        // Sin la lista del agente todavía no se sabe si tiene esfuerzo: se deja el suyo.
                        None if config.options.is_empty() => {}
                        None => {
                            if effort_from_pref {
                                notes.push(format!("predeterminado ignorado: {} no tiene esfuerzo configurable", backend_of(Some(cli))));
                            } else {
                                return Err(bad_request(format!("{} no tiene esfuerzo configurable", backend_of(Some(cli)))));
                            }
                        }
                    }
                }
                cap_acp_config(&mut config, cli, &ceiling, decides);
                chat.acp_cfg = config;
            }
        }
        let permission_mode = cli.is_none().then_some(ceiling);
        chat.title = match request.label.as_deref().map(str::trim).filter(|l| !l.is_empty()) {
            Some(label) => label.to_string(),
            None => tf("pill.code.delegate.title", &[("words", &first_words(&request.text))]),
        };
        chat.delegation = Some(Delegation {
            parent: parent_id,
            parent_session,
            root,
            depth: (depth + 1) as u8,
            role: request.role.clone(),
            backend: backend_of(cli).to_string(),
            account,
            permission_mode,
            external,
            started: Instant::now(),
            wake: false,
            waiters: Vec::new(),
            last: None,
            owns: opts.owns.clone(),
            worktree,
            hold: None,
            turn: 0,
            gate: Default::default(),
        });
        self.chats.push(chat);
        let note = (!notes.is_empty()).then(|| notes.join("; "));
        Ok((key, full, note))
    }

    /// Arranca a los hijos en cola mientras su padre tenga cupo, el más antiguo primero.
    /// Se llama cuando un hijo termina o se corta, y cuando sube el tope.
    pub(super) fn start_queued(&mut self, cx: &mut Context<Self>) {
        let limit = self.configs.subagent_limit();
        let mut started: HashMap<String, usize> = HashMap::new();
        let mut at = 0;
        while at < self.queued_children.len() {
            let key = self.queued_children[at].0.clone();
            let Some(parent) = self.chats.iter().find(|c| c.key == key).and_then(|c| c.delegation.as_ref()).map(|d| d.parent.clone()) else {
                // El hijo ya no existe: se cerró estando en cola.
                self.queued_children.remove(at);
                continue;
            };
            // Se le está revisando el worktree: sale cuando termine (`end_cleaning`).
            if self.chats.iter().any(|c| c.key == key && c.delegation.as_ref().is_some_and(Delegation::cleaning)) {
                at += 1;
                continue;
            }
            let working = self.chats.iter().filter(|c| super::gate::occupies_slot(c) && c.delegation.as_ref().is_some_and(|d| d.parent == parent)).count();
            let now = started.entry(parent).or_default();
            if working + *now >= limit {
                at += 1;
                continue;
            }
            *now += 1;
            let (_, text) = self.queued_children.remove(at);
            tracing::info!(key = %key, "atic code: sale de la cola un subagente");
            self.start_child_turn(&key, text, cx);
        }
    }

    /// Saca a `key` de la cola (lo cortó quien lo pidió): sus esperas reciben `cancelled`.
    /// `false` si no estaba en la cola.
    fn drop_queued(&mut self, key: &str) -> bool {
        let Some(at) = self.queued_children.iter().position(|(queued, _)| queued == key) else {
            return false;
        };
        self.queued_children.remove(at);
        if let Some(delegation) = self.chats.iter_mut().find(|c| c.key == key).and_then(|c| c.delegation.as_mut()) {
            delegation.wake = false;
            let result = outcome(key, &delegation.backend, "cancelled", "", None, Duration::ZERO, Vec::new());
            for (_, waiter) in delegation.waiters.drain(..) {
                let _ = waiter.send(Ok(result.clone()));
            }
            delegation.last = Some(result);
        }
        true
    }

    /// Le manda un turno al hijo: desde ahora su resultado despierta al padre.
    pub(super) fn start_child_turn(&mut self, key: &str, text: String, cx: &mut Context<Self>) {
        let mut title = None;
        if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
            title = Some(chat.title.clone());
            if let Some(delegation) = chat.delegation.as_mut() {
                delegation.started = Instant::now();
                delegation.wake = !delegation.external;
                delegation.last = None;
                delegation.turn = unix_millis().max(delegation.turn + 1);
                delegation.gate = Default::default();
            }
        }
        self.recovery.reopen(key);
        self.dispatch_message(key.to_string(), text, Vec::new(), Vec::new(), cx);
        self.quota_turn_started(key, cx);
        // `push_user` le pone de título el primer mensaje: queda el del subagente.
        if let (Some(chat), Some(title)) = (self.chats.iter_mut().find(|c| c.key == key), title) {
            chat.title = title;
        }
        // Si la pill se reinicia en este turno, al volver sabe a quién despertar.
        self.sync_tag(key);
        self.watch_stall(key, cx);
    }

    /// Vigila el turno en curso del hijo `key`: si pasa `STALL_AFTER` sin eventos, le avisa a
    /// quien lo espera (`check_stall`). Sin esto, un hijo pegado no despierta nunca a un padre
    /// que delegó sin esperar.
    pub(super) fn watch_stall(&mut self, key: &str, cx: &mut Context<Self>) {
        let turn = watch_turn(key);
        let key = key.to_string();
        cx.spawn(async move |this, cx| {
            let mut wait = STALL_AFTER;
            loop {
                cx.background_executor().timer(wait).await;
                match this.update(cx, |view, cx| view.check_stall(&key, turn, cx)) {
                    Ok(Some(next)) => wait = next,
                    _ => break,
                }
            }
        })
        .detach();
    }

    /// Mira si el turno `turn` del hijo `key` se quedó pegado. `Some(en cuánto mirar de
    /// nuevo)` mientras siga y dé señales; `None` cuando ya no hay qué vigilar: terminó, es
    /// otro turno, nadie lo espera o se acaba de avisar (una vez por turno). Avisar no lo
    /// detiene: si termina después, su resultado llega como siempre.
    fn check_stall(&mut self, key: &str, turn: u64, cx: &mut Context<Self>) -> Option<Duration> {
        let idle = watch_idle(key, turn)?;
        let decides = self.configs.orchestrator_decides;
        let parent_allows = self.parent_allows(key);
        let chat = self.chats.iter_mut().find(|c| c.key == key);
        let watched = chat.filter(|chat| chat.busy && chat.delegation.as_ref().is_some_and(Delegation::pending));
        let Some(chat) = watched else {
            unwatch(key, Some(turn));
            return None;
        };
        let waiting_user = !chat.permissions.is_empty()
            && chat.delegation.as_ref().is_some_and(|d| permission_waits_user(d.external, decides, parent_allows));
        if !stalled(idle, waiting_user) {
            return Some(stall_recheck(idle));
        }
        unwatch(key, Some(turn));
        let title = chat.title.clone();
        let delegation = chat.delegation.as_mut()?;
        tracing::warn!(key = %key, idle_s = idle.as_secs(), "atic code: subagente sin actividad; se avisa a quien lo espera");
        let hint = if delegation.external { HINT_STALLED_EXTERNAL } else { HINT_STALLED };
        let result = outcome(key, &delegation.backend, "stalled", "", Some(hint), delegation.started.elapsed(), Vec::new());
        let mut delivered = false;
        for (_, waiter) in delegation.waiters.drain(..) {
            delivered |= waiter.send(Ok(result.clone())).is_ok();
        }
        // `wake` sigue puesto: el resultado de verdad todavía despierta al padre.
        if delivered || !delegation.wake {
            return None;
        }
        let message = stall_message(key, &title, &delegation.backend, delegation.role.as_deref(), delegation.started.elapsed(), idle);
        let parent = delegation.parent.clone();
        self.wake_parent(&parent, message, cx);
        None
    }

    /// El usuario cambió el modo de permisos a `mode`: a los hijos Claude abiertos que dejaban
    /// hacer más se les baja (`child_mode`); a ninguno se le sube sobre el techo de su padre.
    pub(super) fn cap_children(&mut self, mode: &str, cx: &mut Context<Self>) {
        let lowered = cap_live_children(&mut self.chats, mode, self.configs.orchestrator_decides);
        for (key, mode) in lowered {
            self.fire("setPermissionMode", json!({ "key": key, "mode": mode }), cx);
            self.sync_tag(&key);
        }
    }

    /// Contesta un `delegate` o `prompt` recién lanzado: al tiro (`running`) o al terminar.
    fn answer_started(&mut self, key: &str, wait: Option<u64>, note: Option<String>, reply: mpsc::Sender<HubReply>, cx: &mut Context<Self>) {
        match wait {
            Some(seconds) => self.add_waiter(key, reply, seconds, cx),
            None => {
                let backend = self.chats.iter().find(|c| c.key == key).and_then(|c| c.delegation.as_ref()).map(|d| d.backend.clone()).unwrap_or_default();
                let queued = self.queued_children.iter().any(|(queued, _)| queued == key);
                let (status, hint) = if queued { ("queued", HINT_QUEUED) } else { ("running", HINT_ASYNC) };
                let mut started = outcome(key, &backend, status, "", Some(hint), Duration::ZERO, Vec::new());
                // Un predeterminado ignorado: que el orquestador sepa con qué quedó el hijo.
                if let Some(note) = note {
                    started["note"] = json!(note);
                }
                let _ = reply.send(Ok(started));
            }
        }
    }

    /// Quién y con qué partiría el hijo pedido, para la compuerta de cuota (`quota_gate.rs`).
    /// `None` desde fuera o si el agente no existe (eso lo explica `create_child`).
    fn quota_target(&self, caller: &Caller, request: &DelegateBody) -> Option<super::quota_gate::Target> {
        let Caller::Session(key) = caller else {
            return None;
        };
        let parent = self.chats.iter().find(|c| &c.key == key)?;
        let (_, eff, _) = self.resolve_model(request, parent.acp);
        let cli = match eff.backend.trim() {
            "" => parent.acp,
            backend => backend_cli(backend)?,
        };
        let mut model = eff.model.trim().to_string();
        if let Some(cli) = cli {
            let (ids, current) = self.acp_models(cli);
            if model.is_empty() {
                model = current.unwrap_or_default().to_string();
            } else if cli == "opencode" {
                model = opencode_model(&model, &ids, &super::subscriptions::opencode()).unwrap_or(model);
            }
        }
        let provider = super::accounts::AccountProvider::from_cli(cli);
        let project = self.configs.get(parent.workspace).accounts.get(provider.id()).cloned();
        let explicit = request.account.as_deref().map(str::trim).filter(|id| !id.is_empty());
        let account = super::accounts::inherit_account(
            super::accounts::AccountProvider::from_cli(parent.acp),
            parent.account.as_deref(),
            provider,
            explicit,
            project.as_deref(),
            &self.configs.accounts,
        );
        Some(super::quota_gate::Target { parent: parent.key.clone(), root: root_of(parent), backend: backend_of(cli), account, model })
    }

    pub(super) fn hub_delegate(&mut self, body: Value, caller: &Caller, reply: mpsc::Sender<HubReply>, cx: &mut Context<Self>) {
        // Una revisión que esperaba el permiso de un modelo que gasta.
        if let Some(id) = body.get("reviewOrder").and_then(Value::as_str) {
            return self.resume_review(id, reply, cx);
        }
        let original = body.clone();
        let mut request: DelegateBody = match parse(body) {
            Ok(request) => request,
            Err(fault) => {
                let _ = reply.send(Err(fault));
                return;
            }
        };
        if request.text.trim().is_empty() {
            let _ = reply.send(Err(bad_request("falta `text`: el encargo para el subagente")));
            return;
        }
        // Una carpeta fuera del proyecto: se le pregunta al usuario y el hijo arranca si acepta
        // (`Ask`); con el ajuste en permitir, queda en esta conversación sin preguntar, como
        // la rama «Permitir» de `answer_outside` (el hijo pregunta antes de actuar).
        match self.outside_folder(caller, &request) {
            Some(Ok(OutsideNeed::Ask(parent, workspace, dir))) => {
                self.ask_outside(OutsideAsk { body: original, caller: caller.clone(), parent, workspace, dir }, &request, reply, cx);
                return;
            }
            Some(Ok(OutsideNeed::Allow(parent, dir))) => {
                if !self.outside_grants.iter().any(|(key, granted)| *key == parent && *granted == dir) {
                    self.outside_grants.push((parent, dir));
                }
                request.permission_mode = Some("default".to_string());
            }
            Some(Err(fault)) => {
                let _ = reply.send(Err(fault));
                return;
            }
            None => {}
        }
        match self.model_gate(caller, &request) {
            Ok(None) => {}
            Ok(Some((backend, model))) => {
                let Some((parent, root)) = (match caller {
                    Caller::Session(key) => self.chats.iter().find(|c| &c.key == key).map(|chat| (chat.key.clone(), root_of(chat))),
                    Caller::External => None,
                }) else {
                    let _ = reply.send(Err(HubFault::new("not_found", "la conversación que delega ya no está abierta en Atic Code")));
                    return;
                };
                self.ask_model(ModelAsk { body: original, caller: caller.clone(), parent, root, backend, model }, &request, reply, cx);
                return;
            }
            Err(fault) => {
                let _ = reply.send(Err(fault));
                return;
            }
        }
        // Si va a faltar cuota (o la tanda pasó su tope) se pregunta antes de crear nada.
        let target = self.quota_target(caller, &request);
        let Some(reply) = self.quota_gate(target, caller, &original, reply, cx) else {
            return;
        };
        let opts = match parse_isolate_opts(&request) {
            Ok(opts) => opts,
            Err(fault) => {
                let _ = reply.send(Err(fault));
                return;
            }
        };
        let plan = match plan_isolation(&opts, request.role.as_deref()) {
            Ok(plan) => plan,
            Err(fault) => {
                let _ = reply.send(Err(fault));
                return;
            }
        };
        if let IsolatePlan::Shared { note } = plan {
            self.start_shared_delegate(request, caller, reply, note, cx);
            return;
        }
        // Con aislamiento, el worktree se crea fuera del hilo de la interfaz
        // antes de abrir al hijo (si falla, no queda ningún hijo a medias).
        let (parent_cwd, parent_id) = match self.worktree_context(caller, &request, true) {
            Ok(context) => context,
            Err(fault) => {
                let _ = reply.send(Err(fault));
                return;
            }
        };
        let child_key = self.new_key();
        let caller = caller.clone();
        let build = child_worktree::WorktreeRequest {
            parent_cwd,
            parent_key: parent_id,
            child_key: child_key.clone(),
            label: first_words(&request.text),
            title: request.label.clone().unwrap_or_default(),
            from: self.title_of(&caller),
            base: opts.base.clone(),
            owns: opts.owns.clone(),
            keep: opts.keep,
            integrate: opts.integrate,
            explicit_worktree: opts.isolation == Some(Isolation::Worktree),
        };
        let scan = cx.background_executor().spawn(async move { child_worktree::build_blocking(&build) });
        cx.spawn(async move |this, cx| {
            let built = scan.await;
            let _ = this.update(cx, |view, cx| view.finish_isolated_delegate(request, caller, reply, child_key, built, cx));
        })
        .detach();
        cx.notify();
    }

    /// Un hijo compartido (o con aislamiento por defecto sin repo git): se crea
    /// y arranca como hoy, con su aviso si corresponde.
    fn start_shared_delegate(
        &mut self,
        request: DelegateBody,
        caller: &Caller,
        reply: mpsc::Sender<HubReply>,
        fallback_note: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let (key, queued, note) = match self.create_child(&request, caller, true) {
            Ok(created) => created,
            Err(fault) => {
                let _ = reply.send(Err(fault));
                return;
            }
        };
        let note = match (note, fallback_note) {
            (Some(first), Some(second)) => Some(format!("{first}; {second}")),
            (note, fallback) => note.or(fallback),
        };
        self.begin_child_turn(&key, queued, &request, caller, note, reply, cx);
    }

    /// El hijo ya está creado: se arranca su turno (o queda en cola) y se
    /// contesta el pedido, con el texto de su aislamiento si lo tiene.
    fn begin_child_turn(
        &mut self,
        key: &str,
        queued: bool,
        request: &DelegateBody,
        caller: &Caller,
        note: Option<String>,
        reply: mpsc::Sender<HubReply>,
        cx: &mut Context<Self>,
    ) {
        let external = self.chats.iter().find(|c| c.key == key).and_then(|c| c.delegation.as_ref()).is_some_and(|d| d.external);
        // Sin una conversación padre no hay a quién despertar: se espera sí o sí.
        let wait = (external || request.mode.as_deref() == Some("wait")).then(|| wait_for(request.wait_s));
        // Quién la pidió: de fuera (el token de `hub.json`) no hay madre a la que mostrarla
        // ni despertar, y la respuesta espera al hijo.
        tracing::info!(key = %key, backend = ?request.backend, caller = ?caller, external, queued, "atic code: tarea delegada");
        self.review_note_task(key, &request.text, cx);
        let text = self.child_start_text(key, request.role.as_deref(), &request.text);
        if queued {
            self.queued_children.push((key.to_string(), text));
        } else {
            self.start_child_turn(key, text, cx);
        }
        let note = self.quota_created(key, note);
        self.answer_started(key, wait, note, reply, cx);
    }

    /// El encargo como lo recibe el hijo: con su rol delante y, si va aislado,
    /// con su worktree y su rama (para que commitee ahí y no toque otras). Si el
    /// preparado del entorno falló, el hijo lo sabe desde el encargo (fase 5).
    fn child_start_text(&self, key: &str, role: Option<&str>, text: &str) -> String {
        let base = role_prefix(role, text);
        let Some(work) = self.chats.iter().find(|c| c.key == key).and_then(|c| c.delegation.as_ref()).and_then(|d| d.worktree.as_ref())
        else {
            return base;
        };
        let corta = work.base_commit.get(..7).unwrap_or(&work.base_commit);
        let mut text = format!(
            "Trabajas aislado en «{}» (rama {}, base {}). Commitea tu trabajo al terminar y no hagas push ni toques otras ramas.\n\n{base}",
            work.path.display(),
            work.branch,
            corta
        );
        if super::worktree_siblings::contained(&work.path) {
            text.push_str(super::worktree_siblings::AVISO_HIJO);
        }
        if !work.setup_note.is_empty() {
            text.push_str(&format!("\n\n{}. Sigue sin él y cuenta al terminar qué te faltó.", work.setup_note));
        }
        text
    }

    /// Terminó de crearse el worktree en segundo plano: se abre al hijo con él
    /// (o compartido si no había repo), o se contesta el error sin hijo a medias.
    fn finish_isolated_delegate(
        &mut self,
        request: DelegateBody,
        caller: Caller,
        reply: mpsc::Sender<HubReply>,
        child_key: String,
        built: Result<child_worktree::BuildOutcome, String>,
        cx: &mut Context<Self>,
    ) {
        let prebuilt = match built {
            Err(message) => {
                let _ = reply.send(Err(HubFault::new("worktree_failed", message)));
                return;
            }
            Ok(child_worktree::BuildOutcome::SharedFallback { note }) => {
                self.start_shared_delegate(request, &caller, reply, Some(note), cx);
                return;
            }
            Ok(child_worktree::BuildOutcome::Worktree(built)) => Some(built),
        };
        let created = self.create_child_with(&request, &caller, true, Some(child_key), prebuilt.clone());
        let (key, queued, note) = match created {
            Ok(created) => created,
            Err(fault) => {
                // El worktree quedó recién creado y sin estrenar: se quita para
                // no dejar basura (si no se puede, queda para `prune_orphans`).
                if let Some(built) = prebuilt {
                    drop_worktree(built.child, cx);
                }
                let _ = reply.send(Err(fault));
                return;
            }
        };
        self.begin_child_turn(&key, queued, &request, &caller, note, reply, cx);
    }

    /// Otro turno a un hijo que ya existe (solo su padre o un ancestro).
    fn hub_prompt(&mut self, body: Value, caller: &Caller, reply: mpsc::Sender<HubReply>, cx: &mut Context<Self>) {
        let request: PromptBody = match parse(body) {
            Ok(request) => request,
            Err(fault) => {
                let _ = reply.send(Err(fault));
                return;
            }
        };
        let external = match self.check_prompt(&request, caller) {
            Ok(external) => external,
            Err(fault) => {
                let _ = reply.send(Err(fault));
                return;
            }
        };
        let wait = (external || request.mode.as_deref() == Some("wait")).then(|| wait_for(request.wait_s));
        self.review_note_task(&request.session, &request.text, cx);
        // Cerrado con `atic_close` sin trabajo pendiente: su worktree se quitó y hay que rearmarlo.
        let missing = self.chats.iter().find(|c| c.key == request.session).and_then(|c| c.delegation.as_ref()).and_then(|d| d.worktree.clone()).filter(|work| !work.path.is_dir());
        match missing {
            Some(work) => self.restore_then_prompt(work, request, wait, reply, cx),
            None => {
                self.start_child_turn(&request.session, request.text, cx);
                self.answer_started(&request.session, wait, None, reply, cx);
            }
        }
    }

    /// Recrea en segundo plano el worktree del hijo y recién ahí le manda el turno.
    fn restore_then_prompt(&mut self, work: ChildWorktree, request: PromptBody, wait: Option<u64>, reply: mpsc::Sender<HubReply>, cx: &mut Context<Self>) {
        // Un proceso que siga abierto está parado en la carpeta que ya no existe.
        if self.chats.iter().any(|c| c.key == request.session && c.live) {
            self.retire(&request.session, cx);
        }
        let attempt = NEXT_WAITER.fetch_add(1, Ordering::Relaxed);
        let Some(delegation) = self.chats.iter_mut().find(|c| c.key == request.session).and_then(|c| c.delegation.as_mut()) else {
            let _ = reply.send(Err(HubFault::new("not_found", format!("no hay una tarea delegada «{}»", request.session))));
            return;
        };
        delegation.hold = Some(Hold::Restoring(attempt));
        let scan = cx.background_executor().spawn(async move { child_worktree::restore_blocking(&work) });
        cx.spawn(async move |this, cx| {
            let restored = scan.await;
            let _ = this.update(cx, |view, cx| view.finish_restore(attempt, request, wait, reply, restored, cx));
        })
        .detach();
        cx.notify();
    }

    fn finish_restore(
        &mut self,
        attempt: u64,
        request: PromptBody,
        wait: Option<u64>,
        reply: mpsc::Sender<HubReply>,
        restored: Result<child_worktree::Restored, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self.chats.iter_mut().find(|c| c.key == request.session) else {
            // Se cerró la conversación entre medio: nadie va a usar la carpeta.
            if let Ok(restored) = restored {
                self.clean_closed_worktree(restored.work, cx);
            }
            let _ = reply.send(Err(HubFault::new("not_found", "esa conversación ya se cerró")));
            return;
        };
        let Some(delegation) = chat.delegation.as_mut().filter(|d| matches!(d.hold, Some(Hold::Restoring(id)) if id == attempt)) else {
            let _ = reply.send(Err(HubFault::new("cancelled", "se cortó antes de recrear su worktree: no le mandé nada")));
            return;
        };
        delegation.hold = None;
        let restored = match restored {
            Ok(restored) => restored,
            Err(message) => {
                // Quien esperaba con `atic_wait` no puede quedarse colgado.
                let result = outcome(&request.session, &delegation.backend, "failed", &message, None, Duration::ZERO, Vec::new());
                for (_, waiter) in delegation.waiters.drain(..) {
                    let _ = waiter.send(Ok(result.clone()));
                }
                let _ = reply.send(Err(HubFault::new("worktree_failed", message)));
                cx.notify();
                return;
            }
        };
        let mut text = request.text;
        if restored.from_base {
            let base = restored.work.base_commit.get(..7).unwrap_or(&restored.work.base_commit);
            text = format!("Tu rama ya no existía: recreé tu worktree desde la base {base}. Revisa su estado antes de seguir.\n\n{text}");
        }
        if !restored.work.setup_note.is_empty() {
            text.push_str(&format!("\n\n{}. Sigue sin él y cuenta al terminar qué te faltó.", restored.work.setup_note));
        }
        // La subcarpeta donde trabajaba puede no estar en el commit: queda en la raíz.
        if !chat.cwd.is_dir() {
            chat.cwd = restored.work.path.clone();
        }
        delegation.worktree = Some(restored.work);
        self.start_child_turn(&request.session, text, cx);
        self.answer_started(&request.session, wait, None, reply, cx);
    }

    /// Se le puede mandar otro turno al hijo: existe, es de quien pide (su padre o un
    /// ancestro) y está libre. Devuelve si su padre es externo.
    fn check_prompt(&mut self, request: &PromptBody, caller: &Caller) -> Result<bool, HubFault> {
        if request.text.trim().is_empty() {
            return Err(bad_request("falta `text`"));
        }
        let queued = self.queued_children.iter().any(|(key, _)| *key == request.session);
        self.owned_mut(caller, &request.session)?;
        self.refuse_away(&request.session)?;
        let chat = self.owned_mut(caller, &request.session)?;
        // Falló sin dejar nada y se quitó su worktree (`deliver_turn`): no hay dónde trabajar.
        if chat.delegation.as_ref().is_some_and(|d| d.worktree.is_none()) && !chat.cwd.is_dir() && child_worktree::ensure_managed(&chat.cwd).is_ok() {
            return Err(bad_request(format!("su worktree «{}» ya no existe: delega de nuevo si lo necesitas", chat.cwd.display())));
        }
        let external = chat.delegation.as_ref().is_some_and(|d| d.external);
        if super::review::review_of_cwd(&chat.cwd).is_some() {
            return Err(bad_request("un revisor no recibe más mensajes: pide otra revisión con atic_review"));
        }
        if queued {
            return Err(HubFault::new("busy", "el subagente sigue en cola esperando un cupo: espera su resultado o córtalo con atic_cancel"));
        }
        if chat.delegation.as_ref().is_some_and(Delegation::cleaning) {
            return Err(HubFault::new("busy", "todavía estoy revisando su worktree: vuelve a intentarlo en un momento"));
        }
        if chat.busy || chat.delegation.as_ref().is_some_and(Delegation::held) {
            return Err(HubFault::new("busy", "el subagente sigue trabajando: espera su resultado o córtalo con atic_cancel"));
        }
        Ok(external)
    }

    fn hub_wait(&mut self, body: Value, caller: &Caller, reply: mpsc::Sender<HubReply>, cx: &mut Context<Self>) {
        let decides = self.configs.orchestrator_decides;
        let request: WaitBody = match parse(body) {
            Ok(request) => request,
            Err(fault) => {
                let _ = reply.send(Err(fault));
                return;
            }
        };
        let parent_allows = self.parent_allows(&request.session);
        let queued = self.queued_children.iter().any(|(key, _)| *key == request.session);
        let chat = match self.owned_mut(caller, &request.session) {
            Ok(chat) => chat,
            Err(fault) => {
                let _ = reply.send(Err(fault));
                return;
            }
        };
        let Some(delegation) = chat.delegation.as_ref() else { return };
        let elapsed = delegation.started.elapsed();
        if !chat.permissions.is_empty() {
            let hint = permission_hint(delegation.external, decides, parent_allows);
            let _ = reply.send(Ok(outcome(&chat.key, &delegation.backend, "permission_required", "", Some(hint), elapsed, pending_permissions(chat))));
            return;
        }
        if chat.busy || queued || delegation.turn_in_flight() {
            self.add_waiter(&request.session, reply, wait_for(request.wait_s), cx);
            return;
        }
        let done = delegation.last.clone().unwrap_or_else(|| outcome(&chat.key, &delegation.backend, "done", &clip_reply(&chat.last_reply()), None, elapsed, Vec::new()));
        let _ = reply.send(Ok(done));
    }

    /// Espera el turno en curso del hijo hasta `seconds`; al vencer contesta `timeout`
    /// (el hijo sigue trabajando).
    fn add_waiter(&mut self, key: &str, reply: mpsc::Sender<HubReply>, seconds: u64, cx: &mut Context<Self>) {
        let id = NEXT_WAITER.fetch_add(1, Ordering::Relaxed);
        let Some(delegation) = self.chats.iter_mut().find(|c| c.key == key).and_then(|c| c.delegation.as_mut()) else {
            let _ = reply.send(Err(HubFault::new("not_found", format!("no hay una tarea delegada «{key}»"))));
            return;
        };
        delegation.waiters.push((id, reply));
        let key = key.to_string();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(seconds)).await;
            let _ = this.update(cx, |view, _| view.waiter_expired(&key, id));
        })
        .detach();
    }

    fn waiter_expired(&mut self, key: &str, id: u64) {
        let Some(delegation) = self.chats.iter_mut().find(|c| c.key == key).and_then(|c| c.delegation.as_mut()) else {
            return;
        };
        let Some(at) = delegation.waiters.iter().position(|(waiter, _)| *waiter == id) else {
            return;
        };
        let (_, reply) = delegation.waiters.remove(at);
        let hint = if delegation.external { HINT_TIMEOUT_EXTERNAL } else { HINT_TIMEOUT };
        let _ = reply.send(Ok(outcome(key, &delegation.backend, "timeout", "", Some(hint), delegation.started.elapsed(), Vec::new())));
    }

    /// Detiene el turno del hijo; su resultado ya no despierta al padre.
    fn hub_cancel(&mut self, body: Value, caller: &Caller, cx: &mut Context<Self>) -> HubReply {
        let request: SessionBody = parse(body)?;
        self.owned_mut(caller, &request.session)?;
        self.refuse_away(&request.session)?;
        // En cola no hay turno que cortar: basta con sacarlo.
        if self.drop_queued(&request.session) {
            return Ok(json!({ "session": request.session, "status": "cancelled" }));
        }
        let chat = self.owned_mut(caller, &request.session)?;
        if let Some(delegation) = chat.delegation.as_mut() {
            delegation.wake = false;
            // Aún recreando su worktree no hay turno que cortar: no se le manda nada.
            if matches!(delegation.hold, Some(Hold::Restoring(_))) {
                delegation.cancel_restore();
                let result = outcome(&request.session, &delegation.backend, "cancelled", "", None, Duration::ZERO, Vec::new());
                for (_, waiter) in delegation.waiters.drain(..) {
                    let _ = waiter.send(Ok(result.clone()));
                }
                return Ok(json!({ "session": request.session, "status": "cancelled" }));
            }
        }
        // Los que esperan reciben `cancelled` al llegar el resultado.
        self.gate_cancel(&request.session, super::gate::CancelBy::Parent);
        self.interrupt_chat(&request.session, cx);
        self.sync_tag(&request.session);
        Ok(json!({ "session": request.session, "status": "cancel_requested" }))
    }

    /// Cierra el proceso del hijo; queda en la lista para leerlo o retomarlo. Su worktree se
    /// revisa fuera del hilo y el pedido se contesta al terminar.
    fn hub_close(&mut self, body: Value, caller: &Caller, reply: mpsc::Sender<HubReply>, cx: &mut Context<Self>) {
        let (session, closed, work) = match self.close_child(body, caller, cx) {
            Ok(closed) => closed,
            Err(fault) => {
                let _ = reply.send(Err(fault));
                return;
            }
        };
        let Some(work) = work else {
            let _ = reply.send(Ok(closed));
            return;
        };
        let path = work.path.clone();
        let mut slow = closed.clone();
        slow["note"] = json!(format!("todavía estoy revisando su worktree en «{}»: se quita solo si no tiene trabajo sin fusionar (míralo con atic_worktrees)", path.display()));
        self.reply_after_job(
            reply,
            slow,
            move || child_worktree::cleanup_child(&work),
            move |view, cleanup, cx| {
                view.end_cleaning(&session, cx);
                Ok(closed_reply(closed, &path, cleanup))
            },
            cx,
        );
    }

    /// La parte de `atic_close` que no toca git: corta al hijo y, si hay que revisar su
    /// worktree, lo deja ocupado y lo devuelve.
    fn close_child(&mut self, body: Value, caller: &Caller, cx: &mut Context<Self>) -> Result<(String, Value, Option<ChildWorktree>), HubFault> {
        let request: SessionBody = parse(body)?;
        self.owned_mut(caller, &request.session)?;
        self.refuse_away(&request.session)?;
        self.drop_queued(&request.session);
        self.forget_delegation(&request.session);
        let chat = self.owned_mut(caller, &request.session)?;
        let live = chat.live;
        let worktree = chat.delegation.as_ref().and_then(|d| d.worktree.clone());
        let Some(delegation) = chat.delegation.as_mut() else {
            return Err(HubFault::new("not_found", "no hay una tarea delegada con esa clave"));
        };
        delegation.wake = false;
        // Con git corriendo en su carpeta no se la puede quitar ahora.
        let note = match delegation.hold {
            Some(Hold::Cleaning { .. }) => Some("ya estaba revisando su worktree"),
            Some(_) if delegation.gate.checking => Some("estaba comprobando su trabajo: corté las comprobaciones y conservo su worktree"),
            Some(_) => Some("todavía estaba guardando o recreando su worktree: lo conservo"),
            None => None,
        };
        delegation.cancel_restore();
        let waiters = std::mem::take(&mut delegation.waiters);
        let (backend, elapsed) = (delegation.backend.clone(), delegation.started.elapsed());
        for (_, waiter) in waiters {
            let _ = waiter.send(Ok(outcome(&request.session, &backend, "cancelled", "", None, elapsed, Vec::new())));
        }
        self.gate_cancel(&request.session, super::gate::CancelBy::Closed);
        // El worktree se quita solo si no tiene trabajo sin fusionar; si lo
        // hay, se conserva y se avisa. Jamás `--force` automático.
        let work = worktree.filter(|_| note.is_none() && self.begin_cleaning(&request.session));
        if live {
            self.retire(&request.session, cx);
        }
        // Su copia de la app (`atic_app`) se cierra con él.
        super::app_view::close(&request.session);
        // Cerrar a un hijo que trabajaba libera su cupo.
        self.start_queued(cx);
        let mut closed = json!({ "session": request.session, "status": "closed" });
        if let Some(note) = note {
            closed["note"] = json!(note);
        }
        Ok((request.session, closed, work))
    }

    // --- Git fuera del hilo ----------------------------------------------------------------

    /// Corre `job` (git) en segundo plano y contesta con lo que arme `done` en el hilo de la
    /// ventana. Si tarda más que `SLOW_REPLY`, contesta `slow` y `done` corre igual al terminar:
    /// la respuesta sale una sola vez.
    fn reply_after_job<T: Send + 'static>(
        &mut self,
        reply: mpsc::Sender<HubReply>,
        slow: Value,
        job: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) -> HubReply + 'static,
        cx: &mut Context<Self>,
    ) {
        let scan = cx.background_executor().spawn(async move { job() });
        cx.spawn(async move |this, cx| {
            let deadline = cx.background_executor().timer(SLOW_REPLY);
            let mut reply = Some(reply);
            let result = match select(Box::pin(scan), Box::pin(deadline)).await {
                Either::Left((result, _)) => result,
                Either::Right((_, scan)) => {
                    if let Some(reply) = reply.take() {
                        let _ = reply.send(Ok(slow));
                    }
                    scan.await
                }
            };
            let answer = this.update(cx, |view, cx| {
                let answer = done(view, result, cx);
                cx.notify();
                answer
            });
            if let (Some(reply), Ok(answer)) = (reply, answer) {
                let _ = reply.send(answer);
            }
        })
        .detach();
    }

    /// Deja al hijo ocupado mientras se le revisa o se le quita el worktree. `false` si no es un
    /// hijo o ya tiene git corriendo.
    fn begin_cleaning(&mut self, key: &str) -> bool {
        let Some(delegation) = self.chats.iter_mut().find(|c| c.key == key).and_then(|c| c.delegation.as_mut()) else {
            return false;
        };
        if delegation.held() {
            return false;
        }
        delegation.hold = Some(Hold::Cleaning { again: None, queue: None });
        true
    }

    /// Como `begin_cleaning`, para el hijo que trabaja en `path` (la tarjeta). `Ok(None)` si ya
    /// no hay conversación suya; `Err` si tiene git corriendo en él.
    pub(super) fn begin_cleaning_of(&mut self, path: &Path) -> Result<Option<String>, ()> {
        let key = self.chats.iter().find(|c| works_in(c, path)).map(|c| c.key.clone());
        match key {
            Some(key) if !self.begin_cleaning(&key) => Err(()),
            key => Ok(key),
        }
    }

    /// Terminó la limpieza: sigue lo que quedó esperando (un turno que terminó, la cola).
    pub(super) fn end_cleaning(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(delegation) = self.chats.iter_mut().find(|c| c.key == key).and_then(|c| c.delegation.as_mut()) else {
            return;
        };
        if !delegation.cleaning() {
            return;
        }
        let Some(Hold::Cleaning { again, queue }) = delegation.hold.take() else {
            return;
        };
        if let Some((ended, error)) = again {
            self.delegate_finished(key, ended, error, cx);
        }
        if let Some(interrupted) = queue {
            self.flush_queue(key, interrupted, cx);
        }
        self.start_queued(cx);
        cx.notify();
    }

    /// Tras cerrar una conversación: su worktree se revisa fuera del hilo y se quita solo si no
    /// tiene trabajo sin fusionar; si se conserva, se avisa. Si otra ya trabaja ahí, no se toca.
    pub(super) fn clean_closed_worktree(&mut self, work: ChildWorktree, cx: &mut Context<Self>) {
        if self.chats.iter().any(|c| works_in(c, &work.path)) {
            return;
        }
        let path = work.path.clone();
        let scan = cx.background_executor().spawn(async move { child_worktree::cleanup_child(&work) });
        cx.spawn(async move |this, cx| {
            if let child_worktree::Cleanup::Kept { reason } = scan.await {
                let _ = this.update(cx, |view, cx| {
                    view.show_toast(format!("Se conserva el worktree de ese subagente en «{}»: {}", path.display(), reason), cx)
                });
            }
        })
        .detach();
    }

    /// Quien delegó contesta un permiso de su hijo (solo su padre o un ancestro): puede
    /// rechazarlo, y aprobarlo solo si su propio modo ya no pregunta (`parent_may_allow`).
    /// Lo demás lo contesta el usuario, en la conversación del hijo. Aprobar vale por esta
    /// vez: las reglas de «permitir siempre» solo las agrega el usuario.
    fn hub_permission(&mut self, body: Value, caller: &Caller, cx: &mut Context<Self>) -> HubReply {
        let request: PermissionBody = parse(body)?;
        let allow = match request.decision.as_str() {
            "allow" | "allow_always" => true,
            "deny" => false,
            other => return Err(bad_request(format!("`decision` es allow o deny (llegó «{other}»)"))),
        };
        let decides = self.configs.orchestrator_decides;
        let parent_mode = match caller {
            Caller::Session(key) => self.chats.iter().find(|c| &c.key == key).map(|chat| self.mode_of(chat)),
            Caller::External => None,
        };
        let chat = self.owned_mut(caller, &request.session)?;
        let index = match request.permission_id.as_deref() {
            Some(id) => chat.permissions.iter().position(|p| p.request_id == id),
            None => (!chat.permissions.is_empty()).then_some(0),
        }
        .ok_or_else(|| HubFault::new("not_found", "el subagente no tiene ese permiso esperando"))?;
        // La pregunta por la cuota no la contesta un agente, ni para rechazarla: se perdería
        // lo que quedó esperando la respuesta.
        if chat.permissions[index].tool == super::quota_gate::QUOTA_TOOL || (allow && !parent_may_allow(parent_mode.as_deref(), &chat.permissions[index].tool, decides)) {
            return Err(HubFault::new("needs_user", NEEDS_USER));
        }
        let permission = chat.permissions.remove(index);
        let result = if allow { json!({ "behavior": "allow", "updatedInput": permission.input }) } else { json!({ "behavior": "deny", "message": denial(request.message.as_deref()) }) };
        self.asks.remove(&permission.request_id);
        self.fire("permission", json!({ "key": request.session, "requestId": permission.request_id, "result": result }), cx);
        let applied = if allow { "allow" } else { "deny" };
        Ok(json!({ "ok": true, "applied": applied }))
    }

    /// Crea el hijo sin mandarle nada; el primer turno va con `atic_prompt`. Con
    /// aislamiento, como `hub_delegate`: el worktree (y su `setup`) se prepara
    /// fuera del hilo de la interfaz y se contesta al terminar.
    fn hub_spawn(&mut self, body: Value, caller: &Caller, reply: mpsc::Sender<HubReply>, cx: &mut Context<Self>) {
        let (request, build) = match self.check_spawn(body, caller) {
            Ok(checked) => checked,
            Err(fault) => {
                let _ = reply.send(Err(fault));
                return;
            }
        };
        let Some(build) = build else {
            let _ = reply.send(self.create_child(&request, caller, false).map(|(key, ..)| json!({ "session": key })));
            return;
        };
        let caller = caller.clone();
        let child_key = build.child_key.clone();
        let scan = cx.background_executor().spawn(async move { child_worktree::build_blocking(&build) });
        cx.spawn(async move |this, cx| {
            let built = scan.await;
            let _ = this.update(cx, |view, cx| {
                let _ = reply.send(view.finish_spawn(&request, &caller, child_key, built, cx));
                cx.notify();
            });
        })
        .detach();
    }

    /// Lo que se valida de un `spawn` antes de tocar el disco; con aislamiento, el
    /// worktree a crear.
    fn check_spawn(&mut self, body: Value, caller: &Caller) -> Result<(DelegateBody, Option<child_worktree::WorktreeRequest>), HubFault> {
        let request: DelegateBody = parse(body)?;
        // `spawn` no lleva encargo: no hay qué dejar esperando al usuario.
        if let Some((_, model)) = self.model_gate(caller, &request)? {
            return Err(HubFault::new("model_spends", format!("«{model}» gasta cuota o saldo: pídelo con atic_delegate, que le pregunta al usuario, o usa un modelo con `free: true`")));
        }
        let target = self.quota_target(caller, &request);
        self.quota_refuses_spawn(target)?;
        let opts = parse_isolate_opts(&request)?;
        if let IsolatePlan::Shared { .. } = plan_isolation(&opts, request.role.as_deref())? {
            return Ok((request, None));
        }
        let (parent_cwd, parent_id) = self.worktree_context(caller, &request, false)?;
        let build = child_worktree::WorktreeRequest {
            parent_cwd,
            parent_key: parent_id,
            child_key: self.new_key(),
            label: first_words(&request.text),
            title: request.label.clone().unwrap_or_default(),
            from: self.title_of(caller),
            base: opts.base.clone(),
            owns: opts.owns.clone(),
            keep: opts.keep,
            integrate: opts.integrate,
            explicit_worktree: opts.isolation == Some(Isolation::Worktree),
        };
        Ok((request, Some(build)))
    }

    /// Terminó de crearse el worktree de un `spawn`: se abre al hijo con él (o
    /// compartido si no había repo), sin dejar nada a medias si no se puede.
    fn finish_spawn(
        &mut self,
        request: &DelegateBody,
        caller: &Caller,
        child_key: String,
        built: Result<child_worktree::BuildOutcome, String>,
        cx: &mut Context<Self>,
    ) -> HubReply {
        let created = match built.map_err(|message| HubFault::new("worktree_failed", message))? {
            child_worktree::BuildOutcome::SharedFallback { .. } => self.create_child(request, caller, false),
            child_worktree::BuildOutcome::Worktree(built) => {
                let created = self.create_child_with(request, caller, false, Some(child_key), Some(built.clone()));
                if created.is_err() {
                    drop_worktree(built.child, cx);
                }
                created
            }
        };
        created.map(|(key, ..)| json!({ "session": key }))
    }

    /// Un trozo de la última respuesta del hijo, sin darle otro turno: lo que `atic_delegate`
    /// recortó (`clip_reply`) y lo que sigue. Solo quien lo delegó.
    fn hub_read(&mut self, body: Value, caller: &Caller) -> HubReply {
        let request: ReadBody = parse(body)?;
        let chat = self.owned_mut(caller, &request.session)?;
        let backend = chat.delegation.as_ref().map(|d| d.backend.clone()).unwrap_or_default();
        let text = chat.last_reply();
        Ok(read_slice(&request.session, &backend, &text, request.offset.unwrap_or(0), request.limit))
    }

    fn hub_rename(&mut self, body: Value, caller: &Caller) -> HubReply {
        let request: RenameBody = parse(body)?;
        let label = request.label.trim().to_string();
        if label.is_empty() {
            return Err(bad_request("falta `label`"));
        }
        self.owned_mut(caller, &request.session)?.title = label;
        Ok(json!({ "session": request.session, "label": request.label.trim() }))
    }

    // --- Integración de worktrees (fase 3) -----------------------------------------------------

    /// El padre sobre el que se pide: quien pide, o el descendiente pedido si
    /// es suyo. Desde fuera, el pedido (o `external`).
    fn integrate_parent(&self, caller: &Caller, asked: Option<&str>) -> Result<String, HubFault> {
        let asked = asked.map(str::trim).filter(|padre| !padre.is_empty());
        match caller {
            Caller::Session(own) => {
                let Some(padre) = asked else {
                    return Ok(own.clone());
                };
                if padre == own.as_str() || self.caller_owns(caller, padre) {
                    return Ok(padre.to_string());
                }
                Err(HubFault::new("not_your_child", "esa integración no la pediste tú"))
            }
            Caller::External => Ok(asked.unwrap_or(EXTERNAL).to_string()),
        }
    }

    /// Lo pedido a `/v1/worktrees`: los worktrees de mis hijos, con su estado. Git corre por
    /// cada uno (`vista_worktree`): se arma y se contesta fuera del hilo.
    fn hub_worktrees(&self, body: Value, caller: &Caller, reply: mpsc::Sender<HubReply>, cx: &mut Context<Self>) {
        let filas = match self.filas_worktrees(body, caller) {
            Ok(filas) => filas,
            Err(fault) => {
                let _ = reply.send(Err(fault));
                return;
            }
        };
        cx.background_executor()
            .spawn(async move {
                let vistas: Vec<Value> = filas.iter().map(vista_worktree).collect();
                let _ = reply.send(Ok(json!({ "worktrees": vistas })));
            })
            .detach();
    }

    /// Qué hijos se piden en `/v1/worktrees`, sin tocar git. Un padre solo ve lo suyo.
    fn filas_worktrees(&self, body: Value, caller: &Caller) -> Result<Vec<FilaWorktree>, HubFault> {
        let request: WorktreesBody = parse(body)?;
        let propias = match caller {
            Caller::Session(clave) => clave.clone(),
            Caller::External => EXTERNAL.to_string(),
        };
        let pedidas: Option<Vec<String>> = request.sessions.filter(|lista| !lista.is_empty());
        if let Some(lista) = pedidas.as_ref() {
            for sesion in lista {
                if !self.caller_owns(caller, sesion) {
                    return Err(HubFault::new("not_your_child", format!("«{sesion}» no lo delegaste tú")));
                }
            }
        }
        let mut filas = Vec::new();
        if let Some(lista) = pedidas.as_ref() {
            for sesion in lista {
                let Some(chat) = self.chats.iter().find(|chat| &chat.key == sesion) else {
                    return Err(HubFault::new("not_found", format!("no hay una tarea delegada «{sesion}»")));
                };
                let padre = chat.delegation.as_ref().map(|d| d.parent.clone()).unwrap_or_default();
                filas.push(fila_worktree(&padre, chat));
            }
        } else {
            for chat in &self.chats {
                if chat.delegation.as_ref().is_some_and(|d| d.parent == propias) {
                    filas.push(fila_worktree(&propias, chat));
                }
            }
        }
        Ok(filas)
    }

    /// Lo pedido a `/v1/integration`: cómo va la integración del padre. Sin efectos: lee el
    /// registro de la última fusión y, fuera del hilo, git.
    fn hub_integration_status(&self, body: Value, caller: &Caller, reply: mpsc::Sender<HubReply>, cx: &mut Context<Self>) {
        let pedido = match self.pedido_integracion(body, caller) {
            Ok(pedido) => pedido,
            Err(fault) => {
                let _ = reply.send(Err(fault));
                return;
            }
        };
        cx.background_executor()
            .spawn(async move {
                let _ = reply.send(Ok(informe_integracion(pedido)));
            })
            .detach();
    }

    fn pedido_integracion(&self, body: Value, caller: &Caller) -> Result<PedidoIntegracion, HubFault> {
        let request: IntegrationStatusBody = parse(body)?;
        let parent = self.integrate_parent(caller, request.parent.as_deref())?;
        let foto = integrate::foto(&parent);
        let rama = foto.as_ref().map(|foto| foto.rama.clone()).unwrap_or_else(|| integrate::rama_integracion(&parent));
        let respaldo = self.chats.iter().filter(|chat| chat.delegation.as_ref().is_some_and(|d| d.parent == parent)).find_map(|chat| {
            chat.delegation.as_ref().and_then(|d| d.worktree.clone())
        });
        let repo = foto.as_ref().map(|foto| foto.repo.clone()).or_else(|| respaldo.as_ref().map(|w| w.repo_root.clone()));
        let base = foto.as_ref().map(|foto| foto.base.clone()).or_else(|| respaldo.as_ref().map(|w| w.base_commit.clone()));
        let ruta = foto.as_ref().map(|foto| foto.ruta.clone());
        let en_cola = |clave: &str| self.queued_children.iter().any(|(pendiente, _)| pendiente == clave);
        let mut hijos = Vec::new();
        for chat in &self.chats {
            let Some(delegacion) = chat.delegation.as_ref().filter(|d| d.parent == parent) else {
                continue;
            };
            let Some(trabajo) = delegacion.worktree.as_ref() else {
                continue;
            };
            if integrate::is_discarded(&parent, &chat.key) {
                continue;
            }
            let terminado = !chat.busy && !delegacion.turn_in_flight() && !en_cola(&chat.key) && delegacion.last.is_some();
            hijos.push((chat.key.clone(), trabajo.branch.clone(), terminado));
        }
        let conflictos: Vec<Value> = foto
            .as_ref()
            .map(|foto| {
                foto.conflictos
                    .iter()
                    .map(|conflicto| json!({ "session": conflicto.session, "branch": conflicto.branch, "files": conflicto.files }))
                    .collect()
            })
            .unwrap_or_default();
        let descartados: Vec<String> = foto.as_ref().map(|foto| foto.descartados.clone()).unwrap_or_default();
        Ok(PedidoIntegracion { parent, rama, repo, base, ruta, hijos, conflictos, descartados })
    }

    /// Reúne las ramas a fusionar del padre y deja la fusión marcada en curso
    /// (`try_start`). `sessions` vacío = todos los terminados sin fusionar, en
    /// orden de término. Devuelve el trabajo bloqueante y qué se omitió.
    fn empezar_integracion(
        &self,
        parent: &str,
        caller: &Caller,
        sessions: Option<Vec<String>>,
        message: Option<String>,
    ) -> Result<(integrate::Mezcla, Vec<String>), HubFault> {
        let pedidas: Option<Vec<String>> = sessions.filter(|lista| !lista.is_empty());
        if let Some(lista) = pedidas.as_ref() {
            for sesion in lista {
                if !self.caller_owns(caller, sesion) {
                    return Err(HubFault::new("not_your_child", format!("«{sesion}» no lo delegaste tú")));
                }
            }
        }
        // Hijos directos con worktree, en orden de término; los que terminaron
        // después van al final.
        let orden = integrate::finish_order(parent);
        let mut candidatos: Vec<&Chat> =
            self.chats.iter().filter(|chat| chat.delegation.as_ref().is_some_and(|d| d.parent == parent && d.worktree.is_some())).collect();
        candidatos.sort_by_key(|chat| orden.iter().position(|clave| clave == &chat.key).unwrap_or(usize::MAX));
        if let Some(lista) = pedidas.as_ref() {
            candidatos.retain(|chat| lista.contains(&chat.key));
        }
        let en_cola = |clave: &str| self.queued_children.iter().any(|(pendiente, _)| pendiente == clave);
        let mut ramas = Vec::new();
        let mut omitidos = Vec::new();
        let mut repo_base: Option<(PathBuf, String)> = None;
        for chat in candidatos {
            let Some(delegacion) = chat.delegation.as_ref() else {
                continue;
            };
            let Some(trabajo) = delegacion.worktree.as_ref() else {
                continue;
            };
            let pedida = pedidas.as_ref().is_some_and(|lista| lista.contains(&chat.key));
            if integrate::is_discarded(parent, &chat.key) && !pedida {
                omitidos.push(format!("{}: descartado", chat.key));
                continue;
            }
            if delegacion.cleaning() {
                omitidos.push(format!("{}: se está revisando su worktree", chat.key));
                continue;
            }
            if chat.busy || delegacion.held() || en_cola(&chat.key) {
                omitidos.push(format!("{}: sigue trabajando", chat.key));
                continue;
            }
            // Sin pedirla por su nombre, una rama que no pasó las comprobaciones no entra.
            if delegacion.gate.failed() && !pedida {
                omitidos.push(format!("{}: no pasó las comprobaciones (pídela en `sessions` si la quieres igual)", chat.key));
                continue;
            }
            if delegacion.last.is_none() {
                omitidos.push(format!("{}: todavía no terminó su primer turno", chat.key));
                continue;
            }
            if repo_base.is_none() {
                repo_base = Some((trabajo.repo_root.clone(), trabajo.base_commit.clone()));
            }
            ramas.push(integrate::RamaHijo { session: chat.key.clone(), branch: trabajo.branch.clone() });
        }
        // Pedidas que ya no están o van compartidas: se avisan, no se inventan.
        if let Some(lista) = pedidas.as_ref() {
            for sesion in lista {
                let conocida = ramas.iter().any(|rama| &rama.session == sesion) || omitidos.iter().any(|nota| nota.starts_with(sesion.as_str()));
                if !conocida {
                    omitidos.push(format!("{sesion}: no tiene worktree o ya no está"));
                }
            }
        }
        if ramas.is_empty() {
            let detalle = if omitidos.is_empty() {
                "no tienes hijos con worktree para fusionar".to_string()
            } else {
                format!("no queda nada para fusionar ({})", omitidos.join("; "))
            };
            return Err(bad_request(detalle));
        }
        if !integrate::try_start(parent) {
            return Err(HubFault::new("busy", "ya hay una fusión en curso para esta integración: espera su aviso"));
        }
        let (repo, base) = repo_base.expect("hay ramas: hay repo y base");
        let ruta = integrate::dir_integracion(&repo, parent)
            .ok_or_else(|| HubFault::new("worktree_failed", "no encontré la carpeta de datos de Atic"))?;
        if let Some(mensaje) = message.as_deref().map(str::trim).filter(|mensaje| !mensaje.is_empty()) {
            omitidos.push(format!("nota: cada fusión commitea como «Fusionar <rama>»; tu mensaje («{mensaje}») no se usa"));
        }
        let mezcla = integrate::Mezcla { repo, base, rama: integrate::rama_integracion(parent), ruta, ramas };
        Ok((mezcla, omitidos))
    }

    /// La fusión en segundo plano y su informe al terminar (ver `hub_integrate`
    /// y `maybe_auto_integrate`).
    fn correr_integracion(&mut self, parent: String, caller: Caller, mezcla: integrate::Mezcla, resolve: bool, cx: &mut Context<Self>) {
        let copia = mezcla.clone();
        let scan = cx.background_executor().spawn(async move { integrate::mezclar(&copia) });
        cx.spawn(async move |this, cx| {
            let informe = scan.await;
            let _ = this.update(cx, |view, cx| view.terminar_integracion(parent, caller, informe, mezcla, resolve, cx));
        })
        .detach();
        cx.notify();
    }

    /// «Fusionar» y «Resolver con agente» de la tarjeta del hijo: lo mismo que
    /// `atic_integrate` para ese hijo solo. `resolve` encarga el resolvedor si
    /// choca. El informe llega al padre y un aviso al usuario.
    pub(super) fn integrate_child(&mut self, child_key: &str, resolve: bool, cx: &mut Context<Self>) {
        let Some(parent) = self.chats.iter().find(|chat| chat.key == child_key).and_then(|chat| chat.delegation.as_ref()).map(|d| d.parent.clone()) else {
            return;
        };
        let caller = Caller::Session(parent.clone());
        match self.empezar_integracion(&parent, &caller, Some(vec![child_key.to_string()]), None) {
            Ok((mezcla, _)) => {
                self.show_toast(crate::i18n::t("pill.code.worktree.merging"), cx);
                self.correr_integracion(parent, caller, mezcla, resolve, cx);
            }
            Err(fault) => {
                let reason = fault.message;
                self.show_toast(tf("pill.code.worktree.mergeFailed", &[("reason", &reason)]), cx);
            }
        }
    }

    /// Fusiona las ramas terminadas del padre en su rama de integración, en
    /// segundo plano: contesta `running` al tiro y despierta al padre con el
    /// informe (fusionadas, conflictos, omitidas). Como `hub_delegate`.
    fn hub_integrate(&mut self, body: Value, caller: &Caller, reply: mpsc::Sender<HubReply>, cx: &mut Context<Self>) {
        let request: IntegrateBody = match parse(body) {
            Ok(request) => request,
            Err(fault) => {
                let _ = reply.send(Err(fault));
                return;
            }
        };
        let parent = match caller {
            Caller::Session(clave) => clave.clone(),
            Caller::External => EXTERNAL.to_string(),
        };
        let resolve = request.resolve_conflicts.unwrap_or(true);
        let (mezcla, omitidos) = match self.empezar_integracion(&parent, caller, request.sessions, request.message) {
            Ok(preparo) => preparo,
            Err(fault) => {
                let _ = reply.send(Err(fault));
                return;
            }
        };
        let sesiones: Vec<String> = mezcla.ramas.iter().map(|rama| rama.session.clone()).collect();
        let revision = self.review_warnings(&sesiones);
        self.correr_integracion(parent, caller.clone(), mezcla, resolve, cx);
        let mut respuesta = json!({ "status": "running", "hint": "La fusión corre en segundo plano; su informe te llega solo como mensaje. Termina tu turno.", "sessions": sesiones });
        if !omitidos.is_empty() {
            respuesta["omitidos"] = json!(omitidos);
        }
        if !revision.is_empty() {
            respuesta["revision"] = json!(revision);
        }
        let _ = reply.send(Ok(respuesta));
    }

    /// Llegó la fusión en segundo plano: se guarda, se avisa al padre y, si
    /// hubo choques y corresponde, se encarga un resolvedor. Corre en el hilo
    /// de la ventana.
    fn terminar_integracion(
        &mut self,
        parent: String,
        caller: Caller,
        informe: worktrees::Result<worktrees::MergeReport>,
        mezcla: integrate::Mezcla,
        resolve: bool,
        cx: &mut Context<Self>,
    ) {
        integrate::end_run(&parent);
        let sesion_de = |rama: &str| {
            mezcla.ramas.iter().find(|hijo| hijo.branch == rama).map(|hijo| hijo.session.clone()).unwrap_or_default()
        };
        match informe {
            Err(error) => {
                self.show_toast(tf("pill.code.worktree.mergeFailed", &[("reason", &error.to_string())]), cx);
                self.wake_parent(&parent, integration_message(&format!("No pude fusionar en `{}`: {error}. Tu checkout no se tocó.", mezcla.rama)), cx);
            }
            Ok(report) => {
                let fusionadas: Vec<String> =
                    report.merged.iter().map(|rama| sesion_de(rama)).filter(|sesion| !sesion.is_empty()).collect();
                let conflictos: Vec<integrate::Conflicto> = report
                    .conflicts
                    .iter()
                    .map(|conflicto| integrate::Conflicto {
                        session: sesion_de(&conflicto.branch),
                        branch: conflicto.branch.clone(),
                        files: conflicto.files.iter().map(|ruta| ruta.to_string_lossy().replace('\\', "/")).collect(),
                    })
                    .collect();
                integrate::remember_run(&parent, &report.integration_branch, &report.integration_path, &mezcla.repo, &mezcla.base, &fusionadas, conflictos.clone());
                for sesion in &fusionadas {
                    self.forget_delegation(sesion);
                }
                let resolvedor = if resolve && !conflictos.is_empty() {
                    self.lanzar_resolvedor(&parent, &caller, &mezcla.rama, &report.integration_path, &conflictos, cx)
                } else {
                    None
                };
                if let Some(clave) = resolvedor.as_deref() {
                    integrate::set_resolver(&parent, clave);
                }
                let mut texto = integrate::aviso_fusion(&mezcla.rama, &report.integration_path, &fusionadas, &conflictos, &report.skipped, resolvedor.as_deref());
                for nota in &report.notes {
                    texto.push_str(&format!("\n{nota}."));
                }
                self.show_toast(tf("pill.code.worktree.mergeDone", &[("merged", &fusionadas.len().to_string()), ("conflicts", &conflictos.len().to_string())]), cx);
                self.ensure_pending(cx);
                self.wake_parent(&parent, integration_message(&texto), cx);
            }
        }
        cx.notify();
    }

    /// Un hijo nuevo de rol `implementation` que resuelve los choques en el
    /// worktree de integración, con la misma maquinaria que `create_child`: ya
    /// está en esa carpeta y en esa rama, fusiona él cada rama y commitea.
    /// `None` si no se pudo crear (los conflictos ya se avisaron igual).
    fn lanzar_resolvedor(
        &mut self,
        parent: &str,
        caller: &Caller,
        integracion: &str,
        ruta: &Path,
        conflictos: &[integrate::Conflicto],
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let mut archivos: Vec<String> = conflictos.iter().flat_map(|conflicto| conflicto.files.iter().cloned()).collect();
        archivos.sort();
        archivos.dedup();
        let _ = parent;
        let texto = integrate::encargo_resolvedor(ruta, integracion, conflictos);
        let pedido = DelegateBody {
            backend: None,
            cwd: Some(ruta.to_string_lossy().into_owned()),
            text: texto.clone(),
            permission_mode: None,
            model: None,
            effort: None,
            label: Some(format!("Resolver conflictos de {integracion}")),
            parent: None,
            depth: 0,
            wait_s: None,
            mode: None,
            role: Some("implementation".to_string()),
            kind: None,
            isolation: Some("shared".to_string()),
            owns: Some(archivos),
            base: None,
            keep: Some(false),
            integrate: None,
            account: None,
        };
        // Con el filtro de gasto, un modelo que el usuario no eligió no resuelve choques solo.
        if self.model_gate(caller, &pedido).ok()?.is_some() {
            return None;
        }
        let (clave, en_cola, _) = self.create_child(&pedido, caller, true).ok()?;
        let texto = self.child_start_text(&clave, Some("implementation"), &texto);
        if en_cola {
            self.queued_children.push((clave.clone(), texto));
        } else {
            self.start_child_turn(&clave, texto, cx);
        }
        Some(clave)
    }

    /// Si el hijo que terminó pedía `integrate: "auto"` y ya no queda ninguno
    /// trabajando ni en cola, se fusiona solo y se avisa al padre.
    pub(super) fn maybe_auto_integrate(&mut self, parent: &str, cx: &mut Context<Self>) {
        if self.chats.iter().find(|chat| chat.key == parent).is_none() {
            return;
        }
        let trabajando = self.chats.iter().any(|chat| chat.busy && chat.delegation.as_ref().is_some_and(|d| d.parent == parent));
        if trabajando {
            return;
        }
        let en_cola =
            self.queued_children.iter().any(|(clave, _)| self.chats.iter().any(|chat| &chat.key == clave && chat.delegation.as_ref().is_some_and(|d| d.parent == parent)));
        if en_cola {
            return;
        }
        if self.review_holds_integration(parent) {
            return;
        }
        // Un hermano que aún guarda su trabajo: se integra cuando termine él.
        let mut guardando = false;
        for chat in &mut self.chats {
            if let Some(delegacion) = chat.delegation.as_mut().filter(|d| d.parent == parent) {
                if let Some(Hold::Finishing { auto, .. }) = delegacion.hold.as_mut() {
                    *auto = true;
                    guardando = true;
                }
            }
        }
        if guardando {
            return;
        }
        let hay_terminados = self.chats.iter().any(|chat| {
            let Some(delegacion) = chat.delegation.as_ref() else {
                return false;
            };
            delegacion.parent == parent
                && delegacion.worktree.is_some()
                && !chat.busy
                && delegacion.last.is_some()
                && !integrate::is_discarded(parent, &chat.key)
        });
        if !hay_terminados {
            return;
        }
        let caller = Caller::Session(parent.to_string());
        match self.empezar_integracion(parent, &caller, None, None) {
            Ok((mezcla, _)) => self.correr_integracion(parent.to_string(), caller, mezcla, true, cx),
            Err(error) => {
                tracing::debug!(parent = %parent, mensaje = %error.message, "atic code: no se pudo disparar la integración automática");
            }
        }
    }

    /// Lo pedido a `/v1/discard`: saca hijos de la integración pendiente. Por
    /// defecto solo marca (sus ramas no se fusionan); con `delete_branch` o
    /// `remove_worktree` borra. El git va fuera del hilo (`descartar`).
    fn hub_discard(&mut self, body: Value, caller: &Caller, reply: mpsc::Sender<HubReply>, cx: &mut Context<Self>) {
        let (pendientes, opciones) = match self.preparar_descarte(body, caller) {
            Ok(preparado) => preparado,
            Err(fault) => {
                let _ = reply.send(Err(fault));
                return;
            }
        };
        let marcas: Vec<(String, String)> = pendientes.iter().map(|p| (p.padre.clone(), p.sesion.clone())).collect();
        // Solo lo que se va a borrar queda ocupado mientras tanto.
        let mut ocupados = Vec::new();
        if opciones.borra() {
            for pendiente in &pendientes {
                if self.begin_cleaning(&pendiente.sesion) {
                    ocupados.push(pendiente.sesion.clone());
                }
            }
        }
        let slow = json!({ "status": "running", "note": "todavía estoy revisando sus worktrees: míralo con atic_worktrees en un momento. Con trabajo sin fusionar y sin `force` no se toca nada" });
        self.reply_after_job(
            reply,
            slow,
            move || descartar(&pendientes, opciones),
            move |view, result, cx| {
                // Antes de soltarlos: que ninguna integración alcance a tomarlos.
                if result.is_ok() {
                    for (padre, sesion) in &marcas {
                        integrate::mark_discarded(padre, std::slice::from_ref(sesion));
                        view.forget_delegation(sesion);
                    }
                }
                for sesion in &ocupados {
                    view.end_cleaning(sesion, cx);
                }
                result
            },
            cx,
        );
    }

    fn preparar_descarte(&self, body: Value, caller: &Caller) -> Result<(Vec<PorDescartar>, OpcionesDescarte), HubFault> {
        let request: DiscardBody = parse(body)?;
        let sesiones: Vec<String> =
            request.sessions.into_iter().map(|sesion| sesion.trim().to_string()).filter(|sesion| !sesion.is_empty()).collect();
        if sesiones.is_empty() {
            return Err(bad_request("pasa al menos una sesión en `sessions`: sin sesiones no hay nada que descartar"));
        }
        for sesion in &sesiones {
            if !self.caller_owns(caller, sesion) {
                return Err(HubFault::new("not_your_child", format!("«{sesion}» no lo delegaste tú")));
            }
            self.refuse_away(sesion)?;
        }
        let opciones = OpcionesDescarte {
            borrar_rama: request.delete_branch.unwrap_or(false),
            quitar_worktree: request.remove_worktree.unwrap_or(false),
            fuerza: request.force.unwrap_or(false),
        };
        let mut pendientes = Vec::new();
        for sesion in &sesiones {
            let Some(chat) = self.chats.iter().find(|chat| &chat.key == sesion) else {
                return Err(HubFault::new("not_found", format!("no hay una tarea delegada «{sesion}»")));
            };
            if opciones.borra() && chat.delegation.as_ref().is_some_and(Delegation::held) {
                return Err(HubFault::new("busy", format!("«{sesion}» todavía está guardando su trabajo: espera su resultado antes de borrar")));
            }
            let padre = chat.delegation.as_ref().map(|d| d.parent.clone()).unwrap_or_default();
            let trabajo = chat.delegation.as_ref().and_then(|d| d.worktree.clone());
            let rama = integrate::foto(&padre).map(|foto| foto.rama).unwrap_or_else(|| integrate::rama_integracion(&padre));
            pendientes.push(PorDescartar { sesion: sesion.clone(), padre, trabajo, rama });
        }
        Ok((pendientes, opciones))
    }


    /// Terminó el turno de una conversación: si es un hijo, su resultado va a quien lo
    /// espera o despierta al padre. El de un hijo aislado se entrega después de su
    /// commit de seguridad, que corre en segundo plano.
    pub(super) fn delegate_finished(&mut self, key: &str, ended: Ended, error: Option<String>, cx: &mut Context<Self>) {
        self.quota_child_ended(key, ended, cx);
        // Un revisor no entrega como los demás: se lee su veredicto (`reviewer`).
        if self.review_finished(key, ended, error.as_deref(), cx) {
            return;
        }
        let cut = self.quota_cut_note(key, ended, error.as_deref());
        let Some(chat) = self.chats.iter_mut().find(|c| c.key == key && c.delegation.is_some()) else {
            return;
        };
        match chat.delegation.as_mut().and_then(|d| d.hold.as_mut()) {
            // Aún se guarda el turno anterior (o se revisa su worktree): este se entrega después.
            Some(Hold::Finishing { again, .. } | Hold::Cleaning { again, .. }) => {
                *again = Some((ended, error));
                return;
            }
            // Recreando su worktree no hay turno suyo que cerrar.
            Some(Hold::Restoring(_)) => return,
            None => {}
        }
        unwatch(key, None);
        let mut reply = clip_reply(&chat.last_reply());
        let title = chat.title.clone();
        let Some(delegation) = chat.delegation.as_mut() else {
            return;
        };
        // Sin respuesta y con un error: el padre necesita saber por qué (un modelo sin saldo,
        // una suscripción vencida…), no solo que falló.
        if reply.trim().is_empty() {
            let reason = error.or_else(|| (delegation.backend == "opencode").then(super::acp::opencode_reason).flatten());
            if let Some(reason) = reason {
                reply = format!("Error: {reason}");
            }
        }
        if let Some(cut) = cut {
            reply = if reply.trim().is_empty() { cut } else { format!("{reply}\n\n{cut}") };
        }
        // Un turno que ningún Atic vio terminar llega con su aviso (`recover.rs`).
        self.recovery.flag_unseen(key, &mut reply);
        let turn = FinishedTurn {
            key: key.to_string(),
            ended,
            reply,
            title,
            parent: delegation.parent.clone(),
            backend: delegation.backend.clone(),
            role: delegation.role.clone(),
            elapsed: delegation.started.elapsed(),
            pending: delegation.pending(),
            checks: None,
        };
        let worktree = delegation.worktree.clone();
        // El agente que resolvía conflictos: hay que mirar en git qué quedó fusionado.
        let resolutor = integrate::es_resolutor(&turn.parent, key);
        if worktree.is_none() && !resolutor {
            self.checks_done(turn, None, None, cx);
            return;
        }
        delegation.hold = Some(Hold::Finishing { again: None, auto: false, queue: None });
        let (label, failed) = (turn.title.clone(), matches!(ended, Ended::Failed));
        let (parent, child) = (turn.parent.clone(), turn.key.clone());
        let scan = cx.background_executor().spawn(async move {
            let resueltas = resolutor.then(|| integrate::resueltos_por(&parent, &child));
            let closed = worktree.map(|work| {
                let closed = child_worktree::close_turn(&work, &label, failed);
                (work, closed)
            });
            (closed, resueltas)
        });
        cx.spawn(async move |this, cx| {
            let (closed, resueltas) = scan.await;
            let _ = this.update(cx, |view, cx| {
                // Antes de entregar: quien lo pidió ya ve sin conflicto lo resuelto.
                if let Some(resueltas) = resueltas {
                    integrate::cerrar_resolutor(&turn.parent, &turn.key, &resueltas);
                }
                view.gate_turn(turn, closed, cx);
            });
        })
        .detach();
    }

    /// Entrega el resultado de un turno: a quien lo espera o al padre, libera su cupo
    /// y, si va aislado, lo apunta para la integración. La conversación del hijo pudo
    /// cerrarse mientras se guardaba: el padre igual recibe su resultado.
    pub(super) fn deliver_turn(&mut self, turn: FinishedTurn, closed: Option<(ChildWorktree, child_worktree::TurnClose)>, cx: &mut Context<Self>) {
        let FinishedTurn { key, ended, mut reply, title, parent, backend, role, elapsed, pending, checks } = turn;
        let mut result = outcome(&key, &backend, ended.as_str(), &reply, None, elapsed, Vec::new());
        if let Some(checks) = checks {
            result["checks"] = checks;
        }
        // Fase 3: si el hijo pedía integrarse solo al terminar.
        let integra_auto = closed.as_ref().is_some_and(|(work, _)| work.integrate == Integrate::Auto);
        let isolated = closed.is_some();
        let closed_work = closed.as_ref().map(|(work, _)| work.clone());
        let mut removed = false;
        let mut gone = false;
        // Hijo aislado: su estado para el padre y el usuario (rama, carpeta,
        // adelante, archivos, auto o no).
        if let Some((work, TurnClose { done, removed: gone })) = closed {
            removed = gone;
            if removed {
                let note = "Falló antes de cambiar nada: quité su worktree y su rama vacíos.";
                reply = if reply.trim().is_empty() { note.to_string() } else { format!("{reply}\n\n{note}") };
                result["text"] = json!(reply);
                result["worktree"] = json!({ "removed": true });
            } else {
                if !done.summary.is_empty() {
                    reply = if reply.trim().is_empty() { done.summary.clone() } else { format!("{reply}\n\n{}", done.summary) };
                    result["text"] = json!(reply);
                }
                let left_out: Vec<Value> =
                    done.left_out.iter().map(|o| json!({ "path": o.path.to_string_lossy().replace('\\', "/"), "reason": o.motivo.texto() })).collect();
                result["worktree"] = json!({
                    "branch": work.branch, "path": work.path, "ahead": done.ahead, "files": done.files_total,
                    "auto_commit": done.auto_committed, "left_out": left_out
                });
            }
        }
        let mut hold = None;
        let wake = match self.chats.iter_mut().find(|c| c.key == key).and_then(|c| c.delegation.as_mut()) {
            Some(delegation) => {
                hold = delegation.hold.take();
                if removed {
                    delegation.worktree = None;
                }
                delegation.last = Some(result.clone());
                let mut delivered = false;
                for (_, waiter) in delegation.waiters.drain(..) {
                    delivered |= waiter.send(Ok(result.clone())).is_ok();
                }
                std::mem::take(&mut delegation.wake) && !delivered
            }
            // Cerrada entre medio: sus esperas se fueron con ella.
            None => {
                gone = true;
                pending
            }
        };
        // Una sola vez, aunque haya dos Atic abiertos.
        let turn_id = self.chats.iter().find(|c| c.key == key).and_then(|c| c.delegation.as_ref()).map_or(0, |d| d.turn);
        let message = wake.then(|| wake_message(&key, &title, &backend, role.as_deref(), ended.as_str(), elapsed, &reply));
        self.deliver_once(&key, turn_id, &parent, message, cx);
        // El hijo terminó: su cupo es del siguiente en la cola.
        self.start_queued(cx);
        // La cerraron mientras se guardaba: recién ahora se puede revisar su worktree.
        if let Some(work) = closed_work.filter(|_| gone && !removed) {
            self.clean_closed_worktree(work, cx);
        }
        let (again, sibling_waits, queue) = match hold {
            Some(Hold::Finishing { again, auto, queue }) => (again, auto, queue),
            _ => (None, false, None),
        };
        // Terminó bien, su trabajo quedó commiteado y las comprobaciones no fallaron: la revisión
        // automática, si está puesta. Va antes de la fusión automática, que la espera.
        if isolated && !removed && ended == Ended::Done && again.is_none() && queue.is_none() && !super::gate::checks_failed(&result) {
            self.review_after_checks(&key, cx);
        }
        // Fase 3: se apunta el orden de término y, si el hijo (o un hermano que esperaba
        // este commit) pedía `integrate: "auto"` y ya no queda ninguno trabajando, se fusiona.
        if isolated {
            integrate::note_finished(&parent, &key);
            // Lo que dejó entra a «Por revisar».
            self.ensure_pending(cx);
            if integra_auto || sibling_waits {
                self.maybe_auto_integrate(&parent, cx);
            }
        }
        self.sync_tag(&key);
        // Otro turno terminó mientras tanto: se guarda y entrega ahora.
        if let Some((ended, error)) = again {
            self.delegate_finished(&key, ended, error, cx);
        }
        // La cola que esperaba el commit.
        if let Some(interrupted) = queue {
            self.flush_queue(&key, interrupted, cx);
        }
        cx.notify();
    }

    /// ¿Espera la cola de `key` porque aún se guarda su turno (o se revisa su worktree)? Si es así, queda anotado
    /// para mandarla al terminar (`deliver_turn`).
    pub(super) fn delegate_defers_queue(&mut self, key: &str, interrupted: bool) -> bool {
        let hold = self.chats.iter_mut().find(|c| c.key == key).and_then(|c| c.delegation.as_mut()).and_then(|d| d.hold.as_mut());
        let Some(Hold::Finishing { queue, .. } | Hold::Cleaning { queue, .. }) = hold else {
            return false;
        };
        *queue = Some(interrupted);
        true
    }

    /// El proceso de un hijo se cerró a mitad de turno: lo que esperaba recibe `failed`.
    /// Su worktree se queda (el cierre por inactividad también pasa por aquí, y el hijo
    /// se vuelve a levantar con otro turno): lo quitan `atic_close`, cerrar la
    /// conversación y la purga de huérfanos.
    pub(super) fn delegate_lost(&mut self, key: &str, cx: &mut Context<Self>) {
        let pending = self.chats.iter().any(|c| c.key == key && c.delegation.as_ref().is_some_and(|d| d.pending() && !d.held()));
        if pending {
            self.delegate_finished(key, Ended::Failed, None, cx);
        }
    }

    /// Las conversaciones delegadas con alguien esperando su turno.
    pub(super) fn delegations_pending(&self) -> Vec<String> {
        self.chats.iter().filter(|c| c.delegation.as_ref().is_some_and(|d| d.pending() && !d.held())).map(|c| c.key.clone()).collect()
    }

    /// El resultado de un hijo entra a la conversación padre como mensaje del usuario:
    /// dentro del turno en curso si se puede, a la cola si no, o como turno nuevo
    /// (que retoma la sesión si estaba cerrada).
    pub(super) fn wake_parent(&mut self, parent: &str, message: String, cx: &mut Context<Self>) {
        let turn_known = self.acp.codex_turn(parent).is_some();
        let action = self.chats.iter().find(|c| c.key == parent).map(|chat| {
            // El aviso de un hijo nunca corta el turno del padre: con `CancelResend` va a la cola.
            if chat.busy && chat.steer_mode(turn_known) != super::chat::SteerMode::Native {
                0
            } else if chat.busy && chat.acp == Some("codex") {
                1
            } else {
                2
            }
        });
        match action {
            // Con turno en curso que no se puede dirigir: a la cola.
            Some(0) => {
                if let Some(chat) = self.chats.iter_mut().find(|c| c.key == parent) {
                    chat.enqueue(message, Vec::new(), Vec::new());
                }
            }
            // Codex con turno dirigible: dentro del turno en curso.
            Some(1) => self.dispatch_steer(parent.to_string(), message, Vec::new(), Vec::new(), cx),
            Some(_) => self.dispatch_message(parent.to_string(), message, Vec::new(), Vec::new(), cx),
            None => {}
        }
    }

    /// Un hijo pide un permiso: lo saben quienes esperan su resultado. El usuario lo ve en
    /// la tarjeta del hijo en la conversación padre («pide permiso: …» con «Abrir para
    /// contestar»), que lee los permisos del hijo, y en su fila de la barra.
    ///
    /// Si nadie lo espera (el padre delegó sin esperar y terminó su turno) y el padre es quien
    /// lo contesta (`decides`, o su modo no pregunta), se le despierta con el permiso: sin
    /// esto el hijo se quedaba parado hasta que el usuario lo notara.
    pub(super) fn delegate_permission(&mut self, key: &str, cx: &mut Context<Self>) {
        let decides = self.configs.orchestrator_decides;
        let parent_allows = self.parent_allows(key);
        let Some(chat) = self.chats.iter_mut().find(|c| c.key == key && c.delegation.is_some()) else {
            return;
        };
        let permissions = pending_permissions(chat);
        // Un agente ACP al que el orquestador deja pasar ya lo contestó `prepare_permission`.
        if permissions.is_empty() {
            return;
        }
        // Un modelo que gasta o una cuota corta los autoriza solo el usuario: despertar al
        // padre no sirve.
        let decides = decides && !chat.permissions.iter().all(|p| matches!(p.tool.as_str(), MODEL_TOOL | super::quota_gate::QUOTA_TOOL));
        let title = chat.title.clone();
        let Some(delegation) = chat.delegation.as_mut() else {
            return;
        };
        let hint = permission_hint(delegation.external, decides, parent_allows);
        let result = outcome(key, &delegation.backend, "permission_required", "", Some(hint), delegation.started.elapsed(), permissions.clone());
        let mut delivered = false;
        for (_, waiter) in delegation.waiters.drain(..) {
            delivered |= waiter.send(Ok(result.clone())).is_ok();
        }
        let parent_answers = !delegation.external && delegation.wake && (decides || parent_allows);
        if delivered || !parent_answers {
            return;
        }
        let message = permission_message(key, &title, &delegation.backend, delegation.role.as_deref(), delegation.started.elapsed(), &permissions, hint);
        let parent = delegation.parent.clone();
        self.wake_parent(&parent, message, cx);
    }

    /// ¿Contesta el orquestador los permisos de `key`? Es un subagente de una conversación de
    /// Atic Code y el usuario dejó que quien delega decida por sus hijos.
    pub(super) fn parent_decides_for(&self, key: &str) -> bool {
        self.configs.orchestrator_decides && self.chats.iter().any(|c| c.key == key && c.delegation.as_ref().is_some_and(|d| !d.external))
    }

    /// Se detuvo `parent`: sus hijos que trabajan también se detienen, los que esperaban en
    /// la cola ya no arrancan, y ninguno lo despierta después (el usuario cortó ese turno).
    /// Sigue con los nietos.
    pub(super) fn interrupt_children(&mut self, parent: &str, cx: &mut Context<Self>) {
        // Los que trabajan en otro Atic no se cortan desde aquí.
        self.interrupt_away(parent);
        // Antes de interrumpir: el cupo que deja un hijo haría arrancar al siguiente.
        for key in queued_of(&self.chats, &self.queued_children, parent) {
            self.drop_queued(&key);
        }
        let working: Vec<String> = self
            .chats
            .iter_mut()
            .filter_map(|chat| {
                let delegation = chat.delegation.as_mut().filter(|d| d.parent == parent)?;
                delegation.wake = false;
                delegation.cancel_restore();
                (chat.busy && chat.live).then(|| chat.key.clone())
            })
            .collect();
        self.gate_cancel_children(parent, super::gate::CancelBy::Parent);
        for child in working {
            self.interrupt_chat(&child, cx);
        }
    }

    /// El hijo `session` de la conversación `parent`, si sigue abierto. Las claves (`c2`) son
    /// de esta sesión de Atic: por eso se pide que su padre sea `parent`, y no se confunde
    /// con otra conversación que reciba la misma clave después de reabrir Atic.
    pub(super) fn child_of(&self, parent: &str, session: &str) -> Option<&Chat> {
        self.chats.iter().find(|c| c.key == session && c.delegation.as_ref().is_some_and(|d| d.parent == parent))
    }

    /// Los hijos de una conversación que siguen abiertos, en el orden en que se crearon.
    pub(super) fn children_of(&self, parent: &str) -> Vec<&Chat> {
        self.chats.iter().filter(|c| c.delegation.as_ref().is_some_and(|d| d.parent == parent)).collect()
    }

    /// El estado de un hijo para su tarjeta (`Gone` si ya no está).
    pub(super) fn child_state_of(&self, child: Option<&Chat>) -> ChildState {
        let Some(chat) = child else {
            return ChildState::Gone;
        };
        if self.queued_children.iter().any(|(key, _)| *key == chat.key) {
            return ChildState::Queued;
        }
        let permission = chat.permissions.first().map(permission_tool);
        let last = chat.delegation.as_ref().and_then(|d| d.last.as_ref()).and_then(|v| v.get("status")).and_then(Value::as_str);
        if permission.is_none() && chat.delegation.as_ref().is_some_and(|d| d.gate.checking) {
            return ChildState::Checking;
        }
        child_state(chat.busy || chat.delegation.as_ref().is_some_and(Delegation::turn_in_flight), permission.as_deref(), last)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_rol_va_delante_del_encargo_en_espanol() {
        assert_eq!(role_prefix(Some("review"), "Revisa el módulo"), "Actúa como el subagente de revisión para esta tarea.\n\nRevisa el módulo");
        assert_eq!(role_prefix(Some("implementation"), "x"), "Actúa como el subagente de implementación para esta tarea.\n\nx");
        assert!(role_prefix(Some("research"), "x").contains("de investigación"));
        assert!(role_prefix(Some("Design"), "x").contains("de diseño"));
        assert!(role_prefix(Some("tests"), "x").contains("de pruebas"));
        // Sin rol, o general: solo el encargo.
        assert_eq!(role_prefix(None, "solo esto"), "solo esto");
        assert_eq!(role_prefix(Some("general"), "solo esto"), "solo esto");
    }

    #[test]
    fn el_hijo_no_tiene_mas_permisos_que_el_padre() {
        // La cuota que va a faltar la decide la persona, tenga el modo que tenga quien delega.
        assert!(!parent_may_allow(Some("bypassPermissions"), crate::code::quota_gate::QUOTA_TOOL, true));
        assert!(asked_by_atic(crate::code::quota_gate::QUOTA_TOOL));
        assert_eq!(capped_mode(Some("plan"), "acceptEdits"), "plan");
        assert_eq!(capped_mode(Some("acceptEdits"), "acceptEdits"), "acceptEdits");
        assert_eq!(capped_mode(Some("bypassPermissions"), "default"), "default");
        assert_eq!(capped_mode(Some("acceptEdits"), "plan"), "plan");
        // Sin pedir nada, o con un modo que no existe: el del padre.
        assert_eq!(capped_mode(None, "acceptEdits"), "acceptEdits");
        assert_eq!(capped_mode(Some("yolo"), "default"), "default");
    }

    #[test]
    fn la_respuesta_larga_se_recorta_en_un_caracter() {
        assert_eq!(clip_reply("corto"), "corto");
        let long = "ñ".repeat(MAX_REPLY);
        let clipped = clip_reply(&long);
        let (head, note) = clipped.split_once("\n\n… (recortado").unwrap();
        assert!(head.len() <= MAX_REPLY);
        assert!(head.chars().all(|c| c == 'ñ'));
        // Dice cuánto se leyó y desde dónde seguir con `atic_read`.
        assert!(note.contains("van 8000 de 16000 caracteres") && note.contains("offset 8000"), "{note}");
    }

    #[test]
    fn las_carpetas_permitidas_no_se_repiten() {
        let paths = ["/p/atic", "/p/atic", "/p/android", "/p/atic"].map(PathBuf::from).to_vec();
        assert_eq!(unique_paths(paths), ["/p/atic", "/p/android"].map(PathBuf::from).to_vec());
    }

    #[test]
    fn atic_read_sigue_donde_quedo_la_respuesta_recortada() {
        let text = "ñ".repeat(10);
        let first = read_slice("c1", "opencode", &text, 0, Some(4));
        assert_eq!((first["text"].as_str(), first["total"].as_u64(), first["next_offset"].as_u64()), (Some("ññññ"), Some(10), Some(4)));
        let last = read_slice("c1", "opencode", &text, 8, Some(4));
        assert_eq!((last["text"].as_str(), last["next_offset"].is_null()), (Some("ññ"), true));
        // Pasado el final: vacío y sin más que leer.
        let past = read_slice("c1", "opencode", &text, 50, None);
        assert_eq!((past["text"].as_str(), past["offset"].as_u64(), past["next_offset"].is_null()), (Some(""), Some(10), true));
        assert_eq!(read_slice("c1", "opencode", &text, 0, Some(0))["text"].as_str().map(str::len), Some(2), "el mínimo es un carácter");
    }

    #[test]
    fn el_aviso_de_permiso_lleva_el_id_y_lo_que_pide() {
        let perms = vec![json!({ "id": "r1", "tool": "Bash", "description": "borrar tmp", "input": "{\"command\":\"rm -r tmp\"}" })];
        let message = permission_message("c2", "bench", "opencode", None, Duration::from_secs(5), &perms, HINT_PERMISSION_DECIDES);
        assert!(message.contains("<status>event</status>") && message.contains("id r1 · Bash · borrar tmp"), "{message}");
        assert!(message.contains("atic_permission"));
    }

    #[test]
    fn el_despertar_dice_quien_termino_y_como() {
        let message = wake_message("c7", "Subagente: revisa hub", "codex", Some("review"), "done", Duration::from_millis(1500), "Listo: dos hallazgos.");
        assert!(message.starts_with("<atic-subagent>\nEl subagente c7 (codex) terminó su turno con estado done."));
        assert!(message.contains("\n<session>c7</session>\n<title>Subagente: revisa hub</title>\n<agent>codex</agent>\n<role>review</role>\n<status>done</status>\n<duration_ms>1500</duration_ms>\n"));
        assert!(message.ends_with("<result>\nListo: dos hallazgos.\n</result>\n</atic-subagent>"));
        // Sin respuesta ni rol.
        let empty = wake_message("c7", "t", "claude", None, "failed", Duration::ZERO, "  ");
        assert!(!empty.contains("<role>"));
        assert!(empty.contains("<result>\n(no dejó respuesta)\n</result>"));
    }

    #[test]
    fn el_despertar_escapa_lo_que_cortaria_la_etiqueta() {
        let message = wake_message("c2", "a <b> & c", "codex", None, "done", Duration::ZERO, "usa Vec<String> && cierra </result> y </atic-subagent>");
        assert!(message.contains("<title>a &lt;b> &amp; c</title>"));
        // `Vec<String>` queda legible; los cierres no cortan la etiqueta.
        assert!(message.contains("usa Vec<String> &amp;&amp; cierra &lt;/result> y &lt;/atic-subagent>"));
        assert_eq!(message.matches("</atic-subagent>").count(), 1);
        assert_eq!(message.matches("</result>").count(), 1);
    }

    #[test]
    fn las_llamadas_de_atic_se_reconocen_por_su_nombre() {
        assert_eq!(DelegateTool::of("mcp__atic__atic_delegate"), Some(DelegateTool::Delegate));
        assert_eq!(DelegateTool::of("atic · atic_delegate"), Some(DelegateTool::Delegate));
        assert_eq!(DelegateTool::of("atic_prompt"), Some(DelegateTool::Prompt));
        assert_eq!(DelegateTool::of("mcp__atic__atic_wait"), None);
        assert_eq!(DelegateTool::of("Bash"), None);
    }

    #[test]
    fn el_hijo_sale_del_resultado_de_la_llamada() {
        assert_eq!(delegate_session(r#"{"session":"c2","backend":"codex","status":"running"}"#).as_deref(), Some("c2"));
        assert_eq!(delegate_session("{\n  \"session\": \"c9\"\n}\n\nmás texto").as_deref(), Some("c9"));
        assert_eq!(delegate_session("no conozco el agente «gemini»"), None);
        assert_eq!(delegate_session(r#"{"session":""}"#), None);
    }

    #[test]
    fn el_estado_del_hijo_para_su_tarjeta() {
        assert_eq!(child_state(true, Some("Bash"), None), ChildState::Permission("Bash".into()));
        assert_eq!(child_state(true, None, None), ChildState::Working);
        // Un turno nuevo en curso pesa más que cómo terminó el anterior.
        assert_eq!(child_state(true, None, Some("failed")), ChildState::Working);
        assert_eq!(child_state(false, None, Some("done")), ChildState::Done);
        assert_eq!(child_state(false, None, Some("failed")), ChildState::Failed);
        assert_eq!(child_state(false, None, Some("cancelled")), ChildState::Stopped);
        assert_eq!(child_state(false, None, None), ChildState::Idle);
    }

    #[test]
    fn el_nombre_y_el_logo_de_cada_agente() {
        assert_eq!(agent_label("codex"), "Codex");
        assert_eq!(agent_label("cursor"), "Cursor");
        assert_eq!(agent_label("claude"), "Claude");
        assert_eq!(agent_logo("claude"), Some("icons/agents/claude.svg"));
        assert_eq!(agent_logo("codex"), Some("icons/agents/openai.svg"));
        assert_eq!(agent_logo("cursor"), Some("icons/agents/cursor.svg"));
        assert_eq!(agent_logo("gemini"), None);
    }

    #[test]
    fn el_pedido_trae_la_cuenta_solo_si_se_dice() {
        let pedido: DelegateBody = serde_json::from_value(serde_json::json!({ "text": "hola" })).unwrap();
        assert!(pedido.account.is_none());
        let pedido: DelegateBody = serde_json::from_value(serde_json::json!({ "text": "hola", "account": "trabajo" })).unwrap();
        assert_eq!(pedido.account.as_deref(), Some("trabajo"));
    }

    #[test]
    fn la_cuenta_del_hijo_viaja_en_su_tag() {
        let tag = DelegationTag {
            parent: "p".into(),
            parent_session: None,
            root: "r".into(),
            depth: 1,
            role: None,
            backend: "claude".into(),
            account: Some("trabajo".into()),
            permission_mode: None,
            external: false,
            wake: false,
            started_ms: 0,
            last: None,
            owns: Vec::new(),
            worktree: None,
            turn: 7,
            gate: Default::default(),
        };
        let value = serde_json::to_value(&tag).unwrap();
        assert_eq!(value["account"], "trabajo");
        let back: DelegationTag = serde_json::from_value(value).unwrap();
        assert_eq!(back, tag);
        // Un tag viejo, sin cuenta: es la de siempre.
        let old: DelegationTag = serde_json::from_value(serde_json::json!({
            "parent": "p", "root": "r", "depth": 1, "backend": "claude", "started_ms": 0
        }))
        .unwrap();
        assert!(old.account.is_none());
    }

    #[test]
    fn las_instrucciones_de_sistema_se_juntan() {
        assert_eq!(join_prompts(&[]), None);
        assert_eq!(join_prompts(&["".into(), "  ".into()]), None);
        assert_eq!(join_prompts(&["suelto".into(), "varias carpetas".into()]).as_deref(), Some("suelto\n\nvarias carpetas"));
        let joined = join_prompts(&["varias carpetas".into(), DELEGATION_GUIDE.into()]).unwrap();
        assert!(joined.starts_with("varias carpetas\n\n## Subagentes en Atic Code"));
    }

    #[test]
    fn las_instrucciones_van_delante_del_primer_mensaje_acp() {
        let text = with_guide("hola");
        assert!(text.starts_with("<instrucciones_de_atic>\n## Subagentes en Atic Code"));
        assert!(text.ends_with("<pedido_del_usuario>\nhola\n</pedido_del_usuario>"));
    }

    #[test]
    fn el_mcp_lleva_quien_llama_en_los_dos_formatos() {
        let env = mcp_env("c3", None, Some("secreto".into()));
        assert_eq!(env[0], ("ATIC_SESSION".to_string(), "c3".to_string()));
        assert_eq!(env[1], ("ATIC_DELEGATE_DEPTH".to_string(), "0".to_string()));
        assert_eq!(env[2], ("ATIC_ROOT".to_string(), "c3".to_string()));
        assert_eq!(env[3], ("ATIC_HUB_TOKEN".to_string(), "secreto".to_string()));
        // Sin token (el sistema no lo dio), el servidor se registra igual.
        assert_eq!(mcp_env("c3", None, None).len(), 3);
        let (claude, acp) = server_specs(Path::new("atic-mcp"), &env);
        assert_eq!(claude["atic"]["args"], json!(["--delegate"]));
        assert_eq!(claude["atic"]["env"]["ATIC_SESSION"], "c3");
        assert_eq!(acp[0]["name"], "atic");
        assert_eq!(acp[0]["env"][1], json!({ "name": "ATIC_DELEGATE_DEPTH", "value": "0" }));
    }

    #[test]
    fn el_mcp_hereda_el_entorno_del_worktree() {
        let delegation = Delegation {
            parent: "c1".into(),
            parent_session: None,
            root: "c1".into(),
            depth: 1,
            role: Some("implementation".into()),
            backend: "claude".into(),
            account: None,
            permission_mode: None,
            external: false,
            started: Instant::now(),
            wake: true,
            waiters: Vec::new(),
            last: None,
            owns: Vec::new(),
            worktree: Some(ChildWorktree {
                repo_root: PathBuf::from("/r"),
                path: PathBuf::from("/d/wt"),
                branch: "atic/c1/c2-tema".into(),
                base_commit: "abc123".into(),
                owns: Vec::new(),
                keep: false,
                integrate: Integrate::Manual,
                env_extra: vec![
                    ("CARGO_TARGET_DIR".to_string(), "/d/targets".to_string()),
                    // Las de arriba nunca se pisan.
                    ("ATIC_SESSION".to_string(), "otra".to_string()),
                ],
                setup_note: String::new(),
                setup_skipped: Vec::new(),
            }),
            hold: None,
            turn: 0,
            gate: Default::default(),
        };
        let env = mcp_env("c2", Some(&delegation), None);
        assert_eq!(env[0], ("ATIC_SESSION".to_string(), "c2".to_string()));
        assert!(env.contains(&("CARGO_TARGET_DIR".to_string(), "/d/targets".to_string())), "{env:?}");
        // Y el gancho para `params["env"]` trae solo las del worktree.
        let session = worktree_session_env(Some(&delegation));
        assert_eq!(session["CARGO_TARGET_DIR"], json!("/d/targets"));
        assert!(session.get("ATIC_SESSION").is_none());
        assert_eq!(worktree_session_env(None), json!({}));
    }

    #[test]
    fn el_informe_de_la_fusion_se_dibuja_como_tarjeta_y_no_como_mensaje_del_usuario() {
        let message = integration_message("Fusioné 2 ramas en `atic/integration/c2`.\nConflicto en c10 (a.txt).");
        let note = super::super::chat::subagent_message(&message).expect("es una tarjeta, no un mensaje del usuario");
        assert_eq!(note.status, "event");
        assert_eq!(note.heading(), "Atic avisó: Fusión de ramas");
        assert!(note.result.as_deref().is_some_and(|text| text.contains("Conflicto en c10")), "{note:?}");
    }

    #[test]
    fn el_mcp_se_suma_a_los_de_claude() {
        let mut params = json!({ "mcpServers": { "otro": { "command": "x" } }, "allowedTools": ["Read"] });
        let (claude, _) = server_specs(Path::new("atic-mcp"), &mcp_env("c1", None, None));
        add_claude_mcp(&mut params, &claude);
        assert!(params["mcpServers"]["otro"].is_object());
        assert!(params["mcpServers"]["atic"].is_object());
        assert_eq!(params["allowedTools"], json!(["Read", "mcp__atic"]));
        // Dos veces no lo repite.
        add_claude_mcp(&mut params, &claude);
        assert_eq!(params["allowedTools"], json!(["Read", "mcp__atic"]));
        let mut empty = json!({});
        add_claude_mcp(&mut empty, &claude);
        assert_eq!(empty["allowedTools"], json!(["mcp__atic"]));
    }

    #[test]
    fn solo_quien_delego_maneja_la_tarea() {
        // c1 delegó c2 y c2 delegó c3; e1 se pidió desde fuera y delegó e2.
        let delegations = |key: &str| match key {
            "c3" => Some(("c2".to_string(), false)),
            "c2" => Some(("c1".to_string(), false)),
            "e2" => Some(("e1".to_string(), false)),
            "e1" => Some(("external:claude-code:7".to_string(), true)),
            _ => None,
        };
        let session = |key: &str| Caller::Session(key.to_string());
        assert!(owns(&session("c2"), "c3", delegations));
        assert!(owns(&session("c1"), "c3", delegations));
        assert!(owns(&session("c1"), "c2", delegations));
        // Ni otra conversación, ni un hijo sobre su padre o sobre sí mismo.
        assert!(!owns(&session("c9"), "c3", delegations));
        assert!(!owns(&session("c3"), "c1", delegations));
        assert!(!owns(&session("c3"), "c2", delegations));
        assert!(!owns(&session("c2"), "c2", delegations));
        // Con el token de `hub.json` solo se maneja lo pedido desde fuera, no lo de una conversación.
        assert!(owns(&Caller::External, "e1", delegations));
        assert!(owns(&Caller::External, "e2", delegations));
        assert!(!owns(&Caller::External, "c2", delegations));
        assert!(!owns(&Caller::External, "c3", delegations));
        // Una conversación no maneja lo de fuera aunque se llame igual que quien lo pidió.
        assert!(!owns(&session("external:claude-code:7"), "e1", delegations));
        assert!(owns(&session("e1"), "e2", delegations));
    }

    #[test]
    fn cada_uno_ve_sus_conversaciones_y_no_las_demas() {
        // c1 delegó c2 y c2 delegó c3; c9 es otra conversación del usuario; e1 se pidió
        // desde fuera y delegó e2.
        let delegations = |key: &str| match key {
            "c3" => Some(("c2".to_string(), false)),
            "c2" => Some(("c1".to_string(), false)),
            "e2" => Some(("e1".to_string(), false)),
            "e1" => Some(("external".to_string(), true)),
            _ => None,
        };
        let seen = |caller: &Caller| ["c1", "c2", "c3", "c9", "e1", "e2"].into_iter().filter(|key| sees(caller, key, delegations)).collect::<Vec<_>>();
        assert_eq!(seen(&Caller::Session("c1".into())), ["c1", "c2", "c3"]);
        // Un hijo se ve a sí mismo y a sus hijos: ni a su padre ni a sus hermanos.
        assert_eq!(seen(&Caller::Session("c2".into())), ["c2", "c3"]);
        assert_eq!(seen(&Caller::Session("c3".into())), ["c3"]);
        assert_eq!(seen(&Caller::Session("c9".into())), ["c9"]);
        // Con el token de `hub.json`, solo lo pedido desde fuera: ninguna conversación del usuario.
        assert_eq!(seen(&Caller::External), ["e1", "e2"]);
    }

    #[test]
    fn lo_pedido_desde_fuera_nunca_hereda_un_modo_que_no_pregunta() {
        assert_eq!(external_ceiling("bypassPermissions"), "default");
        assert_eq!(external_ceiling("acceptEdits"), "default");
        assert_eq!(external_ceiling("default"), "default");
        // Un modo guardado más estricto se respeta; uno que no se conoce pregunta.
        assert_eq!(external_ceiling("plan"), "plan");
        assert_eq!(external_ceiling("yolo"), "default");
        // Y lo que pida el pedido tampoco pasa de ahí: Claude pregunta y Codex va en solo lectura.
        let ceiling = capped_mode(Some("bypassPermissions"), &external_ceiling("bypassPermissions"));
        assert_eq!(ceiling, "default");
        assert_eq!(capped_acp_mode("codex", Some("full-access"), &[], &ceiling).as_deref(), Some("read-only"));
        assert!(!parent_may_allow(None, "Bash", false));
    }

    #[test]
    fn detener_al_padre_saca_de_la_cola_solo_a_sus_hijos() {
        let child = |key: &str, parent: &str| {
            let mut chat = Chat::new(key.into(), 7, PathBuf::from("."));
            chat.delegation = Delegation::from_tag(&json!({ "parent": parent, "root": parent, "depth": 1, "backend": "claude", "external": false }));
            chat
        };
        let chats = vec![child("c2", "c1"), child("c3", "c1"), child("c4", "c9"), child("c5", "c1")];
        let queue: Vec<(String, String)> = ["c3", "c4", "c5"].map(|key| (key.to_string(), "encargo".to_string())).into();
        assert_eq!(queued_of(&chats, &queue, "c1"), vec!["c3", "c5"]);
        assert_eq!(queued_of(&chats, &queue, "c9"), vec!["c4"]);
    }

    #[test]
    fn cambiar_el_modo_global_no_le_sube_el_techo_a_un_hijo() {
        // El usuario sube el modo: el hijo se queda en el que heredó de su padre.
        assert_eq!(child_mode("bypassPermissions", "default"), "default");
        assert_eq!(child_mode("bypassPermissions", "acceptEdits"), "acceptEdits");
        assert_eq!(child_mode("acceptEdits", "plan"), "plan");
        // Lo baja: el hijo baja con él.
        assert_eq!(child_mode("default", "bypassPermissions"), "default");
        assert_eq!(child_mode("plan", "acceptEdits"), "plan");
        assert_eq!(child_mode("default", "default"), "default");
        // Un modo que no se conoce no cambia nada.
        assert_eq!(child_mode("yolo", "acceptEdits"), "acceptEdits");
    }

    #[test]
    fn cambiar_el_modo_global_no_baja_a_hijos_internos_si_el_orquestador_decide() {
        let mut interno = Chat::new("c2".into(), 7, PathBuf::from("."));
        interno.live = true;
        interno.delegation = Delegation::from_tag(&json!({
            "parent": "c1", "root": "c1", "depth": 1, "backend": "claude",
            "permission_mode": "bypassPermissions", "external": false,
        }));
        let mut externo = Chat::new("c3".into(), 7, PathBuf::from("."));
        externo.live = true;
        externo.delegation = Delegation::from_tag(&json!({
            "parent": "external", "root": "external", "depth": 1, "backend": "claude",
            "permission_mode": "acceptEdits", "external": true,
        }));
        let mut chats = vec![interno, externo];

        // Con el orquestador decidiendo, el hijo interno conserva su modo; el externo sí baja.
        let lowered = cap_live_children(&mut chats, "default", true);
        assert_eq!(lowered, vec![("c3".to_string(), "default".to_string())]);
        assert_eq!(chats[0].delegation.as_ref().unwrap().permission_mode.as_deref(), Some("bypassPermissions"));
        assert_eq!(chats[1].delegation.as_ref().unwrap().permission_mode.as_deref(), Some("default"));

        // Sin esa opción, el hijo interno también baja al modo global.
        let lowered = cap_live_children(&mut chats, "default", false);
        assert_eq!(lowered, vec![("c2".to_string(), "default".to_string())]);
        assert_eq!(chats[0].delegation.as_ref().unwrap().permission_mode.as_deref(), Some("default"));
    }

    #[test]
    fn un_hijo_sin_eventos_por_mucho_rato_se_da_por_pegado() {
        let minutes = |m: u64| Duration::from_secs(m * 60);
        assert!(!stalled(Duration::ZERO, false));
        assert!(!stalled(STALL_AFTER - Duration::from_secs(1), false));
        assert!(stalled(STALL_AFTER, false));
        assert!(stalled(STALL_AFTER + minutes(30), false));
        // Mientras espera que el usuario le conteste un permiso, el silencio no es suyo.
        assert!(!stalled(STALL_AFTER + minutes(30), true));
        // Se vuelve a mirar cuando se le cumpliría el plazo, y nunca en un bucle apretado.
        assert_eq!(stall_recheck(Duration::ZERO), STALL_AFTER);
        assert_eq!(stall_recheck(minutes(5)), STALL_AFTER - minutes(5));
        assert_eq!(stall_recheck(STALL_AFTER - Duration::from_secs(5)), STALL_RECHECK);
        assert_eq!(stall_recheck(STALL_AFTER + minutes(30)), STALL_RECHECK);
    }

    #[test]
    fn un_permiso_sin_contestar_por_el_orquestador_si_se_da_por_pegado() {
        // Permiso que espera al usuario (interno sin `decides`/`parent_allows`, o externo): no se da por pegado.
        assert!(permission_waits_user(false, false, false));
        assert!(!stalled(STALL_AFTER, permission_waits_user(false, false, false)));
        assert!(permission_waits_user(true, true, true));
        assert!(!stalled(STALL_AFTER, permission_waits_user(true, true, true)));
        // Permiso que le tocaba contestar al orquestador (`decides`) o al padre (`parent_allows`): sí se da por pegado.
        assert!(!permission_waits_user(false, true, false));
        assert!(stalled(STALL_AFTER, permission_waits_user(false, true, false)));
        assert!(!permission_waits_user(false, false, true));
        assert!(stalled(STALL_AFTER, permission_waits_user(false, false, true)));
    }

    #[test]
    fn solo_se_vigila_el_turno_en_curso_de_un_hijo() {
        let first = watch_turn("prueba-w1");
        assert!(watch_idle("prueba-w1", first).is_some());
        // Otro turno del mismo hijo reemplaza al anterior: el reloj viejo ya no lo ve.
        let second = watch_turn("prueba-w1");
        assert_ne!(first, second);
        assert_eq!(watch_idle("prueba-w1", first), None);
        // Un evento reinicia la cuenta; el de otra conversación no molesta.
        touch("prueba-w1");
        touch("prueba-w9");
        assert!(watch_idle("prueba-w1", second).is_some_and(|idle| idle < Duration::from_secs(5)));
        // Soltar un turno viejo no suelta el que corre; al terminar se suelta.
        unwatch("prueba-w1", Some(first));
        assert!(watch_idle("prueba-w1", second).is_some());
        unwatch("prueba-w1", None);
        assert_eq!(watch_idle("prueba-w1", second), None);
    }

    #[test]
    fn el_aviso_de_un_hijo_pegado_no_dice_que_termino() {
        let message = stall_message("c7", "Subagente: revisa hub", "codex", Some("review"), Duration::from_secs(1200), Duration::from_secs(15 * 60));
        assert!(message.starts_with("<atic-subagent>\nEl subagente c7 (codex) sigue en su turno, pero lleva 15 minutos sin dar señales"));
        assert!(message.contains("(estado stalled)"));
        assert!(!message.contains("terminó su turno"));
        assert!(message.contains("\n<session>c7</session>\n<title>Subagente: revisa hub</title>\n<agent>codex</agent>\n<role>review</role>\n<status>event</status>\n<duration_ms>1200000</duration_ms>\n"));
        assert!(message.contains("<result>\nLleva 15 minutos sin actividad."));
        assert!(message.contains("atic_cancel"));
        assert!(message.ends_with("</result>\n</atic-subagent>"));
    }

    #[test]
    fn el_token_guardado_en_el_tag_vuelve_a_la_conversacion() {
        let token = "5a".repeat(32);
        adopt_token("prueba-t1", &json!({ "title": "x", "hubToken": token }));
        assert_eq!(hub::session_token("prueba-t1").as_deref(), Some(token.as_str()));
        // Un `tag` sin token (un daemon de antes) no cambia nada.
        adopt_token("prueba-t1", &json!({ "title": "x" }));
        adopt_token("prueba-t1", &Value::Null);
        assert_eq!(hub::session_token("prueba-t1").as_deref(), Some(token.as_str()));
    }

    #[test]
    fn quien_pide_desde_fuera_no_se_hace_pasar_por_una_conversacion() {
        assert_eq!(external_id(None), "external");
        assert_eq!(external_id(Some("external:claude-code:123")), "external:claude-code:123");
        assert_eq!(external_id(Some("c2-19a3f")), "external");
        assert_eq!(external_id(Some("  ")), "external");
    }

    #[test]
    fn la_nota_externa_dice_donde_quedo_el_hijo() {
        let note = nota_externa("mi-proyecto");
        assert!(note.contains("Se abrió como conversación suelta en «mi-proyecto»"), "{note}");
        assert!(note.contains("no cuelga de ninguna conversación tuya"), "{note}");
    }

    #[test]
    fn un_permiso_del_hijo_lo_aprueba_el_usuario() {
        // Con un padre que pregunta (o del que no se sabe), aprobar es del usuario.
        for mode in [Some("default"), Some("acceptEdits"), Some("plan"), Some("yolo"), None] {
            assert!(!parent_may_allow(mode, "Bash", false), "{mode:?}");
            assert!(!parent_may_allow(mode, "Edit", false), "{mode:?}");
        }
        // Un padre que ya no pregunta puede aprobar lo que él mismo haría sin preguntar…
        assert!(parent_may_allow(Some("bypassPermissions"), "Bash", false));
        assert!(parent_may_allow(Some("bypassPermissions"), "Write", false));
        // …pero no contestar por el usuario una pregunta ni aceptarle un plan.
        assert!(!parent_may_allow(Some("bypassPermissions"), "AskUserQuestion", false));
        assert!(!parent_may_allow(Some("bypassPermissions"), "ExitPlanMode", false));
        // Si el usuario dejó que quien delega decida, una conversación aprueba lo que sea…
        assert!(parent_may_allow(Some("default"), "Bash", true));
        assert!(parent_may_allow(Some("plan"), "AskUserQuestion", true));
        // …y quien pide desde fuera de Atic Code sigue sin poder.
        assert!(!parent_may_allow(None, "Bash", true));
        assert_eq!(permission_hint(false, true, false), HINT_PERMISSION_DECIDES);
        assert_eq!(permission_hint(true, true, false), HINT_PERMISSION_EXTERNAL);
        // Quien delegó en un modo que no pregunta lo contesta él; si no, el usuario.
        assert_eq!(permission_hint(false, false, true), HINT_PERMISSION_PARENT);
        assert_eq!(permission_hint(false, false, false), HINT_PERMISSION);
        assert_eq!(permission_hint(true, false, true), HINT_PERMISSION_EXTERNAL);
        assert_eq!(denial(Some("  usa la rama dev ")), "Quien te delegó la tarea respondió: usa la rama dev");
        assert_eq!(denial(Some(" ")), DENIED);
    }

    #[test]
    fn un_hijo_de_codex_no_deja_hacer_mas_que_su_padre() {
        let codex = |wanted, ceiling| capped_acp_mode("codex", wanted, &[], ceiling);
        // El acceso total del borrador del usuario no pasa a un hijo de un padre que pregunta.
        assert_eq!(codex(Some("full-access"), "default").as_deref(), Some("read-only"));
        assert_eq!(codex(Some("full-access"), "plan").as_deref(), Some("read-only"));
        assert_eq!(codex(Some("full-access"), "acceptEdits").as_deref(), Some("workspace-write"));
        assert_eq!(codex(Some("workspace-write"), "default").as_deref(), Some("read-only"));
        // Lo elegido vale si no pasa del techo.
        assert_eq!(codex(Some("read-only"), "acceptEdits").as_deref(), Some("read-only"));
        assert_eq!(codex(Some("workspace-write"), "acceptEdits").as_deref(), Some("workspace-write"));
        // Sin modo elegido valdría el de `config.toml`: se pone uno explícito.
        assert_eq!(codex(None, "default").as_deref(), Some("read-only"));
        assert_eq!(codex(None, "acceptEdits").as_deref(), Some("workspace-write"));
        // Un techo que no se conoce pregunta.
        assert_eq!(codex(Some("full-access"), "yolo").as_deref(), Some("read-only"));
        // Solo un padre que no pregunta deja el acceso total (y sin modo elegido, ese).
        assert_eq!(codex(Some("full-access"), "bypassPermissions").as_deref(), Some("full-access"));
        assert_eq!(codex(None, "bypassPermissions").as_deref(), Some("full-access"));
    }

    #[test]
    fn los_otros_agentes_acp_van_a_solo_lectura_con_un_padre_en_plan() {
        let modes = ["build", "plan"];
        assert_eq!(capped_acp_mode("opencode", Some("build"), &modes, "plan").as_deref(), Some("plan"));
        assert_eq!(capped_acp_mode("cursor-agent", Some("agent"), &["agent", "ask"], "plan").as_deref(), Some("ask"));
        assert_eq!(capped_acp_mode("opencode", Some("plan"), &modes, "plan").as_deref(), Some("plan"));
        // Con los demás techos queda lo elegido: lo que preguntan lo decide su configuración.
        assert_eq!(capped_acp_mode("opencode", Some("build"), &modes, "default").as_deref(), Some("build"));
        assert_eq!(capped_acp_mode("opencode", None, &modes, "acceptEdits"), None);
        // Sin un modo de solo lectura conocido no hay qué poner.
        assert_eq!(capped_acp_mode("grok", Some("code"), &["code"], "plan").as_deref(), Some("code"));
    }

    #[test]
    fn el_modo_de_un_agente_acp_como_techo() {
        assert_eq!(acp_mode_as_claude("codex", Some("full-access")), "bypassPermissions");
        assert_eq!(acp_mode_as_claude("codex", Some("workspace-write")), "acceptEdits");
        assert_eq!(acp_mode_as_claude("codex", Some("read-only")), "plan");
        // Sin saber con qué modo trabaja (todavía no abre), o con uno de otro agente: pregunta.
        assert_eq!(acp_mode_as_claude("codex", None), "default");
        assert_eq!(acp_mode_as_claude("opencode", Some("build")), "default");
        assert_eq!(acp_mode_as_claude("opencode", Some("full-access")), "default");
        assert_eq!(acp_mode_as_claude("opencode", Some("plan")), "plan");
        assert_eq!(acp_mode_as_claude("agy", Some("auto")), "bypassPermissions");
        assert_eq!(acp_mode_as_claude("agy", Some("accept-edits")), "acceptEdits");
        assert_eq!(acp_mode_as_claude("agy", Some("default")), "default");
    }

    #[test]
    fn antigravity_no_edita_sin_preguntar_si_su_padre_pregunta() {
        let modes = ["default", "accept-edits", "auto", "plan"];
        let agy = |wanted, ceiling| capped_acp_mode("agy", wanted, &modes, ceiling);
        assert_eq!(agy(Some("auto"), "default").as_deref(), Some("default"));
        assert_eq!(agy(Some("accept-edits"), "default").as_deref(), Some("default"));
        assert_eq!(agy(None, "default").as_deref(), Some("default"));
        assert_eq!(agy(Some("auto"), "acceptEdits").as_deref(), Some("accept-edits"));
        assert_eq!(agy(Some("accept-edits"), "acceptEdits").as_deref(), Some("accept-edits"));
        assert_eq!(agy(Some("plan"), "acceptEdits").as_deref(), Some("plan"));
        assert_eq!(agy(Some("auto"), "plan").as_deref(), Some("plan"));
        assert_eq!(agy(Some("auto"), "bypassPermissions").as_deref(), Some("auto"));
        assert_eq!(agy(None, "bypassPermissions").as_deref(), Some("auto"));
        // El `default` del borrador no deja a un hijo de un padre que no pregunta pidiendo permisos.
        assert_eq!(agy(Some("default"), "bypassPermissions").as_deref(), Some("auto"));
        assert_eq!(agy(Some("accept-edits"), "bypassPermissions").as_deref(), Some("accept-edits"));
    }

    #[test]
    fn el_modo_del_hijo_acp_queda_en_su_configuracion() {
        // Codex sin nada leído: el modo va igual, y la configuración deja de estar vacía.
        let mut config = AcpConfig::default();
        cap_acp_config(&mut config, "codex", "default", false);
        assert_eq!(config.mode.as_deref(), Some("read-only"));
        assert!(!config.is_empty());
        assert_eq!(config.wanted()["mode"], "read-only");
        // OpenCode: el modo es una opción, y se cambia como tal.
        let mut config = AcpConfig { modes: vec![("build".into(), "Build".into(), String::new()), ("plan".into(), "Plan".into(), String::new())], mode: Some("build".into()), mode_config: Some("mode".into()), ..Default::default() };
        cap_acp_config(&mut config, "opencode", "plan", false);
        assert_eq!(config.mode.as_deref(), Some("plan"));
        assert_eq!(config.wanted()["config"]["mode"], "plan");
        // Dentro del techo no se toca.
        let mut config = AcpConfig { mode: Some("full-access".into()), ..Default::default() };
        cap_acp_config(&mut config, "codex", "bypassPermissions", false);
        assert_eq!(config.mode.as_deref(), Some("full-access"));
        assert!(config.is_empty());
        // Con el orquestador decidiendo, el modo elegido por el usuario no frena al hijo.
        let mut config = AcpConfig { mode: Some("workspace-write".into()), ..Default::default() };
        cap_acp_config(&mut config, "codex", "bypassPermissions", true);
        assert_eq!(config.mode.as_deref(), Some("full-access"));
        let mut config = AcpConfig { mode: Some("default".into()), ..Default::default() };
        cap_acp_config(&mut config, "agy", "bypassPermissions", true);
        assert_eq!(config.mode.as_deref(), Some("auto"));
    }

    #[test]
    fn el_espacio_de_un_hijo_externo_sale_de_su_cwd() {
        use crate::kit::workspaces::Workspace;
        let espacios = [
            Workspace { id: 1, name: "a".into(), folders: vec![PathBuf::from("/proyectos/atic")], collapsed: false },
            Workspace { id: 2, name: "b".into(), folders: vec![PathBuf::from("/proyectos/atic/apps"), PathBuf::from("/proyectos/otro")], collapsed: false },
            Workspace { id: 3, name: "c".into(), folders: vec![PathBuf::from("/proyectos")], collapsed: false },
        ];
        let id = |dir: &str| espacio_que_contiene(&espacios, Path::new(dir)).map(|w| w.id);
        // El espacio 3 contiene todo, pero manda la carpeta más larga que calza.
        assert_eq!(id("/proyectos/atic"), Some(1));
        assert_eq!(id("/proyectos/atic/apps/atic/src"), Some(2));
        assert_eq!(id("/proyectos/otro"), Some(2));
        assert_eq!(id("/proyectos"), Some(3));
        assert_eq!(id("/proyectos/otra-carpeta"), Some(3));
        // Fuera de todo espacio, y un prefijo de texto que no es carpeta: ninguno calza.
        assert_eq!(id("/home/usuario"), None);
        assert_eq!(id("/proyectos-atic"), None);
    }

    #[test]
    fn el_espacio_de_un_worktree_sale_del_repo_comun() {
        use crate::kit::workspaces::Workspace;
        let base = std::env::temp_dir().join(format!("atic-espacio-wt-{}", std::process::id()));
        let repo = base.join("repo");
        let tree = base.join("repo-feature");
        let other = base.join("otro");
        std::fs::create_dir_all(repo.join(".git/worktrees/feature")).unwrap();
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        std::fs::create_dir_all(other.join(".git")).unwrap();
        std::fs::write(repo.join(".git/worktrees/feature/commondir"), "../..\n").unwrap();
        std::fs::write(tree.join(".git"), format!("gitdir: {}\n", repo.join(".git/worktrees/feature").display())).unwrap();
        let espacios = [
            Workspace { id: 1, name: "repo".into(), folders: vec![repo.clone()], collapsed: false },
            Workspace { id: 2, name: "otro".into(), folders: vec![other.clone()], collapsed: false },
        ];
        // El worktree no está dentro de ninguna carpeta de espacio, pero es del repo del 1.
        assert!(espacio_que_contiene(&espacios, &tree.join("sub")).is_none());
        assert_eq!(espacio_del_repo(&espacios, &tree.join("sub")).map(|w| w.id), Some(1));
        assert_eq!(espacio_del_repo(&espacios, &repo).map(|w| w.id), Some(1));
        assert_eq!(espacio_del_repo(&espacios, &other).map(|w| w.id), Some(2));
        assert!(espacio_del_repo(&espacios, &base).is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(any(target_os = "macos", windows))]
    #[test]
    fn la_contencion_no_distingue_mayusculas_donde_el_sistema_tampoco() {
        // Rutas que no existen (no se canonicalizan): el prefijo manda por componentes,
        // sin distinguir mayúsculas, como `workspaces::same`.
        assert!(path_within(Path::new("/Proyectos/Atic/apps"), Path::new("/proyectos/atic")));
        assert!(path_within(Path::new("/proyectos/atic"), Path::new("/PROYECTOS/ATIC")));
        assert!(!path_within(Path::new("/proyectos/atic-otro"), Path::new("/proyectos/atic")));
        assert!(!path_within(Path::new("/proyectos"), Path::new("/proyectos/atic")));
    }

    #[test]
    fn el_hijo_trabaja_dentro_del_proyecto_del_padre() {
        let roots = [PathBuf::from("/proyectos/atic"), PathBuf::from("/proyectos/gpui-m3")];
        assert!(cwd_within(Path::new("/proyectos/atic"), &roots));
        assert!(cwd_within(Path::new("/proyectos/atic/apps/atic"), &roots));
        assert!(cwd_within(Path::new("/proyectos/gpui-m3/src"), &roots));
        assert!(!cwd_within(Path::new("/proyectos"), &roots));
        assert!(!cwd_within(Path::new("/proyectos/atic-otro"), &roots));
        assert!(!cwd_within(Path::new("/home/usuario"), &roots));
    }

    #[test]
    fn un_worktree_del_mismo_repositorio_es_del_proyecto() {
        let base = std::env::temp_dir().join(format!("atic-wt-{}", std::process::id()));
        let repo = base.join("repo");
        let tree = base.join("repo-feature");
        let other = base.join("otro");
        std::fs::create_dir_all(repo.join(".git/worktrees/feature")).unwrap();
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::create_dir_all(other.join(".git")).unwrap();
        std::fs::write(repo.join(".git/worktrees/feature/commondir"), "../..\n").unwrap();
        std::fs::write(tree.join(".git"), format!("gitdir: {}\n", repo.join(".git/worktrees/feature").display())).unwrap();
        let roots = [real_path(&repo)];
        assert!(cwd_allowed(&real_path(&tree), &roots));
        assert!(!cwd_allowed(&real_path(&other), &roots));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn los_proveedores_por_su_id() {
        assert_eq!(backend_of(None), "claude");
        assert_eq!(backend_of(Some("cursor-agent")), "cursor");
        assert_eq!(backend_of(Some("codex")), "codex");
        assert_eq!(backend_cli("Claude"), Some(None));
        assert_eq!(backend_cli("cursor"), Some(Some("cursor-agent")));
        assert_eq!(backend_cli("opencode"), Some(Some("opencode")));
        assert_eq!(backend_cli("gemini"), None);
        // Antigravity: el id es `antigravity` (el de `atic_delegate`) y el CLI, `agy`.
        assert_eq!(backend_of(Some("agy")), "antigravity");
        assert_eq!(backend_cli("antigravity"), Some(Some("agy")));
        assert_eq!(backend_cli("agy"), Some(Some("agy")));
        assert_eq!(agent_label("antigravity"), "Antigravity");
        assert_eq!(agent_logo("antigravity"), Some("icons/agents/antigravity.svg"));
        assert!(!blurb("antigravity").is_empty());
    }

    #[test]
    fn cada_agente_acp_vuelve_a_su_cli_por_su_id() {
        // Lo que `atic_list_agents` dice como id es lo que aceptan `atic_delegate` y `atic_list_models`.
        for agent in &acp::AGENTS {
            assert_eq!(backend_cli(backend_of(Some(agent.cli))), Some(Some(agent.cli)), "{}", agent.cli);
        }
    }

    #[test]
    fn el_resultado_tiene_la_forma_de_atic_mcp() {
        let running = outcome("c2", "codex", "running", "", Some(HINT_ASYNC), Duration::from_millis(1500), Vec::new());
        assert_eq!(running["elapsed_s"], 1);
        assert_eq!(running["hint"], HINT_ASYNC);
        assert!(running.get("permissions").is_none());
        let asked = outcome("c2", "codex", "permission_required", "", None, Duration::ZERO, vec![json!({ "id": "p1" })]);
        assert!(asked["hint"].is_null());
        assert_eq!(asked["permissions"][0]["id"], "p1");
    }

    #[test]
    fn el_titulo_son_las_primeras_palabras() {
        assert_eq!(first_words("Revisa el hub"), "Revisa el hub");
        assert_eq!(first_words("uno dos tres cuatro cinco seis siete"), "uno dos tres cuatro cinco seis…");
    }

    #[test]
    fn el_fin_del_turno_segun_el_resultado() {
        assert_eq!(Ended::of(true, &json!({ "isError": true })), Ended::Cancelled);
        assert_eq!(Ended::of(false, &json!({ "isError": true })), Ended::Failed);
        assert_eq!(Ended::of(false, &json!({ "subtype": "success" })), Ended::Done);
    }

    #[test]
    fn un_hijo_de_opencode_va_por_la_suscripcion_y_no_por_zen_de_pago() {
        let available = ["opencode/deepseek-v4.1-flash", "opencode-go/deepseek-v4.1-flash", "opencode/big-pickle-free", "kimi-for-coding/k2"];
        assert_eq!(prefer_subscription("opencode/deepseek-v4.1-flash", &available), "opencode-go/deepseek-v4.1-flash");
        assert_eq!(prefer_subscription("deepseek-v4.1-flash", &available), "opencode-go/deepseek-v4.1-flash");
        assert_eq!(prefer_subscription("opencode/big-pickle-free", &available), "opencode/big-pickle-free");
        assert_eq!(prefer_subscription("kimi-for-coding/k2", &available), "kimi-for-coding/k2");
        let mut sorted = available.to_vec();
        sorted.sort_by_key(|id| opencode_rank(id));
        assert_eq!(sorted, ["opencode-go/deepseek-v4.1-flash", "opencode/big-pickle-free", "kimi-for-coding/k2", "opencode/deepseek-v4.1-flash"]);
        assert_eq!(opencode_needs("opencode/deepseek-v4.1-flash").1, "opencode-zen-balance");
    }

    /// Sin agentes instalados en el test: todo sirve salvo lo que se marque.
    fn todo_sirve() -> (impl Fn(&str) -> bool, impl Fn(&str, &str) -> bool, impl Fn(&str, &str) -> bool) {
        (|_: &str| true, |_: &str, _: &str| true, |_: &str, _: &str| true)
    }

    fn aplicar(prefs: &ModelPrefs, role: Option<&str>, kind: Option<&str>, request: &ModelRef) -> (ModelRef, Option<String>) {
        let (usable, model_ok, effort_ok) = todo_sirve();
        apply_model_prefs(prefs, role, kind, request, "claude", &usable, &model_ok, &effort_ok)
    }

    #[test]
    fn el_filtro_de_gasto_deja_pasar_lo_gratis_y_lo_del_usuario() {
        for policy in ModelSpend::ALL {
            assert_eq!(spend_action(policy, true, false), ModelSpend::Allow);
            assert_eq!(spend_action(policy, false, true), ModelSpend::Allow);
            assert_eq!(spend_action(policy, false, false), policy);
        }
    }

    #[test]
    fn un_modelo_que_gasta_solo_lo_autoriza_el_usuario() {
        // Ni con «El orquestador decide» ni con un modo que no pregunta.
        assert!(!parent_may_allow(Some("bypassPermissions"), MODEL_TOOL, true));
        assert!(!parent_may_allow(Some("bypassPermissions"), MODEL_TOOL, false));
        assert!(asked_by_atic(MODEL_TOOL) && asked_by_atic(OUTSIDE_TOOL) && !asked_by_atic("Bash"));
    }

    #[test]
    fn el_modelo_elegido_por_el_usuario_se_reconoce_segun_el_modo() {
        let glm = ModelRef { backend: "opencode".into(), model: "opencode-go/glm-5.4".into(), effort: String::new() };
        let mut prefs = ModelPrefs { mode: ModelMode::Single, single: glm.clone(), ..Default::default() };
        assert!(prefs.chosen_by_user("opencode", "opencode-go/glm-5.4"));
        assert!(!prefs.chosen_by_user("opencode", "opencode-go/kimi-k3"));
        assert!(!prefs.chosen_by_user("codex", "opencode-go/glm-5.4"));
        // Guardado pero de otro modo: no cuenta.
        prefs.mode = ModelMode::Orchestrator;
        assert!(!prefs.chosen_by_user("opencode", "opencode-go/glm-5.4"));
        prefs.mode = ModelMode::Configured;
        assert!(!prefs.chosen_by_user("opencode", "opencode-go/glm-5.4"));
        prefs.by_role.insert("review".into(), glm);
        assert!(prefs.chosen_by_user("opencode", "opencode-go/glm-5.4"));
    }

    #[test]
    fn en_modo_orquestador_el_pedido_pasa_tal_cual() {
        let prefs = ModelPrefs::default();
        assert_eq!(prefs.mode, ModelMode::Orchestrator);
        let request = ModelRef { backend: "codex".into(), model: "m-pedido".into(), effort: "low".into() };
        assert_eq!(aplicar(&prefs, Some("implementation"), Some("plan"), &request), (request, None));
        // Vacío = heredar del padre, como hoy: sin cambios ni notas.
        assert_eq!(aplicar(&prefs, None, None, &ModelRef::default()), (ModelRef::default(), None));
    }

    #[test]
    fn lo_explicito_gana_a_los_predeterminados() {
        let prefs = ModelPrefs {
            mode: ModelMode::Single,
            single: ModelRef { backend: "codex".into(), model: "m-single".into(), effort: "high".into() },
            ..Default::default()
        };
        let request = ModelRef { backend: "cursor".into(), model: "m-pedido".into(), effort: "low".into() };
        assert_eq!(aplicar(&prefs, Some("implementation"), Some("plan"), &request), (request, None));
    }

    #[test]
    fn el_modo_unico_rellena_lo_vacio() {
        let prefs = ModelPrefs {
            mode: ModelMode::Single,
            single: ModelRef { backend: "codex".into(), model: "m-single".into(), effort: "high".into() },
            ..Default::default()
        };
        let (eff, note) = aplicar(&prefs, Some("test"), Some("patch"), &ModelRef { backend: "".into(), model: "m-pedido".into(), effort: "".into() });
        assert_eq!(eff, ModelRef { backend: "codex".into(), model: "m-pedido".into(), effort: "high".into() });
        assert!(note.is_none(), "{note:?}");
    }

    #[test]
    fn el_modo_configurado_rellena_por_rol_y_kind() {
        let mut by_role = HashMap::new();
        by_role.insert("implementation".into(), ModelRef { backend: "".into(), model: "m-impl".into(), effort: "".into() });
        let mut by_kind = HashMap::new();
        by_kind.insert("plan".into(), ModelRef { backend: "codex".into(), model: "".into(), effort: "high".into() });
        let prefs = ModelPrefs { mode: ModelMode::Configured, by_role, by_kind, ..Default::default() };
        let (eff, note) = aplicar(&prefs, Some("implementation"), Some("plan"), &ModelRef::default());
        // El backend quedó vacío tras el rol: el kind lo refina sin pisar el modelo.
        assert_eq!(eff, ModelRef { backend: "codex".into(), model: "m-impl".into(), effort: "high".into() });
        assert!(note.is_none(), "{note:?}");
    }

    #[test]
    fn un_predeterminado_inutilizable_se_ignora_con_nota() {
        let prefs = ModelPrefs {
            mode: ModelMode::Single,
            single: ModelRef { backend: "codex".into(), model: "m-single".into(), effort: "max".into() },
            ..Default::default()
        };
        let usable = |backend: &str| backend != "codex";
        let model_ok = |_: &str, _: &str| true;
        let effort_ok = |_: &str, _: &str| true;
        let (eff, note) = apply_model_prefs(&prefs, None, None, &ModelRef::default(), "claude", &usable, &model_ok, &effort_ok);
        // El backend cae (hereda del padre: vacío) con nota; modelo y esfuerzo siguen valiendo.
        assert_eq!(eff, ModelRef { backend: "".into(), model: "m-single".into(), effort: "max".into() });
        assert!(note.as_ref().is_some_and(|n| n.contains("predeterminado ignorado") && n.contains("codex")), "{note:?}");
        // Un modelo predeterminado que no calza cae igual, campo por campo.
        let model_ok = |_: &str, _: &str| false;
        let (eff, note) = apply_model_prefs(&prefs, None, None, &ModelRef::default(), "claude", &usable, &model_ok, &effort_ok);
        assert_eq!(eff, ModelRef { backend: "".into(), model: "".into(), effort: "max".into() });
        assert!(note.as_ref().is_some_and(|n| n.contains("codex") && n.contains("m-single")), "{note:?}");
    }

    #[test]
    fn lo_explicito_aunque_no_sirva_lo_decide_el_hub() {
        // `apply_model_prefs` no falla ni corrige lo explícito: sus errores siguen en `create_child`.
        let prefs = ModelPrefs {
            mode: ModelMode::Single,
            single: ModelRef { backend: "codex".into(), model: "m-single".into(), effort: "".into() },
            ..Default::default()
        };
        let usable = |_: &str| false;
        let model_ok = |_: &str, _: &str| false;
        let effort_ok = |_: &str, _: &str| false;
        let request = ModelRef { backend: "yolo".into(), model: "m-pedido".into(), effort: "low".into() };
        let (eff, note) =
            apply_model_prefs(&prefs, Some("implementation"), Some("plan"), &request, "claude", &usable, &model_ok, &effort_ok);
        assert_eq!((eff, note), (request, None));
    }

    #[test]
    fn la_seleccion_publica_el_modo_y_los_predeterminados() {
        let mut by_role = HashMap::new();
        by_role.insert("implementation".into(), ModelRef { backend: "codex".into(), model: "m-impl".into(), effort: "".into() });
        let prefs = ModelPrefs { mode: ModelMode::Configured, by_role, ..Default::default() };
        let selection = selection_json(&prefs);
        assert_eq!(selection["mode"], "configured");
        assert_eq!(selection["by_role"]["implementation"]["model"], "m-impl");
        assert_eq!(selection["single"], json!({ "backend": "", "model": "", "effort": "" }));
        // El modo orquestador (lo de fábrica) también se publica.
        assert_eq!(selection_json(&ModelPrefs::default())["mode"], "orchestrator");
        assert_eq!(selection_json(&ModelPrefs { mode: ModelMode::Single, ..Default::default() })["mode"], "single");
    }

    #[test]
    fn la_delegacion_se_guarda_en_el_daemon_y_vuelve_igual() {
        let delegation = Delegation {
            parent: "c1-abc".into(),
            parent_session: Some("s-madre".into()),
            root: "c1-abc".into(),
            depth: 1,
            role: Some("reviewer".into()),
            backend: "opencode".into(),
            account: None,
            permission_mode: None,
            external: false,
            started: Instant::now() - Duration::from_secs(30),
            wake: true,
            waiters: Vec::new(),
            last: None,
            owns: Vec::new(),
            worktree: None,
            hold: None,
            turn: 0,
            gate: Default::default(),
        };
        let tag = delegation.to_tag();
        // Viaja como JSON (el daemon lo guarda tal cual).
        let tag: Value = serde_json::from_str(&tag.to_string()).unwrap();
        let back = Delegation::from_tag(&tag).unwrap();
        assert_eq!((back.parent.as_str(), back.root.as_str(), back.depth), ("c1-abc", "c1-abc", 1));
        assert_eq!(back.parent_session.as_deref(), Some("s-madre"), "la sesión de la madre sobrevive a la pill; su clave no");
        assert_eq!((back.role.as_deref(), back.backend.as_str()), (Some("reviewer"), "opencode"));
        assert!(back.wake && !back.external && back.waiters.is_empty());
        // El turno sigue contando desde cuando empezó, no desde que volvió.
        assert!(back.started.elapsed() >= Duration::from_secs(29));
        assert!(Delegation::from_tag(&Value::Null).is_none());
        assert!(Delegation::from_tag(&json!({ "parent": "c1" })).is_none(), "sin backend no se entiende");
    }

    /// El cuerpo con los campos nuevos y sin ellos.
    fn cuerpo(body: DelegateBody) -> IsolateOpts {
        parse_isolate_opts(&body).expect("cuerpo válido para el test")
    }

    #[test]
    fn los_campos_nuevos_se_validan() {
        // Sin ellos, todo como hoy.
        let vacio = cuerpo(DelegateBody { text: "hola".into(), ..Default::default() });
        assert_eq!(vacio, IsolateOpts { isolation: None, owns: Vec::new(), base: None, keep: false, integrate: Integrate::Manual });
        // Con ellos, validados y recortados.
        let lleno = cuerpo(DelegateBody {
            isolation: Some(" worktree ".into()),
            owns: Some(vec!["apps/x.rs".into()]),
            base: Some(" dev ".into()),
            keep: Some(true),
            integrate: Some("auto".into()),
            ..Default::default()
        });
        assert_eq!(
            lleno,
            IsolateOpts {
                isolation: Some(Isolation::Worktree),
                owns: vec!["apps/x.rs".to_string()],
                base: Some("dev".to_string()),
                keep: true,
                integrate: Integrate::Auto
            }
        );
        // Lo desconocido y lo vacío son error claro.
        assert!(parse_isolate_opts(&DelegateBody { isolation: Some("aislado".into()), ..Default::default() }).is_err());
        assert!(parse_isolate_opts(&DelegateBody { integrate: Some("siempre".into()), ..Default::default() }).is_err());
        assert!(parse_isolate_opts(&DelegateBody { owns: Some(vec!["apps/x.rs".into(), "  ".into()]), ..Default::default() }).is_err());
    }

    #[test]
    fn el_plan_baja_al_worktree_segun_rol_y_pedido() {
        let por_defecto = |role: Option<&str>| plan_isolation(&cuerpo(DelegateBody::default()), role);
        // Explícito manda, incluso con rol de solo lectura.
        assert!(matches!(
            plan_isolation(&cuerpo(DelegateBody { isolation: Some("worktree".into()), ..Default::default() }), Some("research")),
            Ok(IsolatePlan::Worktree)
        ));
        // Compartido explícito con rol que edita: avisa que pisa archivos.
        match plan_isolation(&cuerpo(DelegateBody { isolation: Some("shared".into()), ..Default::default() }), None) {
            Ok(IsolatePlan::Shared { note }) => assert!(note.as_ref().is_some_and(|note| note.contains("coordinen")), "{note:?}"),
            otro => panic!("compartido explícito con general avisa: {otro:?}"),
        }
        // Compartido explícito con rol de lectura: sin aviso, es lo suyo.
        match plan_isolation(&cuerpo(DelegateBody { isolation: Some("shared".into()), ..Default::default() }), Some("review")) {
            Ok(IsolatePlan::Shared { note }) => assert!(note.is_none()),
            otro => panic!("compartido explícito con review no avisa: {otro:?}"),
        }
        // Por defecto: implementación aísla, diseño comparte.
        assert!(matches!(por_defecto(None), Ok(IsolatePlan::Worktree)));
        assert!(matches!(por_defecto(Some("implementation")), Ok(IsolatePlan::Worktree)));
        assert!(matches!(por_defecto(Some("design")), Ok(IsolatePlan::Shared { .. })));
    }

    #[test]
    fn el_tag_del_hijo_guarda_su_worktree() {
        let worktree = ChildWorktree {
            repo_root: PathBuf::from("/r"),
            path: PathBuf::from("/d/worktrees/r-1234abcd/c2-r1"),
            branch: "atic/c1-r1/c2-r1-tema".into(),
            base_commit: "abc123".into(),
            owns: vec!["apps/x.rs".into()],
            keep: false,
            integrate: Integrate::Manual,
            env_extra: Vec::new(),
            setup_note: String::new(),
            setup_skipped: Vec::new(),
        };
        let delegation = Delegation {
            parent: "c1-r1".into(),
            parent_session: None,
            root: "c1-r1".into(),
            depth: 1,
            role: Some("implementation".into()),
            backend: "claude".into(),
            account: None,
            permission_mode: None,
            external: false,
            started: Instant::now(),
            wake: true,
            waiters: Vec::new(),
            last: None,
            owns: vec!["apps/x.rs".into()],
            worktree: Some(worktree.clone()),
            hold: None,
            turn: 0,
            gate: Default::default(),
        };
        let tag = delegation.to_tag();
        let back = Delegation::from_tag(&tag).expect("el tag con worktree vuelve");
        assert_eq!(back.owns, vec!["apps/x.rs".to_string()]);
        assert_eq!(back.worktree, Some(worktree));
        // Un tag de antes de esta fase (sin worktree ni owns) sigue valiendo.
        let viejo = json!({ "parent": "c1", "root": "c1", "depth": 1, "backend": "claude" });
        let back = Delegation::from_tag(&viejo).expect("el tag viejo vuelve");
        assert!(back.owns.is_empty() && back.worktree.is_none());
    }

    #[test]
    fn un_worktree_creado_de_verdad_es_del_proyecto() {
        use super::super::worktrees;
        if !std::process::Command::new("git").arg("--version").output().is_ok_and(|salida| salida.status.success()) {
            eprintln!("salta: git no está instalado");
            return;
        }
        let base = std::env::temp_dir().join(format!("atic-dl-wt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        let arbol = base.join("hijo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let salida = std::process::Command::new("git").arg("-C").arg(&repo).args(args).output().expect("git para el test");
            assert!(salida.status.success(), "git {args:?} falló");
        };
        git(&["init"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@localhost"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-m", "base"]);
        let rama = worktrees::current_branch(&repo).unwrap().expect("rama base");
        worktrees::create_worktree(&repo, &rama, &arbol, "atic/c1-r1/c2-r1-tema").expect("worktree del test");
        // Un `cwd` al worktree hijo pasa `cwd_allowed`: el hijo abre ahí.
        let roots = [real_path(&repo)];
        assert!(cwd_allowed(&real_path(&arbol), &roots));
        assert!(!cwd_allowed(&real_path(&base), &roots));
        let _ = worktrees::remove_worktree(&repo, &arbol, true);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Una hija retomada tras reiniciar la pill: su `tag` dice la clave vieja de la madre.
    fn hija(key: &str, parent: &str, parent_session: Option<&str>) -> Chat {
        let mut chat = Chat::new(key.into(), 7, PathBuf::from("."));
        chat.acp = Some("opencode");
        chat.delegation = Delegation::from_tag(&json!({
            "parent": parent, "parent_session": parent_session, "root": parent, "depth": 1, "backend": "opencode", "wake": true,
        }));
        chat
    }

    fn madre(key: &str, session: &str) -> Chat {
        let mut chat = Chat::new(key.into(), 7, PathBuf::from("."));
        chat.session_id = Some(session.into());
        chat
    }

    #[test]
    fn tras_reiniciar_la_hija_vuelve_a_su_madre_reabierta_con_otra_clave() {
        // La madre no seguía viva en el proceso del agente: al reabrirla tiene otra clave.
        let mut chats = vec![hija("c7-viejo", "c1-viejo", Some("s-madre")), madre("c1-nuevo", "s-madre"), hija("c8-viejo", "c1-viejo", None)];
        assert_eq!(relink_children(&mut chats), vec!["c7-viejo"]);
        let delegation = chats[0].delegation.as_ref().unwrap();
        assert_eq!((delegation.parent.as_str(), delegation.root.as_str()), ("c1-nuevo", "c1-nuevo"));
        assert!(delegation.wake, "la madre se despierta al terminar, como antes del reinicio");
        // Sin la sesión de la madre (un `tag` de antes) no hay cómo encontrarla.
        assert_eq!(chats[2].delegation.as_ref().unwrap().parent, "c1-viejo");
        // Una madre que siguió viva conserva su clave: no se toca nada.
        let mut chats = vec![madre("c1-viejo", "s-madre"), hija("c7-viejo", "c1-viejo", Some("s-madre"))];
        assert!(relink_children(&mut chats).is_empty());
    }

    #[test]
    fn la_madre_que_no_esta_abierta_se_pide_una_vez() {
        let chats = vec![hija("c7", "c1-viejo", Some("s-madre")), hija("c8", "c1-viejo", Some("s-madre")), hija("c9", "c1-viejo", None)];
        assert_eq!(missing_parents(&chats), vec![(7, "s-madre".to_string())]);
        // Abierta (con otra clave) ya no falta: basta con `relink_children`.
        let chats = vec![hija("c7", "c1-viejo", Some("s-madre")), madre("c1-nuevo", "s-madre")];
        assert!(missing_parents(&chats).is_empty());
    }

    #[test]
    fn un_subagente_acp_se_anota_bajo_la_sesion_de_su_madre() {
        // La hija de OpenCode recibe su sesión en la respuesta de `start`, no en un evento.
        let mut hija_acp = hija("c7", "c1", Some("s-madre"));
        hija_acp.acp_session = Some("oc-hija".into());
        let mut externa = hija("c9", "external", None);
        externa.acp_session = Some("oc-externa".into());
        externa.delegation.as_mut().unwrap().external = true;
        let chats = vec![madre("c1", "s-madre"), hija_acp, hija("c8", "c1", Some("s-madre")), externa];
        // Sin sesión todavía (c8) no hay qué anotar; la de una CLI suelta no tiene madre aquí.
        assert_eq!(subagent_sessions(&chats), vec![("oc-hija".to_string(), "s-madre".to_string())]);
        // Con la madre cerrada vale la sesión que guardó la delegación.
        assert_eq!(subagent_sessions(&chats[1..2]), vec![("oc-hija".to_string(), "s-madre".to_string())]);
        // Una madre ACP (sin sesión de Claude) da la suya.
        let mut madre_acp = Chat::new("c1".into(), 7, PathBuf::from("."));
        madre_acp.acp = Some("opencode");
        madre_acp.acp_session = Some("oc-madre".into());
        let mut hija_acp = hija("c7", "c1", None);
        hija_acp.acp_session = Some("oc-hija".into());
        assert_eq!(subagent_sessions(&[madre_acp, hija_acp]), vec![("oc-hija".to_string(), "oc-madre".to_string())]);
    }

    #[test]
    fn las_hijas_ya_guardadas_se_reconocen_por_las_tarjetas_de_la_madre() {
        use super::super::acp_sessions::{upsert, Entry};
        use super::super::chat::{subagent_message, Item};
        let mut parent = madre("c1", "s-madre");
        let card = wake_message("c7", "Revisión skill M3 (diseño)", "opencode", Some("review"), "done", Duration::from_secs(3), "Listo");
        parent.items.push(Item::Task(subagent_message(&card).unwrap()));
        let mut entries: Vec<Entry> = Vec::new();
        upsert(&mut entries, "oc-hija", "opencode", Path::new("/p"), "Revisión skill M3 (diseño)", 10.);
        upsert(&mut entries, "oc-propia", "opencode", Path::new("/p"), "Otra conversación", 20.);
        // Mismo título, otro agente: no es ella.
        upsert(&mut entries, "gk", "grok", Path::new("/p"), "Revisión skill M3 (diseño)", 30.);
        assert_eq!(delegated_sessions(&parent, &entries), vec!["oc-hija".to_string()]);
        // Sin tarjetas de subagentes no se esconde nada.
        assert!(delegated_sessions(&madre("c2", "s-otra"), &entries).is_empty());
    }

    /// Un repo temporal con el worktree de un hijo (sin commits propios). `None` sin git.
    fn repo_con_hijo(nombre: &str) -> Option<(PathBuf, ChildWorktree)> {
        if !std::process::Command::new("git").arg("--version").output().is_ok_and(|salida| salida.status.success()) {
            eprintln!("salta: git no está instalado");
            return None;
        }
        let base = std::env::temp_dir().join(format!("atic-dl-{nombre}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        let path = base.join("hijo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let salida = std::process::Command::new("git").arg("-C").arg(&repo).args(args).output().expect("git para el test");
            assert!(salida.status.success(), "git {args:?} falló");
        };
        git(&["init"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@localhost"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-m", "base"]);
        let rama = worktrees::current_branch(&repo).unwrap().expect("rama base");
        let branch = "atic/c1/c2-tema".to_string();
        worktrees::create_worktree(&repo, &rama, &path, &branch).expect("worktree del test");
        let base_commit = worktrees::head_commit(&repo).unwrap();
        let work = ChildWorktree {
            repo_root: repo,
            path,
            branch,
            base_commit,
            owns: Vec::new(),
            keep: false,
            integrate: Integrate::Manual,
            env_extra: Vec::new(),
            setup_note: String::new(),
            setup_skipped: Vec::new(),
        };
        Some((base, work))
    }

    #[test]
    fn descartar_no_borra_trabajo_sin_fusionar_sin_force() {
        let Some((base, work)) = repo_con_hijo("descarte") else {
            return;
        };
        std::fs::write(work.path.join("nuevo.txt"), "x\n").unwrap();
        let pendientes = [PorDescartar { sesion: "c2".into(), padre: "c1".into(), trabajo: Some(work.clone()), rama: "atic/integration/c1".into() }];
        let borrar = |fuerza| OpcionesDescarte { borrar_rama: true, quitar_worktree: true, fuerza };
        assert_eq!(descartar(&pendientes, borrar(false)).unwrap_err().code, "needs_confirm");
        assert!(work.path.join("nuevo.txt").is_file(), "sin force no se toca nada");
        let hecho = descartar(&pendientes, borrar(true)).expect("con force se borra");
        assert_eq!(hecho["worktrees_removed"], json!(["c2"]));
        assert_eq!(hecho["branches_deleted"], json!(["c2"]));
        assert!(!work.path.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn la_fila_del_worktree_se_arma_sin_la_conversacion() {
        let Some((base, work)) = repo_con_hijo("fila") else {
            return;
        };
        std::fs::write(work.path.join("nuevo.txt"), "x\n").unwrap();
        let mut fila = FilaWorktree {
            session: "c2".into(),
            backend: "claude".into(),
            role: None,
            worktree: Some(work.clone()),
            en_conflicto: false,
            descartado: false,
            rama: "atic/integration/c1".into(),
        };
        let vista = vista_worktree(&fila);
        assert_eq!((vista["status"].as_str(), vista["integrated"].as_bool()), (Some("sucio"), Some(false)));
        fila.worktree = None;
        assert_eq!(vista_worktree(&fila)["status"], json!("compartido"));
        let _ = worktrees::remove_worktree(&work.repo_root, &work.path, true);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn solo_se_revisa_el_worktree_si_nadie_guarda_su_turno() {
        let mut chat = hija("c2", "c1", None);
        let delegation = chat.delegation.as_mut().unwrap();
        assert!(delegation.worktree_to_clean().is_none(), "compartido: no hay qué revisar");
        delegation.worktree = Some(ChildWorktree {
            repo_root: PathBuf::from("/r"),
            path: PathBuf::from("/d/worktrees/r/c2"),
            branch: "atic/c1/c2-tema".into(),
            base_commit: "abc123".into(),
            owns: Vec::new(),
            keep: false,
            integrate: Integrate::Manual,
            env_extra: Vec::new(),
            setup_note: String::new(),
            setup_skipped: Vec::new(),
        });
        assert!(delegation.worktree_to_clean().is_some());
        delegation.hold = Some(Hold::Finishing { again: None, auto: false, queue: None });
        assert!(delegation.turn_in_flight() && delegation.worktree_to_clean().is_none());
        // Limpiando: ocupado, pero sin turno en camino (`atic_wait` no lo espera).
        delegation.hold = Some(Hold::Cleaning { again: None, queue: None });
        assert!(delegation.held() && delegation.cleaning() && !delegation.turn_in_flight());
        assert!(delegation.worktree_to_clean().is_some());
    }

    #[test]
    fn cerrar_y_descartar_contestan_dentro_del_plazo_del_hub() {
        for path in ["/v1/close", "/v1/discard"] {
            assert!(SLOW_REPLY < hub::answer_limit(path, &json!({})), "{path}");
        }
    }

    #[test]
    fn el_mensaje_se_rearma_sin_las_instrucciones() {
        assert_eq!(without_guide(&with_guide("revisa el parser")), "revisa el parser");
        assert_eq!(without_guide("hola"), "hola");
    }
}
