//! El traspaso de reuniones a otro equipo, del lado del servicio: la puerta de
//! quien recibe, la fila de quien manda y los avisos `Migrate*`. Los bytes van
//! por el camino `xfer2` de siempre (reanudación, `Ack` y cancelación), con
//! `Purpose::Migration`.

use std::collections::VecDeque;

use super::*;

/// Lo que se le contesta a un envío que llega sin la puerta abierta.
const CLOSED: &str = "el otro equipo no está recibiendo este traspaso";
/// Cuántos traspasos cancelados se recuerdan como mucho.
const MAX_CANCELLED: usize = 32;

#[derive(Default)]
pub(super) struct State {
    /// Las puertas abiertas: dónde queda lo de cada (equipo, traspaso). Sin
    /// puerta, todo envío del traspaso se rechaza.
    doors: HashMap<(EndpointId, u64), PathBuf>,
    /// Lo que falta mandar de cada (equipo, traspaso), de a una reunión.
    queues: HashMap<(EndpointId, u64), Queue>,
    /// Los cancelados: lo que la app alcance a pedir después ya no se manda.
    cancelled: Vec<(EndpointId, u64)>,
}

struct Queue {
    waiting: VecDeque<(String, Vec<PathBuf>)>,
    /// La de todo el traspaso: la comparte el envío en vuelo.
    cancel: CancelSignal,
}

/// De qué traspaso y reunión es un envío: con ella sus avisos salen como
/// `Migrate*` y no como `Files*`.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Tag {
    pub(super) peer: EndpointId,
    pub(super) session: u64,
    pub(super) item: String,
    pub(super) outgoing: bool,
}

/// Por aquí salen los avisos de todo envío. Los de un traspaso se traducen, y
/// los que no tienen par (empezó, pausa, cancelado aquí) no salen.
pub(super) fn xfer_event(shared: &Shared, tag: Option<&Tag>, event: Event) {
    let Some(Tag { peer: id, session, item, outgoing }) = tag.cloned() else {
        let _ = shared.events.send(event);
        return;
    };
    let event = match event {
        Event::FilesProgress { outgoing, have, total, bps, .. } => Event::MigrateProgress { id, session, item, outgoing, have, total, bps },
        Event::FilesSent { .. } => Event::MigrateItemSent { id, session, item },
        Event::FilesFailed { reason, .. } => {
            tracing::warn!("traspaso: {reason}");
            Event::MigrateItemFailed { id, session, item, outgoing, reason }
        }
        Event::FilesCancelled { by_peer: true, .. } => Event::MigrateItemFailed { id, session, item, outgoing, reason: "el otro equipo lo canceló".into() },
        _ => return,
    };
    let _ = shared.events.send(event);
}

impl Service {
    /// Si hay sesión con ese equipo y entiende el traspaso de reuniones.
    pub fn migrate_capable(&self, peer: &EndpointId) -> bool {
        lock(&self.shared.links).get(peer).is_some_and(|l| l.migrate && l.conn.close_reason().is_none())
    }

    /// Le dice algo del traspaso a ese equipo. `false` si no salió: no hay
    /// sesión, el otro no entiende el traspaso o el mensaje no cabe (una oferta
    /// desmesurada), sin cortar la sesión. Un `Cancel` además corta lo de aquí,
    /// salga o no.
    pub fn migrate_send(&self, peer: &EndpointId, msg: MigrateMsg) -> bool {
        let cancel = match &msg {
            MigrateMsg::Cancel { session } => Some(*session),
            MigrateMsg::Offer { session, .. } => {
                lock(&self.shared.migrate).cancelled.retain(|k| *k != (*peer, *session));
                None
            }
            MigrateMsg::Other => return false,
            _ => None,
        };
        let fits = msg.within_limits();
        let msg = Msg::Migrate { msg };
        // Uno que no cabe en un frame haría fallar la escritura y cortaría la sesión.
        let fits = fits && encode_frame(&msg).is_ok();
        let tx = lock(&self.shared.links).get(peer).filter(|l| l.migrate && l.conn.close_reason().is_none()).map(|l| l.tx.clone());
        let sent = fits && tx.is_some_and(|tx| tx.send(msg).is_ok());
        // Después de encolar el aviso, para que llegue antes que los cortes.
        if let Some(session) = cancel {
            cancel_session(&self.shared, *peer, session);
        }
        sent
    }

    /// El que recibe abre (`Some`) o cierra (`None`) la puerta a lo de ese
    /// traspaso. En `dir` (la carpeta de paso) queda cada reunión en una
    /// carpeta nueva ([`Event::MigrateItemReceived`]). Cerrarla corta lo que
    /// venga llegando y borra lo que quedó a medias.
    pub fn migrate_accept(&self, peer: EndpointId, session: u64, dir: Option<PathBuf>) {
        let Some(dir) = dir else {
            return close(&self.shared, Some(peer), Some(session), false);
        };
        let mut state = lock(&self.shared.migrate);
        state.cancelled.retain(|k| *k != (peer, session));
        state.doors.insert((peer, session), dir);
    }

    /// Manda los archivos de una reunión. Las llamadas de un mismo traspaso van
    /// en fila, de a una; cada una termina en [`Event::MigrateItemSent`] o
    /// [`Event::MigrateItemFailed`] (salvo que se cancele aquí).
    pub fn migrate_files(&self, peer: EndpointId, session: u64, item: String, paths: Vec<PathBuf>) {
        let key = (peer, session);
        let mut state = lock(&self.shared.migrate);
        if state.cancelled.contains(&key) {
            drop(state);
            let tag = Tag { peer, session, item, outgoing: true };
            return xfer_event(&self.shared, Some(&tag), Event::FilesFailed { xfer: None, reason: "el traspaso se canceló".into() });
        }
        if let Some(queue) = state.queues.get_mut(&key) {
            queue.waiting.push_back((item, paths));
            return;
        }
        let cancel = CancelSignal::new();
        state.queues.insert(key, Queue { waiting: VecDeque::from([(item, paths)]), cancel: cancel.clone() });
        tokio::spawn(run_queue(self.shared.clone(), peer, session, cancel));
    }
}

/// Vacía la fila de un traspaso, una reunión tras otra.
async fn run_queue(shared: Arc<Shared>, peer: EndpointId, session: u64, cancel: CancelSignal) {
    let key = (peer, session);
    // La fila de esta tarea: una cancelada y vuelta a crear es de otra.
    let mine = |queue: &Queue| Arc::ptr_eq(&queue.cancel.flag, &cancel.flag);
    loop {
        let (item, paths) = {
            let mut state = lock(&shared.migrate);
            let Some(queue) = state.queues.get_mut(&key).filter(|q| mine(q)) else { return };
            let Some(next) = queue.waiting.pop_front() else {
                state.queues.remove(&key);
                return;
            };
            next
        };
        let tag = Tag { peer, session, item, outgoing: true };
        if !send_item(&shared, tag, paths, cancel.clone()).await {
            continue;
        }
        // El enlace no volvió: lo que sigue en la fila no puede esperar otro
        // plazo entero cada uno.
        let rest = {
            let mut state = lock(&shared.migrate);
            if !state.queues.get(&key).is_some_and(mine) {
                return;
            }
            state.queues.remove(&key).map(|q| q.waiting).unwrap_or_default()
        };
        for (item, _) in rest {
            let tag = Tag { peer, session, item, outgoing: true };
            xfer_event(&shared, Some(&tag), Event::FilesFailed { xfer: None, reason: "se cortó la conexión y no se pudo reanudar a tiempo".into() });
        }
        return;
    }
}

/// Manda una reunión por `xfer2`. `true` si se dio por perdido el enlace.
async fn send_item(shared: &Arc<Shared>, tag: Tag, paths: Vec<PathBuf>, cancel: CancelSignal) -> bool {
    // El tope de `collect` (`MAX_TOTAL`) es por reunión, no por traspaso.
    let listed = tokio::task::spawn_blocking(move || {
        let (offer, sources) = files::collect(&paths, Purpose::Migration)?;
        let fingerprints = sources.iter().map(|s| files::source_fingerprint(s)).collect();
        Ok::<_, anyhow::Error>((offer, sources, fingerprints))
    })
    .await
    .map_err(anyhow::Error::from)
    .and_then(|listed| listed);
    if cancel.is_cancelled() {
        return false;
    }
    let (mut offer, sources, fingerprints) = match listed {
        Ok(listed) => listed,
        Err(e) => {
            xfer_event(shared, Some(&tag), Event::FilesFailed { xfer: None, reason: format!("{e:#}") });
            return false;
        }
    };
    offer.id = wire_id();
    offer.migrate = Some(files::MigrateRef { session: tag.session, item: tag.item.clone() });
    let local = shared.next_xfer.fetch_add(1, Ordering::Relaxed);
    let peer = tag.peer;
    lock(&shared.xfers).insert(local, XferHandle { cancel: cancel.clone(), peer, migrate: Some((tag.session, true)) });
    let job = OutJob {
        peer,
        local,
        name: shared.node.peer(&peer).map(|p| p.name).unwrap_or_default(),
        count: offer.entries.iter().filter(|e| !e.dir).count(),
        total: offer.total(),
        offer,
        sources,
        fingerprints,
        xfer2: true,
        cancel,
        tag: Some(tag),
    };
    run_outgoing(shared.clone(), job).await
}

/// Si este envío del traspaso puede entrar: con la puerta abierta para ese
/// equipo y ese traspaso, y por `xfer2`. Devuelve su marca y la carpeta.
pub(super) fn admit(shared: &Shared, peer: EndpointId, offer: &files::Offer, xfer2: bool) -> Option<(Tag, PathBuf)> {
    let wanted = offer.migrate.as_ref().filter(|m| m.item.len() <= files::MAX_ITEM_ID)?;
    if !xfer2 || offer.id == 0 {
        return None;
    }
    let dir = lock(&shared.migrate).doors.get(&(peer, wanted.session)).cloned()?;
    Some((Tag { peer, session: wanted.session, item: wanted.item.clone(), outgoing: false }, dir))
}

/// Le contesta al que manda que aquí no se está recibiendo eso.
pub(super) async fn refuse(peer: EndpointId, send: &mut Option<iroh::endpoint::SendStream>) {
    tracing::info!(peer = %peer.fmt_short(), "traspaso: llegó un envío sin la puerta abierta, se rechaza");
    if let Some(send) = send {
        notify_failed_frame(send, CLOSED).await;
    }
}

pub(super) fn door_open(shared: &Shared, tag: &Tag) -> bool {
    lock(&shared.migrate).doors.contains_key(&(tag.peer, tag.session))
}

/// Si con ese equipo hay (o hubo recién) un traspaso entrando.
pub(super) fn involved(shared: &Shared, peer: EndpointId) -> bool {
    let state = lock(&shared.migrate);
    state.doors.keys().chain(&state.cancelled).any(|(p, _)| *p == peer)
}

/// Lo que dice el otro del traspaso.
pub(super) fn heard(shared: &Shared, peer: EndpointId, name: &str, mut msg: MigrateMsg, tx: &UnboundedSender<Msg>) {
    if !msg.within_limits() {
        tracing::warn!("traspaso: «{name}» mandó una lista que pasa de los topes, se descarta");
        if let MigrateMsg::Offer { session, .. } = msg {
            let _ = tx.send(Msg::Migrate { msg: MigrateMsg::Answer { session, accept: false, want: Vec::new() } });
        }
        return;
    }
    match &mut msg {
        MigrateMsg::Other => return,
        MigrateMsg::Cancel { session } => cancel_session(shared, peer, *session),
        MigrateMsg::Offer { session, .. } => lock(&shared.migrate).cancelled.retain(|k| *k != (peer, *session)),
        MigrateMsg::ItemDone { reason: Some(reason), .. } => *reason = clean_text(reason, 200),
        _ => {}
    }
    let _ = shared.events.send(Event::Migrate { id: peer, name: name.to_string(), msg });
}

/// Se canceló un traspaso, aquí o allá: se corta en los dos sentidos.
fn cancel_session(shared: &Shared, peer: EndpointId, session: u64) {
    {
        let cancelled = &mut lock(&shared.migrate).cancelled;
        cancelled.retain(|k| *k != (peer, session));
        cancelled.push((peer, session));
        if cancelled.len() > MAX_CANCELLED {
            cancelled.remove(0);
        }
    }
    close(shared, Some(peer), Some(session), true);
}

/// Cierra las puertas y corta lo que llega; con `outgoing`, también las filas
/// y lo que sale. `None` es «cualquiera».
pub(super) fn close(shared: &Shared, peer: Option<EndpointId>, session: Option<u64>, outgoing: bool) {
    let hit = |p: EndpointId, s: u64| peer.is_none_or(|peer| peer == p) && session.is_none_or(|session| session == s);
    {
        let mut state = lock(&shared.migrate);
        state.doors.retain(|(p, s), _| !hit(*p, *s));
        if outgoing {
            state.queues.retain(|(p, s), queue| {
                let gone = hit(*p, *s);
                if gone {
                    queue.cancel.cancel();
                }
                !gone
            });
        }
    }
    let cancels: Vec<CancelSignal> = lock(&shared.xfers)
        .values()
        .filter(|h| h.migrate.is_some_and(|(s, out)| hit(h.peer, s) && (outgoing || !out)))
        .map(|h| h.cancel.clone())
        .collect();
    for cancel in cancels {
        cancel.cancel();
    }
    // Lo pausado a medias ya no tiene tarea que escuche la señal.
    let paused: Vec<((EndpointId, u64), PartialIncoming)> = {
        let mut partials = lock(&shared.incoming_partial);
        let keys: Vec<_> = partials.iter().filter(|(_, p)| p.tag.as_ref().is_some_and(|t| hit(t.peer, t.session))).map(|(k, _)| *k).collect();
        keys.iter().filter_map(|k| partials.remove(k).map(|p| (*k, p))).collect()
    };
    for (key, partial) in paused {
        cancelled_remember(shared, key);
        lock(&shared.xfers).remove(&partial.local_xfer);
        // Fuera del runtime también vale.
        let _ = std::thread::Builder::new().name("atic-kvm-migrate".into()).spawn(move || remove_roots_sync(&partial.roots));
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{archivo_grande, archivos_iguales, next, vinculados, Rx};
    use super::*;
    use crate::files::MigrateRef;

    const SESSION: u64 = 77;

    struct Bench {
        base: PathBuf,
        staging: PathBuf,
        pc: Service,
        pc_rx: Rx,
        mac: Service,
        mac_rx: Rx,
    }

    /// Dos equipos vinculados y conectados; el PC comparte con el Mac, así que
    /// la sesión vuelve sola si se corta.
    async fn bench(name: &str) -> Bench {
        let base = std::env::temp_dir().join(format!("atic-kvm-migrate-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let (pc, mut pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        pc.share(Some(Share { peer: mac.id(), side: Side::Right })).unwrap();
        next(&mut pc_rx, |e| matches!(e, Event::Connected { .. })).await;
        next(&mut mac_rx, |e| matches!(e, Event::Connected { .. })).await;
        Bench { staging: base.join("paso"), base, pc, pc_rx, mac, mac_rx }
    }

    impl Bench {
        fn end(self) {
            self.pc.stop();
            self.mac.stop();
            let _ = std::fs::remove_dir_all(self.base);
        }

        /// La carpeta de una reunión en el que manda, con un audio de `mb` MB.
        fn meeting(&self, id: &str, mb: usize) -> Vec<PathBuf> {
            let dir = self.base.join("grabaciones").join(id);
            std::fs::create_dir_all(&dir).unwrap();
            archivo_grande(&dir.join("mic.wav"), mb);
            std::fs::write(dir.join("transcript.json"), id).unwrap();
            vec![dir.join("mic.wav"), dir.join("transcript.json")]
        }

        /// Lo que queda en la carpeta de paso.
        fn staged(&self) -> usize {
            std::fs::read_dir(&self.staging).map(|d| d.count()).unwrap_or(0)
        }

        async fn until_staging_is_empty(&self) {
            for _ in 0..250 {
                if self.staged() == 0 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("quedó algo a medias en la carpeta de paso");
        }
    }

    fn item(id: &str) -> atic_core::migrate::Item {
        atic_core::migrate::Item {
            kind: Default::default(),
            recording: atic_core::Recording { id: id.into(), ..atic_core::Recording::new(Default::default()) },
            files: Vec::new(),
            phone_id: None,
        }
    }

    async fn received(rx: &mut Rx) -> (String, PathBuf) {
        let Event::MigrateItemReceived { item, dir, session: SESSION, .. } = next(rx, |e| matches!(e, Event::MigrateItemReceived { .. })).await else { unreachable!() };
        (item, dir)
    }

    async fn failed(rx: &mut Rx) -> (String, bool, String) {
        let Event::MigrateItemFailed { item, outgoing, reason, .. } = next(rx, |e| matches!(e, Event::MigrateItemFailed { .. })).await else { unreachable!() };
        (item, outgoing, reason)
    }

    /// Todo lo que haya llegado (tras dar tiempo), sin avisos de archivos comunes.
    async fn drain(rx: &mut Rx) -> Vec<Event> {
        tokio::time::sleep(Duration::from_millis(400)).await;
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    fn is_files_event(e: &Event) -> bool {
        format!("{e:?}").starts_with("Files")
    }

    /// Oferta, respuesta y dos reuniones en fila: llegan en orden, cada una en
    /// su carpeta y con sus nombres, sin avisos de «archivos recibidos».
    #[tokio::test]
    async fn el_traspaso_va_y_vuelve() {
        let mut b = bench("roundtrip").await;
        let (mac, pc) = (b.mac.id(), b.pc.id());
        assert!(b.pc.migrate_capable(&mac));
        let offer = MigrateMsg::Offer { session: SESSION, items: vec![item("uno"), item("dos")] };
        assert!(b.pc.migrate_send(&mac, offer.clone()));
        let Event::Migrate { msg, .. } = next(&mut b.mac_rx, |e| matches!(e, Event::Migrate { .. })).await else { unreachable!() };
        assert_eq!(msg, offer);
        b.mac.migrate_accept(pc, SESSION, Some(b.staging.clone()));
        let answer = MigrateMsg::Answer { session: SESSION, accept: true, want: Vec::new() };
        assert!(b.mac.migrate_send(&pc, answer.clone()));
        next(&mut b.pc_rx, |e| matches!(e, Event::Migrate { msg, .. } if *msg == answer)).await;

        let (uno, dos) = (b.meeting("uno", 3), b.meeting("dos", 1));
        b.pc.migrate_files(mac, SESSION, "uno".into(), uno.clone());
        b.pc.migrate_files(mac, SESSION, "dos".into(), dos.clone());

        let (first, first_dir) = received(&mut b.mac_rx).await;
        let (second, second_dir) = received(&mut b.mac_rx).await;
        assert_eq!((first.as_str(), second.as_str()), ("uno", "dos"));
        assert_ne!(first_dir, second_dir);
        for (dir, sources) in [(&first_dir, &uno), (&second_dir, &dos)] {
            assert_eq!(dir.parent(), Some(b.staging.as_path()));
            assert_eq!(std::fs::read_dir(dir).unwrap().count(), 2, "nada de «mic (2).wav»");
            assert!(archivos_iguales(&dir.join("mic.wav"), &sources[0]));
            assert!(archivos_iguales(&dir.join("transcript.json"), &sources[1]));
        }

        let mut sent = Vec::new();
        let mut seen = Vec::new();
        while sent.len() < 2 {
            let event = next(&mut b.pc_rx, |_| true).await;
            if let Event::MigrateItemSent { item, .. } = &event {
                sent.push(item.clone());
            }
            seen.push(event);
        }
        assert_eq!(sent, ["uno", "dos"]);
        assert!(seen.iter().any(|e| matches!(e, Event::MigrateProgress { outgoing: true, have, total, .. } if have == total)));
        seen.extend(drain(&mut b.pc_rx).await);
        seen.extend(drain(&mut b.mac_rx).await);
        assert!(!seen.iter().any(is_files_event), "{seen:?}");

        // Lo que se anuncia al otro después de cada una, y el cierre.
        let done = MigrateMsg::ItemDone { session: SESSION, item: "uno".into(), ok: false, reason: Some("sin\u{202e} espacio".into()) };
        assert!(b.mac.migrate_send(&pc, done));
        let Event::Migrate { msg: MigrateMsg::ItemDone { reason, .. }, .. } = next(&mut b.pc_rx, |e| matches!(e, Event::Migrate { .. })).await else { unreachable!() };
        assert_eq!(reason.as_deref(), Some("sin espacio"), "el texto ajeno llega limpio");
        b.end();
    }

    /// Todo el camino con dos bibliotecas de verdad: primero los textos, después el
    /// audio. Llega con su título y su fecha, no toca lo que ya había y a la tercera
    /// no queda nada por pasar.
    #[tokio::test]
    async fn las_reuniones_pasan_de_una_biblioteca_a_otra() {
        use atic_core::migrate::{import, inventory, sources, staging_dir, wanted, Scope};
        use atic_core::{AppDirs, Db, Recording, RecordingStatus};

        let mut b = bench("bibliotecas").await;
        let (mac, pc) = (b.mac.id(), b.pc.id());
        let library = |name: &str| {
            let dirs = AppDirs::at(b.base.join(name));
            std::fs::create_dir_all(dirs.recordings_dir()).unwrap();
            let db = Db::open(&dirs.db_path()).unwrap();
            (dirs, db)
        };
        let (here, here_db) = library("datos-pc");
        let (there, there_db) = library("datos-mac");
        let add = |dirs: &AppDirs, db: &Db, id: &str, title: &str, mb: usize| {
            let dir = dirs.recording_dir(id);
            std::fs::create_dir_all(&dir).unwrap();
            archivo_grande(&dir.join("mic.wav"), mb);
            std::fs::write(dir.join("transcript.json"), title).unwrap();
            let recording = Recording {
                id: id.into(),
                title: title.into(),
                duration_secs: 3_600,
                mic_path: Some("mic.wav".into()),
                status: RecordingStatus::Transcribed,
                ..Recording::new(Default::default())
            };
            db.insert_recording(&recording).unwrap();
        };
        add(&here, &here_db, "uno", "Reunión de «diseño»", 12);
        add(&here, &here_db, "dos", "Semanal", 3);
        add(&there, &there_db, "propia", "La del trabajo", 1);

        for (round, scope) in [(1, Scope::TextOnly), (2, Scope::Full), (3, Scope::Full)] {
            let session = SESSION + round;
            let offer = MigrateMsg::Offer { session, items: inventory(&here_db, &here, scope).unwrap() };
            assert!(b.pc.migrate_send(&mac, offer));
            let Event::Migrate { msg: MigrateMsg::Offer { items, .. }, .. } =
                next(&mut b.mac_rx, |e| matches!(e, Event::Migrate { .. })).await
            else {
                unreachable!()
            };
            let want = wanted(&there_db, &there, &items).unwrap();
            assert_eq!(want.len(), if round == 3 { 0 } else { 2 }, "vuelta {round}");
            b.mac.migrate_accept(pc, session, Some(staging_dir(&there)));
            assert!(b.mac.migrate_send(&pc, MigrateMsg::Answer { session, accept: true, want }));
            let Event::Migrate { msg: MigrateMsg::Answer { want, .. }, .. } =
                next(&mut b.pc_rx, |e| matches!(e, Event::Migrate { msg: MigrateMsg::Answer { .. }, .. })).await
            else {
                unreachable!()
            };
            for asked in &want {
                b.pc.migrate_files(mac, session, asked.id.clone(), sources(&here, &items, asked).unwrap());
            }
            for _ in &want {
                let Event::MigrateItemReceived { item: id, dir, .. } =
                    next(&mut b.mac_rx, |e| matches!(e, Event::MigrateItemReceived { .. })).await
                else {
                    unreachable!()
                };
                let item = items.iter().find(|item| item.recording.id == id).unwrap();
                let asked = want.iter().find(|asked| asked.id == id).unwrap();
                import(&there_db, &there, item, asked, &dir).unwrap();
            }
            if round == 1 {
                assert!(!there.recording_dir("uno").join("mic.wav").exists());
            }
        }

        for id in ["uno", "dos"] {
            let (sent, got) = (here_db.get_recording(id).unwrap().unwrap(), there_db.get_recording(id).unwrap().unwrap());
            assert_eq!((got.title, got.started_at, got.duration_secs), (sent.title, sent.started_at, sent.duration_secs));
            assert_eq!((got.mic_path, got.status), (sent.mic_path, sent.status));
            for name in ["mic.wav", "transcript.json"] {
                assert!(archivos_iguales(&here.recording_dir(id).join(name), &there.recording_dir(id).join(name)));
            }
        }
        assert_eq!(there_db.get_recording("propia").unwrap().unwrap().title, "La del trabajo");
        assert_eq!(there_db.list_recordings().unwrap().len(), 3);
        assert_eq!(here_db.list_recordings().unwrap().len(), 2, "el original queda como estaba");
        b.end();
    }

    /// Sin archivos que mandar igual llega la reunión, con su carpeta vacía.
    #[tokio::test]
    async fn una_reunion_sin_archivos_llega_con_la_carpeta_vacia() {
        let mut b = bench("empty").await;
        b.mac.migrate_accept(b.pc.id(), SESSION, Some(b.staging.clone()));
        b.pc.migrate_files(b.mac.id(), SESSION, "sola".into(), Vec::new());
        let (id, dir) = received(&mut b.mac_rx).await;
        assert_eq!(id, "sola");
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0);
        next(&mut b.pc_rx, |e| matches!(e, Event::MigrateItemSent { .. })).await;
        b.end();
    }

    /// Sin puerta, con la puerta de otro traspaso o ya cerrada no entra nada, y
    /// el que recibe ni se entera.
    #[tokio::test]
    async fn sin_la_puerta_abierta_no_entra_nada() {
        let mut b = bench("closed").await;
        let (mac, pc) = (b.mac.id(), b.pc.id());
        let files = b.meeting("uno", 1);
        for step in 0..3 {
            match step {
                0 => {}
                1 => b.mac.migrate_accept(pc, SESSION + 1, Some(b.staging.clone())),
                _ => {
                    b.mac.migrate_accept(pc, SESSION, Some(b.staging.clone()));
                    b.mac.migrate_accept(pc, SESSION, None);
                }
            }
            b.pc.migrate_files(mac, SESSION, "uno".into(), files.clone());
            let (id, outgoing, reason) = failed(&mut b.pc_rx).await;
            assert_eq!((id.as_str(), outgoing), ("uno", true));
            assert!(reason.contains("no está recibiendo"), "{reason}");
        }
        let seen = drain(&mut b.mac_rx).await;
        assert!(!seen.iter().any(|e| is_files_event(e) || format!("{e:?}").starts_with("Migrate")), "{seen:?}");
        assert_eq!(b.staged(), 0);

        // Un envío a mano con una ruta que se sale: la puerta abierta no basta.
        b.mac.migrate_accept(pc, SESSION, Some(b.staging.clone()));
        let conn = lock(&b.pc.shared.links).get(&mac).unwrap().conn.clone();
        let (mut send, mut recv) = conn.open_bi().await.unwrap();
        let offer = files::Offer {
            purpose: Purpose::Migration,
            entries: vec![files::Entry { path: "../fuera.txt".into(), dir: false, size: 1 }],
            id: 5,
            clip_seq: None,
            migrate: Some(MigrateRef { session: SESSION, item: "../../x".into() }),
        };
        write_frame(&mut send, &offer).await.unwrap();
        let (_, outgoing, reason) = failed(&mut b.mac_rx).await;
        assert!(!outgoing && reason.contains("ruta inválida"), "{reason}");
        let _ = read_frame::<_, XferMsg>(&mut recv).await;
        b.until_staging_is_empty().await;
        assert!(!b.base.join("fuera.txt").exists());
        b.end();
    }

    /// Si el enlace se corta a mitad, sigue donde iba: una sola carpeta.
    #[tokio::test]
    async fn el_traspaso_reanuda_tras_cortarse_el_enlace() {
        let mut b = bench("resume").await;
        b.mac.migrate_accept(b.pc.id(), SESSION, Some(b.staging.clone()));
        let files = b.meeting("uno", 128);
        b.pc.migrate_files(b.mac.id(), SESSION, "uno".into(), files.clone());
        next(&mut b.mac_rx, |e| matches!(e, Event::MigrateProgress { have, total, .. } if *have > 0 && have < total)).await;
        lock(&b.mac.shared.links).get(&b.pc.id()).unwrap().conn.close(0u32.into(), b"corte de prueba");
        next(&mut b.mac_rx, |e| matches!(e, Event::Disconnected { .. })).await;
        let (_, dir) = received(&mut b.mac_rx).await;
        assert!(archivos_iguales(&dir.join("mic.wav"), &files[0]));
        assert_eq!(b.staged(), 1, "no parte de nuevo en otra carpeta");
        next(&mut b.pc_rx, |e| matches!(e, Event::MigrateItemSent { .. })).await;
        b.end();
    }

    /// Cancelar, desde cualquiera de los dos, corta lo que va en vuelo y lo
    /// que espera en la fila, y no queda nada a medias.
    async fn cancel_from(receiver: bool) {
        let mut b = bench(if receiver { "cancel-receiver" } else { "cancel-sender" }).await;
        let (mac, pc) = (b.mac.id(), b.pc.id());
        b.mac.migrate_accept(pc, SESSION, Some(b.staging.clone()));
        let (uno, dos) = (b.meeting("uno", 128), b.meeting("dos", 1));
        b.pc.migrate_files(mac, SESSION, "uno".into(), uno);
        b.pc.migrate_files(mac, SESSION, "dos".into(), dos.clone());
        next(&mut b.mac_rx, |e| matches!(e, Event::MigrateProgress { have, total, .. } if *have > 0 && have < total)).await;

        let cancel = MigrateMsg::Cancel { session: SESSION };
        let other = if receiver {
            assert!(b.mac.migrate_send(&pc, cancel.clone()));
            &mut b.pc_rx
        } else {
            assert!(b.pc.migrate_send(&mac, cancel.clone()));
            &mut b.mac_rx
        };
        next(other, |e| matches!(e, Event::Migrate { msg, .. } if *msg == cancel)).await;
        b.until_staging_is_empty().await;
        let mac_saw = drain(&mut b.mac_rx).await;
        assert!(!mac_saw.iter().any(|e| matches!(e, Event::MigrateItemReceived { .. }) || is_files_event(e)), "{mac_saw:?}");
        let pc_saw = drain(&mut b.pc_rx).await;
        assert!(!pc_saw.iter().any(|e| matches!(e, Event::MigrateItemSent { .. }) || is_files_event(e)), "{pc_saw:?}");
        assert!(lock(&b.pc.shared.xfers).is_empty() && lock(&b.mac.shared.xfers).is_empty());
        assert!(lock(&b.mac.shared.migrate).doors.is_empty());

        // Lo que la app alcance a pedir después ya no sale.
        b.pc.migrate_files(mac, SESSION, "dos".into(), dos);
        let (_, _, reason) = failed(&mut b.pc_rx).await;
        assert!(reason.contains("canceló"), "{reason}");
        assert_eq!(b.staged(), 0);
        b.end();
    }

    #[tokio::test]
    async fn cancelar_desde_el_que_manda() {
        cancel_from(false).await;
    }

    #[tokio::test]
    async fn cancelar_desde_el_que_recibe() {
        cancel_from(true).await;
    }

    /// Si el enlace se da por perdido, la fila entera falla de una vez, sin
    /// esperar un plazo por reunión.
    #[tokio::test]
    async fn sin_enlace_falla_toda_la_fila() {
        let mut b = bench("lost").await;
        let mac = b.mac.id();
        b.mac.migrate_accept(b.pc.id(), SESSION, Some(b.staging.clone()));
        let (uno, dos) = (b.meeting("uno", 128), b.meeting("dos", 1));
        b.pc.migrate_files(mac, SESSION, "uno".into(), uno);
        b.pc.migrate_files(mac, SESSION, "dos".into(), dos);
        next(&mut b.mac_rx, |e| matches!(e, Event::MigrateProgress { have, total, .. } if *have > 0 && have < total)).await;
        // El Mac se apaga y ya no es un equipo vinculado del PC: no hay a quién esperar.
        b.pc.shared.node.forget(&mac).unwrap();
        b.mac.node().endpoint.close().await;
        for id in ["uno", "dos"] {
            let (item, outgoing, reason) = failed(&mut b.pc_rx).await;
            assert_eq!((item.as_str(), outgoing), (id, true), "{reason}");
        }
        b.end();
    }

    /// Lo que quedó a medias en el que recibe vence solo, con su aviso, y se
    /// borra entero.
    #[tokio::test]
    async fn lo_que_quedo_a_medias_vence_y_se_borra() {
        let mut b = bench("expire").await;
        b.mac.migrate_accept(b.pc.id(), SESSION, Some(b.staging.clone()));
        b.pc.migrate_files(b.mac.id(), SESSION, "uno".into(), b.meeting("uno", 128));
        next(&mut b.mac_rx, |e| matches!(e, Event::MigrateProgress { have, total, .. } if *have > 0 && have < total)).await;
        // El PC desaparece: nadie va a reanudar.
        b.pc.node().endpoint.close().await;
        for _ in 0..500 {
            if !lock(&b.mac.shared.incoming_partial).is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(b.staged(), 1, "hay un parcial guardado");
        lock(&b.mac.shared.incoming_partial).values_mut().for_each(|p| p.expires = Instant::now());
        let (item, outgoing, reason) = failed(&mut b.mac_rx).await;
        assert_eq!((item.as_str(), outgoing), ("uno", false));
        assert!(reason.contains("plazo"), "{reason}");
        b.until_staging_is_empty().await;
        b.end();
    }

    /// Olvidar un equipo o detener el servicio cierra la puerta.
    #[tokio::test]
    async fn olvidar_y_detener_cierran_la_puerta() {
        let b = bench("forget").await;
        let pc = b.pc.id();
        b.mac.migrate_accept(pc, SESSION, Some(b.staging.clone()));
        b.mac.forget(&pc).unwrap();
        assert!(lock(&b.mac.shared.migrate).doors.is_empty());
        b.pc.migrate_accept(b.mac.id(), SESSION, Some(b.staging.clone()));
        b.pc.stop();
        assert!(lock(&b.pc.shared.migrate).doors.is_empty());
        b.end();
    }

    /// A un equipo que no anuncia la capacidad (una versión anterior) no se le
    /// manda nada del traspaso.
    #[tokio::test]
    async fn a_un_equipo_sin_la_capacidad_no_se_le_manda_nada() {
        let base = std::env::temp_dir().join(format!("atic-kvm-migrate-old-{}", std::process::id()));
        let (pc, _pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        let mut old = hello(&pc.shared, mac.id());
        let Msg::Hello { caps, .. } = &mut old else { unreachable!() };
        caps.retain(|c| c != CAP_MIGRATE);
        let mut session = pc.node().connect(mac.id(), old).await.unwrap();
        next(&mut mac_rx, |e| matches!(e, Event::Connected { .. })).await;

        assert!(!mac.migrate_capable(&pc.id()));
        assert!(!mac.migrate_send(&pc.id(), MigrateMsg::Offer { session: SESSION, items: Vec::new() }));
        mac.migrate_files(pc.id(), SESSION, "uno".into(), Vec::new());
        let (_, outgoing, reason) = failed(&mut mac_rx).await;
        assert!(outgoing && reason.contains("actualiza"), "{reason}");
        // Nada del traspaso cruzó: ni mensajes ni corrientes.
        let quiet = tokio::time::timeout(Duration::from_millis(500), async {
            loop {
                tokio::select! {
                    got = read_msg(&mut session.recv) => match got {
                        Ok(Some(Incoming::Msg(Msg::Migrate { .. }))) | Ok(Some(Incoming::Unknown)) => return false,
                        Ok(Some(_)) => {}
                        _ => return true,
                    },
                    _ = session.conn.accept_bi() => return false,
                    _ = session.conn.accept_uni() => return false,
                }
            }
        })
        .await;
        assert!(quiet.unwrap_or(true));
        session.conn.close(0u32.into(), b"");
        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Una oferta que no cabe en un frame o que pasa de los topes no sale, y la
    /// sesión sigue arriba.
    #[tokio::test]
    async fn una_oferta_que_no_cabe_no_corta_la_sesion() {
        let mut b = bench("huge").await;
        let mac = b.mac.id();
        let mut huge = item("uno");
        huge.recording.title = "x".repeat(33 * 1024 * 1024);
        assert!(!b.pc.migrate_send(&mac, MigrateMsg::Offer { session: SESSION, items: vec![huge] }));
        let many = vec![item("a"); crate::proto::MAX_MIGRATE_ITEMS + 1];
        assert!(!b.pc.migrate_send(&mac, MigrateMsg::Offer { session: SESSION, items: many }));
        // Miles de reuniones sí caben.
        let thousands = vec![item("a"); 5_000];
        assert!(b.pc.migrate_send(&mac, MigrateMsg::Offer { session: SESSION, items: thousands }));
        let Event::Migrate { msg: MigrateMsg::Offer { items, .. }, .. } = next(&mut b.mac_rx, |e| matches!(e, Event::Migrate { .. })).await else { unreachable!() };
        assert_eq!(items.len(), 5_000);
        assert!(b.pc.migrate_capable(&mac));
        b.end();
    }
}
