//! No perder a los subagentes al cambiar de Atic ni al reiniciar: el pegamento entre la ventana
//! y el registro en disco (`delegation_log.rs`).
//!
//! Cada cambio de un hijo se anota. Al tener a la vista la conversación que lo delegó, en este
//! Atic o en el otro, el hijo vuelve a colgar de ella: con su historial si terminó (y su
//! resultado si todavía no llegó, una sola vez), o como «trabajando en otro Atic», sin
//! controlarlo, hasta que termine o lo suelten.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::Context;
use serde_json::{json, Value};

use super::chat::Chat;
use super::delegate::{self, Delegation, Ended};
use super::delegation_log::{self as log, App, Claim, Disk, Entry, Standing, World};
use super::hub::{self, HubFault};
use super::{accounts, acp, CodeView, LOOSE};

/// Cada cuánto se mira el registro: un hijo del otro Atic terminó, o aquel se cerró.
const TICK: Duration = Duration::from_secs(4);
/// Cuántas veces se intenta leer el historial de un hijo antes de darlo por leído.
const READ_TRIES: u8 = 3;
/// Lo que se le dice a quien delegó si el hijo quedó a medias.
const CUT: &str = "Se cortó antes de terminar: el Atic que lo atendía se cerró. Si hace falta, pídele que siga con atic_prompt.";
/// Va delante de lo que alcanzó a responder un turno que nadie vio terminar.
const UNSEEN: &str = "Aviso de Atic: ningún Atic vio terminar este turno, así que puede estar incompleto. Revisa lo que sigue y, si falta algo, retómalo con atic_prompt.";

/// Lo que recuerda esta ventana de los subagentes anotados.
#[derive(Default)]
pub(super) struct Recovery {
    /// El proceso de su agente (0 hasta que saluda).
    daemon: u32,
    /// Las claves de los hijos que trabajan en otro Atic.
    away: HashSet<String>,
    /// Las que aquí se cerraron o ya se integraron: no se anotan ni vuelven hasta otro turno.
    closed: HashSet<String>,
    /// Las claves de todo lo anotado: sus worktrees no quedaron sin dueño.
    known: HashSet<String>,
    /// Historiales pidiéndose.
    reading: HashSet<String>,
    /// Los que no se pudieron leer, y cuántas veces.
    unread: HashMap<String, u8>,
    /// Los chats que se rearmaron desde el registro.
    restored: HashSet<String>,
    /// Aquellos cuyo historial leído muestra que el último turno cerró bien.
    clean: HashSet<String>,
    /// Los que se están cerrando con un aviso (`UNSEEN`).
    unseen: HashSet<String>,
    ticking: bool,
    /// Ya se olvidaron los de sesiones borradas.
    pruned: bool,
}

impl Recovery {
    /// El hijo `key` trabaja en otro Atic.
    pub(super) fn is_away(&self, key: &str) -> bool {
        self.away.contains(key)
    }

    /// Las claves de los subagentes anotados, también los de conversaciones que no se han abierto.
    pub(super) fn known_keys(&self) -> impl Iterator<Item = String> + '_ {
        self.known.iter().cloned()
    }

    /// El hijo `key` empieza un turno aquí.
    pub(super) fn reopen(&mut self, key: &str) {
        self.closed.remove(key);
        self.clean.remove(key);
    }

    /// Se leyó el historial de `key`.
    fn note_history(&mut self, key: &str, messages: &[Value]) {
        if closed_cleanly(messages) {
            self.clean.insert(key.to_string());
        } else {
            self.clean.remove(key);
        }
    }

    /// El turno de `key` se cierra sin que ningún Atic lo haya visto terminar.
    fn close_unseen(&mut self, key: &str) {
        if !self.clean.contains(key) {
            self.unseen.insert(key.to_string());
        }
    }

    /// Antepone el aviso al resultado de `key`, si le toca (una vez).
    pub(super) fn flag_unseen(&mut self, key: &str, reply: &mut String) {
        if self.unseen.remove(key) {
            *reply = format!("{UNSEEN}\n\n{reply}");
        }
    }
}

/// ¿El historial muestra que el turno cerró bien? Solo Claude lo dice: su último mensaje es del
/// agente, que terminó por su cuenta (`end_turn`). Codex y los demás no traen el dato.
fn closed_cleanly(messages: &[Value]) -> bool {
    messages.last().is_some_and(|last| last["type"] == "assistant" && last["message"]["stop_reason"] == "end_turn" && last["interruptedByShutdown"] != true)
}

/// Un hijo anotado cuya conversación principal está abierta aquí.
struct Found {
    entry: Entry,
    standing: Standing,
    /// A este Atic le toca escribirle a la conversación principal.
    parent_free: bool,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Las carpetas de cada cuenta, para saber si una sesión sigue existiendo.
struct Homes {
    claude: Vec<(String, PathBuf)>,
    codex: Vec<(String, PathBuf)>,
}

impl Homes {
    /// Solo se puede saber de Claude y Codex: las demás se olvidan por antigüedad.
    fn gone(&self, cli: Option<&str>, session: &str) -> bool {
        match cli {
            None => !accounts::session_exists(accounts::AccountProvider::Claude, session, &self.claude),
            Some("codex") => !accounts::session_exists(accounts::AccountProvider::Codex, session, &self.codex),
            Some(_) => false,
        }
    }
}

/// Lo que se hace en cada vuelta, en el hilo del registro.
fn look(disk: &mut Disk, world: &World, me: App, parents: &HashSet<String>, homes: Option<Homes>, now: u64) -> (Vec<Found>, HashSet<String>) {
    log::beat(disk, me, world);
    if let Some(homes) = homes {
        disk.entries.retain(|entry| {
            entry.working || now.saturating_sub(entry.updated_ms) < log::GONE_AFTER_MS || !(homes.gone(entry.cli.as_deref(), &entry.session) || homes.gone(entry.parent_cli.as_deref(), &entry.parent_session))
        });
    }
    log::bound(disk, now);
    let found = disk
        .entries
        .iter()
        .filter(|entry| parents.contains(&entry.parent_session))
        .map(|entry| Found { standing: log::standing(entry, me, world), parent_free: log::parent_free(&entry.parent_session, &disk.apps, me, world), entry: entry.clone() })
        .collect();
    (found, disk.entries.iter().map(|entry| entry.key.clone()).collect())
}

impl CodeView {
    fn me(&self) -> App {
        App { pid: std::process::id(), daemon: self.recovery.daemon }
    }

    /// Mira el registro cada tanto y, al cerrarse la ventana, suelta lo que atendía.
    pub(super) fn watch_recovery(&mut self, cx: &mut Context<Self>) {
        cx.on_release(|_, _| {
            let pid = std::process::id();
            drop(log::change(move |disk, _| log::release(disk, pid)));
        })
        .detach();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(TICK).await;
            let looked = this.update(cx, |view, cx| {
                view.recover(cx);
                view.review_refresh(cx);
            });
            if looked.is_err() {
                break;
            }
        })
        .detach();
    }

    /// El proceso del agente saludó: desde ahora se sabe cuál es. Lo que se había rearmado desde
    /// el registro y él todavía tiene andando lo devuelve él, como siempre.
    pub(super) fn recovery_attached(&mut self, hello: &Value) {
        self.recovery.daemon = hello.get("pid").and_then(Value::as_u64).and_then(|pid| u32::try_from(pid).ok()).unwrap_or(0);
        let held: HashSet<&str> = ["sessions", "procs"]
            .iter()
            .filter_map(|list| hello.get(*list).and_then(Value::as_array))
            .flatten()
            .filter_map(|item| item.get("key").and_then(Value::as_str))
            .collect();
        let replaced: Vec<String> = self.chats.iter().filter(|c| !c.live && held.contains(c.key.as_str()) && self.recovery.restored.contains(&c.key)).map(|c| c.key.clone()).collect();
        for key in replaced {
            self.chats.retain(|c| c.key != key);
            self.recovery.restored.remove(&key);
            self.recovery.away.remove(&key);
        }
    }

    /// Una vuelta: lo anotado bajo las conversaciones abiertas, puesto al día.
    pub(super) fn recover(&mut self, cx: &mut Context<Self>) {
        // Sin saber cuál es el proceso del agente no se distingue lo propio de lo ajeno.
        if self.recovery.daemon == 0 || std::mem::replace(&mut self.recovery.ticking, true) {
            return;
        }
        let me = self.me();
        let parents: HashSet<String> = self.chats.iter().filter_map(|c| c.listed_session().map(str::to_string)).collect();
        // La primera vuelta además olvida las de sesiones borradas.
        let saved = (!std::mem::replace(&mut self.recovery.pruned, true)).then(|| self.configs.accounts.clone());
        let now = now_ms();
        let answer = log::change(move |disk, world| {
            let homes = saved.map(|saved| Homes {
                claude: accounts::session_homes(accounts::AccountProvider::Claude, &saved),
                codex: accounts::session_homes(accounts::AccountProvider::Codex, &saved),
            });
            look(disk, world, me, &parents, homes, now)
        });
        cx.spawn(async move |this, cx| {
            let answer = answer.await.ok().flatten();
            let _ = this.update(cx, |view, cx| {
                view.recovery.ticking = false;
                let Some((found, known)) = answer else {
                    return;
                };
                view.recovery.known = known;
                view.forget_vanished(&found, cx);
                for found in found {
                    view.recover_child(found, cx);
                }
            });
        })
        .detach();
    }

    /// Los que se veían trabajando en otro Atic y ya no están anotados (allá los cerraron).
    fn forget_vanished(&mut self, found: &[Found], cx: &mut Context<Self>) {
        let noted: HashSet<&str> = found.iter().map(|found| found.entry.session.as_str()).collect();
        let gone: Vec<String> = self
            .chats
            .iter()
            .filter(|c| self.recovery.away.contains(&c.key) && c.listed_session().is_some_and(|s| !noted.contains(s)))
            .map(|c| c.key.clone())
            .collect();
        for key in gone {
            self.recovery.away.remove(&key);
            if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
                chat.busy = false;
            }
            self.read_child(key, None, cx);
        }
    }

    /// Qué hacer con un hijo anotado.
    fn recover_child(&mut self, found: Found, cx: &mut Context<Self>) {
        let entry = &found.entry;
        if self.recovery.closed.contains(&entry.key) {
            return;
        }
        let Some(parent) = self.chats.iter().find(|c| c.listed_session() == Some(entry.parent_session.as_str())).map(|c| c.key.clone()) else {
            return;
        };
        let Some(chat) = self.chats.iter().find(|c| c.listed_session() == Some(entry.session.as_str())) else {
            self.restore_child(&parent, found, cx);
            return;
        };
        let (key, live, busy) = (chat.key.clone(), chat.live, chat.busy);
        if self.recovery.reading.contains(&key) || self.recovery.closed.contains(&key) || key == parent {
            return;
        }
        if self.recovery.away.contains(&key) {
            if found.standing != Standing::Busy {
                self.recovery.away.remove(&key);
                if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
                    chat.busy = false;
                }
                self.read_child(key, Some(found), cx);
            }
            return;
        }
        // Lo que anda aquí lo llevan sus eventos, como siempre.
        if live || busy || self.queued_children.iter().any(|(queued, _)| *queued == key) {
            return;
        }
        let unread = chat.items.is_empty();
        let turn = match chat.delegation.as_ref() {
            Some(delegation) if delegation.owes_delivery() => return,
            Some(delegation) => {
                // La conversación principal volvió con otra clave (un agente ACP no se reúne solo).
                let orphan = !self.chats.iter().any(|c| c.key == delegation.parent);
                let turn = delegation.turn;
                if orphan {
                    if let Some(delegation) = self.chats.iter_mut().find(|c| c.key == key).and_then(|c| c.delegation.as_mut()) {
                        delegation.parent = parent;
                    }
                }
                // Lo atiende este mismo Atic: lo que sabe es más nuevo que el registro. Salvo que
                // le falte entregar uno ya terminado.
                if entry.app == std::process::id() && turn >= entry.turn && (!entry.owed || entry.working) {
                    return;
                }
                Some(turn)
            }
            // Se había abierto suelto, desde el historial.
            None => {
                self.hang_under(&key, &parent, entry);
                None
            }
        };
        match self.recovery.unread.get(&key) {
            Some(tries) if *tries >= READ_TRIES => return,
            Some(_) => return self.read_child(key, Some(found), cx),
            None => {}
        }
        if found.standing == Standing::Busy {
            self.recovery.away.insert(key.clone());
            if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
                chat.busy = true;
            }
            cx.notify();
        } else if unread || turn.is_some_and(|turn| entry.turn > turn) {
            self.read_child(key, Some(found), cx);
        } else if log::due(entry, found.standing, found.parent_free) {
            self.settle_child(&key, found, cx);
        }
    }

    /// Cuelga el chat `key` de `parent` con lo que dice el registro.
    fn hang_under(&mut self, key: &str, parent: &str, entry: &Entry) {
        let root = self.chats.iter().find(|c| c.key == parent).and_then(|c| c.delegation.as_ref()).map_or_else(|| parent.to_string(), |d| d.root.clone());
        let Some(mut delegation) = Delegation::from_tag(&entry.delegation) else {
            return;
        };
        delegation.parent = parent.to_string();
        delegation.parent_session = Some(entry.parent_session.clone());
        delegation.root = root;
        // La entrega la decide el registro, no la memoria.
        delegation.wake = false;
        delegation.turn = entry.turn;
        if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
            chat.delegation = Some(delegation);
            self.note_subagents();
        }
    }

    /// Rearma un hijo que esta ventana no tenía, con su clave de entonces (así quien lo delegó
    /// lo sigue encontrando).
    fn restore_child(&mut self, parent: &str, found: Found, cx: &mut Context<Self>) {
        let entry = &found.entry;
        let cli = match entry.cli.as_deref() {
            None => None,
            Some(cli) => match acp::agent(cli) {
                Some(agent) => Some(agent.cli),
                None => return,
            },
        };
        let key = if self.chats.iter().any(|c| c.key == entry.key) { self.new_key() } else { entry.key.clone() };
        let workspace = if entry.workspace == LOOSE || self.workspaces.get(entry.workspace).is_some() {
            entry.workspace
        } else {
            self.chats.iter().find(|c| c.key == parent).map_or(LOOSE, |c| c.workspace)
        };
        let mut chat = Chat::new(key.clone(), workspace, entry.cwd.clone());
        chat.acp = cli;
        match cli {
            Some(_) => chat.acp_session = Some(entry.session.clone()),
            None => chat.session_id = Some(entry.session.clone()),
        }
        chat.title = entry.title.clone();
        chat.account = entry.account.clone();
        self.chats.push(chat);
        self.hang_under(&key, parent, entry);
        if self.chats.last().is_none_or(|c| c.delegation.is_none()) {
            self.chats.pop();
            return;
        }
        tracing::info!(key, "atic code: subagente recuperado del registro");
        self.recovery.restored.insert(key.clone());
        if found.standing == Standing::Busy {
            self.recovery.away.insert(key.clone());
            if let Some(chat) = self.chats.last_mut() {
                chat.busy = true;
            }
        }
        self.read_child(key, Some(found), cx);
        cx.notify();
    }

    /// Lee el historial del hijo y, con `then`, resuelve lo que deba.
    fn read_child(&mut self, key: String, then: Option<Found>, cx: &mut Context<Self>) {
        let Some(chat) = self.chats.iter().find(|c| c.key == key) else {
            return;
        };
        let Some(session) = chat.listed_session().map(str::to_string) else {
            return;
        };
        let params = json!({ "sessionId": session, "dir": chat.cwd, "agent": chat.acp, "key": key.clone() });
        self.recovery.reading.insert(key.clone());
        self.request("sessionMessages", params, cx, move |view, reply, cx| {
            view.recovery.reading.remove(&key);
            let Some(chat) = view.chats.iter_mut().find(|c| c.key == key) else {
                return;
            };
            match reply {
                // Un turno que ya corre aquí no se rehace.
                Ok(_) if chat.live => {
                    view.recovery.unread.remove(&key);
                }
                Ok(messages) => {
                    let title = chat.title.clone();
                    let messages = messages.as_array().map(Vec::as_slice).unwrap_or_default();
                    chat.reload_after_transfers(&view.models, messages);
                    chat.title = title;
                    view.recovery.note_history(&key, messages);
                    view.recovery.unread.remove(&key);
                    if let Some(found) = then {
                        view.settle_child(&key, found, cx);
                    }
                }
                Err(error) => {
                    tracing::warn!(key, error, "atic code: no se pudo leer el historial de un subagente");
                    *view.recovery.unread.entry(key.clone()).or_default() += 1;
                }
            }
            cx.notify();
        });
    }

    /// Con el historial ya leído: deja su resultado a mano y, si se debe y le toca a este Atic,
    /// lo entrega.
    fn settle_child(&mut self, key: &str, found: Found, cx: &mut Context<Self>) {
        let Found { entry, standing, parent_free } = found;
        if standing == Standing::Busy {
            return;
        }
        let Some(chat) = self.chats.iter_mut().find(|c| c.key == key && !c.live) else {
            return;
        };
        let title = chat.title.clone();
        let reply = chat.last_reply();
        let Some(delegation) = chat.delegation.as_mut() else {
            return;
        };
        if delegation.owes_delivery() && delegation.waiters.is_empty() {
            return;
        }
        delegation.turn = entry.turn;
        let last = entry.delegation.get("last").filter(|last| !last.is_null() && !entry.working).cloned();
        let Some(last) = last else {
            // Quedó a medias o terminó sin ningún Atic mirando: se cierra el turno como siempre
            // (con su commit, si va aislado). Con quien espera aquí no hay que escribirle a nadie.
            if standing != Standing::Free || (entry.owed && !parent_free) {
                return;
            }
            delegation.wake = entry.owed && delegation.waiters.is_empty();
            // Cortado no es fallado: un worktree sin cambios no se quita, para poder seguirlo.
            // Si Atic se cerró comprobando lo suyo, su turno sí terminó: se comprueba de nuevo.
            let interrupted = delegation.gate.interrupted;
            let done = interrupted || !reply.trim().is_empty();
            if done && !interrupted {
                self.recovery.close_unseen(key);
            }
            self.delegate_finished(key, if done { Ended::Done } else { Ended::Cancelled }, (!done).then(|| CUT.to_string()), cx);
            return;
        };
        delegation.last = Some(last.clone());
        let parent = delegation.parent.clone();
        let (backend, role, elapsed) = (delegation.backend.clone(), delegation.role.clone(), delegation.started.elapsed());
        // Quien lo esperaba mientras trabajaba en otro Atic.
        let waiters = std::mem::take(&mut delegation.waiters);
        if !waiters.is_empty() {
            for (_, waiter) in waiters {
                let _ = waiter.send(Ok(last.clone()));
            }
            self.deliver_once(key, entry.turn, &parent, None, cx);
        } else if entry.owed && parent_free {
            let field = |name: &str| last.get(name).and_then(Value::as_str).unwrap_or_default();
            let elapsed = last.get("elapsed_s").and_then(Value::as_u64).map_or(elapsed, Duration::from_secs);
            let message = delegate::wake_message(key, &title, &backend, role.as_deref(), field("status"), elapsed, field("text"));
            self.deliver_once(key, entry.turn, &parent, Some(message), cx);
        }
        cx.notify();
    }

    /// Anota cómo está el hijo `key`. No hace nada si no es un subagente con sesión, o si no
    /// lo atiende esta ventana.
    pub(super) fn note_delegation(&self, key: &str) {
        let owed = self.chats.iter().find(|c| c.key == key).and_then(|c| c.delegation.as_ref()).is_some_and(|d| d.wake || !d.waiters.is_empty());
        self.note_owing(key, owed);
    }

    /// `note_delegation` diciendo si su resultado todavía no le llega a quien lo delegó.
    fn note_owing(&self, key: &str, owed: bool) {
        let recovery = &self.recovery;
        if recovery.closed.contains(key) || recovery.away.contains(key) || recovery.reading.contains(key) || recovery.unread.contains_key(key) {
            return;
        }
        let Some(chat) = self.chats.iter().find(|c| c.key == key) else {
            return;
        };
        let Some(delegation) = chat.delegation.as_ref().filter(|d| !d.external) else {
            return;
        };
        let Some(session) = chat.listed_session() else {
            return;
        };
        let parent = self.chats.iter().find(|c| c.key == delegation.parent);
        let Some(parent_session) = parent.and_then(Chat::listed_session).or(delegation.parent_session.as_deref()) else {
            return;
        };
        let entry = Entry {
            session: session.to_string(),
            cli: chat.acp.map(str::to_string),
            key: key.to_string(),
            title: chat.title.clone(),
            cwd: chat.cwd.clone(),
            workspace: chat.workspace,
            account: chat.account.clone(),
            parent_session: parent_session.to_string(),
            parent_cli: parent.and_then(|c| c.acp).map(str::to_string),
            delegation: delegation.to_tag(),
            working: chat.busy || delegation.held(),
            turn: delegation.turn,
            owed,
            app: std::process::id(),
            agent_pid: chat.acp.and_then(|_| hub::agent_pid(key)),
            updated_ms: now_ms(),
        };
        drop(log::change(move |disk, world| {
            log::upsert(disk, entry, world);
        }));
    }

    /// El resultado del turno `turn` del hijo `key` va a `parent` una sola vez, aunque haya dos
    /// Atic abiertos. Sin `message` solo se anota que ya nadie lo espera.
    pub(super) fn deliver_once(&mut self, key: &str, turn: u64, parent: &str, message: Option<String>, cx: &mut Context<Self>) {
        // Antes de repartir: que en disco quede cómo terminó, por si lo entrega el otro Atic.
        self.note_owing(key, message.is_some());
        let chat = self.chats.iter().find(|c| c.key == key);
        let session = chat.and_then(Chat::listed_session).map(str::to_string);
        let parent_session = self
            .chats
            .iter()
            .find(|c| c.key == parent)
            .and_then(Chat::listed_session)
            .or_else(|| chat?.delegation.as_ref()?.parent_session.as_deref())
            .map(str::to_string);
        let (Some(session), Some(parent_session)) = (session, parent_session) else {
            // Sin sesión no hay nada anotado: como siempre.
            if let Some(message) = message {
                self.wake_parent(parent, message, cx);
            }
            return;
        };
        let Some(message) = message else {
            drop(log::change(move |disk, _| log::settle(disk, &session, turn)));
            return;
        };
        let me = self.me();
        let noted = session.clone();
        let claim = log::change(move |disk, world| log::claim(disk, &noted, turn, &parent_session, me, world));
        let parent = parent.to_string();
        cx.spawn(async move |this, cx| {
            // Sin registro (no se pudo leer), manda lo que se sabe aquí.
            if !matches!(claim.await.ok().flatten().unwrap_or(Claim::Deliver), Claim::Deliver) {
                return;
            }
            let _ = this.update(cx, |view, cx| {
                if view.chats.iter().any(|c| c.key == parent) {
                    view.wake_parent(&parent, message, cx);
                    cx.notify();
                } else {
                    drop(log::change(move |disk, _| log::unclaim(disk, &session, turn)));
                }
            });
        })
        .detach();
    }

    /// El hijo `key` trabaja en otro Atic: aquí no se le manda, ni se corta ni se cierra.
    pub(super) fn refuse_away(&self, key: &str) -> Result<(), HubFault> {
        if self.recovery.is_away(key) {
            return Err(HubFault::new("busy", "el subagente está trabajando en otro Atic: espera su resultado, que llega cuando termine"));
        }
        Ok(())
    }

    /// Se detuvo `parent`: sus hijos del otro Atic siguen, pero ya no lo despiertan.
    pub(super) fn interrupt_away(&mut self, parent: &str) {
        let away: HashSet<String> = self
            .chats
            .iter()
            .filter(|c| self.recovery.away.contains(&c.key) && c.delegation.as_ref().is_some_and(|d| d.parent == parent))
            .filter_map(|c| c.listed_session().map(str::to_string))
            .collect();
        if !away.is_empty() {
            drop(log::change(move |disk, _| disk.entries.iter_mut().filter(|entry| away.contains(&entry.session)).for_each(|entry| entry.owed = false)));
        }
    }

    /// Se cerró, se descartó o se integró el hijo `key`: se olvida. Uno que trabaja en otro
    /// Atic solo se deja de mostrar aquí.
    pub(super) fn forget_delegation(&mut self, key: &str) {
        let session = self.chats.iter().find(|c| c.key == key).and_then(Chat::listed_session).map(str::to_string);
        self.recovery.closed.insert(key.to_string());
        self.recovery.restored.remove(key);
        self.recovery.unread.remove(key);
        if self.recovery.away.remove(key) {
            return;
        }
        let key = key.to_string();
        drop(log::change(move |disk, _| disk.entries.retain(|entry| entry.key != key && Some(&entry.session) != session.as_ref())));
    }

    /// Se borró la conversación `session`: ella y sus hijos se olvidan.
    pub(super) fn forget_delegations_of(&mut self, session: &str) {
        let session = session.to_string();
        drop(log::change(move |disk, _| disk.entries.retain(|entry| entry.session != session && entry.parent_session != session)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solo_vuelven_los_hijos_de_las_conversaciones_abiertas() {
        let entry = |session: &str, parent: &str, app: u32| Entry { session: session.into(), key: format!("k-{session}"), parent_session: parent.into(), app, updated_ms: 10, ..Entry::default() };
        let mut disk = Disk { apps: vec![], entries: vec![entry("a", "madre", 1), entry("b", "otra", 1)] };
        let world = World { alive: &|pid| pid == 1 || pid == 2, mark: &|_| None };
        let parents = HashSet::from(["madre".to_string()]);
        let (found, known) = look(&mut disk, &world, App { pid: 2, daemon: 3 }, &parents, None, 20);
        assert_eq!(found.iter().map(|found| (found.entry.session.as_str(), found.standing, found.parent_free)).collect::<Vec<_>>(), [("a", Standing::Theirs, true)]);
        assert_eq!(known.len(), 2, "los worktrees de las no abiertas tampoco quedan sin dueño");
        assert_eq!(disk.apps, vec![App { pid: 2, daemon: 3 }]);
    }

    #[test]
    fn un_turno_que_nadie_vio_terminar_no_llega_como_terminado_a_secas() {
        let closing = |history: &[Value]| {
            let mut recovery = Recovery::default();
            recovery.note_history("c2", history);
            recovery.close_unseen("c2");
            let mut reply = "Voy por la mitad".to_string();
            recovery.flag_unseen("c2", &mut reply);
            let mut again = "otro turno".to_string();
            recovery.flag_unseen("c2", &mut again);
            assert_eq!(again, "otro turno", "el aviso va una vez");
            reply
        };
        let said = |stop: Value| json!({ "type": "assistant", "message": { "stop_reason": stop } });
        let warned = format!("{UNSEEN}\n\nVoy por la mitad");
        // Cortado entre herramientas, con el encargo sin responder, o sin el dato (Codex).
        assert_eq!(closing(&[said("tool_use".into()), json!({ "type": "user" })]), warned);
        assert_eq!(closing(&[said("end_turn".into()), json!({ "type": "user" })]), warned);
        assert_eq!(closing(&[said(Value::Null)]), warned);
        assert_eq!(closing(&[]), warned);
        // El historial dice que cerró bien: va tal cual.
        assert_eq!(closing(&[said("end_turn".into())]), "Voy por la mitad");
    }

    #[test]
    fn se_olvidan_las_de_sesiones_borradas() {
        let homes = || Some(Homes { claude: Vec::new(), codex: Vec::new() });
        let entry = |session: &str, cli: Option<&str>, updated_ms: u64| Entry { session: session.into(), cli: cli.map(str::to_string), parent_session: "madre".into(), parent_cli: cli.map(str::to_string), updated_ms, ..Entry::default() };
        let now = log::GONE_AFTER_MS * 2;
        let mut disk = Disk { apps: vec![], entries: vec![entry("borrada", None, 1), entry("recien", None, now), entry("opencode", Some("opencode"), 1)] };
        let world = World { alive: &|_| false, mark: &|_| None };
        look(&mut disk, &world, App { pid: 2, daemon: 3 }, &HashSet::new(), homes(), now);
        assert_eq!(disk.entries.iter().map(|e| e.session.as_str()).collect::<Vec<_>>(), ["recien", "opencode"]);
    }
}
