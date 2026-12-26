//! Escritorio y celular de verdad, en el mismo proceso, hablando por iroh.

use std::time::Duration;

use atic_sync::{
    desktop::{Desktop, DesktopConfig, DesktopEvent},
    generate_secret_key,
    phone::{LinkStatus, Phone, PhoneConfig, PhoneEvent, Target},
    AgentCard, AgentStatus, Decision, PermissionAsk,
};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

fn card(id: &str, ask: Option<&str>) -> AgentCard {
    AgentCard {
        id: id.into(),
        backend_id: "claude-code".into(),
        backend_name: "Claude Code".into(),
        project: "atic".into(),
        status: if ask.is_some() { AgentStatus::Waiting } else { AgentStatus::Working },
        activity: None,
        preview: None,
        permission: ask.map(|p| PermissionAsk {
            id: p.into(),
            title: "Ejecutar comando".into(),
            detail: Some("cargo test".into()),
            can_allow_always: true,
            questions: Vec::new(),
        }),
        title: None,
        unread: false,
        model: None,
        updated_ms: None,
        chat: false,
        subagent: false,
        parent: None,
        role: None,
        permission_mode: None,
        effort: None,
        chat_key: None,
        project_id: None,
    }
}

async fn next<T: std::fmt::Debug>(rx: &mut UnboundedReceiver<T>, what: &str, pick: impl Fn(&T) -> bool) -> T {
    let found = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let event = rx.recv().await.expect("el canal se cerró");
            if pick(&event) {
                return event;
            }
        }
    })
    .await;
    found.unwrap_or_else(|_| panic!("no llegó: {what}"))
}

/// Cada PC y cada celular de prueba abren decenas de sockets y archivos, y las
/// pruebas corren juntas: con el límite de 256 que macOS le da a lo que lanza una
/// app, la suite se queda sin descriptores y falla donde le toque (un archivo que
/// no se puede abrir corta el envío). Se sube el límite blando de este proceso.
fn raise_fd_limit() {
    #[cfg(unix)]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            // SAFETY: `limit` es del tamaño que estas llamadas llenan y leen.
            unsafe {
                let mut limit = std::mem::zeroed::<libc::rlimit>();
                if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 {
                    limit.rlim_cur = limit.rlim_cur.max(4096).min(limit.rlim_max);
                    libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
                }
            }
        });
    }
}

async fn desktop(trusted: Vec<String>, key: [u8; 32]) -> (Desktop, UnboundedReceiver<DesktopEvent>) {
    raise_fd_limit();
    Desktop::start(DesktopConfig { secret_key: key, name: "PC de prueba".into(), trusted, features: vec![], inbox: None })
        .await
        .unwrap()
}

/// Acepta en el PC el próximo pedido de pareo.
async fn approve(desktop: &Desktop, events: &mut UnboundedReceiver<DesktopEvent>) -> String {
    let DesktopEvent::PairRequested { device_id, .. } =
        next(events, "pedido de pareo", |e| matches!(e, DesktopEvent::PairRequested { .. })).await
    else {
        unreachable!()
    };
    assert!(desktop.approve_pairing(&device_id, true));
    device_id
}

/// Un celular pareado y conectado, con sus eventos.
async fn paired_pair() -> (Desktop, UnboundedReceiver<DesktopEvent>, Phone, UnboundedReceiver<PhoneEvent>, String) {
    let (desktop, mut desk_events) = desktop(vec![], generate_secret_key()).await;
    let ticket = desktop.pairing_ticket().await;
    let phone = phone(generate_secret_key()).await;
    let (tx, mut events) = unbounded_channel();
    phone.connect(Target::from_ticket(&ticket).unwrap(), tx);
    let device_id = approve(&desktop, &mut desk_events).await;
    next(&mut events, "conectado", |e| matches!(e, PhoneEvent::Status(LinkStatus::Connected { .. }))).await;
    next(&mut desk_events, "conectado en el PC", |e| matches!(e, DesktopEvent::Connected { .. })).await;
    (desktop, desk_events, phone, events, device_id)
}

async fn phone(key: [u8; 32]) -> Phone {
    Phone::start(PhoneConfig { secret_key: key, device_name: "Celular".into(), inbox: Some(temp_dir("celular")), install_id: None })
        .await
        .unwrap()
}

fn temp_dir(what: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("atic-link-{what}-{}", generate_secret_key()[0..6].iter().map(|b| format!("{b:02x}")).collect::<String>()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test(flavor = "multi_thread")]
async fn parea_recibe_agentes_y_contesta_un_permiso() {
    let (desktop, mut desk_events) = desktop(vec![], generate_secret_key()).await;
    desktop.publish(vec![card("a", Some("p1"))]);
    let ticket = desktop.pairing_ticket().await;

    let phone = phone(generate_secret_key()).await;
    let (tx, mut events) = unbounded_channel();
    phone.connect(Target::from_ticket(&ticket).unwrap(), tx);

    next(&mut events, "espera aprobación", |e| matches!(e, PhoneEvent::Status(LinkStatus::AwaitingApproval))).await;
    approve(&desktop, &mut desk_events).await;
    let PhoneEvent::Paired(paired) = next(&mut events, "pareo", |e| matches!(e, PhoneEvent::Paired(_))).await else {
        unreachable!()
    };
    assert_eq!(paired.name, "PC de prueba");
    next(&mut events, "conectado", |e| matches!(e, PhoneEvent::Status(LinkStatus::Connected { .. }))).await;
    let PhoneEvent::Agents(agents) = next(&mut events, "agentes", |e| matches!(e, PhoneEvent::Agents(_))).await else {
        unreachable!()
    };
    assert_eq!(agents, vec![card("a", Some("p1"))]);
    next(&mut desk_events, "pareo en el PC", |e| matches!(e, DesktopEvent::Paired { .. })).await;

    assert!(phone.decide(&desktop.id(), "a".into(), "p1".into(), Decision::Allow));
    let decided = next(&mut desk_events, "decisión", |e| matches!(e, DesktopEvent::Decide { .. })).await;
    let DesktopEvent::Decide { agent_id, permission_id, decision, .. } = decided else { unreachable!() };
    assert_eq!((agent_id.as_str(), permission_id.as_str(), decision), ("a", "p1", Decision::Allow));

    assert!(phone.answer(&desktop.id(), "a".into(), "p1".into(), vec!["SQLite".into(), String::new()]));
    let answered = next(&mut desk_events, "respuestas", |e| matches!(e, DesktopEvent::Answer { .. })).await;
    let DesktopEvent::Answer { permission_id, answers, .. } = answered else { unreachable!() };
    assert_eq!((permission_id.as_str(), answers), ("p1", vec!["SQLite".to_string(), String::new()]));

    desktop.publish(vec![card("a", None)]);
    let PhoneEvent::Agents(agents) = next(&mut events, "foto nueva", |e| matches!(e, PhoneEvent::Agents(_))).await else {
        unreachable!()
    };
    assert_eq!(agents[0].permission, None);

    // El ticket ya se gastó: otro celular con el mismo QR queda afuera.
    let intruder = self::phone(generate_secret_key()).await;
    let (tx, mut intruder_events) = unbounded_channel();
    intruder.connect(Target::from_ticket(&ticket).unwrap(), tx);
    next(&mut intruder_events, "rechazo", |e| matches!(e, PhoneEvent::Rejected(_))).await;

    phone.shutdown().await;
    intruder.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn un_celular_pareado_vuelve_a_entrar_y_uno_desconocido_no() {
    let desk_key = generate_secret_key();
    let phone_key = generate_secret_key();

    // Primer arranque: parear y quedarse con lo que cada lado guardaría.
    let (first, mut first_events) = desktop(vec![], desk_key).await;
    let ticket = first.pairing_ticket().await;
    let p = phone(phone_key).await;
    let (tx, mut events) = unbounded_channel();
    p.connect(Target::from_ticket(&ticket).unwrap(), tx);
    approve(&first, &mut first_events).await;
    let PhoneEvent::Paired(saved) = next(&mut events, "pareo", |e| matches!(e, PhoneEvent::Paired(_))).await else {
        unreachable!()
    };
    let DesktopEvent::Paired { device_id, .. } =
        next(&mut first_events, "pareo en el PC", |e| matches!(e, DesktopEvent::Paired { .. })).await
    else {
        unreachable!()
    };
    p.shutdown().await;
    first.shutdown().await;

    // Segundo arranque del PC con la misma clave y la lista guardada.
    let (second, _events) = desktop(vec![device_id], desk_key).await;
    let _ = second.pairing_ticket().await; // solo para esperar a que esté en línea
    let p = phone(phone_key).await;
    let (tx, mut events) = unbounded_channel();
    p.connect(Target::Known(atic_sync::phone::PairedDesktop::from_json(&saved.to_json()).unwrap()), tx);
    next(&mut events, "reconexión", |e| matches!(e, PhoneEvent::Status(LinkStatus::Connected { .. }))).await;

    let stranger = phone(generate_secret_key()).await;
    let (tx, mut stranger_events) = unbounded_channel();
    stranger.connect(Target::Known(saved), tx);
    next(&mut stranger_events, "rechazo", |e| matches!(e, PhoneEvent::Rejected(_))).await;

    p.shutdown().await;
    stranger.shutdown().await;
    second.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn si_el_pc_no_acepta_el_celular_queda_afuera() {
    let (desktop, mut desk_events) = desktop(vec![], generate_secret_key()).await;
    let ticket = desktop.pairing_ticket().await;
    let p = phone(generate_secret_key()).await;
    let (tx, mut events) = unbounded_channel();
    p.connect(Target::from_ticket(&ticket).unwrap(), tx);
    let DesktopEvent::PairRequested { device_id, .. } =
        next(&mut desk_events, "pedido", |e| matches!(e, DesktopEvent::PairRequested { .. })).await
    else {
        unreachable!()
    };
    assert!(desktop.approve_pairing(&device_id, false));
    next(&mut events, "rechazo", |e| matches!(e, PhoneEvent::Rejected(_))).await;
    // El token se gastó en el intento: no queda ventana abierta para otro.
    assert!(!desktop.approve_pairing(&device_id, true));
    p.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn revocar_corta_la_sesion_abierta() {
    let (desktop, mut desk_events, phone, mut events, device_id) = paired_pair().await;
    desktop.revoke(&device_id).unwrap();
    // Quien hospeda se entera: si no, lo seguiría viendo conectado.
    next(&mut desk_events, "desconectado al revocar", |e| matches!(e, DesktopEvent::Disconnected { device_id: d } if *d == device_id)).await;
    // Se corta y, al reintentar, el PC ya no lo reconoce.
    next(&mut events, "rechazo tras revocar", |e| matches!(e, PhoneEvent::Rejected(_))).await;
    assert!(!phone.decide(&desktop.id(), "a".into(), "p".into(), Decision::Allow));
    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn el_portapapeles_viaja_en_los_dos_sentidos() {
    let (desktop, mut desk_events, phone, mut events, _) = paired_pair().await;

    assert!(desktop.send_clip("copiado en el PC".into(), 1));
    let PhoneEvent::Clip(item) = next(&mut events, "clip del PC", |e| matches!(e, PhoneEvent::Clip(_))).await else {
        unreachable!()
    };
    assert_eq!(item.text, "copiado en el PC");
    assert_eq!(item.source_name, "PC de prueba");

    assert!(phone.send_clip("copiado en el celular".into(), 2));
    let DesktopEvent::Clip { item, .. } =
        next(&mut desk_events, "clip del celular", |e| matches!(e, DesktopEvent::Clip { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(item.text, "copiado en el celular");
    assert_eq!(item.source_name, "Celular");

    // Lo que mandó el celular no le vuelve como eco.
    let echo = tokio::time::timeout(Duration::from_millis(500), async {
        loop {
            if let Some(PhoneEvent::Clip(_)) = events.recv().await {
                return;
            }
        }
    })
    .await;
    assert!(echo.is_err(), "el celular recibió su propio texto de vuelta");

    // Demasiado largo: ni sale.
    assert!(!desktop.send_clip("x".repeat(atic_sync::MAX_CLIP_BYTES + 1), 3));

    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn el_estado_del_pc_llega_y_los_comandos_vuelven() {
    use atic_sync::{MediaState, PcCommand, PcState, RecordingState};
    let (desktop, mut desk_events, phone, mut events, _) = paired_pair().await;

    let state = PcState {
        media: Some(MediaState {
            title: "Tema".into(),
            artist: "Artista".into(),
            app: "Spotify".into(),
            playing: true,
            can_toggle: true,
            can_next: true,
            can_prev: false,
        }),
        recording: Some(RecordingState { started_at_ms: 42 }),
    };
    desktop.publish_pc(state.clone());
    let got = next(&mut events, "estado del PC", |e| matches!(e, PhoneEvent::Pc(p) if p.media.is_some())).await;
    assert_eq!(got, PhoneEvent::Pc(state));

    assert!(phone.command(&desktop.id(), PcCommand::StopRecording));
    let DesktopEvent::Command { command, .. } =
        next(&mut desk_events, "comando", |e| matches!(e, DesktopEvent::Command { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(command, PcCommand::StopRecording);

    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn el_historial_llega_entero_y_sin_textos_gigantes() {
    use atic_sync::ClipItem;
    let (desktop, _desk_events, phone, mut events, _) = paired_pair().await;
    let item = |id: &str, text: String| ClipItem {
        id: id.into(),
        text,
        source_name: "PC".into(),
        copied_at_ms: 1,
        pinned: id == "a",
        kind: Default::default(),
        thumb: None,
        width: 0,
        height: 0,
    };
    desktop.publish_clip_history(vec![
        item("a", "fijado".into()),
        item("b", "x".repeat(atic_sync::MAX_HISTORY_ITEM_BYTES + 1)),
        item("c", "reciente".into()),
    ]);
    let PhoneEvent::ClipHistory(items) =
        next(&mut events, "historial", |e| matches!(e, PhoneEvent::ClipHistory(i) if !i.is_empty())).await
    else {
        unreachable!()
    };
    let ids: Vec<_> = items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, ["a", "c"]);
    assert!(items[0].pinned);
    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn las_imagenes_van_como_miniatura_y_se_piden_enteras() {
    use atic_sync::{ClipItem, ClipKind};
    let (desktop, mut desk_events, phone, mut events, device_id) = paired_pair().await;
    desktop.publish_clip_history(vec![ClipItem {
        id: "img".into(),
        text: String::new(),
        source_name: String::new(),
        copied_at_ms: 1,
        pinned: false,
        kind: ClipKind::Image,
        thumb: Some(vec![0xFF, 0xD8, 0xFF]),
        width: 1920,
        height: 1080,
    }]);
    let PhoneEvent::ClipHistory(items) =
        next(&mut events, "historial", |e| matches!(e, PhoneEvent::ClipHistory(i) if !i.is_empty())).await
    else {
        unreachable!()
    };
    assert_eq!(items[0].thumb.as_deref(), Some(&[0xFF, 0xD8, 0xFF][..]));
    assert_eq!((items[0].width, items[0].height), (1920, 1080));

    assert!(phone.fetch_image(&desktop.id(), "img".into()));
    let DesktopEvent::FetchImage { id, .. } =
        next(&mut desk_events, "pedido de imagen", |e| matches!(e, DesktopEvent::FetchImage { .. })).await
    else {
        unreachable!()
    };
    assert!(desktop.send_image(&device_id, id, "image/png".into(), Some(vec![1, 2, 3])));
    let got = next(&mut events, "imagen", |e| matches!(e, PhoneEvent::Image { .. })).await;
    assert_eq!(got, PhoneEvent::Image { id: "img".into(), mime: "image/png".into(), data: Some(vec![1, 2, 3]) });

    // Y al revés: una imagen del celular al PC.
    assert!(phone.send_image("image/jpeg".into(), vec![9, 9]));
    let DesktopEvent::Image { mime, data, .. } =
        next(&mut desk_events, "imagen del celular", |e| matches!(e, DesktopEvent::Image { .. })).await
    else {
        unreachable!()
    };
    assert_eq!((mime.as_str(), data), ("image/jpeg", vec![9, 9]));

    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn la_musica_del_celular_llega_al_pc_y_se_controla_desde_ahi() {
    use atic_sync::{MediaState, PcCommand};
    let (desktop, mut desk_events, phone, mut events, device_id) = paired_pair().await;
    let song = MediaState {
        title: "Perreala".into(),
        artist: "Nobdy".into(),
        app: "YouTube Music".into(),
        playing: true,
        can_toggle: true,
        can_next: true,
        can_prev: true,
    };
    assert!(phone.publish_media(Some(song.clone()), Some(vec![0xFF, 0xD8])));
    let DesktopEvent::PhoneMedia { media, art, .. } =
        next(&mut desk_events, "música del celular", |e| matches!(e, DesktopEvent::PhoneMedia { .. })).await
    else {
        unreachable!()
    };
    assert_eq!((media, art), (Some(song), Some(vec![0xFF, 0xD8])));

    assert!(desktop.phone_media_command(&device_id, PcCommand::MediaNext));
    let got = next(&mut events, "comando de medios", |e| matches!(e, PhoneEvent::MediaCommand(_))).await;
    assert_eq!(got, PhoneEvent::MediaCommand(PcCommand::MediaNext));

    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn el_celular_suma_su_historial_y_los_borrados_viajan_en_los_dos_sentidos() {
    use atic_sync::{ClipItem, ClipKind};
    let (desktop, mut desk_events, phone, mut events, device_id) = paired_pair().await;
    let item = |id: &str, kind: ClipKind| ClipItem {
        id: id.into(),
        text: if kind == ClipKind::Text { "del otro PC".into() } else { String::new() },
        source_name: String::new(),
        copied_at_ms: 1,
        pinned: false,
        kind,
        thumb: None,
        width: 0,
        height: 0,
    };

    assert!(phone.sync_clips(&desktop.id(), vec![item("t1", ClipKind::Text), item("i1", ClipKind::Image)], vec!["viejo".into()]));
    let DesktopEvent::ClipSync { items, deleted, .. } =
        next(&mut desk_events, "historial del celular", |e| matches!(e, DesktopEvent::ClipSync { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(items.len(), 2);
    assert_eq!(deleted, vec!["viejo".to_string()]);

    // El PC pide la imagen que le falta y el celular se la manda.
    assert!(desktop.request_clip_images(&device_id, vec!["i1".into()]));
    let got = next(&mut events, "pedido", |e| matches!(e, PhoneEvent::ClipNeed(_))).await;
    assert_eq!(got, PhoneEvent::ClipNeed(vec!["i1".into()]));
    assert!(phone.send_clip_image(&desktop.id(), "i1".into(), "image/png".into(), vec![7]));
    let DesktopEvent::ClipImage { id, data, .. } =
        next(&mut desk_events, "imagen", |e| matches!(e, DesktopEvent::ClipImage { .. })).await
    else {
        unreachable!()
    };
    assert_eq!((id.as_str(), data), ("i1", vec![7]));

    // Borrar en el PC llega al celular, y al revés.
    assert!(desktop.clips_deleted(vec!["t1".into()]));
    let got = next(&mut events, "borrado en el PC", |e| matches!(e, PhoneEvent::ClipDeleted(_))).await;
    assert_eq!(got, PhoneEvent::ClipDeleted(vec!["t1".into()]));
    assert!(phone.delete_clips(vec!["i1".into()]));
    let DesktopEvent::ClipDelete { ids, .. } =
        next(&mut desk_events, "borrado en el celular", |e| matches!(e, DesktopEvent::ClipDelete { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(ids, vec!["i1".to_string()]);

    phone.shutdown().await;
    desktop.shutdown().await;
}

/// Regresión: una imagen grande llegando mientras el PC publica cosas seguido.
/// La lectura no puede cancelarse a medias (se perdían bytes y el siguiente
/// largo salía de adentro de la imagen: «mensaje de N bytes supera el tope»).
#[tokio::test(flavor = "multi_thread")]
async fn un_mensaje_grande_no_se_corta_aunque_lleguen_otros_eventos() {
    use atic_sync::{PcState, RecordingState};
    let (desktop, mut desk_events, phone, _events, _) = paired_pair().await;
    let desktop = std::sync::Arc::new(desktop);
    let noisy = desktop.clone();
    let noise = tokio::spawn(async move {
        for i in 0..3_000i64 {
            noisy.publish_pc(PcState { media: None, recording: Some(RecordingState { started_at_ms: i }) });
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    });
    let big = vec![42u8; 4 << 20];
    assert!(phone.send_clip_image(&desktop.id(), "grande".into(), "image/png".into(), big.clone()));
    let DesktopEvent::ClipImage { data, .. } =
        next(&mut desk_events, "imagen grande entera", |e| matches!(e, DesktopEvent::ClipImage { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(data.len(), big.len());
    noise.abort();
    phone.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn un_celular_habla_con_dos_pcs_a_la_vez() {
    let phone = phone(generate_secret_key()).await;
    let (a, mut a_events) = desktop(vec![], generate_secret_key()).await;
    let (b, mut b_events) = desktop(vec![], generate_secret_key()).await;

    // Cada PC con su canal de eventos: quien hospeda sabe de cuál viene cada cosa.
    let (tx_a, mut from_a) = unbounded_channel();
    let id_a = phone.connect(Target::from_ticket(&a.pairing_ticket().await).unwrap(), tx_a);
    assert_eq!(id_a, a.id());
    approve(&a, &mut a_events).await;
    next(&mut from_a, "conectado a A", |e| matches!(e, PhoneEvent::Status(LinkStatus::Connected { .. }))).await;

    let (tx_b, mut from_b) = unbounded_channel();
    let id_b = phone.connect(Target::from_ticket(&b.pairing_ticket().await).unwrap(), tx_b);
    approve(&b, &mut b_events).await;
    next(&mut from_b, "conectado a B", |e| matches!(e, PhoneEvent::Status(LinkStatus::Connected { .. }))).await;

    // Conectar a B no cortó a A.
    let mut connected = phone.connected();
    connected.sort();
    let mut both = vec![id_a.clone(), id_b.clone()];
    both.sort();
    assert_eq!(connected, both);

    a.publish(vec![card("de-a", Some("pa"))]);
    b.publish(vec![card("de-b", None)]);
    next(&mut from_a, "agentes de A", |e| matches!(e, PhoneEvent::Agents(v) if v.first().is_some_and(|c| c.id == "de-a"))).await;
    next(&mut from_b, "agentes de B", |e| matches!(e, PhoneEvent::Agents(v) if v.first().is_some_and(|c| c.id == "de-b"))).await;

    // La decisión va solo al PC del agente.
    assert!(phone.decide(&id_a, "de-a".into(), "pa".into(), Decision::Allow));
    next(&mut a_events, "decisión en A", |e| matches!(e, DesktopEvent::Decide { agent_id, .. } if agent_id == "de-a")).await;

    // Un borrado sale a los dos.
    assert!(phone.delete_clips(vec!["x".into()]));
    next(&mut a_events, "borrado en A", |e| matches!(e, DesktopEvent::ClipDelete { .. })).await;
    next(&mut b_events, "borrado en B", |e| matches!(e, DesktopEvent::ClipDelete { .. })).await;

    // Avisar un cambio de red no corta lo que anda.
    phone.network_change();
    assert!(phone.command(&id_a, atic_sync::PcCommand::MediaToggle));

    // Soltar A deja a B.
    phone.disconnect(&id_a);
    assert_eq!(phone.connected(), vec![id_b.clone()]);
    assert!(!phone.decide(&id_a, "de-a".into(), "pa".into(), Decision::Deny));
    assert!(phone.command(&id_b, atic_sync::PcCommand::MediaToggle));

    phone.shutdown().await;
    a.shutdown().await;
    b.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_un_pc_viejo_no_le_llega_nada_nuevo() {
    // Un PC que no prendió nada es como el de antes: el celular no le manda lo que no conoce.
    let (desktop, _desk_events, phone, _events, device) = paired_pair().await;
    let id = desktop.id();
    // Ni el PC hace sonar un celular sin prender `find`.
    assert!(!desktop.ring_phone(&device, true));
    assert!(phone.features(&id).is_empty());
    assert!(!phone.prompt(&id, "a".into(), "hola".into()));
    assert!(!phone.watch(&id, Some("a".into())));
    assert!(!phone.command(&id, atic_sync::PcCommand::VolumeUp));
    assert!(!phone.command(&id, atic_sync::PcCommand::Sleep));
    assert!(!phone.input(&id, atic_sync::InputEvent::Move { dx: 1.0, dy: 1.0 }));
    assert_eq!(phone.publish_notice(notice("k")), 0);
    let file = temp_dir("viejo").join("nota.txt");
    std::fs::write(&file, b"hola").unwrap();
    assert!(phone.send_file(&id, &file, "nota.txt".into(), "text/plain".into(), atic_sync::FileKind::File, None).is_none());
    // Lo de siempre sigue andando.
    assert!(phone.command(&id, atic_sync::PcCommand::MediaToggle));
    phone.shutdown().await;
    desktop.shutdown().await;
}

fn notice(key: &str) -> atic_sync::PhoneNotice {
    atic_sync::PhoneNotice {
        key: key.into(),
        app: "com.whatsapp".into(),
        app_name: "WhatsApp".into(),
        title: "Mara".into(),
        text: "¿vienes?".into(),
        posted_at_ms: 1,
        can_reply: true,
        icon: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn con_las_funciones_nuevas_viaja_todo() {
    use atic_sync::{desktop::PhoneRequest, feature, CallAction, CallState, ComboKey, FileKind, InputEvent, KeyModifier, PcCommand, PcKey};

    let (desktop, mut desk_events) = desktop(vec![], generate_secret_key()).await;
    let inbox = temp_dir("pc");
    desktop.enable(feature::all(), Some(inbox.clone()));
    let phone = phone(generate_secret_key()).await;
    let (tx, mut events) = unbounded_channel();
    let id = phone.connect(Target::from_ticket(&desktop.pairing_ticket().await).unwrap(), tx);
    let device = approve(&desktop, &mut desk_events).await;
    let PhoneEvent::Status(LinkStatus::Connected { features, .. }) =
        next(&mut events, "conectado", |e| matches!(e, PhoneEvent::Status(LinkStatus::Connected { .. }))).await
    else {
        unreachable!()
    };
    assert!(features.iter().any(|f| f == feature::FILES));
    let DesktopEvent::Connected { features, .. } =
        next(&mut desk_events, "conectado en el PC", |e| matches!(e, DesktopEvent::Connected { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(features, feature::all().into_iter().filter(|f| f != feature::SCREEN_CONTROL).collect::<Vec<_>>());

    // Avisos: la notificación llega y la respuesta vuelve.
    assert_eq!(phone.publish_notice(notice("k1")), 1);
    next(&mut desk_events, "aviso", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::Notice(n), .. } if n.key == "k1")).await;
    assert!(desktop.notice_reply(&device, "k1".into(), "voy".into()));
    next(&mut events, "respuesta", |e| matches!(e, PhoneEvent::NoticeReply { text, .. } if text == "voy")).await;

    // Llamadas.
    let call = CallState { name: "Mamá".into(), incoming: true, since_ms: None, can_answer: true, can_hang_up: true };
    assert_eq!(phone.publish_call(Some(call)), 1);
    next(&mut desk_events, "llamada", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::Call(Some(_)), .. })).await;
    assert!(desktop.call_action(&device, CallAction::HangUp));
    next(&mut events, "colgar", |e| matches!(e, PhoneEvent::CallAction(CallAction::HangUp))).await;

    // Escribirle a un agente y mirarlo.
    assert!(phone.prompt(&id, "a".into(), "corre los tests".into()));
    next(&mut desk_events, "texto al agente", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::Prompt { text, .. }, .. } if text == "corre los tests")).await;
    assert!(phone.watch(&id, Some("a".into())));
    next(&mut desk_events, "mirar", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::Watch { agent_id: Some(_) }, .. })).await;
    assert!(desktop.agent_output(&device, "a".into(), vec!["ok".into()], true));
    next(&mut events, "salida", |e| matches!(e, PhoneEvent::AgentOutput { reset: true, .. })).await;

    // Controles.
    assert!(phone.command(&id, PcCommand::VolumeUp));
    next(&mut desk_events, "volumen", |e| matches!(e, DesktopEvent::Command { command: PcCommand::VolumeUp, .. })).await;

    // Panel táctil, teclado y suspender.
    assert!(phone.input(&id, InputEvent::Move { dx: 3.5, dy: -2.0 }));
    next(&mut desk_events, "mover", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::Input(InputEvent::Move { dx, .. }), .. } if *dx == 3.5)).await;
    assert!(phone.input(&id, InputEvent::Text { text: "hola ñandú".into() }));
    next(&mut desk_events, "texto", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::Input(InputEvent::Text { text }), .. } if text == "hola ñandú")).await;
    assert!(!phone.input(&id, InputEvent::Text { text: "x".repeat(atic_sync::MAX_INPUT_TEXT + 1) }));
    assert!(phone.input(&id, InputEvent::Key { key: PcKey::BlackScreen }));
    next(&mut desk_events, "tecla", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::Input(InputEvent::Key { key: PcKey::BlackScreen }), .. })).await;
    // El atajo de copiar: los dos anuncian `key_combos` (va en `feature::all`).
    assert!(phone.input(&id, InputEvent::Combo { mods: vec![KeyModifier::Primary], key: ComboKey::Char { ch: "c".into() } }));
    next(&mut desk_events, "combo", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::Input(InputEvent::Combo { .. }), .. })).await;
    assert!(phone.command(&id, PcCommand::Sleep));
    next(&mut desk_events, "suspender", |e| matches!(e, DesktopEvent::Command { command: PcCommand::Sleep, .. })).await;

    // Buscar el celular.
    assert!(desktop.ring_phone(&device, true));
    next(&mut events, "sonar", |e| matches!(e, PhoneEvent::Ring(true))).await;

    // Pedirle el control: el celular lo sabe aunque no lo haya permitido todavía.
    assert!(desktop.phone_features(&device).iter().any(|f| f == feature::CONTROL_REQUEST));
    assert!(desktop.request_control(&device));
    next(&mut events, "pedido de control", |e| matches!(e, PhoneEvent::ControlRequested)).await;

    // Un archivo del celular al PC...
    let file = temp_dir("envio").join("foto.bin");
    let bytes: Vec<u8> = (0..1_500_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(&file, &bytes).unwrap();
    let sent = phone.send_file(&id, &file, "../foto.bin".into(), "application/octet-stream".into(), FileKind::File, None).unwrap();
    next(&mut events, "enviado", |e| matches!(e, PhoneEvent::FileSent { id } if *id == sent)).await;
    let DesktopEvent::Phone { request: PhoneRequest::File { path, header }, .. } =
        next(&mut desk_events, "archivo en el PC", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::File { .. }, .. })).await
    else {
        unreachable!()
    };
    // El nombre no sale de la carpeta de entrada.
    assert_eq!(path, inbox.join("foto.bin"));
    assert_eq!(header.size, bytes.len() as u64);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);

    // ...y uno del PC al celular, como reunión: nadie lo pidió, así que primero se ofrece.
    let (sent, _) = tokio::join!(desktop.send_file(&device, &file, "audio/wav".into(), FileKind::Meeting, Some("{}".into())), async {
        let PhoneEvent::FileOffered { header } = next(&mut events, "archivo ofrecido", |e| matches!(e, PhoneEvent::FileOffered { .. })).await else {
            unreachable!()
        };
        assert!(phone.answer_file(&id, &header.id, true));
    });
    sent.unwrap();
    let PhoneEvent::FileReceived { header, path } =
        next(&mut events, "archivo en el celular", |e| matches!(e, PhoneEvent::FileReceived { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(header.kind, FileKind::Meeting);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);

    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn los_combos_solo_van_a_quien_los_anuncia() {
    use atic_sync::{desktop::PhoneRequest, feature, ComboKey, InputEvent, KeyModifier};
    let (desktop, mut desk_events, phone, mut events, _) = paired_pair().await;
    desktop.enable(vec![feature::REMOTE.into()], None);
    next(&mut events, "remoto prendido", |e| matches!(e, PhoneEvent::Status(LinkStatus::Connected { features, .. }) if features.iter().any(|f| f == feature::REMOTE))).await;
    // Lo de siempre viaja; el combo, no: este PC no anuncia `key_combos`.
    let combo = InputEvent::Combo { mods: vec![KeyModifier::Primary], key: ComboKey::Char { ch: "c".into() } };
    assert!(!phone.input(&desktop.id(), combo.clone()));
    assert!(phone.input(&desktop.id(), InputEvent::Move { dx: 1.0, dy: 0.0 }));
    next(&mut desk_events, "mover", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::Input(InputEvent::Move { .. }), .. })).await;
    // Prendido en el PC, el combo viaja y se recibe igual.
    desktop.enable(vec![feature::REMOTE.into(), feature::KEY_COMBOS.into()], None);
    next(&mut events, "combos prendidos", |e| matches!(e, PhoneEvent::Status(LinkStatus::Connected { features, .. }) if features.iter().any(|f| f == feature::KEY_COMBOS))).await;
    assert!(phone.input(&desktop.id(), combo.clone()));
    next(&mut desk_events, "combo", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::Input(InputEvent::Combo { .. }), .. })).await;
    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn el_toque_solo_viaja_a_quien_anuncia_touch() {
    use atic_sync::{desktop::PhoneRequest, feature, InputEvent, TouchPhase};
    let (desktop, mut desk_events, phone, mut events, _) = paired_pair().await;
    desktop.enable(vec![feature::REMOTE.into(), feature::SCREEN_OUT.into()], None);
    next(&mut events, "remoto prendido", |e| matches!(e, PhoneEvent::Status(LinkStatus::Connected { features, .. }) if features.iter().any(|f| f == feature::SCREEN_OUT))).await;
    // Lo de siempre viaja; el toque real, no: este PC no anuncia `touch`.
    let touch = InputEvent::Touch { id: 1, phase: TouchPhase::Down, x: 0.25, y: 0.75, pressure: 0.6 };
    assert!(!phone.input(&desktop.id(), touch.clone()));
    assert!(phone.input(&desktop.id(), InputEvent::PointerTo { x: 0.25, y: 0.75 }));
    next(&mut desk_events, "puntero", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::Input(InputEvent::PointerTo { .. }), .. })).await;
    // Prendido en el PC, el toque viaja y se recibe igual.
    desktop.enable(vec![feature::REMOTE.into(), feature::SCREEN_OUT.into(), feature::TOUCH.into()], None);
    next(&mut events, "touch prendido", |e| matches!(e, PhoneEvent::Status(LinkStatus::Connected { features, .. }) if features.iter().any(|f| f == feature::TOUCH))).await;
    assert!(phone.input(&desktop.id(), touch.clone()));
    next(&mut desk_events, "toque", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::Input(InputEvent::Touch { id: 1, phase: TouchPhase::Down, .. }), .. })).await;
    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn el_puntero_aparte_llega_al_celular_que_lo_dibuja() {
    let (desktop, _desk_events, phone, mut events, device_id) = paired_pair().await;
    // Sin id válido o con un número que no es número no sale nada.
    assert!(!desktop.send_cursor("no-es-un-id", 0.5, 0.5, true));
    assert!(!desktop.send_cursor(&device_id, f32::NAN, 0.5, true));
    // El celular de prueba anuncia `screen_cursor` (va en `feature::all`): el primer
    // puntero sale en cuanto la sesión del PC quedó suscrita, y se recibe.
    for _ in 0..100 {
        if desktop.send_cursor(&device_id, 0.5, 0.25, true) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    next(&mut events, "puntero", |e| matches!(e, PhoneEvent::ScreenCursor { x, y, visible } if *x == 0.5 && *y == 0.25 && *visible)).await;
    // Recién salió uno: el siguiente se frena en este lado, salvo que cambie la visibilidad.
    assert!(!desktop.send_cursor(&device_id, 0.6, 0.25, true));
    assert!(desktop.send_cursor(&device_id, 0.6, 0.25, false));
    next(&mut events, "puntero escondido", |e| matches!(e, PhoneEvent::ScreenCursor { x, visible, .. } if *x == 0.6 && !*visible)).await;
    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn el_puntero_aparte_no_va_a_quien_no_lo_anuncia() {
    use atic_sync::proto::{read_frame, write_frame, ToDesktop, ToPhone, ALPN};
    use atic_sync::feature;
    // Un celular de antes, a mano: saluda sin `screen_cursor` y no dibuja nada aparte.
    let key = iroh::SecretKey::generate();
    let (desktop, mut desk_events) = desktop(vec![key.public().to_string()], generate_secret_key()).await;
    desktop.enable(feature::all(), Some(temp_dir("pc")));
    let ticket = atic_sync::ticket::PairingTicket::decode(&desktop.pairing_ticket().await).unwrap();
    let endpoint = iroh::Endpoint::builder(iroh::endpoint::presets::N0).secret_key(key).bind().await.unwrap();
    let conn = endpoint.connect(ticket.addr, ALPN).await.unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    write_frame(&mut send, &ToDesktop::Hello { device_name: "Celular viejo".into(), features: vec![feature::FILES.into()], install_id: None }).await.unwrap();
    let welcome: ToPhone = read_frame(&mut recv).await.unwrap().unwrap();
    assert!(matches!(welcome, ToPhone::Welcome { .. }));
    let DesktopEvent::Connected { device_id, .. } = next(&mut desk_events, "conectado en el PC", |e| matches!(e, DesktopEvent::Connected { .. })).await else {
        unreachable!()
    };
    // Los tres primeros de la sesión: agentes, estado y historial.
    for _ in 0..3 {
        let _: ToPhone = read_frame(&mut recv).await.unwrap().unwrap();
    }
    assert!(!desktop.send_cursor(&device_id, 0.5, 0.5, true));
    // Y no llega nada: el PC no se lo reenvía a quien no anunció la función.
    let nada = tokio::time::timeout(Duration::from_millis(500), read_frame::<_, ToPhone>(&mut recv)).await;
    assert!(nada.is_err(), "llegó algo que no debía: {nada:?}");
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn el_celular_pide_un_permiso_y_lo_ve_sin_reconectar() {
    use atic_sync::{desktop::PhoneRequest, feature};
    let (desktop, mut desk_events, phone, mut events, device_id) = paired_pair().await;
    // El PC todavía no recibe pedidos: el celular no manda nada.
    assert!(!phone.request_access(&desktop.id(), vec![feature::CONTROL.into()]));

    desktop.enable(vec![feature::ACCESS.into()], None);
    let has = |e: &PhoneEvent, f: &str| matches!(e, PhoneEvent::Status(LinkStatus::Connected { features, .. }) if features.iter().any(|x| x == f));
    next(&mut events, "funciones nuevas", |e| has(e, feature::ACCESS)).await;

    // Lo que no se puede pedir se queda en el celular.
    assert!(!phone.request_access(&desktop.id(), vec![feature::FILES.into()]));
    assert!(phone.request_access(&desktop.id(), vec![feature::CONTROL.into(), feature::REMOTE.into(), feature::CONTROL.into()]));
    let asked = next(&mut desk_events, "pedido", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::Access { .. }, .. })).await;
    let DesktopEvent::Phone { request: PhoneRequest::Access { features }, .. } = asked else { unreachable!() };
    assert_eq!(features, vec![feature::CONTROL.to_string(), feature::REMOTE.to_string()]);

    // Se acepta: primero las funciones, después la respuesta.
    desktop.enable(vec![feature::ACCESS.into(), feature::CONTROL.into(), feature::REMOTE.into()], None);
    assert!(desktop.answer_access(&device_id, features.clone(), true));
    next(&mut events, "control prendido", |e| has(e, feature::CONTROL)).await;
    assert!(phone.supports(&desktop.id(), feature::REMOTE));
    let answer = next(&mut events, "respuesta", |e| matches!(e, PhoneEvent::AccessAnswer { .. })).await;
    assert_eq!(answer, PhoneEvent::AccessAnswer { features, granted: true });
}

#[tokio::test(flavor = "multi_thread")]
async fn un_mensaje_con_imagenes_y_las_acciones_de_un_agente() {
    use atic_sync::{desktop::PhoneRequest, feature, AgentAction, PromptImage};
    let (desktop, mut desk_events, phone, mut events, _) = paired_pair().await;
    let jpeg = || PromptImage { mime: "image/jpeg".into(), data: vec![0xff, 0xd8, 1, 2] };
    // Sin `agents` en el PC no salen imágenes ni acciones.
    desktop.enable(vec![feature::ACCESS.into(), feature::PROMPT.into()], None);
    let has = |e: &PhoneEvent, f: &str| matches!(e, PhoneEvent::Status(LinkStatus::Connected { features, .. }) if features.iter().any(|x| x == f));
    next(&mut events, "prompt prendido", |e| has(e, feature::PROMPT)).await;
    assert!(!phone.prompt_with(&desktop.id(), "a".into(), "mira".into(), vec![jpeg()], vec![]));
    assert!(!phone.agent_action(&desktop.id(), "a".into(), AgentAction::Accept));

    desktop.enable(vec![feature::ACCESS.into(), feature::PROMPT.into(), feature::AGENTS.into()], None);
    next(&mut events, "agents prendido", |e| has(e, feature::AGENTS)).await;
    // Cinco imágenes no caben; una sí, aun sin texto.
    assert!(!phone.prompt_with(&desktop.id(), "a".into(), String::new(), vec![jpeg(); 5], vec![]));
    assert!(phone.prompt_with(&desktop.id(), "a".into(), String::new(), vec![jpeg()], vec!["clip-1".into()]));
    let got = next(&mut desk_events, "mensaje", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::Prompt { .. }, .. })).await;
    let DesktopEvent::Phone { request: PhoneRequest::Prompt { agent_id, images, clip_ids, .. }, .. } = got else { unreachable!() };
    assert_eq!((agent_id.as_str(), images, clip_ids), ("a", vec![jpeg()], vec!["clip-1".to_string()]));

    assert!(phone.agent_action(&desktop.id(), "a".into(), AgentAction::Stop));
    let got = next(&mut desk_events, "acción", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::AgentAction { .. }, .. })).await;
    assert!(matches!(got, DesktopEvent::Phone { request: PhoneRequest::AgentAction { action: AgentAction::Stop, .. }, .. }));
}

#[tokio::test(flavor = "multi_thread")]
async fn lo_que_se_mira_llega_por_partes_con_imagenes() {
    use atic_sync::{feature, AgentEntry, EntryImage, EntryKind};
    let (desktop, _desk_events, phone, mut events, device_id) = paired_pair().await;
    let entries = vec![
        AgentEntry {
            kind: EntryKind::User,
            text: "que ves aqui?".into(),
            images: vec![EntryImage { mime: "image/jpeg".into(), data: vec![1, 2, 3], width: 720, height: 1280 }],
            tool: None,
        },
        AgentEntry { kind: EntryKind::Assistant, text: "Una **bolsa** de regalo.".into(), images: vec![], tool: None },
    ];
    // Sin `watch` en el PC no sale.
    assert!(!desktop.agent_entries(&device_id, "a".into(), entries.clone(), true));
    desktop.enable(vec![feature::ACCESS.into(), feature::WATCH.into()], None);
    next(&mut events, "watch prendido", |e| matches!(e, PhoneEvent::Status(LinkStatus::Connected { features, .. }) if features.iter().any(|f| f == feature::WATCH))).await;
    assert!(desktop.agent_entries(&device_id, "a".into(), entries.clone(), true));
    let got = next(&mut events, "partes", |e| matches!(e, PhoneEvent::AgentEntries { .. })).await;
    assert_eq!(got, PhoneEvent::AgentEntries { agent_id: "a".into(), entries, reset: true });
    phone.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn control_del_celular_se_negocia_y_se_revoca_sin_reconectar() {
    use atic_sync::{feature, InputEvent, PcKey};
    let (desktop, _, phone, mut events, device_id) = paired_pair().await;
    let input = || InputEvent::Key { key: PcKey::Home };
    assert!(!desktop.phone_input(&device_id, input()));
    // Un PC antiguo no recibe el mensaje nuevo al prender el permiso.
    phone.set_screen_control(true);
    assert!(!desktop.phone_input(&device_id, input()));
    desktop.enable(vec![feature::SCREEN_CONTROL.into(), feature::ACCESS.into(), feature::SCREEN.into()], None);
    next(&mut events, "permiso nuevo del PC", |e| matches!(e,
        PhoneEvent::Status(LinkStatus::Connected { features, .. }) if features.iter().any(|f| f == feature::SCREEN_CONTROL))).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !desktop.phone_screen_control(&device_id) { tokio::task::yield_now().await; }
    }).await.unwrap();
    assert!(desktop.phone_input(&device_id, input()));
    assert!(!desktop.phone_input(&device_id, InputEvent::Text { text: String::new() }));
    // Sin video, el celular descarta incluso una entrada negociada.
    assert!(tokio::time::timeout(Duration::from_millis(150), async {
        loop { if matches!(events.recv().await, Some(PhoneEvent::ScreenInput(_))) { break; } }
    }).await.is_err());
    let (links_tx, mut links) = unbounded_channel();
    desktop.on_video(move |link| { let _ = links_tx.send(link); Ok(()) });
    let video = phone.start_video(&desktop.id(), atic_sync::video::VideoHello {
        source: atic_sync::video::VideoSource::Screen, direction: atic_sync::video::VideoDirection::Send,
        codec: "h264".into(), width: 720, height: 1600, rotation: 0, monitor: None,
    }, 4_000_000, |_| {}, |_| {}).unwrap();
    let link = tokio::time::timeout(Duration::from_secs(10), links.recv()).await.unwrap().unwrap();
    assert!(desktop.phone_input(&device_id, input()));
    next(&mut events, "entrada sobre el video", |e| matches!(e, PhoneEvent::ScreenInput(InputEvent::Key { key: PcKey::Home }))).await;
    phone.set_screen_control(false);
    tokio::time::timeout(Duration::from_secs(5), async {
        while desktop.phone_screen_control(&device_id) { tokio::task::yield_now().await; }
    }).await.unwrap();
    assert!(!desktop.phone_input(&device_id, input()));
    drop(video);
    drop(link);
    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn proyectos_chat_nuevo_cambios_y_archivos_del_proyecto() {
    use atic_sync::{desktop::PhoneRequest, feature, ChangedFile, Choice, ProjectInfo};
    let (desktop, mut desk_events, phone, mut events, device) = paired_pair().await;
    let id = desktop.id();
    // Un PC que no prendió nada: el celular ni lo pide.
    assert!(!phone.list_projects(&id));
    assert!(!phone.fetch_file(&id, "a".into(), "app.apk".into(), "r0".into()));

    let has = |e: &PhoneEvent, f: &str| matches!(e, PhoneEvent::Status(LinkStatus::Connected { features, .. }) if features.iter().any(|x| x == f));
    // Primero sin bajar archivos ni escribirle a los agentes: se listan, pero no se crea ni se baja nada.
    desktop.enable(vec![feature::ACCESS.into(), feature::FILES.into(), feature::PROJECTS.into()], Some(temp_dir("pc-proyectos")));
    next(&mut events, "proyectos prendido", |e| has(e, feature::PROJECTS)).await;
    assert!(!phone.new_chat(&id, "r1".into(), "7".into(), None, None, "hola".into(), vec![]));
    assert!(!phone.fetch_file(&id, "a".into(), "app.apk".into(), "r0".into()));

    assert!(phone.list_projects(&id));
    next(&mut desk_events, "pedido de proyectos", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::ListProjects, .. })).await;
    let project = ProjectInfo { id: "7".into(), name: "atic".into(), root: "C:/repos/atic".into(), branch: Some("dev".into()), sessions: vec![] };
    let claude = Choice { id: "claude".into(), name: "Claude".into() };
    assert!(desktop.send_projects(&device, vec![project.clone()], vec![claude.clone()], vec![], vec![], vec![], false));
    let got = next(&mut events, "proyectos", |e| matches!(e, PhoneEvent::Projects { .. })).await;
    assert_eq!(got, PhoneEvent::Projects { projects: vec![project], agents: vec![claude], models: vec![], efforts: vec![], modes: vec![], bypass: false });

    // Con escribirle a los agentes: chat nuevo, modelo y modo.
    desktop.enable(vec![feature::ACCESS.into(), feature::FILES.into(), feature::PROJECTS.into(), feature::PROMPT.into(), feature::PROJECT_FILES.into()], Some(temp_dir("pc-proyectos")));
    next(&mut events, "archivos de proyecto prendido", |e| has(e, feature::PROJECT_FILES)).await;
    // Sin mensaje no hay chat.
    assert!(!phone.new_chat(&id, "r1".into(), "7".into(), None, None, "  ".into(), vec![]));
    assert!(phone.new_chat(&id, "r1".into(), "7".into(), Some("claude".into()), Some("opus".into()), "arregla el test".into(), vec![]));
    let got = next(&mut desk_events, "chat nuevo", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::NewChat { .. }, .. })).await;
    let DesktopEvent::Phone { request: PhoneRequest::NewChat { req_id, project_id, model, text, .. }, .. } = got else { unreachable!() };
    assert_eq!((project_id.as_str(), model.as_deref(), text.as_str()), ("7", Some("opus"), "arregla el test"));
    assert!(desktop.chat_created(&device, req_id, Ok("c1".into())));
    let got = next(&mut events, "chat creado", |e| matches!(e, PhoneEvent::ChatCreated { .. })).await;
    assert_eq!(got, PhoneEvent::ChatCreated { req_id: "r1".into(), ok: true, reason: None, chat_key: Some("c1".into()) });
    assert!(phone.set_mode(&id, "a".into(), "bypassPermissions".into()));
    next(&mut desk_events, "modo", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::SetMode { mode, .. }, .. } if mode == "bypassPermissions")).await;
    assert!(desktop.code_error(&device, Some("a".into()), "No permitido".into()));
    next(&mut events, "error", |e| matches!(e, PhoneEvent::CodeError { .. })).await;
    assert!(phone.set_model(&id, "a".into(), String::new(), Some("high".into())));
    next(&mut desk_events, "modelo", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::SetModel { effort: Some(_), .. }, .. })).await;

    // Los cambios del proyecto: lo bloqueado se lista pero no se baja.
    let root = temp_dir("proyecto");
    std::fs::create_dir_all(root.join("app/build/outputs/apk")).unwrap();
    let apk: Vec<u8> = (0..700_000u32).map(|i| (i % 253) as u8).collect();
    std::fs::write(root.join("app/build/outputs/apk/app-debug.apk"), &apk).unwrap();
    std::fs::write(root.join(".env"), b"CLAVE=1").unwrap();
    std::fs::write(root.join("otro.txt"), b"no listado").unwrap();
    assert!(phone.list_changes(&id, "a".into()));
    next(&mut desk_events, "pedido de cambios", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::ListChanges { .. }, .. })).await;
    let file = |rel: &str| ChangedFile {
        rel_path: rel.into(),
        status: "N".into(),
        added: 0,
        removed: 0,
        size: 1,
        mime: String::new(),
        binary: true,
        ignored: false,
        blocked: false,
    };
    assert!(desktop.send_changes(&device, "a".into(), &root, Some("dev".into()), vec![file("app/build/outputs/apk/app-debug.apk"), file(".env")]));
    let PhoneEvent::Changes { files, root_name, .. } = next(&mut events, "cambios", |e| matches!(e, PhoneEvent::Changes { .. })).await else { unreachable!() };
    assert!(root_name.starts_with("atic-link-proyecto"));
    assert!(!files[0].blocked && files[1].blocked);

    // Lo listado llega entero, con el `req_id` como id; el PC se entera.
    assert!(phone.fetch_file(&id, "a".into(), "app/build/outputs/apk/app-debug.apk".into(), "r2".into()));
    let got = next(&mut events, "resultado", |e| matches!(e, PhoneEvent::FetchResult { .. })).await;
    assert!(matches!(&got, PhoneEvent::FetchResult { req_id, ok: true, size, name, .. } if req_id == "r2" && *size == apk.len() as u64 && name == "app-debug.apk"));
    let PhoneEvent::FileReceived { header, path } = next(&mut events, "archivo del proyecto", |e| matches!(e, PhoneEvent::FileReceived { .. })).await else { unreachable!() };
    assert_eq!((header.id.as_str(), header.mime.as_str()), ("r2", "application/vnd.android.package-archive"));
    assert_eq!(std::fs::read(&path).unwrap(), apk);
    next(&mut desk_events, "aviso en el PC", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::FileFetched { error: None, .. }, .. })).await;

    // Lo bloqueado, lo no listado y lo de otro agente, no.
    for (n, (agent, rel)) in [("a", ".env"), ("a", "otro.txt"), ("b", "app/build/outputs/apk/app-debug.apk")].into_iter().enumerate() {
        let req = format!("no-{n}");
        assert!(phone.fetch_file(&id, agent.into(), rel.into(), req.clone()));
        let got = next(&mut events, "rechazo", |e| matches!(e, PhoneEvent::FetchResult { .. })).await;
        assert!(matches!(&got, PhoneEvent::FetchResult { req_id, ok: false, reason: Some(_), .. } if *req_id == req), "{rel}: {got:?}");
    }
    // Una ruta que sale del proyecto ni sale del celular.
    assert!(!phone.fetch_file(&id, "a".into(), "../otro/archivo".into(), "r9".into()));

    // Un artefacto avisado se puede bajar aunque no estuviera en los cambios.
    std::fs::write(root.join("demo.mp4"), b"video").unwrap();
    assert_eq!(desktop.artifact_ready("a", &root, "demo.mp4", 5), 1);
    let got = next(&mut events, "artefacto", |e| matches!(e, PhoneEvent::ArtifactReady { .. })).await;
    assert_eq!(got, PhoneEvent::ArtifactReady { agent_id: "a".into(), rel_path: "demo.mp4".into(), size: 5, mime: "video/mp4".into() });
    assert!(phone.fetch_file(&id, "a".into(), "demo.mp4".into(), "r3".into()));
    next(&mut events, "artefacto bajado", |e| matches!(e, PhoneEvent::FileReceived { header, .. } if header.id == "r3")).await;
    // Uno bloqueado ni se avisa.
    assert_eq!(desktop.artifact_ready("a", &root, ".env", 7), 0);

    // Buscar por nombre en el proyecto: lo que calza queda ofrecido y se baja.
    desktop.enable(
        vec![feature::ACCESS.into(), feature::FILES.into(), feature::PROJECTS.into(), feature::PROMPT.into(), feature::PROJECT_FILES.into(), feature::PROJECT_SEARCH.into()],
        Some(temp_dir("pc-proyectos")),
    );
    next(&mut events, "búsqueda prendida", |e| has(e, feature::PROJECT_SEARCH)).await;
    // Sin `req_id` ni sale del celular.
    assert!(!phone.search_files(&id, "a".into(), ".apk".into(), String::new()));
    std::fs::write(root.join("nuevo-video.mp4"), b"video nuevo").unwrap();
    assert!(phone.search_files(&id, "a".into(), ".mp4".into(), "s1".into()));
    let PhoneEvent::FileMatches { agent_id, req_id, files, truncated } =
        next(&mut events, "coincidencias", |e| matches!(e, PhoneEvent::FileMatches { .. })).await
    else {
        unreachable!()
    };
    assert_eq!((agent_id.as_str(), req_id.as_str(), truncated), ("a", "s1", false));
    let rels: Vec<&str> = files.iter().map(|f| f.rel_path.as_str()).collect();
    assert!(rels.contains(&"demo.mp4") && rels.contains(&"nuevo-video.mp4"), "{rels:?}");
    assert!(files.iter().all(|f| !f.mime.is_empty() && f.modified_ms > 0));
    // Lo encontrado se baja aunque no estuviera en los cambios.
    assert!(phone.fetch_file(&id, "a".into(), "nuevo-video.mp4".into(), "s2".into()));
    next(&mut events, "búsqueda bajada", |e| matches!(e, PhoneEvent::FileReceived { header, .. } if header.id == "s2")).await;

    phone.shutdown().await;
    desktop.shutdown().await;
}

/// Un PC y un celular pareados, con sus carpetas de entrada a la vista.
struct Linked {
    desktop: Desktop,
    desk_events: UnboundedReceiver<DesktopEvent>,
    phone: Phone,
    events: UnboundedReceiver<PhoneEvent>,
    /// El celular, como lo nombra el PC.
    device: String,
    pc_inbox: std::path::PathBuf,
    phone_inbox: std::path::PathBuf,
    /// Para volver a conectar el mismo celular.
    paired: atic_sync::phone::PairedDesktop,
    tx: tokio::sync::mpsc::UnboundedSender<PhoneEvent>,
}

/// Un PC con todo prendido menos lo de `off`, y un celular pareado con él.
async fn linked_without(off: &[&str]) -> Linked {
    let (desktop, mut desk_events) = desktop(vec![], generate_secret_key()).await;
    let pc_inbox = temp_dir("pc");
    desktop.enable(atic_sync::feature::all().into_iter().filter(|f| !off.contains(&f.as_str())).collect(), Some(pc_inbox.clone()));
    let phone_inbox = temp_dir("celular");
    let config = PhoneConfig { secret_key: generate_secret_key(), device_name: "Celular".into(), inbox: Some(phone_inbox.clone()), install_id: None };
    let phone = Phone::start(config).await.unwrap();
    let (tx, mut events) = unbounded_channel();
    phone.connect(Target::from_ticket(&desktop.pairing_ticket().await).unwrap(), tx.clone());
    let device = approve(&desktop, &mut desk_events).await;
    let PhoneEvent::Paired(paired) = next(&mut events, "pareo", |e| matches!(e, PhoneEvent::Paired(_))).await else {
        unreachable!()
    };
    next(&mut events, "conectado", |e| matches!(e, PhoneEvent::Status(LinkStatus::Connected { .. }))).await;
    next(&mut desk_events, "conectado en el PC", |e| matches!(e, DesktopEvent::Connected { .. })).await;
    Linked { desktop, desk_events, phone, events, device, pc_inbox, phone_inbox, paired, tx }
}

/// Espera a que ese PC vea (o deje de ver) que puede manejar el celular.
async fn wait_control(pc: &Desktop, device: &str, want: bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while pc.phone_screen_control(device) != want {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("el PC {} no quedó con el control en {want}", pc.id()));
}

fn sample_file(what: &str, len: u32) -> (std::path::PathBuf, Vec<u8>) {
    let file = temp_dir(what).join("informe.bin");
    let bytes: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
    std::fs::write(&file, &bytes).unwrap();
    (file, bytes)
}

/// Cuántos archivos hay en `dir`, contando los que están a medias (`.part`).
fn files_in(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir).map(|entries| entries.count()).unwrap_or(0)
}

fn refused(result: anyhow::Result<()>) -> atic_sync::SendRefused {
    *result.expect_err("el envío tenía que rechazarse").downcast_ref::<atic_sync::SendRefused>().expect("un rechazo, no una falla")
}

/// El ofrecimiento que le llega al celular.
async fn offered(events: &mut UnboundedReceiver<PhoneEvent>) -> atic_sync::FileHeader {
    let PhoneEvent::FileOffered { header } = next(events, "archivo ofrecido", |e| matches!(e, PhoneEvent::FileOffered { .. })).await else {
        unreachable!()
    };
    header
}

#[tokio::test(flavor = "multi_thread")]
async fn un_archivo_no_pedido_se_ofrece_antes_de_mandarlo() {
    use atic_sync::{FileKind, SendRefused};
    let Linked { desktop, phone, mut events, device, phone_inbox, .. } = linked_without(&[]).await;
    let id = desktop.id();
    let (file, bytes) = sample_file("ofrecido", 1_500_000);

    // Rechazado: el PC se entera y al celular no le llegó ni se le escribió nada.
    let (sent, header) = tokio::join!(desktop.send_file(&device, &file, "application/octet-stream".into(), FileKind::File, None), async {
        let header = offered(&mut events).await;
        assert_eq!((header.name.as_str(), header.size, header.offer), ("informe.bin", bytes.len() as u64, false));
        // Mientras se pregunta no hay nada en el disco, ni a medias.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(files_in(&phone_inbox), 0);
        assert!(phone.answer_file(&id, &header.id, false));
        header
    });
    assert_eq!(refused(sent), SendRefused::Declined);
    assert_eq!(files_in(&phone_inbox), 0);
    // Ya contestado, no se contesta de nuevo; y uno que no existe, tampoco.
    assert!(!phone.answer_file(&id, &header.id, true));
    assert!(!phone.answer_file(&id, "otro", true));

    // Aceptado: recién ahí viaja el contenido.
    let (sent, header) = tokio::join!(desktop.send_file(&device, &file, "application/octet-stream".into(), FileKind::File, None), async {
        let header = offered(&mut events).await;
        assert!(phone.answer_file(&id, &header.id, true));
        header
    });
    sent.unwrap();
    let PhoneEvent::FileReceived { header: got, path } = next(&mut events, "archivo aceptado", |e| matches!(e, PhoneEvent::FileReceived { .. })).await else {
        unreachable!()
    };
    assert_eq!((got.id, got.offer), (header.id, false));
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    // Lo que se rechazó antes no llegó nunca: este es el único archivo.
    assert_eq!(files_in(&phone_inbox), 1);

    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn un_archivo_ofrecido_que_pasa_el_tope_no_viaja() {
    use atic_sync::{FileKind, SendRefused};
    let Linked { desktop, mut desk_events, phone, mut events, device, pc_inbox, phone_inbox, .. } = linked_without(&[]).await;
    let id = desktop.id();
    let (file, _) = sample_file("grande", 200_000);

    // Del PC al celular: se rechaza por el tamaño del encabezado, sin preguntarle a nadie.
    phone.set_file_limit(100_000);
    let sent = desktop.send_file(&device, &file, "application/octet-stream".into(), FileKind::File, None).await;
    assert_eq!(refused(sent), SendRefused::TooLarge);
    assert_eq!(files_in(&phone_inbox), 0);

    // Del celular al PC: lo mismo, y el celular lo sabe.
    desktop.set_file_limit(100_000);
    let sent = phone.send_file(&id, &file, "informe.bin".into(), "application/octet-stream".into(), FileKind::File, None).unwrap();
    let PhoneEvent::FileFailed { reason, .. } = next(&mut events, "rechazado por tamaño", |e| matches!(e, PhoneEvent::FileFailed { id, .. } if *id == sent)).await else {
        unreachable!()
    };
    assert_eq!(reason, SendRefused::TooLarge.to_string());
    assert_eq!(files_in(&pc_inbox), 0);

    // Dentro del tope sigue pasando, y el PC lo recibe sin preguntar.
    desktop.set_file_limit(u64::MAX);
    let sent = phone.send_file(&id, &file, "informe.bin".into(), "application/octet-stream".into(), FileKind::File, None).unwrap();
    next(&mut events, "enviado", |e| matches!(e, PhoneEvent::FileSent { id } if *id == sent)).await;
    next(&mut desk_events, "archivo en el PC", |e| matches!(e, DesktopEvent::Phone { request: atic_sync::desktop::PhoneRequest::File { .. }, .. })).await;
    // Nada de esto le preguntó algo al usuario del celular.
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(event, PhoneEvent::FileOffered { .. }), "no había nada que ofrecer");
    }

    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn si_el_pc_se_va_el_ofrecimiento_se_cierra() {
    use atic_sync::FileKind;
    let Linked { desktop, phone, mut events, device, .. } = linked_without(&[]).await;
    let id = desktop.id();
    let (file, _) = sample_file("retirado", 10_000);
    let mut sending = Box::pin(desktop.send_file(&device, &file, "application/octet-stream".into(), FileKind::File, None));
    let header = tokio::select! {
        header = offered(&mut events) => header,
        _ = &mut sending => panic!("el envío terminó sin respuesta"),
    };
    // El PC se cierra con la pregunta abierta: el celular la quita.
    drop(sending);
    desktop.shutdown().await;
    next(&mut events, "ofrecimiento cerrado", |e| matches!(e, PhoneEvent::FileOfferClosed { id } if *id == header.id)).await;
    assert!(!phone.answer_file(&id, &header.id, true));
    phone.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn con_un_pc_viejo_el_archivo_llega_de_corrido() {
    use atic_sync::{feature, FileKind};
    // Un PC sin `file_offer` es como el de antes: manda el archivo entero y el celular
    // lo recibe sin ofrecimiento (quien hospeda pregunta después, como siempre).
    let Linked { desktop, mut desk_events, phone, mut events, device, .. } = linked_without(&[feature::FILE_OFFER, feature::LINK_RESULT]).await;
    let id = desktop.id();
    assert!(!phone.supports(&id, feature::FILE_OFFER));
    let (file, bytes) = sample_file("viejo", 300_000);
    desktop.send_file(&device, &file, "application/octet-stream".into(), FileKind::File, None).await.unwrap();
    let event = next(&mut events, "archivo o ofrecimiento", |e| matches!(e, PhoneEvent::FileReceived { .. } | PhoneEvent::FileOffered { .. })).await;
    let PhoneEvent::FileReceived { header, path } = event else { panic!("un PC viejo no ofrece: {event:?}") };
    assert!(!header.offer);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);

    // Y del celular a ese PC, igual que antes.
    let sent = phone.send_file(&id, &file, "informe.bin".into(), "application/octet-stream".into(), FileKind::File, None).unwrap();
    next(&mut events, "enviado", |e| matches!(e, PhoneEvent::FileSent { id } if *id == sent)).await;
    next(&mut desk_events, "archivo en el PC", |e| matches!(e, DesktopEvent::Phone { request: atic_sync::desktop::PhoneRequest::File { .. }, .. })).await;

    // Tampoco se le cuenta qué pasó con un enlace: no conoce el mensaje.
    assert!(!phone.url_result(&id, "https://atic.app".into(), true));

    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_un_celular_viejo_el_archivo_le_llega_de_corrido() {
    use atic_sync::proto::{read_frame, write_frame, ToDesktop, ToPhone, ALPN};
    use atic_sync::{feature, FileKind};
    // Un celular de antes, a mano: saluda con `files` y nada más, y no sabe contestar un
    // ofrecimiento. El PC le manda el encabezado de siempre y el contenido detrás.
    let key = iroh::SecretKey::generate();
    let (desktop, mut desk_events) = desktop(vec![key.public().to_string()], generate_secret_key()).await;
    desktop.enable(feature::all(), Some(temp_dir("pc")));
    let ticket = atic_sync::ticket::PairingTicket::decode(&desktop.pairing_ticket().await).unwrap();
    let endpoint = iroh::Endpoint::builder(iroh::endpoint::presets::N0).secret_key(key).bind().await.unwrap();
    let conn = endpoint.connect(ticket.addr, ALPN).await.unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    write_frame(&mut send, &ToDesktop::Hello { device_name: "Celular viejo".into(), features: vec![feature::FILES.into()], install_id: None }).await.unwrap();
    let welcome: ToPhone = read_frame(&mut recv).await.unwrap().unwrap();
    assert!(matches!(welcome, ToPhone::Welcome { .. }));
    let DesktopEvent::Connected { device_id, .. } = next(&mut desk_events, "conectado en el PC", |e| matches!(e, DesktopEvent::Connected { .. })).await else {
        unreachable!()
    };

    let (file, bytes) = sample_file("a-viejo", 300_000);
    let (sent, got) = tokio::join!(desktop.send_file(&device_id, &file, "application/octet-stream".into(), FileKind::File, None), async {
        let mut stream = conn.accept_uni().await.unwrap();
        let header: serde_json::Value = read_frame(&mut stream).await.unwrap().unwrap();
        // El encabezado no trae nada que el celular viejo no conozca.
        assert!(header.get("offer").is_none(), "{header}");
        let mut got = vec![0u8; header["size"].as_u64().unwrap() as usize];
        stream.read_exact(&mut got).await.unwrap();
        assert!(stream.read_to_end(1).await.unwrap().is_empty());
        got
    });
    sent.unwrap();
    assert_eq!(got, bytes);

    conn.close(0u32.into(), b"listo");
    endpoint.close().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn el_control_se_anuncia_solo_al_pc_que_recibe_la_pantalla() {
    use atic_sync::feature;
    let phone = phone(generate_secret_key()).await;
    let (a, mut a_events) = desktop(vec![], generate_secret_key()).await;
    let (b, mut b_events) = desktop(vec![], generate_secret_key()).await;
    let mut devices = Vec::new();
    let mut keep = Vec::new();
    for (pc, pc_events) in [(&a, &mut a_events), (&b, &mut b_events)] {
        pc.enable(vec![feature::SCREEN_CONTROL.into(), feature::SCREEN.into()], None);
        let (tx, mut events) = unbounded_channel();
        phone.connect(Target::from_ticket(&pc.pairing_ticket().await).unwrap(), tx);
        devices.push(approve(pc, pc_events).await);
        next(&mut events, "conectado", |e| matches!(e, PhoneEvent::Status(LinkStatus::Connected { .. }))).await;
        keep.push(events);
    }
    // Para todos, como antes.
    phone.set_screen_control(true);
    wait_control(&a, &devices[0], true).await;
    wait_control(&b, &devices[1], true).await;
    // Solo para A: B se entera de que ya no.
    phone.set_screen_control_for(Some(&a.id()));
    wait_control(&b, &devices[1], false).await;
    wait_control(&a, &devices[0], true).await;
    // Cambia a B, y después para nadie.
    phone.set_screen_control_for(Some(&b.id()));
    wait_control(&a, &devices[0], false).await;
    wait_control(&b, &devices[1], true).await;
    phone.set_screen_control_for(None);
    wait_control(&b, &devices[1], false).await;
    assert!(!a.phone_screen_control(&devices[0]));

    phone.shutdown().await;
    a.shutdown().await;
    b.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn el_pc_se_entera_de_si_se_abrio_su_enlace() {
    use atic_sync::desktop::PhoneRequest;
    let Linked { desktop, mut desk_events, phone, mut events, device, .. } = linked_without(&[]).await;
    let id = desktop.id();
    assert!(desktop.open_url(&device, "https://atic.app/precios".into()));
    let PhoneEvent::OpenUrl(url) = next(&mut events, "enlace", |e| matches!(e, PhoneEvent::OpenUrl(_))).await else { unreachable!() };
    assert!(phone.url_result(&id, url.clone(), false));
    let DesktopEvent::Phone { request: PhoneRequest::UrlResult { url: back, opened }, .. } =
        next(&mut desk_events, "resultado del enlace", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::UrlResult { .. }, .. })).await
    else {
        unreachable!()
    };
    assert_eq!((back, opened), (url, false));
    // Solo enlaces web, como el pedido.
    assert!(!phone.url_result(&id, "file:///etc/passwd".into(), true));

    phone.shutdown().await;
    desktop.shutdown().await;
}

/// Espera a que el PC vea (o deje de ver) que el celular anuncia `f`.
async fn wait_phone_feature(pc: &Desktop, device: &str, f: &str, want: bool) {
    tokio::time::timeout(Duration::from_secs(15), async {
        while pc.phone_features(device).iter().any(|x| x == f) != want {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("el PC no quedó viendo {f}={want} en {device}"));
}

/// Un par listo para cámara y micrófono: el PC prendió `camera` y `mic` y el
/// celular prendió sus dos interruptores y ya se anunció.
async fn camera_ready() -> (Desktop, UnboundedReceiver<DesktopEvent>, Phone, UnboundedReceiver<PhoneEvent>, String) {
    use atic_sync::feature;
    let (desktop, desk_events, phone, mut events, device) = paired_pair().await;
    desktop.enable(vec![feature::ACCESS.into(), feature::CAMERA.into(), feature::MIC.into()], None);
    next(&mut events, "cámara prendida en el PC", |e| {
        matches!(e, PhoneEvent::Status(LinkStatus::Connected { features, .. }) if features.iter().any(|f| f == feature::CAMERA))
    })
    .await;
    phone.set_camera_enabled(true);
    phone.set_mic_enabled(true);
    wait_phone_feature(&desktop, &device, feature::CAMERA, true).await;
    wait_phone_feature(&desktop, &device, feature::MIC, true).await;
    (desktop, desk_events, phone, events, device)
}

fn camera_hello() -> atic_sync::video::VideoHello {
    atic_sync::video::VideoHello {
        source: atic_sync::video::VideoSource::Camera,
        direction: atic_sync::video::VideoDirection::Send,
        codec: "h264".into(),
        width: 720,
        height: 1280,
        rotation: 0,
        monitor: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn la_camara_se_pide_acepta_manda_cuadros_y_recibe_controles() {
    use atic_sync::video::{flags, VideoControl};
    use atic_sync::{CameraResolution, CameraStateInfo, CameraStatus, Lens};
    let (desktop, mut desk_events, phone, mut events, device) = camera_ready().await;
    let id = desktop.id();

    // El pedido llega al celular, y el estado de vuelta al PC.
    assert!(desktop.request_camera(&device, true, true));
    let got = next(&mut events, "pedido de cámara", |e| matches!(e, PhoneEvent::ShareCamera { .. })).await;
    assert_eq!(got, PhoneEvent::ShareCamera { open: true, camera: true, mic: true });
    let state = CameraStateInfo {
        status: CameraStatus::Live,
        lenses: vec![Lens::Front, Lens::Back],
        lens: Some(Lens::Back),
        torch_available: true,
        torch_on: true,
        zoom_min: 1.0,
        zoom_max: 10.0,
        zoom: 2.0,
        resolutions: vec![CameraResolution { height: 720, fps: 30 }],
        resolution: Some(CameraResolution { height: 720, fps: 30 }),
        mic_active: true,
        mic_muted: false,
    };
    assert!(phone.send_camera_state(&id, state.clone()));
    let got = next(&mut desk_events, "estado de la cámara", |e| matches!(e, DesktopEvent::CameraState { .. })).await;
    let DesktopEvent::CameraState { state: back, .. } = got else { unreachable!() };
    assert_eq!(back, state);
    // Un estado fuera de rango ni sale.
    assert!(!phone.send_camera_state(&id, CameraStateInfo { zoom_min: 1.0, zoom_max: 2.0, zoom: 9.0, ..CameraStateInfo::default() }));

    // Y se puede parar desde el PC, sin prender nada.
    assert!(desktop.stop_camera(&device));
    let got = next(&mut events, "parada de cámara", |e| matches!(e, PhoneEvent::ShareCamera { open: false, .. })).await;
    assert_eq!(got, PhoneEvent::ShareCamera { open: false, camera: false, mic: false });

    // La cámara va a su handler, no al de la pantalla.
    let (link_tx, mut link_rx) = unbounded_channel();
    let screen_tx = link_tx.clone();
    desktop.on_video(move |link| {
        let _ = screen_tx.send(link);
        Ok(())
    });
    let (cam_tx, mut cam_rx) = unbounded_channel();
    desktop.on_camera(move |link| {
        let _ = cam_tx.send(link);
        Ok(())
    });
    let (ctl_tx, mut ctl_rx) = unbounded_channel::<VideoControl>();
    let (end_tx, mut end_rx) = unbounded_channel::<Option<String>>();
    let sender = phone
        .start_video(&id, camera_hello(), 4_000_000, move |c| {
            let _ = ctl_tx.send(c);
        }, move |reason| {
            let _ = end_tx.send(reason);
        })
        .expect("la cámara parte");
    let mut link = tokio::time::timeout(Duration::from_secs(10), cam_rx.recv()).await.unwrap().unwrap();
    assert_eq!(link.hello.source, atic_sync::video::VideoSource::Camera);
    assert!(link_rx.try_recv().is_err(), "la cámara entró por el permiso de pantalla");

    assert!(sender.send(flags::KEY | flags::CONFIG, 0, vec![0, 0, 0, 1, 0x67]));
    assert!(sender.send(0, 33_366, vec![1, 2, 3]));
    let first = tokio::time::timeout(Duration::from_secs(10), link.frames.recv()).await.unwrap().unwrap();
    assert_eq!((first.pts_us, first.data.as_slice()), (0, &[0, 0, 0, 1, 0x67][..]));
    let second = tokio::time::timeout(Duration::from_secs(10), link.frames.recv()).await.unwrap().unwrap();
    assert_eq!((second.pts_us, second.data.as_slice()), (33_366, &[1, 2, 3][..]));

    // Los controles llegan al celular (entremedio puede haber pedidos internos del transporte).
    for control in [
        VideoControl::SetLens { front: true },
        VideoControl::SetTorch { on: true },
        VideoControl::SetZoom { ratio: 2.0 },
        VideoControl::SetSize { height: 720, fps: 30 },
    ] {
        assert!(link.control.send(control).is_ok());
        let mut found = false;
        while !found {
            let got = tokio::time::timeout(Duration::from_secs(10), ctl_rx.recv()).await.unwrap().unwrap();
            found = got == control;
        }
    }

    // Cerrar desde el celular: suelta el emisor y el PC se entera por los cuadros.
    drop(sender);
    assert_eq!(tokio::time::timeout(Duration::from_secs(10), end_rx.recv()).await.unwrap().unwrap(), None);
    let mut closed = false;
    while !closed {
        closed = tokio::time::timeout(Duration::from_secs(10), link.frames.recv()).await.unwrap().is_none();
    }

    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sin_la_opcion_no_hay_camara_ni_audio_y_apagar_corta_lo_que_anda() {
    use atic_sync::feature;
    use atic_sync::video::flags;
    let (desktop, mut desk_events, phone, mut events, device) = paired_pair().await;
    let id = desktop.id();
    // El celular prendió todo, pero el PC no anunció nada de esto: no sale nada.
    phone.set_camera_enabled(true);
    phone.set_mic_enabled(true);
    desktop.enable(vec![feature::ACCESS.into(), feature::SCREEN.into()], None);
    next(&mut events, "solo pantalla en el PC", |e| {
        matches!(e, PhoneEvent::Status(LinkStatus::Connected { features, .. }) if features.iter().any(|f| f == feature::SCREEN))
    })
    .await;
    assert!(phone.start_video(&id, camera_hello(), 4_000_000, |_| {}, |_| {}).is_none(), "con solo `screen` la cámara no parte");
    assert!(phone.start_audio(&id, |_| {}, |_| {}).is_none());
    assert!(!desktop.request_camera(&device, true, true));
    assert!(!phone.send_camera_state(&id, atic_sync::CameraStateInfo::default()));

    // Prendido en el PC, el celular se reanuncia solo (sus interruptores ya iban prendidos).
    desktop.enable(vec![feature::ACCESS.into(), feature::CAMERA.into(), feature::MIC.into()], None);
    next(&mut events, "cámara prendida en el PC", |e| {
        matches!(e, PhoneEvent::Status(LinkStatus::Connected { features, .. }) if features.iter().any(|f| f == feature::CAMERA))
    })
    .await;
    wait_phone_feature(&desktop, &device, feature::CAMERA, true).await;
    wait_phone_feature(&desktop, &device, feature::MIC, true).await;

    let (cam_tx, mut cam_rx) = unbounded_channel();
    desktop.on_camera(move |link| {
        let _ = cam_tx.send(link);
        Ok(())
    });
    let (audio_tx, mut audio_rx) = unbounded_channel();
    desktop.on_audio(move |link| {
        let _ = audio_tx.send(link);
        Ok(())
    });

    // Cámara andando…
    let (end_tx, mut end_rx) = unbounded_channel::<Option<String>>();
    let sender = phone.start_video(&id, camera_hello(), 4_000_000, |_| {}, move |r| {
        let _ = end_tx.send(r);
    }).unwrap();
    let mut link = tokio::time::timeout(Duration::from_secs(10), cam_rx.recv()).await.unwrap().unwrap();
    assert!(sender.send(flags::KEY, 0, vec![1]));
    let _frame = tokio::time::timeout(Duration::from_secs(10), link.frames.recv()).await.unwrap().unwrap();
    // …y apagar la opción en el PC la corta.
    desktop.enable(vec![feature::ACCESS.into()], None);
    let end = tokio::time::timeout(Duration::from_secs(15), end_rx.recv()).await.unwrap().unwrap();
    assert_eq!(end, None, "apagar la cámara cortó el video");

    // Audio andando, y apagar `mic` lo corta igual.
    desktop.enable(vec![feature::ACCESS.into(), feature::MIC.into()], None);
    next(&mut events, "micrófono prendido en el PC", |e| {
        matches!(e, PhoneEvent::Status(LinkStatus::Connected { features, .. }) if features.iter().any(|f| f == feature::MIC))
    })
    .await;
    let (aend_tx, mut aend_rx) = unbounded_channel::<Option<String>>();
    let audio = phone.start_audio(&id, |_| {}, move |r| {
        let _ = aend_tx.send(r);
    }).unwrap();
    let mut alink = tokio::time::timeout(Duration::from_secs(10), audio_rx.recv()).await.unwrap().unwrap();
    assert!(audio.send(0, vec![9, 9]));
    let packet = tokio::time::timeout(Duration::from_secs(10), alink.packets.recv()).await.unwrap().unwrap();
    assert_eq!(packet.data, vec![9, 9]);
    desktop.enable(vec![feature::ACCESS.into()], None);
    let end = tokio::time::timeout(Duration::from_secs(15), aend_rx.recv()).await.unwrap().unwrap();
    assert_eq!(end, None, "apagar el micrófono cortó el audio");
    drop(audio);
    drop(alink);
    drop(sender);
    drop(link);
    phone.shutdown().await;
    desktop.shutdown().await;
    let _ = &mut desk_events;
}

#[tokio::test(flavor = "multi_thread")]
async fn el_audio_llega_en_orden_sincronizado_y_uno_nuevo_reemplaza_al_anterior() {
    use atic_sync::audio::{AudioControl, AudioHello};
    let (desktop, _desk_events, phone, _events, _device) = camera_ready().await;
    let id = desktop.id();
    let (link_tx, mut link_rx) = unbounded_channel();
    desktop.on_audio(move |link| {
        let _ = link_tx.send(link);
        Ok(())
    });

    let (ctl_tx, mut ctl_rx) = unbounded_channel::<AudioControl>();
    let (end_tx, mut end_rx) = unbounded_channel::<Option<String>>();
    let first = phone.start_audio(&id, move |c| {
        let _ = ctl_tx.send(c);
    }, move |r| {
        let _ = end_tx.send(r);
    }).expect("el audio parte");
    let mut link = tokio::time::timeout(Duration::from_secs(10), link_rx.recv()).await.unwrap().unwrap();
    assert_eq!(link.hello, AudioHello::default());
    for i in 0..100u64 {
        assert!(first.send(i * 20_000, vec![i as u8; 3]));
        let packet = tokio::time::timeout(Duration::from_secs(10), link.packets.recv()).await.unwrap().unwrap();
        assert_eq!((packet.seq, packet.pts_us, packet.data.as_slice()), (i as u32, i * 20_000, &vec![i as u8; 3][..]), "paquete {i}");
    }
    // El PC silencia, y el celular se entera.
    assert!(link.control.send(AudioControl::Mute { on: true }).is_ok());
    let ctl = tokio::time::timeout(Duration::from_secs(10), ctl_rx.recv()).await.unwrap().unwrap();
    assert_eq!(ctl, AudioControl::Mute { on: true });

    // Un audio nuevo del mismo equipo reemplaza al anterior.
    let (ctl2_tx, mut ctl2_rx) = unbounded_channel::<AudioControl>();
    let (end2_tx, mut end2_rx) = unbounded_channel::<Option<String>>();
    let second = phone.start_audio(&id, move |c| {
        let _ = ctl2_tx.send(c);
    }, move |r| {
        let _ = end2_tx.send(r);
    }).expect("el segundo audio parte");
    let mut link2 = tokio::time::timeout(Duration::from_secs(10), link_rx.recv()).await.unwrap().unwrap();
    let end_first = tokio::time::timeout(Duration::from_secs(15), end_rx.recv()).await.unwrap().unwrap();
    assert_eq!(end_first, None, "el audio viejo terminó al llegar el nuevo");
    assert!(second.send(5_000_000, vec![7]));
    let packet = tokio::time::timeout(Duration::from_secs(10), link2.packets.recv()).await.unwrap().unwrap();
    assert_eq!((packet.seq, packet.pts_us), (0, 5_000_000));

    // Cerrar desde el PC: `stop` llega al celular y su audio termina.
    assert!(link2.control.send(AudioControl::Stop).is_ok());
    let ctl = tokio::time::timeout(Duration::from_secs(10), ctl2_rx.recv()).await.unwrap().unwrap();
    assert_eq!(ctl, AudioControl::Stop);
    let end = tokio::time::timeout(Duration::from_secs(15), end2_rx.recv()).await.unwrap().unwrap();
    assert_eq!(end, None);
    drop(first);
    drop(second);
    phone.shutdown().await;
    desktop.shutdown().await;
}

/// Cerrar la ventana de la cámara en el PC la apaga en el celular, y una cámara nueva
/// del mismo equipo corta la anterior.
#[tokio::test(flavor = "multi_thread")]
async fn soltar_la_camara_la_apaga_y_una_nueva_reemplaza_a_la_anterior() {
    let (desktop, _desk_events, phone, _events, _device) = camera_ready().await;
    let id = desktop.id();
    let (cam_tx, mut cam_rx) = unbounded_channel();
    desktop.on_camera(move |link| {
        let _ = cam_tx.send(link);
        Ok(())
    });
    let start = || {
        let (end_tx, end_rx) = unbounded_channel::<Option<String>>();
        let sender = phone.start_video(&id, camera_hello(), 4_000_000, |_| {}, move |r| {
            let _ = end_tx.send(r);
        });
        (sender.expect("la cámara parte"), end_rx)
    };
    let (_first, mut first_end) = start();
    let _first_link = tokio::time::timeout(Duration::from_secs(10), cam_rx.recv()).await.unwrap().unwrap();
    let (_second, mut second_end) = start();
    let second_link = tokio::time::timeout(Duration::from_secs(10), cam_rx.recv()).await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(10), first_end.recv()).await.expect("la cámara vieja siguió prendida");
    assert!(second_end.try_recv().is_err(), "la nueva se cortó con la vieja");

    // Sin mandar ni un cuadro más: basta con soltarla.
    drop(second_link);
    tokio::time::timeout(Duration::from_secs(10), second_end.recv()).await.expect("la cámara siguió prendida sin nadie mirando");

    // Con el interruptor del celular apagado no parte.
    phone.set_camera_enabled(false);
    assert!(phone.start_video(&id, camera_hello(), 4_000_000, |_| {}, |_| {}).is_none());
    phone.shutdown().await;
    desktop.shutdown().await;
}

/// Un par listo para el cursor cruzado: el PC prendió `cursor_in` y el celular
/// prendió su interruptor y ya se anunció.
async fn cursor_ready() -> (Desktop, UnboundedReceiver<DesktopEvent>, Phone, UnboundedReceiver<PhoneEvent>, String) {
    use atic_sync::feature;
    let (desktop, desk_events, phone, mut events, device) = paired_pair().await;
    desktop.enable(vec![feature::ACCESS.into(), feature::CURSOR_IN.into()], None);
    next(&mut events, "cursor prendido en el PC", |e| {
        matches!(e, PhoneEvent::Status(LinkStatus::Connected { features, .. }) if features.iter().any(|f| f == feature::CURSOR_IN))
    })
    .await;
    phone.set_cursor_in_enabled(true);
    wait_phone_feature(&desktop, &device, feature::CURSOR_IN, true).await;
    (desktop, desk_events, phone, events, device)
}

/// Que en un rato no llegue ninguna entrada de cursor ni de pantalla al celular.
async fn sin_entrada_de_cursor(events: &mut UnboundedReceiver<PhoneEvent>) {
    let nada = tokio::time::timeout(Duration::from_millis(400), async {
        loop {
            match events.recv().await {
                Some(e @ (PhoneEvent::CursorInput(_) | PhoneEvent::ScreenInput(_))) => panic!("llegó entrada que no debía: {e:?}"),
                Some(_) => continue,
                None => return,
            }
        }
    })
    .await;
    assert!(nada.is_err(), "llegó entrada que no debía");
}

#[tokio::test(flavor = "multi_thread")]
async fn el_cursor_cruza_maneja_y_sale_sin_compartir_pantalla() {
    use atic_sync::InputEvent;
    let (desktop, _desk_events, phone, mut events, device) = cursor_ready().await;
    assert!(phone.cursor_in_enabled());

    // Sin haber entrado, la entrada del PC no llega (no se comparte pantalla).
    assert!(desktop.cursor_input(&device, InputEvent::Move { dx: 3.0, dy: 0.0 }));
    sin_entrada_de_cursor(&mut events).await;

    // Coordenadas sin número o fuera del cuadro ni salen del PC.
    assert!(!desktop.cursor_enter(&device, f32::NAN, 0.5));
    assert!(!desktop.cursor_enter(&device, 0.5, 1.5));

    assert!(desktop.cursor_enter(&device, 0.25, 0.75));
    let got = next(&mut events, "cursor adentro", |e| matches!(e, PhoneEvent::CursorEnter { .. })).await;
    assert_eq!(got, PhoneEvent::CursorEnter { x: 0.25, y: 0.75 });

    // Adentro, la entrada válida llega como cursor sin compartir pantalla.
    assert!(desktop.cursor_input(&device, InputEvent::Move { dx: 3.0, dy: -1.0 }));
    assert!(desktop.cursor_input(&device, InputEvent::Text { text: "hola".into() }));
    let got = next(&mut events, "entrada del cursor", |e| matches!(e, PhoneEvent::CursorInput(_))).await;
    assert_eq!(got, PhoneEvent::CursorInput(InputEvent::Move { dx: 3.0, dy: -1.0 }));
    let got = next(&mut events, "texto del cursor", |e| matches!(e, PhoneEvent::CursorInput(_))).await;
    assert_eq!(got, PhoneEvent::CursorInput(InputEvent::Text { text: "hola".into() }));
    // Una entrada inválida no sale del PC.
    assert!(!desktop.cursor_input(&device, InputEvent::Text { text: String::new() }));

    assert!(desktop.cursor_leave(&device));
    next(&mut events, "cursor afuera", |e| matches!(e, PhoneEvent::CursorLeave)).await;
    assert!(desktop.cursor_input(&device, InputEvent::Move { dx: 1.0, dy: 0.0 }));
    sin_entrada_de_cursor(&mut events).await;

    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn apagado_por_defecto_el_cursor_no_entra() {
    use atic_sync::{feature, CursorLeft, InputEvent};
    let (desktop, mut desk_events, phone, mut events, device) = paired_pair().await;
    desktop.enable(vec![feature::ACCESS.into(), feature::CURSOR_IN.into()], None);
    next(&mut events, "cursor prendido en el PC", |e| {
        matches!(e, PhoneEvent::Status(LinkStatus::Connected { features, .. }) if features.iter().any(|f| f == feature::CURSOR_IN))
    })
    .await;
    // El celular todavía no prendió su interruptor: no se anuncia y nada sale.
    assert!(!phone.cursor_in_enabled());
    assert!(!desktop.phone_features(&device).iter().any(|f| f == feature::CURSOR_IN));
    assert!(!desktop.cursor_enter(&device, 0.5, 0.5));
    assert!(!desktop.cursor_leave(&device));
    assert!(!desktop.cursor_input(&device, InputEvent::Move { dx: 1.0, dy: 0.0 }));
    assert!(phone.send_display(1080, 2400), "el tamaño vale y queda recordado");
    assert!(!phone.cursor_left(&desktop.id(), CursorLeft::Local));
    // Y al PC no le llega ningún tamaño: su opción propia está apagada acá.
    let nada = tokio::time::timeout(Duration::from_millis(400), async {
        loop {
            match desk_events.recv().await {
                Some(e @ DesktopEvent::PhoneDisplay { .. }) => panic!("llegó un tamaño que no debía: {e:?}"),
                Some(_) => continue,
                None => return,
            }
        }
    })
    .await;
    assert!(nada.is_err());
    sin_entrada_de_cursor(&mut events).await;
    // La sesión sigue viva para lo de siempre.
    assert!(phone.command(&desktop.id(), atic_sync::PcCommand::MediaToggle));
    next(&mut desk_events, "comando", |e| matches!(e, DesktopEvent::Command { .. })).await;
    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn apagar_la_opcion_saca_el_cursor_y_avisar_tambien() {
    use atic_sync::{feature, CursorLeft};
    let (desktop, mut desk_events, phone, mut events, device) = cursor_ready().await;

    // El usuario toca el celular: `cursor_left` saca el cursor y avisa al PC.
    assert!(desktop.cursor_enter(&device, 0.5, 0.5));
    next(&mut events, "cursor adentro", |e| matches!(e, PhoneEvent::CursorEnter { .. })).await;
    assert!(phone.cursor_left(&desktop.id(), CursorLeft::Local));
    next(&mut events, "cursor afuera local", |e| matches!(e, PhoneEvent::CursorLeave)).await;
    let got = next(&mut desk_events, "aviso al PC", |e| matches!(e, DesktopEvent::CursorLeft { .. })).await;
    assert_eq!(got, DesktopEvent::CursorLeft { device_id: device.clone(), reason: CursorLeft::Local });

    // Adentro de nuevo, apagar la opción saca el cursor y avisa `Denied`.
    assert!(desktop.cursor_enter(&device, 0.5, 0.5));
    next(&mut events, "cursor adentro de nuevo", |e| matches!(e, PhoneEvent::CursorEnter { .. })).await;
    phone.set_cursor_in_enabled(false);
    next(&mut events, "cursor afuera al apagar", |e| matches!(e, PhoneEvent::CursorLeave)).await;
    let got = next(&mut desk_events, "denied al PC", |e| matches!(e, DesktopEvent::CursorLeft { .. })).await;
    assert_eq!(got, DesktopEvent::CursorLeft { device_id: device.clone(), reason: CursorLeft::Denied });
    wait_phone_feature(&desktop, &device, feature::CURSOR_IN, false).await;
    assert!(!phone.cursor_in_enabled());
    assert!(!desktop.cursor_enter(&device, 0.5, 0.5));

    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn un_segundo_pc_no_entra_mientras_uno_esta_adentro() {
    use atic_sync::{feature, CursorLeft, InputEvent};
    let phone = phone(generate_secret_key()).await;
    let (a, mut a_events) = desktop(vec![], generate_secret_key()).await;
    let (b, mut b_events) = desktop(vec![], generate_secret_key()).await;
    let mut channels = Vec::new();
    let mut devices = Vec::new();
    for (pc, pc_events) in [(&a, &mut a_events), (&b, &mut b_events)] {
        pc.enable(vec![feature::ACCESS.into(), feature::CURSOR_IN.into()], None);
        let (tx, mut events) = unbounded_channel();
        phone.connect(Target::from_ticket(&pc.pairing_ticket().await).unwrap(), tx);
        devices.push(approve(pc, pc_events).await);
        next(&mut events, "conectado", |e| matches!(e, PhoneEvent::Status(LinkStatus::Connected { .. }))).await;
        channels.push(events);
    }
    phone.set_cursor_in_enabled(true);
    wait_phone_feature(&a, &devices[0], feature::CURSOR_IN, true).await;
    wait_phone_feature(&b, &devices[1], feature::CURSOR_IN, true).await;
    let (mut from_a, mut from_b) = (channels.remove(0), channels.remove(0));

    // A entra; B intenta entrar y se le contesta `Other` sin dejarlo pasar.
    assert!(a.cursor_enter(&devices[0], 0.25, 0.25));
    next(&mut from_a, "cursor de A adentro", |e| matches!(e, PhoneEvent::CursorEnter { .. })).await;
    assert!(b.cursor_enter(&devices[1], 0.5, 0.5));
    let got = next(&mut b_events, "rechazo a B", |e| matches!(e, DesktopEvent::CursorLeft { .. })).await;
    assert_eq!(got, DesktopEvent::CursorLeft { device_id: devices[1].clone(), reason: CursorLeft::Other });
    assert!(b.cursor_input(&devices[1], InputEvent::Move { dx: 4.0, dy: 0.0 }));
    sin_entrada_de_cursor(&mut from_b).await;

    // La de A sí maneja; al salir A, B ya puede entrar.
    assert!(a.cursor_input(&devices[0], InputEvent::Move { dx: 2.0, dy: 0.0 }));
    next(&mut from_a, "entrada de A", |e| matches!(e, PhoneEvent::CursorInput(_))).await;
    assert!(a.cursor_leave(&devices[0]));
    next(&mut from_a, "cursor de A afuera", |e| matches!(e, PhoneEvent::CursorLeave)).await;
    assert!(b.cursor_enter(&devices[1], 0.5, 0.5));
    let got = next(&mut from_b, "cursor de B adentro", |e| matches!(e, PhoneEvent::CursorEnter { .. })).await;
    assert_eq!(got, PhoneEvent::CursorEnter { x: 0.5, y: 0.5 });

    phone.shutdown().await;
    a.shutdown().await;
    b.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn el_tamano_llega_al_conectar_y_al_girar() {
    use atic_sync::feature;
    let (desktop, mut desk_events) = desktop(vec![], generate_secret_key()).await;
    desktop.enable(vec![feature::ACCESS.into(), feature::CURSOR_IN.into()], None);
    let phone = phone(generate_secret_key()).await;
    phone.set_cursor_in_enabled(true);
    // Antes de conectar: vale y queda recordado para el saludo.
    assert!(phone.send_display(1080, 2400));
    let (tx, mut events) = unbounded_channel();
    phone.connect(Target::from_ticket(&desktop.pairing_ticket().await).unwrap(), tx);
    approve(&desktop, &mut desk_events).await;
    next(&mut events, "conectado", |e| matches!(e, PhoneEvent::Status(LinkStatus::Connected { .. }))).await;
    next(&mut desk_events, "conectado en el PC", |e| matches!(e, DesktopEvent::Connected { .. })).await;

    let got = next(&mut desk_events, "tamaño al conectar", |e| matches!(e, DesktopEvent::PhoneDisplay { .. })).await;
    assert!(matches!(&got, DesktopEvent::PhoneDisplay { width: 1080, height: 2400, .. }), "{got:?}");

    // Al girar, el nuevo tamaño reemplaza al anterior.
    assert!(phone.send_display(2400, 1080));
    let got = next(&mut desk_events, "tamaño girado", |e| matches!(e, DesktopEvent::PhoneDisplay { .. })).await;
    assert!(matches!(&got, DesktopEvent::PhoneDisplay { width: 2400, height: 1080, .. }), "{got:?}");

    // Fuera de rango no sale ni reemplaza.
    assert!(!phone.send_display(63, 1080));
    assert!(!phone.send_display(1080, 16385));
    let nada = tokio::time::timeout(Duration::from_millis(400), async {
        loop {
            match desk_events.recv().await {
                Some(e @ DesktopEvent::PhoneDisplay { .. }) => panic!("llegó un tamaño que no debía: {e:?}"),
                Some(_) => continue,
                None => return,
            }
        }
    })
    .await;
    assert!(nada.is_err());

    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn un_pc_viejo_no_recibe_el_cursor_ni_el_display_y_la_sesion_sigue() {
    use atic_sync::{CursorLeft, InputEvent};
    // Un PC sin prender nada es como el de antes: no conoce los mensajes nuevos.
    let (desktop, _desk_events, phone, mut events, device) = paired_pair().await;
    let id = desktop.id();
    phone.set_cursor_in_enabled(true);
    assert!(phone.send_display(1080, 2400));
    assert!(!phone.cursor_left(&id, CursorLeft::Local));
    assert!(!desktop.cursor_enter(&device, 0.5, 0.5));
    assert!(!desktop.cursor_leave(&device));
    assert!(!desktop.cursor_input(&device, InputEvent::Move { dx: 1.0, dy: 0.0 }));
    // Lo de siempre sigue andando.
    assert!(phone.command(&id, atic_sync::PcCommand::MediaToggle));
    sin_entrada_de_cursor(&mut events).await;
    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_un_celular_viejo_el_pc_no_le_manda_el_cursor() {
    use atic_sync::proto::{read_frame, write_frame, ToDesktop, ToPhone, ALPN};
    use atic_sync::feature;
    // Un celular de antes, a mano: saluda sin `cursor_in` y no conoce el mensaje.
    let key = iroh::SecretKey::generate();
    let (desktop, mut desk_events) = desktop(vec![key.public().to_string()], generate_secret_key()).await;
    desktop.enable(vec![feature::ACCESS.into(), feature::CURSOR_IN.into()], None);
    let ticket = atic_sync::ticket::PairingTicket::decode(&desktop.pairing_ticket().await).unwrap();
    let endpoint = iroh::Endpoint::builder(iroh::endpoint::presets::N0).secret_key(key).bind().await.unwrap();
    let conn = endpoint.connect(ticket.addr, ALPN).await.unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    write_frame(&mut send, &ToDesktop::Hello { device_name: "Celular viejo".into(), features: vec![feature::FILES.into()], install_id: None }).await.unwrap();
    let welcome: ToPhone = read_frame(&mut recv).await.unwrap().unwrap();
    assert!(matches!(welcome, ToPhone::Welcome { .. }));
    let DesktopEvent::Connected { device_id, .. } = next(&mut desk_events, "conectado en el PC", |e| matches!(e, DesktopEvent::Connected { .. })).await else {
        unreachable!()
    };
    for _ in 0..3 {
        let _: ToPhone = read_frame(&mut recv).await.unwrap().unwrap();
    }
    assert!(!desktop.cursor_enter(&device_id, 0.5, 0.5));
    assert!(!desktop.cursor_leave(&device_id));
    assert!(!desktop.cursor_input(&device_id, atic_sync::InputEvent::Move { dx: 1.0, dy: 0.0 }));
    let nada = tokio::time::timeout(Duration::from_millis(500), read_frame::<_, ToPhone>(&mut recv)).await;
    assert!(nada.is_err(), "llegó algo que no debía: {nada:?}");
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cortar_la_sesion_estando_adentro_emite_cursor_leave() {
    // Cortando desde el celular (`disconnect` aborta la tarea de la sesión).
    let (desktop, _desk_events, phone, mut events, device) = cursor_ready().await;
    assert!(desktop.cursor_enter(&device, 0.5, 0.5));
    next(&mut events, "cursor adentro", |e| matches!(e, PhoneEvent::CursorEnter { .. })).await;
    phone.disconnect(&desktop.id());
    next(&mut events, "cursor afuera al desconectar", |e| matches!(e, PhoneEvent::CursorLeave)).await;
    phone.shutdown().await;
    desktop.shutdown().await;

    // Cortando desde el PC (la sesión termina y el celular se entera solo).
    let (desktop, _desk_events, phone, mut events, device) = cursor_ready().await;
    assert!(desktop.cursor_enter(&device, 0.5, 0.5));
    next(&mut events, "cursor adentro", |e| matches!(e, PhoneEvent::CursorEnter { .. })).await;
    desktop.shutdown().await;
    next(&mut events, "cursor afuera al cortar el PC", |e| matches!(e, PhoneEvent::CursorLeave)).await;
    phone.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn el_celular_lista_y_ejecuta_acciones_con_su_funcion() {
    use atic_sync::{desktop::PhoneRequest, feature, ActionInfo, MAX_ACTION_INPUT_BYTES, MAX_ACTION_RESULT_BYTES};
    let (desktop, mut desk_events, phone, mut events, device) = paired_pair().await;

    // Sin la función en el PC, no sale nada.
    assert!(!phone.list_actions(&desktop.id(), "r0".into()));
    assert!(!phone.run_action(&desktop.id(), "r0".into(), "tasks.add".into(), "{}".into()));

    desktop.enable(vec![feature::ACCESS.into(), feature::ACTIONS.into()], None);
    next(&mut events, "acciones prendidas en el PC", |e| {
        matches!(e, PhoneEvent::Status(LinkStatus::Connected { features, .. }) if features.iter().any(|f| f == feature::ACTIONS))
    })
    .await;

    // Validaciones locales en el celular.
    assert!(!phone.list_actions(&desktop.id(), String::new()));
    assert!(!phone.run_action(&desktop.id(), "r1".into(), String::new(), "{}".into()));
    assert!(!phone.run_action(&desktop.id(), "r1".into(), "tasks.add".into(), "x".repeat(MAX_ACTION_INPUT_BYTES + 1)));

    // Listar acciones.
    assert!(phone.list_actions(&desktop.id(), "list-1".into()));
    let got = next(&mut desk_events, "pedido de lista", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::ListActions { .. }, .. })).await;
    assert_eq!(got, DesktopEvent::Phone { device_id: device.clone(), request: PhoneRequest::ListActions { req_id: "list-1".into() } });
    let info = ActionInfo {
        id: "tasks.add".into(),
        title: "Agregar tarea".into(),
        description: "Crea una tarea".into(),
        risk: "act".into(),
        available: true,
        reason: None,
        input: r#"{"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}"#.into(),
    };
    assert!(desktop.send_actions(&device, "list-1".into(), vec![info.clone()]));
    let got = next(&mut events, "lista de acciones", |e| matches!(e, PhoneEvent::Actions { .. })).await;
    assert_eq!(got, PhoneEvent::Actions { req_id: "list-1".into(), actions: vec![info] });

    // Ejecutar acción con resultado OK.
    assert!(phone.run_action(&desktop.id(), "run-1".into(), "tasks.add".into(), r#"{"text":"probar"}"#.into()));
    let got = next(&mut desk_events, "pedido de ejecutar", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::RunAction { .. }, .. })).await;
    assert_eq!(
        got,
        DesktopEvent::Phone {
            device_id: device.clone(),
            request: PhoneRequest::RunAction { req_id: "run-1".into(), id: "tasks.add".into(), input: r#"{"text":"probar"}"#.into() },
        }
    );
    assert!(desktop.send_action_result(&device, "run-1".into(), true, Some(r#"{"id":1}"#.into()), None, None));
    let got = next(&mut events, "resultado ok", |e| matches!(e, PhoneEvent::ActionResult { req_id, .. } if req_id == "run-1")).await;
    assert_eq!(got, PhoneEvent::ActionResult { req_id: "run-1".into(), ok: true, result: Some(r#"{"id":1}"#.into()), code: None, message: None });

    // Error normal y resultado demasiado grande (`too_large`).
    assert!(desktop.send_action_result(&device, "run-2".into(), false, None, Some("bad_request".into()), Some("falta «text»".into())));
    let got = next(&mut events, "resultado error", |e| matches!(e, PhoneEvent::ActionResult { req_id, .. } if req_id == "run-2")).await;
    assert_eq!(
        got,
        PhoneEvent::ActionResult { req_id: "run-2".into(), ok: false, result: None, code: Some("bad_request".into()), message: Some("falta «text»".into()) }
    );
    assert!(desktop.send_action_result(&device, "run-3".into(), true, Some("x".repeat(MAX_ACTION_RESULT_BYTES + 1)), None, None));
    let got = next(&mut events, "resultado muy grande", |e| matches!(e, PhoneEvent::ActionResult { req_id, .. } if req_id == "run-3")).await;
    assert!(matches!(got, PhoneEvent::ActionResult { ok: false, result: None, code: Some(c), .. } if c == "too_large"));

    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn archivos_por_ruta_comandos_y_avisos_del_agente() {
    use atic_sync::{desktop::{FetchedPath, PhoneRequest}, feature, AgentEntry, EntryKind, SlashCommand};
    let Linked { desktop, mut desk_events, phone, mut events, device, pc_inbox, .. } = linked_without(&[]).await;
    let id = desktop.id();
    let has = |e: &PhoneEvent, f: &str| matches!(e, PhoneEvent::Status(LinkStatus::Connected { features, .. }) if features.iter().any(|x| x == f));

    // Sin `chat_files` en el PC, el celular ni lo pide.
    assert!(!phone.fetch_path(&id, "a".into(), "/tmp/captura.png".into(), "p0".into()));
    let mut all = feature::all();
    all.push(feature::CHAT_FILES.into());
    desktop.enable(all, Some(pc_inbox));
    next(&mut events, "chat_files prendido", |e| has(e, feature::CHAT_FILES)).await;
    // Un campo fuera de tope tampoco sale.
    assert!(!phone.fetch_path(&id, "a".into(), String::new(), "p0".into()));
    assert!(!phone.fetch_path(&id, "a".into(), "/tmp/x.png".into(), String::new()));

    // Lo que el PC aprueba llega entero, con el `req_id` como id, y el PC se entera.
    let dir = temp_dir("ruta");
    let image = dir.join("captura.png");
    std::fs::write(&image, b"png de mentira").unwrap();
    assert!(phone.fetch_path(&id, "a".into(), "/tmp/captura.png".into(), "p1".into()));
    let got = next(&mut desk_events, "pedido de ruta", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::FetchPath { .. }, .. })).await;
    assert_eq!(
        got,
        DesktopEvent::Phone { device_id: device.clone(), request: PhoneRequest::FetchPath { agent_id: "a".into(), path: "/tmp/captura.png".into(), req_id: "p1".into() } }
    );
    assert!(desktop.answer_fetch_path(&device, "a".into(), "p1".into(), "/tmp/captura.png".into(), Ok(FetchedPath { path: image.clone(), size: 14 })));
    let got = next(&mut events, "resultado", |e| matches!(e, PhoneEvent::FetchResult { .. })).await;
    assert!(matches!(&got, PhoneEvent::FetchResult { req_id, ok: true, size: 14, name, mime, .. } if req_id == "p1" && name == "captura.png" && mime == "image/png"));
    let PhoneEvent::FileReceived { header, path } = next(&mut events, "archivo por ruta", |e| matches!(e, PhoneEvent::FileReceived { .. })).await else { unreachable!() };
    assert_eq!(header.id, "p1");
    assert_eq!(std::fs::read(&path).unwrap(), b"png de mentira");
    next(&mut desk_events, "aviso en el PC", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::FileFetched { error: None, rel_path, .. }, .. } if rel_path == "/tmp/captura.png")).await;

    // Lo que el PC rechaza vuelve con su motivo y no viaja nada.
    assert!(phone.fetch_path(&id, "a".into(), "~/.ssh/id_rsa".into(), "p2".into()));
    next(&mut desk_events, "otro pedido", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::FetchPath { .. }, .. })).await;
    assert!(desktop.answer_fetch_path(&device, "a".into(), "p2".into(), "~/.ssh/id_rsa".into(), Err("Ese archivo no se puede compartir.".into())));
    let got = next(&mut events, "rechazo", |e| matches!(e, PhoneEvent::FetchResult { req_id, .. } if req_id == "p2")).await;
    assert!(matches!(got, PhoneEvent::FetchResult { ok: false, reason: Some(r), .. } if r == "Ese archivo no se puede compartir."));

    // Los comandos salen sin repetir y sin la barra.
    assert!(!phone.list_commands(&id, "a".into(), String::new()));
    assert!(phone.list_commands(&id, "a".into(), "c1".into()));
    let got = next(&mut desk_events, "pedido de comandos", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::ListCommands { .. }, .. })).await;
    assert_eq!(got, DesktopEvent::Phone { device_id: device.clone(), request: PhoneRequest::ListCommands { agent_id: "a".into(), req_id: "c1".into() } });
    let command = |name: &str, description: &str| SlashCommand { name: name.into(), description: description.into() };
    assert!(desktop.send_commands(&device, "c1".into(), vec![command("/review", "Revisa"), command("review", "repetido"), command("compact", "")]));
    let got = next(&mut events, "comandos", |e| matches!(e, PhoneEvent::Commands { .. })).await;
    assert_eq!(got, PhoneEvent::Commands { req_id: "c1".into(), commands: vec![command("review", "Revisa"), command("compact", "")] });

    // El celular anuncia que entiende avisos y errores: le llegan.
    let entries = vec![
        AgentEntry { kind: EntryKind::Notice, text: "Cambiado a Opus".into(), images: vec![], tool: None },
        AgentEntry { kind: EntryKind::Error, text: "Sin sesión".into(), images: vec![], tool: None },
    ];
    assert!(desktop.agent_entries(&device, "a".into(), entries.clone(), true));
    let got = next(&mut events, "avisos", |e| matches!(e, PhoneEvent::AgentEntries { .. })).await;
    assert_eq!(got, PhoneEvent::AgentEntries { agent_id: "a".into(), entries, reset: true });

    phone.shutdown().await;
    desktop.shutdown().await;
}

/// Las operaciones con nombre, los avisos sueltos y la conversación por parches, de punta a
/// punta: solo sale lo que el PC anunció, y lo que no permite vuelve con su código.
#[tokio::test(flavor = "multi_thread")]
async fn operaciones_y_parches_de_la_conversacion() {
    use atic_sync::{desktop::PhoneRequest, feature, op_feature, AgentEntry, ChatPatch, EntryKey, EntryKind, KeyedEntry, MAX_CHAT_PAGE, MAX_CODE_RESULT};
    let Linked { desktop, mut desk_events, phone, mut events, device, pc_inbox, .. } = linked_without(&[]).await;
    let id = desktop.id();
    let has = |e: &PhoneEvent, f: &str| matches!(e, PhoneEvent::Status(LinkStatus::Connected { features, .. }) if features.iter().any(|x| x == f));

    // Sin `op:git.status` anunciada, ni sale.
    assert!(!phone.code_op(&id, "o0".into(), "git.status".into(), "{}".into()));
    let mut all = feature::all();
    all.push(op_feature("git.status"));
    desktop.enable(all, Some(pc_inbox));
    next(&mut events, "operación prendida", |e| has(e, "op:git.status")).await;
    assert!(!phone.code_op(&id, String::new(), "git.status".into(), "{}".into()));
    assert!(!phone.code_op(&id, "o0".into(), "Git Status".into(), "{}".into()));

    assert!(phone.code_op(&id, "o1".into(), "git.status".into(), r#"{"agentId":"a"}"#.into()));
    let got = next(&mut desk_events, "operación", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::CodeOp { .. }, .. })).await;
    assert_eq!(got, DesktopEvent::Phone { device_id: device.clone(), request: PhoneRequest::CodeOp { req_id: "o1".into(), op: "git.status".into(), input: r#"{"agentId":"a"}"#.into() } });
    assert!(desktop.reply_op(&device, "o1".into(), Ok(r#"{"branch":"main"}"#.into())));
    let got = next(&mut events, "respuesta", |e| matches!(e, PhoneEvent::CodeReply { .. })).await;
    assert_eq!(got, PhoneEvent::CodeReply { req_id: "o1".into(), ok: true, result: Some(r#"{"branch":"main"}"#.into()), code: None, message: None });
    // Una respuesta que no cabe avisa, no corta la sesión.
    assert!(desktop.reply_op(&device, "o2".into(), Ok("x".repeat(MAX_CODE_RESULT + 1))));
    let got = next(&mut events, "demasiado grande", |e| matches!(e, PhoneEvent::CodeReply { .. })).await;
    assert!(matches!(got, PhoneEvent::CodeReply { ok: false, code: Some(code), .. } if code == "too_large"));
    assert_eq!(desktop.push_code("sessions.marks", "{}"), 1);
    let got = next(&mut events, "aviso suelto", |e| matches!(e, PhoneEvent::CodePush { .. })).await;
    assert_eq!(got, PhoneEvent::CodePush { topic: "sessions.marks".into(), payload: "{}".into() });

    // Un parche con más texto del que cabe: de cero pierde lo más viejo y lo dice; sin
    // `reset` no sale, para no dejar un hueco.
    let entry = |seq: u64, text: String| KeyedEntry { key: EntryKey { seq, part: 0 }, entry: AgentEntry { kind: EntryKind::Assistant, text, images: vec![], tool: None } };
    let many: Vec<KeyedEntry> = (0..60).map(|seq| entry(seq, "a".repeat(32 * 1024))).collect();
    let patch = ChatPatch { agent_id: "a".into(), epoch: "e1".into(), rev: 1, reset: true, entries: many.clone(), queued: Some(vec![]), ..Default::default() };
    assert!(desktop.send_chat_patch(&device, patch.clone()));
    let PhoneEvent::ChatPatch { patch: got } = next(&mut events, "parche", |e| matches!(e, PhoneEvent::ChatPatch { .. })).await else { unreachable!() };
    assert!(got.older && got.entries.len() < 60);
    assert_eq!(got.entries.last(), many.last());
    assert!(!desktop.send_chat_patch(&device, ChatPatch { reset: false, rev: 2, ..patch }));

    // Lo anterior, por páginas.
    let before = got.entries.first().map(|e| e.key);
    assert!(phone.chat_history(&id, "a".into(), "h1".into(), before, 0));
    let got = next(&mut desk_events, "historial", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::ChatHistory { .. }, .. })).await;
    assert_eq!(got, DesktopEvent::Phone { device_id: device.clone(), request: PhoneRequest::ChatHistory { agent_id: "a".into(), req_id: "h1".into(), before, limit: MAX_CHAT_PAGE as u32 } });
    assert!(desktop.send_chat_page(&device, "a".into(), "h1".into(), "e1".into(), Ok((vec![entry(0, "hola".into())], false))));
    let got = next(&mut events, "página", |e| matches!(e, PhoneEvent::ChatPage { .. })).await;
    assert_eq!(got, PhoneEvent::ChatPage { agent_id: "a".into(), req_id: "h1".into(), epoch: "e1".into(), entries: vec![entry(0, "hola".into())], older: false, error: None });

    phone.shutdown().await;
    desktop.shutdown().await;
}

/// Los archivos a medias de `dir`, con lo que llevan.
fn partials(dir: &std::path::Path) -> Vec<u64> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
        .filter_map(|e| e.metadata().ok().map(|m| m.len()))
        .collect()
}

/// Lo que hace falta que haya llegado para cortar a la mitad.
const HALF: u64 = 2 << 20;
/// Bastante más que lo que puede ir en vuelo: no alcanza a terminar antes del corte.
const BIG: u32 = 48 << 20;

/// El mismo celular se vuelve a conectar al PC.
async fn reconnect(l: &mut Linked) {
    l.phone.connect(Target::Known(l.paired.clone()), l.tx.clone());
    next(&mut l.events, "conectado de nuevo", |e| matches!(e, PhoneEvent::Status(LinkStatus::Connected { .. }))).await;
    next(&mut l.desk_events, "conectado de nuevo en el PC", |e| matches!(e, DesktopEvent::Connected { .. })).await;
}

/// El PC manda `file` y el celular lo acepta; corre `during` cuando ya llegó la mitad
/// ([`HALF`]). Devuelve cómo terminó para el PC y el id del envío.
async fn push_and_interrupt(l: &mut Linked, file: &std::path::Path, during: impl FnOnce(&Phone, &str)) -> (anyhow::Result<()>, String) {
    let id = l.desktop.id();
    let Linked { desktop, phone, events, device, .. } = l;
    tokio::join!(desktop.send_file(device, file, "application/octet-stream".into(), atic_sync::FileKind::File, None), async {
        let header = offered(events).await;
        assert!(phone.answer_file(&id, &header.id, true));
        next(events, "a medias", |e| matches!(e, PhoneEvent::FileReceiving { received, .. } if *received >= HALF)).await;
        during(phone, &header.id);
        header.id
    })
}

/// El PC manda `file` entero; devuelve desde qué byte siguió y dónde quedó.
async fn push_again(l: &mut Linked, file: &std::path::Path) -> (u64, std::path::PathBuf) {
    let id = l.desktop.id();
    let Linked { desktop, phone, events, device, .. } = l;
    let (sent, done) = tokio::join!(desktop.send_file(device, file, "application/octet-stream".into(), atic_sync::FileKind::File, None), async {
        let header = offered(events).await;
        assert!(phone.answer_file(&id, &header.id, true));
        let PhoneEvent::FileReceiving { received: from, .. } = next(events, "avance", |e| matches!(e, PhoneEvent::FileReceiving { .. })).await else {
            unreachable!()
        };
        let PhoneEvent::FileReceived { path, .. } = next(events, "entero", |e| matches!(e, PhoneEvent::FileReceived { .. })).await else {
            unreachable!()
        };
        (from, path)
    });
    sent.unwrap();
    done
}

struct Cut {
    received: u64,
    resumable: bool,
    canceled: bool,
}

async fn cut_download(events: &mut UnboundedReceiver<PhoneEvent>) -> Cut {
    let PhoneEvent::FileReceiveFailed { received, total, resumable, canceled, .. } =
        next(events, "bajada cortada", |e| matches!(e, PhoneEvent::FileReceiveFailed { .. })).await
    else {
        unreachable!()
    };
    // Cancelado antes de que el PC conteste, el total todavía no se sabe (0).
    assert!(received < total || (received, total) == (0, 0), "{received} de {total}");
    Cut { received, resumable, canceled }
}

#[tokio::test(flavor = "multi_thread")]
async fn una_bajada_cortada_sigue_donde_iba() {
    let mut l = linked_without(&[]).await;
    let id = l.desktop.id();
    let (file, bytes) = sample_file("bajada", BIG);
    let (sent, _) = push_and_interrupt(&mut l, &file, |phone, _| phone.disconnect(&id)).await;
    assert!(sent.is_err());
    let cut = cut_download(&mut l.events).await;
    assert!(cut.resumable && !cut.canceled && cut.received >= HALF);
    assert_eq!(partials(&l.phone_inbox), [cut.received]);

    reconnect(&mut l).await;
    let (from, path) = push_again(&mut l, &file).await;
    assert_eq!(from, cut.received);
    assert!(std::fs::read(&path).unwrap() == bytes);
    // El parcial pasó a ser el archivo.
    assert_eq!((files_in(&l.phone_inbox), path.file_name().unwrap().to_str().unwrap()), (1, "informe.bin"));
    l.phone.shutdown().await;
    l.desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn un_envio_cortado_sigue_donde_iba() {
    use atic_sync::{desktop::PhoneRequest, FileKind};
    let mut l = linked_without(&[]).await;
    let id = l.desktop.id();
    let (file, bytes) = sample_file("envio", BIG);
    let send = |phone: &Phone| phone.send_file(&id, &file, "informe.bin".into(), "application/octet-stream".into(), FileKind::File, None);
    let first = send(&l.phone).unwrap();
    wait_partial(&l.pc_inbox, HALF).await;
    l.phone.disconnect(&id);
    next(&mut l.events, "envío cortado", |e| matches!(e, PhoneEvent::FileFailed { id, .. } if *id == first)).await;

    reconnect(&mut l).await;
    let kept = partials(&l.pc_inbox);
    assert!(kept.len() == 1 && kept[0] >= HALF && kept[0] < u64::from(BIG), "{kept:?}");
    let second = send(&l.phone).unwrap();
    let PhoneEvent::FileProgress { sent: from, .. } = next(&mut l.events, "avance", |e| matches!(e, PhoneEvent::FileProgress { id, .. } if *id == second)).await else {
        unreachable!()
    };
    assert!(from >= kept[0], "{from} < {}", kept[0]);
    let DesktopEvent::Phone { request: PhoneRequest::File { path, .. }, .. } =
        next(&mut l.desk_events, "archivo en el PC", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::File { .. }, .. })).await
    else {
        unreachable!()
    };
    assert!(std::fs::read(&path).unwrap() == bytes);
    assert_eq!(files_in(&l.pc_inbox), 1);
    l.phone.shutdown().await;
    l.desktop.shutdown().await;
}

/// Espera a que haya un parcial de al menos `len` bytes en `dir`.
async fn wait_partial(dir: &std::path::Path, len: u64) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !partials(dir).iter().any(|have| *have >= len) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("no llegó nada");
}

#[tokio::test(flavor = "multi_thread")]
async fn con_un_equipo_sin_reanudar_lo_cortado_se_bota() {
    let mut l = linked_without(&[atic_sync::feature::FILE_RESUME]).await;
    let id = l.desktop.id();
    let (file, bytes) = sample_file("sin-reanudar", BIG);
    let (sent, _) = push_and_interrupt(&mut l, &file, |phone, _| phone.disconnect(&id)).await;
    assert!(sent.is_err());
    let cut = cut_download(&mut l.events).await;
    assert!(!cut.resumable && !cut.canceled);
    assert_eq!(files_in(&l.phone_inbox), 0);

    reconnect(&mut l).await;
    let (from, path) = push_again(&mut l, &file).await;
    assert_eq!(from, 0);
    assert!(std::fs::read(&path).unwrap() == bytes);
    l.phone.shutdown().await;
    l.desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn si_el_archivo_cambio_se_parte_de_cero() {
    let mut l = linked_without(&[]).await;
    let id = l.desktop.id();
    let (file, _) = sample_file("cambiado", BIG);
    push_and_interrupt(&mut l, &file, |phone, _| phone.disconnect(&id)).await.0.unwrap_err();
    cut_download(&mut l.events).await;
    // Mismo nombre y tamaño, otro contenido: solo la fecha lo delata.
    let other: Vec<u8> = (0..BIG).map(|i| (i % 13) as u8).collect();
    std::fs::write(&file, &other).unwrap();

    reconnect(&mut l).await;
    let (from, path) = push_again(&mut l, &file).await;
    assert_eq!(from, 0);
    assert!(std::fs::read(&path).unwrap() == other);
    // Lo de la versión anterior queda hasta que se venza.
    assert_eq!(partials(&l.phone_inbox).len(), 1);
    l.phone.shutdown().await;
    l.desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn se_cancela_una_bajada_y_un_envio() {
    use atic_sync::FileKind;
    let mut l = linked_without(&[]).await;
    let id = l.desktop.id();
    let (file, bytes) = sample_file("cancelado", BIG);
    assert!(!l.phone.cancel_file(&id, "no-existe"));

    let (sent, _) = push_and_interrupt(&mut l, &file, |phone, file_id| assert!(phone.cancel_file(&id, file_id))).await;
    let error = format!("{:#}", sent.unwrap_err());
    assert!(error.contains("canceló"), "{error}");
    let cut = cut_download(&mut l.events).await;
    assert!(cut.canceled && cut.resumable);
    // La sesión sigue y, al pedirlo otra vez, parte de lo que ya estaba.
    let (from, path) = push_again(&mut l, &file).await;
    assert_eq!(from, cut.received);
    assert!(std::fs::read(&path).unwrap() == bytes);

    let sending = l.phone.send_file(&id, &file, "informe.bin".into(), "application/octet-stream".into(), FileKind::File, None).unwrap();
    wait_partial(&l.pc_inbox, HALF).await;
    assert!(l.phone.cancel_file(&id, &sending));
    let PhoneEvent::FileFailed { reason, .. } = next(&mut l.events, "envío cancelado", |e| matches!(e, PhoneEvent::FileFailed { id, .. } if *id == sending)).await else {
        unreachable!()
    };
    assert_eq!(reason, "Envío cancelado.");
    // Ya terminado, no hay qué cancelar.
    assert!(!l.phone.cancel_file(&id, &sending));
    l.phone.shutdown().await;
    l.desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn se_cancela_lo_pedido_que_todavia_no_llega() {
    let Linked { desktop, mut desk_events, phone, mut events, device, phone_inbox, .. } = linked_without(&[]).await;
    let id = desktop.id();
    let root = temp_dir("proyecto");
    std::fs::write(root.join("nota.txt"), b"hola").unwrap();
    assert!(desktop.send_changes(&device, "a".into(), &root, None, vec![changed("nota.txt", 4)]));
    next(&mut events, "cambios", |e| matches!(e, PhoneEvent::Changes { .. })).await;
    assert!(phone.fetch_file(&id, "a".into(), "nota.txt".into(), "r1".into()));
    assert!(phone.cancel_file(&id, "r1"));
    assert!(!phone.cancel_file(&id, "r1"));
    assert!(cut_download(&mut events).await.canceled);
    // El PC lo manda igual (ya iba en camino) y el celular no lo recibe.
    next(&mut desk_events, "el PC lo sabe", |e| {
        matches!(e, DesktopEvent::Phone { request: atic_sync::desktop::PhoneRequest::FileFetched { error: Some(_), .. }, .. })
    })
    .await;
    assert_eq!(files_in(&phone_inbox), 0);
    phone.shutdown().await;
    desktop.shutdown().await;
}

fn changed(rel_path: &str, size: u64) -> atic_sync::ChangedFile {
    atic_sync::ChangedFile {
        rel_path: rel_path.into(),
        status: "M".into(),
        added: 1,
        removed: 0,
        size,
        mime: "text/plain".into(),
        binary: false,
        ignored: false,
        blocked: false,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn lo_ofrecido_se_conserva_al_reconectar() {
    let mut l = linked_without(&[]).await;
    let id = l.desktop.id();
    let root = temp_dir("proyecto");
    std::fs::write(root.join("nota.txt"), b"hola").unwrap();
    std::fs::write(root.join("otra.txt"), b"no se mostro").unwrap();
    assert!(l.desktop.send_changes(&l.device, "a".into(), &root, None, vec![changed("nota.txt", 4)]));
    next(&mut l.events, "cambios", |e| matches!(e, PhoneEvent::Changes { .. })).await;
    l.phone.disconnect(&id);
    next(&mut l.desk_events, "se fue", |e| matches!(e, DesktopEvent::Disconnected { .. })).await;

    reconnect(&mut l).await;
    assert!(l.phone.fetch_file(&id, "a".into(), "nota.txt".into(), "r1".into()));
    next(&mut l.events, "llega sin recargar la lista", |e| matches!(e, PhoneEvent::FileReceived { header, .. } if header.id == "r1")).await;
    // Y no puede ver más que antes.
    assert!(l.phone.fetch_file(&id, "a".into(), "otra.txt".into(), "r2".into()));
    next(&mut l.events, "lo que no se mostró, no", |e| matches!(e, PhoneEvent::FetchResult { req_id, ok: false, .. } if req_id == "r2")).await;
    l.phone.shutdown().await;
    l.desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn un_envio_a_un_pc_que_no_contesta_ofrecimientos_tambien_se_cancela() {
    let Linked { desktop, phone, mut events, pc_inbox, .. } = linked_without(&[atic_sync::feature::FILE_OFFER]).await;
    let id = desktop.id();
    let (file, _) = sample_file("de-corrido", BIG);
    let sending = phone.send_file(&id, &file, "informe.bin".into(), String::new(), atic_sync::FileKind::File, None).unwrap();
    wait_partial(&pc_inbox, HALF).await;
    assert!(phone.cancel_file(&id, &sending));
    next(&mut events, "envío cancelado", |e| matches!(e, PhoneEvent::FileFailed { id, .. } if *id == sending)).await;
    // Sin reanudar, del otro lado no queda nada.
    tokio::time::timeout(Duration::from_secs(10), async {
        while files_in(&pc_inbox) != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("quedó el archivo a medias");
    phone.shutdown().await;
    desktop.shutdown().await;
}

/// Un archivo disperso: ocupa casi nada pero dice pesar el tope de Atic, más que lo
/// que le queda libre a cualquier disco donde esto corra.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn sin_espacio_no_viaja_nada() {
    use atic_sync::{FileKind, SendRefused};
    let Linked { desktop, phone, mut events, device, pc_inbox, phone_inbox, .. } = linked_without(&[]).await;
    let id = desktop.id();
    let file = temp_dir("enorme").join("enorme.bin");
    std::fs::File::create(&file).unwrap().set_len(atic_sync::MAX_FILE_BYTES).unwrap();

    let sent = desktop.send_file(&device, &file, "application/octet-stream".into(), FileKind::File, None).await;
    assert_eq!(refused(sent), SendRefused::TooLarge);
    let sending = phone.send_file(&id, &file, "enorme.bin".into(), "application/octet-stream".into(), FileKind::File, None).unwrap();
    let PhoneEvent::FileFailed { reason, .. } = next(&mut events, "no cabe en el PC", |e| matches!(e, PhoneEvent::FileFailed { id, .. } if *id == sending)).await else {
        unreachable!()
    };
    assert!(reason.contains("demasiado grande"), "{reason}");
    assert_eq!((files_in(&pc_inbox), files_in(&phone_inbox)), (0, 0));
    std::fs::remove_file(&file).unwrap();
    phone.shutdown().await;
    desktop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn las_respuestas_no_se_pierden_aunque_se_junten() {
    let Linked { desktop, phone, mut events, device, .. } = linked_without(&[]).await;
    // Una grande que se demora en salir y, detrás, muchas más que las que antes se
    // guardaban (128) antes de empezar a botarlas.
    assert!(desktop.reply_op(&device, "grande".into(), Ok("x".repeat(atic_sync::MAX_CODE_RESULT))));
    for i in 0..600 {
        assert!(desktop.reply_op(&device, format!("o{i}"), Ok("{}".into())));
    }
    for want in std::iter::once("grande".to_string()).chain((0..600).map(|i| format!("o{i}"))) {
        let PhoneEvent::CodeReply { req_id, ok, .. } = next(&mut events, &want, |e| matches!(e, PhoneEvent::CodeReply { .. })).await else {
            unreachable!()
        };
        assert_eq!((req_id, ok), (want, true));
    }
    phone.shutdown().await;
    desktop.shutdown().await;
}

/// Cuánto rinde mandar un archivo grande en este equipo, para ajustar el tamaño de
/// los trozos y las ventanas de QUIC: `cargo test -p atic-sync --test link mide_ -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "es una medición, no una prueba"]
async fn mide_el_envio_de_un_archivo_grande() {
    use atic_sync::{desktop::PhoneRequest, FileKind};
    const LEN: u32 = 512 << 20;
    let mut l = linked_without(&[]).await;
    let id = l.desktop.id();
    let (file, _) = sample_file("medida", LEN);
    let mib = f64::from(LEN >> 20);
    let start = std::time::Instant::now();
    push_again(&mut l, &file).await;
    println!("PC → celular: {:.0} MB/s", mib / start.elapsed().as_secs_f64());
    let start = std::time::Instant::now();
    l.phone.send_file(&id, &file, "medida.bin".into(), String::new(), FileKind::File, None).unwrap();
    next(&mut l.desk_events, "archivo", |e| matches!(e, DesktopEvent::Phone { request: PhoneRequest::File { .. }, .. })).await;
    println!("celular → PC: {:.0} MB/s", mib / start.elapsed().as_secs_f64());
    let _ = std::fs::remove_dir_all(&l.pc_inbox);
    let _ = std::fs::remove_dir_all(&l.phone_inbox);
    let _ = std::fs::remove_file(&file);
    l.phone.shutdown().await;
    l.desktop.shutdown().await;
}
