//! La pill como app de macOS: sin ícono en el Dock mientras solo está el
//! notch (como cualquier utilidad de la barra de menús) y con él cuando hay
//! una ventana normal abierta (Atic Code, Ajustes, Reuniones, el Espacio),
//! así aparece en Cmd+Tab y en Mission Control. El ícono lleva una insignia
//! según la ventana de adelante (Atic Code, Reuniones o Ajustes), para saber
//! cuál es.

use std::sync::atomic::{AtomicIsize, AtomicU8, Ordering};

use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send};
use objc2_foundation::{NSArray, NSData, NSPoint, NSRect, NSSize, NSString};

/// `NSApplicationActivationPolicy`: 0 normal, 1 accesorio.
const REGULAR: isize = 0;
const ACCESSORY: isize = 1;

static POLICY: AtomicIsize = AtomicIsize::new(-1);
/// La insignia puesta en el ícono (`Badge as u8`; 255: ninguna aún).
static BADGE: AtomicU8 = AtomicU8::new(255);

/// Qué ventana está adelante, para la insignia del ícono.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Badge {
    None = 0,
    Code = 1,
    Meetings = 2,
    Settings = 3,
}

/// Revisa cada segundo si hay ventanas normales y ajusta el Dock. Solo lee lo que
/// AppKit ya sabe en el proceso: nada le pregunta a WindowServer en reposo.
pub fn start() {
    // `Atic Code.app`: una app normal con su ícono fijo, el de Atic con la insignia
    // del código. Se pone una vez y un segundo después, no aquí: el ícono puesto
    // antes de que termine de arrancar se pierde.
    if super::is_code_app() {
        let _ = std::thread::Builder::new().name("dock".into()).spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(1));
            super::main_thread::run(|| {
                apply(REGULAR);
                apply_badge(Badge::Code);
            });
        });
        return;
    }
    super::main_thread::run(|| apply(ACCESSORY));
    let _ = std::thread::Builder::new().name("dock".into()).spawn(|| loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
        super::main_thread::run(|| {
            let windows = normal_windows();
            apply(if windows.is_empty() { ACCESSORY } else { REGULAR });
            if !windows.is_empty() {
                apply_badge(front_badge(&windows));
            }
        });
    });
}

/// Pasa ya a app normal, antes de traer una ventana al frente: si el cambio
/// llegaba después (el sondeo de arriba), macOS mandaba la ventana recién
/// traída de vuelta detrás de la otra app. En el hilo principal.
pub(super) fn regular_now() {
    apply(REGULAR);
}

fn apply(policy: isize) {
    if POLICY.swap(policy, Ordering::Relaxed) == policy {
        return;
    }
    // SAFETY: en el hilo principal.
    unsafe {
        let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
        let _: Bool = msg_send![&app, setActivationPolicy: policy];
        if policy == REGULAR {
            // El ícono puesto antes de terminar de arrancar se pierde: se
            // repone cada vez que la pill entra al Dock.
            BADGE.store(255, Ordering::Relaxed);
            set_icon();
            // Al aparecer en el Dock, que la ventana nueva quede delante.
            #[allow(deprecated)]
            let _: () = msg_send![&app, activateIgnoringOtherApps: Bool::YES];
        }
    }
}

/// Las ventanas con título visibles (ni el overlay ni su vidrio).
fn normal_windows() -> Vec<Retained<AnyObject>> {
    // SAFETY: en el hilo principal; solo se leen las ventanas.
    unsafe {
        let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
        let windows: Retained<NSArray<AnyObject>> = msg_send![&app, windows];
        windows.iter().filter(|window| is_normal(window)).collect()
    }
}

fn is_normal(window: &AnyObject) -> bool {
    // SAFETY: en el hilo principal; solo se lee la ventana.
    unsafe {
        let visible: Bool = msg_send![window, isVisible];
        let mask: usize = msg_send![window, styleMask];
        let main: Bool = msg_send![window, canBecomeMainWindow];
        // `NSWindowStyleMaskTitled`.
        visible.as_bool() && mask & 1 != 0 && main.as_bool()
    }
}

/// Sin `.app`, el Dock mostraría el ícono genérico de un ejecutable.
fn set_icon() {
    if super::notify::bundled() {
        return;
    }
    let png = include_bytes!("../../../assets/app/dock.png");
    let data = NSData::with_bytes(png);
    // SAFETY: en el hilo principal; la imagen queda retenida por la app.
    unsafe {
        let image: Allocated<AnyObject> = msg_send![class!(NSImage), alloc];
        let image: Option<Retained<AnyObject>> = msg_send![image, initWithData: &*data];
        if let Some(image) = image {
            let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
            let _: () = msg_send![&app, setApplicationIconImage: &*image];
        }
    }
}

/// La insignia de la ventana de adelante. Se mira la principal (`mainWindow`) y no
/// `orderedWindows`, que consulta a WindowServer en cada llamada.
fn front_badge(windows: &[Retained<AnyObject>]) -> Badge {
    // SAFETY: en el hilo principal; solo se lee la ventana.
    let main: Option<Retained<AnyObject>> = unsafe {
        let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
        msg_send![&app, mainWindow]
    };
    let main = main.filter(|window| is_normal(window)).map(|window| badge_of(&window));
    let open: Vec<Badge> = windows.iter().map(|window| badge_of(window)).collect();
    choose_badge(main, BADGE.load(Ordering::Relaxed), &open)
}

/// Con la app inactiva no hay ventana principal: se queda la insignia puesta
/// (`shown`) mientras su ventana siga abierta y, si no, la de cualquiera.
fn choose_badge(main: Option<Badge>, shown: u8, open: &[Badge]) -> Badge {
    main.or_else(|| open.iter().copied().find(|badge| *badge as u8 == shown))
        .or_else(|| open.first().copied())
        .unwrap_or(Badge::None)
}

fn badge_of(window: &AnyObject) -> Badge {
    // SAFETY: en el hilo principal; solo se lee la ventana.
    let title: Option<Retained<NSString>> = unsafe { msg_send![window, title] };
    let title = title.map(|t| t.to_string()).unwrap_or_default();
    match title.as_str() {
        // La de Atic Code lleva delante el proyecto («atic — Atic Code»).
        t if t.ends_with("Atic Code") => Badge::Code,
        t if t == crate::i18n::t("pill.meetings.windowTitle") => Badge::Meetings,
        t if t == crate::i18n::t("pill.settings.windowTitle") => Badge::Settings,
        _ => Badge::None,
    }
}

fn apply_badge(badge: Badge) {
    if BADGE.swap(badge as u8, Ordering::Relaxed) == badge as u8 {
        return;
    }
    let symbol = match badge {
        Badge::None => {
            set_icon_or_default();
            return;
        }
        Badge::Code => "chevron.left.forwardslash.chevron.right",
        Badge::Meetings => "waveform",
        Badge::Settings => "gearshape.fill",
    };
    // SAFETY: en el hilo principal; las imágenes quedan retenidas por la app.
    unsafe {
        if let Some(image) = badged_icon(symbol) {
            let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
            let _: () = msg_send![&app, setApplicationIconImage: &*image];
        }
    }
}

/// Sin insignia: el de la `.app` (nil lo repone) o, suelta, el de siempre.
fn set_icon_or_default() {
    if super::notify::bundled() {
        // SAFETY: en el hilo principal.
        unsafe {
            let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
            let none: *const AnyObject = std::ptr::null();
            let _: () = msg_send![&app, setApplicationIconImage: none];
        }
    } else {
        set_icon();
    }
}

/// El ícono de Atic con un círculo blanco abajo a la derecha y el símbolo
/// del sistema `symbol` adentro.
unsafe fn badged_icon(symbol: &str) -> Option<Retained<AnyObject>> {
    let data = NSData::with_bytes(include_bytes!("../../../assets/app/dock.png"));
    let base: Allocated<AnyObject> = msg_send![class!(NSImage), alloc];
    let base: Retained<AnyObject> = msg_send![base, initWithData: &*data];
    let size = NSSize::new(512.0, 512.0);
    let out: Allocated<AnyObject> = msg_send![class!(NSImage), alloc];
    let out: Retained<AnyObject> = msg_send![out, initWithSize: size];
    let name = NSString::from_str(symbol);
    let none: *const AnyObject = std::ptr::null();
    let sym: Option<Retained<AnyObject>> = msg_send![class!(NSImage), imageWithSystemSymbolName: &*name, accessibilityDescription: none];
    let sym = sym?;
    // La parte visible del ícono deja aire alrededor (la grilla de macOS):
    // la insignia va en la esquina de esa parte.
    let d = 196.0;
    let circle = NSRect::new(NSPoint::new(512.0 - 56.0 - d, 40.0), NSSize::new(d, d));
    let config: Retained<AnyObject> = msg_send![class!(NSImageSymbolConfiguration), configurationWithPointSize: 92.0f64, weight: 0.4f64];
    let sym: Retained<AnyObject> = msg_send![&sym, imageWithSymbolConfiguration: &*config];
    let sym_size: NSSize = msg_send![&sym, size];

    let _: () = msg_send![&out, lockFocus];
    let all = NSRect::new(NSPoint::new(0.0, 0.0), size);
    let zero = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
    // `NSCompositingOperationSourceOver`.
    let _: () = msg_send![&base, drawInRect: all, fromRect: zero, operation: 2usize, fraction: 1.0f64];
    let white: Retained<AnyObject> = msg_send![class!(NSColor), whiteColor];
    let _: () = msg_send![&white, setFill];
    let oval: Retained<AnyObject> = msg_send![class!(NSBezierPath), bezierPathWithOvalInRect: circle];
    let _: () = msg_send![&oval, fill];
    let at = NSRect::new(
        NSPoint::new(circle.origin.x + (d - sym_size.width) / 2.0, circle.origin.y + (d - sym_size.height) / 2.0),
        sym_size,
    );
    let _: () = msg_send![&sym, drawInRect: at, fromRect: zero, operation: 2usize, fraction: 1.0f64];
    let _: () = msg_send![&out, unlockFocus];
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::{choose_badge, Badge};

    #[test]
    fn la_insignia_sigue_a_la_ventana_principal() {
        let open = [Badge::Code, Badge::Settings];
        assert_eq!(choose_badge(Some(Badge::Settings), Badge::Code as u8, &open), Badge::Settings);
    }

    #[test]
    fn con_la_app_inactiva_se_conserva_mientras_su_ventana_siga() {
        let open = [Badge::Code, Badge::Settings];
        assert_eq!(choose_badge(None, Badge::Settings as u8, &open), Badge::Settings);
        // Se cerró Ajustes: la de una que sigue abierta.
        assert_eq!(choose_badge(None, Badge::Settings as u8, &[Badge::Meetings]), Badge::Meetings);
        // Recién entrada al Dock (255) y sin ventana principal.
        assert_eq!(choose_badge(None, 255, &open), Badge::Code);
        assert_eq!(choose_badge(None, 255, &[]), Badge::None);
    }
}
