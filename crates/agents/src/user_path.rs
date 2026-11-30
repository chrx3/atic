//! Agregar la carpeta de un agente al PATH del usuario, de forma persistente y
//! reversible, siempre con confirmación explícita.
//!
//! Por qué existe: en Windows el instalador de OpenCode deja el ejecutable en
//! `%USERPROFILE%\.opencode\bin`, que no siempre queda en el PATH del usuario;
//! la consola de Atic suma esa carpeta a SU entorno (ver [`crate::exe`]), pero
//! la terminal del usuario sigue sin ver `opencode` hasta que la carpeta entra
//! al PATH persistido. Este módulo hace ese agregado (y lo deshace), sin tocar
//! nunca el PATH de máquina.
//!
//! Cómo se engancha en la UI (para quien edite `agents_tab.rs` u
//! `onboarding.rs`; este archivo es zona propia y no se reformatea nada de
//! esos):
//!
//! ```ignore
//! let dir = atic_agents::user_path::agent_exe_dir("opencode");
//! let falta = dir.as_deref().is_some_and(|d| !atic_agents::user_path::user_path_has(d));
//! // Si `falta`, mostrar el botón `t("pill.code.agentsTab.addToPath")`, que abre
//! // una confirmación con `tf("pill.code.agentsTab.addToPathConfirm",
//! //   &[("dir", &dir), ("target", &atic_agents::user_path::user_path_target_desc())])`;
//! // al confirmar, `atic_agents::user_path::persist_agent_dir("opencode")`.
//! ```
//!
//! Las pruebas nunca tocan el registro, el PATH ni los archivos reales del
//! usuario: la lógica pura recibe el contenido como parámetro y el archivo de
//! perfil también se pasa como parámetro (se prueba con uno temporal).

use std::path::{Path, PathBuf};

/// Lo que pasó al persistir la carpeta de un agente.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersistOutcome {
    /// Entró al PATH del usuario.
    Added,
    /// Ya estaba: no se escribió nada.
    AlreadyThere,
}

/// La carpeta donde vive el ejecutable de `cli` (la que habría que agregar al
/// PATH), o `None` si no está instalado.
pub fn agent_exe_dir(cli: &str) -> Option<PathBuf> {
    exe_dir_with(cli, crate::exe::resolve)
}

/// Como [`agent_exe_dir`], con el resolvedor inyectado: para probar sin
/// depender de lo instalado en la máquina.
fn exe_dir_with(cli: &str, resolve: impl Fn(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    let path = resolve(cli)?;
    // Un `.cmd` no sirve sin su intérprete, pero su carpeta es la misma que
    // hay que agregar al PATH: vale igual.
    path.parent().map(Path::to_path_buf)
}

/// Si la carpeta ya está en el PATH persistido del usuario (el registro en
/// Windows, `~/.zprofile` en macOS). No mira el PATH del proceso: la consola
/// de Atic ya lo ve por su entorno propio; esto es para decidir si ofrecer el
/// botón.
pub fn user_path_has(dir: &Path) -> bool {
    #[cfg(windows)]
    {
        read_user_path_raw()
            .map(|(value, _)| crate::exe::dir_in_path(&split_user_value(&value), dir, true))
            .unwrap_or(false)
    }
    #[cfg(target_os = "macos")]
    {
        default_profile()
            .and_then(|profile| std::fs::read_to_string(profile).ok())
            .is_some_and(|content| profile_has(&content, &dir_string(dir)))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = dir;
        false
    }
}

/// Dónde se escribe, para mostrarlo en la confirmación («HKCU\Environment» en
/// Windows, `~/.zprofile` en macOS).
pub fn user_path_target_desc() -> String {
    #[cfg(windows)]
    {
        "HKCU\\Environment (PATH de usuario)".to_string()
    }
    #[cfg(not(windows))]
    {
        default_profile().map(|p| p.display().to_string()).unwrap_or_else(|| "~/.zprofile".to_string())
    }
}

/// Agrega al PATH del usuario la carpeta donde vive `cli`. `Err` si no está
/// instalado, si la plataforma no sabe persistirlo o si no se pudo escribir.
pub fn persist_agent_dir(cli: &str) -> Result<PersistOutcome, String> {
    let Some(dir) = agent_exe_dir(cli) else {
        return Err(format!("{cli} no está instalado"));
    };
    if persist_dir(&dir)? {
        Ok(PersistOutcome::Added)
    } else {
        Ok(PersistOutcome::AlreadyThere)
    }
}

/// Quita del PATH del usuario la carpeta donde vive `cli`. Devuelve si cambió
/// algo. `Err` igual que [`persist_agent_dir`].
pub fn unpersist_agent_dir(cli: &str) -> Result<bool, String> {
    let Some(dir) = agent_exe_dir(cli) else {
        return Err(format!("{cli} no está instalado"));
    };
    unpersist_dir(&dir)
}

#[cfg(windows)]
fn persist_dir(dir: &Path) -> Result<bool, String> {
    let (current, reg_type) = read_user_path_raw().unwrap_or_default();
    let Some(next) = append_to_path_value(&current, &dir_string(dir), ';', true)? else {
        return Ok(false);
    };
    write_user_path_raw(&next, reg_type)?;
    notify_environment_change();
    Ok(true)
}

#[cfg(target_os = "macos")]
fn persist_dir(dir: &Path) -> Result<bool, String> {
    let Some(profile) = default_profile() else {
        return Err("no se encontró tu carpeta de usuario".to_string());
    };
    add_to_profile_file(&profile, dir)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn persist_dir(dir: &Path) -> Result<bool, String> {
    let _ = dir;
    Err("agregar al PATH solo está disponible en Windows y macOS".to_string())
}

#[cfg(windows)]
fn unpersist_dir(dir: &Path) -> Result<bool, String> {
    let (current, reg_type) = read_user_path_raw().unwrap_or_default();
    let parts: Vec<String> = split_user_value(&current).into_iter().map(|p| p.to_string_lossy().into_owned()).collect();
    let before = parts.len();
    let kept: Vec<&str> = parts.iter().map(String::as_str).filter(|p| !same_value(p, &dir_string(dir), true)).collect();
    if kept.len() == before {
        return Ok(false);
    }
    write_user_path_raw(&kept.join(";"), reg_type)?;
    notify_environment_change();
    Ok(true)
}

#[cfg(target_os = "macos")]
fn unpersist_dir(dir: &Path) -> Result<bool, String> {
    let Some(profile) = default_profile() else {
        return Err("no se encontró tu carpeta de usuario".to_string());
    };
    remove_from_profile_file(&profile, dir)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn unpersist_dir(dir: &Path) -> Result<bool, String> {
    let _ = dir;
    Err("quitar del PATH solo está disponible en Windows y macOS".to_string())
}

/// Como se compara una carpeta en texto, sin distinguir mayúsculas en Windows.
fn same_value(left: &str, right: &str, case_insensitive: bool) -> bool {
    if case_insensitive {
        left.to_lowercase() == right.to_lowercase()
    } else {
        left == right
    }
}

fn dir_string(dir: &Path) -> String {
    dir.to_string_lossy().into_owned()
}

/// Lo que mide como máximo el PATH de usuario que se escribe (el bloque de
/// entorno de Windows no pasa de 32 KiB): más que eso se rechaza en vez de
/// truncar.
pub const MAX_USER_PATH_CHARS: usize = 32_767;

/// Agrega `dir` al valor de PATH `current`, sin duplicar (sin distinguir
/// mayúsculas si `case_insensitive`). `Ok(None)` = ya estaba, no se escribe
/// nada. `Err` = quedaría demasiado largo: no se trunca.
pub fn append_to_path_value(current: &str, dir: &str, sep: char, case_insensitive: bool) -> Result<Option<String>, String> {
    let dir = dir.trim();
    if dir.is_empty() {
        return Err("la carpeta está vacía".to_string());
    }
    let parts: Vec<&str> = current.split(sep).map(str::trim).filter(|p| !p.is_empty()).collect();
    if parts.iter().any(|p| same_value(p, dir, case_insensitive)) {
        return Ok(None);
    }
    let mut next = parts.join(&sep.to_string());
    if !next.is_empty() {
        next.push(sep);
    }
    next.push_str(dir);
    if next.chars().count() > MAX_USER_PATH_CHARS {
        return Err(format!("el PATH quedaría demasiado largo ({} caracteres)", next.chars().count()));
    }
    Ok(Some(next))
}

/// Parte un valor de PATH del registro en carpetas, sin vacías.
#[cfg(windows)]
fn split_user_value(value: &str) -> Vec<PathBuf> {
    value.split(';').map(str::trim).filter(|p| !p.is_empty()).map(PathBuf::from).collect()
}

// --- Windows: registro --------------------------------------------------------

/// El PATH de usuario y el tipo con que está guardado (`REG_SZ` o
/// `REG_EXPAND_SZ`, para devolverlo igual).
#[cfg(windows)]
fn read_user_path_raw() -> Option<(String, u32)> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ};
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, REG_EXPAND_SZ, REG_SZ};

    let subkey: Vec<u16> = "Environment".encode_utf16().chain(std::iter::once(0)).collect();
    let name: Vec<u16> = "Path".encode_utf16().chain(std::iter::once(0)).collect();
    // Sin expandir las variables (`%USERPROFILE%`…) y con su tipo verdadero: se escribe igual.
    const READ_FLAGS: u32 = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    unsafe {
        let mut size: u32 = 0;
        let mut reg_type: u32 = 0;
        // Primero el tamaño (y el tipo con que está guardado).
        if RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            name.as_ptr(),
            READ_FLAGS,
            &mut reg_type,
            std::ptr::null_mut(),
            &mut size,
        ) != 0
            || size == 0
        {
            return None;
        }
        if reg_type != REG_SZ && reg_type != REG_EXPAND_SZ {
            return None;
        }
        let mut buf = vec![0u16; size.div_ceil(2) as usize];
        if RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            name.as_ptr(),
            READ_FLAGS,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        ) != 0
        {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some((String::from_utf16_lossy(&buf[..len]), reg_type))
    }
}

/// Escribe el PATH de usuario, con el mismo tipo que tenía (`REG_EXPAND_SZ`
/// si traía variables como `%USERPROFILE%`, para que se sigan expandiendo).
#[cfg(windows)]
fn write_user_path_raw(value: &str, reg_type: u32) -> Result<(), String> {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_EXPAND_SZ, REG_SZ,
    };

    let subkey: Vec<u16> = "Environment".encode_utf16().chain(std::iter::once(0)).collect();
    let name: Vec<u16> = "Path".encode_utf16().chain(std::iter::once(0)).collect();
    let data: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let kind = if reg_type == REG_SZ { REG_SZ } else { REG_EXPAND_SZ };
    unsafe {
        let mut key: HKEY = std::ptr::null_mut();
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut key,
            std::ptr::null_mut(),
        ) != 0
            || key.is_null()
        {
            return Err("no se pudo abrir HKCU\\Environment".to_string());
        }
        let status = RegSetValueExW(key, name.as_ptr(), 0, kind, data.as_ptr().cast(), (data.len() * 2) as u32);
        RegCloseKey(key);
        if status != 0 {
            return Err("no se pudo escribir el PATH de usuario".to_string());
        }
    }
    Ok(())
}

/// Avisa al sistema que cambió el entorno: las terminales y apps nuevas ven el
/// PATH sin cerrar sesión.
#[cfg(windows)]
fn notify_environment_change() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE};

    let param: Vec<u16> = "Environment".encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut _result: usize = 0;
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            param.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            5000,
            &mut _result,
        );
    }
}

// --- macOS: ~/.zprofile ---------------------------------------------------------

/// La marca de las líneas que escribe Atic: así se reconocen para no duplicar
/// y para quitarlas al revertir.
pub const ATIC_MARK: &str = "# atic-agent-path";

/// La línea que se agrega al perfil para una carpeta.
pub fn profile_line(dir: &str) -> String {
    format!("export PATH=\"{dir}:$PATH\" {ATIC_MARK}")
}

/// Suma la línea de `dir` al contenido del perfil, sin duplicar. Devuelve el
/// contenido nuevo y si cambió algo.
pub fn profile_add(content: &str, dir: &str) -> (String, bool) {
    if profile_has(content, dir) {
        return (content.to_string(), false);
    }
    let mut next = content.to_string();
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str(&profile_line(dir));
    next.push('\n');
    (next, true)
}

/// Quita todas las líneas que puso Atic. Devuelve el contenido nuevo y si
/// cambió algo.
pub fn profile_remove(content: &str) -> (String, bool) {
    let kept: Vec<&str> = content.lines().filter(|line| !line.contains(ATIC_MARK)).collect();
    let changed = kept.len() != content.lines().count();
    let mut next = kept.join("\n");
    if !content.is_empty() && content.ends_with('\n') && !next.is_empty() {
        next.push('\n');
    }
    (next, changed)
}

/// Quita solo las líneas de Atic que mencionan `dir` (para revertir una
/// carpeta sin tocar las demás).
pub fn profile_remove_dir(content: &str, dir: &str) -> (String, bool) {
    let mut removed = false;
    let kept: Vec<&str> = content
        .lines()
        .filter(|line| {
            let mine = line.contains(ATIC_MARK) && line.contains(dir);
            if mine {
                removed = true;
            }
            !mine
        })
        .collect();
    let mut next = kept.join("\n");
    if !content.is_empty() && content.ends_with('\n') && !next.is_empty() {
        next.push('\n');
    }
    (next, removed)
}

/// Si el perfil ya trae la carpeta en una línea de Atic.
pub fn profile_has(content: &str, dir: &str) -> bool {
    content.lines().any(|line| line.contains(ATIC_MARK) && line.contains(dir))
}

/// El `~/.zprofile` del usuario. Solo existe donde se usa (fuera de Windows).
#[cfg(not(windows))]
fn default_profile() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)?;
    Some(home.join(".zprofile"))
}

/// Agrega `dir` al archivo de perfil `profile` (se crea si no está). Devuelve
/// si cambió algo. Recibe el destino como parámetro: en las pruebas se pasa
/// uno temporal, nunca el real.
pub fn add_to_profile_file(profile: &Path, dir: &Path) -> Result<bool, String> {
    let content = std::fs::read_to_string(profile).unwrap_or_default();
    let (next, changed) = profile_add(&content, &dir_string(dir));
    if !changed {
        return Ok(false);
    }
    if let Some(parent) = profile.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(profile, next).map_err(|e| e.to_string())?;
    Ok(true)
}

/// Quita del archivo de perfil `profile` la línea de Atic para `dir`.
/// Devuelve si cambió algo.
pub fn remove_from_profile_file(profile: &Path, dir: &Path) -> Result<bool, String> {
    let content = match std::fs::read_to_string(profile) {
        Ok(content) => content,
        Err(_) => return Ok(false),
    };
    let (next, changed) = profile_remove_dir(&content, &dir_string(dir));
    if !changed {
        return Ok(false);
    }
    std::fs::write(profile, next).map_err(|e| e.to_string())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No se agrega lo que ya está (sin distinguir mayúsculas, como Windows).
    #[test]
    fn no_duplica_lo_que_ya_esta() {
        assert_eq!(append_to_path_value(r"C:\a;C:\b", r"C:\B", ';', true), Ok(None));
        assert_eq!(append_to_path_value("/a:/b", "/B", ':', false), Ok(Some("/a:/b:/B".to_string())));
        assert_eq!(
            append_to_path_value(r"C:\a", r"C:\b", ';', true),
            Ok(Some(r"C:\a;C:\b".to_string()))
        );
    }

    /// Junta con el separador de cada lado, sin vacías y sin truncar.
    #[test]
    fn junta_sin_vacias_y_con_tope() {
        assert_eq!(append_to_path_value("", "/nuevo", ':', false), Ok(Some("/nuevo".to_string())));
        assert_eq!(append_to_path_value(";;", "/nuevo", ';', true), Ok(Some("/nuevo".to_string())));
        assert!(append_to_path_value("", "", ':', false).is_err(), "vacío no vale");
        let largo = "x".repeat(MAX_USER_PATH_CHARS);
        assert!(append_to_path_value(&largo, "/nuevo", ':', false).is_err(), "no se trunca");
    }

    /// La línea del perfil no se duplica y se puede quitar, sin tocar lo demás.
    #[test]
    fn la_linea_del_perfil_no_se_duplica_y_se_quita() {
        let (uno, cambio) = profile_add("export EDITOR=vim\n", "/Users/x/.opencode/bin");
        assert!(cambio);
        assert!(uno.contains(ATIC_MARK));
        assert!(uno.contains("export EDITOR=vim"));
        let (dos, cambio) = profile_add(&uno, "/Users/x/.opencode/bin");
        assert!(!cambio);
        assert_eq!(dos, uno);
        let (tres, cambio) = profile_add(&uno, "/Users/x/.local/bin");
        assert!(cambio);
        assert!(profile_has(&tres, ".local/bin"));
        // Quitar una deja la otra.
        let (cuatro, cambio) = profile_remove_dir(&tres, ".opencode/bin");
        assert!(cambio);
        assert!(!profile_has(&cuatro, ".opencode/bin"));
        assert!(profile_has(&cuatro, ".local/bin"));
        // Quitar todo deja el resto igual.
        let (limpio, cambio) = profile_remove(&cuatro);
        assert!(cambio);
        assert!(!limpio.contains(ATIC_MARK));
        assert!(limpio.contains("export EDITOR=vim"));
        let (_, cambio) = profile_remove(&limpio);
        assert!(!cambio);
    }

    /// El archivo de perfil se escribe solo si cambia, y solo el pasado.
    #[test]
    fn el_archivo_falso_se_escribe_solo_si_cambia() {
        let dir = std::env::temp_dir().join(format!("atic-profile-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let profile = dir.join(".zprofile");
        let carpeta = PathBuf::from("/Users/x/.opencode/bin");
        assert!(add_to_profile_file(&profile, &carpeta).unwrap());
        assert!(!add_to_profile_file(&profile, &carpeta).unwrap(), "ya estaba");
        let content = std::fs::read_to_string(&profile).unwrap();
        assert!(profile_has(&content, ".opencode/bin"));
        assert!(remove_from_profile_file(&profile, &carpeta).unwrap());
        assert!(!remove_from_profile_file(&profile, &carpeta).unwrap(), "ya no estaba");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// La carpeta del ejecutable sale de su ruta, con resolvedor falso.
    #[test]
    fn la_carpeta_sale_de_la_ruta_resuelta() {
        let dir = exe_dir_with("opencode", |_| Some(PathBuf::from("/x/.opencode/bin/opencode")));
        assert_eq!(dir, Some(PathBuf::from("/x/.opencode/bin")));
        assert_eq!(exe_dir_with("opencode", |_| None), None);
        // El separador de Windows solo parte en Windows.
        #[cfg(windows)]
        assert_eq!(
            exe_dir_with("opencode", |_| Some(PathBuf::from(r"C:\x\.opencode\bin\opencode.cmd"))),
            Some(PathBuf::from(r"C:\x\.opencode\bin"))
        );
    }
}
